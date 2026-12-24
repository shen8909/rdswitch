//! 安裝更新的結果紀錄。開始與失敗由指令層記錄；這裡處理行程即將結束、指令層記不到的部分。
//!
//! - Linux、macOS：本程式親自完成安裝，重啟前寫下成功並落盤。
//! - Windows：安裝程式啟動後本程式就得結束，此時還沒安裝，不可記成功。啟動前先留下這次更新的
//!   資料，之後啟動時依實際執行的版本記錄結果。

use crate::logging::{self, Actor, AuditLog, Outcome};
use crate::platform::{self, securefs};
use semver::Version;
use serde::{Deserialize, Serialize};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

/// 與指令層記「開始」、「失敗」用的名稱相同。
pub const ACTION: &str = "update.install";
/// 放在日誌資料夾：提權執行時只有系統管理員可寫入，一般權限的行程無法偽造安裝結果。
const MARKER: &str = "update.pending";
const MAX_VERSION_LEN: usize = 64;
const MAX_ACCOUNT_LEN: usize = 256;
/// `logging::new_correlation_id` 的長度。
const CORRELATION_ID_LEN: usize = 16;

/// 已交給安裝程式、結果還不知道的更新。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Handover {
    /// 目標版本。
    version: String,
    /// 「開始」紀錄的 correlation ID。
    correlation_id: String,
    /// 開始更新的人；確認結果時執行本程式的可能是別人。
    actor: Actor,
}

impl Handover {
    fn new(version: &str) -> Self {
        Handover {
            version: version.to_string(),
            correlation_id: logging::current_id().unwrap_or_else(logging::new_correlation_id),
            actor: logging::current_actor(),
        }
    }

    /// 檢查各欄位的格式，通過時回傳目標版本。存檔與讀檔都要通過。
    fn target(&self) -> io::Result<Version> {
        let id_ok = self.correlation_id.len() == CORRELATION_ID_LEN
            && self.correlation_id.bytes().all(|b| b.is_ascii_hexdigit());
        let account_ok = |account: &str| {
            !account.is_empty()
                && account.len() <= MAX_ACCOUNT_LEN
                && !account.chars().any(char::is_control)
        };
        let actor_ok = account_ok(&self.actor.account)
            && self.actor.session_account.as_deref().is_none_or(account_ok);
        Version::parse(&self.version)
            .ok()
            .filter(|_| id_ok && actor_ok && self.version.len() <= MAX_VERSION_LEN)
            .ok_or_else(invalid_data)
    }
}

fn invalid_data() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid pending update record")
}

pub trait PendingStore {
    /// 取代先前保存的內容。
    fn save(&self, handover: &Handover) -> io::Result<()>;
    /// 沒有時回傳 `None`；內容無法辨識時回傳 `InvalidData`。
    fn load(&self) -> io::Result<Option<Handover>>;
    /// 本來就沒有也算成功。
    fn clear(&self) -> io::Result<()>;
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

    fn open_dir(&self) -> io::Result<securefs::SecureDir> {
        securefs::prepare_private_dir(&self.dir, self.strict)
    }
}

fn ignore_missing(result: io::Result<()>) -> io::Result<()> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// 寫入失敗時以 `discard` 移除寫到一半的檔案；回傳寫入的錯誤。
fn write_or_discard(
    write: impl FnOnce() -> io::Result<()>,
    discard: impl FnOnce() -> io::Result<()>,
) -> io::Result<()> {
    write().inspect_err(|_| {
        if let Err(e) = discard() {
            logging::warn("updater", &format!("無法移除寫到一半的更新紀錄：{e}"));
        }
    })
}

impl PendingStore for FileStore {
    fn save(&self, handover: &Handover) -> io::Result<()> {
        handover.target()?;
        let data = serde_json::to_vec(handover).map_err(io::Error::other)?;
        let dir = self.open_dir()?;
        ignore_missing(dir.remove_file(MARKER))?;
        let file = dir.create_private_file(MARKER)?;
        write_or_discard(
            // 檔案在寫完後就關閉，Windows 才刪得掉
            move || {
                let mut file = file;
                file.write_all(&data)?;
                file.sync_all()
            },
            || dir.remove_file(MARKER),
        )
    }

    fn load(&self) -> io::Result<Option<Handover>> {
        let data = match securefs::read_no_follow(&self.dir.join(MARKER), self.strict) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            other => other?,
        };
        let handover: Handover = serde_json::from_slice(&data).map_err(|_| invalid_data())?;
        handover.target()?;
        Ok(Some(handover))
    }

    fn clear(&self) -> io::Result<()> {
        ignore_missing(self.open_dir()?.remove_file(MARKER))
    }
}

/// 正在下載、還沒有結果的更新。指令層等不到下載結束時（程式結束），由這裡補記。
pub struct Downloading(Mutex<Option<Handover>>);

