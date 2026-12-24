//! 伺服器切換服務的流程：安裝、解除安裝、變更核准清單、開關與切換。
//!
//! 只依賴 `host` 的抽象。每項管理操作在執行前後都寫入操作紀錄；對象包含伺服器 ID，
//! 可以與 root 小工具自己的稽核紀錄互相對照。

use super::host::{AdminError, Facts, Preference, Privileged, SwitchError};
use super::messages;
use super::model::{self, Helper, Parts, Status, View};
use super::reply::{self, Reply};
use super::script::Operation;
use crate::i18n::tr;
use crate::logging::{self, AuditLog, Outcome};
use crate::machelper::approved::ApprovedList;
use crate::machelper::fault::Code;
use crate::machelper::ports::{AppTrust, Pause};
use crate::machelper::request::Uid;
use crate::machelper::server::ServerId;
use crate::profiles::Profile;
use std::time::Duration;

const MODULE: &str = "passwordless";
/// 切換成功後，等 RustDesk 把新的設定同步到使用者的設定檔（畫面上的「目前使用中」取自那裡）。
const SYNC_CHECKS: u32 = 10;
const SYNC_INTERVAL: Duration = Duration::from_millis(500);

pub struct Passwordless<'a> {
    pub facts: &'a dyn Facts,
    pub root: &'a dyn Privileged,
    pub preference: &'a dyn Preference,
    pub audit: &'a dyn AuditLog,
    pub pause: &'a dyn Pause,
}

// 操作紀錄的動作名稱
const INSTALL: &str = "passwordless.install";
const UNINSTALL: &str = "passwordless.uninstall";
const APPROVE: &str = "passwordless.approve";
const REVOKE: &str = "passwordless.revoke";

/// 操作紀錄的動作名稱與對象。
fn audit_entry(op: &Operation) -> (&'static str, String) {
    match op {
        Operation::Install(uid) => (INSTALL, format!("uid:{uid}")),
        Operation::Uninstall => (UNINSTALL, String::new()),
        Operation::Approve(server) => (APPROVE, server.id().to_string()),
        Operation::Remove(id) => (REVOKE, id.to_string()),
    }
}

/// 前端要求的管理操作；`approve` 與 `revoke` 是還沒有核對過的伺服器 ID。
pub enum Request<'a> {
    Install {
        approve: &'a [String],
    },
    Uninstall,
    Change {
        approve: &'a [String],
        revoke: &'a [String],
    },
}

