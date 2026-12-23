//! 確認「要以系統管理員權限執行的檔案」只有系統管理員能更改。
//!
//! 本程式以系統管理員身分執行。它執行的檔案若能被一般權限的程式改寫或替換，
//! 就等於把系統管理員權限交給那個程式。依擁有者與 DACL 判斷，不看檔案放在哪個資料夾：
//! - 執行檔本身，以及它所在的資料夾（執行時會從那裡載入 DLL）：非管理員只能讀取與執行。
//! - 更上層的資料夾：非管理員可以新增項目，但不能改名、刪除或更改既有的項目。
//! - 磁碟根目錄：見 `OthersMay::VOLUME_ROOT`。
//! - 路徑上不得有 symlink、junction、掛載點或 subst 磁碟代號：連結本身可能被改指到別處。
//!
//! 避免「檢查後、執行前被替換」（TOCTOU）：由根目錄往下逐層開啟，檢查的是已開啟的 handle，
//! 而且持有到 `TrustedExe` 被丟棄為止。持有期間整條路徑都無法改名或刪除，執行檔也無法寫入；
//! 若已經有別的程式以可寫入或可刪除的方式開著，一開始就會開啟失敗。
//!
//! 任何一步查詢失敗都視為不可信（fail closed）。

use super::securefs;
use super::winacl::{self, AclError, OthersMay, Violation};
use std::fs::File;
use std::io;
use std::path::{Component, Path, PathBuf, Prefix};

/// 不可信的位置與原因。
#[derive(Debug)]
pub struct Untrusted {
    /// 有問題的那一層：執行檔本身或它的某一層上層資料夾。
    pub path: PathBuf,
    pub reason: Reason,
}

#[derive(Debug)]
pub enum Reason {
    /// 不是本機磁碟上的完整路徑（相對路徑、網路位置、含 `..` 等）。
    NotLocalPath,
    /// 經過連結、掛載點或對應的磁碟代號，實際位置不同。
    Redirected,
    /// 不是一般的檔案（執行檔）或資料夾（上層）。
    WrongType,
    /// 擁有者或 DACL 讓非管理員可以更改它。
    Acl(Violation),
    /// 無法查詢，因此無法確認。
    Unreadable(io::Error),
}

/// 已確認只有系統管理員能更改的執行檔。執行期間必須持有它，確認過的結果才會一直有效。
#[derive(Debug)]
pub struct TrustedExe {
    path: PathBuf,
    /// 整條路徑的 handle，由根目錄到執行檔。
    _held: Vec<File>,
}

impl TrustedExe {
    /// 確認過的路徑；要執行的必須是它，不是原本傳入的路徑。
    pub fn path(&self) -> &Path {
        &self.path
    }
}

/// 路徑中的一層與執行檔的關係，決定非管理員最多可以有哪些權限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Position {
    Exe,
    ExeFolder,
    Ancestor,
    VolumeRoot,
}

impl Position {
    /// `above`：在執行檔上方第幾層（0 是執行檔本身）。
    /// 執行檔直接放在根目錄時，根目錄就是它所在的資料夾，適用較嚴格的規則。
    fn of(level: &Path, above: usize) -> Self {
        match above {
            0 => Self::Exe,
            1 => Self::ExeFolder,
            _ if level.parent().is_none() => Self::VolumeRoot,
            _ => Self::Ancestor,
        }
    }

    fn others_may(self) -> OthersMay {
        match self {
            Self::Exe | Self::ExeFolder => OthersMay::READ,
            Self::Ancestor => OthersMay::ADD_ENTRIES,
            Self::VolumeRoot => OthersMay::VOLUME_ROOT,
        }
    }
}

/// 擁有者與 DACL 的檢查方式；由外部注入，讓其他規則可以在一般權限下測試。
type AclCheck<'a> = &'a dyn Fn(&File, OthersMay) -> Result<(), AclError>;

/// 確認 `path` 可以用系統管理員權限執行。只讀取檔案資訊，不執行也不修改任何東西。
pub fn verify(path: &Path) -> Result<TrustedExe, Untrusted> {
    verify_with(path, &winacl::verify)
}

