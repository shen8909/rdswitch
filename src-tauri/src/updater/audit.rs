//! 安裝更新的結果紀錄。開始與失敗由指令層記錄；這裡處理行程即將結束、指令層記不到的部分。
//!
//! - Linux、macOS：本程式親自完成安裝，重啟前寫下成功並落盤。
//! - Windows：安裝程式啟動後本程式就得結束，此時還沒安裝，不可記成功。啟動前先留下目標版本，
//!   下次啟動時依實際執行的版本記錄成功或失敗。

use crate::logging::{self, AuditLog, Outcome};
use crate::platform::{self, securefs};
use std::io::{self, Write};
use std::path::PathBuf;

const ACTION: &str = "update.install";
/// 放在日誌資料夾：提權執行時只有系統管理員可寫入，一般權限的行程無法偽造安裝結果。
const MARKER: &str = "update.pending";
const MAX_VERSION_LEN: usize = 64;

/// 已交給安裝程式、結果還不知道的版本。
pub trait PendingStore {
    fn save(&self, version: &str) -> io::Result<()>;
    /// 讀出並移除；沒有時回傳 `None`。
    fn take(&self) -> io::Result<Option<String>>;
}

/// 以一個小檔案保存。
pub struct FileStore {
    dir: PathBuf,
    /// 是否要以嚴格模式檢查路徑，見 `platform::log_dir`。
    strict: bool,
}

impl FileStore {
    pub fn in_log_dir() -> Self {
        let (dir, strict) = platform::log_dir();
        FileStore { dir, strict }
    }
}

/// 只接受版本字串會用到的字元。
fn is_version(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= MAX_VERSION_LEN
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'+' | b'-'))
}

fn invalid_version() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "not a version string")
}

impl PendingStore for FileStore {
    fn save(&self, version: &str) -> io::Result<()> {
        if !is_version(version) {
            return Err(invalid_version());
        }
        let dir = securefs::prepare_private_dir(&self.dir, self.strict)?;
        match dir.remove_file(MARKER) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let mut file = dir.create_private_file(MARKER)?;
        file.write_all(version.as_bytes())?;
        file.sync_all()
    }

    fn take(&self) -> io::Result<Option<String>> {
        let read = securefs::read_no_follow(&self.dir.join(MARKER), self.strict);
        if matches!(&read, Err(e) if e.kind() == io::ErrorKind::NotFound) {
            return Ok(None);
        }
        // 內容有問題也要移除，否則每次啟動都重複回報
        securefs::prepare_private_dir(&self.dir, self.strict)?.remove_file(MARKER)?;
        String::from_utf8(read?)
            .ok()
            .filter(|v| is_version(v))
            .map(Some)
            .ok_or_else(invalid_version)
    }
}

/// 本程式完成了安裝，即將重啟。
pub fn installed(log: &dyn AuditLog, version: &str) {
    log.audit(ACTION, version, Outcome::Success);
    log.sync();
}

/// 即將啟動安裝程式，本程式隨後結束。留下目標版本，並讓已寫出的紀錄落盤。
/// 留不下來只影響結果紀錄，不擋住更新。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn handing_over(log: &dyn AuditLog, store: &dyn PendingStore, version: &str) {
    if let Err(e) = store.save(version) {
        logging::warn(
            "updater",
            &format!("無法保存待確認的更新版本，安裝結果將不會記錄：{e}"),
        );
    }
    log.sync();
}

/// 安裝程式沒有啟動：撤掉待確認的版本（失敗由指令層記錄）。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn withdraw(store: &dyn PendingStore) {
    if let Err(e) = store.take() {
        logging::warn("updater", &format!("無法清除待確認的更新版本：{e}"));
    }
}

/// 啟動時呼叫：上次交給安裝程式的更新，依目前實際執行的版本 `running` 記錄結果。
pub fn confirm(log: &dyn AuditLog, store: &dyn PendingStore, running: &str) {
    let expected = match store.take() {
        Ok(Some(version)) => version,
        Ok(None) => return,
        Err(e) => {
            logging::warn("updater", &format!("無法確認上次更新的結果：{e}"));
            return;
        }
    };
    logging::in_scope(&logging::new_correlation_id(), || {
        if expected == running {
            log.audit(ACTION, &expected, Outcome::Success);
        } else {
            log.audit(ACTION, &expected, Outcome::Failure);
            logging::error(
                "updater",
                &format!("更新到 {expected} 沒有完成，目前版本仍為 {running}"),
            );
        }
        log.sync();
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Default)]
    struct Journal(RefCell<Vec<String>>);

    impl AuditLog for Journal {
        fn audit(&self, action: &str, target: &str, result: Outcome) {
            let line = format!("{action} {target} {result:?}");
            self.0.borrow_mut().push(line);
        }

        fn sync(&self) {
            self.0.borrow_mut().push("sync".into());
        }
    }

    fn store(dir: &tempfile::TempDir) -> FileStore {
        FileStore {
            dir: dir.path().join("logs"),
            strict: false,
        }
    }

    #[test]
    fn a_completed_installation_is_recorded_then_synced() {
        let log = Journal::default();
        installed(&log, "1.2.0");
        assert_eq!(*log.0.borrow(), ["update.install 1.2.0 Success", "sync"]);
    }

    /// 安裝程式還沒裝完，本程式就結束了：這時不可有任何結果紀錄。
    #[test]
    fn handing_over_to_the_installer_records_no_result() {
        let dir = tempfile::tempdir().unwrap();
        let log = Journal::default();
        handing_over(&log, &store(&dir), "1.2.0");
        assert_eq!(*log.0.borrow(), ["sync"]);
    }

    #[test]
    fn the_next_start_records_what_actually_happened_once() {
        for (running, result) in [("1.2.0", "Success"), ("1.1.0", "Failure")] {
            let dir = tempfile::tempdir().unwrap();
            let (log, store) = (Journal::default(), store(&dir));
            store.save("1.2.0").unwrap();
            confirm(&log, &store, running);
            confirm(&log, &store, running);
            assert_eq!(
                *log.0.borrow(),
                [format!("update.install 1.2.0 {result}"), "sync".into()]
            );
        }
    }

    #[test]
    fn nothing_is_recorded_without_a_pending_update() {
        let dir = tempfile::tempdir().unwrap();
        let (log, store) = (Journal::default(), store(&dir));
        confirm(&log, &store, "1.2.0");
        store.save("1.2.0").unwrap();
        withdraw(&store);
        confirm(&log, &store, "1.2.0");
        assert!(log.0.borrow().is_empty());
    }

    #[test]
    fn a_later_save_replaces_the_earlier_one() {
        let dir = tempfile::tempdir().unwrap();
        let store = store(&dir);
        store.save("1.2.0").unwrap();
        store.save("1.3.0").unwrap();
        assert_eq!(store.take().unwrap().as_deref(), Some("1.3.0"));
    }

    #[test]
    fn unexpected_content_is_rejected_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let (log, store) = (Journal::default(), store(&dir));
        assert!(store.save("1.2.0\nforged").is_err());
        store.save("1.2.0").unwrap();
        std::fs::write(store.dir.join(MARKER), "x".repeat(MAX_VERSION_LEN + 1)).unwrap();
        confirm(&log, &store, "1.2.0");
        assert!(log.0.borrow().is_empty());
        assert_eq!(store.take().unwrap(), None);
    }
}
