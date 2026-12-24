//! 小工具的錯誤代碼對應成使用者看得懂的訊息：發生什麼事、現在的狀態、該怎麼做。
//!
//! 每個部分各占一行；使用者要照著輸入的指令也各占一行，才容易複製。

use super::host::{AdminError, SwitchError};
use super::reply::{Problem, Services};
use super::script::{TAMPERED_EXIT, UNSAFE_EXIT};
use crate::i18n::{tr, trf};
use crate::machelper::approved::MAX_ENTRIES;
use crate::machelper::fault::Code;
use crate::machelper::paths;
use crate::machelper::request::Uid;

/// 代碼對應的說明；`None` 代表是介面與小工具之間的問題，使用者只能更新小工具。
/// 每個代碼都要在這裡決定，新增代碼時編譯器會要求補上。
fn key(code: Code) -> Option<&'static str> {
    Some(match code {
        Code::Usage | Code::NotRoot | Code::BadCaller | Code::BadRequest => return None,
        Code::Busy => "helper.busy",
        Code::NotInstalled => "helper.not_installed",
        Code::ListInvalid => "helper.list_invalid",
        Code::CallerMismatch => "helper.other_user",
        Code::NotApproved => "helper.not_approved",
        Code::ListFull => "helper.list_full",
        Code::ServiceMissing => "helper.service_missing",
        Code::ServiceStopped => "helper.service_stopped",
        Code::AppSignatureInvalid => "helper.app_signature_invalid",
        Code::AppNotOfficial => "helper.app_not_official",
        Code::AppCheckFailed => "helper.app_check_failed",
        Code::LaunchdQuery => "helper.launchd_query",
        Code::ConfigUnreadable | Code::ConfigInvalid => "helper.config",
        Code::StopFailed => "helper.stop_failed",
        Code::BackupFailed => "helper.backup_failed",
        Code::WriteFailed => "helper.write_failed",
        Code::StartFailed => "helper.start_failed",
        Code::VerifyFailed => "helper.verify_failed",
        Code::StagedInvalid => "helper.staged_invalid",
        Code::SudoersRejected => "helper.sudoers_rejected",
        Code::InstallFailed => "helper.install_failed",
        Code::UninstallFailed => "helper.uninstall_failed",
        Code::IsolateFailed => "helper.isolate_failed",
        Code::Interrupted => "helper.interrupted",
    })
}

/// 代碼本身的說明，不含目前的狀態。
pub fn reason(code: Code) -> String {
    match key(code) {
        Some(key) => trf(key, &[("max", &MAX_ENTRIES.to_string())]),
        None => rejected(code.as_str()),
    }
}

fn rejected(code: &str) -> String {
    trf("helper.rejected", &[("code", code)])
}

fn cause(p: &Problem) -> String {
    p.code.map_or_else(|| rejected(&p.text), reason)
}

/// 服務沒有在執行時，如何讓它恢復：重新開機，或手動載入兩個 launchd 工作。
fn reload(user: Uid) -> String {
    trf(
        "helper.reload",
        &[
            ("uid", &user.to_string()),
            ("service", paths::SERVICE_PLIST),
            ("agent", paths::AGENT_PLIST),
        ],
    )
}

/// 切換失敗：原因、設定與服務目前的狀態，以及需要使用者處理的步驟。
pub fn switch_failed(p: &Problem, user: Uid) -> String {
    let mut lines = vec![cause(p)];
    match p.services {
        Services::Untouched => lines.push(tr("helper.state_untouched")),
        Services::Running | Services::Unconfirmed => {
            lines.push(tr(if p.config_original {
                "helper.state_restored"
            } else {
                "helper.state_unknown"
            }));
            lines.push(tr(if p.services == Services::Running {
                "helper.services_running"
            } else {
                "helper.services_unconfirmed"
            }));
        }
    }
    if p.services == Services::Unconfirmed || p.code == Some(Code::ServiceStopped) {
        lines.push(reload(user));
    }
    lines.join("\n")
}

/// 管理操作（安裝、核准、解除安裝）被小工具拒絕或失敗。
pub fn admin_failed(p: &Problem) -> String {
    cause(p)
}

pub fn switch_error(e: &SwitchError) -> String {
    match e {
        SwitchError::TimedOut => tr("helper.timeout"),
        SwitchError::Start(e) => trf("helper.start", &[("err", e)]),
    }
}

