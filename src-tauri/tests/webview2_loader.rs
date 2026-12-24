//! 正式程式以系統管理員權限執行時，用環境變數指定 WebView2 的位置（見 src/platform/winwebview.rs）。
//! 這裡確認連結進來的 loader 真的採用它。CI 以系統管理員權限執行，因此升級 loader 之後，
//! 若新版在提升權限時忽略這個變數，這個測試會失敗。
#![cfg(all(windows, target_arch = "x86_64"))]

use std::path::Path;
use std::{env, fs};

const FOLDER_VARIABLE: &str = "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER";

/// 以有版本資訊的系統 DLL 冒充 WebView2 的 DLL，不需要安裝 WebView2；查詢版本只讀取檔案，不會載入它。
/// 這個檔案只有一個測試，變更整個行程的環境變數不會影響其他測試。
#[test]
fn the_loader_uses_the_folder_from_the_environment() {
    env::remove_var(FOLDER_VARIABLE);
    let installed = tauri::webview_version().ok();

    let folder = tempfile::tempdir().unwrap();
    let client = folder.path().join("EBWebView").join("x64");
    fs::create_dir_all(&client).unwrap();
    let client = client.join("EmbeddedBrowserWebView.dll");
    let system = env::var_os("SystemRoot").unwrap();
    let source = Path::new(&system).join("System32").join("version.dll");
    fs::copy(source, &client).unwrap();
    env::set_var(FOLDER_VARIABLE, folder.path());
    let used = tauri::webview_version().unwrap();
    assert!(used.starts_with("10."), "{used}"); // Windows 的版本
    assert_ne!(Some(used), installed);

    // 指定的位置不能用時，也不改用已安裝的版本
    fs::remove_file(&client).unwrap();
    assert!(tauri::webview_version().is_err());
}
