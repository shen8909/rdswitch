//! 讓目前的執行緒以桌面使用者的一般權限做一小段工作，用於位置由使用者決定的檔案。
//!
//! 使用者可以把自己的資料夾指向任何地方（改寫登錄、在上層放 junction 與物件管理員的符號連結），
//! 檢查路徑擋不住檢查之後的更改。改用他自己的權限存取，無論指向哪裡，能做的都不會超過他原本就能做的。
//!
//! 權杖的來源與 `winlaunch` 相同（檔案總管），但只接受一般權限：沒有桌面、桌面握有管理員權限、
//! 停用 UAC 而沒有權限分離，或無法確認時都是錯誤，工作不會執行，也不會改以本程式的管理員權限進行。
//! 不啟動降權的子行程，是因為本程式的 manifest 要求系統管理員，一般權杖無法啟動它。

use super::winlaunch::{self, LaunchError};
use super::winproc;
use std::io;
use std::marker::PhantomData;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::null;
use windows_sys::Win32::Security::{RevertToSelf, SecurityImpersonation};
use windows_sys::Win32::System::Threading::SetThreadToken;

/// 已確認是一般權限的桌面使用者。
pub struct DesktopUser {
    token: OwnedHandle,
}

impl DesktopUser {
    pub fn current() -> Result<Self, LaunchError> {
        let token = winlaunch::desktop_shell()?.duplicate_impersonation_token()?;
        // 檢查的就是接下來要使用的這一個權杖，檢查之後不可能被換掉
        if winlaunch::has_normal_rights(&token)? {
            Ok(Self { token })
        } else {
            Err(LaunchError::DesktopElevated)
        }
    }

    pub fn token(&self) -> &OwnedHandle {
        &self.token
    }

    /// 以這個使用者的權限執行 `work`；無法切換時回傳錯誤，`work` 不會執行。
    ///
    /// `work` 只能存取檔案：此時載入 DLL 會以使用者的磁碟機代號尋找，可能載入他提供的檔案。
    /// 寫日誌、把錯誤轉成文字等工作要留到返回之後。
    pub fn run<T>(&self, work: impl FnOnce() -> T) -> io::Result<T> {
        let _active = Impersonation::start(&self.token)?;
        Ok(work())
    }
}

/// 目前的執行緒正在模擬其他使用者；離開作用域時恢復。只對這一個執行緒有效，不可移到別的執行緒。
struct Impersonation(PhantomData<*const ()>);

impl Impersonation {
    fn start(token: &OwnedHandle) -> io::Result<Self> {
        // SAFETY: null 代表目前的執行緒；token 是有效、具有 TOKEN_IMPERSONATE 的模擬權杖。
        if unsafe { SetThreadToken(null(), token.as_raw_handle()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let active = Self(PhantomData);
        // 不允許模擬時系統可能仍回報成功，只把等級降為「僅供識別」；確認真的換了權限才繼續
        let level = winproc::token_impersonation_level(&winproc::current_thread_token()?)?;
        if level != SecurityImpersonation {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "impersonation is not allowed",
            ));
        }
        Ok(active)
    }
}

impl Drop for Impersonation {
    fn drop(&mut self) {
        // SAFETY: 沒有參數；結束目前執行緒的模擬。
        if unsafe { RevertToSelf() } == 0 {
            // 文件要求此時結束行程：之後的工作會以錯誤的權限執行
            std::process::abort();
        }
    }
}

/// 測試用的較低權限。
#[cfg(test)]
pub mod test_support {
    use super::*;
    use std::os::windows::io::FromRawHandle;
    use std::ptr::null_mut;
    use windows_sys::Win32::Security::{
        CreateWellKnownSid, DuplicateTokenEx, SetTokenInformation, TokenImpersonation,
        TokenIntegrityLevel, WinLowLabelSid, SECURITY_IMPERSONATION_LEVEL, SECURITY_MAX_SID_SIZE,
        SID_AND_ATTRIBUTES, TOKEN_ADJUST_DEFAULT, TOKEN_DUPLICATE, TOKEN_IMPERSONATE,
        TOKEN_MANDATORY_LABEL, TOKEN_QUERY,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};

    const SE_GROUP_INTEGRITY: u32 = 0x20;

