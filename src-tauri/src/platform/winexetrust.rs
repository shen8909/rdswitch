//! 確認「要以系統管理員權限執行的檔案」只有系統管理員能更改。
//!
//! 本程式以系統管理員身分執行。它執行的檔案若能被一般權限的程式改寫或替換，
//! 就等於把系統管理員權限交給那個程式。依擁有者與 DACL 判斷，不看檔案放在哪個資料夾：
//! - 執行檔、它會從自己的資料夾載入的檔案（見 `is_loaded_by`），以及這些檔案所在的資料夾：
//!   非管理員只能讀取與執行。RustDesk 的主程式其實在 librustdesk.dll 與 data\app.so，
//!   而既有檔案可以有自己的權限，只檢查資料夾並不夠。
//! - 更上層的資料夾：非管理員可以新增項目，但不能改名、刪除或更改既有的項目。
//! - 磁碟根目錄：見 `OthersMay::VOLUME_ROOT`。
//!
//! 路徑上的資料夾可以是 junction 或 symlink（例如 Program Files 被移到其他磁碟），條件是非管理員
//! 無法改變它通往哪裡：
//! - 連結所在的每一層上層資料夾符合上面的規則，因此連結不能被改名、刪除或替換。
//! - 連結本身由系統管理員擁有，非管理員只能讀取，因此不能改指到別處。
//! - 連結的目標由它自己的磁碟根目錄開始，逐層做同樣完整的檢查；目標路徑上的連結也一樣。
//!
//! 目標不在本機磁碟、是掛載點或 subst 磁碟代號，或連結太多時仍然拒絕。
//! 執行檔與它會載入的檔案不可以是連結。通過之後要使用解析後的實際位置，見 `hold_path`。
//!
//! 避免「檢查後、執行前被替換」（TOCTOU）：由根目錄往下逐層開啟，檢查的是已開啟的 handle，
//! 而且持有到 `TrustedExe` 或 `TrustedFolder` 被丟棄為止。持有期間檢查過的項目都無法改名或刪除，
//! 檔案也無法寫入；若已經有別的程式以可寫入或可刪除的方式開著，一開始就會開啟失敗。
//!
//! 任何一步查詢失敗都視為不可信（fail closed）。

use super::securefs::{self, Opened};
use super::winacl::{self, AclError, OthersMay, Violation};
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

/// 執行檔會載入的檔案與資料夾的數量上限。官方版本約一百個；超過就無法在合理時間內逐一確認。
const MAX_LOADED: usize = 4_096;

/// 最多跟隨幾個資料夾連結。正常只有一個（例如 Program Files 被移到其他磁碟）；上限也避免循環。
const MAX_LINKS: usize = 8;

/// 檔案使用中時，每次重試之前等待的時間，合計 1.5 秒。
/// 剛安裝完或剛開機時，防毒軟體可能正在處理這些檔案。
const RETRY_DELAYS: [Duration; 4] = [
    Duration::from_millis(100),
    Duration::from_millis(200),
    Duration::from_millis(400),
    Duration::from_millis(800),
];

/// 使用中（見 `Untrusted::in_use`）才重試，每次都從頭完整檢查；其他結果直接採用。
/// 最後仍在使用中就視為無法確認。`wait` 由外部注入，測試不需要真的等待。
pub fn retry_while_in_use<T>(
    verify: &dyn Fn() -> Result<T, Untrusted>,
    wait: &dyn Fn(Duration),
) -> Result<T, Untrusted> {
    for delay in RETRY_DELAYS {
        match verify() {
            Err(problem) if problem.in_use() => wait(delay),
            result => return result,
        }
    }
    verify()
}

/// 不可信的位置與原因。
#[derive(Debug)]
pub struct Untrusted {
    /// 有問題的檔案或資料夾：執行檔、它會載入的檔案、某一層上層資料夾，或經過的連結本身。
    pub path: PathBuf,
    pub reason: Reason,
}

impl Untrusted {
    fn new(path: &Path, reason: Reason) -> Self {
        Self {
            path: path.to_path_buf(),
            reason,
        }
    }

    /// 是不是因為其他程式正在使用這個檔案才無法確認。這與權限無關，稍後可能就會恢復。
    pub fn in_use(&self) -> bool {
        matches!(
            &self.reason,
            Reason::Unreadable(e) if e.raw_os_error() == Some(ERROR_SHARING_VIOLATION.cast_signed())
        )
    }
}

/// 寫入日誌用的技術描述；畫面上的說明由呼叫端翻譯。
impl fmt::Display for Untrusted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path.display(), self.reason)
    }
}

#[derive(Debug)]
pub enum Reason {
    /// 不是本機磁碟上的完整路徑（相對路徑、網路位置、含 `..` 等）。
    NotLocalPath,
    /// 經過不能跟隨的連結（見模組說明）、掛載點或對應的磁碟代號。
    Redirected,
    /// 不是預期的一般檔案或資料夾。
    WrongType,
    /// 會載入的檔案太多，無法逐一確認。
    TooMany,
    /// 擁有者或 DACL 讓非管理員可以更改它。
    Acl(Violation),
    /// 無法查詢，因此無法確認。
    Unreadable(io::Error),
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotLocalPath => f.write_str("not a full path on a local disk"),
            Self::Redirected => f.write_str("redirected by a link, mount point or drive mapping"),
            Self::WrongType => f.write_str("not a regular file or folder"),
            Self::TooMany => write!(f, "more than {MAX_LOADED} files to check"),
            Self::Acl(v) => v.fmt(f),
            Self::Unreadable(e) => write!(f, "cannot inspect: {e}"),
        }
    }
}

/// 已確認只有系統管理員能更改的執行檔。執行期間必須持有它，確認過的結果才會一直有效。
#[derive(Debug)]
pub struct TrustedExe {
    path: PathBuf,
    /// 檢查過的所有項目：由根目錄到執行檔、經過的連結，以及執行檔會載入的檔案。
    _held: Vec<File>,
}

impl TrustedExe {
    /// 確認過的路徑；要執行的必須是它，不是原本傳入的路徑。
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 檢查過並持有的項目數量。
    #[cfg(test)]
    pub fn held_count(&self) -> usize {
        self._held.len()
    }
}

/// 已確認的資料夾：非管理員無法把它、它的上層或經過的連結改名、刪除或替換。
/// 非管理員仍可能可以在裡面新增項目，因此其中每個項目的權限都要另外檢查。
#[derive(Debug)]
pub struct TrustedFolder {
    path: PathBuf,
    /// 檢查過的所有項目：由根目錄到這個資料夾，以及經過的連結。
    _held: Vec<File>,
}

