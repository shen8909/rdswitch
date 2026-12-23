//! 確認已開啟的檔案或資料夾「只有系統管理員可寫入」（擁有者與 DACL）。
//!
//! 判斷規則是純函式（`check`），與讀取 Win32 安全性描述元的部分（`read`）分開。
//! 採允許清單：不認得的 ACE 種類、唯讀以外的權限一律拒絕。

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::AsRawHandle;
use std::ptr::null_mut;

/// 可以擁有或寫入的主體：Administrators、SYSTEM、TrustedInstaller。
const TRUSTED_SIDS: [&str; 3] = [
    "S-1-5-32-544",
    "S-1-5-18",
    "S-1-5-80-956008885-3418522649-1831038044-1853292631-2271478464",
];

/// 其他主體最多只能有的權限：讀取、執行、讀取屬性與安全性描述元、同步。
const READ_ONLY_MASK: u32 = 0x0000_0001 // FILE_READ_DATA / FILE_LIST_DIRECTORY
    | 0x0000_0008 // FILE_READ_EA
    | 0x0000_0020 // FILE_EXECUTE / FILE_TRAVERSE
    | 0x0000_0080 // FILE_READ_ATTRIBUTES
    | 0x0002_0000 // READ_CONTROL
    | 0x0010_0000 // SYNCHRONIZE
    | 0x2000_0000 // GENERIC_EXECUTE
    | 0x8000_0000; // GENERIC_READ

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AceKind {
    Allow,
    Deny,
    /// 條件式、物件等其他種類：不解讀。
    Other,
}

#[derive(Debug, Clone)]
struct Ace {
    kind: AceKind,
    /// 只供子物件繼承，不套用在這個物件本身（子物件建立後會另外檢查）。
    inherit_only: bool,
    mask: u32,
    sid: String,
}

#[derive(Debug, Clone)]
struct Security {
    owner: String,
    /// `None` 代表沒有 DACL，等於所有人都有完整權限。
    dacl: Option<Vec<Ace>>,
}

fn trusted(sid: &str) -> bool {
    TRUSTED_SIDS.contains(&sid)
}

/// 擁有者可以改寫 DACL，所以擁有者也必須是受信任的主體。
fn check(s: &Security) -> Result<(), String> {
    if !trusted(&s.owner) {
        return Err(format!("owned by {}", s.owner));
    }
    let aces = s.dacl.as_ref().ok_or("no access control list")?;
    for ace in aces {
        match ace.kind {
            AceKind::Other => return Err("unsupported access control entry".into()),
            AceKind::Allow
                if !ace.inherit_only && !trusted(&ace.sid) && ace.mask & !READ_ONLY_MASK != 0 =>
            {
                return Err(format!("writable by {} ({:#010x})", ace.sid, ace.mask));
            }
            AceKind::Allow | AceKind::Deny => {}
        }
    }
    Ok(())
}

/// 擁有者與所有可寫入者都必須是系統管理員層級，否則回傳 PermissionDenied。
/// 查詢的是已開啟的 handle（需要 READ_CONTROL），不會受路徑被替換影響。
pub fn verify_admin_only(file: &File) -> io::Result<()> {
    check(&read(file)?).map_err(|reason| {
        io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("not restricted to administrators: {reason}"),
        )
    })
}

const SE_FILE_OBJECT: i32 = 1;
const OWNER_SECURITY_INFORMATION: u32 = 0x1;
const DACL_SECURITY_INFORMATION: u32 = 0x4;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const INHERIT_ONLY_ACE: u8 = 0x8;
/// SID 字串的長度上限（規格上最長約 184 字元）。
const MAX_SID_CHARS: usize = 256;

/// Win32 的 ACL 標頭。
#[repr(C)]
struct Acl {
    revision: u8,
    sbz1: u8,
    size: u16,
    ace_count: u16,
    sbz2: u16,
}

/// ACCESS_ALLOWED_ACE 與 ACCESS_DENIED_ACE 的共同配置；SID 從 `sid_start` 開始。
#[repr(C)]
struct AccessAce {
    kind: u8,
    flags: u8,
    size: u16,
    mask: u32,
    sid_start: u32,
}

