//! 以桌面使用者的權限啟動程式。本程式在 Windows 以系統管理員身分執行，
//! 直接啟動的子行程會繼承管理員權杖，因此改用桌面 shell（檔案總管）的權杖，
//! 結果與使用者自己在桌面上點兩下開啟相同。
//!
//! 任何一步失敗都回傳錯誤，不會退回以本程式自己的管理員權杖啟動。唯一會以管理員權限
//! 執行的情況，是桌面本身就沒有權限分離（例如停用了 UAC），見 `desktop_rights`。

use super::winproc::{self, Process};
use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Security::{
    TokenElevationTypeDefault, TokenElevationTypeLimited, TOKEN_ELEVATION_TYPE,
};
use windows_sys::Win32::System::Environment::{CreateEnvironmentBlock, DestroyEnvironmentBlock};
use windows_sys::Win32::System::Threading::{
    CreateProcessWithTokenW, ResumeThread, TerminateProcess, CREATE_SUSPENDED,
    CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION, STARTUPINFOW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId};

#[derive(Debug)]
pub enum LaunchError {
    /// 找不到桌面 shell，沒有可用的一般權限權杖。
    NoDesktop,
    /// UAC 有分離權限，桌面 shell 卻握有管理員權限（例如檔案總管被另外以管理員啟動），
    /// 用它的權杖等於替使用者提權。一定要較低的權限時（見 `winimpersonate`），沒有權限分離也算。
    DesktopElevated,
    Os(io::Error),
}

impl From<io::Error> for LaunchError {
    fn from(e: io::Error) -> Self {
        Self::Os(e)
    }
}

/// 桌面使用者的權杖代表的權限。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DesktopRights {
    /// 一般權限。
    Normal,
    /// 管理員權限，而且這個工作階段沒有更低的權限可用。
    Unseparated,
}

/// 決定桌面使用者的權杖能不能用來啟動程式。
///
/// 已提升的權杖只有一種情況可以接受：種類是 `Default`，表示這個工作階段沒有權限分離
/// （停用了 UAC，或使用內建的 Administrator 帳號）。這時使用者開啟的每個程式本來就是管理員，
/// 沿用它不會讓任何程式得到原本沒有的權限（使用者已決定：照樣以管理員重新開啟）。
/// 其他已提升或互相矛盾的組合一律拒絕。
fn desktop_rights(
    elevated: bool,
    kind: TOKEN_ELEVATION_TYPE,
) -> Result<DesktopRights, LaunchError> {
    const DEFAULT: TOKEN_ELEVATION_TYPE = TokenElevationTypeDefault;
    const LIMITED: TOKEN_ELEVATION_TYPE = TokenElevationTypeLimited;
    match (elevated, kind) {
        (false, DEFAULT | LIMITED) => Ok(DesktopRights::Normal),
        (true, DEFAULT) => Ok(DesktopRights::Unseparated),
        _ => Err(LaunchError::DesktopElevated),
    }
}

fn rights_of(token: &OwnedHandle) -> Result<DesktopRights, LaunchError> {
    desktop_rights(
        winproc::token_is_elevated(token)?,
        winproc::token_elevation_type(token)?,
    )
}

/// 權杖是不是一般權限。沒有權限分離時桌面使用者本身就是管理員，也不是一般權限。
pub fn has_normal_rights(token: &OwnedHandle) -> Result<bool, LaunchError> {
    Ok(rights_of(token)? == DesktopRights::Normal)
}

/// 以桌面使用者的權限啟動 `exe`（必須是絕對路徑）。
pub fn launch_as_desktop_user(exe: &Path, args: &[&str]) -> Result<(), LaunchError> {
    launch_with_token_of(&desktop_shell()?, exe, args)
}

/// 目前工作階段的桌面 shell（檔案總管）。
pub fn desktop_shell() -> Result<Process, LaunchError> {
    let pid = shell_pid().ok_or(LaunchError::NoDesktop)?;
    let shell = Process::open(pid)?.ok_or(LaunchError::NoDesktop)?;
    let sessions = [pid, std::process::id()].map(winproc::session_of);
    let [shell_session, own_session] = sessions;
    if is_confirmed_shell(pid, shell_pid(), shell_session?, own_session?) {
        Ok(shell)
    } else {
        Err(LaunchError::NoDesktop)
    }
}