impl Passwordless<'_> {
    fn user(&self) -> Result<Uid, String> {
        self.facts.user().ok_or_else(|| tr("helper.user"))
    }

    /// 替 `user` 安裝的核准清單。別的帳號的清單不可使用，也不可更改：畫面沒有顯示它的內容。
    fn own_list(&self, user: Uid) -> Result<ApprovedList, String> {
        let list = self.facts.approved().map_err(|f| {
            logging::warn(MODULE, &format!("無法使用核准清單：{}", f.detail));
            messages::reason(f.code)
        })?;
        if list.uid() == user {
            Ok(list)
        } else {
            Err(messages::reason(Code::CallerMismatch))
        }
    }

    fn parts(&self) -> Parts {
        Parts {
            helper: match self.facts.installed_helper() {
                Ok(None) => Helper::Absent,
                Ok(Some(_)) => Helper::Protected,
                Err(e) => {
                    logging::warn(MODULE, &format!("已安裝的小工具不安全或無法檢查：{e}"));
                    Helper::Unsafe
                }
            },
            rule: self.facts.rule_exists(),
            list: self.facts.approved().map_err(|f| f.code),
        }
    }

    fn status(&self) -> Result<Status, String> {
        Ok(self.parts().status(self.user()?))
    }

    /// 已開啟，而且小工具可以使用。
    pub fn ready(&self) -> bool {
        self.preference.enabled() && self.status() == Ok(Status::Ready)
    }

    pub fn view(&self, profiles: &[Profile]) -> Result<View, String> {
        let user = self.user()?;
        let parts = self.parts();
        let packaged = self.packaged();
        let outdated = match (self.facts.installed_helper(), &packaged) {
            (Ok(Some(installed)), Some(packaged)) => installed != *packaged,
            _ => false,
        };
        // 替另一個使用者安裝的清單與目前的使用者無關，重新安裝時也會重設
        let list = parts.list.as_ref().ok().filter(|l| l.uid() == user);
        Ok(View {
            enabled: self.preference.enabled(),
            status: parts.status(user),
            service: self.facts.service_installed(),
            packaged: packaged.is_some(),
            outdated,
            keeps_list: list.is_some(),
            servers: model::entries(profiles, list),
        })
    }

    fn packaged(&self) -> Option<Vec<u8>> {
        self.facts.packaged_helper().unwrap_or_else(|e| {
            logging::warn(MODULE, &format!("無法讀取 App 附帶的小工具：{e}"));
            None
        })
    }

    /// 安裝、修復或升級，並核准 `approve`（伺服器 ID），全部只要求一次授權。成功後開啟；
    /// 只是升級時維持使用者原本的選擇。官方預設由小工具在建立新的清單時核准。
    /// 回傳原有的核准清單是否被重設。
    pub fn install(&self, approve: &[String], profiles: &[Profile]) -> Result<bool, String> {
        let user = self.user()?;
        if !self.facts.service_installed() {
            return Err(tr("helper.no_service"));
        }
        let helper = self.packaged().ok_or_else(|| tr("helper.no_package"))?;
        // 小工具在切換前會再檢查一次；先檢查是為了不讓自建版的使用者白白安裝
        self.require_official_rustdesk()?;
        let servers = model::chosen(approve, profiles).ok_or_else(|| tr("helper.stale_list"))?;
        let upgrade = self.status()? == Status::Ready;
        let mut operations = vec![Operation::Install(user)];
        operations.extend(servers.into_iter().map(Operation::Approve));
        let replies = self.manage(&operations, Some(&helper), "helper.prompt_install")?;
        if !upgrade {
            self.preference.set_enabled(true)?;
        }
        Ok(matches!(
            replies.first(),
            Some(Reply::Done {
                list_reset: true,
                ..
            })
        ))
    }

    fn require_official_rustdesk(&self) -> Result<(), String> {
        let refused = match self.facts.rustdesk_trust() {
            Ok(AppTrust::Official) => return Ok(()),
            Ok(AppTrust::NotOfficial) => Code::AppNotOfficial,
            Ok(AppTrust::Invalid) => Code::AppSignatureInvalid,
            Err(e) => {
                logging::warn(MODULE, &format!("無法檢查 RustDesk 的簽章：{e}"));
                Code::AppCheckFailed
            }
        };
        Err(messages::reason(refused))
    }

    /// 移除小工具、sudoers 規則與核准清單。一律用 App 附帶的那一份執行：已安裝的可能損毀或過舊。
    pub fn uninstall(&self) -> Result<(), String> {
        let helper = self.packaged().ok_or_else(|| tr("helper.no_package"))?;
        self.manage(
            &[Operation::Uninstall],
            Some(&helper),
            "helper.prompt_uninstall",
        )?;
        self.preference.set_enabled(false)?;
        // 使用者自己移除的，下次開啟程式時不必再問要不要安裝
        self.preference.set_offered()
    }

    /// 要不要主動顯示安裝畫面：RustDesk 裝成服務、可以安裝而還沒安裝，而且從來沒有顯示過。
    /// 先記下來才回傳 true；記不下來時不顯示，否則每次開啟都會跳出來。
    pub fn offer_install(&self) -> Result<bool, String> {
        let wanted = !self.preference.offered()
            && self.facts.service_installed()
            && self.status() == Ok(Status::Absent)
            && self.packaged().is_some();
        if wanted {
            self.preference.set_offered()?;
        }
        Ok(wanted)
    }

    /// 管理操作還沒開始就被擋下（另一個 rdswitch 正在變更設定）：每一項都記為失敗，
    /// 動作與對象和執行後失敗時相同。
    pub fn refused(&self, request: &Request, reason: &str) {
        let (first, approve, revoke) = match *request {
            Request::Install { approve } => {
                let uid = self.facts.user().map(|u| format!("uid:{u}"));
                (Some((INSTALL, uid.unwrap_or_default())), approve, &[][..])
            }
            Request::Uninstall => (Some((UNINSTALL, String::new())), &[][..], &[][..]),
            Request::Change { approve, revoke } => (None, approve, revoke),
        };
        // 格式不對的 ID 是任意內容，不寫進操作紀錄
        let item = |action, id: &String| {
            let id = ServerId::parse(id.as_bytes()).map(|id| id.to_string());
            (action, id.unwrap_or_else(|| "invalid".into()))
        };
        first
            .into_iter()
            .chain(revoke.iter().map(|id| item(REVOKE, id)))
            .chain(approve.iter().map(|id| item(APPROVE, id)))
            .for_each(|(action, target)| self.audit.audit(action, &target, Outcome::Failure));
        logging::error(MODULE, &format!("管理操作沒有執行：{reason}"));
    }

    /// 變更核准清單。`approve` 與 `revoke` 都是伺服器 ID。
    pub fn change_approvals(
        &self,
        approve: &[String],
        revoke: &[String],
        profiles: &[Profile],
    ) -> Result<(), String> {
        let stale = || tr("helper.stale_list");
        let list = self.own_list(self.user()?)?;
        // 先取消再核准：清單接近上限時才放得下
        let mut operations = revoke
            .iter()
            .map(|id| {
                ServerId::parse(id.as_bytes())
                    .filter(|id| list.find(id).is_some())
                    .map(Operation::Remove)
                    .ok_or_else(stale)
            })
            .collect::<Result<Vec<_>, _>>()?;
        let servers = model::chosen(approve, profiles).ok_or_else(stale)?;
        operations.extend(servers.into_iter().map(Operation::Approve));
        if operations.is_empty() {
            return Ok(());
        }
        self.manage(&operations, None, "helper.prompt_change")
            .map(|_| ())
    }

    /// 開啟或關閉。小工具不能使用時不可開啟；關閉只是不再使用它，不會移除 sudoers 規則。
    pub fn set_enabled(&self, on: bool) -> Result<(), String> {
        if on {
            match self.status()? {
                Status::Ready => {}
                Status::OtherUser => return Err(messages::reason(Code::CallerMismatch)),
                Status::Absent | Status::Damaged => {
                    return Err(messages::reason(Code::NotInstalled))
                }
            }
        }
        let result = self.preference.set_enabled(on);
        let outcome = match &result {
            Ok(()) => Outcome::Success,
            Err(_) => Outcome::Failure,
        };
        self.audit
            .audit("passwordless.set", if on { "on" } else { "off" }, outcome);
        result
    }

    /// 要求一次授權並依序執行。每一項都有自己的操作紀錄；失敗之後沒有執行到的項目也記為失敗。
    fn manage(
        &self,
        operations: &[Operation],
        helper: Option<&[u8]>,
        prompt: &str,
    ) -> Result<Vec<Reply>, String> {
        let record = |op: &Operation, outcome| {
            let (action, target) = audit_entry(op);
            self.audit.audit(action, &target, outcome);
        };
        operations
            .iter()
            .for_each(|op| record(op, Outcome::Started));
        let replies = match self.root.manage(operations, helper, &tr(prompt)) {
            Ok(output) => reply::parse_all(&output),
            Err(e) => {
                operations
                    .iter()
                    .for_each(|op| record(op, Outcome::Failure));
                if let AdminError::Failed { code, stderr } = &e {
                    logging::error(MODULE, &format!("root 腳本失敗（{code:?}）：{stderr}"));
                }
                return Err(messages::admin_error(&e));
            }
        };
        let mut failure = None;
        for (i, op) in operations.iter().enumerate() {
            let reply = replies.get(i).unwrap_or(&Reply::Unreadable);
            let done = matches!(reply, Reply::Done { .. });
            record(
                op,
                if done {
                    Outcome::Success
                } else {
                    Outcome::Failure
                },
            );
            if !done {
                failure.get_or_insert_with(|| describe(op, reply));
            }
        }
        match failure {
            None => Ok(replies),
            Some(e) => Err(e),
        }
    }

    /// 以小工具切換。先看核准清單，能事先知道的原因不必等小工具拒絕；是否允許仍由小工具決定。
    pub fn switch(&self, p: &Profile, synced: &dyn Fn() -> bool) -> Result<(), String> {
        let user = self.user()?;
        let not_approved = || messages::reason(Code::NotApproved);
        let id = model::server_of(p).ok_or_else(not_approved)?.id();
        if self.own_list(user)?.find(&id).is_none() {
            return Err(not_approved());
        }
        let ran = self.root.switch(&id).map_err(|e| {
            if e == SwitchError::TimedOut {
                logging::error(MODULE, "小工具沒有在時限內結束，結果不明");
            }
            messages::switch_error(&e)
        })?;
        match reply::parse(&ran.stdout) {
            Reply::Done { warning, .. } => {
                if let Some(code) = warning {
                    logging::warn(MODULE, &format!("切換完成，但小工具回報：{code}"));
                }
                self.wait_for_sync(synced);
                Ok(())
            }
            Reply::Failed(problem) => {
                logging::error(MODULE, &format!("小工具回報失敗：{problem:?}"));
                Err(messages::switch_failed(&problem, user))
            }
            Reply::Unreadable => {
                logging::error(MODULE, &format!("無法解讀小工具的輸出：{}", ran.stderr));
                Err(tr(
                    if ran.stdout.trim().is_empty() && refused_by_sudo(&ran.stderr) {
                        "helper.not_allowed"
                    } else {
                        "helper.no_reply"
                    },
                ))
            }
        }
    }

    /// 切換已經成功；這裡只影響畫面多快顯示新的伺服器，逾時不是錯誤。
    fn wait_for_sync(&self, synced: &dyn Fn() -> bool) {
        for _ in 0..SYNC_CHECKS {
            if synced() {
                return;
            }
            self.pause.pause(SYNC_INTERVAL);
        }
        logging::warn(
            MODULE,
            "切換完成，但使用者的設定檔還沒有同步，畫面可能暫時顯示舊的伺服器",
        );
    }
}