fn verify_with(path: &Path, acl: AclCheck) -> Result<TrustedExe, Untrusted> {
    let untrusted = |path: &Path, reason| Untrusted {
        path: path.to_path_buf(),
        reason,
    };
    if !is_plain_local(path) {
        return Err(untrusted(path, Reason::NotLocalPath));
    }
    // 只展開 8.3 短檔名，不解析連結；之後每一層都會確認實際位置與這個路徑相同
    let path = securefs::long_path(path).map_err(|e| untrusted(path, Reason::Unreadable(e)))?;
    let levels: Vec<&Path> = path.ancestors().collect();
    // 由根目錄往下：上層確認並鎖住之後，下一層才開啟，開到的就不會是被換過的位置
    let held = levels
        .iter()
        .enumerate()
        .rev()
        .map(|(above, level)| {
            open_checked(level, Position::of(level, above), acl)
                .map_err(|reason| untrusted(level, reason))
        })
        .collect::<Result<Vec<_>, _>>()?;
    Ok(TrustedExe { path, _held: held })
}

fn open_checked(level: &Path, position: Position, acl: AclCheck) -> Result<File, Reason> {
    let is_exe = position == Position::Exe;
    let sharing = if is_exe {
        securefs::Sharing::ReadOnly
    } else {
        securefs::Sharing::ReadWrite
    };
    let file = securefs::open_in_place(level, sharing)
        .map_err(Reason::Unreadable)?
        .ok_or(Reason::Redirected)?;
    let kind = file.metadata().map_err(Reason::Unreadable)?.file_type();
    let expected = if is_exe {
        kind.is_file()
    } else {
        kind.is_dir()
    };
    if !expected {
        return Err(Reason::WrongType);
    }
    acl(&file, position.others_may()).map_err(|e| match e {
        AclError::Violation(v) => Reason::Acl(v),
        AclError::Query(e) => Reason::Unreadable(e),
    })?;
    Ok(file)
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
    use std::fs;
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
    }

    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn run(program: &str, args: &[&std::ffi::OsStr]) {
        let out = Command::new(program).args(args).output().unwrap();
        assert!(out.status.success(), "{program}: {out:?}");
    }

    /// 正式的檢查：系統資料夾裡的程式可信，確認後的路徑仍是同一個位置（大小寫以磁碟上的為準）。
    #[test]
    fn a_real_system_executable_is_trusted() {
        let exe = system_exe();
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
        assert_eq!(Position::of(root, 1), Position::ExeFolder);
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
        run(
            "cmd",
            &[
                "/c".as_ref(),
                "mklink".as_ref(),
                "/J".as_ref(),
                link.as_ref(),
                t.folder().as_ref(),
            ],
        );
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
        assert!(matches!(e.reason, Reason::Unreadable(_)), "{e:?}");
        assert_eq!(e.path, t.exe());
        drop(writer);
        verify_with(&t.exe(), &accept).unwrap();
    }

    /// 正式的檢查搭配真正的 Program Files。需要系統管理員權限才能建立檔案（CI），否則略過。
    /// 依序確認：一般安裝可信；執行檔、所在資料夾或上層開放給 Users 修改後都要拒絕。
    #[test]
    fn program_files_is_trusted_until_users_may_modify_it() {
        let name = format!("rdswitch-trust-test-{}", std::process::id());
        let base = super::super::known_folder(&super::super::FOLDERID_PROGRAM_FILES)
            .unwrap()
            .join(name);
        let t = match Fixture::create(&base) {
            Ok(t) => t,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                eprintln!("略過：需要系統管理員權限才能寫入 Program Files");
                return;
            }
            Err(e) => panic!("{e}"),
        };
        verify(&t.exe()).unwrap();
        for target in [t.exe(), t.folder(), t.0.clone()] {
            let users = "*S-1-5-32-545";
            let grant = format!("{users}:M");
            run(
                "icacls",
                &[target.as_ref(), "/grant".as_ref(), grant.as_ref()],
            );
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
