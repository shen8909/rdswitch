//! 設定檔備份的寫入。
//!
//! 備份資料夾位於使用者可寫的位置，但寫入者可能是系統管理員/root，所以：
//! - 檔名含不可預測的隨機成分（密碼學安全亂數），無法事先放好同名的 symlink 或檔案；
//! - 一律 create_new，已存在就失敗（不覆蓋、不跟隨 symlink/junction）；
//! - 資料夾與檔案的安全檢查交給 `platform::securefs`（作業系統相依的部分）；
//!   檔案一律透過已開啟的 `SecureDir` 建立，不以路徑重新解析資料夾。
//!
//! 備份成功寫入後，只保留最新的 `MAX_BACKUPS` 份：依檔名中的時間判斷新舊，只刪除符合本程式
//! 命名格式的一般檔案；清理留下操作紀錄（只記份數），失敗不影響切換。
//!
//! 時間、亂數與保留份數由呼叫端注入，方便測試。

use crate::i18n::trf;
use crate::logging;
use crate::platform::{securefs, CONFIG_NAME};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// 備份保留份數（所有來源合計；已安裝服務時每次切換會寫入 user 與 service 各一份）。
pub const MAX_BACKUPS: usize = 20;

/// 本程式實際使用的來源標籤；清理時只認得這些，不碰使用者自行命名的檔案。
const KNOWN_TAGS: [&str; 2] = ["user", "service"];

/// 備份來源標籤（user / service）只允許小寫英文字母，避免影響檔名。
fn valid_tag(tag: &str) -> bool {
    !tag.is_empty() && tag.len() <= 16 && tag.bytes().all(|b| b.is_ascii_lowercase())
}

/// 備份檔名：`<秒數>-<16 位十六進位亂數>-<標籤>-RustDesk2.toml`。
pub fn file_name(ts: u64, nonce: u64, tag: &str) -> Option<String> {
    valid_tag(tag).then(|| format!("{ts}-{nonce:016x}-{tag}-{CONFIG_NAME}"))
}

/// 從備份檔名取出時間；不是本程式的命名格式就回傳 None。
/// 也接受舊版的格式 `<秒數>-<標籤>-RustDesk2.toml`，否則舊版留下的備份永遠不會被清理。
fn backup_time(name: &str) -> Option<u64> {
    let stem = name.strip_suffix(CONFIG_NAME)?.strip_suffix('-')?;
    let (ts, tag) = match stem.split('-').collect::<Vec<_>>()[..] {
        [ts, tag] => (ts, tag),
        [ts, nonce, tag]
            if nonce.len() == 16
                && nonce
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            (ts, tag)
        }
        _ => return None,
    };
    if !KNOWN_TAGS.contains(&tag) || !ts.bytes().all(|b| b.is_ascii_digit()) {
        return None; // u64 的解析會接受開頭的 `+`，因此先限定為數字
    }
    ts.parse().ok()
}

/// 要刪除的備份：保留剛寫入的 `newest`，其餘依時間由新到舊補到 `keep` 份。
fn expired(names: Vec<String>, newest: &str, keep: usize) -> Vec<String> {
    let mut old: Vec<(u64, String)> = names
        .into_iter()
        .filter(|n| n != newest)
        .filter_map(|n| Some((backup_time(&n)?, n)))
        .collect();
    old.sort_by(|a, b| b.cmp(a));
    old.into_iter()
        .skip(keep.saturating_sub(1))
        .map(|(_, n)| n)
        .collect()
}

/// 由作業系統的密碼學安全亂數來源取得 64 位元亂數。
pub fn os_random_u64() -> Result<u64, String> {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    Ok(u64::from_le_bytes(b))
}

/// 目前時間（Unix 秒數）；時鐘早於 1970 時為 0（只影響檔名排序，不影響唯一性）。
pub fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default()
}

/// 清理舊備份的操作紀錄名稱。
const PRUNE: &str = "backup.prune";

/// 清理沒有全部完成：已刪除的份數與第一個錯誤。
#[derive(Debug)]
struct PruneFailed {
    deleted: usize,
    error: String,
}

impl From<io::Error> for PruneFailed {
    fn from(e: io::Error) -> Self {
        Self {
            deleted: 0,
            error: e.to_string(),
        }
    }
}

