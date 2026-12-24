//! Windows 行程與權杖的查詢、結束。只包裝系統呼叫，不含「RustDesk 該怎麼處理」的規則。
//!
//! 全部使用 UTF-16 版 API，不經過 PowerShell：外部指令以主控台的 OEM 編碼輸出，
//! 當成 UTF-8 解碼會弄壞中文等非 ASCII 路徑。

use std::ffi::OsString;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::io::{AsHandle, AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::Wdk::System::Threading::{
    NtQueryInformationProcess, ProcessCommandLineInformation,
};
use windows_sys::Win32::Foundation::{
    RtlNtStatusToDosError, ERROR_INVALID_PARAMETER, ERROR_NO_MORE_FILES, HANDLE,
    INVALID_HANDLE_VALUE, UNICODE_STRING, WAIT_OBJECT_0, WAIT_TIMEOUT,
};
use windows_sys::Win32::Security::{
    DuplicateTokenEx, GetTokenInformation, SecurityImpersonation, TokenElevation,
    TokenElevationType, TokenImpersonation, TokenImpersonationLevel, TokenPrimary,
    SECURITY_IMPERSONATION_LEVEL, TOKEN_ACCESS_MASK, TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID,
    TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE, TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE,
    TOKEN_IMPERSONATE, TOKEN_INFORMATION_CLASS, TOKEN_QUERY, TOKEN_TYPE,
};
use windows_sys::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, Process32FirstW, Process32NextW, PROCESSENTRY32W, TH32CS_SNAPPROCESS,
};
use windows_sys::Win32::System::RemoteDesktop::ProcessIdToSessionId;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, OpenProcess, OpenProcessToken, OpenThreadToken,
    QueryFullProcessImageNameW, TerminateProcess, WaitForSingleObject, PROCESS_ACCESS_RIGHTS,
    PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

/// 正在結束、但還沒完全退出的行程，查詢與結束都會失敗（例如「存取被拒」）；
/// 等到它退出才能與真正的失敗分辨。與 `stop_gui` 等待 GUI 結束的上限相同。
const EXITING_GRACE: Duration = Duration::from_secs(8);

/// 開啟中的行程。代碼還在時作業系統不會把同一個 PID 給別的行程，
/// 所以查詢與結束的一定是同一個行程（避免「查詢後、結束前 PID 被重複使用」）。
pub struct Process {
    handle: OwnedHandle,
    pid: u32,
}

