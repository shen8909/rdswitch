//! 以系統管理員權限執行時，只使用全機版、而且只有系統管理員能更改的 WebView2 執行階段。
//!
//! WebView2 的 loader（靜態連結在本程式內）會把執行階段的 DLL 載入本程式，並以相同的權限啟動
//! 瀏覽器行程。它決定位置的順序是：
//! 1. 環境變數 `WEBVIEW2_BROWSER_EXECUTABLE_FOLDER`。
//! 2. HKLM 再 HKCU 的原則 `Software\Policies\Microsoft\Edge\WebView2`。
//! 3. HKLM 再 HKCU 登錄的已安裝版本（後者是個人版，檔案在使用者自己的資料夾）。
//!
//! 使用者資料夾也一樣：先看 `WEBVIEW2_USER_DATA_FOLDER`，再看原則，最後才是建立視窗時指定的位置。
//!
//! 使用者的環境變數、HKCU、個人版與 `%LOCALAPPDATA%`，一般權限的程式都可以更改，等於能讓本程式執行
//! 它的程式碼。因此在建立視窗之前：清除所有 `WEBVIEW2_*` 變數，由 HKLM 找出全機版並檢查，準備好只有
//! 系統管理員能存取的使用者資料夾（見 `winwebdata`），再以環境變數指定這兩個位置。
//! 環境變數存在時，loader 不會再看後面的項目。這是目前這一版 loader 的行為：微軟的文件說提升權限時會
//! 忽略 `WEBVIEW2_*`，之後的 loader 若真的忽略，這裡的指定就會失效。升級時由 tests/webview2_loader.rs 與
//! tests/webview2_user_data.rs 檢查。使用者資料夾另外也在建立視窗時指定（見 `enforce`），那時仍會是同一個位置。
//!
//! 執行階段本身也會讀取環境變數與 HKCU 的瀏覽器參數；提升權限時會忽略它們的版本才接受，
//! 見 `MIN_MAJOR`。
//!
//! 無法確認時一律不啟動（fail closed），只有確定沒有提升權限才不檢查。沒有關閉這個檢查的方法。
//! 通過之後不繼續持有檔案：非管理員無法更改任何一層，繼續持有會擋住 WebView2 的自動更新。

use super::winacl::{self, AclError, OthersMay};
use super::winexetrust::{self, Reason, Untrusted};
use super::winwebdata::{self, Unusable};
use super::{winreg, Elevation};
use crate::i18n::trf;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::{env, fmt, io, process, thread};

/// loader 尋找已安裝版本的位置。它一律使用登錄的 32 位元檢視，在 64 位元 Windows 上就是 WOW6432Node
/// （本程式只發行 64 位元版）。HKLM 的這個位置只有系統管理員可以寫入。
const RUNTIME_KEY: &str =
    r"SOFTWARE\WOW6432Node\Microsoft\EdgeUpdate\ClientState\{F3017226-FE2A-4295-8BDF-00C3A9A7E4C5}";
/// 值是含版本的資料夾，例如 `C:\Program Files (x86)\Microsoft\EdgeWebView\Application\150.0.4078.44`。
const RUNTIME_VALUE: &str = "EBWebView";

/// 接受的最低主要版本：由這一版開始，提升權限時會忽略 `WEBVIEW2_*` 環境變數與 HKCU 的設定。
/// windows/hooks.nsh 安裝前以相同的版本檢查。
///
/// 依據（2026-12 查證）：
/// - 微軟維護者的回覆：「In Runtime 150 we added a security hardening for scenarios involving an elevated
///   (High-integrity) host process … WebView2 now ignores command-line switch overrides and HKCU policy
///   values when read from an elevated process.」，並說明 `WEBVIEW2_*` 也一併忽略，是刻意的設計。
///   <https://github.com/MicrosoftEdge/WebView2Feedback/issues/5640#issuecomment-4923662109>
///   （回報者比對：149.0.4022.98 仍採用，150.0.4078.48 不採用）；另一則相同的回覆：
///   <https://github.com/MicrosoftEdge/WebView2Feedback/issues/5645#issuecomment-4934355430>
/// - 微軟的文件描述了這個行為，但沒有寫是哪一版開始：
///   <https://learn.microsoft.com/microsoft-edge/webview2/concepts/security#for-an-elevated-host-app-use-appropriate-override-flags>
/// - 150 的發行紀錄（首個正式版 150.0.4078.44，2026-07-07）沒有列出這項變更，所以只能以上面的回覆為準。
const MIN_MAJOR: u32 = 150;

