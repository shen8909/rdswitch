//! 啟動時確認本程式自己的安裝位置只有系統管理員能更改，否則說明原因並結束。
//!
//! 本程式以系統管理員身分執行（`requireAdministrator`）。安裝程式允許自訂資料夾；裝在一般使用者
//! 可寫入的位置時，其他程式可以替換執行檔或放進 DLL，等使用者同意 UAC 就得到系統管理員權限。
//! 判斷規則與執行 RustDesk 之前的檢查相同，見 `winexetrust`。
//!
//! 無法判定時（讀不到權限、路徑經過連結、查不到本程式有沒有提升權限）一律拒絕（fail closed）。
//! 只有兩種情況不檢查：
//! - 確定沒有提升權限：沒有額外的權限可以被取得。
//! - debug 建置（`cargo run`、`tauri dev`）：編譯輸出的資料夾本來就讓開發者寫入。
//!   由編譯設定決定，不提供環境變數或參數，正式版沒有關閉這個檢查的方法。
//!
//! 限制：Windows 在執行 `main` 之前就已經載入靜態匯入的 DLL，而且會先找執行檔所在的資料夾。
//! 已經放在那裡的假 DLL 比這個檢查更早執行，這裡擋不住，它也能讓檢查失效。
//! 這個檢查的作用是不讓程式在這種位置繼續使用，並擋下之後才載入的 DLL。
//!
//! 通過之後不繼續持有檔案：非管理員無法更改任何一層，結果不會失效；繼續持有反而會擋住更新。

use super::winexetrust::{self, Reason, Untrusted};
use super::Elevation;
use crate::i18n::trf;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::{env, io, process};
use windows_sys::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND,
};

/// 查不到自己的路徑時，用來指稱本程式的檔名。
const UNKNOWN_EXE: &str = "rdswitch.exe";

/// 安裝位置不可信時結束程式，不會返回。
pub fn enforce() {
    let result = check(
        cfg!(debug_assertions),
        super::elevation(),
        env::current_exe(),
    );
    if let Err(problem) = result {
        refuse(&problem);
    }
}

fn check(
    debug_build: bool,
    elevation: Elevation,
    exe: io::Result<PathBuf>,
) -> Result<(), Untrusted> {
    if debug_build || !elevation.requires_strict_checks() {
        return Ok(());
    }
    let exe = exe.map_err(|e| Untrusted {
        path: UNKNOWN_EXE.into(),
        reason: Reason::Unreadable(e),
    })?;
    winexetrust::verify(&exe).map(drop)
}

fn refuse(problem: &Untrusted) -> ! {
    // 顯示訊息的過程會載入更多系統 DLL：先排除執行檔所在的資料夾
    // SAFETY: 只傳入常數旗標，沒有指標參數。
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } == 0 {
        let e = io::Error::last_os_error();
        crate::logging::warn("startup", &format!("無法限制 DLL 的載入位置：{e}"));
    }
    let exe = env::current_exe().unwrap_or_else(|_| UNKNOWN_EXE.into());
    crate::logging::error(
        "startup",
        &format!(
            "拒絕啟動 {}，無法確認安裝位置只有系統管理員能更改：{problem}",
            exe.display()
        ),
    );
    show_error(&message(&exe, problem, &recommended_folder()));
    process::exit(1)
}

/// 說明哪個位置有問題（可能是 `exe` 的某一層上層資料夾）、原因，以及怎麼改裝到 `folder`。
fn message(exe: &Path, problem: &Untrusted, folder: &Path) -> String {
    trf(
        "err.unsafe_install",
        &[
            ("exe", &exe.display().to_string()),
            ("path", &problem.path.display().to_string()),
            ("reason", &super::trust_reason(&problem.reason)),
            ("folder", &folder.display().to_string()),
        ],
    )
}

/// 安裝程式的預設位置。只用於顯示，查不到時以資料夾名稱代替。
fn recommended_folder() -> PathBuf {
    super::known_folder(&super::FOLDERID_PROGRAM_FILES)
        .unwrap_or_else(|_| PathBuf::from("Program Files"))
        .join("rdswitch")
}