/// sudo 沒有執行小工具，也就沒有任何變更。只認得明確的拒絕訊息：sudo 也可能只是印出警告，
/// 而小工具執行到一半被中斷，那時不能說「沒有變更」。
fn refused_by_sudo(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        line == "sudo: a password is required"
            || (line.starts_with("sudo: ") && line.ends_with(": command not found"))
    })
}

fn describe(op: &Operation, reply: &Reply) -> String {
    match reply {
        // 解除安裝先收回權限才等待進行中的切換，所以忙碌時的情況與其他操作不同
        Reply::Failed(p) if *op == Operation::Uninstall && p.code == Some(Code::Busy) => {
            tr("helper.uninstall_busy")
        }
        Reply::Failed(p) => messages::admin_failed(p),
        Reply::Done { .. } | Reply::Unreadable => tr("helper.no_reply"),
    }
}

#[cfg(test)]
mod tests {
    use super::super::host::Ran;
    use super::super::script::{TAMPERED_EXIT, UNSAFE_EXIT};
    use super::*;
    use crate::logging::Actor;
    use crate::machelper::fault::Fault;
    use crate::machelper::server::Server;
    use crate::machelper::testkit::{server, uid};
    use std::cell::{Cell, RefCell};
    use std::io;

    const OK: &str = r#"{"protocol":1,"ok":true}"#;

