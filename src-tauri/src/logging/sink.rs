//! 日誌的輸出端。`LineSink` 是抽象；`RotatingSink` 以 flexi_logger 做大小輪替與 gzip，
//! 另外自行處理跨日輪替與保留期限（見 `retention`）。
//!
//! 跨日輪替不用 flexi_logger 的 `Age::Day`：它在 Windows 重新啟動後不會輪替前一天的檔案，
//! 低流量的日誌會一直留在使用中的檔案裡，保留期限就失效。

use super::config::Policy;
use super::retention;
use flexi_logger::writers::{ArcFileLogWriter, FileLogWriter, FileLogWriterHandle};
use flexi_logger::{Cleanup, Criterion, FileSpec, Naming};
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{SystemTime, UNIX_EPOCH};

const SUFFIX: &str = "log";
/// 壓縮檔的數量不在這裡限制（由 `retention` 依天數與總量刪除）。
const UNLIMITED_FILES: usize = 1_000_000;

/// 寫入一行日誌的抽象。
pub trait LineSink: Send + Sync {
    fn write_line(&self, line: &str) -> io::Result<()>;

    /// 回傳時，先前寫入的內容已交給儲存裝置。
    fn sync(&self) -> io::Result<()>;
}

/// 時鐘由呼叫端注入，方便測試。
pub type Clock = fn() -> SystemTime;

pub struct RotatingSink<C: Fn() -> SystemTime + Send + Sync = Clock> {
    state: Mutex<State>,
    clock: C,
}

struct State {
    writer: ArcFileLogWriter,
    /// 丟棄時關閉 writer。
    _handle: FileLogWriterHandle,
    dir: PathBuf,
    /// 使用中的檔案。
    current: PathBuf,
    base: &'static str,
    policy: Policy,
    last_write: Option<SystemTime>,
    bytes_since_prune: u64,
}

fn utc_day(t: SystemTime) -> u64 {
    t.duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() / 86_400)
        .unwrap_or_default()
}