/// 擁有桌面 shell 視窗的行程；沒有桌面時回傳 `None`。
fn shell_pid() -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY: 唯讀查詢；GetShellWindow 可能回傳 null，GetWindowThreadProcessId 對無效視窗回傳 0。
    let thread = unsafe {
        let window = GetShellWindow();
        if window.is_null() {
            return None;
        }
        GetWindowThreadProcessId(window, &mut pid)
    };
    (thread != 0 && pid != 0).then_some(pid)
}

/// 查到 PID 與開啟行程之間，檔案總管可能結束、PID 給了別的行程。開啟之後 PID 不會再變動，
/// 此時 shell 視窗仍屬於同一個 PID，而且在同一個登入工作階段，才能確定開到的是桌面 shell。
fn is_confirmed_shell(
    opened: u32,
    shell_now: Option<u32>,
    shell_session: u32,
    own_session: u32,
) -> bool {
    shell_now == Some(opened) && shell_session == own_session
}

fn launch_with_token_of(source: &Process, exe: &Path, args: &[&str]) -> Result<(), LaunchError> {
    let mut command_line = command_line(exe, args)?;
    let application = wide(exe)?;
    let directory = wide(
        exe.parent()
            .ok_or_else(|| invalid("executable has no parent folder"))?,
    )?;
    // 檢查的就是接下來要使用的這一個權杖，檢查之後不可能被換掉
    let token = source.duplicate_primary_token()?;
    let rights = rights_of(&token)?;
    // 不繼承本程式的環境變數，改用該使用者自己的
    let environment = EnvironmentBlock::of(&token)?;
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: 所有字串都以 NUL 結尾；command_line 可寫入（API 會暫時修改它）；
    // environment 是 Unicode 環境區塊並已設定對應旗標；其餘指標在呼叫期間有效。
    // 使用者設定檔（HKCU）在桌面登入時就已載入，不需要 LOGON_WITH_PROFILE。
    let ok = unsafe {
        CreateProcessWithTokenW(
            token.as_raw_handle(),
            0,
            application.as_ptr(),
            command_line.as_mut_ptr(),
            CREATE_SUSPENDED | CREATE_UNICODE_ENVIRONMENT,
            environment.0,
            directory.as_ptr(),
            &startup,
            &mut info,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error().into());
    }
    // SAFETY: 建立成功，兩個代碼都有效且只交給它。
    let child = unsafe { Suspended::from_info(&info) };
    child.release_if(rights)
}

/// 尚未開始執行的子行程。沒有放行就會在離開作用域時結束，不留下停住的行程。
struct Suspended {
    process: OwnedHandle,
    thread: OwnedHandle,
    released: bool,
}

impl Suspended {
    /// # Safety
    /// `info` 必須來自成功建立的暫停行程，而且代碼的擁有權只交給這裡。
    unsafe fn from_info(info: &PROCESS_INFORMATION) -> Self {
        // SAFETY: 由呼叫端保證。
        unsafe {
            Self {
                process: OwnedHandle::from_raw_handle(info.hProcess),
                thread: OwnedHandle::from_raw_handle(info.hThread),
                released: false,
            }
        }
    }

    /// 執行任何一行程式碼之前，先以子行程實際拿到的權杖再確認一次；權限與決定時不同就結束它。
    fn release_if(mut self, expected: DesktopRights) -> Result<(), LaunchError> {
        let token = winproc::process_token(self.process.as_handle())?;
        if rights_of(&token)? != expected {
            return Err(LaunchError::DesktopElevated);
        }
        // SAFETY: thread 是有效的主執行緒代碼。
        if unsafe { ResumeThread(self.thread.as_raw_handle()) } == u32::MAX {
            return Err(io::Error::last_os_error().into());
        }
        self.released = true;
        Ok(())
    }
}

impl Drop for Suspended {
    fn drop(&mut self) {
        if self.released {
            return;
        }
        // SAFETY: process 有效，且建立時取得完整權限。
        if unsafe { TerminateProcess(self.process.as_raw_handle(), 1) } == 0 {
            let e = io::Error::last_os_error();
            crate::logging::error("platform", &format!("無法結束未放行的子行程：{e}"));
        }
    }
}

