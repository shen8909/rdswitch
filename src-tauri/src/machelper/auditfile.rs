//! 稽核紀錄：root 擁有的檔案，另送一份到系統日誌。
//!
//! 系統日誌的保存期限不受我們控制，所以以檔案為準：至少保留 180 天，並有輪替、壓縮與總量上限。
//! 輪替沿用主程式的 `logging::sink`。資料夾只有 root 能進入，每次寫入前都由 `RootFs` 重新檢查
//! 整條路徑，因此以路徑開檔是安全的。

use super::paths;
use super::ports::{Audit, Held, InstallFiles, RootFiles, Trail};
use super::rootfs::RootFs;
use super::system::syslog;
use crate::logging::config::{self, Policy};
use crate::logging::sink::{LineSink, RotatingSink};
use std::io;
use std::time::{Duration, SystemTime};

/// 設定檔可以延長保留期限，但不能縮短到這個天數以下。
const MIN_RETENTION: Duration = Duration::from_secs(180 * 24 * 60 * 60);
/// 被拒絕的呼叫可以大量製造，總量限制得比較小。
const DENIED_TOTAL_BYTES: u64 = 50 * 1024 * 1024;
const MAX_CONFIG: u64 = 64 * 1024;
/// 等待另一個行程寫完同一組檔案：每 20 毫秒試一次，最多 5 秒。
const LOCK_TRIES: u32 = 250;
const LOCK_INTERVAL: Duration = Duration::from_millis(20);

pub struct AuditFiles {
    fs: RootFs,
}

fn base_name(trail: Trail) -> &'static str {
    match trail {
        Trail::Operations => "audit",
        Trail::Denied => "denied",
    }
}

/// 套用小工具的下限與上限。`raw` 是設定檔內容；讀不到時採用保留最久的設定。
fn policy(trail: Trail, raw: io::Result<Option<Vec<u8>>>) -> Policy {
    let audit = match raw {
        Ok(data) => config::parse(data.as_deref()).0.audit,
        Err(_) => config::unusable().audit,
    };
    let max_total_bytes = match trail {
        Trail::Operations => audit.max_total_bytes,
        // 至少容得下使用中與一個輪替檔
        Trail::Denied => DENIED_TOTAL_BYTES.max(audit.max_file_bytes.saturating_mul(2)),
    };
    Policy {
        max_total_bytes,
        retention: audit.retention.max(MIN_RETENTION),
        ..audit
    }
}

impl AuditFiles {
    pub fn new(fs: RootFs) -> Self {
        Self { fs }
    }

    fn write(&self, trail: Trail, line: &str) -> io::Result<()> {
        self.fs.ensure_dir(paths::DATA_DIR, paths::DATA_DIR_MODE)?;
        self.fs
            .ensure_dir(paths::LOG_DIR, paths::PRIVATE_DIR_MODE)?;
        let base = base_name(trail);
        // 兩個行程同時輪替同一組檔案會遺失紀錄。兩組檔案各用一個鎖，
        // 大量被拒絕的呼叫才不會拖慢真正的操作。
        let _lock = self.wait_for_lock(&format!("{}/{base}.lock", paths::LOG_DIR))?;
        let policy = policy(trail, self.fs.read(paths::LOG_CONFIG, MAX_CONFIG));
        let dir = self.fs.absolute(paths::LOG_DIR);
        let now: fn() -> SystemTime = SystemTime::now;
        // 已經持有上面的鎖，不需要 sink 自己的跨行程鎖
        RotatingSink::open(&dir, base, policy, None, now)?.write_line(line)
    }

    fn wait_for_lock(&self, path: &str) -> io::Result<Box<dyn Held>> {
        for _ in 1..LOCK_TRIES {
            match self.fs.lock(path) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(LOCK_INTERVAL);
                }
                other => return other,
            }
        }
        self.fs.lock(path)
    }
}