/// 顯示錯誤並等待使用者關閉。這時還沒有任何視窗，使用系統內建的訊息方塊。
fn show_error(text: &str) {
    let wide = |s: &str| s.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (text, title) = (wide(text), wide("rdswitch"));
    // SAFETY: 兩個字串都以 NUL 結尾，在呼叫期間有效；沒有擁有者視窗時傳 null（文件允許）。
    let shown = unsafe {
        MessageBoxW(
            null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        )
    };
    if shown == 0 {
        let e = io::Error::last_os_error();
        crate::logging::error("startup", &format!("無法顯示拒絕啟動的說明：{e}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::winacl::Violation;

    const CHECKED: [Elevation; 2] = [Elevation::Elevated, Elevation::Unknown];

    /// 使用者自己的暫存資料夾裡的執行檔，相當於把程式裝到一般使用者可寫入的位置。
    fn user_writable_install() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("rdswitch.exe");
        std::fs::write(&exe, b"x").unwrap();
        (dir, exe)
    }

    /// 權限不明時與已提升相同：拒絕。
    #[test]
    fn a_user_writable_install_is_refused_when_elevated_or_unknown() {
        let (_dir, exe) = user_writable_install();
        for elevation in CHECKED {
            let e = check(false, elevation, Ok(exe.clone())).unwrap_err();
            assert!(matches!(e.reason, Reason::Acl(_)), "{e:?}");
            assert!(e.to_string().contains(&e.path.display().to_string()));
        }
    }

    #[test]
    fn a_location_that_cannot_be_determined_is_refused() {
        let (dir, _) = user_writable_install();
        let network = PathBuf::from(r"\\192.0.2.1\share\rdswitch.exe");
        for elevation in CHECKED {
            let no_path = check(false, elevation, Err(io::Error::other("模擬查詢失敗")));
            assert!(matches!(no_path.unwrap_err().reason, Reason::Unreadable(_)));
            let remote = check(false, elevation, Ok(network.clone()));
            assert!(matches!(remote.unwrap_err().reason, Reason::NotLocalPath));
            assert!(check(false, elevation, Ok(dir.path().join("missing.exe"))).is_err());
        }
    }

    /// 只有系統管理員能更改的位置不可誤擋。Program Files 本身由 `winexetrust` 的測試涵蓋。
    #[test]
    fn an_admin_only_location_is_accepted() {
        // 不用 System32：那裡有數千個 DLL，都會列入檢查
        let exe = crate::platform::windows_dir().join("regedit.exe");
        for elevation in CHECKED {
            check(false, elevation, Ok(exe.clone())).unwrap();
        }
    }

    #[test]
    fn debug_builds_and_unelevated_processes_are_not_checked() {
        let (_dir, exe) = user_writable_install();
        check(false, Elevation::Standard, Ok(exe.clone())).unwrap();
        for elevation in CHECKED {
            check(true, elevation, Ok(exe.clone())).unwrap();
        }
    }

    #[test]
    fn the_message_names_the_place_the_reason_and_where_to_install() {
        let sid = "S-1-5-32-545";
        let exe = r"D:\Tools\rdswitch\rdswitch.exe";
        let problem = Untrusted {
            path: r"D:\Tools".into(),
            reason: Reason::Acl(Violation::Writable {
                sid: sid.into(),
                mask: 0x2,
            }),
        };
        let folder = recommended_folder();
        assert!(folder.is_absolute() && folder.ends_with("rdswitch"));
        let text = message(Path::new(exe), &problem, &folder);
        // 各占一行的結尾，才容易閱讀與複製
        for part in [exe, r"D:\Tools", sid, &folder.display().to_string()] {
            assert!(text.lines().any(|l| l.ends_with(part)), "{part}: {text}");
        }
        assert!(!text.contains('{'), "{text}");
    }
}
