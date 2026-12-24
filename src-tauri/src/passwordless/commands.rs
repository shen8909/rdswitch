//! 前端呼叫的命令：接收輸入、在操作閘門內執行流程，並更新畫面。沒有流程邏輯。

use super::model::View;
use super::usecase::Passwordless;
use super::with_system;
use crate::gate::OPERATIONS;
use crate::{logging, profiles};
use tauri::AppHandle;

/// 執行一項會改變狀態的操作。同一次操作的紀錄共用一個 correlation ID；失敗時也可能改變了一部分，
/// 所以不論成敗都更新畫面。
fn change<T>(
    app: &AppHandle,
    f: impl FnOnce(&Passwordless) -> Result<T, String>,
) -> Result<T, String> {
    let result = OPERATIONS.run(|| {
        logging::in_scope(&logging::new_correlation_id(), || {
            with_system(f).inspect_err(|e| logging::error("passwordless", e))
        })
    });
    crate::OBSERVED.invalidate();
    crate::refresh_tray(app);
    result
}

#[tauri::command(async)]
pub fn get_passwordless() -> Result<View, String> {
    with_system(|p| p.view(&profiles::all()?))
}

/// 安裝（或修復、更新）小工具並核准 `approve`，成功後開啟。回傳原有的核准清單是否被重設。
#[tauri::command(async)]
pub fn install_passwordless(app: AppHandle, approve: Vec<String>) -> Result<bool, String> {
    change(&app, |p| p.install(&approve, &profiles::all()?))
}

#[tauri::command(async)]
pub fn uninstall_passwordless(app: AppHandle) -> Result<(), String> {
    change(&app, |p| p.uninstall())
}

#[tauri::command(async)]
pub fn change_approvals(
    app: AppHandle,
    approve: Vec<String>,
    revoke: Vec<String>,
) -> Result<(), String> {
    change(&app, |p| {
        p.change_approvals(&approve, &revoke, &profiles::all()?)
    })
}

#[tauri::command(async)]
pub fn set_passwordless(app: AppHandle, enabled: bool) -> Result<(), String> {
    change(&app, |p| p.set_enabled(enabled))
}
