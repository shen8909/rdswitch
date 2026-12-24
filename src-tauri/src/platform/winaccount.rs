//! 查詢「登入這個工作階段的帳號」與「執行本程式的帳號」的 SID。只包裝系統呼叫，
//! 比對與後續處理的規則在 `crate::account`。
//!
//! 工作階段的帳號有兩個來源，都不需要額外的特權（`WTSQueryUserToken` 需要 SE_TCB_NAME，不使用）：
//! 1. `WTSQuerySessionInformationW` 的帳號名稱，再以 `LookupAccountNameW` 轉成 SID。
//!    這是系統記錄的登入者，不受桌面上執行的程式影響。
//! 2. 桌面 shell（檔案總管）的權杖。文件說明遠端桌面服務沒有執行時 WTS 查詢會失敗，
//!    網域帳號離線時也可能無法由名稱查到 SID，這時才使用，避免誤擋同一個帳號。
//!    已提升的 shell 除非是停用了 UAC，否則不能代表登入者，由 `crate::account` 排除。

use super::winlaunch::{self, LaunchError};
use super::{winproc, winreg};
use crate::account::{AccountSource, Desktop};
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::{fmt, io};
use windows_sys::Win32::Security::{
    GetTokenInformation, LookupAccountNameW, SidTypeUser, TokenElevationTypeDefault, TokenUser,
    SECURITY_MAX_SID_SIZE, TOKEN_USER,
};
use windows_sys::Win32::System::RemoteDesktop::{
    WTSDomainName, WTSFreeMemory, WTSQuerySessionInformationW, WTSUserName,
    WTS_CURRENT_SERVER_HANDLE, WTS_CURRENT_SESSION, WTS_INFO_CLASS,
};

/// 帳號的 SID（二進位格式）。同一個 SID 只有一種表示方式，逐位元組比較即可。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sid(Vec<u8>);

impl Sid {
    /// 由 `bytes` 開頭讀出一個 SID；版本不符或超出範圍時回傳 `None`。
    fn parse(bytes: &[u8]) -> Option<Self> {
        const REVISION: u8 = 1;
        const MAX_SUB_AUTHORITIES: u8 = 15;
        let (&revision, &count) = (bytes.first()?, bytes.get(1)?);
        if revision != REVISION || count > MAX_SUB_AUTHORITIES {
            return None;
        }
        // 版本與數量各 1 位元組、識別碼授權單位 6 位元組，之後每個子授權單位 4 位元組
        let length = 8 + 4 * usize::from(count);
        bytes.get(..length).map(|sid| Self(sid.to_vec()))
    }
}

/// 一般的文字格式，例如 `S-1-5-21-1-2-3-1001`；只有英數字與 `-`，可以當成資料夾名稱。
impl fmt::Display for Sid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `parse` 已確認長度：版本、數量、6 位元組的授權單位（大端序），之後每 4 位元組一個子授權單位
        let authority = self.0[2..8]
            .iter()
            .fold(0u64, |value, &byte| value << 8 | u64::from(byte));
        write!(f, "S-{}-{authority}", self.0[0])?;
        for part in self.0[8..].as_chunks().0 {
            write!(f, "-{}", u32::from_le_bytes(*part))?;
        }
        Ok(())
    }
}

/// 本行程所在的工作階段與桌面。
pub struct CurrentSession;

impl AccountSource for CurrentSession {
    type Id = Sid;

    fn process(&self) -> io::Result<Sid> {
        token_user(&winproc::current_process_token()?)
    }

    fn session(&self) -> io::Result<Sid> {
        user_sid(&session_account_name()?)
    }

    fn desktop(&self) -> io::Result<Desktop<Sid>> {
        let shell = winlaunch::desktop_shell().map_err(|e| match e {
            LaunchError::Os(e) => e,
            LaunchError::NoDesktop | LaunchError::DesktopElevated => {
                io::Error::new(io::ErrorKind::NotFound, "no desktop shell")
            }
        })?;
        let token = shell.token()?;
        Ok(Desktop {
            account: token_user(&token)?,
            elevated: winproc::token_is_elevated(&token)?,
            uac_disabled: uac_is_off(uac_setting())
                && winproc::token_elevation_type(&token)? == TokenElevationTypeDefault,
        })
    }
}

/// 系統的 UAC 開關（只有管理員能更改）。
fn uac_setting() -> io::Result<u32> {
    winreg::hklm_dword(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Policies\System",
        "EnableLUA",
    )
}

/// 只有明確設為 0 才是停用；沒有這個值或讀不到時視為啟用。
fn uac_is_off(setting: io::Result<u32>) -> bool {
    matches!(setting, Ok(0))
}