/// 還沒執行到小工具就失敗。
pub fn admin_error(e: &AdminError) -> String {
    match e {
        AdminError::Cancelled => tr("err.elevate_cancelled"),
        AdminError::Start(e) => trf("helper.start", &[("err", e)]),
        AdminError::Failed { code, stderr } => match code {
            Some(TAMPERED_EXIT) => tr("helper.tampered"),
            Some(UNSAFE_EXIT) => trf("helper.unsafe_folder", &[("err", stderr)]),
            _ => trf(
                "err.elevate_failed",
                &[
                    ("status", &code.map_or("?".into(), |c| c.to_string())),
                    ("err", stderr),
                ],
            ),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machelper::testkit::uid;

    const ALL: [Code; 29] = [
        Code::Usage,
        Code::NotRoot,
        Code::BadCaller,
        Code::BadRequest,
        Code::Busy,
        Code::NotInstalled,
        Code::ListInvalid,
        Code::CallerMismatch,
        Code::NotApproved,
        Code::ListFull,
        Code::ServiceMissing,
        Code::ServiceStopped,
        Code::AppSignatureInvalid,
        Code::AppNotOfficial,
        Code::AppCheckFailed,
        Code::LaunchdQuery,
        Code::ConfigUnreadable,
        Code::ConfigInvalid,
        Code::StopFailed,
        Code::BackupFailed,
        Code::WriteFailed,
        Code::StartFailed,
        Code::VerifyFailed,
        Code::StagedInvalid,
        Code::SudoersRejected,
        Code::InstallFailed,
        Code::UninstallFailed,
        Code::IsolateFailed,
        Code::Interrupted,
    ];

    fn problem(code: Code, config_original: bool, services: Services) -> Problem {
        Problem {
            code: Some(code),
            text: code.as_str().into(),
            config_original,
            services,
        }
    }

    /// 查不到翻譯時 `tr` 會回傳鍵本身，變數沒有代入時會留下大括號。
    fn assert_translated(text: &str) {
        assert!(!text.contains("helper."), "{text}");
        assert!(!text.contains(['{', '}']), "{text}");
    }

    #[test]
    fn every_code_has_a_message() {
        for code in ALL {
            for services in [
                Services::Untouched,
                Services::Running,
                Services::Unconfirmed,
            ] {
                for original in [true, false] {
                    assert_translated(&switch_failed(&problem(code, original, services), uid()));
                }
            }
            assert_translated(&admin_failed(&problem(code, true, Services::Untouched)));
        }
        let unknown = Problem {
            code: None,
            text: "new_code".into(),
            config_original: false,
            services: Services::Unconfirmed,
        };
        assert!(admin_failed(&unknown).contains("new_code"));
        for e in [
            AdminError::Cancelled,
            AdminError::Start("x".into()),
            AdminError::Failed {
                code: None,
                stderr: "x".into(),
            },
            AdminError::Failed {
                code: Some(TAMPERED_EXIT),
                stderr: "x".into(),
            },
            AdminError::Failed {
                code: Some(UNSAFE_EXIT),
                stderr: "x".into(),
            },
        ] {
            assert_translated(&admin_error(&e));
        }
        assert_translated(&switch_error(&SwitchError::TimedOut));
        assert_translated(&switch_error(&SwitchError::Start("x".into())));
    }

    /// 服務可能停著時，一定要告訴使用者怎麼恢復，而且指令可以直接複製。
    #[test]
    fn a_stopped_service_comes_with_instructions() {
        let steps = [
            "sudo launchctl bootstrap system /Library/LaunchDaemons/com.carriez.RustDesk_service.plist",
            "launchctl bootstrap gui/501 /Library/LaunchAgents/com.carriez.RustDesk_server.plist",
        ];
        let has_steps = |text: &str| steps.iter().all(|s| text.lines().any(|l| l == *s));
        for p in [
            problem(Code::StartFailed, true, Services::Unconfirmed),
            problem(Code::ServiceStopped, true, Services::Untouched),
            problem(Code::Interrupted, false, Services::Unconfirmed),
        ] {
            assert!(has_steps(&switch_failed(&p, uid())), "{p:?}");
        }
        // 已經恢復執行就不需要
        for p in [
            problem(Code::StartFailed, true, Services::Running),
            problem(Code::AppNotOfficial, true, Services::Untouched),
        ] {
            assert!(!has_steps(&switch_failed(&p, uid())), "{p:?}");
        }
    }

    /// 只有確定時才能說「已還原」或「沒有變更」。
    #[test]
    fn the_state_is_never_overstated() {
        let text = |original, services| {
            switch_failed(&problem(Code::StartFailed, original, services), uid())
        };
        let restored = tr("helper.state_restored");
        let untouched = tr("helper.state_untouched");
        let running = tr("helper.services_running");
        for services in [Services::Running, Services::Unconfirmed] {
            assert!(!text(false, services).contains(&restored));
            assert!(!text(true, services).contains(&untouched));
            assert!(text(true, services).contains(&restored));
        }
        assert!(!text(true, Services::Unconfirmed).contains(&running));
        assert!(text(true, Services::Untouched).contains(&untouched));
    }
}
