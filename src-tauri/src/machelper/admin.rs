//! 需要管理員授權的操作：安裝、核准、移除、解除安裝。
//!
//! 這些指令都帶參數，免密碼規則（只允許不帶參數）到不了這裡。
//!
//! 順序：安裝時 sudoers 規則最後才寫入，解除安裝時最先刪除。中途失敗最多留下沒有人能
//! 免密碼執行的檔案，不會出現「規則存在、但小工具或清單還沒準備好」的狀態。

use super::approved::{self, ApprovedList};
use super::fault::{Code, Fault};
use super::paths;
use super::ports::{InstallFiles, SudoersCheck};
use super::request::Uid;
use super::server::{Server, ServerId};
use super::switch::lock_fault;
use std::cell::RefCell;
use std::io;

/// 小工具執行檔的大小上限。
const MAX_HELPER: u64 = 32 * 1024 * 1024;
const HELPER_MODE: u32 = 0o755;
const SUDOERS_MODE: u32 = 0o440;
const DATA_DIR_MODE: u32 = 0o755;
const BACKUP_DIR_MODE: u32 = 0o700;

/// 安裝時對核准清單做了什麼，讓介面能提醒使用者重新核准。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListOutcome {
    /// 沿用同一位使用者原有的清單。
    Kept,
    /// 建立新的清單。
    Created,
    /// 原有的清單損毀或屬於其他使用者，已改為新的清單。
    Reset,
}

/// 免密碼規則。結尾的 `""` 代表不可帶任何參數；`#<uid>` 直接指定使用者，不受改名影響。
pub fn sudoers_rule(uid: Uid) -> String {
    format!(
        "# Managed by rdswitch. See docs/adr/0001 in the rdswitch repository.\n\
         #{uid} ALL=(root) NOPASSWD: {} \"\"\n",
        paths::HELPER
    )
}

pub struct Admin<'a> {
    pub files: &'a dyn InstallFiles,
    pub sudoers: &'a dyn SudoersCheck,
}

