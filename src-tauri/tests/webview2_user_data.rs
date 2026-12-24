//! 正式程式以系統管理員權限執行時，用環境變數指定 WebView2 的使用者資料夾
//! （見 src/platform/winwebview.rs）。這裡以電腦上安裝的 WebView2 確認它真的被採用，而且優先於建立視窗時
//! 指定的位置，原則（HKCU）因此也無法改變它。CI 以系統管理員權限執行，升級 loader 之後若新版在提升權限時
//! 忽略這個變數，這個測試會失敗。
#![cfg(windows)]

use std::env;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use webview2_com::CreateCoreWebView2EnvironmentCompletedHandler;
use webview2_com::Microsoft::Web::WebView2::Win32::{
    CreateCoreWebView2EnvironmentWithOptions, ICoreWebView2Environment, ICoreWebView2Environment7,
};
use windows::core::{Error, Interface, Result, HSTRING, PCWSTR, PWSTR};
use windows::Win32::Foundation::E_POINTER;
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_APARTMENTTHREADED};

const DATA_VARIABLE: &str = "WEBVIEW2_USER_DATA_FOLDER";

/// 以 `folder` 建立 WebView2 的執行環境，回傳它實際使用的使用者資料夾。不建立視窗，也不啟動瀏覽器行程。
fn data_folder_used(folder: &Path) -> Result<PathBuf> {
    let folder = HSTRING::from(folder);
    let (sender, receiver) = mpsc::channel();
    CreateCoreWebView2EnvironmentCompletedHandler::wait_for_async_operation(
        Box::new(move |handler| {
            // SAFETY: folder 在呼叫期間有效，其他參數可以是 null；這個執行緒已初始化為 STA。
            unsafe {
                CreateCoreWebView2EnvironmentWithOptions(PCWSTR::null(), &folder, None, &handler)
            }
            .map_err(webview2_com::Error::WindowsError)
        }),
        Box::new(move |status, environment| {
            status?;
            let _ = sender.send(environment);
            Ok(())
        }),
    )
    .map_err(|e| match e {
        webview2_com::Error::WindowsError(e) => e,
        other => panic!("{other}"),
    })?;
    let environment: Option<ICoreWebView2Environment> = receiver.recv().unwrap();
    let environment = environment.ok_or(Error::from(E_POINTER))?;
    let environment: ICoreWebView2Environment7 = environment.cast()?;
    let mut used = PWSTR::null();
    // SAFETY: used 是有效的輸出指標；成功時是以 NUL 結尾的字串，依文件以 CoTaskMemFree 釋放，只釋放一次。
    unsafe {
        environment.UserDataFolder(&mut used)?;
        let path = used.to_string();
        CoTaskMemFree(Some(used.as_ptr().cast()));
        Ok(path?.into())
    }
}

/// 這個檔案只有一個測試，變更整個行程的環境變數不會影響其他測試。
#[test]
fn the_folder_from_the_environment_wins() {
    env::remove_var(DATA_VARIABLE);
    if let Err(e) = tauri::webview_version() {
        // CI 的電腦都有 WebView2；找不到時不可當成通過
        if cfg!(ci) {
            panic!("沒有安裝 WebView2（{e}）");
        }
        eprintln!("略過：沒有安裝 WebView2（{e}）");
        return;
    }
    // SAFETY: 這個執行緒還沒有使用過 COM；測試行程結束前不需要解除初始化。
    unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.unwrap();
    let (window, pinned) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    // 對照組：沒有環境變數時採用建立視窗時指定的位置
    assert_eq!(data_folder_used(window.path()).unwrap(), window.path());
    env::set_var(DATA_VARIABLE, pinned.path());
    assert_eq!(data_folder_used(window.path()).unwrap(), pinned.path());
}