/// 某個使用者的環境變數區塊。
struct EnvironmentBlock(*mut c_void);

impl EnvironmentBlock {
    fn of(token: &OwnedHandle) -> io::Result<Self> {
        let mut block = null_mut();
        // SAFETY: token 有效；第三個參數 0 表示不混入本行程的環境變數。
        if unsafe { CreateEnvironmentBlock(&mut block, token.as_raw_handle(), 0) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(block))
    }
}

impl Drop for EnvironmentBlock {
    fn drop(&mut self) {
        // SAFETY: 由 CreateEnvironmentBlock 配置，只釋放一次。
        unsafe { DestroyEnvironmentBlock(self.0) };
    }
}

/// CreateProcessWithTokenW 文件規定的命令列長度上限（含結尾 NUL）。
const MAX_COMMAND_LINE: usize = 1024;

/// 組出 `"執行檔" 參數…`。參數只接受不需要加引號的旗標（英數字與 `-`），
/// 執行檔必須是不含引號的絕對路徑，否則拒絕，不嘗試跳脫。
fn command_line(exe: &Path, args: &[&str]) -> io::Result<Vec<u16>> {
    const QUOTE: u16 = b'"' as u16;
    if !exe.is_absolute() {
        return Err(invalid("executable path is not absolute"));
    }
    let is_plain_flag =
        |a: &str| !a.is_empty() && a.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
    if !args.iter().all(|a| is_plain_flag(a)) {
        return Err(invalid("argument is not a plain flag"));
    }
    let mut path = wide(exe)?;
    path.pop(); // 結尾的 NUL
    if path.contains(&QUOTE) {
        return Err(invalid("executable path contains a quote"));
    }
    let mut line = vec![QUOTE];
    line.extend(path);
    line.push(QUOTE);
    for a in args {
        line.extend(" ".encode_utf16().chain(a.encode_utf16()));
    }
    line.push(0);
    if line.len() > MAX_COMMAND_LINE {
        return Err(invalid("command line is too long"));
    }
    Ok(line)
}

/// 轉成以 NUL 結尾的 UTF-16；內含 NUL 會被截斷成別的路徑，因此拒絕。
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut w: Vec<u16> = path.as_os_str().encode_wide().collect();
    if w.contains(&0) {
        return Err(invalid("path contains NUL"));
    }
    w.push(0);
    Ok(w)
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, reason)
}

#[cfg(test)]
mod tests {
    use super::super::winproc::test_support::StandIn;
    use super::*;
    use std::time::Duration;

    #[test]
    fn command_line_quotes_the_path_and_appends_flags() {
        let line = command_line(Path::new(r"D:\遠端 工具\rustdesk.exe"), &["--tray"]).unwrap();
        assert_eq!(
            String::from_utf16(&line).unwrap(),
            "\"D:\\遠端 工具\\rustdesk.exe\" --tray\0"
        );
        let line = command_line(Path::new(r"C:\rustdesk.exe"), &[]).unwrap();
        assert_eq!(String::from_utf16(&line).unwrap(), "\"C:\\rustdesk.exe\"\0");
    }

    #[test]
    fn command_line_rejects_anything_ambiguous() {
        let ok = Path::new(r"C:\rustdesk.exe");
        for exe in ["rustdesk.exe", r#"C:\a.exe" --x.exe"#, "C:\\a\0b.exe", ""] {
            assert!(command_line(Path::new(exe), &[]).is_err(), "{exe:?}");
        }
        for arg in ["", "a b", "\"", "--x\0", "--密碼", "a&b"] {
            assert!(command_line(ok, &[arg]).is_err(), "{arg:?}");
        }
        let long = format!(r"C:\{}\rustdesk.exe", "a".repeat(MAX_COMMAND_LINE));
        assert!(command_line(Path::new(&long), &[]).is_err());
    }