impl Admin<'_> {
    /// 安裝或升級，並允許 `uid` 免密碼切換。
    pub fn install(&self, uid: Uid) -> Result<ListOutcome, Fault> {
        let step = |what| Fault::io(Code::InstallFailed, what);
        let helper = self
            .files
            .read(paths::HELPER_STAGED, MAX_HELPER)
            .map_err(Fault::io(Code::StagedInvalid, "read staged helper"))?
            .filter(|data| !data.is_empty())
            .ok_or_else(|| Fault::new(Code::StagedInvalid, "staged helper is missing or empty"))?;
        self.files
            .ensure_dir(paths::DATA_DIR, DATA_DIR_MODE)
            .map_err(step("create data directory"))?;
        self.files
            .ensure_dir(paths::BACKUP_DIR, BACKUP_DIR_MODE)
            .map_err(step("create backup directory"))?;
        let _lock = self.files.lock(paths::LOCK).map_err(lock_fault)?;

        self.files
            .write(paths::HELPER, &helper, HELPER_MODE)
            .map_err(step("install helper"))?;
        let outcome = self.prepare_list(uid)?;
        self.install_rule(uid)?;
        self.files
            .remove(paths::HELPER_STAGED)
            .map_err(step("remove staged helper"))?;
        Ok(outcome)
    }

    /// 官方預設在安裝時一併核准；同一位使用者先前核准的項目保留。
    fn prepare_list(&self, uid: Uid) -> Result<ListOutcome, Fault> {
        let fresh = || ApprovedList::new(uid);
        let (mut list, outcome) = match approved::load(self.files) {
            Ok(list) if list.uid() == uid => (list, ListOutcome::Kept),
            Ok(_) => (fresh(), ListOutcome::Reset),
            Err(f) if f.code == Code::NotInstalled => (fresh(), ListOutcome::Created),
            Err(_) => (fresh(), ListOutcome::Reset),
        };
        list.add(Server::official_default())?;
        approved::save(self.files, &list)?;
        Ok(outcome)
    }

    /// 語法檢查通過才會取代正式檔案：損毀的 sudoers 檔可能讓整台電腦的 sudo 無法使用。
    fn install_rule(&self, uid: Uid) -> Result<(), Fault> {
        let rejected = RefCell::new(None);
        let result = self.files.write_checked(
            paths::SUDOERS,
            sudoers_rule(uid).as_bytes(),
            SUDOERS_MODE,
            &|tmp| {
                self.sudoers.check(tmp).inspect_err(|e| {
                    *rejected.borrow_mut() = Some(e.to_string());
                })
            },
        );
        result.map_err(|e| match rejected.into_inner() {
            Some(why) => Fault::new(Code::SudoersRejected, format!("visudo: {why}")),
            None => Fault::new(Code::InstallFailed, format!("install sudoers rule: {e}")),
        })
    }

    /// 核准一組伺服器設定，回傳它的 ID。
    pub fn approve(&self, server: Server) -> Result<ServerId, Fault> {
        let _lock = self.files.lock(paths::LOCK).map_err(lock_fault)?;
        let mut list = approved::load(self.files)?;
        let id = server.id();
        list.add(server)?;
        approved::save(self.files, &list)?;
        Ok(id)
    }

    /// 取消核准。
    pub fn remove(&self, id: &ServerId) -> Result<(), Fault> {
        let _lock = self.files.lock(paths::LOCK).map_err(lock_fault)?;
        let mut list = approved::load(self.files)?;
        list.remove(id)?;
        approved::save(self.files, &list)
    }

    /// 移除小工具建立的所有東西（含設定檔備份，其中可能有敏感選項）。可重複執行；
    /// 某一項失敗仍繼續其餘項目，最後回報第一個錯誤。
    pub fn uninstall(&self) -> Result<(), Fault> {
        // 切換進行中就不移除；資料夾已不存在（重複執行）則不需要鎖
        let _lock = match self.files.lock(paths::LOCK) {
            Ok(held) => Some(held),
            Err(e) if e.kind() == io::ErrorKind::NotFound => None,
            Err(e) => return Err(lock_fault(e)),
        };
        let mut first = None;
        let mut note = |what: &str, r: io::Result<()>| {
            if let Err(e) = r {
                first.get_or_insert_with(|| {
                    Fault::new(Code::UninstallFailed, format!("remove {what}: {e}"))
                });
            }
        };
        for path in [
            paths::SUDOERS,
            paths::HELPER,
            paths::HELPER_STAGED,
            paths::APPROVED,
        ] {
            note(path, self.files.remove(path));
        }
        match self.files.list(paths::BACKUP_DIR) {
            Ok(names) => {
                for name in names {
                    let path = format!("{}/{name}", paths::BACKUP_DIR);
                    note(&path, self.files.remove(&path));
                }
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => note(paths::BACKUP_DIR, Err(e)),
        }
        note(paths::BACKUP_DIR, self.files.remove_dir(paths::BACKUP_DIR));
        note(paths::LOCK, self.files.remove(paths::LOCK));
        note(paths::DATA_DIR, self.files.remove_dir(paths::DATA_DIR));
        first.map_or(Ok(()), Err)
    }
}

#[cfg(test)]
mod tests {
    use super::super::ports::RootFiles;
    use super::super::testkit::{server, uid, FakeSystem};
    use super::*;