impl TrustedFolder {
    /// 解析連結之後的實際位置；之後必須使用它，不是原本傳入的路徑。
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// 一個項目與執行檔的關係，決定非管理員最多可以有哪些權限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Position {
    /// 會被執行或載入的檔案，包含執行檔本身。
    LoadedFile,
    /// 會從裡面載入檔案的資料夾，包含執行檔所在的資料夾。
    LoadedFolder,
    Ancestor,
    VolumeRoot,
}

impl Position {
    /// `above`：在執行檔上方第幾層（0 是執行檔本身）。
    /// 執行檔直接放在根目錄時，根目錄就是它所在的資料夾，適用較嚴格的規則。
    fn of(level: &Path, above: usize) -> Self {
        match above {
            0 => Self::LoadedFile,
            1 => Self::LoadedFolder,
            _ => Self::above_all(level, above),
        }
    }

    /// 不直接從裡面載入檔案的資料夾；`TrustedFolder` 的每一層都是。
    fn above_all(level: &Path, _above: usize) -> Self {
        if level.parent().is_none() {
            Self::VolumeRoot
        } else {
            Self::Ancestor
        }
    }

    /// 資料夾本身也不讓非管理員新增項目，上層的規則與 `above_all` 相同。
    fn closed_folder(level: &Path, above: usize) -> Self {
        match above {
            0 => Self::LoadedFolder,
            _ => Self::above_all(level, above),
        }
    }

    fn others_may(self) -> OthersMay {
        match self {
            Self::LoadedFile | Self::LoadedFolder => OthersMay::READ,
            Self::Ancestor => OthersMay::ADD_ENTRIES,
            Self::VolumeRoot => OthersMay::VOLUME_ROOT,
        }
    }

    fn is_file(self) -> bool {
        self == Self::LoadedFile
    }
}

/// 擁有者與 DACL 的檢查方式；由外部注入，讓其他規則可以在一般權限下測試。
type AclCheck<'a> = &'a dyn Fn(&File, OthersMay) -> Result<(), AclError>;

/// 確認 `path` 可以用系統管理員權限執行。只讀取檔案資訊，不執行也不修改任何東西。
pub fn verify(path: &Path) -> Result<TrustedExe, Untrusted> {
    verify_with(path, &winacl::verify)
}

/// `verify` 的本體；權限的檢查方式由呼叫端注入（測試用）。
pub fn verify_with(path: &Path, acl: AclCheck) -> Result<TrustedExe, Untrusted> {
    let (path, mut held) = hold_path(path, Position::of, acl)?;
    held.extend(open_loaded_files(&path, acl, MAX_LOADED)?);
    Ok(TrustedExe { path, _held: held })
}

/// 確認資料夾 `path` 的位置不會被非管理員換掉，見 `TrustedFolder`。只讀取檔案資訊。
pub fn verify_folder(path: &Path) -> Result<TrustedFolder, Untrusted> {
    verify_folder_with(path, &winacl::verify)
}

/// `verify_folder` 的本體；權限的檢查方式由呼叫端注入（測試用）。
pub fn verify_folder_with(path: &Path, acl: AclCheck) -> Result<TrustedFolder, Untrusted> {
    let (path, held) = hold_path(path, Position::above_all, acl)?;
    Ok(TrustedFolder { path, _held: held })
}

/// 與 `verify_folder` 相同，另外要求非管理員不能在 `path` 裡新增項目。
pub fn verify_closed_folder(path: &Path) -> Result<TrustedFolder, Untrusted> {
    verify_closed_folder_with(path, &winacl::verify)
}

fn verify_closed_folder_with(path: &Path, acl: AclCheck) -> Result<TrustedFolder, Untrusted> {
    let (path, held) = hold_path(path, Position::closed_folder, acl)?;
    Ok(TrustedFolder { path, _held: held })
}

/// 檢查並持有 `path` 的每一層，跟隨安全的資料夾連結（條件見模組說明），回傳實際位置與持有的項目。
/// `position` 依層級決定規則，參數與 `Position::of` 相同。
///
/// 之後要使用回傳的路徑。連結改指到別處需要寫入資料或屬性的權限，而共用模式擋不住先前只以
/// FILE_WRITE_ATTRIBUTES 開啟的 handle：連結的權限曾經較寬鬆時，持有期間仍可能被改指。
/// 回傳的路徑不再經過任何連結，不受影響。
fn hold_path(
    path: &Path,
    position: fn(&Path, usize) -> Position,
    acl: AclCheck,
) -> Result<(PathBuf, Vec<File>), Untrusted> {
    if !is_plain_local(path) {
        return Err(Untrusted::new(path, Reason::NotLocalPath));
    }
    // 之後每一層都會確認實際位置與這個路徑相同
    let mut path = plain_path(path).map_err(|e| Untrusted::new(path, Reason::Unreadable(e)))?;
    let mut held = vec![];
    for _ in 0..=MAX_LINKS {
        match hold_levels(&path, position, acl, &mut held)? {
            Some(target) => path = target,
            None => return Ok((path, held)),
        }
    }
    Err(Untrusted::new(&path, Reason::Redirected))
}

/// 由根目錄往下檢查並持有每一層：上層確認並鎖住之後，下一層才開啟，開到的就不會是被換過的位置。
/// 可以跟隨的連結也檢查並持有，然後停下，回傳把它換成目標之後的完整路徑，由呼叫端重新檢查。
fn hold_levels(
    path: &Path,
    position: fn(&Path, usize) -> Position,
    acl: AclCheck,
    held: &mut Vec<File>,
) -> Result<Option<PathBuf>, Untrusted> {
    let levels: Vec<&Path> = path.ancestors().collect();
    for (above, level) in levels.iter().enumerate().rev() {
        let position = position(level, above);
        if !position.is_file() {
            if let Some(link) = open_link(level, acl)? {
                held.push(link); // 先持有才讀取目標，讀到的就是檢查過的那一個連結
                return follow(level, path).map(Some);
            }
        }
        held.push(open_checked(level, position, acl)?);
    }
    Ok(None)
}

/// `path` 是連結時檢查並開啟連結本身；不是連結時回傳 `None`。
fn open_link(path: &Path, acl: AclCheck) -> Result<Option<File>, Untrusted> {
    let refuse = |reason| Untrusted::new(path, reason);
    let open =
        |sharing| securefs::open_item(path, sharing).map_err(|e| refuse(Reason::Unreadable(e)));
    if !matches!(open(securefs::Sharing::ReadWrite)?, Opened::Link(_)) {
        return Ok(None);
    }
    // 目標記在連結本身的資料裡，因此比照檔案：非管理員只能讀取，也不與寫入資料的 handle 共用。
    // 只有屬性寫入權限的 handle 不受共用模式限制，見 `hold_path`
    let Opened::Link(link) = open(securefs::Sharing::ReadOnly)? else {
        return Err(refuse(Reason::Redirected));
    };
    check_acl(path, &link, OthersMay::READ, acl)?;
    Ok(Some(link))
}