    /// 假的電腦：預設是官方 RustDesk 裝成服務、小工具還沒安裝。
    struct Mac {
        user: Option<Uid>,
        service: bool,
        list: Result<ApprovedList, Code>,
        helper: Option<Vec<u8>>,
        /// 小工具的權限不安全：讀取時拒絕。
        helper_unsafe: bool,
        rule: bool,
        packaged: Option<Vec<u8>>,
        trust: Option<AppTrust>,
        enabled: Cell<bool>,
        offered: Cell<bool>,
        settings_broken: bool,
        switch: Result<Ran, SwitchError>,
        manage: Result<String, AdminError>,
        /// 交給 root 的操作、有沒有附上小工具、授權視窗的說明。
        managed: RefCell<Vec<(Vec<Operation>, bool, String)>>,
        switched: RefCell<Vec<ServerId>>,
        audit: RefCell<Vec<String>>,
        pauses: Cell<u32>,
    }

    fn mac() -> Mac {
        Mac {
            user: Some(uid()),
            service: true,
            list: Err(Code::NotInstalled),
            helper: None,
            helper_unsafe: false,
            rule: false,
            packaged: Some(b"v2".to_vec()),
            trust: Some(AppTrust::Official),
            enabled: Cell::new(false),
            offered: Cell::new(false),
            settings_broken: false,
            switch: Ok(Ran {
                stdout: format!("{OK}\n"),
                stderr: String::new(),
            }),
            manage: Ok(OK.into()),
            managed: RefCell::default(),
            switched: RefCell::default(),
            audit: RefCell::default(),
            pauses: Cell::new(0),
        }
    }

    /// 已替 uid 501 安裝並開啟，核准官方預設與 `servers`。
    fn installed(servers: &[&str]) -> Mac {
        let mut list = ApprovedList::new(uid());
        for s in servers {
            list.add(server(s)).unwrap();
        }
        Mac {
            list: Ok(list),
            helper: Some(b"v2".to_vec()),
            rule: true,
            enabled: Cell::new(true),
            ..mac()
        }
    }

    impl Facts for Mac {
        fn user(&self) -> Option<Uid> {
            self.user
        }
        fn service_installed(&self) -> bool {
            self.service
        }
        fn approved(&self) -> Result<ApprovedList, Fault> {
            self.list.clone().map_err(|c| Fault::new(c, "test"))
        }
        fn installed_helper(&self) -> io::Result<Option<Vec<u8>>> {
            if self.helper_unsafe {
                return Err(io::Error::other("test"));
            }
            Ok(self.helper.clone())
        }
        fn rule_exists(&self) -> bool {
            self.rule
        }
        fn packaged_helper(&self) -> io::Result<Option<Vec<u8>>> {
            Ok(self.packaged.clone())
        }
        fn rustdesk_trust(&self) -> io::Result<AppTrust> {
            self.trust.ok_or_else(|| io::Error::other("test"))
        }
    }

    impl Privileged for Mac {
        fn switch(&self, id: &ServerId) -> Result<Ran, SwitchError> {
            self.switched.borrow_mut().push(*id);
            self.switch.clone()
        }
        fn manage(
            &self,
            operations: &[Operation],
            helper: Option<&[u8]>,
            prompt: &str,
        ) -> Result<String, AdminError> {
            self.managed.borrow_mut().push((
                operations.to_vec(),
                helper.is_some(),
                prompt.to_string(),
            ));
            self.manage.clone()
        }
    }