/// 瀏覽器行程的執行檔。
const BROWSER_EXE: &str = "msedgewebview2.exe";
/// loader 載入本程式的 DLL。
const CLIENT_DLL: &str = if cfg!(target_arch = "x86_64") {
    r"EBWebView\x64\EmbeddedBrowserWebView.dll"
} else if cfg!(target_arch = "aarch64") {
    r"EBWebView\arm64\EmbeddedBrowserWebView.dll"
} else {
    r"EBWebView\x86\EmbeddedBrowserWebView.dll"
};

const VARIABLE_PREFIX: &str = "WEBVIEW2_";
const FOLDER_VARIABLE: &str = "WEBVIEW2_BROWSER_EXECUTABLE_FOLDER";
const DATA_VARIABLE: &str = "WEBVIEW2_USER_DATA_FOLDER";

/// 微軟提供給一般使用者的下載頁。
const DOWNLOAD_PAGE: &str = "https://developer.microsoft.com/microsoft-edge/webview2/consumer/";

/// 不能使用這台電腦的 WebView2 的原因。
#[derive(Debug)]
enum Problem {
    /// 沒有全機版，或讀不到它的位置。
    NotInstalled(io::Error),
    /// 版本太舊或無法辨識。
    Outdated(PathBuf),
    /// 非系統管理員可以更改，或無法確認。
    Untrusted(Untrusted),
    /// 沒有可以使用的使用者資料夾。
    Data(Unusable),
}

/// 寫入日誌用的技術描述；畫面上的說明見 `message`。
impl fmt::Display for Problem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotInstalled(e) => write!(f, "no machine-wide runtime: {e}"),
            Self::Outdated(folder) => {
                write!(f, "{}: older than {MIN_MAJOR}", folder.display())
            }
            Self::Untrusted(u) => u.fmt(f),
            Self::Data(u) => write!(f, "user data folder: {u}"),
        }
    }
}

impl From<Untrusted> for Problem {
    /// 登錄還在但檔案不存在（例如移除到一半）：要做的是重新安裝，不是修正權限。
    fn from(u: Untrusted) -> Self {
        match &u.reason {
            Reason::Unreadable(e) if e.kind() == io::ErrorKind::NotFound => {
                Self::NotInstalled(io::Error::new(e.kind(), u.to_string()))
            }
            _ => Self::Untrusted(u),
        }
    }
}

/// 環境變數的讀寫；由外部注入，測試不會改到測試行程自己的環境變數。
trait Variables {
    fn names(&self) -> Vec<OsString>;
    fn remove(&self, name: &OsStr);
    fn set(&self, name: &str, value: &Path);
}

/// 本行程的環境變數。無法變更時標準函式庫會 panic，程式不會繼續啟動。
struct ProcessVariables;

impl Variables for ProcessVariables {
    fn names(&self) -> Vec<OsString> {
        env::vars_os().map(|(name, _)| name).collect()
    }

    fn remove(&self, name: &OsStr) {
        env::remove_var(name);
    }

    fn set(&self, name: &str, value: &Path) {
        env::set_var(name, value);
    }
}

/// 確認過、已經指定給 loader 的位置。
#[derive(Debug, PartialEq)]
struct Prepared {
    runtime: PathBuf,
    data: PathBuf,
}

/// 沒有可以安全使用的 WebView2 時說明原因並結束程式，不會返回。必須在建立視窗之前呼叫。
/// 回傳使用者資料夾，沒有提升權限時是 `None`。建立視窗時也要指定它：否則 Tauri 會以系統管理員權限，
/// 在一般權限的程式可以更改的 `%LOCALAPPDATA%` 建立預設的資料夾。
pub fn enforce() -> Option<PathBuf> {
    let prepared = prepare(
        super::elevation(),
        &ProcessVariables,
        &|| winreg::hklm_string(RUNTIME_KEY, RUNTIME_VALUE),
        &|folder| {
            winexetrust::retry_while_in_use(
                &|| verify_runtime(folder, &winacl::verify),
                &thread::sleep,
            )
        },
        &winwebdata::for_current_account,
    );
    match prepared {
        Ok(None) => None,
        Ok(Some(Prepared { runtime, data })) => {
            crate::logging::info(
                "startup",
                &format!(
                    "使用 WebView2：{}，使用者資料夾：{}",
                    runtime.display(),
                    data.display()
                ),
            );
            Some(data)
        }
        Err(problem) => refuse(&problem),
    }
}

