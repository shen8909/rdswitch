//! 啟動時確認本程式自己的安裝位置只有系統管理員能更改，否則說明原因並結束。
//!
//! 本程式以系統管理員身分執行（`requireAdministrator`）。安裝程式允許自訂資料夾；裝在一般使用者
//! 可寫入的位置時，其他程式可以替換執行檔或放進 DLL，等使用者同意 UAC 就得到系統管理員權限。
//! 判斷規則與執行 RustDesk 之前的檢查相同，見 `winexetrust`；另外接受只有系統管理員能更改的
//! 資料夾連結（例如 Program Files 被移到其他磁碟），連結本身與實際位置都要通過完整的檢查。
//!
//! 無法判定時（讀不到權限、連結通往網路位置、查不到本程式有沒有提升權限）一律拒絕（fail closed）。
//! 檔案只是暫時被其他程式使用時會重試，仍然無法檢查才拒絕。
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
use std::time::Duration;
use std::{env, fs, io, process, thread};
use windows_sys::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND,
};

/// 查不到自己的路徑時，用來指稱本程式的檔名。
const UNKNOWN_EXE: &str = "rdswitch.exe";

/// 檔案使用中時，每次重試之前等待的時間，合計 1.5 秒。
/// 剛安裝完或剛開機時，防毒軟體可能正在處理這些檔案。
const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
];

/// 安裝位置不可信時結束程式，不會返回。`download_page`：說明中附上的下載網址，沒有時是空字串。
pub fn enforce(download_page: &str) {
    let result = check(
        cfg!(debug_assertions),
        super::elevation(),
        env::current_exe(),
    );
    if let Err(problem) = result {
        refuse(&problem, download_page);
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
    retry_while_in_use(
        &|| winexetrust::verify_through_links(&exe).map(drop),
        &thread::sleep,
    )
}

/// 檔案使用中才重試，每次都從頭完整檢查；其他結果直接採用。最後仍在使用中就視為無法確認。
fn retry_while_in_use(
    verify: &dyn Fn() -> Result<(), Untrusted>,
    wait: &dyn Fn(Duration),
) -> Result<(), Untrusted> {
    for delay in RETRY_DELAYS {
        match verify() {
            Err(problem) if problem.in_use() => wait(delay),
            result => return result,
        }
    }
    verify()
}

fn refuse(problem: &Untrusted, download_page: &str) -> ! {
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
    let exe = winexetrust::plain_path(&exe).unwrap_or(exe);
    let folder = recommended_folder();
    let remedy = remedy(problem, &exe, &real_path(&exe), &folder);
    show_error(&message(&exe, problem, remedy, &folder, download_page));
    process::exit(1)
}

/// 請使用者怎麼處理。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Remedy {
    /// 檔案被其他程式使用，與安裝位置無關：稍後再啟動，不需要重新安裝。
    TryAgain,
    /// 已經在建議的資料夾裡，問題也出在這裡：重新安裝沒有幫助，要修正有問題的位置。
    FixLocation,
    /// 已經在建議的資料夾裡，但啟動的路徑經過不安全的連結：改以實際位置安裝。
    /// 兩個路徑是同一個資料夾，不可請使用者刪除原本位置的檔案。
    UseRealPath,
    /// 改裝到建議的資料夾，再刪除原本位置的檔案。
    Reinstall,
}

/// `exe` 是啟動時的路徑，`real_exe` 是解析所有連結之後的路徑，`folder` 是建議的資料夾（實際位置）。
/// 只影響說明，不影響是否拒絕。
fn remedy(problem: &Untrusted, exe: &Path, real_exe: &Path, folder: &Path) -> Remedy {
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    let (place, exe, real_exe, folder) = (
        lower(&problem.path),
        lower(exe),
        lower(real_exe),
        lower(folder),
    );
    let in_folder = |exe: &Path| exe.parent() == Some(folder.as_path());
    // 有問題的是實際位置的某一層，或資料夾裡的檔案，而不是通往這裡的連結
    let at_real_location = real_exe.starts_with(&place) || place.starts_with(&folder);
    if problem.in_use() {
        Remedy::TryAgain
    } else if !in_folder(&real_exe) {
        Remedy::Reinstall
    } else if in_folder(&exe) || at_real_location {
        Remedy::FixLocation
    } else {
        Remedy::UseRealPath
    }
}