/// 登入這個工作階段的帳號（`DOMAIN\user`）；沒有人登入時是錯誤。只讀取本機的紀錄，不連線到網域。
pub fn session_account_name() -> io::Result<String> {
    let name = format!(
        r"{}\{}",
        session_text(WTSDomainName)?,
        session_text(WTSUserName)?
    );
    match crate::autostart::validate_account(&name) {
        Some(_) => Ok(name),
        None => Err(invalid("no valid account is signed in to this session")),
    }
}

/// `WTSQuerySessionInformationW` 配置的記憶體；丟棄時釋放。
struct WtsText(*mut u16);

impl Drop for WtsText {
    fn drop(&mut self) {
        // SAFETY: 指標來自 WTSQuerySessionInformationW，文件要求以 WTSFreeMemory 釋放，只釋放一次。
        unsafe { WTSFreeMemory(self.0.cast()) };
    }
}

/// 目前工作階段的文字資訊；`class` 必須是內容為字串的種類。
fn session_text(class: WTS_INFO_CLASS) -> io::Result<String> {
    let mut text: *mut u16 = null_mut();
    let mut bytes = 0u32;
    // SAFETY: 兩個輸出指標都指向可寫入的區域變數。
    let ok = unsafe {
        WTSQuerySessionInformationW(
            WTS_CURRENT_SERVER_HANDLE,
            WTS_CURRENT_SESSION,
            class,
            &mut text,
            &mut bytes,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if text.is_null() {
        return Err(invalid("no session information"));
    }
    let text = WtsText(text);
    // SAFETY: 成功時 text 指向 bytes 個位元組的 UTF-16 內容，在 text 丟棄前有效。
    let units = unsafe { std::slice::from_raw_parts(text.0, bytes as usize / 2) };
    let end = units
        .iter()
        .position(|&c| c == 0)
        .ok_or_else(|| invalid("session information is not terminated"))?;
    String::from_utf16(&units[..end]).map_err(|_| invalid("session information is not valid text"))
}

/// 由完整的帳號名稱（`DOMAIN\user`）查出 SID；群組、電腦等其他種類的同名主體視為錯誤。
/// 網域帳號可能要等網域控制站回應，離線時會等很久，只可在背景執行緒呼叫（見 `account::Lookup`）。
fn user_sid(account: &str) -> io::Result<Sid> {
    /// 網域名稱上限（DNS 名稱 255 字元加結尾 NUL）；內容用不到，但空間不足時呼叫會失敗。
    const MAX_DOMAIN: usize = 256;
    let name: Vec<u16> = account.encode_utf16().chain([0]).collect();
    let mut sid = [0u8; SECURITY_MAX_SID_SIZE as usize];
    let mut sid_size = SECURITY_MAX_SID_SIZE;
    let mut domain = [0u16; MAX_DOMAIN];
    let mut domain_size = MAX_DOMAIN as u32;
    let mut kind = 0;
    // SAFETY: name 以 NUL 結尾；兩個緩衝區都可寫入傳入的長度（SID 以位元組、網域以字元計）。
    let ok = unsafe {
        LookupAccountNameW(
            null(),
            name.as_ptr(),
            sid.as_mut_ptr().cast(),
            &mut sid_size,
            domain.as_mut_ptr(),
            &mut domain_size,
            &mut kind,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    if kind != SidTypeUser {
        return Err(invalid("the signed-in name is not a user account"));
    }
    Sid::parse(&sid).ok_or_else(|| invalid("malformed SID"))
}

/// 權杖所屬的帳號。
fn token_user(token: &OwnedHandle) -> io::Result<Sid> {
    // TOKEN_USER 後面緊接著 SID；用 u64 陣列確保對齊
    const WORDS: usize = (size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize).div_ceil(8);
    let mut buf = [0u64; WORDS];
    let mut returned = 0u32;
    // SAFETY: buf 可寫入傳入的位元組數，且對齊足以容納 TOKEN_USER。
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut returned,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: 大小與對齊都足夠；TOKEN_USER 只含指標與整數，任何位元組組合都有效。
    let user = unsafe { buf.as_ptr().cast::<TOKEN_USER>().read() };
    // SAFETY: 內容已初始化，長度就是整個陣列。
    let bytes = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), size_of_val(&buf)) };
    // 不直接讀取回傳的指標：換算成位移，確認 SID 完全位於緩衝區內
    (user.User.Sid as usize)
        .checked_sub(buf.as_ptr() as usize)
        .and_then(|offset| bytes.get(offset..))
        .and_then(Sid::parse)
        .ok_or_else(|| invalid("malformed token user information"))
}

fn invalid(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::account::{relation, Relation};

    /// S-1-5-21-1-2-3-1001
    fn person() -> Vec<u8> {
        let mut sid = vec![1, 5, 0, 0, 0, 0, 0, 5];
        for part in [21u32, 1, 2, 3, 1001] {
            sid.extend(part.to_le_bytes());
        }
        sid
    }

    #[test]
    fn sid_is_read_up_to_its_own_length() {
        let sid = person();
        let padded = [sid.clone(), vec![0xff; 40]].concat();
        assert_eq!(Sid::parse(&padded), Some(Sid(sid.clone())));
        let mut other = sid.clone();
        other[24] ^= 1; // 只有最後的帳號編號不同
        assert_ne!(Sid::parse(&other), Sid::parse(&sid));
    }

    #[test]
    fn sid_has_the_usual_text_form() {
        assert_eq!(Sid(person()).to_string(), "S-1-5-21-1-2-3-1001");
        let system = Sid::parse(&[1, 1, 0, 0, 0, 0, 0, 5, 18, 0, 0, 0]).unwrap();
        assert_eq!(system.to_string(), "S-1-5-18");
        let largest = Sid::parse(&[1, 1, 0, 0, 0, 0, 1, 0, 255, 255, 255, 255]).unwrap();
        assert_eq!(largest.to_string(), "S-1-256-4294967295");
    }

    #[test]
    fn malformed_sid_is_rejected() {
        let sid = person();
        let with = |index: usize, value: u8| {
            let mut s = [sid.clone(), vec![0; 64]].concat();
            s[index] = value;
            s
        };
        for bad in [
            vec![],
            vec![1],
            sid[..sid.len() - 1].to_vec(), // 不完整
            with(0, 0),                    // 尚未填寫的緩衝區
            with(0, 2),                    // 未知的版本
            with(1, 16),                   // 子授權單位過多
        ] {
            assert_eq!(Sid::parse(&bad), None, "{bad:?}");
        }
    }

    /// 與獨立來源比對：權杖的 SID 要與「以帳號名稱查到的」相同。
    #[test]
    fn process_sid_matches_the_account_name() {
        let own = CurrentSession.process().unwrap();
        let name = super::super::current_account().unwrap();
        assert_eq!(user_sid(&name).unwrap(), own);
    }

    #[test]
    fn unknown_names_and_groups_are_errors() {
        assert!(user_sid(r"no-such-domain.invalid\no-such-user").is_err());
        // Authenticated Users 是群組，不是使用者；用 SID 固定的名稱會隨語系不同，查不到也是錯誤
        assert!(user_sid(r"NT AUTHORITY\Authenticated Users").is_err());
    }

    /// 查詢失敗必須回報，不可得到某個預設的帳號。
    #[test]
    fn not_a_token_is_an_error() {
        let file = std::fs::File::open(std::env::current_exe().unwrap()).unwrap();
        assert!(token_user(&OwnedHandle::from(file)).is_err());
    }

    #[test]
    fn uac_counts_as_disabled_only_when_explicitly_turned_off() {
        assert!(uac_is_off(Ok(0)));
        assert!(!uac_is_off(Ok(1)));
        assert!(!uac_is_off(Err(io::ErrorKind::NotFound.into())));
        assert!(!uac_is_off(Err(io::ErrorKind::PermissionDenied.into())));
    }

    /// 在真實的工作階段執行：SID 比對的結果要與帳號名稱一致（同帳號不可誤判成不同）。
    /// 沒有人登入的工作階段（例如以服務執行的 CI）查不到，略過。
    #[test]
    fn real_session_agrees_with_the_account_names() {
        let own = super::super::current_account().unwrap();
        match (relation(&CurrentSession), session_account_name()) {
            (Relation::Same, Ok(name)) => assert!(name.eq_ignore_ascii_case(&own)),
            (Relation::Other, Ok(name)) => assert!(!name.eq_ignore_ascii_case(&own)),
            (r, name) => eprintln!("略過：{r:?} {:?}", name.map(|_| ())),
        }
    }

    /// 備援來源單獨使用時也要得到相同的結論；沒有桌面時略過。
    #[test]
    fn desktop_shell_agrees_with_the_session() {
        match (CurrentSession.session(), CurrentSession.desktop()) {
            (Ok(session), Ok(desktop)) => assert_eq!(session, desktop.account),
            (session, desktop) => eprintln!("略過：{:?} {:?}", session.err(), desktop.err()),
        }
    }
}
