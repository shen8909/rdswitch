//! 前端呼叫的命令：接收輸入、在操作閘門內執行流程，並更新畫面。沒有流程邏輯。

use super::model::View;
use super::usecase::{Passwordless, Request};
use super::with_system;
use crate::gate::OPERATIONS;
use crate::{logging, profiles};
use tauri::AppHandle;

/// 執行一項操作；同一次操作的紀錄共用一個 correlation ID。
fn traced<T>(f: impl FnOnce(&Passwordless) -> Result<T, String>) -> Result<T, String> {
    logging::in_scope(&logging::new_correlation_id(), || {
        with_system(f).inspect_err(|e| logging::error("passwordless", e))
    })
}

/// 失敗時也可能改變了一部分，所以不論成敗都更新畫面。
fn refreshed<T>(app: &AppHandle, result: Result<T, String>) -> Result<T, String> {
    crate::OBSERVED.invalidate();
    crate::refresh_tray(app);
    result
}

/// 與其他行程互斥地執行管理操作；等不到其他行程而沒有執行時，也留下操作紀錄。
fn manage<T>(
    app: &AppHandle,
    request: Request,
    f: impl FnOnce(&Passwordless) -> Result<T, String>,
) -> Result<T, String> {
    let refused = |reason: &str| {
        // 原因由閘門回傳給前端；這裡只會因為平台不支援而失敗，`traced` 已經記錄
        let _ = traced(|p| {
            p.refused(&request, reason);
            Ok(())
        });
    };
    refreshed(app, OPERATIONS.run(refused, || traced(f)))
}

#[tauri::command(async)]
pub fn get_passwordless() -> Result<View, String> {
    with_system(|p| p.view(&profiles::all()?))
}

/// 安裝（或修復、更新）小工具並核准 `approve`，成功後開啟。回傳原有的核准清單是否被重設。
#[tauri::command(async)]
pub fn install_passwordless(app: AppHandle, approve: Vec<String>) -> Result<bool, String> {
    let request = Request::Install { approve: &approve };
    manage(&app, request, |p| p.install(&approve, &profiles::all()?))
}

#[tauri::command(async)]
pub fn uninstall_passwordless(app: AppHandle) -> Result<(), String> {
    manage(&app, Request::Uninstall, |p| p.uninstall())
}

#[tauri::command(async)]
pub fn change_approvals(
    app: AppHandle,
    approve: Vec<String>,
    revoke: Vec<String>,
) -> Result<(), String> {
    let request = Request::Change {
        approve: &approve,
        revoke: &revoke,
    };
    manage(&app, request, |p| {
        p.change_approvals(&approve, &revoke, &profiles::all()?)
    })
}

#[tauri::command(async)]
pub fn set_passwordless(app: AppHandle, enabled: bool) -> Result<(), String> {
    // 只寫入自己的設定，不必與其他帳號的切換互斥
    let set = || traced(|p| p.set_enabled(enabled));
    refreshed(&app, OPERATIONS.run_local(set))
}

/// 開啟程式時，要不要主動顯示安裝畫面；只有第一次會回傳 true。只記下已經顯示過，不安裝任何東西。
#[tauri::command(async)]
pub fn offer_passwordless() -> Result<bool, String> {
    OPERATIONS.run_local(|| traced(|p| p.offer_install()))
}
