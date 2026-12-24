//! 把已驗證簽章的安裝檔放到只有系統管理員可寫入的資料夾，再從那裡啟動。
//!
//! 本程式以系統管理員身分執行。更新外掛自己的安裝步驟有兩個可被一般權限行程利用的地方，
//! 所以只用外掛下載與驗證，安裝由這裡處理：
//! - 外掛把驗證過的內容寫到使用者可寫的 %TEMP% 再執行，執行前可以被掉包。
//! - 外掛以 ShellExecuteW 開啟安裝檔，會查詢使用者可改寫的 HKCU 檔案關聯；
//!   這裡以絕對路徑直接建立行程，不經過 shell。
//!
//! 安裝程式自己也會把外掛 DLL 等檔案解壓到 %TEMP% 再載入，所以啟動時只在它的環境裡把
//! TEMP、TMP 指向同樣受保護的子資料夾；原值另外傳入，由安裝掛鉤（windows/hooks.nsh）
//! 在重新啟動本程式之前還原。重新啟動也由掛鉤直接建立行程，理由與上面的 ShellExecuteW 相同。
//!
//! 任何一步失敗都中止更新，沒有退回使用者 %TEMP% 的路徑。

use super::winexetrust::{self, TrustedFolder, Untrusted};
use super::{securefs, winacl};
use std::ffi::{OsStr, OsString};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf, Prefix};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Duration;

/// 暫存資料夾的名稱。放在 Program Files 底下，一般使用者無法事先建立或寫入；
/// 不放在本程式的安裝資料夾內，避免解除安裝時因資料夾不是空的而留下。
const FOLDER_NAME: &str = "rdswitch-update";

/// 固定檔名：資料夾只有系統管理員可寫入，不需要靠亂數避免被猜到；
/// 上一個安裝程式還在執行時會刪不掉而中止，也避免同時執行兩個。
const INSTALLER_NAME: &str = "rdswitch-setup.exe";

/// 安裝程式專用的暫存子資料夾。
const TEMP_NAME: &str = "temp";

/// 要改向的環境變數，以及把原值交給安裝掛鉤的變數。名稱是與 windows/hooks.nsh 的約定。
const TEMP_VARS: [(&str, &str); 2] = [
    ("TEMP", "RDSWITCH_RESTORE_TEMP"),
    ("TMP", "RDSWITCH_RESTORE_TMP"),
];

/// 原值的長度上限（UTF-16 單位）。GetTempPath 本來就不支援更長的路徑，
/// 也確保不會超過安裝程式的字串緩衝區（1024）而被截斷。
const MAX_TEMP_LEN: usize = 260;

#[derive(Debug)]
pub enum StageError {
    /// 無法在安全的位置準備好安裝檔。
    Prepare(io::Error),
    Launch(io::Error),
}

/// 準備好、可以啟動的安裝檔。
pub struct Staged {
    pub installer: PathBuf,
    /// 安裝程式專用的暫存資料夾，權限要求與安裝檔的資料夾相同。
    pub temp: PathBuf,
}

/// 本程式目前的 TEMP、TMP（順序同 `TEMP_VARS`），安裝後要還原；空字串代表沒有設定。
#[derive(Debug, PartialEq)]
pub struct OriginalTemp([String; 2]);

impl OriginalTemp {
    /// 以 `var` 讀取環境變數。值不正確時回傳該變數的名稱。
    pub fn read(var: &dyn Fn(&str) -> Option<OsString>) -> Result<Self, &'static str> {
        let value = |name| match var(name) {
            None => Ok(String::new()),
            Some(v) if v.is_empty() => Ok(String::new()),
            Some(v) => temp_path(&v).map(str::to_owned).ok_or(name),
        };
        let [(temp, _), (tmp, _)] = TEMP_VARS;
        Ok(Self([value(temp)?, value(tmp)?]))
    }
}

/// 只接受磁碟或網路共用的絕對路徑，且不含路徑不允許的字元。
fn temp_path(value: &OsStr) -> Option<&str> {
    let s = value.to_str()?;
    let mut parts = Path::new(s).components();
    let absolute = matches!(
        parts.next(),
        Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_) | Prefix::UNC(..))
    ) && parts.next() == Some(Component::RootDir);
    let clean = !s
        .chars()
        .any(|c| c.is_control() || matches!(c, '"' | '<' | '>' | '|' | '?' | '*'));
    (absolute && clean && s.encode_utf16().count() <= MAX_TEMP_LEN).then_some(s)
}

/// 本程式的 TEMP 或 TMP 是否位於 `dir` 之內；是的話回傳變數名稱。
///
/// 正常情況下安裝掛鉤已經還原。還原失敗時，`dir` 裡的暫存資料夾就是本程式正在使用的，
/// 不可清除，也不可當成原值再交給下一個安裝程式。
pub fn temp_inside(dir: &Path, var: &dyn Fn(&str) -> Option<OsString>) -> Option<&'static str> {
    TEMP_VARS
        .iter()
        .map(|(name, _)| *name)
        .find(|name| var(name).is_some_and(|v| !v.is_empty() && is_inside(Path::new(&v), dir)))
}

