//! 只有系統管理員與 SYSTEM 能開啟的檔案與資料夾。
//!
//! 建立時就帶上安全性描述元，不先建立再改權限，中間沒有一般使用者能開啟的空窗。

use super::securefs::{self, Sharing};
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
    CreateDirectoryW, CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_ALWAYS,
};

/// 擁有者是 Administrators；不繼承資料夾的權限，只有 SYSTEM 與 Administrators 可存取。
/// 擁有者要明確指定：由使用者帳號擁有的話，同一帳號未提升的行程也能改寫權限。
const ADMIN_PRIVATE: &str = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)";

/// 資料夾用：同上，另外讓裡面的項目沿用。
const ADMIN_PRIVATE_DIR: &str = "O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)";

/// 開啟資料夾（不存在就建立，上層必須存在），並確認一般使用者連讀取都不行；既有資料夾的權限
/// 不符，或 `path` 經過連結而落在別處就失敗。`path` 必須是長檔名形式。
/// 持有期間資料夾與它的上層都無法改名或刪除。
pub fn prepare_dir(path: &Path) -> io::Result<File> {
    create_dir(path)?;
    let dir = securefs::open_in_place(path, Sharing::ReadWrite)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::PermissionDenied, "redirected elsewhere"))?;
    if !dir.metadata()?.is_dir() {
        return Err(io::ErrorKind::NotADirectory.into());
    }
    winacl::verify_admin_private(&dir)?;
    Ok(dir)
}

/// 建立只有 SYSTEM 與 Administrators 能存取的資料夾，上層必須存在。已存在時不更動也不檢查，
/// 使用之前必須由呼叫端確認權限。
pub fn create_dir(path: &Path) -> io::Result<()> {
    create_dir_with(path, ADMIN_PRIVATE_DIR)
}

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

/// 以 NUL 結尾的寬字串。
fn wide(path: &Path) -> io::Result<Vec<u16>> {
    let mut name: Vec<u16> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "NUL in path"));
    }
    name.push(0);
    Ok(name)
}

/// 回傳值指向 `descriptor`，不可比它活得久。
fn attributes(descriptor: &Descriptor) -> io::Result<SECURITY_ATTRIBUTES> {
    Ok(SECURITY_ATTRIBUTES {
        nLength: u32::try_from(size_of::<SECURITY_ATTRIBUTES>()).map_err(io::Error::other)?,
        lpSecurityDescriptor: descriptor.0,
        bInheritHandle: 0,
    })
}

/// 建立資料夾並套用 `sddl`；已存在時不更動它，由呼叫端檢查。
fn create_dir_with(path: &Path, sddl: &str) -> io::Result<()> {
    let name = wide(path)?;
    let descriptor = Descriptor::parse(sddl)?;
    let attributes = attributes(&descriptor)?;
    // SAFETY: name 是以 NUL 結尾的寬字串；attributes 與它指向的描述元在呼叫期間有效。
    if unsafe { CreateDirectoryW(name.as_ptr(), &attributes) } != 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    if e.kind() == io::ErrorKind::AlreadyExists {
        Ok(())
    } else {
        Err(e)
    }
}

/// `sddl` 只在建立新檔案時套用。
fn open_with(path: &Path, sddl: &str) -> io::Result<File> {
    let name = wide(path)?;
    let descriptor = Descriptor::parse(sddl)?;
    let attributes = attributes(&descriptor)?;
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
    fn access_only(sddl: &str) -> &str {
        sddl.strip_prefix("O:BA").unwrap()
    }

    /// 一般使用者若能開啟資料夾，就能以不共用的方式佔住它，讓所有人的操作都被拒絕。
    #[test]
    fn standard_users_cannot_open_the_directory() {
        let d = tempfile::tempdir().unwrap();
        let path = securefs::long_path(d.path()).unwrap().join("private-dir");
        if elevation().allows_admin_operations() {
            drop(prepare_dir(&path).unwrap());
            let _dir = prepare_dir(&path).unwrap();
            open_or_create(&path.join("a.lock")).unwrap();
        } else {
            create_dir_with(&path, access_only(ADMIN_PRIVATE_DIR)).unwrap();
            let refused = std::fs::read_dir(&path).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
            assert!(prepare_dir(&path).is_err());
        }
    }

    /// 別人事先放好、權限較寬的資料夾不可使用。
    #[test]
    fn an_existing_directory_with_wider_access_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let path = securefs::long_path(d.path()).unwrap().join("wide");
        std::fs::create_dir(&path).unwrap();
        let refused = prepare_dir(&path).unwrap_err();
        assert_eq!(refused.kind(), io::ErrorKind::PermissionDenied);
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
            let creator = open_with(&path, access_only(ADMIN_PRIVATE)).unwrap();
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

    /// 安裝程式也可能是第一個建立它們的；權限不同的話，本程式之後會拒絕使用。
    #[test]
    fn the_installer_creates_the_lock_with_the_same_access() {
        let script = include_str!("../../windows/operation-lock.nsh");
        for (name, sddl) in [("DIR", ADMIN_PRIVATE_DIR), ("FILE", ADMIN_PRIVATE)] {
            let define = format!(r#"!define RDSWITCH_LOCK_{name}_SDDL "{sddl}""#);
            assert!(script.contains(&define), "{define}");
        }
    }

    #[test]
    fn an_invalid_descriptor_is_an_error() {
        assert!(Descriptor::parse("not sddl").is_err());
        for sddl in [ADMIN_PRIVATE, ADMIN_PRIVATE_DIR] {
            assert!(Descriptor::parse(sddl).is_ok());
        }
    }
}