/// 回傳指定給 loader 的位置；沒有提升權限時不做任何事，回傳 `None`。
/// `registered`：讀取全機版登錄的位置。`verify`：檢查它並回傳實際位置（見 `verify_runtime`）。
/// `data`：準備使用者資料夾。
fn prepare(
    elevation: Elevation,
    variables: &dyn Variables,
    registered: &dyn Fn() -> io::Result<String>,
    verify: &dyn Fn(&Path) -> Result<PathBuf, Untrusted>,
    data: &dyn Fn() -> Result<PathBuf, Unusable>,
) -> Result<Option<Prepared>, Problem> {
    if !elevation.requires_strict_checks() {
        return Ok(None);
    }
    clear_overrides(variables);
    let registered = registered().map_err(Problem::NotInstalled)?;
    if registered.is_empty() {
        // 依微軟文件，空字串也代表沒有安裝
        return Err(Problem::NotInstalled(io::ErrorKind::NotFound.into()));
    }
    let runtime = verify(Path::new(&registered))?;
    if major_version(&runtime).is_none_or(|major| major < MIN_MAJOR) {
        return Err(Problem::Outdated(runtime));
    }
    let data = data().map_err(Problem::Data)?;
    variables.set(FOLDER_VARIABLE, &runtime);
    variables.set(DATA_VARIABLE, &data);
    Ok(Some(Prepared { runtime, data }))
}

/// 移除所有 `WEBVIEW2_*` 變數；Windows 的變數名稱不分大小寫。
fn clear_overrides(variables: &dyn Variables) {
    let is_override = |name: &OsString| {
        name.to_string_lossy()
            .to_ascii_uppercase()
            .starts_with(VARIABLE_PREFIX)
    };
    for name in variables.names().into_iter().filter(is_override) {
        variables.remove(&name);
        crate::logging::warn(
            "startup",
            &format!("以系統管理員權限執行，忽略環境變數 {}", name.display()),
        );
    }
}

/// 確認瀏覽器的執行檔、會載入本程式的 DLL、同一資料夾的 DLL 與每一層上層資料夾都只有系統管理員能更改，
/// 回傳解析連結之後的實際位置。`acl`：擁有者與 DACL 的檢查方式，由外部注入以便測試。
fn verify_runtime(
    folder: &Path,
    acl: &dyn Fn(&File, OthersMay) -> Result<(), AclError>,
) -> Result<PathBuf, Untrusted> {
    // 持有到第二項檢查完為止
    let browser = winexetrust::verify_with(&folder.join(BROWSER_EXE), acl)?;
    let real = browser.path().parent().unwrap_or(folder);
    winexetrust::verify_with(&real.join(CLIENT_DLL), acl)?;
    Ok(real.to_path_buf())
}

/// 版本就是資料夾的名稱，格式為四個數字；loader 也是這樣判斷。
fn major_version(folder: &Path) -> Option<u32> {
    let name = folder.file_name()?.to_str()?;
    let parts: Option<Vec<u32>> = name.split('.').map(|part| part.parse().ok()).collect();
    match parts?[..] {
        [major, _, _, _] => Some(major),
        _ => None,
    }
}

fn refuse(problem: &Problem) -> ! {
    crate::logging::error(
        "startup",
        &format!("拒絕啟動，沒有可以安全使用的 WebView2：{problem}"),
    );
    super::wininstall::show_error(&message(problem));
    process::exit(1)
}