    #[test]
    fn shell_must_still_own_the_pid_and_share_the_session() {
        assert!(is_confirmed_shell(8, Some(8), 1, 1));
        assert!(!is_confirmed_shell(8, Some(12), 1, 1)); // 檔案總管重新啟動，PID 已不同
        assert!(!is_confirmed_shell(8, None, 1, 1)); // shell 視窗已消失
        assert!(!is_confirmed_shell(8, Some(8), 2, 1)); // 別的登入工作階段
    }

    /// 以管理員執行只有一種情況可以接受：整個工作階段沒有權限分離。
    #[test]
    fn elevated_desktop_is_accepted_only_without_separation() {
        use windows_sys::Win32::Security::TokenElevationTypeFull;
        let rights = |elevated, kind| desktop_rights(elevated, kind).ok();
        assert_eq!(
            rights(true, TokenElevationTypeDefault),
            Some(DesktopRights::Unseparated)
        );
        // UAC 啟用時的一般登入，以及標準使用者
        for kind in [TokenElevationTypeLimited, TokenElevationTypeDefault] {
            assert_eq!(rights(false, kind), Some(DesktopRights::Normal));
        }
        // UAC 分離出來的管理員權杖、互相矛盾或未知的組合都拒絕
        for (elevated, kind) in [
            (true, TokenElevationTypeFull),
            (true, TokenElevationTypeLimited),
            (false, TokenElevationTypeFull),
            (true, 0),
            (false, 0),
            (true, 99),
        ] {
            assert!(
                matches!(
                    desktop_rights(elevated, kind),
                    Err(LaunchError::DesktopElevated)
                ),
                "{elevated} {kind}"
            );
        }
    }

    /// 權限查不到時回報錯誤，不可當成「沒有權限分離」。
    #[test]
    fn unreadable_token_is_an_error() {
        let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        let error = rights_of(&OwnedHandle::from(file)).unwrap_err();
        assert!(matches!(error, LaunchError::Os(_)), "{error:?}");
    }

    fn own_rights() -> Result<DesktopRights, LaunchError> {
        let me = Process::open(std::process::id()).unwrap().unwrap();
        rights_of(&me.duplicate_primary_token().unwrap())
    }