impl Audit for AuditFiles {
    fn record(&self, trail: Trail, line: &str) {
        syslog(line);
        if let Err(e) = self.write(trail, line) {
            syslog(&format!("cannot write the audit file: {e}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::rootfs::tests::{lock_soon, Root};
    use super::*;
    use std::fs;
    use std::os::unix::fs::{symlink, MetadataExt};
    use std::sync::Arc;

    const DAY: Duration = Duration::from_secs(24 * 60 * 60);
    const MIB: u64 = 1024 * 1024;

    fn root() -> (Root, AuditFiles) {
        let r = Root::new();
        r.mkdir("/Library");
        r.mkdir("/Library/Application Support");
        let audit = AuditFiles::new(r.fs.clone());
        (r, audit)
    }

    fn current(r: &Root, base: &str) -> std::path::PathBuf {
        r.at(&format!("{}/{base}_rCURRENT.log", paths::LOG_DIR))
    }

    #[test]
    fn retention_cannot_be_shortened_or_removed() {
        for raw in [
            None,
            Some(&br#"{"audit_retention_days":1}"#[..]),
            Some(br#"{"audit_retention_days":0,"audit_total_mb":0}"#),
            Some(b"broken"),
        ] {
            for trail in [Trail::Operations, Trail::Denied] {
                let p = policy(trail, Ok(raw.map(<[u8]>::to_vec)));
                assert!(p.retention >= 180 * DAY, "{p:?}");
                assert!(p.retention <= 3650 * DAY, "{p:?}");
                assert!(p.max_total_bytes <= 2000 * MIB, "{p:?}");
                assert!(p.max_total_bytes >= 2 * p.max_file_bytes, "{p:?}");
            }
        }
        let p = policy(
            Trail::Operations,
            Err(io::ErrorKind::PermissionDenied.into()),
        );
        assert_eq!(p.retention, 3650 * DAY);
        let longer = br#"{"audit_retention_days":400}"#.to_vec();
        assert_eq!(policy(Trail::Denied, Ok(Some(longer))).retention, 400 * DAY);
    }

    #[test]
    fn the_two_trails_are_kept_apart_and_private() {
        let (r, audit) = root();
        audit.write(Trail::Operations, "{\"n\":1}").unwrap();
        audit.write(Trail::Denied, "{\"n\":2}").unwrap();
        audit.write(Trail::Operations, "{\"n\":3}").unwrap();
        let read = |base: &str| fs::read_to_string(current(&r, base)).unwrap();
        assert_eq!(read("audit"), "{\"n\":1}\n{\"n\":3}\n");
        assert_eq!(read("denied"), "{\"n\":2}\n");
        let mode = fs::metadata(r.at(paths::LOG_DIR)).unwrap().mode();
        assert_eq!(mode & 0o7777, 0o700);
    }

    /// 資料夾被換成 symlink 或可被他人寫入：拒絕，不寫到別處。
    #[test]
    fn unsafe_log_directories_are_refused() {
        let (r, audit) = root();
        r.mkdir("/elsewhere");
        r.mkdir(paths::DATA_DIR);
        symlink(r.at("/elsewhere"), r.at(paths::LOG_DIR)).unwrap();
        assert!(audit.write(Trail::Operations, "{}").is_err());
        assert_eq!(r.names("/elsewhere"), Vec::<String>::new());
        fs::remove_file(r.at(paths::LOG_DIR)).unwrap();
        r.mkdir(paths::LOG_DIR);
        r.chmod(paths::LOG_DIR, 0o777);
        assert!(audit.write(Trail::Operations, "{}").is_err());
        audit.record(Trail::Operations, "{}"); // 寫不進去也不可影響主要功能
    }

    /// 另一個行程正在寫（可能在輪替）時要等它；另一組檔案不受影響。
    #[test]
    fn writers_of_the_same_trail_wait_for_each_other() {
        let (r, audit) = root();
        audit.write(Trail::Operations, "1").unwrap();
        let held = lock_soon(&r.fs, &format!("{}/audit.lock", paths::LOG_DIR));
        audit.write(Trail::Denied, "x").unwrap();
        let writer = std::thread::spawn(move || audit.write(Trail::Operations, "2").unwrap());
        std::thread::sleep(5 * LOCK_INTERVAL);
        let read = || fs::read_to_string(current(&r, "audit")).unwrap();
        assert_eq!(read(), "1\n");
        drop(held);
        writer.join().unwrap();
        assert_eq!(read(), "1\n2\n");
    }

    #[test]
    fn concurrent_writers_do_not_lose_records() {
        let (r, audit) = root();
        let audit = Arc::new(audit);
        let threads: Vec<_> = (0..4)
            .map(|_| {
                let audit = audit.clone();
                std::thread::spawn(move || {
                    for _ in 0..10 {
                        audit.write(Trail::Operations, "{}").unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        let text = fs::read_to_string(current(&r, "audit")).unwrap();
        assert_eq!(text.lines().count(), 40);
    }
}