/// `path` 經過 `link` 時，把 `link` 換成它的目標。
fn follow(link: &Path, path: &Path) -> Result<PathBuf, Untrusted> {
    let unsupported = || Untrusted::new(link, Reason::Redirected);
    let target = fs::read_link(link).map_err(|_| unsupported())?;
    let target = local_target(&target).ok_or_else(unsupported)?;
    let rest = path.strip_prefix(link).map_err(|_| unsupported())?;
    // 重新組合可去掉結尾多餘的 `\`，否則會與實際位置不符
    let path: PathBuf = target.components().chain(rest.components()).collect();
    plain_path(&path).map_err(|e| Untrusted::new(&path, Reason::Unreadable(e)))
}

/// 連結的目標；只接受本機磁碟上的完整路徑。網路位置、沒有磁碟代號的掛載點與相對路徑回傳 `None`。
fn local_target(target: &Path) -> Option<PathBuf> {
    let target = without_verbatim_prefix(target);
    is_plain_local(&target).then_some(target)
}

/// 檢查並開啟 `exe` 會從自己的資料夾載入的所有檔案。那個資料夾必須已經檢查過並持有：
/// 非管理員不能在裡面新增項目，列出之後就不會再多出沒檢查到的檔案。
fn open_loaded_files(exe: &Path, acl: AclCheck, limit: usize) -> Result<Vec<File>, Untrusted> {
    let (Some(folder), Some(exe_name)) = (exe.parent(), exe.file_name()) else {
        return Err(Untrusted::new(exe, Reason::WrongType));
    };
    let mut pending = vec![];
    list_into(&mut pending, folder, limit, &|name| {
        is_loaded_by(exe_name, name)
    })?;
    let mut held = vec![];
    while let Some((path, position)) = pending.pop() {
        held.push(open_checked(&path, position, acl)?);
        if !position.is_file() {
            // 資料夾同樣先檢查、持有，再列出內容；不跟隨連結，因此不會繞回來
            let remaining = limit.saturating_sub(held.len());
            list_into(&mut pending, &path, remaining, &|_| true)?;
        }
    }
    Ok(held)
}

/// 把 `folder` 裡符合條件的項目加進待檢查清單；清單超過 `limit` 就放棄。
fn list_into(
    pending: &mut Vec<(PathBuf, Position)>,
    folder: &Path,
    limit: usize,
    wanted: &dyn Fn(&OsStr) -> bool,
) -> Result<(), Untrusted> {
    let unreadable = |e| Untrusted::new(folder, Reason::Unreadable(e));
    for entry in fs::read_dir(folder).map_err(unreadable)? {
        let entry = entry.map_err(unreadable)?;
        if !wanted(&entry.file_name()) {
            continue;
        }
        if pending.len() >= limit {
            return Err(Untrusted::new(folder, Reason::TooMany));
        }
        // 這裡只決定開啟方式；真正的種類（含連結）在開啟後由 handle 確認
        let is_dir = entry.file_type().map_err(unreadable)?.is_dir();
        let position = if is_dir {
            Position::LoadedFolder
        } else {
            Position::LoadedFile
        };
        pending.push((entry.path(), position));
    }
    Ok(())
}

/// 執行檔資料夾裡的項目是否會被它載入：
/// - 所有 DLL。
/// - `data`：Flutter 程式的內容，包含編譯後的主程式 app.so。
/// - `<執行檔名>.local`、`.manifest`、`.config`：Windows 用來改變 DLL 的來源。
///
/// 其他檔案（說明、驅動程式安裝檔等）不影響執行的內容，不檢查，避免誤擋正常的安裝。
fn is_loaded_by(exe_name: &OsStr, name: &OsStr) -> bool {
    let lower = |s: &OsStr| s.to_string_lossy().to_lowercase();
    let (exe_name, name) = (lower(exe_name), lower(name));
    name == "data"
        || name.ends_with(".dll")
        || name
            .strip_prefix(&exe_name)
            .is_some_and(|rest| rest.starts_with('.'))
}

fn open_checked(path: &Path, position: Position, acl: AclCheck) -> Result<File, Untrusted> {
    let refuse = |reason| Untrusted::new(path, reason);
    let sharing = if position.is_file() {
        securefs::Sharing::ReadOnly
    } else {
        securefs::Sharing::ReadWrite
    };
    let file = securefs::open_in_place(path, sharing)
        .map_err(|e| refuse(Reason::Unreadable(e)))?
        .ok_or_else(|| refuse(Reason::Redirected))?;
    let kind = file
        .metadata()
        .map_err(|e| refuse(Reason::Unreadable(e)))?
        .file_type();
    let expected = if position.is_file() {
        kind.is_file()
    } else {
        kind.is_dir()
    };
    if !expected {
        return Err(refuse(Reason::WrongType));
    }
    check_acl(path, &file, position.others_may(), acl)?;
    Ok(file)
}

fn check_acl(path: &Path, file: &File, others: OthersMay, acl: AclCheck) -> Result<(), Untrusted> {
    acl(file, others).map_err(|e| {
        let reason = match e {
            AclError::Violation(v) => Reason::Acl(v),
            AclError::Query(e) => Reason::Unreadable(e),
        };
        Untrusted::new(path, reason)
    })
}

/// 同一個路徑的一般形式：去掉 `\\?\`、展開 8.3 短檔名，不解析連結。路徑必須存在。
pub fn plain_path(path: &Path) -> io::Result<PathBuf> {
    securefs::long_path(&without_verbatim_prefix(path))
}

/// 把 `\\?\C:\…` 改寫成 `C:\…`：前者當成工作目錄時，相對路徑無法正常解析。
/// 改寫後若指到不同的位置（例如結尾有空白的名稱），之後的位置檢查會發現並拒絕。
pub fn without_verbatim_prefix(path: &Path) -> PathBuf {
    let mut components = path.components();
    match components.next() {
        Some(Component::Prefix(p)) => match p.kind() {
            Prefix::VerbatimDisk(letter) => {
                PathBuf::from(format!("{}:", char::from(letter))).join(components.as_path())
            }
            _ => path.to_path_buf(),
        },
        _ => path.to_path_buf(),
    }
}

