//! Windows 行程與權杖的查詢。只包裝系統呼叫，不含「RustDesk 該怎麼處理」的規則。

use std::io;
use std::os::windows::io::{AsRawHandle, BorrowedHandle, FromRawHandle, OwnedHandle};
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ACCESS_MASK, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

/// 本行程的權杖是否已提升（TokenElevation）。直接問核心，不依賴任何系統服務是否啟動。
pub fn current_process_is_elevated() -> io::Result<bool> {
    // SAFETY: GetCurrentProcess 回傳永遠有效的虛擬代碼，不需要關閉。
    let me = unsafe { BorrowedHandle::borrow_raw(GetCurrentProcess()) };
    token_is_elevated(&open_process_token(me, TOKEN_QUERY)?)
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

fn token_is_elevated(token: &OwnedHandle) -> io::Result<bool> {
    const SIZE: u32 = size_of::<TOKEN_ELEVATION>() as u32;
    let mut info = TOKEN_ELEVATION::default();
    let mut returned = 0u32;
    // SAFETY: info 是可寫入的 TOKEN_ELEVATION，長度與傳入的 SIZE 一致。
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenElevation,
            (&raw mut info).cast(),
            SIZE,
            &mut returned,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if returned != SIZE {
        return Err(io::Error::other("unexpected TokenElevation size"));
    }
    Ok(info.TokenIsElevated != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::io::AsHandle;

    /// 與獨立來源比對：已提升的行程具有「高」或「系統」完整性層級（whoami 以 SID 列出，不受語系影響）。
    /// 測試在一般權限（本機）與系統管理員（CI）下都要成立。
    #[test]
    fn elevation_matches_the_integrity_level() {
        let whoami = super::super::windows_dir().join(r"System32\whoami.exe");
        let out = super::super::command(&whoami.to_string_lossy())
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
        assert!(token_is_elevated(&OwnedHandle::from(file)).is_err());
    }
}