/// 說明原因與處理方式。
fn message(problem: &Problem) -> String {
    let min = MIN_MAJOR.to_string();
    match problem {
        Problem::NotInstalled(_) => trf("err.webview2_missing", &[("url", DOWNLOAD_PAGE)]),
        Problem::Outdated(folder) => trf(
            "err.webview2_outdated",
            &[
                ("path", &folder.display().to_string()),
                ("min", &min),
                ("url", DOWNLOAD_PAGE),
            ],
        ),
        Problem::Untrusted(u) | Problem::Data(Unusable::Untrusted(u)) if u.in_use() => trf(
            "err.webview2_in_use",
            &[("path", &u.path.display().to_string())],
        ),
        Problem::Untrusted(u) => trf(
            "err.webview2_unsafe",
            &[
                ("path", &u.path.display().to_string()),
                ("reason", &super::trust_reason(&u.reason)),
            ],
        ),
        Problem::Data(unusable) => {
            let (path, reason) = match unusable {
                Unusable::Create { path, error } => (path, error.to_string()),
                Unusable::Untrusted(u) => (&u.path, super::trust_reason(&u.reason)),
            };
            trf(
                "err.webview2_data",
                &[
                    ("path", &path.display().to_string()),
                    ("reason", &reason),
                    ("folder", winwebdata::FOLDER_NAME),
                ],
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::winacl::Violation;
    use std::cell::RefCell;
    use std::fs;
    use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

    const CHECKED: [Elevation; 2] = [Elevation::Elevated, Elevation::Unknown];
    const RUNTIME: &str = r"C:\Program Files (x86)\Microsoft\EdgeWebView\Application\150.0.1.2";
    const DATA: &str = r"C:\Program Files\rdswitch-webview-data\S-1-5-21-1-2-3-1001";

    /// 記在記憶體裡的環境變數。
    struct Fake(RefCell<Vec<(OsString, OsString)>>);

    impl Fake {
        fn new(variables: &[(&str, &str)]) -> Self {
            let owned = variables.iter().map(|(n, v)| (n.into(), v.into()));
            Self(RefCell::new(owned.collect()))
        }

        fn all(&self) -> Vec<(String, String)> {
            let text = |s: &OsString| s.to_str().unwrap().to_owned();
            let variables = self.0.borrow();
            variables.iter().map(|(n, v)| (text(n), text(v))).collect()
        }
    }

    impl Variables for Fake {
        fn names(&self) -> Vec<OsString> {
            self.0.borrow().iter().map(|(n, _)| n.clone()).collect()
        }

        fn remove(&self, name: &OsStr) {
            self.0.borrow_mut().retain(|(n, _)| n != name);
        }

        fn set(&self, name: &str, value: &Path) {
            self.0.borrow_mut().push((name.into(), value.into()));
        }
    }

    fn found(folder: &str) -> impl Fn() -> io::Result<String> + '_ {
        move || Ok(folder.to_owned())
    }

    fn trust(folder: &Path) -> Result<PathBuf, Untrusted> {
        Ok(folder.to_path_buf())
    }

    fn data() -> Result<PathBuf, Unusable> {
        Ok(DATA.into())
    }

    fn untrusted(reason: Reason) -> Untrusted {
        Untrusted {
            path: RUNTIME.into(),
            reason,
        }
    }

    fn in_use() -> Reason {
        let code = ERROR_SHARING_VIOLATION.cast_signed();
        Reason::Unreadable(io::Error::from_raw_os_error(code))
    }

    #[test]
    fn overrides_are_replaced_by_the_machine_wide_runtime() {
        for elevation in CHECKED {
            let variables = Fake::new(&[
                ("PATH", "p"),
                (FOLDER_VARIABLE, r"C:\Users\a\evil"),
                (DATA_VARIABLE, r"C:\Users\a\evil-data"),
                ("webview2_Additional_Browser_Arguments", "--evil"),
                ("WEBVIEW2_", "x"),
                ("MY_WEBVIEW2_X", "kept"),
            ]);
            let used = prepare(elevation, &variables, &found(RUNTIME), &trust, &data).unwrap();
            let expected = Prepared {
                runtime: RUNTIME.into(),
                data: DATA.into(),
            };
            assert_eq!(used, Some(expected));
            let expected = [
                ("PATH", "p"),
                ("MY_WEBVIEW2_X", "kept"),
                (FOLDER_VARIABLE, RUNTIME),
                (DATA_VARIABLE, DATA),
            ];
            assert_eq!(
                variables.all(),
                expected.map(|(n, v)| (n.into(), v.into())).to_vec()
            );
        }
    }

    /// 沒有提升權限時沒有額外的權限可以被取得：不檢查，也不影響開發時使用的變數。
    #[test]
    fn an_unelevated_process_is_left_alone() {
        let variables = Fake::new(&[(FOLDER_VARIABLE, "x")]);
        let used = prepare(
            Elevation::Standard,
            &variables,
            &|| panic!("不應該讀取登錄"),
            &|_| panic!("不應該檢查"),
            &|| panic!("不應該建立資料夾"),
        );
        assert!(matches!(used, Ok(None)));
        assert_eq!(variables.all(), [(FOLDER_VARIABLE.into(), "x".into())]);
    }

    /// 每一種拒絕的情況：都已經清除變數，而且沒有指定任何位置，也沒有建立使用者資料夾。
    fn refused(
        registered: &dyn Fn() -> io::Result<String>,
        verify: &dyn Fn(&Path) -> Result<PathBuf, Untrusted>,
    ) -> Problem {
        let unused = || panic!("不應該建立資料夾");
        refused_with_data(registered, verify, &unused)
    }

    fn refused_with_data(
        registered: &dyn Fn() -> io::Result<String>,
        verify: &dyn Fn(&Path) -> Result<PathBuf, Untrusted>,
        data: &dyn Fn() -> Result<PathBuf, Unusable>,
    ) -> Problem {
        let variables = Fake::new(&[(FOLDER_VARIABLE, "x"), (DATA_VARIABLE, "x")]);
        let problem =
            prepare(Elevation::Elevated, &variables, registered, verify, data).unwrap_err();
        assert!(variables.all().is_empty());
        problem
    }

    /// 沒有可以使用的使用者資料夾時不退回預設的位置；不存在也不會被當成沒有安裝 WebView2。
    #[test]
    fn a_missing_or_untrusted_data_folder_is_refused() {
        let problems: [fn() -> Unusable; 3] = [
            || Unusable::Create {
                path: DATA.into(),
                error: io::ErrorKind::PermissionDenied.into(),
            },
            || Unusable::Untrusted(untrusted(Reason::Acl(Violation::NoAcl))),
            || {
                Unusable::Untrusted(untrusted(Reason::Unreadable(
                    io::ErrorKind::NotFound.into(),
                )))
            },
        ];
        for unusable in problems {
            let problem = refused_with_data(&found(RUNTIME), &trust, &|| Err(unusable()));
            assert!(matches!(problem, Problem::Data(_)), "{problem:?}");
        }
    }

    /// 只有個人版時 HKLM 沒有登錄，結果與沒有安裝相同。
    #[test]
    fn a_missing_machine_wide_runtime_is_refused() {
        let unchecked = |_: &Path| -> Result<PathBuf, Untrusted> { panic!("不應該檢查") };
        for kind in [io::ErrorKind::NotFound, io::ErrorKind::PermissionDenied] {
            let problem = refused(&|| Err(kind.into()), &unchecked);
            assert!(matches!(problem, Problem::NotInstalled(_)), "{problem:?}");
        }
        let empty = refused(&found(""), &unchecked);
        assert!(matches!(empty, Problem::NotInstalled(_)), "{empty:?}");
        // 登錄還在，但檔案已經不存在
        let gone = refused(&found(RUNTIME), &|_| {
            Err(untrusted(Reason::Unreadable(
                io::ErrorKind::NotFound.into(),
            )))
        });
        assert!(matches!(gone, Problem::NotInstalled(_)), "{gone:?}");
        assert!(gone.to_string().contains(RUNTIME), "{gone}");
    }

    #[test]
    fn an_old_or_unrecognized_version_is_refused() {
        for name in [
            "149.0.9999.99",
            "109.0.1518.140",
            "150",
            "150.0.1",
            "150.0.1.2.3",
            "150.0.1.x",
            "99999999999.0.1.2",
            "current",
        ] {
            let folder = format!(r"C:\Program Files (x86)\{name}");
            let problem = refused(&found(&folder), &trust);
            assert!(matches!(&problem, Problem::Outdated(p) if p == Path::new(&folder)));
        }
        for name in ["150.0.0.0", "159.0.4402.78", r"1000.0.1.2\"] {
            let folder = PathBuf::from(r"C:\Program Files (x86)").join(name);
            assert!(major_version(&folder).unwrap() >= MIN_MAJOR);
        }
    }

    /// 版本以解析連結之後的實際位置為準。
    #[test]
    fn the_version_of_the_real_folder_counts() {
        let old = |_: &Path| Ok(PathBuf::from(r"D:\WebView2\109.0.1518.140"));
        let problem = refused(&found(RUNTIME), &old);
        assert!(matches!(problem, Problem::Outdated(_)), "{problem:?}");
    }

    #[test]
    fn a_runtime_that_others_may_change_is_refused() {
        let reasons: [fn() -> Reason; 4] = [
            || Reason::Acl(Violation::NoAcl),
            || Reason::Redirected,
            || Reason::NotLocalPath,
            in_use,
        ];
        for reason in reasons {
            let problem = refused(&found(RUNTIME), &|_| Err(untrusted(reason())));
            assert!(matches!(problem, Problem::Untrusted(_)), "{problem:?}");
        }
    }

    /// 與真實安裝相同結構的資料夾；client DLL 的長度用來在檢查時認出它。
    fn runtime_folder() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let folder = winexetrust::plain_path(dir.path())
            .unwrap()
            .join("150.0.1.2");
        let client = folder.join(CLIENT_DLL);
        fs::create_dir_all(client.parent().unwrap()).unwrap();
        fs::write(client, b"client").unwrap();
        fs::write(folder.join(BROWSER_EXE), b"x").unwrap();
        (dir, folder)
    }

    /// 正式的檢查：使用者自己的資料夾（個人版就裝在那裡）一定不可信。
    #[test]
    fn a_real_user_writable_runtime_is_refused() {
        let (_dir, folder) = runtime_folder();
        let e = verify_runtime(&folder, &winacl::verify).unwrap_err();
        assert!(matches!(e.reason, Reason::Acl(_)), "{e:?}");
    }

    /// 瀏覽器的執行檔與載入本程式的 DLL 都要檢查，缺一不可。
    #[test]
    fn both_the_browser_and_the_client_dll_are_checked() {
        let (_dir, folder) = runtime_folder();
        let accept = |_: &File, _: OthersMay| Ok(());
        assert_eq!(verify_runtime(&folder, &accept).unwrap(), folder);

        for (file, size) in [(BROWSER_EXE, 1), (CLIENT_DLL, 6)] {
            let e = verify_runtime(&folder, &|f, _| {
                let meta = f.metadata().unwrap();
                if meta.is_file() && meta.len() == size {
                    return Err(AclError::Violation(Violation::NoAcl));
                }
                Ok(())
            })
            .unwrap_err();
            assert_eq!(e.path, folder.join(file));
        }

        fs::remove_file(folder.join(CLIENT_DLL)).unwrap();
        let missing = Problem::from(verify_runtime(&folder, &accept).unwrap_err());
        assert!(matches!(missing, Problem::NotInstalled(_)), "{missing:?}");
    }

    /// 這台電腦正常安裝的全機版不可誤擋。只讀取登錄與檔案資訊；沒有安裝全機版的電腦無從確認。
    #[test]
    fn the_installed_machine_wide_runtime_is_accepted() {
        let registered = winreg::hklm_string(RUNTIME_KEY, RUNTIME_VALUE);
        let Ok(folder) = &registered else {
            eprintln!("略過：沒有全機版 WebView2（{registered:?}）");
            return;
        };
        let real = verify_runtime(Path::new(folder), &winacl::verify).unwrap();
        assert!(real.join(BROWSER_EXE).is_file());
        assert!(major_version(&real).is_some(), "{}", real.display());
    }

    /// 安裝程式在複製檔案之前就要用相同的版本檢查，否則會換成一個無法啟動的程式。
    #[test]
    fn the_installer_requires_the_same_version() {
        let hooks = include_str!("../../windows/hooks.nsh");
        let define = format!("!define RDSWITCH_MIN_WEBVIEW2 {MIN_MAJOR}");
        assert!(hooks.lines().any(|line| line == define));
    }

    #[test]
    fn the_message_says_what_is_wrong_and_what_to_do() {
        let acl = || untrusted(Reason::Acl(Violation::NoAcl));
        for (problem, parts, has_download) in [
            (
                Problem::NotInstalled(io::ErrorKind::NotFound.into()),
                vec![],
                true,
            ),
            (
                Problem::Outdated(RUNTIME.into()),
                vec![RUNTIME, "150"],
                true,
            ),
            (Problem::Untrusted(acl()), vec![RUNTIME], false),
            (
                Problem::Untrusted(untrusted(in_use())),
                vec![RUNTIME],
                false,
            ),
            (
                Problem::Data(Unusable::Create {
                    path: DATA.into(),
                    error: io::Error::other("disk full"),
                }),
                vec![DATA, "disk full"],
                false,
            ),
            (
                Problem::Data(Unusable::Untrusted(acl())),
                vec![RUNTIME, winwebdata::FOLDER_NAME],
                false,
            ),
        ] {
            let text = message(&problem);
            for part in parts {
                assert!(text.contains(part), "{part}: {text}");
            }
            // 網址獨占一行，才容易複製
            assert_eq!(text.lines().any(|l| l == DOWNLOAD_PAGE), has_download);
            assert!(!text.contains(['{', '}']) && !text.starts_with("err."));
        }
    }
}