/// 先比對字面（路徑可能還不存在），再比對真正的位置（8.3 短檔名、連結、`..`）。
/// Windows 的路徑不分大小寫。
fn is_inside(path: &Path, dir: &Path) -> bool {
    let lower = |p: &Path| PathBuf::from(p.to_string_lossy().to_lowercase());
    if lower(path).starts_with(lower(dir)) {
        return true;
    }
    let Ok(dir) = fs::canonicalize(dir) else {
        return false; // 資料夾不存在，裡面沒有使用中的東西
    };
    // 路徑本身可能已被刪除，改看最接近的上層
    path.ancestors()
        .find_map(|p| fs::canonicalize(p).ok())
        .is_some_and(|p| p.starts_with(&dir))
}

/// 暫存資料夾的位置（可能還沒建立）。上層資料夾與經過的連結都已檢查並持有，`Stage` 借用它，
/// 所以從準備到啟動安裝程式為止，它們都無法被改名或刪除。
///
/// 本程式結束後就不再持有，安裝程式仍從這裡載入檔案；因此上層的權限也必須正確，
/// 不能只靠持有：非管理員若能把上層改名，就能在那之後整個換掉。
pub struct Location {
    dir: PathBuf,
    _parent: TrustedFolder,
}

impl Location {
    /// `parent` 可以是連結或經過連結（例如 Program Files 被移到其他磁碟），規則見 `winexetrust`；
    /// 之後一律使用檢查過的實際位置。資料夾正由其他程式使用時的重試與啟動時的檢查相同。
    pub fn in_folder(parent: &Path) -> Result<Self, Untrusted> {
        Self::checked(&|| winexetrust::verify_folder(parent), &thread::sleep)
    }

    /// 檢查與等待由呼叫端注入（測試用）。
    fn checked(
        verify: &dyn Fn() -> Result<TrustedFolder, Untrusted>,
        wait: &dyn Fn(Duration),
    ) -> Result<Self, Untrusted> {
        winexetrust::retry_while_in_use(verify, wait).map(Self::new)
    }

    fn new(parent: TrustedFolder) -> Self {
        Self {
            dir: parent.path().join(FOLDER_NAME),
            _parent: parent,
        }
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

/// `parent` 底下是否有暫存資料夾。只用來略過不需要的清除，不是安全檢查。
pub fn has_leftovers(parent: &Path) -> io::Result<bool> {
    exists(&parent.join(FOLDER_NAME))
}

/// 安裝檔的暫存位置。安全檢查由外部注入，方便在一般權限下測試。
pub struct Stage<'a> {
    dir: &'a Path,
    verify: &'a dyn Fn(&File) -> io::Result<()>,
}

impl<'a> Stage<'a> {
    pub fn new(location: &'a Location) -> Self {
        Self {
            dir: location.dir(),
            verify: &winacl::verify_admin_only,
        }
    }

    /// 寫入安裝檔並以 `launch` 啟動。失敗時清除已寫入的檔案。
    pub fn run(
        &self,
        installer: &[u8],
        launch: &mut dyn FnMut(&Staged) -> io::Result<()>,
    ) -> Result<(), StageError> {
        // 兩個資料夾都持有到啟動之後：期間它們與其上層都無法被改名或換成 junction
        let dir = self.open(self.dir).map_err(StageError::Prepare)?;
        let result = self
            .write(&dir, installer)
            .map_err(StageError::Prepare)
            .and_then(|(staged, _temp)| launch(&staged).map_err(StageError::Launch));
        if result.is_err() {
            drop(dir);
            if let Err(e) = self.clean() {
                crate::logging::warn("updater", &format!("清除更新安裝檔失敗：{e}"));
            }
        }
        result
    }

    /// 移除先前留下的安裝檔、暫存子資料夾與資料夾；沒有東西可清時不建立任何東西。
    pub fn clean(&self) -> io::Result<()> {
        if !exists(self.dir)? {
            return Ok(());
        }
        let dir = self.open(self.dir)?;
        self.remove_leftovers(&dir)?;
        drop(dir);
        fs::remove_dir(self.dir)
    }

    /// 建立（或開啟既有的）資料夾並確認只有系統管理員可寫入。
    fn open(&self, path: &Path) -> io::Result<securefs::SecureDir> {
        let dir = securefs::prepare_private_dir(path, true)?;
        if let Err(e) = (self.verify)(dir.handle()) {
            drop(dir);
            // 只會移除空資料夾；失敗不影響結果，原因已經要回報
            let _ = fs::remove_dir(path);
            return Err(e);
        }
        Ok(dir)
    }

