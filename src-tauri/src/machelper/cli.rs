//! 指令分派：檢查執行身分、讀取輸入、呼叫對應流程、寫稽核紀錄。

use super::admin::Admin;
use super::fault::{Code, Fault};
use super::ports::{AppVerifier, Audit, InstallFiles, Launchd, Pause, Stamp, SudoersCheck};
use super::report::{audit_finish, audit_start, Report, Success};
use super::request::{self, Command};
use super::server::ServerId;
use super::switch::{Failure, Switcher};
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

pub fn execute(inv: &mut Invocation, ports: &Ports) -> Report {
    let command = request::parse_args(inv.args);
    let action = command.as_ref().ok().copied();
    let caller = request::caller_uid(inv.sudo_uid.as_deref()).ok();
    ports.audit.record(&audit_start(action, caller));

    let mut target = None;
    let report = Report(
        command
            .map_err(Failure::from)
            .and_then(|c| dispatch(c, inv, ports, &mut target)),
    );
    let target = target.map(|id: ServerId| id.to_string());
    ports
        .audit
        .record(&audit_finish(action, caller, target.as_deref(), &report));
    report
}

fn dispatch(
    command: Command,
    inv: &mut Invocation,
    ports: &Ports,
    target: &mut Option<ServerId>,
) -> Result<Success, Failure> {
    if inv.euid != 0 {
        return Err(Fault::new(Code::NotRoot, "must run as root").into());
    }
    let admin = Admin {
        files: ports.files,
        sudoers: ports.sudoers,
        pause: ports.pause,
    };
    let with_id = |id: &ServerId| Success {
        id: Some(id.to_string()),
        ..Success::default()
    };
    match command {
        Command::Switch => {
            let caller = request::caller_uid(inv.sudo_uid.as_deref())?;
            let id = request::read_id(inv.stdin)?;
            *target = Some(id);
            let done = Switcher {
                files: ports.files,
                launchd: ports.launchd,
                app: ports.app,
                pause: ports.pause,
                stamp: ports.stamp,
                begin: &|| {},
            }
            .run(caller, &id)?;
            Ok(Success {
                warning: done.warning,
                ..with_id(&id)
            })
        }
        Command::Install(uid) => Ok(Success {
            list: Some(admin.install(uid)?),
            ..Success::default()
        }),
        Command::Approve => {
            let server = request::read_server(inv.stdin)?;
            *target = Some(server.id());
            Ok(with_id(&admin.approve(server)?))
        }
        Command::Remove => {
            let id = request::read_id(inv.stdin)?;
            *target = Some(id);
            admin.remove(&id)?;
            Ok(with_id(&id))
        }
        Command::Uninstall => {
            admin.uninstall()?;
            Ok(Success::default())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::super::ports::AppTrust;
    use super::super::server::Server;
    use super::super::testkit::{server, FakeSystem};
    use super::super::{approved, paths};
    use super::*;

    fn run(
        sys: &FakeSystem,
        args: &[&str],
        euid: u32,
        sudo_uid: Option<&str>,
        stdin: &str,
    ) -> Report {
        let args: Vec<OsString> = args.iter().map(OsString::from).collect();
        let ports = Ports {
            files: sys,
            launchd: sys,
            app: sys,
            sudoers: sys,
            pause: sys,
            stamp: sys,
            audit: sys,
        };
        execute(
            &mut Invocation {
                args: &args,
                euid,
                sudo_uid: sudo_uid.map(OsString::from),
                stdin: &mut stdin.as_bytes(),
            },
            &ports,
        )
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

    /// 免密碼可到達的呼叫（沒有參數）：不論 stdin 是什麼，都不能改變清單、規則或小工具。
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
        let lines = sys.audit.borrow();
        assert!(lines[1].contains("not signed by the official"), "{lines:?}");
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

    /// 成功、失敗與被拒絕的呼叫都要有開始與結束兩筆紀錄。
    #[test]
    fn every_invocation_is_audited() {
        let id = server("192.0.2.10:21116").id().to_string();
        for (args, uid, stdin, action, result) in [
            (&[][..], "501", id.as_str(), "switch", "success"),
            (&[], "501", "bad", "switch", "failure"),
            (&["bogus\n"], "501", "", "null", "failure"),
        ] {
            let sys = installed();
            let _ = run(&sys, args, 0, Some(uid), stdin);
            let lines = sys.audit.borrow();
            assert_eq!(lines.len(), 2, "{lines:?}");
            let finish: serde_json::Value = serde_json::from_str(&lines[1]).unwrap();
            assert!(lines[0].contains(r#""phase":"start""#));
            assert_eq!(finish["phase"], "finish");
            assert_eq!(finish["action"].as_str().unwrap_or("null"), action);
            assert_eq!(finish["result"], result);
            assert_eq!(finish["uid"], 501);
        }
    }
}
