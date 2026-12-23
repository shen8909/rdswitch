//! 以桌面使用者的一般權限啟動程式。本程式在 Windows 以系統管理員身分執行，
//! 直接啟動的子行程會繼承管理員權杖，因此改用桌面 shell（檔案總管）的權杖。
//!
//! 任何一步失敗都回傳錯誤，沒有「改以管理員啟動」的退路。

use super::winproc::{self, Process};
use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsHandle, AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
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
    /// 桌面 shell 本身就握有管理員權限（例如停用了 UAC），用它的權杖等於以管理員啟動。
    DesktopElevated,
    Os(io::Error),
}

impl From<io::Error> for LaunchError {
    fn from(e: io::Error) -> Self {
        Self::Os(e)
    }
}

/// 以桌面使用者的一般權限啟動 `exe`（必須是絕對路徑）。
pub fn launch_as_desktop_user(exe: &Path, args: &[&str]) -> Result<(), LaunchError> {
    launch_with_token_of(&desktop_shell()?, exe, args)
}

fn desktop_shell() -> Result<Process, LaunchError> {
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
    if winproc::token_is_elevated(&token)? {
        return Err(LaunchError::DesktopElevated);
    }
    // 不繼承本程式（管理員）的環境變數，改用該使用者自己的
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
    // SAFETY: 成功時兩個代碼都由本函式獨有、必須關閉。
    let child = unsafe {
        Suspended {
            process: OwnedHandle::from_raw_handle(info.hProcess),
            thread: OwnedHandle::from_raw_handle(info.hThread),
            released: false,
        }
    };
    child.release_if_unelevated()
}

/// 尚未開始執行的子行程。沒有放行就會在離開作用域時結束，不留下停住的行程。
struct Suspended {
    process: OwnedHandle,
    thread: OwnedHandle,
    released: bool,
}

impl Suspended {
    /// 執行任何一行程式碼之前，先以子行程實際拿到的權杖再確認一次。
    fn release_if_unelevated(mut self) -> Result<(), LaunchError> {
        if winproc::process_is_elevated(self.process.as_handle())? {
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
            eprintln!("無法結束未放行的子行程：{e}");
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

    /// 不能降權時一定失敗，而且什麼都沒有啟動：
    /// - 以管理員執行測試（CI）：來源權杖是管理員，直接拒絕；
    /// - 以一般權限執行測試（本機）：系統拒絕建立行程（沒有 SeImpersonatePrivilege）。
    #[test]
    fn refusal_never_starts_the_program() {
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
        let not_privileged = |e: &LaunchError| matches!(e, LaunchError::Os(e) if e.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD));
        let s = StandIn::new("refuse");
        let me = Process::open(std::process::id()).unwrap().unwrap();
        let error = launch_with_token_of(&me, &s.exe(), &["--tray"]).unwrap_err();
        if winproc::current_process_is_elevated().unwrap() {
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

    /// 真正的降權啟動。需要在「以系統管理員身分執行」的終端機、且有已登入的桌面時手動執行：
    /// `cargo test --lib elevated_launches_with_normal_rights -- --ignored`
    /// 只啟動複製出來的 cmd.exe（會短暫出現主控台視窗），不接觸 RustDesk。
    #[test]
    #[ignore = "需要系統管理員權限與已登入的桌面"]
    fn elevated_launches_with_normal_rights() {
        assert!(
            winproc::current_process_is_elevated().unwrap(),
            "請在系統管理員終端機執行"
        );
        let s = StandIn::new("launch");
        launch_as_desktop_user(&s.exe(), &["--tray"]).unwrap();
        let p = winproc::in_current_session(&s.image_name)
            .unwrap()
            .remove(0);
        let elevated = winproc::token_is_elevated(&p.duplicate_primary_token().unwrap());
        let command = p.command_line();
        let image = p.image_path();
        p.terminate().unwrap(); // 先收尾再檢查，失敗時也不留下行程
        assert!(p.exited_within(Duration::from_secs(5)).unwrap());
        assert!(!elevated.unwrap());
        assert!(command.unwrap().ends_with("--tray"));
        assert_eq!(
            std::fs::canonicalize(image.unwrap()).unwrap(),
            std::fs::canonicalize(s.exe()).unwrap()
        );
    }
}