    /// 回傳的 `SecureDir` 是暫存子資料夾，呼叫端必須持有到啟動之後。
    fn write(
        &self,
        dir: &securefs::SecureDir,
        installer: &[u8],
    ) -> io::Result<(Staged, securefs::SecureDir)> {
        self.remove_leftovers(dir)?;
        // 安裝程式會優先從自己的資料夾載入 DLL，不接受來路不明的檔案
        if let Some(entry) = fs::read_dir(self.dir)?.next() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("unexpected file: {}", entry?.path().display()),
            ));
        }
        let staged = Staged {
            installer: self.dir.join(INSTALLER_NAME),
            temp: self.dir.join(TEMP_NAME),
        };
        let temp = self.open(&staged.temp)?;
        let mut file = dir.create_private_file(INSTALLER_NAME)?;
        // 寫入前先確認：擁有者或權限不對時，內容寫進去之後仍可能被改掉
        (self.verify)(&file)?;
        file.write_all(installer)?;
        file.sync_all()?;
        Ok((staged, temp))
    }

    /// 只移除自己建立的兩個項目，其他檔案一律不動。
    /// 先刪安裝檔：刪不掉代表安裝程式還在執行，它的暫存資料夾也不能動。
    fn remove_leftovers(&self, dir: &securefs::SecureDir) -> io::Result<()> {
        match dir.remove_file(INSTALLER_NAME) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            other => other?,
        }
        let temp = self.dir.join(TEMP_NAME);
        if !exists(&temp)? {
            return Ok(());
        }
        // 確認是真正的資料夾（不是 junction 或檔案）且權限正確，才遞迴刪除；
        // 上層仍由 `dir` 持有，remove_dir_all 本身也不會跟著裡面的連結走
        drop(self.open(&temp)?);
        fs::remove_dir_all(&temp)
    }
}