impl Downloading {
    pub const fn new() -> Self {
        Downloading(Mutex::new(None))
    }

    fn slot(&self) -> MutexGuard<'_, Option<Handover>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 開始下載；沿用目前範圍的 correlation ID。
    pub fn begin(&self, version: &str) {
        *self.slot() = Some(Handover::new(version));
    }

    /// 即將開始安裝。回傳 false 表示已由 `interrupted` 記下結果，不可再安裝。
    pub fn end(&self) -> bool {
        self.slot().take().is_some()
    }

    /// 呼叫端已記下 `correlation_id` 那次更新的結果。別次更新的紀錄保留。
    pub fn recorded(&self, correlation_id: &str) {
        self.slot()
            .take_if(|handover| handover.correlation_id == correlation_id);
    }

    /// 程式即將結束：還在下載的更新沒有安裝，記為失敗。沒有時什麼都不做。
    pub fn interrupted(&self, log: &dyn AuditLog) {
        let Some(handover) = self.slot().take() else {
            return;
        };
        logging::in_scope(&handover.correlation_id, || {
            log.audit_as(&handover.actor, ACTION, &handover.version, Outcome::Failure);
            logging::warn("updater", "程式在下載更新途中結束，更新沒有安裝");
            log.sync();
        });
    }
}

/// 本程式完成了安裝，即將重啟。
pub fn installed(log: &dyn AuditLog, version: &str) {
    log.audit(ACTION, version, Outcome::Success);
    log.sync();
}

/// 即將啟動安裝程式，本程式隨後結束。保存這次更新，並讓已寫出的紀錄落盤。
/// 保存失敗只影響結果紀錄，不擋住更新。回傳先前尚未確認的更新，供 `withdraw` 放回。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn handing_over(
    log: &dyn AuditLog,
    store: &dyn PendingStore,
    version: &str,
) -> Option<Handover> {
    // 讀不到就當作沒有
    let previous = store.load().ok().flatten();
    if let Err(e) = store.save(&Handover::new(version)) {
        logging::warn(
            "updater",
            &format!("無法保存待確認的更新，安裝結果將不會記錄：{e}"),
        );
    }
    log.sync();
    previous
}

/// 安裝程式沒有啟動（失敗由指令層記錄）：撤掉這次保存的內容。先前的安裝程式可能還在執行
/// （這正是啟動失敗的原因之一），它的紀錄要放回去。
#[cfg_attr(not(windows), allow(dead_code))]
pub fn withdraw(store: &dyn PendingStore, previous: Option<Handover>) {
    let restored = match previous {
        Some(handover) => store.save(&handover),
        None => store.clear(),
    };
    if let Err(e) = restored {
        logging::warn("updater", &format!("無法撤銷待確認的更新：{e}"));
    }
}

/// 啟動時呼叫：上次交給安裝程式的更新，依目前實際執行的版本 `running` 記錄結果。
/// 版本還是舊的而 `installer_running` 成立時，先不下結論，留到下次啟動。
pub fn confirm(
    log: &dyn AuditLog,
    store: &dyn PendingStore,
    running: &Version,
    installer_running: &dyn Fn() -> bool,
) {
    let loaded = store.load().and_then(|found| {
        let Some(handover) = found else {
            return Ok(None);
        };
        let target = handover.target()?;
        Ok(Some((handover, target)))
    });
    let (handover, target) = match loaded {
        Ok(Some(found)) => found,
        Ok(None) => return,
        Err(e) => {
            logging::warn("updater", &format!("無法確認上次更新的結果：{e}"));
            // 無法辨識的內容留著也沒用；讀取失敗則下次再試
            if e.kind() == io::ErrorKind::InvalidData {
                clear(store);
            }
            return;
        }
    };
    let outcome = match running.cmp_precedence(&target) {
        std::cmp::Ordering::Equal => Outcome::Success,
        // 之後又換過版本，看不出這次有沒有裝成功
        std::cmp::Ordering::Greater => Outcome::Unknown,
        std::cmp::Ordering::Less if installer_running() => {
            logging::info("updater", "安裝程式可能仍在執行，下次啟動再確認更新結果");
            return;
        }
        std::cmp::Ordering::Less => Outcome::Failure,
    };
    // 刪不掉也照記：寧可下次重複（correlation ID 相同可辨識），不可漏記
    clear(store);
    logging::in_scope(&handover.correlation_id, || {
        log.audit_as(&handover.actor, ACTION, &handover.version, outcome);
        if outcome != Outcome::Success {
            logging::warn(
                "updater",
                &format!("更新到 {target} 未確認成功，目前版本為 {running}"),
            );
        }
        log.sync();
    });
}