/// 備份寫入器。
pub struct Writer<'a> {
    pub dir: &'a Path,
    /// 以系統管理員/root 執行時為 true：整條路徑都不得有 symlink/junction。
    pub strict: bool,
    pub now_secs: &'a dyn Fn() -> u64,
    pub nonce: &'a dyn Fn() -> Result<u64, String>,
    /// 最多保留幾份（含剛寫入的這一份）。
    pub keep: usize,
}

impl Writer<'_> {
    fn err(&self, path: &Path, e: impl ToString) -> String {
        trf(
            "err.backup_write_failed",
            &[
                ("path", &path.display().to_string()),
                ("err", &e.to_string()),
            ],
        )
    }

    /// 事前檢查：亂數來源可用、備份資料夾存在且安全。用在「之後才能寫備份」的流程，
    /// 讓可預期的失敗發生在變更之前。實際寫入時 `write` 仍會重新檢查。
    pub fn preflight(&self) -> Result<(), String> {
        (self.nonce)()?;
        securefs::prepare_private_dir(self.dir, self.strict)
            .map(|_| ())
            .map_err(|e| self.err(self.dir, e))
    }

    /// 寫入一份新的備份；回傳備份檔路徑。失敗時不留下殘缺的檔案。
    pub fn write(&self, tag: &str, data: &[u8]) -> Result<PathBuf, String> {
        let name = file_name((self.now_secs)(), (self.nonce)()?, tag)
            .ok_or_else(|| self.err(self.dir, "invalid tag"))?;
        // 檔案相對於已開啟的資料夾建立（Unix：openat；Windows：持有不可改名的 handle），
        // 檢查與建檔之間資料夾被換掉也不會寫到別處
        let dir = securefs::prepare_private_dir(self.dir, self.strict)
            .map_err(|e| self.err(self.dir, e))?;
        let path = self.dir.join(&name);
        let mut f = dir
            .create_private_file(&name)
            .map_err(|e| self.err(&path, e))?;
        if let Err(e) = f.write_all(data).and_then(|()| f.sync_all()) {
            drop(f);
            // 只會是剛剛 create_new 建立的檔案；清除失敗也要一併回報，不可吞掉
            return Err(match dir.remove_file(&name) {
                Ok(()) => self.err(&path, e),
                Err(e2) => self.err(&path, format!("{e}; cleanup failed: {e2}")),
            });
        }
        // 新備份已寫好，清理失敗只留下紀錄，不影響切換
        match self.prune(&dir, &name) {
            Ok(0) => {}
            Ok(n) => logging::audit(PRUNE, &format!("deleted={n}"), logging::Outcome::Success),
            Err(f) => logging::failure(PRUNE, &format!("deleted={}", f.deleted), &f.error),
        }
        Ok(path)
    }

    /// 刪除超過保留份數的舊備份，回傳刪除的份數。某一份刪不掉時仍繼續處理其餘的，
    /// 最後回報第一個錯誤。
    fn prune(&self, dir: &securefs::SecureDir, newest: &str) -> Result<usize, PruneFailed> {
        // 這裡只取得檔名；刪除一律相對於已開啟的資料夾，且只刪一般檔案
        let names = std::fs::read_dir(self.dir)?
            .filter_map(|entry| entry.map(|e| e.file_name().into_string().ok()).transpose())
            .collect::<io::Result<Vec<String>>>()?;
        let (mut deleted, mut first_error) = (0, None);
        for name in expired(names, newest, self.keep) {
            match dir.remove_regular_file(&name) {
                Ok(true) => deleted += 1,
                Ok(false) => {} // 不是一般檔案，刻意不動
                Err(e) => {
                    first_error.get_or_insert(e);
                }
            }
        }
        match first_error {
            None => Ok(deleted),
            Some(e) => Err(PruneFailed {
                deleted,
                error: e.to_string(),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::fs;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rds-backup-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    #[test]
    fn file_name_has_random_part_and_rejects_bad_tags() {
        assert_eq!(
            file_name(1700000000, 0xab, "user").unwrap(),
            "1700000000-00000000000000ab-user-RustDesk2.toml"
        );
        for bad in ["", "User", "a/b", "..", "a-b", "x\n", "abcdefghijklmnopq"] {
            assert!(file_name(1, 1, bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn os_random_is_not_constant() {
        let a = os_random_u64().unwrap();
        let b = os_random_u64().unwrap();
        assert_ne!(a, b);
    }

    #[test]
    fn writes_unique_backups_in_the_same_second() {
        let dir = temp_dir("unique");
        let w = Writer {
            dir: &dir,
            strict: false,
            now_secs: &|| 42,
            nonce: &os_random_u64,
            keep: MAX_BACKUPS,
        };
        let a = w.write("user", b"A").unwrap();
        let b = w.write("user", b"B").unwrap();
        assert_ne!(a, b);
        assert_eq!(fs::read(&a).unwrap(), b"A");
        assert_eq!(fs::read(&b).unwrap(), b"B");
        assert!(a.starts_with(&dir));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn existing_file_with_the_same_name_is_never_overwritten() {
        let dir = temp_dir("collide");
        let w = Writer {
            dir: &dir,
            strict: false,
            now_secs: &|| 1,
            nonce: &|| Ok(7),
            keep: MAX_BACKUPS,
        };
        let first = w.write("service", b"original").unwrap();
        assert!(w.write("service", b"attacker").is_err());
        assert_eq!(fs::read(&first).unwrap(), b"original");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn random_source_failure_fails_closed() {
        let dir = temp_dir("rng");
        let calls = Cell::new(0);
        let w = Writer {
            dir: &dir,
            strict: false,
            now_secs: &|| 1,
            nonce: &|| {
                calls.set(calls.get() + 1);
                Err("no entropy".into())
            },
            keep: MAX_BACKUPS,
        };
        assert!(w.write("user", b"x").is_err());
        assert!(w.preflight().is_err());
        assert_eq!(calls.get(), 2);
        assert!(!dir.exists(), "亂數失敗時不應建立任何東西");
    }

    #[test]
    fn backup_time_only_accepts_our_own_names() {
        assert_eq!(
            backup_time("1700000000-00000000000000ab-user-RustDesk2.toml"),
            Some(1700000000)
        );
        assert_eq!(
            backup_time(&file_name(5, u64::MAX, "service").unwrap()),
            Some(5)
        );
        assert_eq!(
            backup_time("1700000000-user-RustDesk2.toml"),
            Some(1700000000)
        ); // 舊版格式
        for other in [
            "RustDesk2.toml",
            "-RustDesk2.toml",
            "1-RustDesk2.toml",
            "-user-RustDesk2.toml",
            "1-mine-RustDesk2.toml",
            "+1-user-RustDesk2.toml",
            "1-ab-user-RustDesk2.toml",
            "1-00000000000000AB-user-RustDesk2.toml",
            "1-00000000000000ab-user-RustDesk2.toml.bak",
            "1-00000000000000ab-user-x-RustDesk2.toml",
            "copy of 1-user-RustDesk2.toml",
            "99999999999999999999999-user-RustDesk2.toml",
        ] {
            assert_eq!(backup_time(other), None, "{other}");
        }
    }

    #[test]
    fn expired_keeps_the_newest_and_never_the_file_just_written() {
        let n = |ts: u64| format!("{ts}-user-RustDesk2.toml");
        let names: Vec<String> = [3, 100, 20, 1].map(n).to_vec();
        // 依數字比較時間，不是字串（"100" < "20" < "3"）
        assert_eq!(expired(names.clone(), "new", 3), [n(3), n(1)]);
        // 時鐘倒退：剛寫入的檔案時間最舊也要保留
        assert_eq!(expired(names.clone(), &n(1), 2), [n(20), n(3)]);
        assert_eq!(expired(names.clone(), &n(1), 0).len(), 3);
        assert!(expired(names, &n(1), 20).is_empty());
    }

    fn writer_at<'a>(dir: &'a Path, now: &'a dyn Fn() -> u64, keep: usize) -> Writer<'a> {
        Writer {
            dir,
            strict: false,
            now_secs: now,
            nonce: &os_random_u64,
            keep,
        }
    }

    #[test]
    fn old_backups_are_pruned_after_a_successful_write() {
        let dir = temp_dir("prune");
        fs::create_dir_all(&dir).unwrap();
        for ts in 1..=30 {
            let tag = KNOWN_TAGS[ts % 2];
            fs::write(dir.join(format!("{ts}-{tag}-RustDesk2.toml")), "old").unwrap();
        }
        fs::write(dir.join("notes.txt"), "mine").unwrap();
        // 名稱符合格式但不是一般檔案：不可刪除，也不可影響其他檔案的清理
        fs::create_dir_all(dir.join("0-user-RustDesk2.toml").join("sub")).unwrap();
        let new = writer_at(&dir, &|| 31, MAX_BACKUPS)
            .write("user", b"new")
            .unwrap();

        assert_eq!(fs::read(&new).unwrap(), b"new");
        let mut left: Vec<u64> = fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| {
                let e = e.unwrap();
                let is_file = e.file_type().unwrap().is_file();
                backup_time(&e.file_name().to_string_lossy()).filter(|_| is_file)
            })
            .collect();
        left.sort();
        assert_eq!(left, (12..=31).collect::<Vec<u64>>());
        assert_eq!(left.len(), MAX_BACKUPS);
        assert!(dir.join("notes.txt").exists());
        assert!(dir.join("0-user-RustDesk2.toml").join("sub").is_dir());
        let _ = fs::remove_dir_all(&dir);
    }

    /// 操作紀錄用的份數：只計真的刪掉的，略過的不是一般檔案不算。
    #[test]
    fn prune_reports_how_many_files_were_deleted() {
        let dir = temp_dir("prune-count");
        fs::create_dir_all(&dir).unwrap();
        for ts in 1..=3 {
            fs::write(dir.join(format!("{ts}-user-RustDesk2.toml")), "old").unwrap();
        }
        fs::create_dir_all(dir.join("0-user-RustDesk2.toml")).unwrap();
        let guard = securefs::prepare_private_dir(&dir, false).unwrap();
        let prune = |keep| writer_at(&dir, &|| 9, keep).prune(&guard, "3-user-RustDesk2.toml");
        assert_eq!(prune(2).unwrap(), 1);
        assert_eq!(prune(1).unwrap(), 1);
        assert_eq!(prune(1).unwrap(), 0);
        drop(guard);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn nothing_is_pruned_when_the_write_fails() {
        let dir = temp_dir("prune-fail");
        fs::create_dir_all(&dir).unwrap();
        for ts in 1..=3 {
            fs::write(dir.join(format!("{ts}-user-RustDesk2.toml")), "old").unwrap();
        }
        let w = Writer {
            nonce: &|| Err("no entropy".into()),
            ..writer_at(&dir, &|| 9, 1)
        };
        assert!(w.write("user", b"x").is_err());
        assert!(writer_at(&dir, &|| 9, 1).write("BAD", b"x").is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 刪不掉舊備份（Windows：檔案被其他程式開啟且不允許刪除）時，寫入仍回報成功。
    #[cfg(windows)]
    #[test]
    fn windows_a_locked_old_backup_does_not_fail_the_write() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = temp_dir("prune-locked");
        fs::create_dir_all(&dir).unwrap();
        let old = |ts: u64| dir.join(format!("{ts}-user-RustDesk2.toml"));
        fs::write(old(1), "old").unwrap();
        fs::write(old(2), "old").unwrap();
        let lock = fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1) // 只允許共用讀取
            .open(old(2))
            .unwrap();
        let new = writer_at(&dir, &|| 3, 1).write("user", b"new").unwrap();
        assert!(new.exists());
        assert!(old(2).exists());
        assert!(!old(1).exists(), "其餘的舊備份仍要清理");
        drop(lock);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 名稱符合格式的 symlink：連結與它指向的檔案都不動。
    #[cfg(unix)]
    #[test]
    fn unix_symlinks_are_not_pruned() {
        let dir = temp_dir("prune-link");
        fs::create_dir_all(&dir).unwrap();
        let target = dir.join("target");
        fs::write(&target, "keep").unwrap();
        let link = dir.join("1-user-RustDesk2.toml");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        fs::write(dir.join("2-user-RustDesk2.toml"), "old").unwrap();
        writer_at(&dir, &|| 3, 1).write("user", b"new").unwrap();
        assert!(fs::symlink_metadata(&link).is_ok());
        assert_eq!(fs::read(&target).unwrap(), b"keep");
        assert!(!dir.join("2-user-RustDesk2.toml").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn preflight_creates_the_dir_without_writing_files() {
        let dir = temp_dir("preflight");
        let w = Writer {
            dir: &dir,
            strict: false,
            now_secs: &|| 5,
            nonce: &|| Ok(0xff),
            keep: MAX_BACKUPS,
        };
        w.preflight().unwrap();
        assert!(dir.is_dir());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 0);
        let p = w.write("user", b"x").unwrap();
        assert_eq!(
            p.file_name().unwrap(),
            "5-00000000000000ff-user-RustDesk2.toml"
        );
        let _ = fs::remove_dir_all(&dir);
    }
}