    /// 測試行程自己的帳號，但完整性等級是「低」：讀得到、但不能更改一般的檔案。
    /// 測試以管理員（CI）或一般權限（本機）執行時，都比行程本身的權限低。
    pub fn lowered() -> DesktopUser {
        let token = own_token(SecurityImpersonation);
        let mut sid = [0u32; SECURITY_MAX_SID_SIZE as usize / 4];
        let mut size = SECURITY_MAX_SID_SIZE;
        // SAFETY: sid 可寫入 size 個位元組並對齊；label 指向的 sid 在呼叫期間有效；
        // token 具有 TOKEN_ADJUST_DEFAULT。
        unsafe {
            let made = CreateWellKnownSid(
                WinLowLabelSid,
                null_mut(),
                sid.as_mut_ptr().cast(),
                &mut size,
            );
            assert_ne!(made, 0, "{}", io::Error::last_os_error());
            let label = TOKEN_MANDATORY_LABEL {
                Label: SID_AND_ATTRIBUTES {
                    Sid: sid.as_mut_ptr().cast(),
                    Attributes: SE_GROUP_INTEGRITY,
                },
            };
            let set = SetTokenInformation(
                token.as_raw_handle(),
                TokenIntegrityLevel,
                (&raw const label).cast(),
                size_of::<TOKEN_MANDATORY_LABEL>() as u32,
            );
            assert_ne!(set, 0, "{}", io::Error::last_os_error());
        }
        DesktopUser { token }
    }

    /// 測試行程自己的權杖，模擬等級由 `level` 決定。
    pub fn own_token(level: SECURITY_IMPERSONATION_LEVEL) -> OwnedHandle {
        const ACCESS: u32 = TOKEN_QUERY | TOKEN_IMPERSONATE | TOKEN_ADJUST_DEFAULT;
        let (mut source, mut token) = (null_mut(), null_mut());
        // SAFETY: 兩個輸出指標都指向可寫入的區域變數；成功後代碼各自只交給一個 OwnedHandle。
        unsafe {
            let opened = OpenProcessToken(
                GetCurrentProcess(),
                TOKEN_QUERY | TOKEN_DUPLICATE,
                &mut source,
            );
            assert_ne!(opened, 0, "{}", io::Error::last_os_error());
            let source = OwnedHandle::from_raw_handle(source);
            let copied = DuplicateTokenEx(
                source.as_raw_handle(),
                ACCESS,
                null(),
                level,
                TokenImpersonation,
                &mut token,
            );
            assert_ne!(copied, 0, "{}", io::Error::last_os_error());
            OwnedHandle::from_raw_handle(token)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{lowered, own_token};
    use super::*;
    use std::fs;
    use windows_sys::Win32::Security::SecurityIdentification;

    #[test]
    fn work_runs_with_the_lowered_rights_and_then_reverts() {
        let base = tempfile::tempdir().unwrap();
        let file = base.path().join("f");
        let denied = lowered().run(|| fs::write(&file, "x")).unwrap();
        assert_eq!(denied.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(winproc::current_thread_token().is_err());
        fs::write(&file, "x").unwrap();
    }

    #[test]
    fn rights_are_restored_after_a_panic() {
        let result = std::panic::catch_unwind(|| lowered().run(|| panic!("expected by the test")));
        assert!(result.is_err());
        assert!(winproc::current_thread_token().is_err());
    }

    /// 只能識別身分的權杖：系統回報切換成功，但不可當成已經降權。
    #[test]
    fn nothing_runs_when_impersonation_is_not_effective() {
        let user = DesktopUser {
            token: own_token(SecurityIdentification),
        };
        let error = user.run(|| panic!("must not run")).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert!(winproc::current_thread_token().is_err());
    }

    /// 取得的一定是一般權限；沒有較低的權限可用時（例如停用 UAC 的 CI）必須拒絕。
    #[test]
    fn only_a_desktop_with_normal_rights_is_accepted() {
        match DesktopUser::current() {
            Ok(user) => {
                let elevated = user
                    .run(winproc::current_thread_token)
                    .unwrap()
                    .and_then(|token| winproc::token_is_elevated(&token));
                assert!(!elevated.unwrap());
                eprintln!("桌面使用者：一般權限");
            }
            Err(e) => {
                assert!(
                    matches!(e, LaunchError::NoDesktop | LaunchError::DesktopElevated),
                    "{e:?}"
                );
                eprintln!("沒有較低的權限可用：{e:?}");
            }
        }
    }
}