#[link(name = "advapi32")]
extern "system" {
    fn GetSecurityInfo(
        handle: *mut c_void,
        object_type: i32,
        info: u32,
        owner: *mut *mut c_void,
        group: *mut *mut c_void,
        dacl: *mut *mut Acl,
        sacl: *mut *mut Acl,
        descriptor: *mut *mut c_void,
    ) -> u32;
    fn GetAce(acl: *const Acl, index: u32, ace: *mut *mut c_void) -> i32;
    fn ConvertSidToStringSidW(sid: *mut c_void, text: *mut *mut u16) -> i32;
}

#[link(name = "kernel32")]
extern "system" {
    fn LocalFree(mem: *mut c_void) -> *mut c_void;
}

/// 由系統以 LocalAlloc 配置的記憶體；丟棄時釋放。
struct Local(*mut c_void);

impl Drop for Local {
    fn drop(&mut self) {
        // SAFETY: 指標來自要求呼叫端以 LocalFree 釋放的 API（或為 null，LocalFree 接受），只釋放一次。
        unsafe { LocalFree(self.0) };
    }
}

fn invalid(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

fn read(file: &File) -> io::Result<Security> {
    let mut owner = null_mut();
    let mut dacl: *mut Acl = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: handle 屬於仍在借用中的 File；輸出指標都有效，不需要的項目傳 null（文件允許）。
    let code = unsafe {
        GetSecurityInfo(
            file.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            &mut dacl,
            null_mut(),
            &mut descriptor,
        )
    };
    // owner 與 dacl 都指向 descriptor 內部，必須在它釋放之前讀完
    let _descriptor = Local(descriptor);
    if code != 0 {
        return Err(io::Error::from_raw_os_error(code.cast_signed()));
    }
    if owner.is_null() {
        return Err(invalid("no owner"));
    }
    // SAFETY: 呼叫成功時 owner 指向 descriptor 內的有效 SID。
    let owner = unsafe { sid_string(owner) }?;
    let dacl = if dacl.is_null() {
        None
    } else {
        // SAFETY: 呼叫成功時非 null 的 dacl 指向 descriptor 內的有效 ACL。
        Some(unsafe { read_aces(dacl) }?)
    };
    Ok(Security { owner, dacl })
}

/// # Safety
/// `acl` 必須指向有效的 ACL，且在呼叫期間保持有效。
unsafe fn read_aces(acl: *const Acl) -> io::Result<Vec<Ace>> {
    // SAFETY: 由呼叫端保證 acl 有效。
    let count = unsafe { (*acl).ace_count };
    (0..u32::from(count))
        .map(|index| {
            let mut raw = null_mut();
            // SAFETY: acl 有效，index 小於 ACE 數量；raw 是有效的輸出指標。
            if unsafe { GetAce(acl, index, &mut raw) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let ace = raw.cast::<AccessAce>();
            // SAFETY: GetAce 成功時 raw 指向 ACE；所有種類都以 kind、flags 開頭。
            let (kind, flags) = unsafe { ((*ace).kind, (*ace).flags) };
            let kind = match kind {
                ACCESS_ALLOWED_ACE_TYPE => AceKind::Allow,
                ACCESS_DENIED_ACE_TYPE => AceKind::Deny,
                _ => AceKind::Other,
            };
            // 其他種類的欄位配置不同，不讀取遮罩與 SID
            let (mask, sid) = if kind == AceKind::Other {
                (0, String::new())
            } else {
                // SAFETY: 這兩種 ACE 的配置就是 AccessAce，SID 緊接在遮罩之後，由系統保證有效。
                unsafe {
                    let sid = std::ptr::addr_of_mut!((*ace).sid_start);
                    ((*ace).mask, sid_string(sid.cast())?)
                }
            };
            Ok(Ace {
                kind,
                inherit_only: flags & INHERIT_ONLY_ACE != 0,
                mask,
                sid,
            })
        })
        .collect()
}

/// # Safety
/// `sid` 必須指向有效的 SID，且在呼叫期間保持有效。
unsafe fn sid_string(sid: *mut c_void) -> io::Result<String> {
    let mut text: *mut u16 = null_mut();
    // SAFETY: 由呼叫端保證 sid 有效；text 是有效的輸出指標。
    if unsafe { ConvertSidToStringSidW(sid, &mut text) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let _text = Local(text.cast());
    // SAFETY: 成功時 text 是以 NUL 結尾的寬字串；找到 NUL 就停止，且以上限避免越界。
    let len = (0..MAX_SID_CHARS)
        .find(|&i| unsafe { *text.add(i) } == 0)
        .ok_or_else(|| invalid("SID too long"))?;
    // SAFETY: 前 len 個字元剛才都讀過，記憶體在 _text 釋放前有效。
    String::from_utf16(unsafe { std::slice::from_raw_parts(text, len) })
        .map_err(|_| invalid("SID is not valid text"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};

    const ADMINS: &str = "S-1-5-32-544";
    const USERS: &str = "S-1-5-32-545";
    const PERSON: &str = "S-1-5-21-1-2-3-1001";
    const READ_EXECUTE: u32 = 0x0012_00a9;
    const FULL: u32 = 0x001f_01ff;

    fn allow(sid: &str, mask: u32) -> Ace {
        Ace {
            kind: AceKind::Allow,
            inherit_only: false,
            mask,
            sid: sid.into(),
        }
    }

    fn admin_owned(aces: Vec<Ace>) -> Security {
        Security {
            owner: ADMINS.into(),
            dacl: Some(aces),
        }
    }

    #[test]
    fn admin_only_objects_are_accepted() {
        for owner in TRUSTED_SIDS {
            let s = Security {
                owner: owner.into(),
                dacl: Some(vec![
                    allow("S-1-5-18", FULL),
                    allow(ADMINS, FULL),
                    allow(USERS, READ_EXECUTE),
                ]),
            };
            assert_eq!(check(&s), Ok(()));
        }
    }

    #[test]
    fn a_user_owner_is_rejected_even_without_write_access() {
        let s = Security {
            owner: PERSON.into(),
            dacl: Some(vec![allow(ADMINS, FULL)]),
        };
        assert!(check(&s).unwrap_err().contains(PERSON));
    }

    #[test]
    fn a_missing_dacl_is_rejected() {
        let s = Security {
            owner: ADMINS.into(),
            dacl: None,
        };
        assert!(check(&s).is_err());
    }

    #[test]
    fn every_right_beyond_reading_is_rejected_for_other_principals() {
        for bit in (0..32).map(|n| 1u32 << n) {
            let s = admin_owned(vec![allow(ADMINS, FULL), allow(USERS, READ_EXECUTE | bit)]);
            assert_eq!(check(&s).is_ok(), bit & READ_ONLY_MASK != 0, "{bit:#010x}");
        }
        // 寫入、附加、刪除子項、刪除、改 DACL、改擁有者、GENERIC_WRITE、GENERIC_ALL
        for bit in [
            0x2,
            0x4,
            0x40,
            0x1_0000,
            0x4_0000,
            0x8_0000,
            0x4000_0000,
            0x1000_0000,
        ] {
            assert_eq!(bit & READ_ONLY_MASK, 0, "{bit:#010x}");
        }
    }

    #[test]
    fn unknown_entries_are_rejected_and_inherit_only_or_deny_entries_are_not() {
        let mut other = allow(ADMINS, 0);
        other.kind = AceKind::Other;
        assert!(check(&admin_owned(vec![other])).is_err());

        let mut inherit_only = allow("S-1-3-0", FULL); // CREATOR OWNER
        inherit_only.inherit_only = true;
        let mut deny = allow(USERS, FULL);
        deny.kind = AceKind::Deny;
        assert_eq!(check(&admin_owned(vec![inherit_only, deny])), Ok(()));
    }

    fn open(p: &Path) -> File {
        std::fs::OpenOptions::new()
            .read(true)
            .custom_flags(0x0200_0000) // FILE_FLAG_BACKUP_SEMANTICS（開啟資料夾）
            .open(p)
            .unwrap()
    }

    fn env_dir(key: &str) -> PathBuf {
        PathBuf::from(std::env::var_os(key).unwrap())
    }

    /// 以真實的系統位置驗證 FFI 的結構配置與判斷。
    #[test]
    fn real_system_locations_are_admin_only() {
        let windows = env_dir("SystemRoot");
        for p in [
            env_dir("ProgramFiles"),
            windows.join("System32"),
            windows.join("System32").join("hostname.exe"),
        ] {
            verify_admin_only(&open(&p)).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
        }
    }

    /// ProgramData 由系統擁有，但一般使用者可以在裡面建立檔案：靠 DACL 才能發現。
    #[test]
    fn real_user_writable_locations_are_refused() {
        let program_data = open(&env_dir("ProgramData"));
        assert!(trusted(&read(&program_data).unwrap().owner));
        for f in [program_data, open(&std::env::temp_dir())] {
            let e = verify_admin_only(&f).unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::PermissionDenied);
        }
    }
}