/// 說明哪個位置有問題（可能是 `exe` 的某一層上層資料夾）、原因，以及怎麼處理。
fn message(
    exe: &Path,
    problem: &Untrusted,
    remedy: Remedy,
    folder: &Path,
    download_page: &str,
) -> String {
    let key = match remedy {
        Remedy::TryAgain => "err.install_in_use",
        Remedy::FixLocation => "err.install_fix_location",
        Remedy::UseRealPath => "err.install_linked",
        Remedy::Reinstall => "err.unsafe_install",
    };
    let text = trf(
        key,
        &[
            ("exe", &exe.display().to_string()),
            ("path", &problem.path.display().to_string()),
            ("reason", &super::trust_reason(&problem.reason)),
            ("folder", &folder.display().to_string()),
        ],
    );
    let needs_installer = matches!(remedy, Remedy::UseRealPath | Remedy::Reinstall);
    if !needs_installer || download_page.is_empty() {
        return text;
    }
    let download = trf("err.install_download", &[("url", download_page)]);
    format!("{text}\n\n{download}")
}

/// 建議的安裝位置，也是安裝程式的預設位置。Program Files 是連結時用它的實際位置：
/// 連結不安全時只有實際位置可以使用。只用於說明，查不到時以資料夾名稱代替。
fn recommended_folder() -> PathBuf {
    super::known_folder(&super::FOLDERID_PROGRAM_FILES)
        .map(|p| real_path(&p))
        .unwrap_or_else(|_| PathBuf::from("Program Files"))
        .join("rdswitch")
}

