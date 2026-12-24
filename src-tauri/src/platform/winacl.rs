//! 確認已開啟的檔案或資料夾「非管理員最多只有指定的權限」（擁有者與 DACL）。
//!
//! 判斷規則是純函式（`check`），與讀取 Win32 安全性描述元的部分（`read`）分開。
//! 採允許清單：不認得的 ACE 種類、`OthersMay` 以外的權限一律拒絕。

use std::ffi::c_void;
use std::fmt;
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

const FILE_ADD_FILE: u32 = 0x0000_0002;
const FILE_ADD_SUBDIRECTORY: u32 = 0x0000_0004;
const FILE_WRITE_EA: u32 = 0x0000_0010;
const FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;
const DELETE: u32 = 0x0001_0000;

/// 受信任的主體以外，其他人在某個物件上最多可以有的權限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OthersMay(u32);

impl OthersMay {
    /// 完全沒有權限，連讀取也不行。
    pub const NOTHING: Self = Self(0);

    /// 只能讀取與執行。
    pub const READ: Self = Self(READ_ONLY_MASK);

    /// 只用於資料夾：另外可以新增檔案與子資料夾。無法改名、刪除或取代既有的項目
    /// （需要該項目的 DELETE 或這裡的 FILE_DELETE_CHILD），也無法改名這個資料夾本身。
    pub const ADD_ENTRIES: Self = Self(Self::READ.0 | FILE_ADD_FILE | FILE_ADD_SUBDIRECTORY);

    /// 只用於磁碟根目錄：Windows 格式化資料磁碟時，預設讓 Authenticated Users 有「修改」權限。
    /// 根目錄本身不能改名或刪除，所以 DELETE 與屬性寫入在這裡影響不到底下既有的項目；
    /// 刪除子項（FILE_DELETE_CHILD）、改寫 DACL 或擁有者仍然不允許。
    pub const VOLUME_ROOT: Self =
        Self(Self::ADD_ENTRIES.0 | DELETE | FILE_WRITE_EA | FILE_WRITE_ATTRIBUTES);

    fn permits(self, mask: u32) -> bool {
        mask & !self.0 == 0
    }
}

/// 不符合要求的原因。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Violation {
    /// 擁有者不是受信任的主體（擁有者可以改寫 DACL）。
    Owner(String),
    /// 沒有 DACL，等於所有人都有完整權限。
    NoAcl,
    /// 不認得的 ACE 種類，無法判斷。
    UnknownEntry,
    /// 其他主體有超出允許範圍的權限。
    Writable { sid: String, mask: u32 },
}

impl fmt::Display for Violation {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Owner(sid) => write!(f, "owned by {sid}"),
            Self::NoAcl => f.write_str("no access control list"),
            Self::UnknownEntry => f.write_str("unsupported access control entry"),
            Self::Writable { sid, mask } => write!(f, "writable by {sid} ({mask:#010x})"),
        }
    }
}