    fn admin(sys: &FakeSystem) -> Admin<'_> {
        Admin {
            files: sys,
            sudoers: sys,
        }
    }

    fn staged() -> FakeSystem {
        let sys = FakeSystem::macos();
        sys.put(paths::HELPER_STAGED, b"helper v1");
        sys
    }

    #[test]
    fn rule_allows_one_user_and_no_arguments() {
        let text = sudoers_rule(uid());
        let rules: Vec<&str> = text.lines().filter(|l| !l.starts_with("# ")).collect();
        assert_eq!(
            rules,
            [r##"#501 ALL=(root) NOPASSWD: /Library/PrivilegedHelperTools/rdswitch-helper """##]
        );
        assert!(text.ends_with('\n'));
        assert!(text.is_ascii());
    }

    #[test]
    fn install_without_a_staged_helper_changes_nothing() {
        let sys = FakeSystem::macos();
        assert_eq!(
            admin(&sys).install(uid()).unwrap_err().code,
            Code::StagedInvalid
        );
        sys.put(paths::HELPER_STAGED, b"");
        assert_eq!(
            admin(&sys).install(uid()).unwrap_err().code,
            Code::StagedInvalid
        );
        // 檔案層拒絕（例如不是 root 擁有）
        let sys = staged();
        sys.fail_always(&format!("read {}", paths::HELPER_STAGED));
        assert_eq!(
            admin(&sys).install(uid()).unwrap_err().code,
            Code::StagedInvalid
        );
        assert_eq!(sys.changes(), Vec::<String>::new());
    }

    #[test]
    fn a_rejected_rule_is_never_installed() {
        let sys = staged();
        sys.fail_always("visudo");
        assert_eq!(
            admin(&sys).install(uid()).unwrap_err().code,
            Code::SudoersRejected
        );
        assert_eq!(sys.get(paths::SUDOERS), None);
    }

    /// 任何一步失敗，規則都不可存在（除非失敗發生在規則寫入之後）。
    #[test]
    fn a_failed_install_does_not_leave_a_rule_without_a_helper() {
        let clean = staged();
        admin(&clean).install(uid()).unwrap();
        for n in 0..clean.event_count() {
            let sys = staged();
            sys.fail_nth(n, false);
            // 唯一不算失敗的是讀不到原有的清單：改用新的清單（核准的項目只會變少）
            if let Ok(outcome) = admin(&sys).install(uid()) {
                assert_eq!(outcome, ListOutcome::Reset, "第 {n} 步");
            }
            if sys.get(paths::SUDOERS).is_some() {
                assert!(sys.get(paths::HELPER).is_some(), "第 {n} 步");
                assert!(approved::load(&sys).is_ok(), "第 {n} 步");
            }
        }
    }

    #[test]
    fn install_writes_the_rule_last() {
        let sys = staged();
        assert_eq!(admin(&sys).install(uid()).unwrap(), ListOutcome::Created);
        assert_eq!(
            sys.changes(),
            [
                format!("mkdir {} 755", paths::DATA_DIR),
                format!("mkdir {} 700", paths::BACKUP_DIR),
                format!("write {} 755", paths::HELPER),
                format!("write {} 644", paths::APPROVED),
                format!("write {} 440", paths::SUDOERS),
                format!("remove {}", paths::HELPER_STAGED),
            ]
        );
        assert_eq!(
            sys.get(paths::HELPER).as_deref(),
            Some(b"helper v1".as_slice())
        );
        assert_eq!(sys.mode(paths::SUDOERS), Some(0o440));
        let list = approved::load(&sys).unwrap();
        assert!(list.find(&Server::official_default().id()).is_some());
    }

    #[test]
    fn upgrade_keeps_approvals_of_the_same_user_only() {
        let extra = server("192.0.2.10:21116");
        let sys = staged();
        admin(&sys).install(uid()).unwrap();
        admin(&sys).approve(extra.clone()).unwrap();

        sys.put(paths::HELPER_STAGED, b"helper v2");
        assert_eq!(admin(&sys).install(uid()).unwrap(), ListOutcome::Kept);
        assert!(approved::load(&sys).unwrap().find(&extra.id()).is_some());

        sys.put(paths::HELPER_STAGED, b"helper v2");
        let other = Uid::new(502).unwrap();
        assert_eq!(admin(&sys).install(other).unwrap(), ListOutcome::Reset);
        let list = approved::load(&sys).unwrap();
        assert_eq!(list.uid(), other);
        assert!(list.find(&extra.id()).is_none());
    }

    #[test]
    fn install_repairs_a_broken_list() {
        let sys = staged();
        admin(&sys).install(uid()).unwrap();
        sys.put(paths::APPROVED, b"broken");
        sys.put(paths::HELPER_STAGED, b"helper v2");
        assert_eq!(admin(&sys).install(uid()).unwrap(), ListOutcome::Reset);
        assert_eq!(approved::load(&sys).unwrap(), ApprovedList::new(uid()));
    }

    #[test]
    fn approve_and_remove_reject_bad_states() {
        let id = server("rs.example.com").id();
        let sys = FakeSystem::macos();
        let approve = |sys: &FakeSystem| admin(sys).approve(server("rs.example.com"));
        assert_eq!(approve(&sys).unwrap_err().code, Code::NotInstalled);
        assert_eq!(
            admin(&sys).remove(&id).unwrap_err().code,
            Code::NotInstalled
        );

        let sys = FakeSystem::installed(&[]);
        assert_eq!(admin(&sys).remove(&id).unwrap_err().code, Code::NotApproved);
        let held = sys.lock(paths::LOCK).unwrap();
        assert_eq!(approve(&sys).unwrap_err().code, Code::Busy);
        assert_eq!(admin(&sys).remove(&id).unwrap_err().code, Code::Busy);
        drop(held);
        // 損毀的清單不可被默默覆蓋
        sys.put(paths::APPROVED, b"broken");
        assert_eq!(approve(&sys).unwrap_err().code, Code::ListInvalid);
        assert_eq!(
            sys.get(paths::APPROVED).as_deref(),
            Some(b"broken".as_slice())
        );
    }

    #[test]
    fn approve_then_remove() {
        let sys = FakeSystem::installed(&[]);
        let id = admin(&sys).approve(server("rs.example.com")).unwrap();
        assert!(approved::load(&sys).unwrap().find(&id).is_some());
        admin(&sys).remove(&id).unwrap();
        assert!(approved::load(&sys).unwrap().find(&id).is_none());
    }

    #[test]
    fn uninstall_removes_the_rule_first_and_leaves_nothing() {
        let sys = staged();
        let before = {
            sys.delete(paths::HELPER_STAGED);
            sys.snapshot()
        };
        sys.put(paths::HELPER_STAGED, b"helper v1");
        admin(&sys).install(uid()).unwrap();
        sys.put(&format!("{}/old", paths::BACKUP_DIR), b"");
        sys.clear_events();
        admin(&sys).uninstall().unwrap();
        assert_eq!(sys.changes()[0], format!("remove {}", paths::SUDOERS));
        assert_eq!(sys.snapshot(), before);
        assert!(!sys.has_dir(paths::DATA_DIR));
        admin(&sys).uninstall().unwrap(); // 可重複執行
    }

    #[test]
    fn uninstall_continues_after_a_failure_and_reports_it() {
        let sys = staged();
        admin(&sys).install(uid()).unwrap();
        sys.fail_always(&format!("remove {}", paths::HELPER));
        let f = admin(&sys).uninstall().unwrap_err();
        assert_eq!(f.code, Code::UninstallFailed);
        assert!(f.detail.contains(paths::HELPER), "{}", f.detail);
        assert_eq!(sys.get(paths::SUDOERS), None);
        assert_eq!(sys.get(paths::APPROVED), None);
    }

    #[test]
    fn uninstall_waits_for_a_running_switch() {
        let sys = FakeSystem::installed(&[]);
        let _held = sys.lock(paths::LOCK).unwrap();
        assert_eq!(admin(&sys).uninstall().unwrap_err().code, Code::Busy);
        assert_eq!(sys.changes(), Vec::<String>::new());
    }
}
