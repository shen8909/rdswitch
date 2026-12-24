//! 指令分派，分成兩步：`accept` 檢查執行身分並讀取輸入；`perform` 執行並寫稽核紀錄。
//! 兩步之間由 `helper/main.rs` 換到獨立的行程（見 `system::run_detached`）。

use super::admin::Admin;
use super::fault::{Code, Fault};
use super::ports::{AppVerifier, Audit, InstallFiles, Launchd, Pause, Stamp, SudoersCheck, Trail};
use super::report::{AuditContext, Report, Success};
use super::request::{self, Command, Uid};
use super::server::{Server, ServerId};
use super::switch::{Failure, ServiceState, Switcher};
use std::cell::Cell;
use std::ffi::OsString;
use std::io::Read;

/// 小工具需要的所有外部資源；每個流程只拿到自己需要的部分。
pub struct Ports<'a> {
    pub files: &'a dyn InstallFiles,
    pub launchd: &'a dyn Launchd,
    pub app: &'a dyn AppVerifier,
    pub sudoers: &'a dyn SudoersCheck,
    pub pause: &'a dyn Pause,
    pub stamp: &'a dyn Stamp,
    pub audit: &'a dyn Audit,
}

/// 這次執行的輸入，全部來自外部。
pub struct Invocation<'a> {
    /// 不含程式名稱。
    pub args: &'a [OsString],
    pub euid: u32,
    /// 環境變數 `SUDO_UID`；小工具不使用其他環境變數。
    pub sudo_uid: Option<OsString>,
    pub stdin: &'a mut dyn Read,
}

/// 輸入已讀完並通過格式檢查的工作。之後不再需要呼叫者，可以交給獨立的行程執行。
#[derive(Debug)]
pub struct Task {
    work: Work,
    context: AuditContext,
}

#[derive(Debug)]
enum Work {
    Switch { caller: Uid, id: ServerId },
    Install(Uid),
    Approve(Server),
    Remove(ServerId),
    Uninstall,
}

impl Work {
    fn target(&self) -> Option<ServerId> {
        match self {
            Self::Switch { id, .. } | Self::Remove(id) => Some(*id),
            Self::Approve(server) => Some(server.id()),
            Self::Install(_) | Self::Uninstall => None,
        }
    }
}

/// 第一步：檢查執行身分並讀取輸入，不改變任何東西。
///
/// 不是 root 就直接拒絕、不寫紀錄：這時 `SUDO_UID` 是呼叫者自己填的，寫了等於讓他偽造紀錄。
pub fn accept(inv: &mut Invocation, stamp: &dyn Stamp, audit: &dyn Audit) -> Result<Task, Report> {
    if inv.euid != 0 {
        return Err(fail(Fault::new(Code::NotRoot, "must run as root")));
    }
    let command = request::parse_args(inv.args);
    let mut context = AuditContext {
        // 亂數失敗只影響紀錄的對應，不影響操作
        correlation_id: format!("{:016x}", stamp.nonce().unwrap_or_default()),
        action: command.as_ref().ok().copied(),
        uid: request::caller_uid(inv.sudo_uid.as_deref()).ok(),
        target: None,
    };
    match command.and_then(|c| read_work(c, inv)) {
        Ok(work) => {
            context.target = work.target();
            Ok(Task { work, context })
        }
        Err(fault) => {
            let report = fail(fault);
            audit.record(Trail::Denied, &context.finish(&stamp.utc_text(), &report));
            Err(report)
        }
    }
}

fn fail(fault: Fault) -> Report {
    Report(Err(fault.into()))
}

fn read_work(command: Command, inv: &mut Invocation) -> Result<Work, Fault> {
    Ok(match command {
        Command::Switch => Work::Switch {
            caller: request::caller_uid(inv.sudo_uid.as_deref())?,
            id: request::read_id(inv.stdin)?,
        },
        Command::Install(uid) => Work::Install(uid),
        Command::Approve => Work::Approve(request::read_server(inv.stdin)?),
        Command::Remove => Work::Remove(request::read_id(inv.stdin)?),
        Command::Uninstall => Work::Uninstall,
    })
}