fn clear(store: &dyn PendingStore) {
    if let Err(e) = store.clear() {
        logging::warn("updater", &format!("無法移除待確認的更新紀錄：{e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    const ID: &str = "0123456789abcdef";

    fn actor(account: &str, session_account: Option<&str>) -> Actor {
        Actor {
            account: account.into(),
            session_account: session_account.map(Into::into),
        }
    }

    #[derive(Default)]
    struct Journal(RefCell<Vec<String>>);

    impl AuditLog for Journal {
        fn audit(&self, action: &str, target: &str, result: Outcome) {
            self.audit_as(&actor("self", None), action, target, result);
        }

        fn audit_as(&self, actor: &Actor, action: &str, target: &str, result: Outcome) {
            let id = logging::current_id().unwrap_or_default();
            let account = match &actor.session_account {
                Some(session) => format!("{} ({session})", actor.account),
                None => actor.account.clone(),
            };
            let line = format!("{account} {action} {target} {result:?} {id}");
            self.0.borrow_mut().push(line.trim_end().to_string());
        }

        fn sync(&self) {
            self.0.borrow_mut().push("sync".into());
        }
    }

    /// 可指定哪個動作失敗的儲存。
    #[derive(Default)]
    struct Memory {
        value: RefCell<Option<Handover>>,
        save_fails: bool,
        clear_fails: bool,
    }

    impl PendingStore for Memory {
        fn save(&self, handover: &Handover) -> io::Result<()> {
            if self.save_fails {
                return Err(io::Error::other("disk full"));
            }
            *self.value.borrow_mut() = Some(handover.clone());
            Ok(())
        }

        fn load(&self) -> io::Result<Option<Handover>> {
            Ok(self.value.borrow().clone())
        }

        fn clear(&self) -> io::Result<()> {
            if self.clear_fails {
                return Err(io::Error::other("locked"));
            }
            *self.value.borrow_mut() = None;
            Ok(())
        }
    }

    fn handover(version: &str) -> Handover {
        Handover {
            version: version.into(),
            correlation_id: ID.into(),
            actor: actor("PC\\starter", Some("PC\\signed-in")),
        }
    }

    fn file_store(dir: &tempfile::TempDir) -> FileStore {
        FileStore {
            dir: dir.path().join("logs"),
            strict: false,
        }
    }

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn start(store: &dyn PendingStore, running: &str, installer_running: bool) -> Vec<String> {
        let log = Journal::default();
        confirm(&log, store, &version(running), &|| installer_running);
        log.0.into_inner()
    }

    fn recorded(result: &str) -> Vec<String> {
        vec![
            format!("PC\\starter (PC\\signed-in) update.install 1.10.0 {result} {ID}"),
            "sync".into(),
        ]
    }

    #[test]
    fn a_completed_installation_is_recorded_then_synced() {
        let log = Journal::default();
        installed(&log, "1.2.0");
        assert_eq!(
            *log.0.borrow(),
            ["self update.install 1.2.0 Success", "sync"]
        );
    }

    #[test]
    fn a_download_cut_short_by_exit_is_recorded_once() {
        let (log, downloading) = (Journal::default(), Downloading::new());
        logging::in_scope(ID, || downloading.begin("1.10.0"));
        downloading.interrupted(&log);
        downloading.interrupted(&log);
        assert!(!downloading.end());
        let lines = log.0.into_inner();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].ends_with(&format!("update.install 1.10.0 Failure {ID}")));
        assert_eq!(lines[1], "sync");
    }

    /// 同時按第二次而被拒絕時，第一次的下載仍在進行。
    #[test]
    fn only_the_recorded_update_is_forgotten() {
        let (log, downloading) = (Journal::default(), Downloading::new());
        logging::in_scope(ID, || downloading.begin("1.10.0"));
        downloading.recorded("fedcba9876543210");
        downloading.interrupted(&log);
        assert_eq!(log.0.borrow().len(), 2);

        logging::in_scope(ID, || downloading.begin("1.10.0"));
        downloading.recorded(ID);
        assert!(!downloading.end());
    }

    #[test]
    fn a_finished_download_leaves_nothing_to_record() {
        let (log, downloading) = (Journal::default(), Downloading::new());
        downloading.begin("1.10.0");
        assert!(downloading.end());
        downloading.interrupted(&log);
        assert!(log.0.into_inner().is_empty());
    }

    /// 安裝程式還沒裝完，本程式就結束了：這時不可有任何結果紀錄。
    #[test]
    fn handing_over_keeps_the_id_and_actor_without_recording_a_result() {
        let dir = tempfile::tempdir().unwrap();
        let (log, store) = (Journal::default(), file_store(&dir));
        let previous = logging::in_scope(ID, || handing_over(&log, &store, "1.10.0"));
        assert_eq!(previous, None);
        assert_eq!(*log.0.borrow(), ["sync"]);
        let saved = store.load().unwrap().unwrap();
        assert_eq!(saved.correlation_id, ID);
        assert_eq!(saved.actor, logging::current_actor());
    }

    #[test]
    fn a_later_start_records_the_result_once() {
        for (running, result) in [
            ("1.10.0", "Success"),
            // 版本要按數字比較，1.9.0 比 1.10.0 舊
            ("1.9.0", "Failure"),
            ("1.11.0", "Unknown"),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let store = file_store(&dir);
            store.save(&handover("1.10.0")).unwrap();
            assert_eq!(start(&store, running, false), recorded(result));
            assert!(start(&store, running, false).is_empty());
        }
    }

    /// Linux、macOS 沒有「登入帳號」這種區別。
    #[test]
    fn an_actor_without_a_session_account_survives_the_restart() {
        let dir = tempfile::tempdir().unwrap();
        let store = file_store(&dir);
        let saved = Handover {
            actor: actor("uid:1000", None),
            ..handover("1.10.0")
        };
        store.save(&saved).unwrap();
        assert_eq!(store.load().unwrap(), Some(saved));
    }

    #[test]
    fn reopening_the_old_version_during_the_installation_decides_nothing() {
        let store = Memory::default();
        store.save(&handover("1.10.0")).unwrap();
        assert!(start(&store, "1.9.0", true).is_empty());
        // 安裝完成後由安裝程式啟動新版，此時它可能還沒結束
        assert_eq!(start(&store, "1.10.0", true), recorded("Success"));
    }

    #[test]
    fn a_failed_save_does_not_block_the_update() {
        let (log, store) = (
            Journal::default(),
            Memory {
                save_fails: true,
                ..Memory::default()
            },
        );
        assert_eq!(handing_over(&log, &store, "1.10.0"), None);
        assert_eq!(*log.0.borrow(), ["sync"]);

        // 實際的檔案儲存：日誌資料夾的位置被一個檔案占住
        let dir = tempfile::tempdir().unwrap();
        let blocked = file_store(&dir);
        std::fs::write(&blocked.dir, b"not a folder").unwrap();
        assert!(blocked.save(&handover("1.10.0")).is_err());
        handing_over(&log, &blocked, "1.10.0");
    }

    #[test]
    fn a_failed_removal_still_records_the_result() {
        let store = Memory {
            clear_fails: true,
            ..Memory::default()
        };
        store.save(&handover("1.10.0")).unwrap();
        assert_eq!(start(&store, "1.10.0", false), recorded("Success"));
        withdraw(&store, None);
        assert!(store.load().unwrap().is_some());
    }

    #[test]
    fn a_failed_write_discards_the_partial_file() {
        let discarded = RefCell::new(0);
        let failing = || Err(io::Error::other("disk full"));
        for discard_result in [true, false] {
            let error = write_or_discard(failing, || {
                *discarded.borrow_mut() += 1;
                if discard_result {
                    Ok(())
                } else {
                    Err(io::Error::other("locked"))
                }
            })
            .unwrap_err();
            assert_eq!(error.to_string(), "disk full");
        }
        assert_eq!(*discarded.borrow(), 2);
        write_or_discard(|| Ok(()), || panic!("寫入成功不可刪除")).unwrap();
    }

    #[test]
    fn a_launch_failure_restores_what_was_pending_before() {
        let (log, store) = (Journal::default(), Memory::default());
        let previous = handing_over(&log, &store, "1.10.0");
        withdraw(&store, previous);
        assert_eq!(store.load().unwrap(), None);

        store.save(&handover("1.10.0")).unwrap();
        let previous = handing_over(&log, &store, "1.11.0");
        withdraw(&store, previous);
        assert_eq!(store.load().unwrap(), Some(handover("1.10.0")));
    }

    #[test]
    fn unexpected_content_is_rejected_and_removed() {
        let dir = tempfile::tempdir().unwrap();
        let store = file_store(&dir);
        let good = handover("1.10.0");
        for bad in [
            handover("1.10.0\nforged"),
            Handover {
                correlation_id: "forged".into(),
                ..good.clone()
            },
            Handover {
                actor: actor("a\nb", None),
                ..good.clone()
            },
            Handover {
                actor: actor(&"a".repeat(MAX_ACCOUNT_LEN + 1), None),
                ..good.clone()
            },
            Handover {
                actor: actor("a", Some("a\nb")),
                ..good.clone()
            },
            Handover {
                actor: actor("a", Some("")),
                ..good.clone()
            },
        ] {
            assert!(store.save(&bad).is_err(), "{bad:?}");
            store.save(&good).unwrap();
            std::fs::write(store.dir.join(MARKER), serde_json::to_vec(&bad).unwrap()).unwrap();
            assert!(start(&store, "1.10.0", false).is_empty(), "{bad:?}");
            assert_eq!(store.load().unwrap(), None);
        }
    }
}
