//! 向 Windows 的服務控制管理員（SCM）查詢服務狀態。只要求連線與查詢狀態的權限。

use super::service::ServiceState;
use std::io;
use std::ptr::null;
use windows_sys::Win32::System::Services::{
    CloseServiceHandle, OpenSCManagerW, OpenServiceW, QueryServiceStatus, SC_HANDLE,
    SC_MANAGER_CONNECT, SERVICE_QUERY_STATUS, SERVICE_RUNNING, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE,
};

/// 開啟中的 SCM 或服務代碼；丟棄時關閉。
struct ScHandle(SC_HANDLE);

impl ScHandle {
    /// 接管剛開啟的代碼；null 代表開啟失敗，回傳系統的錯誤。
    fn opened(handle: SC_HANDLE) -> io::Result<Self> {
        if handle.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(handle))
        }
    }
}

impl Drop for ScHandle {
    fn drop(&mut self) {
        // SAFETY: 代碼由 OpenSCManagerW 或 OpenServiceW 成功開啟，只在這裡關閉一次。
        unsafe { CloseServiceHandle(self.0) };
    }
}

/// 名稱為 `name` 的服務目前的狀態；查詢失敗（包含服務不存在）是 `Unknown`。
pub fn state(name: &str) -> ServiceState {
    match current_state(name) {
        Ok(state) => state_of(state),
        Err(e) => ServiceState::Unknown(e.to_string()),
    }
}

fn state_of(current: SERVICE_STATUS_CURRENT_STATE) -> ServiceState {
    if current == SERVICE_RUNNING {
        ServiceState::Running
    } else {
        ServiceState::NotRunning
    }
}

fn current_state(name: &str) -> io::Result<SERVICE_STATUS_CURRENT_STATE> {
    let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
    // SAFETY: 兩個 null 分別代表本機與預設的服務資料庫。
    let manager = ScHandle::opened(unsafe { OpenSCManagerW(null(), null(), SC_MANAGER_CONNECT) })?;
    // SAFETY: manager 有效；name 以 NUL 結尾。
    let service =
        ScHandle::opened(unsafe { OpenServiceW(manager.0, name.as_ptr(), SERVICE_QUERY_STATUS) })?;
    let mut status = SERVICE_STATUS::default();
    // SAFETY: service 有效且具有 SERVICE_QUERY_STATUS；status 指向可寫入的區域變數。
    if unsafe { QueryServiceStatus(service.0, &mut status) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(status.dwCurrentState)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::System::Services::{
        SERVICE_CONTINUE_PENDING, SERVICE_PAUSED, SERVICE_PAUSE_PENDING, SERVICE_START_PENDING,
        SERVICE_STOPPED, SERVICE_STOP_PENDING,
    };

    #[test]
    fn only_the_running_state_counts() {
        assert_eq!(state_of(SERVICE_RUNNING), ServiceState::Running);
        for other in [
            SERVICE_STOPPED,
            SERVICE_START_PENDING,
            SERVICE_STOP_PENDING,
            SERVICE_CONTINUE_PENDING,
            SERVICE_PAUSE_PENDING,
            SERVICE_PAUSED,
            0,
        ] {
            assert_eq!(state_of(other), ServiceState::NotRunning, "{other}");
        }
    }

    /// RPC 服務是 Windows 運作的必要條件，一定在執行，一般使用者也能查詢。
    #[test]
    fn real_service_is_reported_as_running() {
        assert_eq!(state("RpcSs"), ServiceState::Running);
    }

    #[test]
    fn missing_service_is_not_reported_as_stopped() {
        let state = state("rdswitch-no-such-service");
        assert!(matches!(state, ServiceState::Unknown(_)), "{state:?}");
        assert!(state.ensure_running().is_err());
    }
}
