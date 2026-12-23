//! 只有系統管理員與 SYSTEM 能開啟的檔案。
//!
//! 建立檔案時就帶上安全性描述元，不先建立再改權限，中間沒有一般使用者能開啟的空窗。

use super::winacl;
use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::{
    LocalFree, GENERIC_READ, GENERIC_WRITE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
    FILE_SHARE_WRITE, OPEN_ALWAYS,
};

/// 擁有者是 Administrators；不繼承資料夾的權限，只有 SYSTEM 與 Administrators 可存取。
/// 擁有者要明確指定：由使用者帳號擁有的話，同一帳號未提升的行程也能改寫權限。
const ADMIN_PRIVATE: &str = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)";

/// 開啟檔案（不存在就建立）供讀寫，並確認一般使用者連讀取都不行；既有檔案的權限不符就失敗。
/// 不跟隨最後一段的 symlink。持有期間其他行程可以讀寫，但不能刪除或改名。
pub fn open_or_create(path: &Path) -> io::Result<File> {
    let file = open_with(path, ADMIN_PRIVATE)?;
    winacl::verify_admin_private(&file)?;
    Ok(file)
}

/// 由系統以 LocalAlloc 配置的安全性描述元；丟棄時釋放。
struct Descriptor(*mut c_void);

impl Descriptor {
    fn parse(sddl: &str) -> io::Result<Self> {
        let sddl: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
        let mut raw = null_mut();
        // SAFETY: sddl 是以 NUL 結尾的寬字串；raw 是有效的輸出指標；不需要長度時可傳 null。
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut raw,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(raw))
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: 指標由要求以 LocalFree 釋放的 API 配置，只釋放一次。
        unsafe { LocalFree(self.0) };
    }
}

/// `sddl` 只在建立新檔案時套用。
fn open_with(path: &Path, sddl: &str) -> io::Result<File> {
    let mut name: Vec<u16> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"));
    }
    name.push(0);
    let descriptor = Descriptor::parse(sddl)?;
    let attributes = SECURITY_ATTRIBUTES {
        nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).map_err(io::Error::other)?,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    };
    // SAFETY: name 是以 NUL 結尾的寬字串；attributes 與它指向的描述元在呼叫期間有效；範本檔可為 null。
    let handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            &attributes,
            OPEN_ALWAYS,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OPEN_REPARSE_POINT,
            null_mut(),
        )
    };
    if handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: CreateFileW 成功，handle 有效且尚未被擁有，之後由 OwnedHandle 關閉。
    Ok(File::from(unsafe { OwnedHandle::from_raw_handle(handle) }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::elevation;

    /// 未提升的行程不能把擁有者設成 Administrators，因此只驗證權限的部分。
    fn access_only() -> &'static str {
        ADMIN_PRIVATE.strip_prefix("O:BA").unwrap()
    }

    /// 測試以一般權限執行時，本身就是「一般使用者」：建立之後連讀取都會被拒絕。
    /// 以管理員執行時（CI）則走正式流程。
    #[test]
    fn standard_users_cannot_open_the_file() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("private.lock");
        if elevation().allows_admin_operations() {
            drop(open_or_create(&path).unwrap());
            open_or_create(&path).unwrap();
        } else {
            let creator = open_with(&path, access_only()).unwrap();
            let refused = File::open(&path).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
            drop(creator);
            assert!(open_or_create(&path).is_err());
        }
    }

    /// 既有檔案的權限較寬（例如沿用資料夾、一般使用者可讀取）時拒絕使用。
    #[test]
    fn an_existing_file_with_wider_access_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let path = d.path().join("inherited.lock");
        std::fs::write(&path, "").unwrap();
        let refused = open_or_create(&path).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
    }

    #[test]
    fn an_invalid_descriptor_is_an_error() {
        assert!(Descriptor::parse("not sddl").is_err());
        assert!(Descriptor::parse(ADMIN_PRIVATE).is_ok());
    }
}
