//! 解除安裝程式以 `rdswitch.exe --remove-data` 移除資料（見 src/platform/winuninstall.rs 與
//! windows/remove-data.nsh）。這裡執行編譯出來的主程式，確認它只做這件事就結束，不會啟動畫面。
#![cfg(windows)]

use std::path::Path;
use std::process::{Child, Command};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use std::{env, fs, process, thread};

const LIMIT: Duration = Duration::from_secs(60);

/// 每次執行都會移除共用的資料夾，會移除資料的測試一次只做一個。
static REAL_FOLDERS: Mutex<()> = Mutex::new(());

/// 前一個測試失敗時照樣取得，才不會連帶讓這一個也失敗；鎖沒有保護任何資料。
fn one_at_a_time() -> MutexGuard<'static, ()> {
    REAL_FOLDERS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 逾時或測試失敗時也要結束，不留下執行中的程式。
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn exit_code(args: &[&str]) -> Option<i32> {
    let mut app = Running(
        Command::new(env!("CARGO_BIN_EXE_rdswitch"))
            .args(args)
            // 主程式要求系統管理員權限；以一般權限測試時照目前的權限執行，不提升
            .env("__COMPAT_LAYER", "RunAsInvoker")
            .spawn()
            .unwrap(),
    );
    let start = Instant::now();
    while start.elapsed() < LIMIT {
        if let Some(status) = app.0.try_wait().unwrap() {
            return status.code();
        }
        thread::sleep(Duration::from_millis(50));
    }
    panic!("{args:?} 沒有結束，可能啟動了畫面");
}

/// 不認得的參數不移除任何東西，所以在任何電腦上都可以執行。
#[test]
fn unknown_options_are_refused_without_starting_the_app() {
    assert_eq!(exit_code(&["--remove-data", "--unknown"]), Some(2));
}

/// 正式的位置與真正的主程式：junction 只移除連結，它指向的內容不變。
#[test]
#[cfg_attr(
    not(ci),
    ignore = "需要系統管理員權限，而且會移除這台電腦上本程式的 WebView2 資料；CI 會執行"
)]
fn the_shared_folder_is_removed_without_following_junctions() {
    let _guard = one_at_a_time();
    let data = Path::new(&env::var_os("ProgramFiles").unwrap()).join("rdswitch-webview-data");
    let victim = env::temp_dir().join(format!("rdswitch-uninstall-test-{}", process::id()));
    let account = data.join("S-1-5-21-1");
    fs::create_dir_all(&victim).unwrap();
    fs::write(victim.join("keep.txt"), "keep").unwrap();
    fs::create_dir_all(&account).unwrap();
    fs::write(account.join("cache"), "x").unwrap();
    let linked = Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .args([&account.join("link"), &victim])
        .output()
        .unwrap();
    assert!(linked.status.success(), "{linked:?}");
    assert!(account.join("link").join("keep.txt").is_file());

    assert_eq!(exit_code(&["--remove-data"]), Some(0));
    assert!(!data.exists());
    assert!(victim.join("keep.txt").is_file());
    fs::remove_dir_all(&victim).unwrap();

    // 已經沒有資料夾時也算完成
    assert_eq!(exit_code(&["--remove-data"]), Some(0));
}

/// GitHub 的 Windows 執行環境停用了 UAC，沒有較低的權限可用：使用者的資料夾必須保留並回報未完成，
/// 不可改以系統管理員權限刪除。
#[test]
#[cfg_attr(
    not(ci),
    ignore = "會在使用者的 AppData 建立資料夾，並移除這台電腦上本程式的 WebView2 資料；CI 會執行"
)]
fn folders_of_the_user_are_kept_when_no_lower_rights_are_available() {
    let _guard = one_at_a_time();
    let folders = ["APPDATA", "LOCALAPPDATA"]
        .map(|name| Path::new(&env::var_os(name).unwrap()).join("dev.rdswitch.app"));
    // 已經有內容時失敗，不動到原有的資料。空的可以沿用：tests/capabilities.rs 的模擬視窗會讓 Tauri 建立它
    for folder in &folders {
        let used = fs::read_dir(folder).is_ok_and(|mut entries| entries.next().is_some());
        assert!(!used, "{} 已經有內容", folder.display());
    }
    for folder in &folders {
        fs::create_dir_all(folder).unwrap();
        fs::write(folder.join("keep.txt"), "keep").unwrap();
    }

    assert_eq!(exit_code(&["--remove-data", "--app-data"]), Some(1));
    for folder in &folders {
        assert!(folder.join("keep.txt").is_file(), "{}", folder.display());
        fs::remove_dir_all(folder).unwrap();
    }
}