/// 磁碟代號開頭、不含 `..` 的完整路徑。網路位置與裝置路徑的權限不由本機決定，不接受。
fn is_plain_local(path: &Path) -> bool {
    let mut components = path.components();
    let on_disk = matches!(
        components.next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
    );
    on_disk
        && components.next() == Some(Component::RootDir)
        && components.all(|c| matches!(c, Component::Normal(_)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::BTreeSet;
    use std::process::{Command, Stdio};

    const EXE: &str = "RustDesk.exe";

    const USERS: &str = "S-1-5-32-545";

    fn accept(_: &File, _: OthersMay) -> Result<(), AclError> {
        Ok(())
    }

    /// 開到的是不是連結本身（而不是它的目標）。
    fn is_link(file: &File) -> bool {
        use std::os::windows::fs::MetadataExt;
        file.metadata().unwrap().file_attributes() & 0x400 != 0 // FILE_ATTRIBUTE_REPARSE_POINT
    }

    fn system_exe() -> PathBuf {
        super::super::windows_dir().join(r"System32\hostname.exe")
    }

    /// `<base>\app\RustDesk.exe`：以系統內建、只印出主機名稱的 hostname.exe 代替 RustDesk。
    struct Fixture(PathBuf);

    impl Fixture {
        fn new(tag: &str) -> Self {
            let name = format!("rds-信任 測試-{tag}-{}", std::process::id());
            Self::create(&std::env::temp_dir().join(name)).unwrap()
        }

        fn create(base: &Path) -> io::Result<Self> {
            fs::create_dir(base)?;
            let fixture = Self(securefs::long_path(base)?);
            fs::create_dir(fixture.folder())?;
            fs::copy(system_exe(), fixture.exe())?;
            Ok(fixture)
        }

        fn folder(&self) -> PathBuf {
            self.0.join("app")
        }

        fn exe(&self) -> PathBuf {
            self.folder().join(EXE)
        }

        /// 加上與真實安裝相同結構的檔案；回傳其中會被載入、必須檢查的項目。
        fn add_loaded_files(&self) -> BTreeSet<PathBuf> {
            let data = self.folder().join("data");
            let assets = data.join("flutter_assets");
            fs::create_dir_all(&assets).unwrap();
            fs::copy(system_dll(), self.folder().join("librustdesk.dll")).unwrap();
            for file in [data.join("app.so"), assets.join("AssetManifest.json")] {
                fs::write(file, b"x").unwrap();
            }
            fs::write(self.folder().join("readme.txt"), b"x").unwrap(); // 不會被載入
            [
                "librustdesk.dll",
                "data",
                "data/app.so",
                "data/flutter_assets",
                "data/flutter_assets/AssetManifest.json",
            ]
            .map(|p| self.folder().join(p).components().collect())
            .into()
        }
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn system_dll() -> PathBuf {
        super::super::windows_dir()
            .join("System32")
            .join("version.dll")
    }

    fn junction(link: &Path, target: &Path) {
        run(
            "cmd",
            &[
                "/c".as_ref(),
                "mklink".as_ref(),
                "/J".as_ref(),
                link.as_ref(),
                target.as_ref(),
            ],
        );
    }

    fn run(program: &str, args: &[&std::ffi::OsStr]) {
        let out = Command::new(program).args(args).output().unwrap();
        assert!(out.status.success(), "{program}: {out:?}");
    }

    /// 正式的檢查：系統資料夾裡的程式可信，確認後的路徑仍是同一個位置（大小寫以磁碟上的為準）。
    #[test]
    fn a_real_system_executable_is_trusted() {
        // 不用 System32：那裡有數千個 DLL，都會列入檢查
        let exe = super::super::windows_dir().join("regedit.exe");
        let trusted = verify(&exe).unwrap();
        let [verified, given] = [trusted.path(), &exe].map(|p| p.to_string_lossy().to_lowercase());
        assert_eq!(verified, given);
    }

    /// 正式的檢查：使用者自己的資料夾一定不可信，而且指出的是路徑上的某一層。
    #[test]
    fn a_real_user_writable_location_is_refused() {
        let t = Fixture::new("writable");
        let e = verify(&t.exe()).unwrap_err();
        assert!(matches!(e.reason, Reason::Acl(_)), "{e:?}");
        assert!(t.exe().starts_with(&e.path), "{e:?}");
    }

    /// 執行檔與所在資料夾最嚴格，上層依序放寬；由根目錄往下檢查。
    #[test]
    fn each_level_gets_its_own_rule_from_the_root_down() {
        let t = Fixture::new("levels");
        let rules = RefCell::new(vec![]);
        let trusted = verify_with(&t.exe(), &|_, others| {
            rules.borrow_mut().push(others);
            Ok(())
        })
        .unwrap();
        let rules = rules.into_inner();
        assert_eq!(rules.len(), trusted.path().ancestors().count());
        let (exe_and_folder, above) = (&rules[rules.len() - 2..], &rules[..rules.len() - 2]);
        assert_eq!(exe_and_folder, [OthersMay::READ, OthersMay::READ]);
        assert_eq!(above[0], OthersMay::VOLUME_ROOT);
        assert!(above[1..].iter().all(|r| *r == OthersMay::ADD_ENTRIES));
    }

    #[test]
    fn an_executable_in_the_volume_root_uses_the_strict_rule_for_the_root() {
        let root = Path::new(r"C:\");
        assert_eq!(Position::of(root, 1), Position::LoadedFolder);
        assert_eq!(Position::of(root, 2), Position::VolumeRoot);
        assert_eq!(Position::of(Path::new(r"C:\a"), 2), Position::Ancestor);
    }

    /// 只有資料夾本身適用較嚴格的規則，上層仍允許新增項目（例如 Windows 預設的磁碟根目錄）。
    #[test]
    fn a_closed_folder_accepts_no_new_entries_from_others() {
        let t = Fixture::new("closed");
        let folder = t.folder();
        let rules = |verify: fn(&Path, AclCheck) -> Result<TrustedFolder, Untrusted>| {
            let seen = std::cell::RefCell::new(vec![]);
            verify(&folder, &|_, others| {
                seen.borrow_mut().push(others);
                Ok(())
            })
            .unwrap();
            seen.into_inner()
        };
        let mut expected = rules(verify_folder_with);
        assert_eq!(expected.pop(), Some(OthersMay::ADD_ENTRIES));
        expected.push(OthersMay::READ);
        assert_eq!(rules(verify_closed_folder_with), expected);
    }

    /// 任何一層不符合都要拒絕，並指出是哪一層；之後的層級不再檢查。
    #[test]
    fn a_problem_at_any_level_is_refused_and_named() {
        let t = Fixture::new("each");
        let exe = t.exe();
        let mut levels: Vec<&Path> = exe.ancestors().collect();
        levels.reverse();
        for (bad, level) in levels.iter().enumerate() {
            for query_fails in [false, true] {
                let calls = Cell::new(0);
                let e = verify_with(&exe, &|_, _| {
                    calls.set(calls.get() + 1);
                    if calls.get() <= bad {
                        Ok(())
                    } else if query_fails {
                        Err(AclError::Query(io::ErrorKind::PermissionDenied.into()))
                    } else {
                        Err(AclError::Violation(Violation::NoAcl))
                    }
                })
                .unwrap_err();
                assert_eq!(&e.path, level);
                assert_eq!(calls.get(), bad + 1);
                assert_eq!(matches!(e.reason, Reason::Unreadable(_)), query_fails);
                assert_eq!(matches!(e.reason, Reason::Acl(_)), !query_fails);
            }
        }
    }

    #[test]
    fn paths_that_are_not_plain_and_local_are_refused_before_opening_anything() {
        for p in [
            "",
            EXE,
            r"app\RustDesk.exe",
            r"\app\RustDesk.exe",
            r"C:RustDesk.exe",
            r"C:\app\..\RustDesk.exe",
            r"\\server\share\RustDesk.exe",
            r"\\?\UNC\server\share\RustDesk.exe",
            r"\\.\C:\RustDesk.exe",
            r"%ProgramFiles%\RustDesk\RustDesk.exe",
        ] {
            let e = verify_with(Path::new(p), &|_, _| panic!("不應該檢查 {p}")).unwrap_err();
            assert!(matches!(e.reason, Reason::NotLocalPath), "{p}: {e:?}");
        }
    }

    #[test]
    fn missing_files_and_wrong_types_are_refused() {
        let t = Fixture::new("types");
        let missing = verify_with(&t.folder().join("none.exe"), &accept).unwrap_err();
        assert!(matches!(missing.reason, Reason::Unreadable(_)));
        let folder = verify_with(&t.folder(), &accept).unwrap_err();
        assert!(matches!(folder.reason, Reason::WrongType), "{folder:?}");
        assert_eq!(folder.path, t.folder());
    }

    /// 只有資料夾可以是連結：執行檔本身是連結時，就算權限全部符合也拒絕。
    #[test]
    fn a_link_in_place_of_the_executable_is_refused() {
        let t = Fixture::new("exe-link");
        let link = t.0.join(EXE);
        junction(&link, &t.folder());
        let e = verify_with(&link, &accept).unwrap_err();
        assert!(matches!(e.reason, Reason::Redirected), "{e:?}");
        assert_eq!(e.path, link);
        fs::remove_dir(&link).unwrap(); // 只移除 junction 本身
        assert!(t.exe().is_file());
    }

    /// 連結在執行檔所在的資料夾，或更上層（例如 Program Files 本身）：
    /// 回傳連結要指向的位置，以及執行檔在連結底下的相對路徑。
    fn link_shapes(t: &Fixture) -> [(PathBuf, PathBuf); 2] {
        [
            (t.folder(), EXE.into()),
            (t.0.clone(), Path::new("app").join(EXE)),
        ]
    }

    /// 權限都符合的 junction 可以跟隨：檢查並持有連結本身、它的上層、實際位置的每一層與會載入的檔案。
    /// 連結本身適用最嚴格的規則，持有期間不能移除或改名；可以由實際位置執行。
    #[test]
    fn a_safe_folder_link_is_followed_to_the_real_location() {
        let t = Fixture::new("follow");
        let loaded = t.add_loaded_files().len();
        for (target, rest) in link_shapes(&t) {
            let link = t.0.join("link");
            junction(&link, &target);
            let link_rules = RefCell::new(vec![]);
            let trusted = verify_with(&link.join(rest), &|f, others| {
                if is_link(f) {
                    link_rules.borrow_mut().push(others);
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(trusted.path(), t.exe());
            assert_eq!(link_rules.into_inner(), [OthersMay::READ]);
            let levels = link.ancestors().count() + t.exe().ancestors().count();
            assert_eq!(trusted.held_count(), levels + loaded);

            assert!(fs::remove_dir(&link).is_err());
            assert!(fs::rename(&link, t.0.join("renamed")).is_err());
            assert!(open_link(&link, GENERIC_WRITE).is_err());
            // 共用模式的限制：這就是呼叫端必須使用實際位置，而不能再經過連結的原因
            open_link(&link, FILE_WRITE_ATTRIBUTES).unwrap();
            run(&trusted.path().to_string_lossy(), &[]);
            drop(trusted);
            open_link(&link, GENERIC_WRITE).unwrap();
            fs::remove_dir(&link).unwrap(); // 只移除 junction 本身
        }
        assert!(t.exe().is_file());
    }

    const GENERIC_WRITE: u32 = 0x4000_0000;
    const FILE_WRITE_ATTRIBUTES: u32 = 0x0000_0100;

    /// 以指定的權限開啟連結本身。
    fn open_link(link: &Path, access: u32) -> io::Result<File> {
        use std::os::windows::fs::OpenOptionsExt;
        fs::OpenOptions::new()
            .access_mode(access)
            .custom_flags(0x0220_0000) // FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT
            .open(link)
    }

    /// 資料夾本身是連結時也一樣跟隨；每一層都適用上層資料夾的規則，連結本身仍是最嚴格的規則。
    #[test]
    fn a_linked_folder_is_followed_to_the_real_location() {
        let t = Fixture::new("folder");
        let link = t.0.join("link");
        let mut target = t.folder().into_os_string();
        target.push(r"\"); // 結尾多餘的分隔符號不影響結果
        junction(&link, Path::new(&target));
        let rules = RefCell::new(vec![]);
        let trusted = verify_folder_with(&link, &|f, others| {
            rules.borrow_mut().push((is_link(f), others));
            Ok(())
        })
        .unwrap();
        assert_eq!(trusted.path(), t.folder());
        let folders = |count| vec![(false, OthersMay::ADD_ENTRIES); count];
        let root = (false, OthersMay::VOLUME_ROOT);
        let depth = t.folder().ancestors().count(); // 與連結的深度相同
        let mut expected = vec![root];
        expected.extend(folders(depth - 2));
        expected.push((true, OthersMay::READ));
        expected.push(root);
        expected.extend(folders(depth - 1));
        assert_eq!(rules.into_inner(), expected);

        assert!(fs::remove_dir(&link).is_err());
        assert!(fs::rename(t.folder(), t.0.join("renamed")).is_err());
        fs::write(trusted.path().join("new.txt"), b"x").unwrap(); // 不妨礙新增項目
        drop(trusted);
        fs::remove_dir(&link).unwrap();
        fs::rename(t.folder(), t.0.join("renamed")).unwrap();
    }

    #[test]
    fn a_folder_that_others_may_replace_is_refused_and_named() {
        let t = Fixture::new("folder-refused");
        let link = t.0.join("link");
        junction(&link, &t.folder());
        // 正式的檢查：使用者自己的資料夾，不論有沒有經過連結
        for path in [t.folder(), link.clone()] {
            let e = verify_folder(&path).unwrap_err();
            assert!(matches!(e.reason, Reason::Acl(_)), "{e:?}");
        }
        // 其他位置都符合，只有連結本身可以被使用者改指
        let e = verify_folder_with(&link, &|f, others| {
            if is_link(f) {
                winacl::verify(f, others)
            } else {
                Ok(())
            }
        })
        .unwrap_err();
        assert_eq!(e.path, link);
        assert!(matches!(e.reason, Reason::Acl(_)), "{e:?}");
        fs::remove_dir(&link).unwrap();

        let not_a_folder = verify_folder_with(&t.exe(), &accept).unwrap_err();
        assert!(matches!(not_a_folder.reason, Reason::WrongType));
        let network = verify_folder_with(Path::new(r"\\192.0.2.1\share"), &accept).unwrap_err();
        assert!(matches!(network.reason, Reason::NotLocalPath));
    }

    /// 連結指向另一個連結時，兩個連結、它們的上層與實際位置的每一層，任何一個不符合都要拒絕並指出。
    #[test]
    fn a_problem_on_either_side_of_any_link_is_refused_and_named() {
        let t = Fixture::new("chain");
        let (outer, inner) = (t.0.join("outer"), t.0.join("inner"));
        junction(&inner, &t.0);
        junction(&outer, &inner);
        let exe = t.exe();
        let expected: Vec<&Path> = [outer.as_path(), &inner, &exe]
            .into_iter()
            .flat_map(|p| p.ancestors().collect::<Vec<_>>().into_iter().rev())
            .collect();
        let through = outer.join("app").join(EXE);
        for (bad, level) in expected.iter().enumerate() {
            let calls = Cell::new(0);
            let e = verify_with(&through, &|_, _| {
                calls.set(calls.get() + 1);
                if calls.get() <= bad {
                    return Ok(());
                }
                Err(AclError::Violation(Violation::NoAcl))
            })
            .unwrap_err();
            assert_eq!(&e.path, level);
            assert!(matches!(e.reason, Reason::Acl(_)), "{e:?}");
            assert_eq!(calls.get(), bad + 1);
        }
        let trusted = verify_with(&through, &accept).unwrap();
        assert_eq!(trusted.path(), exe);
        assert_eq!(trusted.held_count(), expected.len());
    }

    /// 使用者自己建立的 junction 可以被改指到別處。其他位置都當成符合，單獨確認連結本身的權限會被擋下。
    #[test]
    fn a_real_user_writable_link_is_refused() {
        let t = Fixture::new("user-link");
        for (target, rest) in link_shapes(&t) {
            let link = t.0.join("link");
            junction(&link, &target);
            let e = verify_with(&link.join(rest), &|f, others| {
                if is_link(f) {
                    winacl::verify(f, others)
                } else {
                    Ok(())
                }
            })
            .unwrap_err();
            assert_eq!(e.path, link);
            assert!(matches!(e.reason, Reason::Acl(_)), "{e:?}");
            fs::remove_dir(&link).unwrap();
        }
    }

    #[test]
    fn links_are_followed_only_up_to_the_limit() {
        let t = Fixture::new("many-links");
        let mut target = t.folder();
        for count in 1..=MAX_LINKS + 1 {
            let link = t.0.join(format!("link{count}"));
            junction(&link, &target);
            let result = verify_with(&link.join(EXE), &accept);
            if count <= MAX_LINKS {
                assert_eq!(result.unwrap().path(), t.exe());
            } else {
                let e = result.unwrap_err();
                assert!(matches!(e.reason, Reason::Redirected), "{e:?}");
            }
            target = link;
        }
        let endless = t.0.join("endless");
        junction(&endless, &endless);
        assert!(verify_with(&endless.join(EXE), &accept).is_err());
    }

    /// 只跟隨通往本機磁碟的連結；網路位置與掛載點的權限不由這裡檢查的項目決定。
    #[test]
    fn only_targets_on_local_disks_are_followed() {
        for (target, local) in [
            (r"\\?\D:\Program Files", Some(r"D:\Program Files")),
            (r"D:\Program Files", Some(r"D:\Program Files")),
            (r"\\?\D:\", Some(r"D:\")),
            (r"\\192.0.2.1\share\Program Files", None),
            (r"\\?\UNC\192.0.2.1\share\Program Files", None),
            (r"\\?\Volume{00000000-0000-0000-0000-000000000000}\", None),
            (r"\\.\D:\Program Files", None),
            (r"..\Program Files", None),
            (r"D:\a\..\Program Files", None),
            (r"\Program Files", None),
            ("", None),
        ] {
            let expected = local.map(PathBuf::from);
            assert_eq!(local_target(Path::new(target)), expected, "{target}");
        }
    }

    /// 持有期間不能替換執行檔或任何上層，但可以執行；放開之後恢復。
    #[test]
    fn nothing_can_be_swapped_while_the_result_is_held() {
        let t = Fixture::new("held");
        let trusted = verify_with(&t.exe(), &accept).unwrap();
        let moved = t.0.with_extension("moved");
        assert!(fs::rename(t.exe(), t.folder().join("old.exe")).is_err());
        assert!(fs::remove_file(t.exe()).is_err());
        assert!(fs::OpenOptions::new().write(true).open(t.exe()).is_err());
        assert!(fs::rename(t.folder(), t.0.join("old")).is_err());
        assert!(fs::rename(&t.0, &moved).is_err());

        let status = Command::new(trusted.path())
            .stdout(Stdio::null())
            .status()
            .unwrap();
        assert!(status.success());

        drop(trusted);
        fs::rename(t.folder(), t.0.join("old")).unwrap();
        fs::rename(t.0.join("old"), t.folder()).unwrap();
    }

    /// 檢查之前就有程式握有可寫入的 handle：它之後仍能改寫內容，因此拒絕。
    #[test]
    fn a_file_already_open_for_writing_is_refused() {
        let t = Fixture::new("busy");
        let writer = fs::OpenOptions::new().write(true).open(t.exe()).unwrap();
        let e = verify_with(&t.exe(), &accept).unwrap_err();
        assert!(e.in_use(), "{e:?}");
        assert_eq!(e.path, t.exe());
        drop(writer);
        verify_with(&t.exe(), &accept).unwrap();
    }

    /// 只有共用衝突算是使用中；其他無法確認的情況不會因為稍後再試而改變。
    #[test]
    fn only_a_sharing_violation_counts_as_in_use() {
        let t = Fixture::new("not-in-use");
        let missing = verify_with(&t.folder().join("missing.exe"), &accept).unwrap_err();
        let refused = Untrusted::new(Path::new(EXE), Reason::Acl(Violation::NoAcl));
        let denied = Untrusted::new(
            Path::new(EXE),
            Reason::Unreadable(io::Error::from_raw_os_error(5)), // ERROR_ACCESS_DENIED
        );
        for problem in [missing, refused, denied] {
            assert!(!problem.in_use(), "{problem:?}");
        }
    }

    fn in_use() -> Untrusted {
        let e = io::Error::from_raw_os_error(ERROR_SHARING_VIOLATION.cast_signed());
        Untrusted::new(Path::new(EXE), Reason::Unreadable(e))
    }

    fn writable() -> Untrusted {
        let (sid, mask) = (USERS.into(), 0x2);
        Untrusted::new(
            Path::new(EXE),
            Reason::Acl(Violation::Writable { sid, mask }),
        )
    }

    /// 依序回傳 `results`（用完之後一律通過），記下等待的時間與檢查的次數。
    fn run_retry(results: Vec<Untrusted>) -> (Result<(), Untrusted>, Vec<Duration>, usize) {
        let results = RefCell::new(results.into_iter());
        let (waits, attempts) = (RefCell::new(vec![]), Cell::new(0));
        let result = retry_while_in_use(
            &|| {
                attempts.set(attempts.get() + 1);
                results.borrow_mut().next().map_or(Ok(()), Err)
            },
            &|delay| waits.borrow_mut().push(delay),
        );
        (result, waits.into_inner(), attempts.get())
    }

    #[test]
    fn a_file_in_use_is_checked_again_until_it_is_free() {
        let (result, waits, attempts) = run_retry(vec![in_use(), in_use()]);
        result.unwrap();
        assert_eq!((waits.as_slice(), attempts), (&RETRY_DELAYS[..2], 3));
    }

    #[test]
    fn a_file_that_stays_in_use_is_refused_after_a_bounded_wait() {
        let endless = (0..100).map(|_| in_use()).collect();
        let (result, waits, attempts) = run_retry(endless);
        assert!(result.unwrap_err().in_use());
        assert_eq!((waits.as_slice(), attempts), (&RETRY_DELAYS[..], 5));
        assert!(waits.iter().sum::<Duration>() < Duration::from_secs(2));
    }

    /// 重試只處理使用中；不可信的結果立刻採用，也不會因為再試一次而變成通過。
    #[test]
    fn other_problems_are_refused_without_another_attempt() {
        let (result, waits, attempts) = run_retry(vec![writable()]);
        assert!(matches!(result.unwrap_err().reason, Reason::Acl(_)));
        assert_eq!((waits.len(), attempts), (0, 1));

        let (result, waits, attempts) = run_retry(vec![in_use(), writable()]);
        assert!(matches!(result.unwrap_err().reason, Reason::Acl(_)));
        assert_eq!((waits.len(), attempts), (1, 2));
    }

    #[test]
    fn only_content_that_can_be_loaded_is_selected() {
        let loaded = |name: &str| is_loaded_by(EXE.as_ref(), name.as_ref());
        for name in [
            "librustdesk.dll",
            "VERSION.DLL",
            "data",
            "Data",
            "RustDesk.exe.local",
            "rustdesk.EXE.manifest",
        ] {
            assert!(loaded(name), "{name}");
        }
        for name in [
            EXE,
            "readme.txt",
            "drivers",
            "data.txt",
            "dll",
            "RustDesk.exe2",
        ] {
            assert!(!loaded(name), "{name}");
        }
    }

    /// DLL 與 data 底下的每一個項目都用最嚴格的規則檢查；任何一個不符合都要拒絕並指出它。
    #[test]
    fn every_loaded_file_is_checked_and_a_problem_in_any_of_them_is_named() {
        let t = Fixture::new("loaded");
        let expected = t.add_loaded_files();
        let levels = t.exe().ancestors().count();
        let mut refused = BTreeSet::new();
        for bad in levels..levels + expected.len() {
            let calls = Cell::new(0);
            let e = verify_with(&t.exe(), &|_, others| {
                calls.set(calls.get() + 1);
                if calls.get() <= bad {
                    return Ok(());
                }
                assert_eq!(others, OthersMay::READ);
                Err(AclError::Violation(Violation::NoAcl))
            })
            .unwrap_err();
            assert!(matches!(e.reason, Reason::Acl(_)), "{e:?}");
            refused.insert(e.path);
        }
        assert_eq!(refused, expected);

        let calls = Cell::new(0);
        verify_with(&t.exe(), &|_, _| {
            calls.set(calls.get() + 1);
            Ok(())
        })
        .unwrap();
        assert_eq!(calls.get(), levels + expected.len(), "沒有多餘的檢查");
    }

    /// 持有期間，會被載入的檔案不能改寫、刪除或改名，但仍然可以載入；其他檔案不受影響。
    #[test]
    fn loaded_files_are_locked_but_still_loadable() {
        let t = Fixture::new("locked");
        let loaded = t.add_loaded_files();
        let trusted = verify_with(&t.exe(), &accept).unwrap();
        for path in &loaded {
            let renamed = path.with_extension("old");
            assert!(fs::rename(path, renamed).is_err(), "{}", path.display());
            if path.is_file() {
                let writer = fs::OpenOptions::new().write(true).open(path);
                assert!(writer.is_err(), "{}", path.display());
                assert!(fs::remove_file(path).is_err(), "{}", path.display());
                fs::read(path).unwrap();
            }
        }
        load_and_free(&t.folder().join("librustdesk.dll"));
        fs::remove_file(t.folder().join("readme.txt")).unwrap();
        drop(trusted);
        fs::remove_file(t.folder().join("librustdesk.dll")).unwrap();
    }

    fn load_and_free(dll: &Path) {
        use std::ffi::c_void;
        use std::os::windows::ffi::OsStrExt;
        #[link(name = "kernel32")]
        extern "system" {
            fn LoadLibraryW(name: *const u16) -> *mut c_void;
            fn FreeLibrary(module: *mut c_void) -> i32;
        }
        let name: Vec<u16> = dll.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: name 以 NUL 結尾；載入的是系統內建 version.dll 的副本，成功後只釋放一次。
        unsafe {
            let module = LoadLibraryW(name.as_ptr());
            assert!(!module.is_null(), "{}", io::Error::last_os_error());
            assert_ne!(FreeLibrary(module), 0);
        }
    }

    /// 本程式啟動時檢查自己：執行中的執行檔也能開啟並檢查，不會因為共用模式而失敗。
    #[test]
    fn a_running_executable_can_be_checked() {
        let exe = std::env::current_exe().unwrap();
        verify_with(&exe, &accept).unwrap();
    }

    /// data 裡指回自己的 junction 不可造成無限走訪，也不可跟隨。
    #[test]
    fn a_link_inside_the_loaded_content_is_refused() {
        let t = Fixture::new("loop");
        t.add_loaded_files();
        let data = t.folder().join("data");
        let link = data.join("again");
        junction(&link, &data);
        let e = verify_with(&t.exe(), &accept).unwrap_err();
        assert!(matches!(e.reason, Reason::Redirected), "{e:?}");
        assert_eq!(e.path, link);
        fs::remove_dir(&link).unwrap(); // 只移除 junction 本身
        verify_with(&t.exe(), &accept).unwrap();
    }

    #[test]
    fn too_many_loaded_files_are_refused() {
        let t = Fixture::new("many");
        let count = t.add_loaded_files().len();
        let held = open_loaded_files(&t.exe(), &accept, count).unwrap();
        assert_eq!(held.len(), count);
        drop(held);
        for limit in 0..count {
            let e = open_loaded_files(&t.exe(), &accept, limit).unwrap_err();
            assert!(matches!(e.reason, Reason::TooMany), "{limit}: {e:?}");
            assert!(e.path.starts_with(t.folder()), "{limit}: {e:?}");
        }
    }

    /// 確認後的路徑是一般形式，可以直接當成工作目錄使用。
    #[test]
    fn a_verbatim_path_is_accepted_and_returned_in_its_plain_form() {
        let t = Fixture::new("verbatim");
        let verbatim = fs::canonicalize(t.exe()).unwrap();
        assert!(verbatim.to_string_lossy().starts_with(r"\\?\"));
        let trusted = verify_with(&verbatim, &accept).unwrap();
        assert_eq!(trusted.path(), t.exe());
    }

    /// 在真正的 Program Files 建立測試用的安裝，需要系統管理員權限。
    fn in_program_files(tag: &str) -> Fixture {
        let name = format!("rdswitch-{tag}-test-{}", std::process::id());
        let base = super::super::known_folder(&super::super::FOLDERID_PROGRAM_FILES)
            .unwrap()
            .join(name);
        Fixture::create(&base).unwrap_or_else(|e| {
            panic!(
                "無法建立 {}，這個測試需要系統管理員權限：{e}",
                base.display()
            )
        })
    }

    /// 執行 icacls；`/L` 表示更改連結本身，不是它的目標（一般檔案與資料夾不受影響）。
    fn icacls(target: &Path, action: &str, principal: &str) {
        run(
            "icacls",
            &[
                target.as_ref(),
                action.as_ref(),
                principal.as_ref(),
                "/L".as_ref(),
            ],
        );
    }

    fn allow_users(target: &Path) {
        icacls(target, "/grant", &format!("*{USERS}:M"));
    }

    /// 逐一把 `targets` 開放給 Users 修改：每次都要拒絕並指出那個位置，恢復後又可信。
    fn assert_refused_while_users_may_modify(
        targets: impl IntoIterator<Item = PathBuf>,
        verify: &dyn Fn() -> Result<(), Untrusted>,
    ) {
        verify().unwrap();
        for target in targets {
            allow_users(&target);
            let e = verify().unwrap_err();
            assert_eq!(e.path, target);
            assert!(
                matches!(&e.reason, Reason::Acl(Violation::Writable { sid, .. }) if sid == USERS),
                "{e:?}"
            );
            icacls(&target, "/remove:g", &format!("*{USERS}"));
            verify().unwrap();
        }
    }

    /// 正式的檢查搭配真正的 Program Files：一般安裝可信；執行檔、它會載入的檔案、
    /// 所在資料夾或上層開放給 Users 修改後都要拒絕，恢復後又可信。
    /// CI 一定會執行，沒有權限就算失敗。本機要在系統管理員終端機執行：
    /// `cargo test --lib program_files_ -- --ignored`
    #[test]
    #[cfg_attr(
        not(ci),
        ignore = "需要系統管理員權限才能寫入 Program Files；CI 會執行"
    )]
    fn program_files_is_trusted_until_users_may_modify_it() {
        let t = in_program_files("trust");
        let mut targets = t.add_loaded_files();
        targets.extend([t.exe(), t.folder(), t.0.clone()]);
        allow_users(&t.folder().join("readme.txt")); // 不會被載入，不影響結果
        assert_refused_while_users_may_modify(targets, &|| verify(&t.exe()).map(drop));
    }

    /// 同上，但經過真正的 junction：連結本身與實際位置都只有系統管理員能更改時放行，
    /// 其中任何一個開放給 Users 修改就拒絕。
    #[test]
    #[cfg_attr(
        not(ci),
        ignore = "需要系統管理員權限才能寫入 Program Files；CI 會執行"
    )]
    fn program_files_link_is_trusted_until_users_may_modify_it() {
        /// 只移除 junction 本身；測試失敗時也要清除。
        struct Link(PathBuf);
        impl Drop for Link {
            fn drop(&mut self) {
                let _ = fs::remove_dir(&self.0);
            }
        }

        let t = in_program_files("link");
        let mut targets = t.add_loaded_files();
        targets.extend([t.exe(), t.folder(), t.0.clone()]);
        let link = Link(t.0.with_extension("junction"));
        junction(&link.0, &t.0);
        targets.insert(link.0.clone());

        let exe = link.0.join("app").join(EXE);
        assert_eq!(verify(&exe).unwrap().path(), t.exe());
        assert_refused_while_users_may_modify(targets, &|| verify(&exe).map(drop));

        assert_eq!(verify_folder(&link.0).unwrap().path(), t.0);
        let targets = [link.0.clone(), t.0.clone()];
        assert_refused_while_users_may_modify(targets, &|| verify_folder(&link.0).map(drop));
    }

    /// 上面兩個測試要靠 `icacls /L` 更改連結本身；這裡以一般權限確認它不會改到目標。
    #[test]
    fn icacls_changes_the_link_and_not_its_target() {
        let t = Fixture::new("icacls");
        let link = t.0.join("link");
        junction(&link, &t.folder());
        let acl_of = |p: &Path| {
            let out = Command::new("icacls").arg(p).arg("/L").output().unwrap();
            String::from_utf8_lossy(&out.stdout).replace(&*p.to_string_lossy(), "")
        };
        let (link_before, target_before) = (acl_of(&link), acl_of(&t.folder()));
        allow_users(&link);
        let granted = acl_of(&link);
        assert_ne!(granted, link_before);
        assert_eq!(acl_of(&t.folder()), target_before);
        icacls(&link, "/remove:g", &format!("*{USERS}"));
        // 不和最初的內容比對：icacls 寫入時可能一併補上由上層繼承的項目
        assert_ne!(acl_of(&link), granted);
        assert_eq!(acl_of(&t.folder()), target_before);
    }
}