    impl Preference for Mac {
        fn enabled(&self) -> bool {
            self.enabled.get()
        }
        fn set_enabled(&self, on: bool) -> Result<(), String> {
            if self.settings_broken {
                return Err("settings.json".into());
            }
            self.enabled.set(on);
            Ok(())
        }
        fn offered(&self) -> bool {
            self.offered.get()
        }
        fn set_offered(&self) -> Result<(), String> {
            if self.settings_broken {
                return Err("settings.json".into());
            }
            self.offered.set(true);
            Ok(())
        }
    }

    impl AuditLog for Mac {
        fn audit(&self, action: &str, target: &str, result: Outcome) {
            self.audit
                .borrow_mut()
                .push(format!("{action} {target} {result:?}"));
        }
        fn audit_as(&self, _: &Actor, _: &str, _: &str, _: Outcome) {
            unreachable!("都是使用者當下的操作");
        }
        fn sync(&self) {}
    }

    impl Pause for Mac {
        fn pause(&self, _: Duration) {
            self.pauses.set(self.pauses.get() + 1);
        }
    }

    impl Mac {
        fn app(&self) -> Passwordless<'_> {
            Passwordless {
                facts: self,
                root: self,
                preference: self,
                audit: self,
                pause: self,
            }
        }

        fn operations(&self) -> Vec<Operation> {
            let managed = self.managed.borrow();
            managed.iter().flat_map(|(ops, ..)| ops.clone()).collect()
        }

