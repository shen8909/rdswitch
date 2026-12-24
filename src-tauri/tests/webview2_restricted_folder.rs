//! 正式程式以系統管理員權限執行時，WebView2 的使用者資料夾只有 SYSTEM 與 Administrators 能存取
//! （見 src/platform/winwebdata.rs）。這裡確認瀏覽器在這種資料夾下仍能啟動並載入本程式的畫面：
//! CI 以系統管理員權限執行，條件與正式環境相同；以一般權限執行時，改成只有自己與 SYSTEM 能存取。
#![cfg(windows)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::time::Duration;
use std::{env, fs, io, process, thread};
use tauri::Manager;

/// index.html 的標題；看到它代表畫面真的載入了，不是空白或錯誤頁。
const TITLE: &str = "rdswitch";
const LIMIT: Duration = Duration::from_secs(60);

struct Folder(PathBuf);

impl Drop for Folder {
    /// 瀏覽器的行程比本程式晚結束，期間檔案刪不掉。
    fn drop(&mut self) {
        for _ in 0..40 {
            if fs::remove_dir_all(&self.0).is_ok() {
                return;
            }
            thread::sleep(Duration::from_millis(250));
        }
        eprintln!("無法移除 {}", self.0.display());
    }
}

/// 能寫入 Program Files 就是以系統管理員權限執行。
fn restricted_folder() -> Folder {
    let name = format!("rdswitch-webview-test-{}", process::id());
    let protected = Path::new(&env::var_os("ProgramFiles").unwrap()).join(&name);
    let (folder, principal) = match fs::create_dir(&protected) {
        Ok(()) => (protected, "*S-1-5-32-544".to_owned()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let folder = env::temp_dir().join(&name);
            fs::create_dir(&folder).unwrap();
            let own = |name| env::var(name).unwrap();
            let account = format!(r"{}\{}", own("USERDOMAIN"), own("USERNAME"));
            (folder, account)
        }
        Err(e) => panic!("{e}"),
    };
    let folder = Folder(folder);
    let done = Command::new("icacls")
        .arg(&folder.0)
        .args(["/inheritance:r", "/grant:r"])
        .arg(format!("{principal}:(OI)(CI)F"))
        .arg("*S-1-5-18:(OI)(CI)F")
        .output()
        .unwrap();
    assert!(done.status.success(), "{done:?}");
    folder
}

#[test]
fn the_window_loads_from_a_restricted_folder() {
    if let Err(e) = tauri::webview_version() {
        // CI 的電腦都有 WebView2；找不到時不可當成通過
        if cfg!(ci) {
            panic!("沒有安裝 WebView2（{e}）");
        }
        eprintln!("略過：沒有安裝 WebView2（{e}）");
        return;
    }
    let folder = restricted_folder();
    let data = folder.0.clone();
    let (sender, titles) = mpsc::channel();
    let app = tauri::Builder::default()
        .any_thread()
        .setup(move |app| {
            let config = app.config().app.windows[0].clone(); // 正式的設定，視窗不會顯示
            tauri::WebviewWindowBuilder::from_config(app.handle(), &config)?
                .data_directory(data)
                .on_document_title_changed(move |_, title| {
                    let _ = sender.send(title);
                })
                .build()?;
            Ok(())
        })
        .build(tauri::generate_context!())
        .unwrap();
    let handle = app.handle().clone();
    let waiting = thread::spawn(move || {
        let loaded = loop {
            match titles.recv_timeout(LIMIT) {
                Ok(title) if title == TITLE => break true,
                Ok(_) => {}
                Err(_) => break false,
            }
        };
        // 先關閉視窗，瀏覽器才會結束並放開檔案
        for window in handle.webview_windows().values() {
            window.destroy().unwrap();
        }
        handle.exit(0);
        loaded
    });
    app.run_return(|_, _| {});
    assert!(waiting.join().unwrap(), "畫面沒有在時限內載入");
    assert!(folder.0.join("EBWebView").is_dir());
}