    /// 建立暫停的替身，權杖與測試行程相同（一般的 CreateProcessW，不需要管理員權限）。
    fn suspended(s: &StandIn) -> (Suspended, Process) {
        use windows_sys::Win32::System::Threading::{CreateProcessW, CREATE_NO_WINDOW};
        let application = wide(&s.exe()).unwrap();
        let mut line = command_line(&s.exe(), &["--tray"]).unwrap();
        let startup = STARTUPINFOW {
            cb: size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        // SAFETY: 字串都以 NUL 結尾且 line 可寫入；可省略的參數都是 null；成功後代碼只交給 Suspended。
        let child = unsafe {
            let ok = CreateProcessW(
                application.as_ptr(),
                line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                CREATE_SUSPENDED | CREATE_NO_WINDOW,
                std::ptr::null(),
                std::ptr::null(),
                &startup,
                &mut info,
            );
            assert_ne!(ok, 0, "{}", io::Error::last_os_error());
            Suspended::from_info(&info)
        };
        let process = Process::open(info.dwProcessId).unwrap().unwrap();
        assert!(!process.exited_within(Duration::ZERO).unwrap());
        (child, process)
    }

    /// 二次確認不符時，子行程必須在執行任何程式碼之前就被結束，不能留下停住或已放行的行程。
    #[test]
    fn child_with_unexpected_rights_is_terminated() {
        let s = StandIn::new("mismatch");
        let (child, process) = suspended(&s);
        let wrong = match own_rights() {
            Ok(DesktopRights::Normal) => DesktopRights::Unseparated,
            _ => DesktopRights::Normal,
        };
        let error = child.release_if(wrong).unwrap_err();
        assert!(matches!(error, LaunchError::DesktopElevated), "{error:?}");
        assert!(process.exited_within(Duration::from_secs(5)).unwrap());
    }

    /// 確認之前就因為其他錯誤提早返回時，同樣要結束子行程。
    #[test]
    fn child_dropped_before_release_is_terminated() {
        let s = StandIn::new("dropped");
        let (child, process) = suspended(&s);
        drop(child);
        assert!(process.exited_within(Duration::from_secs(5)).unwrap());
    }

    /// 對照組：確認相符時放行，不會被清理掉。
    #[test]
    fn child_with_expected_rights_keeps_running() {
        let Ok(own) = own_rights() else {
            eprintln!("略過：以 UAC 提權後的管理員執行，沒有可以接受的權限");
            return;
        };
        let s = StandIn::new("released");
        let (child, process) = suspended(&s);
        let released = child.release_if(own);
        let exited = process.exited_within(Duration::from_millis(500));
        process.terminate().unwrap(); // 先收尾再檢查，失敗時也不留下行程
        assert!(process.exited_within(Duration::from_secs(5)).unwrap());
        released.unwrap();
        assert!(!exited.unwrap());
    }

    /// 不能降權時一定失敗，而且什麼都沒有啟動：
    /// - 以 UAC 提權後的管理員執行測試：來源權杖是管理員，直接拒絕；
    /// - 以一般權限執行測試（本機）：系統拒絕建立行程（沒有 SeImpersonatePrivilege）。
    ///
    /// 沒有權限分離的環境（例如停用 UAC 的 CI）本來就允許啟動，沒有拒絕可以測，略過。
    #[test]
    fn refusal_never_starts_the_program() {
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
        let not_privileged = |e: &LaunchError| matches!(e, LaunchError::Os(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD));
        let own = own_rights();
        if matches!(own, Ok(DesktopRights::Unseparated)) {
            eprintln!("略過：這個環境沒有權限分離");
            return;
        }
        let s = StandIn::new("refuse");
        let me = Process::open(std::process::id()).unwrap().unwrap();
        let error = launch_with_token_of(&me, &s.exe(), &["--tray"]).unwrap_err();
        if own.is_err() {
            assert!(matches!(error, LaunchError::DesktopElevated), "{error:?}");
        } else {
            assert!(not_privileged(&error), "{error:?}");
            // 真正的入口：有桌面時會通過權杖檢查，走到最後一步才被系統拒絕
            let error = launch_as_desktop_user(&s.exe(), &["--tray"]).unwrap_err();
            let no_desktop = matches!(error, LaunchError::NoDesktop);
            assert!(no_desktop || not_privileged(&error), "{error:?}");
            eprintln!("降權啟動的入口結果：{error:?}");
        }
        assert!(winproc::in_current_session(&s.image_name)
            .unwrap()
            .is_empty());
    }

    /// 真正的啟動。需要在「以系統管理員身分執行」的終端機、且有已登入的桌面時手動執行：
    /// `cargo test --lib elevated_launches_with_desktop_rights -- --ignored --nocapture`
    /// 只啟動複製出來的 cmd.exe（會短暫出現主控台視窗），不接觸 RustDesk。
    /// UAC 啟用時驗證降權；在停用 UAC 的電腦上執行，則是驗證「照樣以管理員開啟」的例外。
    #[test]
    #[ignore = "需要系統管理員權限與已登入的桌面"]
    fn elevated_launches_with_desktop_rights() {
        assert!(
            winproc::current_process_is_elevated().unwrap(),
            "請在系統管理員終端機執行"
        );
        let shell = desktop_shell().unwrap().duplicate_primary_token().unwrap();
        let expected = rights_of(&shell).unwrap();
        eprintln!("桌面使用者的權限：{expected:?}");
        let s = StandIn::new("launch");
        launch_as_desktop_user(&s.exe(), &["--tray"]).unwrap();
        let p = winproc::in_current_session(&s.image_name)
            .unwrap()
            .remove(0);
        let rights = p
            .duplicate_primary_token()
            .map_err(LaunchError::from)
            .and_then(|token| rights_of(&token));
        let command = p.command_line();
        let image = p.image_path();
        p.terminate().unwrap(); // 先收尾再檢查，失敗時也不留下行程
        assert!(p.exited_within(Duration::from_secs(5)).unwrap());
        assert_eq!(rights.unwrap(), expected);
        assert!(command.unwrap().ends_with("--tray"));
        assert_eq!(
            std::fs::canonicalize(image.unwrap()).unwrap(),
            std::fs::canonicalize(s.exe()).unwrap()
        );
    }
}