        fn audit(&self) -> Vec<String> {
            self.audit.borrow().clone()
        }
    }

    fn profile(name: &str, server: &str) -> Profile {
        Profile {
            name: name.into(),
            server: server.into(),
            ..Profile::default()
        }
    }

    fn profiles() -> Vec<Profile> {
        vec![
            profile("Default", ""),
            profile("a", "a.example.com"),
            profile("b", "b.example.com"),
        ]
    }

    fn id(host: &str) -> String {
        server(host).id().to_string()
    }

    fn failed(code: &str, services: &str) -> String {
        format!(
            r#"{{"protocol":1,"ok":false,"code":"{code}","config":"original","services":"{services}"}}"#
        )
    }

    #[test]
    fn install_approves_and_turns_on_with_one_authorization() {
        let m = Mac {
            manage: Ok(format!("{OK}\r{OK}\n")), // AppleScript 會改變換行
            ..mac()
        };
        let reset = m
            .app()
            .install(&[id("a.example.com")], &profiles())
            .unwrap();
        assert!(!reset);
        assert!(m.enabled.get());
        let managed = m.managed.borrow();
        assert_eq!(managed.len(), 1, "只能要求一次授權");
        let (operations, helper, prompt) = &managed[0];
        assert_eq!(
            operations,
            &[
                Operation::Install(uid()),
                Operation::Approve(server("a.example.com"))
            ]
        );
        assert!(helper);
        assert_eq!(*prompt, tr("helper.prompt_install"));
        let approve = format!("passwordless.approve {}", id("a.example.com"));
        assert_eq!(
            m.audit(),
            [
                "passwordless.install uid:501 Started".to_string(),
                format!("{approve} Started"),
                "passwordless.install uid:501 Success".to_string(),
                format!("{approve} Success"),
            ]
        );
    }

    /// 事先知道不能用的情況，不要求授權，也不開啟。
    #[test]
    fn install_is_refused_before_asking_for_a_password() {
        let known = [id("a.example.com")];
        for (m, approve, want) in [
            (
                Mac {
                    user: None,
                    ..mac()
                },
                &known[..],
                tr("helper.user"),
            ),
            (
                Mac {
                    service: false,
                    ..mac()
                },
                &known,
                tr("helper.no_service"),
            ),
            (
                Mac {
                    packaged: None,
                    ..mac()
                },
                &known,
                tr("helper.no_package"),
            ),
            (
                Mac {
                    trust: Some(AppTrust::NotOfficial),
                    ..mac()
                },
                &known,
                messages::reason(Code::AppNotOfficial),
            ),
            (
                Mac {
                    trust: Some(AppTrust::Invalid),
                    ..mac()
                },
                &known,
                messages::reason(Code::AppSignatureInvalid),
            ),
            (
                Mac {
                    trust: None,
                    ..mac()
                },
                &known,
                messages::reason(Code::AppCheckFailed),
            ),
            (mac(), &[id("gone.example.com")], tr("helper.stale_list")),
        ] {
            assert_eq!(m.app().install(approve, &profiles()), Err(want));
            assert_eq!(m.operations(), []);
            assert_eq!(m.audit(), Vec::<String>::new());
            assert!(!m.enabled.get());
        }
    }

    #[test]
    fn a_failed_or_cancelled_install_does_not_turn_it_on() {
        for (manage, want) in [
            (Err(AdminError::Cancelled), tr("err.elevate_cancelled")),
            (
                Err(AdminError::Failed {
                    code: Some(TAMPERED_EXIT),
                    stderr: String::new(),
                }),
                tr("helper.tampered"),
            ),
            (
                Err(AdminError::Failed {
                    code: Some(UNSAFE_EXIT),
                    stderr: "x".into(),
                }),
                messages::admin_error(&AdminError::Failed {
                    code: Some(UNSAFE_EXIT),
                    stderr: "x".into(),
                }),
            ),
            (
                Ok(failed("sudoers_rejected", "untouched")),
                messages::reason(Code::SudoersRejected),
            ),
            (Ok("\n".into()), tr("helper.no_reply")),
        ] {
            let m = Mac { manage, ..mac() };
            assert_eq!(m.app().install(&[], &profiles()), Err(want));
            assert!(!m.enabled.get());
            assert_eq!(
                m.audit(),
                [
                    "passwordless.install uid:501 Started",
                    "passwordless.install uid:501 Failure"
                ]
            );
        }
    }

    /// 安裝成功、之後的核准失敗：要讓使用者知道，也不可把沒有執行的項目記成成功。
    #[test]
    fn a_partial_failure_is_reported_and_recorded_per_item() {
        let m = Mac {
            manage: Ok(format!("{OK}\n{}\n", failed("list_full", "untouched"))),
            ..mac()
        };
        let all = [id("a.example.com"), id("b.example.com")];
        let e = m.app().install(&all, &profiles()).unwrap_err();
        assert_eq!(e, messages::reason(Code::ListFull));
        let outcomes: Vec<bool> = m.audit()[3..]
            .iter()
            .map(|l| l.ends_with("Success"))
            .collect();
        assert_eq!(outcomes, [true, false, false]);
    }

    #[test]
    fn an_upgrade_keeps_the_switch_as_it_was() {
        for on in [true, false] {
            let m = installed(&[]);
            m.enabled.set(on);
            m.app().install(&[], &profiles()).unwrap();
            assert_eq!(m.enabled.get(), on);
        }
    }

    #[test]
    fn a_reset_list_is_reported() {
        let m = Mac {
            manage: Ok(r#"{"protocol":1,"ok":true,"list":"reset"}"#.into()),
            ..mac()
        };
        assert_eq!(m.app().install(&[], &profiles()), Ok(true));
    }

    #[test]
    fn installation_is_offered_once_and_changes_nothing() {
        let m = mac();
        assert_eq!(m.app().offer_install(), Ok(true));
        assert_eq!(m.app().offer_install(), Ok(false), "只有第一次");
        assert_eq!(m.operations(), []);
        assert_eq!(m.audit(), Vec::<String>::new());
        assert!(!m.enabled.get());
    }

    #[test]
    fn installation_is_not_offered_when_it_is_pointless_or_cannot_be_remembered() {
        for m in [
            installed(&[]),
            Mac {
                service: false,
                ..mac()
            },
            Mac {
                packaged: None,
                ..mac()
            },
            Mac {
                user: None,
                ..mac()
            },
            // 留有一部分或替別人安裝的：由主畫面的說明處理，不主動跳出
            Mac {
                rule: true,
                ..mac()
            },
            Mac {
                user: Uid::new(502),
                ..installed(&[])
            },
        ] {
            assert_eq!(m.app().offer_install(), Ok(false));
            assert!(!m.offered.get(), "沒有顯示就不算顯示過");
        }
        let m = Mac {
            settings_broken: true,
            ..mac()
        };
        assert!(m.app().offer_install().is_err());
        // 使用者自己解除安裝之後也不再問
        let mut m = installed(&[]);
        m.app().uninstall().unwrap();
        (m.helper, m.rule, m.list) = (None, false, Err(Code::NotInstalled));
        assert_eq!(m.app().status(), Ok(Status::Absent));
        assert_eq!(m.app().offer_install(), Ok(false));
    }

    #[test]
    fn uninstall_turns_it_off_only_after_it_is_removed() {
        let m = installed(&[]);
        m.app().uninstall().unwrap();
        assert_eq!(m.operations(), [Operation::Uninstall]);
        assert!(m.managed.borrow()[0].1, "要用 App 附帶的那一份");
        assert!(!m.enabled.get());

        let m = Mac {
            manage: Err(AdminError::Cancelled),
            ..installed(&[])
        };
        assert_eq!(m.app().uninstall(), Err(tr("err.elevate_cancelled")));
        assert!(m.enabled.get(), "取消授權時維持原狀");

        let m = Mac {
            manage: Ok(failed("busy", "untouched")),
            ..installed(&[])
        };
        assert_eq!(m.app().uninstall(), Err(tr("helper.uninstall_busy")));
    }

    #[test]
    fn approvals_are_changed_by_id_and_revoked_first() {
        let m = Mac {
            manage: Ok(format!("{OK}\n{OK}")),
            ..installed(&["old.example.com"])
        };
        m.app()
            .change_approvals(
                &[id("a.example.com")],
                &[id("old.example.com")],
                &profiles(),
            )
            .unwrap();
        assert_eq!(
            m.operations(),
            [
                Operation::Remove(server("old.example.com").id()),
                Operation::Approve(server("a.example.com")),
            ]
        );
        assert!(!m.managed.borrow()[0].1, "使用已安裝的小工具");
    }

    /// 別的帳號的清單、讀不到的清單都不可更改，也不要求授權；取消那份清單的項目也一樣。
    #[test]
    fn a_list_that_is_not_ours_cannot_be_changed() {
        let old = || installed(&["old.example.com"]);
        for (m, want) in [
            (
                Mac {
                    user: Uid::new(502),
                    ..old()
                },
                messages::reason(Code::CallerMismatch),
            ),
            (
                Mac {
                    user: None,
                    ..old()
                },
                tr("helper.user"),
            ),
            (
                Mac {
                    list: Err(Code::ListInvalid),
                    ..old()
                },
                messages::reason(Code::ListInvalid),
            ),
        ] {
            for (approve, revoke) in [
                (vec![id("a.example.com")], vec![]),
                (vec![], vec![id("old.example.com")]),
            ] {
                let result = m.app().change_approvals(&approve, &revoke, &profiles());
                assert_eq!(result, Err(want.clone()));
            }
            assert_eq!(m.operations(), []);
            assert_eq!(m.audit(), Vec::<String>::new());
        }
    }

    /// 等不到其他行程而沒有執行時，也要看得出是誰想做什麼；沒有核對過的內容不可寫進紀錄。
    #[test]
    fn refused_requests_are_recorded_per_item() {
        let (a, b) = (id("a.example.com"), id("b.example.com"));
        let recorded = |request: Request| {
            let m = mac();
            m.app().refused(&request, "busy");
            assert_eq!(m.operations(), []);
            m.audit()
        };
        assert_eq!(
            recorded(Request::Install {
                approve: std::slice::from_ref(&a)
            }),
            [
                "passwordless.install uid:501 Failure".to_string(),
                format!("passwordless.approve {a} Failure"),
            ]
        );
        assert_eq!(
            recorded(Request::Uninstall),
            ["passwordless.uninstall  Failure"]
        );
        assert_eq!(
            recorded(Request::Change {
                approve: &[a.clone(), "x\n{}".into()],
                revoke: std::slice::from_ref(&b),
            }),
            [
                format!("passwordless.revoke {b} Failure"),
                format!("passwordless.approve {a} Failure"),
                "passwordless.approve invalid Failure".to_string(),
            ]
        );
    }

    #[test]
    fn unknown_ids_change_nothing() {
        let m = installed(&["old.example.com"]);
        let stale = Err(tr("helper.stale_list"));
        for (approve, revoke) in [
            (vec![id("gone.example.com")], vec![]),
            (vec!["a.example.com".to_string()], vec![]),
            (vec![], vec![id("a.example.com")]),
            (vec![id("a.example.com")], vec!["x".to_string()]),
        ] {
            let result = m.app().change_approvals(&approve, &revoke, &profiles());
            assert_eq!(result, stale, "{approve:?} {revoke:?}");
        }
        m.app().change_approvals(&[], &[], &profiles()).unwrap();
        assert_eq!(m.operations(), []);
    }

    #[test]
    fn it_cannot_be_turned_on_without_a_working_helper() {
        for m in [
            mac(),
            Mac {
                rule: false,
                ..installed(&[])
            },
            Mac {
                helper_unsafe: true,
                ..installed(&[])
            },
            Mac {
                user: Uid::new(502),
                ..installed(&[])
            },
        ] {
            m.enabled.set(false);
            assert!(m.app().set_enabled(true).is_err());
            assert!(!m.enabled.get());
            assert!(!m.app().ready());
            // 隨時都可以關閉
            m.enabled.set(true);
            assert!(!m.app().ready());
            m.app().set_enabled(false).unwrap();
            assert!(!m.enabled.get());
        }
        let m = installed(&[]);
        assert!(m.app().ready());
        m.enabled.set(false);
        assert!(!m.app().ready());
        m.app().set_enabled(true).unwrap();
        assert!(m.app().ready());
        assert_eq!(m.audit(), ["passwordless.set on Success"]);
        let m = Mac {
            settings_broken: true,
            ..installed(&[])
        };
        assert!(m.app().set_enabled(false).is_err());
        assert_eq!(m.audit(), ["passwordless.set off Failure"]);
    }

    #[test]
    fn switching_sends_only_the_id_and_waits_for_the_user_config() {
        let m = installed(&["a.example.com"]);
        let checks = Cell::new(0);
        let synced = || {
            checks.set(checks.get() + 1);
            checks.get() == 3
        };
        m.app()
            .switch(&profile("a", "a.example.com"), &synced)
            .unwrap();
        assert_eq!(*m.switched.borrow(), [server("a.example.com").id()]);
        assert_eq!(m.pauses.get(), 2);
        // 官方預設也一樣
        let m = installed(&[]);
        m.app().switch(&profile("Default", ""), &|| true).unwrap();
        assert_eq!(*m.switched.borrow(), [Server::official_default().id()]);
        // 沒有同步只影響畫面，不是失敗，也不會一直等
        let m = installed(&[]);
        m.app().switch(&profile("Default", ""), &|| false).unwrap();
        assert_eq!(m.pauses.get(), SYNC_CHECKS);
    }

    #[test]
    fn switching_is_refused_early_with_the_reason() {
        let p = profile("a", "a.example.com");
        for (m, want) in [
            (mac(), Code::NotInstalled),
            (installed(&["b.example.com"]), Code::NotApproved),
            (
                Mac {
                    list: Err(Code::ListInvalid),
                    ..installed(&[])
                },
                Code::ListInvalid,
            ),
            (
                Mac {
                    user: Uid::new(502),
                    ..installed(&["a.example.com"])
                },
                Code::CallerMismatch,
            ),
        ] {
            let e = m.app().switch(&p, &|| true).unwrap_err();
            assert_eq!(e, messages::reason(want));
            assert_eq!(*m.switched.borrow(), []);
        }
    }

    #[test]
    fn switch_failures_are_explained() {
        let run = |stdout: &str, stderr: &str| {
            let m = Mac {
                switch: Ok(Ran {
                    stdout: stdout.into(),
                    stderr: stderr.into(),
                }),
                ..installed(&["a.example.com"])
            };
            m.app()
                .switch(&profile("a", "a.example.com"), &|| panic!("失敗時不等待"))
                .unwrap_err()
        };
        let e = run(&failed("start_failed", "unconfirmed"), "");
        assert!(e.contains(&tr("helper.start_failed")), "{e}");
        assert!(e.contains("launchctl bootstrap gui/501 "), "{e}");
        let e = run(&failed("app_not_official", "untouched"), "");
        assert!(e.contains(&tr("helper.state_untouched")), "{e}");
        // sudo 沒有執行小工具
        assert_eq!(
            run("", "sudo: a password is required\n"),
            tr("helper.not_allowed")
        );
        let missing = "sudo: /Library/PrivilegedHelperTools/rdswitch-helper: command not found";
        assert_eq!(run("", missing), tr("helper.not_allowed"));
        // 小工具被中斷：不知道做了多少，即使 sudo 印過警告
        assert_eq!(run("", ""), tr("helper.no_reply"));
        assert_eq!(
            run("", "sudo: unable to resolve host mac"),
            tr("helper.no_reply")
        );
        assert_eq!(
            run(r#"{"protocol":9,"ok":true}"#, ""),
            tr("helper.no_reply")
        );

        let m = Mac {
            switch: Err(SwitchError::TimedOut),
            ..installed(&["a.example.com"])
        };
        let e = m.app().switch(&profile("a", "a.example.com"), &|| true);
        assert_eq!(e, Err(tr("helper.timeout")));
    }

    #[test]
    fn view_tells_what_can_be_done() {
        let v = mac().app().view(&profiles()).unwrap();
        assert_eq!(
            (v.enabled, v.status, v.service, v.packaged, v.outdated),
            (false, Status::Absent, true, true, false)
        );
        let v = installed(&["a.example.com"])
            .app()
            .view(&profiles())
            .unwrap();
        assert_eq!(
            (v.status, v.outdated, v.keeps_list),
            (Status::Ready, false, true)
        );
        assert_eq!(
            v.servers.iter().map(|e| e.approved).collect::<Vec<_>>(),
            [true, true, false]
        );
        let m = Mac {
            helper: Some(b"v1".to_vec()),
            ..installed(&[])
        };
        assert!(m.app().view(&profiles()).unwrap().outdated);
        assert!(m.app().ready(), "舊版小工具仍可使用");
    }

    /// 替別的帳號安裝的清單：不顯示內容，也不說會沿用。
    #[test]
    fn view_hides_a_list_that_belongs_to_another_user() {
        let m = Mac {
            user: Uid::new(502),
            ..installed(&["a.example.com", "secret.example.com"])
        };
        let v = m.app().view(&profiles()).unwrap();
        assert_eq!((v.status, v.keeps_list), (Status::OtherUser, false));
        assert_eq!(v.servers.len(), profiles().len());
        assert!(v.servers.iter().all(|e| !e.approved));
    }
}