/// 路徑本身是否存在（不跟隨連結）。
fn exists(path: &Path) -> io::Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// 啟動安裝程式的指令。參數與更新外掛的 passive 模式相同（Tauri NSIS 範本的約定）：
/// `/P` 只顯示進度、`/UPDATE` 更新、`/R` 完成後重新啟動本程式、`/ARGS` 之後是重新啟動的參數。
///
/// TEMP、TMP 只在安裝程式的環境裡改向，本程式自己的環境不變。
pub fn installer_command(
    staged: &Staged,
    original: &OriginalTemp,
    start_minimized: bool,
) -> Command {
    let mut c = Command::new(&staged.installer);
    c.args(["/P", "/UPDATE", "/R", "/ARGS"]);
    if start_minimized {
        c.arg("--minimized");
    }
    // 不沿用本程式的工作目錄，它可能是使用者可寫入的位置
    if let Some(dir) = staged.installer.parent() {
        c.current_dir(dir);
    }
    for ((name, restore), value) in TEMP_VARS.iter().zip(&original.0) {
        c.env(name, &staged.temp).env(restore, value);
    }
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::os::windows::fs::OpenOptionsExt;

    const DATA: &[u8] = b"verified installer";

    /// 測試用的資料夾：放在暫存目錄下，尚未建立。
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            let name = format!("rds-winupdate-{tag}-{}", std::process::id());
            let base = std::env::temp_dir().join(name);
            let _ = fs::remove_dir_all(&base);
            fs::create_dir_all(&base).unwrap();
            Self(base)
        }

        fn stage(&self) -> PathBuf {
            self.0.join("stage")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn accept(_: &File) -> io::Result<()> {
        Ok(())
    }

    fn accepting(dir: &Path) -> Stage<'_> {
        Stage {
            dir,
            verify: &accept,
        }
    }

    fn must_not_launch(staged: &Staged) -> io::Result<()> {
        panic!("不應該啟動 {}", staged.installer.display());
    }

    fn junction(link: &Path, target: &Path) {
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([link, target])
            .output()
            .unwrap();
        assert!(made.status.success(), "建立 junction 失敗");
    }

    fn original(temp: &str, tmp: &str) -> OriginalTemp {
        OriginalTemp([temp.into(), tmp.into()])
    }

    #[test]
    fn launches_the_verified_bytes_and_cleans_up_afterwards() {
        let t = TestDir::new("ok");
        let dir = t.stage();
        let stage = accepting(&dir);
        let mut launched = None;
        stage
            .run(DATA, &mut |staged| {
                assert_eq!(fs::read(&staged.installer)?, DATA);
                assert_eq!(staged.temp, dir.join(TEMP_NAME));
                assert_eq!(fs::read_dir(&staged.temp)?.count(), 0);
                // 啟動期間兩個資料夾都不能被換掉
                assert!(fs::rename(&dir, t.0.join("moved")).is_err());
                assert!(fs::rename(&staged.temp, t.0.join("moved")).is_err());
                launched = Some(staged.installer.clone());
                Ok(())
            })
            .unwrap();
        assert_eq!(launched, Some(dir.join(INSTALLER_NAME)));
        assert!(dir.join(INSTALLER_NAME).exists(), "安裝程式執行中，要留著");
        // 安裝程式當掉時會留下的檔案
        fs::create_dir(dir.join(TEMP_NAME).join("nsa1.tmp")).unwrap();
        fs::write(dir.join(TEMP_NAME).join("nsa1.tmp/System.dll"), b"x").unwrap();

        stage.clean().unwrap();
        assert!(!dir.exists());
        stage.clean().unwrap(); // 沒有東西可清也不是錯誤
        assert!(!dir.exists(), "清除時不可建立資料夾");
    }

    /// 正式的檢查搭配使用者可寫入的位置：必須中止，不可啟動，也不留下檔案。
    #[test]
    fn a_user_writable_location_is_refused() {
        let t = TestDir::new("writable");
        let dir = t.stage();
        let stage = Stage {
            dir: &dir,
            verify: &winacl::verify_admin_only,
        };
        let e = stage.run(DATA, &mut must_not_launch).unwrap_err();
        assert!(
            matches!(&e, StageError::Prepare(e) if e.kind() == io::ErrorKind::PermissionDenied),
            "{e:?}"
        );
        assert!(!dir.exists());
    }

    /// 資料夾安全但新檔案的擁有者或權限不對：不可寫入內容，也不可啟動。
    #[test]
    fn an_unsafe_new_file_is_refused() {
        let t = TestDir::new("file");
        let dir = t.stage();
        let stage = Stage {
            dir: &dir,
            verify: &|f| {
                if f.metadata()?.is_dir() {
                    return Ok(());
                }
                assert_eq!(f.metadata()?.len(), 0, "檢查之前不可寫入內容");
                Err(io::ErrorKind::PermissionDenied.into())
            },
        };
        let e = stage.run(DATA, &mut must_not_launch).unwrap_err();
        assert!(matches!(e, StageError::Prepare(_)), "{e:?}");
        assert!(!dir.exists());
    }

    #[test]
    fn a_junction_is_refused_and_its_target_is_untouched() {
        let t = TestDir::new("junction");
        let dir = t.stage();
        let target = t.0.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join(INSTALLER_NAME), b"other").unwrap();
        junction(&dir, &target);

        let stage = accepting(&dir);
        assert!(stage.run(DATA, &mut must_not_launch).is_err());
        assert!(stage.clean().is_err());
        assert_eq!(fs::read(target.join(INSTALLER_NAME)).unwrap(), b"other");
        fs::remove_dir(&dir).unwrap();
    }

    /// 暫存子資料夾被換成 junction：不可啟動，清除時也不可動到它指向的內容。
    #[test]
    fn a_junction_as_the_temp_directory_is_refused_and_its_target_is_untouched() {
        let t = TestDir::new("temp-junction");
        let dir = t.stage();
        let target = t.0.join("target");
        fs::create_dir(&dir).unwrap();
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep.txt"), b"keep").unwrap();
        junction(&dir.join(TEMP_NAME), &target);

        let stage = accepting(&dir);
        let e = stage.run(DATA, &mut must_not_launch).unwrap_err();
        assert!(matches!(e, StageError::Prepare(_)), "{e:?}");
        assert!(stage.clean().is_err());
        assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"keep");
        fs::remove_dir(dir.join(TEMP_NAME)).unwrap();
    }

    /// 暫存子資料夾裡面的連結只移除連結本身，不跟著刪除它指向的內容。
    #[test]
    fn links_inside_the_temp_directory_are_removed_without_following_them() {
        let t = TestDir::new("temp-link");
        let dir = t.stage();
        let target = t.0.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("keep.txt"), b"keep").unwrap();
        fs::create_dir_all(dir.join(TEMP_NAME)).unwrap();
        junction(&dir.join(TEMP_NAME).join("link"), &target);

        accepting(&dir).clean().unwrap();
        assert!(!dir.exists());
        assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"keep");
    }

    /// 暫存子資料夾的擁有者或權限不對：不可寫入安裝檔，也不可啟動；既有的內容不刪除。
    #[test]
    fn an_unsafe_temp_directory_is_refused() {
        let t = TestDir::new("temp-acl");
        let dir = t.stage();
        let checked = std::cell::Cell::new(0);
        let stage = Stage {
            dir: &dir,
            verify: &|f| {
                assert!(f.metadata()?.is_dir(), "不應該建立安裝檔");
                checked.set(checked.get() + 1);
                // 第一個是外層資料夾，其餘是暫存子資料夾；失敗後的清除會再檢查外層
                if checked.get() == 2 {
                    Err(io::ErrorKind::PermissionDenied.into())
                } else {
                    Ok(())
                }
            },
        };
        let e = stage.run(DATA, &mut must_not_launch).unwrap_err();
        assert!(matches!(e, StageError::Prepare(_)), "{e:?}");
        assert!(!dir.exists());

        fs::create_dir_all(dir.join(TEMP_NAME)).unwrap();
        fs::write(dir.join(TEMP_NAME).join("other.txt"), b"other").unwrap();
        checked.set(0);
        assert!(stage.clean().is_err());
        assert!(dir.join(TEMP_NAME).join("other.txt").exists());
    }

    #[test]
    fn a_file_in_place_of_the_temp_directory_is_refused_and_kept() {
        let t = TestDir::new("temp-file");
        let dir = t.stage();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join(TEMP_NAME), b"other").unwrap();
        let stage = accepting(&dir);
        assert!(stage.run(DATA, &mut must_not_launch).is_err());
        assert!(stage.clean().is_err());
        assert_eq!(fs::read(dir.join(TEMP_NAME)).unwrap(), b"other");
    }

    #[test]
    fn unexpected_files_next_to_the_installer_are_refused() {
        let t = TestDir::new("planted");
        let dir = t.stage();
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("version.dll"), b"planted").unwrap();
        let e = accepting(&dir).run(DATA, &mut must_not_launch).unwrap_err();
        assert!(matches!(e, StageError::Prepare(_)), "{e:?}");
        assert!(!dir.join(INSTALLER_NAME).exists());
    }

    #[test]
    fn a_failed_launch_is_reported_and_cleaned_up() {
        let t = TestDir::new("launch");
        let dir = t.stage();
        let e = accepting(&dir)
            .run(DATA, &mut |_| Err(io::ErrorKind::NotFound.into()))
            .unwrap_err();
        assert!(matches!(e, StageError::Launch(_)), "{e:?}");
        assert!(!dir.exists());
    }

    #[test]
    fn a_leftover_is_replaced_but_a_busy_one_stops_the_update() {
        let t = TestDir::new("leftover");
        let dir = t.stage();
        let in_use = dir.join(TEMP_NAME).join("in-use.dll");
        fs::create_dir_all(dir.join(TEMP_NAME)).unwrap();
        fs::write(&in_use, b"x").unwrap();
        let file = dir.join(INSTALLER_NAME);
        fs::write(&file, b"old").unwrap();
        let stage = accepting(&dir);

        // 不允許刪除的開啟方式，等同安裝程式仍在執行
        let busy = fs::OpenOptions::new()
            .read(true)
            .share_mode(0x1) // FILE_SHARE_READ
            .open(&file)
            .unwrap();
        assert!(stage.run(DATA, &mut must_not_launch).is_err());
        assert!(stage.clean().is_err());
        assert_eq!(fs::read(&file).unwrap(), b"old");
        assert!(in_use.exists(), "安裝程式還在執行，不可清掉它的暫存檔");
        drop(busy);

        stage
            .run(DATA, &mut |staged| {
                assert_eq!(fs::read(&staged.installer)?, DATA);
                assert!(!in_use.exists(), "暫存資料夾必須是空的");
                Ok(())
            })
            .unwrap();
        stage.clean().unwrap();
        assert!(!dir.exists());
    }

    /// 真的有行程從安裝檔執行中：清除必須失敗，且不可動到它的暫存檔。
    #[test]
    fn a_running_installer_keeps_its_temp_directory() {
        let t = TestDir::new("running");
        let dir = t.stage();
        let ping = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("ping.exe");
        let stage = accepting(&dir);
        let mut child = None;
        stage
            .run(&fs::read(ping).unwrap(), &mut |staged| {
                child = Some(
                    Command::new(&staged.installer)
                        .args(["-n", "60", "127.0.0.1"])
                        .stdout(Stdio::null())
                        .spawn()?,
                );
                Ok(())
            })
            .unwrap();
        let mut child = child.unwrap();
        let in_use = dir.join(TEMP_NAME).join("System.dll");
        fs::write(&in_use, b"x").unwrap();

        let cleaned = stage.clean();
        let rerun = stage.run(DATA, &mut |_| Ok(()));
        let running = child.try_wait().unwrap().is_none();
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(running, "檢查期間行程必須還在執行");
        assert!(cleaned.is_err());
        assert!(matches!(rerun, Err(StageError::Prepare(_))), "{rerun:?}");
        assert!(in_use.exists());

        stage.clean().unwrap();
        assert!(!dir.exists());
    }

    #[test]
    fn own_temp_inside_the_staging_directory_is_detected() {
        let t = TestDir::new("own-temp");
        let dir = t.stage();
        let temp = dir.join(TEMP_NAME);
        let check = |temp: Option<&Path>, tmp: Option<&Path>| {
            temp_inside(&dir, &|name| match name {
                "TEMP" => temp.map(Into::into),
                "TMP" => tmp.map(Into::into),
                other => panic!("不應該讀取 {other}"),
            })
        };
        let outside = t.0.join("stage-other");
        let upper = PathBuf::from(temp.to_str().unwrap().to_uppercase());
        // 資料夾不存在時只比對字面
        assert_eq!(check(Some(&outside), None), None);
        assert_eq!(check(Some(&upper), None), Some("TEMP"));

        fs::create_dir_all(&temp).unwrap();
        fs::create_dir(&outside).unwrap();
        let link = t.0.join("link");
        junction(&link, &temp);
        assert_eq!(check(None, None), None);
        assert_eq!(check(Some(Path::new("")), Some(&outside)), None);
        assert_eq!(check(Some(&t.0), Some(&outside)), None);
        assert_eq!(check(Some(&outside), Some(&temp)), Some("TMP"));
        assert_eq!(check(Some(&dir), None), Some("TEMP"));
        assert_eq!(check(Some(&link), None), Some("TEMP"));
        assert_eq!(check(Some(&link.join("deleted")), None), Some("TEMP"));
        let dotted = outside.join("..").join("stage").join(TEMP_NAME);
        assert_eq!(check(Some(&dotted), None), Some("TEMP"));
    }

    /// 真的從暫存位置建立行程（用系統內建、只印出主機名稱的 hostname.exe 代替安裝檔）。
    #[test]
    fn the_staged_file_can_be_started_while_the_directory_is_held() {
        let t = TestDir::new("spawn");
        let dir = t.stage();
        let hostname = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32")
            .join("hostname.exe");
        let stage = accepting(&dir);
        let mut child = None;
        stage
            .run(&fs::read(hostname).unwrap(), &mut |staged| {
                child = Some(installer_command(staged, &original("", ""), true).spawn()?);
                Ok(())
            })
            .unwrap();
        child.unwrap().wait().unwrap();
        stage.clean().unwrap();
        assert!(!dir.exists());
    }

    /// 上層資料夾是連結（例如 Program Files 被移到其他磁碟）：在實際位置準備並啟動，
    /// 到啟動為止連結與實際位置都不能被換掉。
    #[test]
    fn a_linked_parent_is_resolved_and_held_until_the_launch() {
        let t = TestDir::new("linked");
        let base = securefs::long_path(&t.0).unwrap();
        let (real, link) = (base.join("real"), base.join("link"));
        fs::create_dir(&real).unwrap();
        junction(&link, &real);
        assert!(!has_leftovers(&link).unwrap());

        let parent = winexetrust::verify_folder_with(&link, &|_, _| Ok(())).unwrap();
        let location = Location::new(parent);
        let dir = real.join(FOLDER_NAME);
        assert_eq!(location.dir(), dir);
        let stage = Stage {
            verify: &accept,
            ..Stage::new(&location)
        };
        let mut launched = false;
        stage
            .run(DATA, &mut |staged| {
                assert_eq!(staged.installer, dir.join(INSTALLER_NAME));
                assert_eq!(staged.temp, dir.join(TEMP_NAME));
                assert_eq!(fs::read(&staged.installer)?, DATA);
                assert!(fs::remove_dir(&link).is_err());
                assert!(fs::rename(&link, base.join("moved")).is_err());
                assert!(fs::rename(&real, base.join("moved")).is_err());
                launched = true;
                Ok(())
            })
            .unwrap();
        assert!(launched);
        assert!(has_leftovers(&link).unwrap());
        stage.clean().unwrap();
        assert!(!has_leftovers(&link).unwrap());
        drop(location);
        fs::remove_dir(&link).unwrap(); // 只移除 junction 本身
        assert!(real.is_dir());
    }

    /// 以允許刪除的存取權開啟資料夾；持有期間，檢查位置時會遇到共用衝突。
    fn occupy(dir: &Path) -> File {
        const DELETE: u32 = 0x0001_0000;
        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
        fs::OpenOptions::new()
            .access_mode(DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)
            .unwrap()
    }

    #[test]
    fn a_parent_in_use_is_checked_again_until_it_is_free() {
        let t = TestDir::new("busy");
        let parent = securefs::long_path(&t.0).unwrap();
        let other = RefCell::new(Some(occupy(&parent)));
        let waits = Cell::new(0);
        let location = Location::checked(
            &|| winexetrust::verify_folder_with(&parent, &|_, _| Ok(())),
            &|_| {
                waits.set(waits.get() + 1);
                drop(other.borrow_mut().take()); // 另一個程式用完了
            },
        )
        .unwrap();
        assert_eq!(location.dir(), parent.join(FOLDER_NAME));
        assert_eq!(waits.get(), 1);
    }

    #[test]
    fn a_parent_that_stays_in_use_is_refused() {
        let t = TestDir::new("stays-busy");
        let parent = securefs::long_path(&t.0).unwrap();
        let _other = occupy(&parent);
        let waits = Cell::new(0);
        let refused = Location::checked(
            &|| winexetrust::verify_folder_with(&parent, &|_, _| Ok(())),
            &|_| waits.set(waits.get() + 1),
        )
        .err()
        .unwrap();
        assert!(refused.in_use(), "{refused:?}");
        assert_eq!(refused.path, parent);
        assert!(waits.get() > 0);
    }

    /// 正式的檢查：一般使用者能更改上層資料夾時，不論有沒有經過連結都拒絕，也不建立任何東西。
    #[test]
    fn a_parent_that_users_may_change_is_refused() {
        let t = TestDir::new("parent");
        let (real, link) = (t.0.join("real"), t.0.join("link"));
        fs::create_dir(&real).unwrap();
        junction(&link, &real);
        for parent in [&real, &link] {
            assert!(Location::in_folder(parent).is_err());
            assert!(!has_leftovers(parent).unwrap());
        }
        fs::remove_dir(&link).unwrap();
    }

    /// 正式的位置與正式的檢查，但不啟動任何東西。以管理員執行（CI）時必須準備成功，
    /// 上層是連結時也一樣；連結開放給一般使用者更改後就拒絕。
    /// 以一般權限執行時必須在啟動前就失敗。各種情況都不留下檔案。
    #[test]
    fn program_files_is_accepted_when_elevated_and_never_falls_back() {
        let program_files = PathBuf::from(std::env::var_os("ProgramFiles").unwrap());
        let base = program_files.join(format!("rdswitch-update-test-{}", std::process::id()));
        let elevated = match fs::create_dir(&base) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => false,
            Err(e) => panic!("{e}"),
        };
        let prepare = |parent: &Path| {
            let location = Location::in_folder(parent).unwrap();
            let mut launched = false;
            let e = Stage::new(&location)
                .run(DATA, &mut |staged| {
                    assert!(staged.installer.starts_with(&program_files));
                    assert!(staged.temp.starts_with(&program_files));
                    launched = true;
                    Err(io::ErrorKind::Other.into())
                })
                .unwrap_err();
            assert_eq!(launched, elevated, "{e:?}");
            assert_eq!(matches!(e, StageError::Launch(_)), elevated, "{e:?}");
            assert!(!has_leftovers(parent).unwrap());
        };
        if !elevated {
            return prepare(&program_files);
        }
        let real = base.join("real");
        let link = base.join("link");
        fs::create_dir(&real).unwrap();
        junction(&link, &real);
        prepare(&real);
        prepare(&link);
        let granted = Command::new("icacls")
            .arg(&link)
            .args(["/grant", "*S-1-5-32-545:M", "/L"])
            .output()
            .unwrap();
        assert!(granted.status.success(), "{granted:?}");
        let refused = Location::in_folder(&link).err().map(|e| e.path);
        assert_eq!(refused, Some(link.clone()));
        fs::remove_dir(&link).unwrap();
        fs::remove_dir_all(&base).unwrap();
    }

    fn staged() -> Staged {
        Staged {
            installer: r"C:\x\setup.exe".into(),
            temp: r"C:\x\temp".into(),
        }
    }

    #[test]
    fn installer_arguments_match_the_updater_contract() {
        let args = |minimized| {
            installer_command(&staged(), &original("", ""), minimized)
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(args(false), ["/P", "/UPDATE", "/R", "/ARGS"]);
        assert_eq!(args(true), ["/P", "/UPDATE", "/R", "/ARGS", "--minimized"]);
    }

    /// 只有安裝程式的環境改向；沒有設定的變數以空字串傳遞，掛鉤才知道要移除。
    #[test]
    fn only_the_installer_gets_the_redirected_temp() {
        let before = [std::env::var_os("TEMP"), std::env::var_os("TMP")];
        let c = installer_command(&staged(), &original(r"C:\Users\a b\Temp", ""), false);
        let envs: std::collections::BTreeMap<_, _> = c
            .get_envs()
            .map(|(k, v)| (k.to_str().unwrap(), v.unwrap().to_str().unwrap()))
            .collect();
        let expected = std::collections::BTreeMap::from([
            ("TEMP", r"C:\x\temp"),
            ("TMP", r"C:\x\temp"),
            ("RDSWITCH_RESTORE_TEMP", r"C:\Users\a b\Temp"),
            ("RDSWITCH_RESTORE_TMP", ""),
        ]);
        assert_eq!(envs, expected);
        assert_eq!(before, [std::env::var_os("TEMP"), std::env::var_os("TMP")]);
    }

    /// 真的建立子行程，確認改向與原值都傳得到（空字串也要存在）。
    #[test]
    fn the_child_process_sees_the_redirected_and_original_values() {
        let cmd = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        let source = installer_command(&staged(), &original(r"C:\T%TEMP%", ""), false);
        let mut c = Command::new(cmd);
        c.args(["/d", "/c", "set"]);
        for (k, v) in source.get_envs() {
            c.env(k, v.unwrap());
        }
        let out = String::from_utf8_lossy(&c.output().unwrap().stdout).into_owned();
        let has = |line: &str| out.lines().any(|l| l.trim_end().eq_ignore_ascii_case(line));
        assert!(has(r"TEMP=C:\x\temp"));
        assert!(has(r"TMP=C:\x\temp"));
        assert!(has(r"RDSWITCH_RESTORE_TEMP=C:\T%TEMP%"));
        assert!(has("RDSWITCH_RESTORE_TMP="));
    }

    #[test]
    fn original_temp_accepts_paths_and_unset_values() {
        let read = |temp: Option<&str>, tmp: Option<&str>| {
            OriginalTemp::read(&|name| match name {
                "TEMP" => temp.map(Into::into),
                "TMP" => tmp.map(Into::into),
                other => panic!("不應該讀取 {other}"),
            })
        };
        assert_eq!(
            read(
                Some(r"C:\Users\王 小明\AppData\Local\Temp"),
                Some(r"D:\Temp\")
            ),
            Ok(original(
                r"C:\Users\王 小明\AppData\Local\Temp",
                r"D:\Temp\"
            ))
        );
        assert_eq!(
            read(Some(r"\\server\share\temp"), Some(r"C:\USERS\ME~1\Temp")),
            Ok(original(r"\\server\share\temp", r"C:\USERS\ME~1\Temp"))
        );
        assert_eq!(read(None, Some("")), Ok(original("", "")));
        // 哪一個變數有問題要說得出來
        assert_eq!(read(Some(r"C:\T"), Some("relative")), Err("TMP"));
        assert_eq!(read(Some("relative"), None), Err("TEMP"));
    }

    #[test]
    fn malformed_original_temp_is_refused() {
        use std::os::windows::ffi::OsStringExt;
        let long = format!(r"C:\{}", "a".repeat(MAX_TEMP_LEN - 3));
        assert!(temp_path(OsStr::new(&long)).is_some());
        for bad in [
            "temp",
            r"..\temp",
            r"\temp",
            "C:temp",
            r"%USERPROFILE%\Temp",
            r"\\?\C:\Temp",
            r"\\.\PhysicalDrive0",
            "C:\\Temp\"",
            "C:\\Temp\r\nX=1",
            "C:\\Temp\0",
            r"C:\Te|mp",
            r"C:\Te*mp",
            &format!("{long}a"),
        ] {
            assert_eq!(temp_path(OsStr::new(bad)), None, "{bad:?}");
        }
        // 不成對的代理字元無法完整傳給安裝程式
        let broken = OsString::from_wide(&[0x43, 0x3a, 0x5c, 0xd800]);
        assert_eq!(temp_path(&broken), None);
    }

    /// 掛鉤是獨立的 NSIS 檔案，編譯器不會檢查兩邊的約定，所以在這裡比對。
    #[test]
    fn the_installer_hook_restores_the_same_variables() {
        let code: Vec<&str> = include_str!("../../windows/hooks.nsh")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with(';'))
            .collect();
        let body = |name: &str| {
            let mut rest = code.iter().skip_while(|l| **l != format!("!macro {name}"));
            assert!(rest.next().is_some(), "缺少 {name}");
            rest.take_while(|l| **l != "!macroend")
                .copied()
                .collect::<Vec<_>>()
        };
        // 安裝完成，以及等不到操作鎖而取消更新時，都會重新啟動本程式
        for hook in ["NSIS_HOOK_POSTINSTALL", "NSIS_HOOK_PREINSTALL"] {
            let restarts = body(hook).contains(&"!insertmacro RDSWITCH_RESTART_APP");
            assert!(restarts, "{hook} 沒有重新啟動");
        }
        let restart = body("RDSWITCH_RESTART_APP");
        for (name, restore) in TEMP_VARS {
            assert_eq!(restore, format!("RDSWITCH_RESTORE_{name}"));
            let call = format!("!insertmacro RDSWITCH_RESTORE_ENV {name}");
            assert!(restart.contains(&call.as_str()), "沒有還原 {name}");
        }
        assert!(code.contains(&r#"ReadEnvStr $R9 "RDSWITCH_RESTORE_${NAME}""#));
        // 使用者可控制的原值不可展開到呼叫字串裡
        for line in code.iter().filter(|l| l.starts_with("System::Call")) {
            assert!(!line.replace("${NAME}", "").contains('$'), "{line}");
        }
    }

    /// 安裝程式已提升權限，啟動本程式不可經過 shell（會查詢使用者可改寫的 HKCU 檔案關聯）。
    #[test]
    fn the_installer_hook_starts_the_app_without_the_shell() {
        let code: Vec<&str> = include_str!("../../windows/hooks.nsh")
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty() && !l.starts_with(';'))
            .collect();
        let position = |line: &str| {
            code.iter()
                .position(|l| *l == line)
                .unwrap_or_else(|| panic!("缺少 {line}"))
        };
        for forbidden in ["ExecShell", "ShellExecute", "RunAsUser"] {
            assert!(!code.iter().any(|l| l.contains(forbidden)), "{forbidden}");
        }
        position(r#"Exec '"$INSTDIR\${MAINBINARYNAME}.exe" ${ARGS}'"#);
        position("!define /redef MUI_FINISHPAGE_RUN_FUNCTION RdswitchRunFromFinishPage");
        // 先還原環境，再停用範本的重新啟動，最後才啟動
        let restored = position("!insertmacro RDSWITCH_RESTORE_ENV TMP");
        let disabled = position(r#"StrCpy $CMDLINE """#);
        let started = position(r#"!insertmacro RDSWITCH_RUN_APP "$R9""#);
        assert!(restored < disabled && disabled < started);
    }
}
