//! 小工具的錯誤。
//!
//! `Code` 是給呼叫端（介面）的穩定代碼，由介面對應成四種語言的訊息；
//! `detail` 只寫進系統日誌，不回傳給呼叫者——呼叫者沒有 root 權限，不該從錯誤訊息得知
//! root 檔案的內容。`detail` 本身也不可放入檔案內容。

use serde::de::value::{Error, StrDeserializer};
use serde::de::IntoDeserializer;
use serde::Deserialize;
use std::io;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Code {
    /// 參數不是任何已知的指令。
    Usage,
    /// 不是以 root 執行。
    NotRoot,
    /// 無法確認呼叫者是一般使用者（SUDO_UID 缺少或不合法）。
    BadCaller,
    /// stdin 的內容不合格式。
    BadRequest,
    /// 另一個小工具正在執行。
    Busy,
    /// 小工具尚未安裝（沒有核准清單）。
    NotInstalled,
    /// 核准清單損毀、被竄改或權限不安全。
    ListInvalid,
    /// 呼叫者不是安裝時核准的使用者。
    CallerMismatch,
    /// 這個 ID 不在核准清單內。
    NotApproved,
    /// 核准清單已滿。
    ListFull,
    /// 找不到 RustDesk 的服務定義，或其權限不安全。
    ServiceMissing,
    /// RustDesk 的服務沒有在執行（例如被管理員停止）；切換不會替管理員啟動它。
    ServiceStopped,
    /// RustDesk 的簽章無效：沒有簽章、內容被改過，或 App 不存在。
    AppSignatureInvalid,
    /// RustDesk 有有效的簽章，但不是官方簽署的。
    AppNotOfficial,
    /// 無法執行簽章檢查，因此不能確認 RustDesk 是否可信。
    AppCheckFailed,
    /// 無法查詢 launchd 的狀態（例如使用者沒有登入圖形介面）。
    LaunchdQuery,
    /// root 設定檔無法讀取或權限不安全。
    ConfigUnreadable,
    /// root 設定檔不是能安全修改的 TOML。
    ConfigInvalid,
    StopFailed,
    BackupFailed,
    WriteFailed,
    StartFailed,
    /// 啟動後讀回的設定不是預期的伺服器。
    VerifyFailed,
    /// 安裝來源不存在或權限不安全。
    StagedInvalid,
    /// visudo 不接受產生的規則。
    SudoersRejected,
    InstallFailed,
    UninstallFailed,
    /// 無法建立獨立的行程來執行。什麼都還沒做。
    IsolateFailed,
    /// 執行的行程意外結束，不知道做到哪裡。
    Interrupted,
}

impl Code {
    /// 介面由 `as_str` 的文字還原代碼；不認得的（例如較新的小工具）回傳 `None`。
    #[allow(dead_code)]
    pub fn parse(text: &str) -> Option<Self> {
        let text: StrDeserializer<Error> = text.into_deserializer();
        Self::deserialize(text).ok()
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Usage => "usage",
            Self::NotRoot => "not_root",
            Self::BadCaller => "bad_caller",
            Self::BadRequest => "bad_request",
            Self::Busy => "busy",
            Self::NotInstalled => "not_installed",
            Self::ListInvalid => "list_invalid",
            Self::CallerMismatch => "caller_mismatch",
            Self::NotApproved => "not_approved",
            Self::ListFull => "list_full",
            Self::ServiceMissing => "service_missing",
            Self::ServiceStopped => "service_stopped",
            Self::AppSignatureInvalid => "app_signature_invalid",
            Self::AppNotOfficial => "app_not_official",
            Self::AppCheckFailed => "app_check_failed",
            Self::LaunchdQuery => "launchd_query",
            Self::ConfigUnreadable => "config_unreadable",
            Self::ConfigInvalid => "config_invalid",
            Self::StopFailed => "stop_failed",
            Self::BackupFailed => "backup_failed",
            Self::WriteFailed => "write_failed",
            Self::StartFailed => "start_failed",
            Self::VerifyFailed => "verify_failed",
            Self::StagedInvalid => "staged_invalid",
            Self::SudoersRejected => "sudoers_rejected",
            Self::InstallFailed => "install_failed",
            Self::UninstallFailed => "uninstall_failed",
            Self::IsolateFailed => "isolate_failed",
            Self::Interrupted => "interrupted",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub code: Code,
    /// 只供系統日誌使用的技術說明（英文），不含檔案內容。
    pub detail: String,
}

impl Fault {
    pub fn new(code: Code, detail: impl Into<String>) -> Self {
        Self {
            code,
            detail: detail.into(),
        }
    }

    /// 把 I/O 錯誤轉成 `code`；`what` 說明當時在做什麼。
    pub fn io(code: Code, what: &str) -> impl FnOnce(io::Error) -> Self + '_ {
        move |e| Self::new(code, format!("{what}: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 介面以文字還原代碼，所以兩個方向必須一致。
    #[test]
    fn codes_survive_a_round_trip_through_text() {
        for code in [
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
        ] {
            assert_eq!(Code::parse(code.as_str()), Some(code));
        }
        for unknown in ["", "internal", "Busy", "busy "] {
            assert_eq!(Code::parse(unknown), None, "{unknown:?}");
        }
    }
}