impl<C: Fn() -> SystemTime + Send + Sync> RotatingSink<C> {
    /// `dir` 必須已存在且通過安全檢查。
    pub fn open(dir: &Path, base: &'static str, policy: Policy, clock: C) -> io::Result<Self> {
        let cleanup = if policy.compress {
            Cleanup::KeepCompressedFiles(UNLIMITED_FILES)
        } else {
            Cleanup::Never
        };
        let spec = FileSpec::default()
            .directory(dir)
            .basename(base)
            .suppress_timestamp()
            .suffix(SUFFIX);
        let (writer, handle) = FileLogWriter::builder(spec)
            .append()
            .cleanup_in_background_thread(false)
            .rotate(
                Criterion::Size(policy.max_file_bytes),
                Naming::Timestamps,
                cleanup,
            )
            .try_build_with_handle()
            .map_err(io::Error::other)?;
        let current = dir.join(format!("{base}_rCURRENT.{SUFFIX}"));
        let last_write = current
            .metadata()
            .ok()
            .filter(|m| m.len() > 0)
            .and_then(|m| m.modified().ok());
        let sink = RotatingSink {
            state: Mutex::new(State {
                writer,
                _handle: handle,
                dir: dir.to_path_buf(),
                current,
                base,
                policy,
                last_write,
                bytes_since_prune: 0,
            }),
            clock,
        };
        // 清理舊檔失敗不可讓整個日誌停用
        let pruned = sink.lock().prune((sink.clock)());
        if let Err(e) = pruned {
            super::warn_stderr(&format!("cleanup failed: {e}"));
        }
        Ok(sink)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl State {
    /// 把前一天（含更早）的使用中檔案輪替出去。輪替檔的修改時間設回最後一筆紀錄的時間，
    /// 保留期限才是從紀錄本身起算，而不是從壓縮的時間起算。
    fn roll_over(&mut self, last_write: SystemTime) -> io::Result<()> {
        // 空的寫入只會讓 writer 開檔，之後 rotate 才有作用
        let _ = self.writer.write(&[])?;
        let before = retention::rotated_files(&self.dir, self.base)?;
        self.writer.rotate().map_err(io::Error::other)?;
        for f in retention::rotated_files(&self.dir, self.base)? {
            if !before.iter().any(|b| b.path == f.path) {
                OpenOptions::new()
                    .write(true)
                    .open(&f.path)?
                    .set_modified(last_write)?;
            }
        }
        Ok(())
    }

    fn prune(&mut self, now: SystemTime) -> io::Result<()> {
        self.bytes_since_prune = 0;
        let budget = self
            .policy
            .max_total_bytes
            .saturating_sub(self.policy.max_file_bytes);
        let files = retention::rotated_files(&self.dir, self.base)?;
        let expired = retention::select_expired(files, now, self.policy.retention, budget);
        retention::remove_all(&expired, |p| std::fs::remove_file(p))
    }

    fn current_len(&self) -> u64 {
        self.current.metadata().map(|m| m.len()).unwrap_or_default()
    }

    /// 輪替一直失敗時（例如檔案被其他程式鎖住），使用中的檔案不可無限長大：
    /// 達到兩倍單檔上限就再試一次輪替，仍然太大便拒絕寫入並回報。
    fn ensure_room(&mut self) -> io::Result<()> {
        let hard_cap = self.policy.max_file_bytes.saturating_mul(2);
        if self.current_len() < hard_cap {
            return Ok(());
        }
        // 空的寫入只會讓 writer 開檔，之後 rotate 才有作用
        let _ = self.writer.write(&[])?;
        self.writer.rotate().map_err(io::Error::other)?;
        if self.current_len() < hard_cap {
            Ok(())
        } else {
            Err(io::Error::other(
                "current log file reached its hard limit and cannot be rotated",
            ))
        }
    }
}

impl<C: Fn() -> SystemTime + Send + Sync> LineSink for RotatingSink<C> {
    /// 輪替或清理失敗不會擋住寫入，但會回傳錯誤讓呼叫端警告。
    fn write_line(&self, line: &str) -> io::Result<()> {
        let now = (self.clock)();
        let mut st = self.lock();
        let stale = st.last_write.filter(|&t| utc_day(t) < utc_day(now));
        let rolled = stale.map_or(Ok(()), |t| st.roll_over(t));

        let mut buf = Vec::with_capacity(line.len() + 1);
        buf.extend_from_slice(line.as_bytes());
        buf.push(b'\n');
        st.ensure_room()?;
        st.writer.write_all(&buf)?;
        st.last_write = Some(now);
        st.bytes_since_prune = st.bytes_since_prune.saturating_add(buf.len() as u64);

        let pruned = if stale.is_some() || st.bytes_since_prune >= st.policy.max_file_bytes {
            st.prune(now)
        } else {
            Ok(())
        };
        rolled.and(pruned)
    }

    fn sync(&self) -> io::Result<()> {
        let mut st = self.lock();
        st.writer.flush()?;
        // 寫入權限只是 Windows 落盤的要求，這裡不寫任何內容
        match OpenOptions::new().write(true).open(&st.current) {
            Ok(file) => file.sync_all(),
            // 還沒寫過任何紀錄
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;
    use std::time::Duration;

    const DAY: u64 = 86_400;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rds-log-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn policy(max_file: u64, max_total: u64, compress: bool) -> Policy {
        Policy {
            max_file_bytes: max_file,
            max_total_bytes: max_total,
            retention: Duration::from_secs(30 * DAY),
            compress,
        }
    }

    fn now_secs() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs()
    }

    type TestSink = RotatingSink<Box<dyn Fn() -> SystemTime + Send + Sync>>;

    /// 可撥動的時鐘。
    fn sink(dir: &Path, p: Policy) -> (TestSink, Arc<AtomicU64>) {
        let secs = Arc::new(AtomicU64::new(now_secs()));
        let s = secs.clone();
        let clock: Box<dyn Fn() -> SystemTime + Send + Sync> =
            Box::new(move || UNIX_EPOCH + Duration::from_secs(s.load(Ordering::SeqCst)));
        (RotatingSink::open(dir, "app", p, clock).unwrap(), secs)
    }

    fn contents(path: &Path) -> String {
        let data = std::fs::read(path).unwrap();
        let mut out = String::new();
        if path.extension().is_some_and(|e| e == "gz") {
            flate2::read::GzDecoder::new(&data[..])
                .read_to_string(&mut out)
                .unwrap();
        } else {
            out = String::from_utf8(data).unwrap();
        }
        out
    }

    fn rotated(dir: &Path) -> Vec<PathBuf> {
        retention::rotated_files(dir, "app")
            .unwrap()
            .into_iter()
            .map(|f| f.path)
            .collect()
    }

    #[test]
    fn syncing_works_before_and_after_the_first_record() {
        let d = temp_dir("sync");
        let (s, _) = sink(&d, policy(1 << 20, 1 << 22, false));
        s.sync().unwrap();
        s.write_line("kept").unwrap();
        s.sync().unwrap();
        assert_eq!(contents(&d.join("app_rCURRENT.log")), "kept\n");
        drop(s);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn rotates_by_size_and_compresses_without_losing_lines() {
        let d = temp_dir("size");
        let (s, _) = sink(&d, policy(100, 1 << 20, true));
        for i in 0..12 {
            s.write_line(&format!("line-{i:02}-{}", "x".repeat(40)))
                .unwrap();
        }
        let old = rotated(&d);
        assert!(old.len() >= 2, "{old:?}");
        assert!(old.iter().all(|p| p.extension().unwrap() == "gz"));
        let mut all: String = old.iter().map(|p| contents(p)).collect();
        all += &contents(&d.join("app_rCURRENT.log"));
        for i in 0..12 {
            assert_eq!(all.matches(&format!("line-{i:02}-")).count(), 1, "{i}");
        }
        drop(s);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn total_size_is_capped() {
        let d = temp_dir("cap");
        let (s, _) = sink(&d, policy(100, 400, false));
        for i in 0..60 {
            s.write_line(&format!("{i:02}{}", "y".repeat(48))).unwrap();
        }
        let total: u64 = std::fs::read_dir(&d)
            .unwrap()
            .map(|e| e.unwrap().metadata().unwrap().len())
            .sum();
        // 上限加上最多一筆超出量（flexi_logger 超過大小後才輪替）與清理間隔內的一個檔案
        assert!(total <= 400 + 200, "{total}");
        assert!(!rotated(&d).is_empty());
        drop(s);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn a_new_day_rotates_and_expired_files_are_deleted() {
        let d = temp_dir("day");
        let (s, clock) = sink(&d, policy(1 << 20, 1 << 22, true));
        s.write_line("first-day").unwrap();
        assert!(rotated(&d).is_empty());

        clock.fetch_add(DAY, Ordering::SeqCst);
        s.write_line("second-day").unwrap();
        let old = rotated(&d);
        assert_eq!(old.len(), 1, "{old:?}");
        assert_eq!(contents(&old[0]), "first-day\n");
        assert_eq!(contents(&d.join("app_rCURRENT.log")), "second-day\n");

        // 超過保留天數後，下一次寫入就刪掉舊檔
        clock.fetch_add(40 * DAY, Ordering::SeqCst);
        s.write_line("much-later").unwrap();
        assert!(rotated(&d).is_empty(), "{:?}", rotated(&d));
        drop(s);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn reopening_on_a_later_day_rotates_the_previous_file() {
        let d = temp_dir("reopen");
        let current = d.join("app_rCURRENT.log");
        std::fs::write(&current, "yesterday\n").unwrap();
        let yesterday = SystemTime::now() - Duration::from_secs(DAY);
        OpenOptions::new()
            .write(true)
            .open(&current)
            .unwrap()
            .set_modified(yesterday)
            .unwrap();

        let (s, _) = sink(&d, policy(1 << 20, 1 << 22, true));
        s.write_line("today").unwrap();
        let old = rotated(&d);
        assert_eq!(old.len(), 1, "{old:?}");
        assert_eq!(contents(&old[0]), "yesterday\n");
        assert_eq!(contents(&current), "today\n");
        // 修改時間沿用最後一筆紀錄的時間
        let m = old[0].metadata().unwrap().modified().unwrap();
        assert_eq!(utc_day(m), utc_day(yesterday));
        drop(s);
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 以「不給 FILE_SHARE_DELETE」開啟使用中的檔案，讓改名（輪替）失敗。只有 Windows 能這樣重現。
    #[cfg(windows)]
    #[test]
    fn the_current_file_is_capped_while_rotation_keeps_failing() {
        use std::os::windows::fs::OpenOptionsExt;
        const SHARE_READ_WRITE: u32 = 0x1 | 0x2;
        let d = temp_dir("hardcap");
        let current = d.join("app_rCURRENT.log");
        let (s, _) = sink(&d, policy(100, 1 << 20, false));
        s.write_line("first").unwrap();
        let lock = OpenOptions::new()
            .read(true)
            .share_mode(SHARE_READ_WRITE)
            .open(&current)
            .unwrap();

        let line = "w".repeat(49);
        let results: Vec<bool> = (0..20).map(|_| s.write_line(&line).is_ok()).collect();
        assert!(results.contains(&false));
        assert!(current.metadata().unwrap().len() <= 200 + 50);

        // 鎖解除後恢復寫入
        drop(lock);
        s.write_line("after").unwrap();
        assert!(contents(&current).ends_with("after\n"));
        assert!(!rotated(&d).is_empty());
        drop(s);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn appends_to_the_existing_file_on_the_same_day() {
        let d = temp_dir("append");
        for line in ["one", "two"] {
            let (s, _) = sink(&d, policy(1 << 20, 1 << 22, true));
            s.write_line(line).unwrap();
        }
        assert_eq!(contents(&d.join("app_rCURRENT.log")), "one\ntwo\n");
        std::fs::remove_dir_all(&d).unwrap();
    }

    /// 正式流程會持有 `SecureDir`；持有期間仍要能在資料夾內輪替。
    #[test]
    fn rotation_works_while_the_directory_handle_is_held() {
        let d = temp_dir("held");
        let guard = crate::platform::securefs::prepare_private_dir(&d, false).unwrap();
        let (s, _) = sink(&d, policy(50, 1 << 20, true));
        for _ in 0..4 {
            s.write_line(&"z".repeat(60)).unwrap();
        }
        assert!(!rotated(&d).is_empty());
        drop((s, guard));
        std::fs::remove_dir_all(&d).unwrap();
    }
}