#[derive(Debug)]
pub enum AclError {
    Violation(Violation),
    /// 查詢失敗，無法判斷。
    Query(io::Error),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AceKind {
    /// 包含條件式：不判斷條件，當成一律成立。這是它最多能給的權限，不會低估。
    /// 正常的安裝也會有：與 Microsoft Store 應用程式共用的檔案，會帶有只給那個應用程式讀取的條件式項目。
    Allow,
    /// 包含條件式；不論條件是否成立都不會增加權限。
    Deny,
    /// 物件等其他種類：不解讀。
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
fn check(s: &Security, others: OthersMay) -> Result<(), Violation> {
    if !trusted(&s.owner) {
        return Err(Violation::Owner(s.owner.clone()));
    }
    for ace in s.dacl.as_ref().ok_or(Violation::NoAcl)? {
        match ace.kind {
            AceKind::Other => return Err(Violation::UnknownEntry),
            AceKind::Allow
                if !ace.inherit_only && !trusted(&ace.sid) && !others.permits(ace.mask) =>
            {
                return Err(Violation::Writable {
                    sid: ace.sid.clone(),
                    mask: ace.mask,
                });
            }
            AceKind::Allow | AceKind::Deny => {}
        }
    }
    Ok(())
}

/// 擁有者必須是系統管理員層級，其他主體的權限不得超過 `others`。
/// 查詢的是已開啟的 handle（需要 READ_CONTROL），不會受路徑被替換影響。
pub fn verify(file: &File, others: OthersMay) -> Result<(), AclError> {
    check(&read(file).map_err(AclError::Query)?, others).map_err(AclError::Violation)
}

/// 擁有者與所有可寫入者都必須是系統管理員層級，否則回傳 PermissionDenied。
pub fn verify_admin_only(file: &File) -> io::Result<()> {
    verify_restricted(file, OthersMay::READ)
}

/// 同 `verify_admin_only`，其他主體連讀取也不允許。
pub fn verify_admin_private(file: &File) -> io::Result<()> {
    verify_restricted(file, OthersMay::NOTHING)
}

fn verify_restricted(file: &File, others: OthersMay) -> io::Result<()> {
    verify(file, others).map_err(|e| match e {
        AclError::Query(e) => e,
        AclError::Violation(v) => io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!("not restricted to administrators: {v}"),
        ),
    })
}

const SE_FILE_OBJECT: i32 = 1;
const OWNER_SECURITY_INFORMATION: u32 = 0x1;
const DACL_SECURITY_INFORMATION: u32 = 0x4;
const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
const ACCESS_DENIED_ACE_TYPE: u8 = 1;
const ACCESS_ALLOWED_CALLBACK_ACE_TYPE: u8 = 9;
const ACCESS_DENIED_CALLBACK_ACE_TYPE: u8 = 10;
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

/// ACCESS_ALLOWED_ACE、ACCESS_DENIED_ACE 與兩者的條件式（CALLBACK）版本的共同配置；
/// SID 從 `sid_start` 開始，條件式的條件接在 SID 之後（不讀取）。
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
                ACCESS_ALLOWED_ACE_TYPE | ACCESS_ALLOWED_CALLBACK_ACE_TYPE => AceKind::Allow,
                ACCESS_DENIED_ACE_TYPE | ACCESS_DENIED_CALLBACK_ACE_TYPE => AceKind::Deny,
                _ => AceKind::Other,
            };
            // 其他種類的欄位配置不同，不讀取遮罩與 SID
            let (mask, sid) = if kind == AceKind::Other {
                (0, String::new())
            } else {
                // SAFETY: 這四種 ACE 的配置就是 AccessAce，SID 緊接在遮罩之後，由系統保證有效。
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
    /// 由嚴格到寬鬆。
    const ALL_LIMITS: [OthersMay; 3] = [
        OthersMay::READ,
        OthersMay::ADD_ENTRIES,
        OthersMay::VOLUME_ROOT,
    ];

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
            assert_eq!(check(&s, OthersMay::READ), Ok(()));
        }
    }

    #[test]
    fn a_user_owner_is_rejected_even_without_write_access() {
        let s = Security {
            owner: PERSON.into(),
            dacl: Some(vec![allow(ADMINS, FULL)]),
        };
        let violation = check(&s, OthersMay::READ).unwrap_err();
        assert_eq!(violation, Violation::Owner(PERSON.into()));
        assert!(violation.to_string().contains(PERSON));
    }

    #[test]
    fn a_missing_dacl_is_rejected() {
        let s = Security {
            owner: ADMINS.into(),
            dacl: None,
        };
        for others in ALL_LIMITS {
            assert_eq!(check(&s, others), Err(Violation::NoAcl));
        }
    }

    #[test]
    fn every_right_beyond_reading_is_rejected_for_other_principals() {
        for bit in (0..32).map(|n| 1u32 << n) {
            let s = admin_owned(vec![allow(ADMINS, FULL), allow(USERS, READ_EXECUTE | bit)]);
            assert_eq!(
                check(&s, OthersMay::READ).is_ok(),
                bit & READ_ONLY_MASK != 0,
                "{bit:#010x}"
            );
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
    fn private_objects_do_not_even_allow_reading() {
        let private = admin_owned(vec![allow(ADMINS, FULL), allow("S-1-5-18", FULL)]);
        assert_eq!(check(&private, OthersMay::NOTHING), Ok(()));
        for bit in (0..32).map(|n| 1u32 << n) {
            let s = admin_owned(vec![allow(ADMINS, FULL), allow(USERS, bit)]);
            assert!(check(&s, OthersMay::NOTHING).is_err(), "{bit:#010x}");
        }
    }

    #[test]
    fn unknown_entries_are_rejected_and_inherit_only_or_deny_entries_are_not() {
        let mut other = allow(ADMINS, 0);
        other.kind = AceKind::Other;
        for others in ALL_LIMITS {
            let result = check(&admin_owned(vec![other.clone()]), others);
            assert_eq!(result, Err(Violation::UnknownEntry));
        }

        let mut inherit_only = allow("S-1-3-0", FULL); // CREATOR OWNER
        inherit_only.inherit_only = true;
        let mut deny = allow(USERS, FULL);
        deny.kind = AceKind::Deny;
        assert_eq!(
            check(&admin_owned(vec![inherit_only, deny]), OthersMay::READ),
            Ok(())
        );
    }

    /// 能改名、刪除或取代既有項目，或能改寫權限的，在任何位置都不允許。
    #[test]
    fn rights_that_allow_replacing_entries_are_never_permitted() {
        const DELETE_CHILD: u32 = 0x40;
        const WRITE_DAC: u32 = 0x4_0000;
        const WRITE_OWNER: u32 = 0x8_0000;
        const GENERIC_ALL: u32 = 0x1000_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        for bit in [
            DELETE_CHILD,
            WRITE_DAC,
            WRITE_OWNER,
            GENERIC_ALL,
            GENERIC_WRITE,
            FULL,
        ] {
            for others in ALL_LIMITS {
                let s = admin_owned(vec![allow(USERS, READ_EXECUTE | bit)]);
                assert!(check(&s, others).is_err(), "{others:?} {bit:#010x}");
            }
        }
    }

    /// 取自真實電腦的預設權限：C: 的根目錄可新增資料夾，資料磁碟的根目錄可「修改」。
    /// 只在相符的位置接受；同樣的權限出現在一般資料夾就代表它可以被改名或刪除。
    #[test]
    fn default_volume_roots_are_accepted_only_where_they_are_harmless() {
        const AUTHENTICATED_USERS: &str = "S-1-5-11";
        const MODIFY: u32 = 0x0013_01bf;
        let accepted = |mask| {
            let s = admin_owned(vec![allow(ADMINS, FULL), allow(AUTHENTICATED_USERS, mask)]);
            ALL_LIMITS.map(|others| check(&s, others).is_ok())
        };
        assert_eq!(accepted(FILE_ADD_SUBDIRECTORY), [false, true, true]);
        assert_eq!(accepted(MODIFY), [false, false, true]);
        assert_eq!(accepted(READ_EXECUTE), [true, true, true]);
        assert_eq!(accepted(READ_EXECUTE | DELETE), [false, false, true]);
    }

    #[link(name = "advapi32")]
    extern "system" {
        fn ConvertStringSecurityDescriptorToSecurityDescriptorW(
            text: *const u16,
            revision: u32,
            descriptor: *mut *mut c_void,
            size: *mut u32,
        ) -> i32;
        fn GetSecurityDescriptorDacl(
            descriptor: *mut c_void,
            present: *mut i32,
            dacl: *mut *mut Acl,
            defaulted: *mut i32,
        ) -> i32;
    }

    /// 由系統把 SDDL 轉成真正的 ACL，再以正式的程式讀出；不更改任何檔案。
    fn aces_from_sddl(sddl: &str) -> Vec<Ace> {
        let text: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
        let mut descriptor = null_mut();
        // SAFETY: text 以 NUL 結尾；descriptor 是有效的輸出指標，不需要長度時傳 null（文件允許）。
        let converted = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                1, // SDDL_REVISION_1
                &mut descriptor,
                null_mut(),
            )
        };
        assert_ne!(converted, 0, "{sddl}: {}", io::Error::last_os_error());
        let _descriptor = Local(descriptor); // 文件要求以 LocalFree 釋放
        let (mut present, mut defaulted) = (0, 0);
        let mut dacl: *mut Acl = null_mut();
        // SAFETY: descriptor 有效；三個輸出指標都有效。
        let read = unsafe {
            GetSecurityDescriptorDacl(descriptor, &mut present, &mut dacl, &mut defaulted)
        };
        assert!(read != 0 && present != 0 && !dacl.is_null(), "{sddl}");
        // SAFETY: dacl 指向 _descriptor 內的有效 ACL，在它釋放之前讀完。
        unsafe { read_aces(dacl) }.unwrap()
    }

    /// 條件不影響判斷：只能讀取的接受（取自 WebView2 正常安裝的 telclient.dll），能寫入的拒絕。
    #[test]
    fn conditional_entries_count_as_if_the_condition_were_met() {
        const CONDITION: &str = r#"(WIN://SYSAPPID Contains "Example_8wekyb3d8bbwe")"#;
        let verdict = |kind: &str, mask: u32| {
            let aces = aces_from_sddl(&format!("D:({kind};;{mask:#x};;;BU;{CONDITION})"));
            assert_eq!((aces[0].mask, aces[0].sid.as_str()), (mask, USERS));
            check(&admin_owned(aces), OthersMay::READ)
        };
        assert_eq!(verdict("XA", READ_EXECUTE), Ok(()));
        let sid = USERS.to_owned();
        assert_eq!(
            verdict("XA", FULL),
            Err(Violation::Writable { sid, mask: FULL })
        );
        assert_eq!(verdict("XD", FULL), Ok(()));
        // 物件種類的配置不同，仍然不解讀
        let object = "D:(OA;;CR;ab721a53-1e2f-11d0-9819-00aa0040529b;;BU)";
        let result = check(&admin_owned(aces_from_sddl(object)), OthersMay::READ);
        assert_eq!(result, Err(Violation::UnknownEntry));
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
