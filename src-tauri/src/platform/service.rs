//! RustDesk 的系統服務是不是正在執行，以及沒有執行時的拒絕訊息。
//!
//! `rustdesk --option` 連不上執行中的 RustDesk 時不會失敗：寫入會改成存進「呼叫者自己」的
//! 設定檔，讀取也來自同一個檔案，所以讀回驗證一定相符，服務的設定卻沒有變
//! （RustDesk 原始碼 `src/ipc.rs` 的 `set_options` 與 `get_options_async`，1.2.0 至 1.4.3 與
//! 目前的 master 都是如此）。因此必須在執行 `--option` 之前先確認服務正在執行。
//!
//! 服務剛進入執行中、管道還沒建立好的短暫時間無法由此分辨。

use crate::i18n::{tr, trf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceState {
    Running,
    /// 確定沒有在執行；啟動中、停止中與暫停也算，這時不保證能收到新的設定。
    NotRunning,
    /// 查不到；內容是原因。
    Unknown(String),
}

impl ServiceState {
    /// 只有確定正在執行才可以繼續。訊息不提「沒有變更」：切換途中服務停止時也會用到。
    pub fn ensure_running(&self) -> Result<(), String> {
        match self {
            Self::Running => Ok(()),
            Self::NotRunning => Err(tr("err.service_stopped")),
            Self::Unknown(reason) => Err(trf("err.service_unknown", &[("err", reason)])),
        }
    }
}

/// 解讀 `systemctl is-active` 的輸出（查詢單一服務時只有一行狀態）。只接受完全相符的狀態；
/// 沒有輸出代表 systemctl 本身失敗，例如系統不是以 systemd 啟動。
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
pub fn parse_is_active(stdout: &str, stderr: &str) -> ServiceState {
    match stdout.trim() {
        "active" => ServiceState::Running,
        "inactive" | "failed" | "activating" | "deactivating" => ServiceState::NotRunning,
        _ => {
            let reason: String = stderr
                .trim()
                .chars()
                .filter(|c| !c.is_control())
                .take(200)
                .collect();
            ServiceState::Unknown(if reason.is_empty() {
                "systemctl is-active".into()
            } else {
                reason
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_running_service_is_accepted() {
        assert_eq!(ServiceState::Running.ensure_running(), Ok(()));
        let stopped = ServiceState::NotRunning.ensure_running().unwrap_err();
        assert_eq!(stopped, tr("err.service_stopped"));
        let unknown = ServiceState::Unknown("access denied".into())
            .ensure_running()
            .unwrap_err();
        assert!(unknown.contains("access denied"), "{unknown}");
        assert_ne!(stopped, unknown);
    }

    #[test]
    fn systemctl_output_is_matched_exactly() {
        assert_eq!(parse_is_active("active\n", ""), ServiceState::Running);
        for not_running in ["inactive\n", "failed\n", "activating\n", "deactivating\n"] {
            assert_eq!(parse_is_active(not_running, ""), ServiceState::NotRunning);
        }
        for odd in ["", "\n", "active\nactive\n", "activeX\n", "unknown\n"] {
            assert!(
                matches!(parse_is_active(odd, ""), ServiceState::Unknown(_)),
                "{odd:?}"
            );
        }
        let no_systemd = "System has not been booted with systemd\u{1b}[0m\n";
        assert_eq!(
            parse_is_active("", no_systemd),
            ServiceState::Unknown("System has not been booted with systemd[0m".into())
        );
    }
}