/// 解析所有連結之後的路徑；無法解析時沿用原本的路徑。
fn real_path(path: &Path) -> PathBuf {
    fs::canonicalize(path).map_or_else(
        |_| path.to_path_buf(),
        |real| winexetrust::without_verbatim_prefix(&real),
    )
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
    use std::cell::{Cell, RefCell};
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

    const CHECKED: [Elevation; 2] = [Elevation::Elevated, Elevation::Unknown];
    const USERS: &str = "S-1-5-32-545";
    const PAGE: &str = "https://example.com/releases/latest";

    fn problem(path: &str, reason: Reason) -> Untrusted {
        Untrusted {
            path: path.into(),
            reason,
        }
    }

    fn in_use(path: &str) -> Untrusted {
        let e = io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION.cast_signed());
        problem(path, Reason::Unreadable(e))
    }

    fn writable(path: &str) -> Untrusted {
        let sid = USERS.into();
        problem(path, Reason::Acl(Violation::Writable { sid, mask: 0x2 }))
    }

    /// 使用者自己的暫存資料夾裡的執行檔，相當於把程式裝到一般使用者可寫入的位置。
    fn user_writable_install() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let exe = dir.path().join("rdswitch.exe");
        fs::write(&exe, b"x").unwrap();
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

    /// 依序回傳 `results`（用完之後一律通過），記下等待的時間與檢查的次數。
    fn run_retry(results: Vec<Untrusted>) -> (Result<(), Untrusted>, Vec<Duration>, usize) {
        let results = RefCell::new(results.into_iter());
        let (waits, attempts) = (RefCell::new(vec![]), Cell::new(0));
        let result = retry_while_in_use(
            &|| {
                attempts.set(attempts.get() + 1);
                results.borrow_mut().next().map_or(Ok(()), Err)
            },
            &|delay| waits.borrow_mut().push(delay),
        );
        (result, waits.into_inner(), attempts.get())
    }

    #[test]
    fn a_file_in_use_is_checked_again_until_it_is_free() {
        let (result, waits, attempts) = run_retry(vec![in_use("a"), in_use("a")]);
        result.unwrap();
        assert_eq!((waits.as_slice(), attempts), (&RETRY_DELAYS[..2], 3));
    }

    #[test]
    fn a_file_that_stays_in_use_is_refused_after_a_bounded_wait() {
        let endless = (0..100).map(|_| in_use("a")).collect();
        let (result, waits, attempts) = run_retry(endless);
        assert!(result.unwrap_err().in_use());
        assert_eq!((waits.as_slice(), attempts), (&RETRY_DELAYS[..], 5));
        assert!(waits.iter().sum::<Duration>() < Duration::from_secs(2));
    }

    /// 重試只處理使用中；不可信的結果立刻採用，也不會因為再試一次而變成通過。
    #[test]
    fn other_problems_are_refused_without_another_attempt() {
        let (result, waits, attempts) = run_retry(vec![writable("a")]);
        assert!(matches!(result.unwrap_err().reason, Reason::Acl(_)));
        assert_eq!((waits.len(), attempts), (0, 1));

        let (result, waits, attempts) = run_retry(vec![in_use("a"), writable("a")]);
        assert!(matches!(result.unwrap_err().reason, Reason::Acl(_)));
        assert_eq!((waits.len(), attempts), (1, 2));
    }

    #[test]
    fn the_remedy_depends_on_the_reason_and_the_real_location() {
        const FOLDER: &str = r"D:\Program Files\rdswitch";
        let remedy = |problem: &Untrusted, exe: &str, real: &str| {
            super::remedy(problem, Path::new(exe), Path::new(real), Path::new(FOLDER))
        };
        let real = r"d:\program files\RDSWITCH\rdswitch.exe"; // 不分大小寫
        let linked = r"C:\Program Files\rdswitch\rdswitch.exe";
        let custom = r"D:\Tools\rdswitch\rdswitch.exe";

        // 連結不能跟隨，或它與它的上層可以由其他人更改
        let on_link = [
            problem(r"C:\Program Files", Reason::Redirected),
            writable(r"C:\Program Files"),
            writable(r"C:\"),
        ];
        for problem in on_link {
            assert_eq!(remedy(&problem, linked, real), Remedy::UseRealPath);
            // 連結通往別的資料夾：要搬到建議的位置
            assert_eq!(remedy(&problem, linked, custom), Remedy::Reinstall);
        }
        assert_eq!(remedy(&writable(custom), custom, custom), Remedy::Reinstall);
        // 已經在建議的位置，問題也出在那裡：不論有沒有經過連結，重新安裝都沒有幫助
        for place in [
            real,
            r"D:\Program Files\rdswitch\x.dll",
            r"D:\Program Files\rdswitch",
            r"D:\Program Files",
            r"D:\",
        ] {
            for exe in [linked, real] {
                assert_eq!(remedy(&writable(place), exe, real), Remedy::FixLocation);
            }
        }
        // 使用中優先：不論裝在哪裡都不請使用者重新安裝
        for (exe, real) in [(linked, real), (custom, custom), (real, real)] {
            assert_eq!(remedy(&in_use(exe), exe, real), Remedy::TryAgain);
        }
    }

    /// 以真實的 junction 模擬 Program Files 被移到別處，而連結可以由一般使用者更改：
    /// 仍然拒絕，並請使用者改用實際位置。連結安全而放行的情況見 `winexetrust` 的測試。
    #[test]
    fn an_install_through_an_unsafe_link_is_pointed_to_the_real_folder() {
        let dir = tempfile::tempdir().unwrap();
        let base = real_path(dir.path());
        let (moved, link) = (base.join("moved"), base.join("Program Files"));
        fs::create_dir_all(moved.join("rdswitch")).unwrap();
        fs::write(moved.join("rdswitch").join("rdswitch.exe"), b"x").unwrap();
        let made = process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&link, &moved])
            .output()
            .unwrap();
        assert!(made.status.success(), "{made:?}");

        let folder = real_path(&link).join("rdswitch");
        assert_eq!(folder, moved.join("rdswitch"));
        let exe = link.join("rdswitch").join("rdswitch.exe");
        for elevation in CHECKED {
            assert!(check(false, elevation, Ok(exe.clone())).is_err());
        }
        let problem = Untrusted {
            path: link,
            reason: Reason::Redirected,
        };
        let remedy = remedy(&problem, &exe, &real_path(&exe), &folder);
        assert_eq!(remedy, Remedy::UseRealPath);
    }

    #[test]
    fn the_message_names_the_place_the_reason_and_where_to_install() {
        let exe = r"D:\Tools\rdswitch\rdswitch.exe";
        let folder = recommended_folder();
        assert!(folder.is_absolute() && folder.ends_with("rdswitch"));
        let folder_text = folder.display().to_string();
        for remedy in [Remedy::Reinstall, Remedy::UseRealPath] {
            let problem = writable(r"D:\Tools");
            let text = |page| message(Path::new(exe), &problem, remedy, &folder, page);
            // 各占一行的結尾，才容易閱讀與複製
            for part in [exe, r"D:\Tools", USERS, folder_text.as_str(), PAGE] {
                let found = text(PAGE).lines().any(|l| l.ends_with(part));
                assert!(found, "{part}: {}", text(PAGE));
            }
            assert!(!text(PAGE).contains('{'), "{}", text(PAGE));
            // 沒有設定更新來源（例如 fork）時不顯示空的網址
            assert!(text(PAGE).starts_with(&format!("{}\n\n", text(""))));
        }
    }

    /// 重新安裝沒有幫助時不提建議的位置與下載網址，免得使用者以為要重新安裝。
    #[test]
    fn the_message_offers_no_installer_when_reinstalling_does_not_help() {
        let folder = Path::new(r"C:\Program Files\rdswitch");
        let exe = r"D:\Tools\rdswitch.exe";
        let dll = r"D:\Tools\x.dll";
        for (problem, remedy) in [
            (in_use(dll), Remedy::TryAgain),
            (writable(dll), Remedy::FixLocation),
        ] {
            let text = message(Path::new(exe), &problem, remedy, folder, PAGE);
            for part in [exe, dll] {
                assert!(text.lines().any(|l| l.ends_with(part)), "{part}: {text}");
            }
            for absent in [folder.to_str().unwrap(), PAGE, "{"] {
                assert!(!text.contains(absent), "{absent}: {text}");
            }
        }
    }
}