impl Process {
    /// 開啟行程供查詢；行程已不存在時回傳 `None`。
    pub fn open(pid: u32) -> io::Result<Option<Self>> {
        let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_SYNCHRONIZE;
        match open_handle(pid, access) {
            Ok(handle) => Ok(Some(Self { handle, pid })),
            Err(e) if is_gone(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    /// 在 `timeout` 內是否已經結束（`Duration::ZERO` 只檢查、不等待）。
    pub fn exited_within(&self, timeout: Duration) -> io::Result<bool> {
        // INFINITE 是 u32::MAX；上限設為比它小，避免變成無限等待
        let ms = u32::try_from(timeout.as_millis()).map_or(u32::MAX - 1, |ms| ms.min(u32::MAX - 1));
        // SAFETY: handle 有效且具有 SYNCHRONIZE 權限。
        match unsafe { WaitForSingleObject(self.handle.as_raw_handle(), ms) } {
            WAIT_OBJECT_0 => Ok(true),
            WAIT_TIMEOUT => Ok(false),
            _ => Err(io::Error::last_os_error()),
        }
    }

    /// 作業系統記錄的執行檔完整路徑。命令列可由啟動者任意填寫，不可用來判斷執行檔是哪一個。
    pub fn image_path(&self) -> io::Result<PathBuf> {
        let mut buf = vec![0u16; 32_768]; // Windows 路徑長度上限
        let mut len = buf.len() as u32;
        // SAFETY: buf 可寫入 len 個 u16；成功時 len 會被設為不含結尾 NUL 的字元數。
        let ok = unsafe {
            QueryFullProcessImageNameW(
                self.handle.as_raw_handle(),
                PROCESS_NAME_WIN32,
                buf.as_mut_ptr(),
                &mut len,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        let path = buf
            .get(..len as usize)
            .filter(|p| !p.is_empty())
            .ok_or_else(|| io::Error::other("image path length out of range"))?;
        Ok(OsString::from_wide(path).into())
    }

    /// 命令列（只用來辨識 `--tray`、`--service` 等旗標；內容由啟動者決定，不可信任）。
    pub fn command_line(&self) -> io::Result<String> {
        // UNICODE_STRING 後面緊接著字串；長度欄位是 u16，所以這個大小一定放得下。
        // 用 u64 陣列確保對齊。
        let mut buf = vec![0u64; (size_of::<UNICODE_STRING>() + 0x1_0000) / 8 + 1];
        let mut returned = 0u32;
        // SAFETY: buf 可寫入傳入的位元組數，且對齊足以容納 UNICODE_STRING。
        let status = unsafe {
            NtQueryInformationProcess(
                self.handle.as_raw_handle(),
                ProcessCommandLineInformation,
                buf.as_mut_ptr().cast(),
                size_of_val(buf.as_slice()) as u32,
                &mut returned,
            )
        };
        if status < 0 {
            // SAFETY: 純粹的錯誤碼轉換。
            let code = unsafe { RtlNtStatusToDosError(status) };
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        unicode_string_in(&buf)
            .map(|s| String::from_utf16_lossy(&s))
            .ok_or_else(|| io::Error::other("malformed command line information"))
    }

    /// 這個行程的權杖，只供查詢。
    pub fn token(&self) -> io::Result<OwnedHandle> {
        process_token(self.handle.as_handle())
    }

    /// 複製這個行程的權杖，成為可用來啟動新行程的主要權杖。只要求啟動行程所需的權限。
    pub fn duplicate_primary_token(&self) -> io::Result<OwnedHandle> {
        const ACCESS: TOKEN_ACCESS_MASK = TOKEN_QUERY
            | TOKEN_DUPLICATE
            | TOKEN_ASSIGN_PRIMARY
            | TOKEN_ADJUST_DEFAULT
            | TOKEN_ADJUST_SESSIONID;
        self.duplicate_token(ACCESS, TokenPrimary)
    }

    /// 複製這個行程的權杖，成為可讓執行緒模擬的權杖（見 `winimpersonate`）。
    pub fn duplicate_impersonation_token(&self) -> io::Result<OwnedHandle> {
        self.duplicate_token(TOKEN_QUERY | TOKEN_IMPERSONATE, TokenImpersonation)
    }

    fn duplicate_token(
        &self,
        access: TOKEN_ACCESS_MASK,
        kind: TOKEN_TYPE,
    ) -> io::Result<OwnedHandle> {
        let source = open_process_token(self.handle.as_handle(), TOKEN_QUERY | TOKEN_DUPLICATE)?;
        let mut token: HANDLE = null_mut();
        // SAFETY: source 有效且具有 TOKEN_DUPLICATE；token 指向可寫入的區域變數。
        let ok = unsafe {
            DuplicateTokenEx(
                source.as_raw_handle(),
                access,
                null(),
                SecurityImpersonation,
                kind,
                &mut token,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: 成功時 token 是由本函式獨有、必須關閉的代碼。
        Ok(unsafe { OwnedHandle::from_raw_handle(token) })
    }

    /// 開啟到的是不是仍在執行、檔名與工作階段都相符的行程。清單快照與開啟之間 PID 可能已經
    /// 給了別的行程，所以開啟後（PID 從此固定）要以作業系統的紀錄再比對一次。
    fn is_still(&self, image_name: &str, session: u32) -> io::Result<bool> {
        if self.exited_within(Duration::ZERO)? {
            return Ok(false);
        }
        let matches = self.image_path().and_then(|path| {
            Ok(has_file_name(&path, image_name) && session_of(self.pid)? == session)
        });
        match matches {
            Err(e) if !self.exited_within(EXITING_GRACE)? => Err(e),
            result => Ok(result.unwrap_or(false)), // 查詢失敗是因為它剛好結束
        }
    }

    /// 強制結束行程。已經自行結束也算成功（那正是我們要的結果）。
    pub fn terminate(&self) -> io::Result<()> {
        // self.handle 還開著，PID 不會被重複使用，這裡開到的一定是同一個行程
        let result = open_handle(self.pid, PROCESS_TERMINATE).and_then(|h| {
            // SAFETY: h 有效且具有 PROCESS_TERMINATE 權限。
            match unsafe { TerminateProcess(h.as_raw_handle(), 1) } {
                0 => Err(io::Error::last_os_error()),
                _ => Ok(()),
            }
        });
        match result {
            Err(e) if !self.exited_within(EXITING_GRACE)? => Err(e),
            _ => Ok(()),
        }
    }
}

/// 與本行程同一個登入工作階段、執行檔名（不分大小寫）為 `image_name`、仍在執行的行程。
/// 任何一個無法查詢就回傳錯誤，不可當成「沒有在執行」。
pub fn in_current_session(image_name: &str) -> io::Result<Vec<Process>> {
    let session = session_of(std::process::id())?;
    let mut found = vec![];
    for pid in pids_named(image_name)? {
        match session_of(pid) {
            Ok(s) if s == session => {}
            Ok(_) => continue,
            Err(e) if is_gone(&e) => continue, // 快照之後已結束
            Err(e) => return Err(e),
        }
        if let Some(p) = Process::open(pid)? {
            if p.is_still(image_name, session)? {
                found.push(p);
            }
        }
    }
    Ok(found)
}

/// 執行檔名是否為 `image_name`。不分大小寫的規則與 `pids_named` 相同。
fn has_file_name(path: &Path, image_name: &str) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(image_name))
}

fn pids_named(image_name: &str) -> io::Result<Vec<u32>> {
    // SAFETY: 只建立系統行程清單的快照。
    let raw = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) };
    if raw == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: raw 是本函式獨有、必須關閉的代碼。
    let snapshot = unsafe { OwnedHandle::from_raw_handle(raw) };
    let mut entry = PROCESSENTRY32W {
        dwSize: size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut pids = vec![];
    // SAFETY: snapshot 有效；entry 可寫入且 dwSize 已設定。
    let mut more = unsafe { Process32FirstW(snapshot.as_raw_handle(), &mut entry) };
    while more != 0 {
        let name = entry.szExeFile.split(|&c| c == 0).next();
        if String::from_utf16_lossy(name.unwrap_or_default()).eq_ignore_ascii_case(image_name) {
            pids.push(entry.th32ProcessID);
        }
        // SAFETY: 同上。
        more = unsafe { Process32NextW(snapshot.as_raw_handle(), &mut entry) };
    }
    // 只有「沒有更多項目」是正常結束；其他錯誤代表清單不完整
    let end = io::Error::last_os_error();
    if end.raw_os_error() != Some(ERROR_NO_MORE_FILES as i32) {
        return Err(end);
    }
    Ok(pids)
}

/// 行程所屬的登入工作階段。
pub fn session_of(pid: u32) -> io::Result<u32> {
    let mut session = 0u32;
    // SAFETY: session 是可寫入的區域變數。
    if unsafe { ProcessIdToSessionId(pid, &mut session) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(session)
}

fn open_handle(pid: u32, access: PROCESS_ACCESS_RIGHTS) -> io::Result<OwnedHandle> {
    // SAFETY: 不繼承代碼；失敗時回傳 null。
    let raw = unsafe { OpenProcess(access, 0, pid) };
    if raw.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 成功時 raw 是本函式獨有、必須關閉的代碼。
    Ok(unsafe { OwnedHandle::from_raw_handle(raw) })
}

/// 系統以 ERROR_INVALID_PARAMETER 表示「沒有這個 PID」。
fn is_gone(e: &io::Error) -> bool {
    e.raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32)
}

/// 取出緩衝區開頭的 UNICODE_STRING 所指的內容。字串必須完全位於同一個緩衝區內，否則回傳 `None`。
fn unicode_string_in(buf: &[u64]) -> Option<Vec<u16>> {
    let total = size_of_val(buf);
    if total < size_of::<UNICODE_STRING>() {
        return None;
    }
    // SAFETY: 長度已檢查；u64 陣列的對齊足夠；UNICODE_STRING 的任何位元組組合都有效。
    let header = unsafe { buf.as_ptr().cast::<UNICODE_STRING>().read() };
    let bytes = usize::from(header.Length);
    if bytes == 0 {
        return Some(vec![]);
    }
    let base = buf.as_ptr() as usize;
    let offset = (header.Buffer as usize).checked_sub(base)?;
    let end = offset.checked_add(bytes)?;
    if offset % 2 != 0 || bytes % 2 != 0 || end > total {
        return None;
    }
    // SAFETY: [offset, offset + bytes) 位於 buf 內且對齊到 u16；內容已初始化。
    let text = unsafe {
        std::slice::from_raw_parts(buf.as_ptr().cast::<u8>().add(offset).cast(), bytes / 2)
    };
    Some(text.to_vec())
}

/// 本行程的權杖是否已提升（TokenElevation）。直接問核心，不依賴任何系統服務是否啟動。
pub fn current_process_is_elevated() -> io::Result<bool> {
    token_is_elevated(&current_process_token()?)
}

/// 本行程的權杖，只供查詢。
pub fn current_process_token() -> io::Result<OwnedHandle> {
    // SAFETY: GetCurrentProcess 回傳永遠有效的虛擬代碼，不需要關閉。
    process_token(unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess()) })
}

/// 開啟行程的權杖，只供查詢。
pub fn process_token(process: BorrowedHandle<'_>) -> io::Result<OwnedHandle> {
    open_process_token(process, TOKEN_QUERY)
}

fn open_process_token(
    process: BorrowedHandle<'_>,
    access: TOKEN_ACCESS_MASK,
) -> io::Result<OwnedHandle> {
    let mut token: HANDLE = null_mut();
    // SAFETY: process 在呼叫期間有效；token 指向可寫入的區域變數。
    if unsafe { OpenProcessToken(process.as_raw_handle(), access, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 成功時 token 是由本函式獨有、必須關閉的代碼。
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// 目前執行緒正在模擬的權杖，只供查詢；沒有模擬時是錯誤。
pub fn current_thread_token() -> io::Result<OwnedHandle> {
    /// 以行程（而不是正在模擬的使用者）的權限開啟。
    const AS_PROCESS: i32 = 1;
    let mut token: HANDLE = null_mut();
    // SAFETY: GetCurrentThread 回傳永遠有效的虛擬代碼，不需要關閉；token 指向可寫入的區域變數。
    if unsafe { OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, AS_PROCESS, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 成功時 token 是由本函式獨有、必須關閉的代碼。
    Ok(unsafe { OwnedHandle::from_raw_handle(token) })
}

/// 模擬權杖的等級；`token` 是主要權杖時是錯誤。
pub fn token_impersonation_level(token: &OwnedHandle) -> io::Result<SECURITY_IMPERSONATION_LEVEL> {
    // SAFETY: TokenImpersonationLevel 的內容就是 SECURITY_IMPERSONATION_LEVEL（整數）。
    unsafe { token_information(token, TokenImpersonationLevel) }
}

pub fn token_is_elevated(token: &OwnedHandle) -> io::Result<bool> {
    // SAFETY: TokenElevation 的內容就是 TOKEN_ELEVATION（只有一個整數欄位）。
    let info: TOKEN_ELEVATION = unsafe { token_information(token, TokenElevation) }?;
    Ok(info.TokenIsElevated != 0)
}

/// 權杖有沒有權限分離：`TokenElevationTypeFull`／`Limited` 是 UAC 分出來的一對，
/// `Default` 表示這個帳號在這個工作階段只有一種權限。
pub fn token_elevation_type(token: &OwnedHandle) -> io::Result<TOKEN_ELEVATION_TYPE> {
    // SAFETY: TokenElevationType 的內容就是 TOKEN_ELEVATION_TYPE（整數）。
    unsafe { token_information(token, TokenElevationType) }
}

/// 查詢固定大小的權杖資訊。
///
/// # Safety
/// `T` 必須是 `class` 對應的型別，而且任何位元組組合都是有效的值（例如只含整數）。
unsafe fn token_information<T: Default>(
    token: &OwnedHandle,
    class: TOKEN_INFORMATION_CLASS,
) -> io::Result<T> {
    let size = u32::try_from(size_of::<T>()).map_err(io::Error::other)?;
    let mut info = T::default();
    let mut returned = 0u32;
    // SAFETY: info 可寫入 size 個位元組；型別由呼叫端保證。
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            class,
            (&raw mut info).cast(),
            size,
            &mut returned,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if returned != size {
        return Err(io::Error::other("unexpected token information size"));
    }
    Ok(info)
}

/// 測試用的無害替身：把 cmd.exe 複製到含中文的路徑執行，不接觸真實的 RustDesk。
/// 離開作用域時結束行程並刪除檔案。
#[cfg(test)]
pub mod test_support {
    use std::path::PathBuf;
    use std::process::{Child, Stdio};

    pub struct StandIn {
        dir: PathBuf,
        /// 執行檔名（每次不同，平行執行的測試互不干擾）
        pub image_name: String,
        children: Vec<Child>,
    }

    impl StandIn {
        pub fn new(tag: &str) -> Self {
            let id = format!("{}-{tag}", std::process::id());
            let dir = std::env::temp_dir().join(format!("rdswitch 測試 資料夾 {id}"));
            std::fs::create_dir_all(&dir).unwrap();
            let image_name = format!("rdswitch-測試-{id}.exe");
            let cmd = super::super::windows_dir().join(r"System32\cmd.exe");
            std::fs::copy(cmd, dir.join(&image_name)).unwrap();
            Self {
                dir,
                image_name,
                children: vec![],
            }
        }

        pub fn exe(&self) -> PathBuf {
            self.dir.join(&self.image_name)
        }

        /// 啟動一個停在標準輸入、帶有指定旗標的行程；回傳 PID。
        pub fn spawn(&mut self, flag: &str) -> u32 {
            let child = super::super::command(self.exe())
                .args(["/d", "/q", "/k", "rem", flag])
                .stdin(Stdio::piped())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let pid = child.id();
            self.children.push(child);
            pid
        }
    }

    impl Drop for StandIn {
        fn drop(&mut self) {
            for c in &mut self.children {
                let _ = c.kill();
                let _ = c.wait();
            }
            // 行程剛結束時，執行檔可能還被系統或防毒軟體鎖住，多試幾次才不會留下檔案
            for _ in 0..30 {
                match std::fs::remove_dir_all(&self.dir) {
                    Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    _ => return,
                }
            }
            eprintln!("無法刪除測試資料夾：{}", self.dir.display());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::StandIn;
    use super::*;

    fn same_file(a: &std::path::Path, b: &std::path::Path) -> bool {
        std::fs::canonicalize(a).unwrap() == std::fs::canonicalize(b).unwrap()
    }

    #[test]
    fn finds_processes_and_reads_non_ascii_paths_exactly() {
        let mut s = StandIn::new("find");
        assert!(in_current_session(&s.image_name).unwrap().is_empty());
        let pid = s.spawn("--tray");
        // 檔名不分大小寫
        let found = in_current_session(&s.image_name.to_ascii_uppercase()).unwrap();
        assert_eq!(found.iter().map(Process::pid).collect::<Vec<_>>(), [pid]);
        let image = found[0].image_path().unwrap();
        assert!(image.to_string_lossy().contains("測試 資料夾"), "{image:?}");
        assert!(same_file(&image, &s.exe()));
        let cmd = found[0].command_line().unwrap();
        assert!(
            cmd.contains("測試 資料夾") && cmd.ends_with("--tray"),
            "{cmd}"
        );
    }

    #[test]
    fn terminate_ends_the_process_and_accepts_one_that_already_exited() {
        let mut s = StandIn::new("terminate");
        s.spawn("--tray");
        let p = in_current_session(&s.image_name).unwrap().remove(0);
        assert!(!p.exited_within(Duration::ZERO).unwrap());
        p.terminate().unwrap();
        assert!(p.exited_within(Duration::from_secs(5)).unwrap());
        p.terminate().unwrap();
        assert!(in_current_session(&s.image_name).unwrap().is_empty());
    }

    /// PID 被別的行程重複使用時，開啟到的檔名或工作階段不符，必須略過（否則會關錯程式）。
    #[test]
    fn a_reused_pid_is_not_mistaken_for_the_target() {
        let mut s = StandIn::new("reuse");
        let pid = s.spawn("--tray");
        let session = session_of(pid).unwrap();
        let p = Process::open(pid).unwrap().unwrap();
        assert!(p.is_still(&s.image_name, session).unwrap());
        assert!(!p.is_still("rustdesk.exe", session).unwrap());
        assert!(!p.is_still(&s.image_name, session + 1).unwrap());
        p.terminate().unwrap();
        assert!(p.exited_within(EXITING_GRACE).unwrap());
        assert!(!p.is_still(&s.image_name, session).unwrap());
    }

    #[test]
    fn file_name_must_match_exactly_except_for_case() {
        let name = "rustdesk.exe";
        assert!(has_file_name(Path::new(r"D:\遠端\RustDesk.EXE"), name));
        for other in [
            r"D:\rustdesk.exe\other.exe",
            r"D:\my-rustdesk.exe",
            r"D:\rustdesk.exe.bak",
            r"D:\",
            "",
        ] {
            assert!(!has_file_name(Path::new(other), name), "{other}");
        }
    }

    /// 不存在的 PID 是「已結束」；沒有權限則是錯誤，兩者不可混為一談。
    #[test]
    fn missing_process_differs_from_access_denied() {
        // PID 都是 4 的倍數，奇數一定不存在
        assert!(Process::open(u32::MAX).unwrap().is_none());
        assert!(is_gone(&session_of(u32::MAX).unwrap_err()));
        assert!(!is_gone(&io::Error::from_raw_os_error(5))); // ERROR_ACCESS_DENIED
    }

    /// 建立 UNICODE_STRING 緩衝區；`offset` 是字串相對於緩衝區開頭的位元組位置。
    fn unicode_buffer(text: &str, length: u16, offset: usize) -> Vec<u64> {
        let mut buf = vec![0u64; 8];
        let base = buf.as_mut_ptr().cast::<u8>();
        for (i, c) in text.encode_utf16().enumerate() {
            // SAFETY: 測試的字串很短，都落在 64 位元組的緩衝區內。
            unsafe { base.add(16 + i * 2).cast::<u16>().write(c) };
        }
        let header = UNICODE_STRING {
            Length: length,
            MaximumLength: length,
            Buffer: base.wrapping_add(offset).cast(),
        };
        // SAFETY: 緩衝區大小與對齊都足夠。
        unsafe { buf.as_mut_ptr().cast::<UNICODE_STRING>().write(header) };
        buf
    }

    #[test]
    fn unicode_string_must_stay_inside_the_buffer() {
        let ok = unicode_string_in(&unicode_buffer("測試 a", 8, 16)).unwrap();
        assert_eq!(String::from_utf16(&ok).unwrap(), "測試 a");
        assert!(unicode_string_in(&unicode_buffer("", 0, 0))
            .unwrap()
            .is_empty());
        assert!(unicode_string_in(&unicode_buffer("a", 50, 16)).is_none()); // 超出結尾
        assert!(unicode_string_in(&unicode_buffer("a", 2, 4096)).is_none()); // 指到外面
        assert!(unicode_string_in(&unicode_buffer("a", 3, 16)).is_none()); // 不是整數個字元
        assert!(unicode_string_in(&unicode_buffer("a", 2, 17)).is_none()); // 沒有對齊
        assert!(unicode_string_in(&[0]).is_none()); // 放不下標頭
    }

    /// 與獨立來源比對：已提升的行程具有「高」或「系統」完整性層級（whoami 以 SID 列出，不受語系影響）。
    /// 測試在一般權限（本機）與系統管理員（CI）下都要成立。
    #[test]
    fn elevation_matches_the_integrity_level() {
        let whoami = super::super::windows_dir().join(r"System32\whoami.exe");
        let out = super::super::command(whoami)
            .args(["/groups", "/fo", "csv", "/nh"])
            .output()
            .unwrap();
        assert!(out.status.success());
        let groups = String::from_utf8_lossy(&out.stdout);
        let high = ["S-1-16-12288", "S-1-16-16384"]
            .iter()
            .any(|sid| groups.contains(sid));
        assert_eq!(current_process_is_elevated().unwrap(), high);
    }

    /// 查詢失敗必須回傳錯誤，不可默默當成「未提升」或「已提升」。
    #[test]
    fn elevation_query_reports_failures() {
        // 不是行程的代碼：開不出權杖
        let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        assert!(open_process_token(file.as_handle(), TOKEN_QUERY).is_err());
        // 不是權杖的代碼：查不到提升狀態
        let not_a_token = OwnedHandle::from(file);
        assert!(token_is_elevated(&not_a_token).is_err());
        assert!(token_elevation_type(&not_a_token).is_err());
    }
}