/// 第二步：執行，並寫入開始與結束的紀錄。
pub fn perform(task: &Task, ports: &Ports) -> Report {
    let started = Cell::new(false);
    let begin = || {
        started.set(true);
        let line = task.context.start(&ports.stamp.utc_text());
        ports.audit.record(Trail::Operations, &line);
    };
    let report = Report(dispatch(&task.work, ports, &begin));
    finish(task, &report, started.get(), ports);
    report
}

/// 獨立的行程無法建立（`IsolateFailed`）或意外結束（`Interrupted`）時的結果。
pub fn abandon(task: &Task, failure: Failure, ports: &Ports) -> Report {
    let started = failure.services != ServiceState::Untouched;
    let report = Report(Err(failure));
    finish(task, &report, started, ports);
    report
}

fn finish(task: &Task, report: &Report, started: bool, ports: &Ports) {
    let trail = if started {
        Trail::Operations
    } else {
        Trail::Denied
    };
    let line = task.context.finish(&ports.stamp.utc_text(), report);
    ports.audit.record(trail, &line);
}

/// `begin` 在即將改變系統時呼叫：切換是在檢查全部通過之後，管理操作則是一開始。
fn dispatch(work: &Work, ports: &Ports, begin: &dyn Fn()) -> Result<Success, Failure> {
    let admin = Admin {
        files: ports.files,
        sudoers: ports.sudoers,
        pause: ports.pause,
    };
    let with_id = |id: &ServerId| Success {
        id: Some(id.to_string()),
        ..Success::default()
    };
    if !matches!(work, Work::Switch { .. }) {
        begin();
    }
    match work {
        Work::Switch { caller, id } => {
            let done = Switcher {
                files: ports.files,
                launchd: ports.launchd,
                app: ports.app,
                pause: ports.pause,
                stamp: ports.stamp,
                begin,
            }
            .run(*caller, id)?;
            Ok(Success {
                warning: done.warning,
                ..with_id(id)
            })
        }
        Work::Install(uid) => Ok(Success {
            list: Some(admin.install(*uid)?),
            ..Success::default()
        }),
        Work::Approve(server) => Ok(with_id(&admin.approve(server.clone())?)),
        Work::Remove(id) => {
            admin.remove(id)?;
            Ok(with_id(id))
        }
        Work::Uninstall => {
            admin.uninstall()?;
            Ok(Success::default())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::ports::AppTrust;
    use super::super::switch::ConfigState;
    use super::super::testkit::{server, uid, FakeSystem, AGENT};
    use super::super::{approved, paths};
    use super::*;

    fn ports(sys: &FakeSystem) -> Ports<'_> {
        Ports {
            files: sys,
            launchd: sys,
            app: sys,
            sudoers: sys,
            pause: sys,
            stamp: sys,
            audit: sys,
        }
    }

    fn run(
        sys: &FakeSystem,
        args: &[&str],
        euid: u32,
        sudo_uid: Option<&str>,
        stdin: &str,
    ) -> Report {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let ports = ports(sys);
        let mut inv = Invocation {
            args: &args,
            euid,
            sudo_uid: sudo_uid.map(OsString::from),
            stdin: &mut stdin.as_bytes(),
        };
        match accept(&mut inv, sys, sys) {
            Ok(task) => perform(&task, &ports),
            Err(report) => report,
        }
    }

    /// 每筆紀錄的去處與內容。
    fn audit(sys: &FakeSystem) -> Vec<(Trail, serde_json::Value)> {
        let lines = sys.audit.borrow();
        lines
            .iter()
            .map(|(trail, line)| (*trail, serde_json::from_str(line).unwrap()))
            .collect()
    }

    fn code(r: Report) -> Code {
        r.0.unwrap_err().fault.code
    }

    fn installed() -> FakeSystem {
        FakeSystem::installed(&[server("192.0.2.10:21116")])
    }

    #[test]
    fn every_command_requires_root() {
        let sys = installed();
        for args in [
            &[][..],
            &["install", "501"],
            &["approve"],
            &["remove"],
            &["uninstall"],
        ] {
            let r = run(&sys, args, 501, Some("501"), "");
            assert_eq!(code(r), Code::NotRoot, "{args:?}");
        }
        assert_eq!(sys.changes(), Vec::<String>::new());
    }

    #[test]
    fn switch_requires_a_regular_sudo_caller() {
        let sys = installed();
        let id = server("192.0.2.10:21116").id().to_string();
        for bad in [None, Some("0"), Some(""), Some("root"), Some("501;id")] {
            assert_eq!(
                code(run(&sys, &[], 0, bad, &id)),
                Code::BadCaller,
                "{bad:?}"
            );
        }
        let r = run(&sys, &[], 0, Some("502"), &id);
        assert_eq!(code(r), Code::CallerMismatch);
        assert_eq!(sys.changes(), Vec::<String>::new());
    }

    /// 不詢問密碼就能到達的呼叫（沒有參數）：不論 stdin 是什麼，都不能改變清單、規則或小工具。
    #[test]
    fn stdin_cannot_reach_admin_commands() {
        let new = r#"{"server":"evil.example.com","relay":"","api":"","key":""}"#;
        for stdin in ["approve", "install 501", "uninstall", "", new, "\n", "\0"] {
            let sys = installed();
            let r = run(&sys, &[], 0, Some("501"), stdin);
            assert_eq!(code(r), Code::BadRequest, "{stdin:?}");
            assert_eq!(sys.changes(), Vec::<String>::new());
        }
        let sys = installed();
        let before = (sys.get(paths::APPROVED), sys.get(paths::SUDOERS));
        let id = Server::official_default().id().to_string();
        assert!(run(&sys, &[], 0, Some("501"), &id).is_ok());
        assert_eq!((sys.get(paths::APPROVED), sys.get(paths::SUDOERS)), before);
    }

    #[test]
    fn unapproved_server_cannot_be_switched_to_until_approved() {
        let sys = installed();
        let new = server("rs.example.com:21116");
        let id = new.id().to_string();
        assert_eq!(code(run(&sys, &[], 0, Some("501"), &id)), Code::NotApproved);

        // 管理員授權（osascript）執行時沒有 SUDO_UID
        let json = r#"{"server":"rs.example.com:21116","relay":"","api":"","key":""}"#;
        let r = run(&sys, &["approve"], 0, None, json);
        assert_eq!(r.0.unwrap().id.as_deref(), Some(id.as_str()));
        assert!(run(&sys, &[], 0, Some("501"), &id).is_ok());

        assert!(run(&sys, &["remove"], 0, None, &id).is_ok());
        assert_eq!(code(run(&sys, &[], 0, Some("501"), &id)), Code::NotApproved);
    }

    /// 呼叫者要能分辨原因，紀錄要有細節。
    #[test]
    fn reports_why_rustdesk_is_not_trusted() {
        let sys = installed();
        sys.set_app_trust(AppTrust::NotOfficial);
        let id = server("192.0.2.10:21116").id().to_string();
        let r = run(&sys, &[], 0, Some("501"), &id);
        assert_eq!(
            r.to_json(),
            r#"{"protocol":1,"ok":false,"code":"app_not_official","config":"original","services":"untouched"}"#
        );
        let lines = audit(&sys);
        let detail = lines[0].1["detail"].as_str().unwrap();
        assert!(detail.contains("not signed by the official"), "{detail}");
    }

    #[test]
    fn install_and_uninstall() {
        let sys = FakeSystem::macos();
        sys.put(paths::HELPER_STAGED, b"helper");
        assert!(run(&sys, &["install", "501"], 0, None, "").is_ok());
        assert_eq!(approved::load(&sys).unwrap().uid().get(), 501);
        assert!(run(&sys, &["uninstall"], 0, None, "").is_ok());
        assert_eq!(sys.get(paths::HELPER), None);
    }

    #[test]
    fn operations_leave_a_start_and_a_finish_record() {
        let sys = installed();
        let id = server("192.0.2.10:21116").id().to_string();
        assert!(run(&sys, &[], 0, Some("501"), &id).is_ok());
        let lines = audit(&sys);
        assert_eq!(lines.len(), 2, "{lines:?}");
        for ((trail, line), phase) in lines.iter().zip(["start", "finish"]) {
            assert_eq!(*trail, Trail::Operations);
            assert_eq!(line["phase"], phase);
            assert_eq!(line["time"], "2026-01-02T03:04:05Z");
            assert_eq!(line["action"], "switch");
            assert_eq!(line["uid"], 501);
            assert_eq!(line["target"], id);
            assert_eq!(line["correlation_id"], "000000000000abcd");
        }
        assert_eq!(lines[1].1["result"], "success");
    }

    /// 被拒絕的呼叫可以大量製造，不可和真正的操作放在一起（會把它們擠掉）。
    #[test]
    fn rejected_calls_go_to_a_separate_trail() {
        let id = server("192.0.2.99").id().to_string();
        for (args, stdin, action) in [
            (&[][..], id.as_str(), Some("switch")),
            (&[], "bad", Some("switch")),
            (&["bogus\n"], "", None),
        ] {
            let sys = installed();
            assert!(!run(&sys, args, 0, Some("501"), stdin).is_ok());
            let lines = audit(&sys);
            assert_eq!(lines.len(), 1, "{lines:?}");
            assert_eq!(lines[0].0, Trail::Denied);
            assert_eq!(lines[0].1["result"], "failure");
            assert_eq!(lines[0].1["action"].as_str(), action);
        }
        // 已經開始之後才失敗：兩筆都屬於操作
        let sys = installed();
        sys.fail_always(&format!("bootout {AGENT}"));
        let id = server("192.0.2.10:21116").id().to_string();
        assert!(!run(&sys, &[], 0, Some("501"), &id).is_ok());
        assert!(audit(&sys).iter().all(|(t, _)| *t == Trail::Operations));
    }

    /// 不是 root 時 SUDO_UID 是呼叫者自己填的：不可留下任何紀錄。
    #[test]
    fn direct_calls_without_root_cannot_forge_records() {
        let sys = installed();
        for args in [&[][..], &["install", "502"], &["bogus"]] {
            let r = run(&sys, args, 501, Some("502"), "");
            assert_eq!(code(r), Code::NotRoot);
        }
        assert_eq!(audit(&sys), []);
        assert_eq!(sys.event_count(), 0);
    }

    /// 紀錄要看得出「誰獲准切換而不詢問密碼」與「原有的核准被清空」。
    #[test]
    fn install_records_the_granted_user_and_a_list_reset() {
        let sys = installed();
        sys.put(paths::HELPER_STAGED, b"helper");
        assert!(run(&sys, &["install", "502"], 0, Some("501"), "").is_ok());
        let lines = audit(&sys);
        for (_, line) in &lines {
            assert_eq!(line["uid"], 501);
            assert_eq!(line["granted_uid"], 502);
        }
        assert_eq!(lines[1].1["list"], "reset");
    }

    #[test]
    fn a_lost_process_is_reported_as_unknown() {
        let sys = installed();
        let ports = ports(&sys);
        let task = Task {
            work: Work::Uninstall,
            context: AuditContext {
                correlation_id: "1".into(),
                action: Some(Command::Uninstall),
                uid: Some(uid()),
                target: None,
            },
        };
        let lost = Failure {
            fault: Fault::new(Code::Interrupted, "worker died"),
            config: ConfigState::Unknown,
            services: ServiceState::Unconfirmed,
        };
        let r = abandon(&task, lost, &ports);
        assert!(r
            .to_json()
            .contains(r#""code":"interrupted","config":"unknown""#));
        assert_eq!(audit(&sys)[0].0, Trail::Operations);
        let early = Fault::new(Code::IsolateFailed, "fork").into();
        assert_eq!(code(abandon(&task, early, &ports)), Code::IsolateFailed);
        assert_eq!(audit(&sys)[1].0, Trail::Denied);
    }
}
