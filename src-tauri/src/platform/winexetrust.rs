//! 確認「要以系統管理員權限執行的檔案」只有系統管理員能更改。
//!
//! 本程式以系統管理員身分執行。它執行的檔案若能被一般權限的程式改寫或替換，
//! 就等於把系統管理員權限交給那個程式。依擁有者與 DACL 判斷，不看檔案放在哪個資料夾：
//! - 執行檔、它會從自己的資料夾載入的檔案（見 `is_loaded_by`），以及這些檔案所在的資料夾：
//!   非管理員只能讀取與執行。RustDesk 的主程式其實在 librustdesk.dll 與 data\app.so，
//!   而既有檔案可以有自己的權限，只檢查資料夾並不夠。
//! - 更上層的資料夾：非管理員可以新增項目，但不能改名、刪除或更改既有的項目。
//! - 磁碟根目錄：見 `OthersMay::VOLUME_ROOT`。
//! - 路徑上不得有 symlink、junction、掛載點或 subst 磁碟代號：連結本身可能被改指到別處。
//!
//! 避免「檢查後、執行前被替換」（TOCTOU）：由根目錄往下逐層開啟，檢查的是已開啟的 handle，
//! 而且持有到 `TrustedExe` 被丟棄為止。持有期間檢查過的項目都無法改名或刪除，檔案也無法寫入；
//! 若已經有別的程式以可寫入或可刪除的方式開著，一開始就會開啟失敗。
//!
//! 任何一步查詢失敗都視為不可信（fail closed）。

use super::securefs;
use super::winacl::{self, AclError, OthersMay, Violation};
use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};
use windows_sys::Win32::Foundation::ERROR_SHARING_VIOLATION;

/// 執行檔會載入的檔案與資料夾的數量上限。官方版本約一百個；超過就無法在合理時間內逐一確認。
const MAX_LOADED: usize = 4_096;

/// 不可信的位置與原因。
#[derive(Debug)]
pub struct Untrusted {
    /// 有問題的檔案或資料夾：執行檔、它會載入的檔案，或某一層上層資料夾。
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
    /// 經過連結、掛載點或對應的磁碟代號，實際位置不同。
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
    /// 檢查過的所有項目：由根目錄到執行檔，以及執行檔會載入的檔案。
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
            _ if level.parent().is_none() => Self::VolumeRoot,
            _ => Self::Ancestor,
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

fn verify_with(path: &Path, acl: AclCheck) -> Result<TrustedExe, Untrusted> {
    if !is_plain_local(path) {
        return Err(Untrusted::new(path, Reason::NotLocalPath));
    }
    // 之後每一層都會確認實際位置與這個路徑相同
    let path = plain_path(path).map_err(|e| Untrusted::new(path, Reason::Unreadable(e)))?;
    let levels: Vec<&Path> = path.ancestors().collect();
    // 由根目錄往下：上層確認並鎖住之後，下一層才開啟，開到的就不會是被換過的位置
    let mut held = levels
        .iter()
        .enumerate()
        .rev()
        .map(|(above, level)| open_checked(level, Position::of(level, above), acl))
        .collect::<Result<Vec<_>, _>>()?;
    held.extend(open_loaded_files(&path, acl, MAX_LOADED)?);
    Ok(TrustedExe { path, _held: held })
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
    acl(&file, position.others_may()).map_err(|e| {
        refuse(match e {
            AclError::Violation(v) => Reason::Acl(v),
            AclError::Query(e) => Reason::Unreadable(e),
        })
    })?;
    Ok(file)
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

    fn accept(_: &File, _: OthersMay) -> Result<(), AclError> {
        Ok(())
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

    /// 權限全部符合，但路徑中有 junction：必須拒絕，並指出 junction 的位置。
    #[test]
    fn a_junction_anywhere_in_the_path_is_refused() {
        let t = Fixture::new("junction");
        let link = t.0.join("link");
        junction(&link, &t.folder());
        assert!(link.join(EXE).is_file(), "junction 應該有效");
        let e = verify_with(&link.join(EXE), &accept).unwrap_err();
        assert!(matches!(e.reason, Reason::Redirected), "{e:?}");
        assert_eq!(e.path, link);
        fs::remove_dir(&link).unwrap(); // 只移除 junction 本身
        assert!(t.exe().is_file());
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

    /// 正式的檢查搭配真正的 Program Files：一般安裝可信；執行檔、它會載入的檔案、
    /// 所在資料夾或上層開放給 Users 修改後都要拒絕，恢復後又可信。
    /// CI 一定會執行，沒有權限就算失敗。本機要在系統管理員終端機執行：
    /// `cargo test --lib program_files_is_trusted -- --ignored`
    #[test]
    #[cfg_attr(
        not(ci),
        ignore = "需要系統管理員權限才能寫入 Program Files；CI 會執行"
    )]
    fn program_files_is_trusted_until_users_may_modify_it() {
        let name = format!("rdswitch-trust-test-{}", std::process::id());
        let base = super::super::known_folder(&super::super::FOLDERID_PROGRAM_FILES)
            .unwrap()
            .join(name);
        let t = Fixture::create(&base).unwrap_or_else(|e| {
            panic!(
                "無法建立 {}，這個測試需要系統管理員權限：{e}",
                base.display()
            )
        });
        let mut targets = t.add_loaded_files();
        targets.extend([t.exe(), t.folder(), t.0.clone()]);
        let users = "*S-1-5-32-545";
        let grant = format!("{users}:M");
        let allow_users = |target: &Path| {
            run(
                "icacls",
                &[target.as_ref(), "/grant".as_ref(), grant.as_ref()],
            );
        };
        allow_users(&t.folder().join("readme.txt")); // 不會被載入，不影響結果
        verify(&t.exe()).unwrap();
        for target in targets {
            allow_users(&target);
            let e = verify(&t.exe()).unwrap_err();
            assert_eq!(e.path, target);
            assert!(
                matches!(&e.reason, Reason::Acl(Violation::Writable { sid, .. }) if sid == "S-1-5-32-545"),
                "{e:?}"
            );
            run(
                "icacls",
                &[target.as_ref(), "/remove:g".as_ref(), users.as_ref()],
            );
            verify(&t.exe()).unwrap();
        }
    }
}
