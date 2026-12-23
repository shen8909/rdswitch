//! 把已驗證簽章的安裝檔放到只有系統管理員可寫入的資料夾，再從那裡啟動。
//!
//! 本程式以系統管理員身分執行。更新外掛自己的安裝步驟有兩個可被一般權限行程利用的地方，
//! 所以只用外掛下載與驗證，安裝由這裡處理：
//! - 外掛把驗證過的內容寫到使用者可寫的 %TEMP% 再執行，執行前可以被掉包。
//! - 外掛以 ShellExecuteW 開啟安裝檔，會查詢使用者可改寫的 HKCU 檔案關聯；
//!   這裡以絕對路徑直接建立行程，不經過 shell。
//!
//! 任何一步失敗都中止更新，沒有退回 %TEMP% 的路徑。

use super::{securefs, winacl};
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// 固定檔名：資料夾只有系統管理員可寫入，不需要靠亂數避免被猜到；
/// 上一個安裝程式還在執行時會刪不掉而中止，也避免同時執行兩個。
const INSTALLER_NAME: &str = "rdswitch-setup.exe";

#[derive(Debug)]
pub enum StageError {
    /// 無法在安全的位置準備好安裝檔。
    Prepare(io::Error),
    Launch(io::Error),
}

/// 安裝檔的暫存位置。安全檢查由外部注入，方便在一般權限下測試。
pub struct Stage<'a> {
    dir: &'a Path,
    verify: &'a dyn Fn(&File) -> io::Result<()>,
}

impl<'a> Stage<'a> {
    pub fn new(dir: &'a Path) -> Self {
        Self {
            dir,
            verify: &winacl::verify_admin_only,
        }
    }

    /// 寫入安裝檔並以 `launch` 啟動。失敗時清除已寫入的檔案。
    pub fn run(
        &self,
        installer: &[u8],
        launch: &mut dyn FnMut(&Path) -> io::Result<()>,
    ) -> Result<(), StageError> {
        // 持有到啟動之後：期間資料夾與其上層都無法被改名或換成 junction
        let dir = self.open().map_err(StageError::Prepare)?;
        let result = self
            .write(&dir, installer)
            .map_err(StageError::Prepare)
            .and_then(|path| launch(&path).map_err(StageError::Launch));
        if result.is_err() {
            drop(dir);
            if let Err(e) = self.clean() {
                crate::logging::warn("updater", &format!("清除更新安裝檔失敗：{e}"));
            }
        }
        result
    }

    /// 移除先前留下的安裝檔與資料夾；沒有東西可清時不建立任何東西。
    pub fn clean(&self) -> io::Result<()> {
        match fs::symlink_metadata(self.dir) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            other => other?,
        };
        let dir = self.open()?;
        remove_installer(&dir)?;
        drop(dir);
        fs::remove_dir(self.dir)
    }

    fn open(&self) -> io::Result<securefs::SecureDir> {
        let dir = securefs::prepare_private_dir(self.dir, true)?;
        if let Err(e) = (self.verify)(dir.handle()) {
            drop(dir);
            // 只會移除空資料夾；失敗不影響結果，原因已經要回報
            let _ = fs::remove_dir(self.dir);
            return Err(e);
        }
        Ok(dir)
    }

    fn write(&self, dir: &securefs::SecureDir, installer: &[u8]) -> io::Result<PathBuf> {
        remove_installer(dir)?;
        // 安裝程式會優先從自己的資料夾載入 DLL，不接受來路不明的檔案
        if let Some(entry) = fs::read_dir(self.dir)?.next() {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("unexpected file: {}", entry?.path().display()),
            ));
        }
        let mut file = dir.create_private_file(INSTALLER_NAME)?;
        // 寫入前先確認：擁有者或權限不對時，內容寫進去之後仍可能被改掉
        (self.verify)(&file)?;
        file.write_all(installer)?;
        file.sync_all()?;
        Ok(self.dir.join(INSTALLER_NAME))
    }
}

fn remove_installer(dir: &securefs::SecureDir) -> io::Result<()> {
    match dir.remove_file(INSTALLER_NAME) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

/// 啟動安裝程式的指令。參數與更新外掛的 passive 模式相同（Tauri NSIS 範本的約定）：
/// `/P` 只顯示進度、`/UPDATE` 更新、`/R` 完成後重新啟動本程式、`/ARGS` 之後是重新啟動的參數。
pub fn installer_command(installer: &Path, start_minimized: bool) -> Command {
    let mut c = Command::new(installer);
    c.args(["/P", "/UPDATE", "/R", "/ARGS"]);
    if start_minimized {
        c.arg("--minimized");
    }
    // 不沿用本程式的工作目錄，它可能是使用者可寫入的位置
    if let Some(dir) = installer.parent() {
        c.current_dir(dir);
    }
    c.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    c
}

#[cfg(test)]
mod tests {
    use super::*;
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

    fn must_not_launch(p: &Path) -> io::Result<()> {
        panic!("不應該啟動 {}", p.display());
    }

    #[test]
    fn launches_the_verified_bytes_and_cleans_up_afterwards() {
        let t = TestDir::new("ok");
        let dir = t.stage();
        let stage = accepting(&dir);
        let mut launched = None;
        stage
            .run(DATA, &mut |p| {
                assert_eq!(fs::read(p)?, DATA);
                // 啟動期間資料夾不能被換掉
                assert!(fs::rename(&dir, t.0.join("moved")).is_err());
                launched = Some(p.to_path_buf());
                Ok(())
            })
            .unwrap();
        assert_eq!(launched, Some(dir.join(INSTALLER_NAME)));
        assert!(dir.join(INSTALLER_NAME).exists(), "安裝程式執行中，要留著");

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
        let e = Stage::new(&dir)
            .run(DATA, &mut must_not_launch)
            .unwrap_err();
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
        let made = Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .args([&dir, &target])
            .output()
            .unwrap();
        assert!(made.status.success(), "建立 junction 失敗");

        let stage = accepting(&dir);
        assert!(stage.run(DATA, &mut must_not_launch).is_err());
        assert!(stage.clean().is_err());
        assert_eq!(fs::read(target.join(INSTALLER_NAME)).unwrap(), b"other");
        fs::remove_dir(&dir).unwrap();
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
        fs::create_dir(&dir).unwrap();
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
        drop(busy);

        stage
            .run(DATA, &mut |p| {
                assert_eq!(fs::read(p)?, DATA);
                Ok(())
            })
            .unwrap();
        stage.clean().unwrap();
        assert!(!dir.exists());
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
            .run(&fs::read(hostname).unwrap(), &mut |p| {
                child = Some(installer_command(p, true).spawn()?);
                Ok(())
            })
            .unwrap();
        child.unwrap().wait().unwrap();
        stage.clean().unwrap();
        assert!(!dir.exists());
    }

    /// 正式的位置與正式的檢查，但不啟動任何東西。以管理員執行（CI）時必須準備成功；
    /// 以一般權限執行時必須在啟動前就失敗。兩種情況都不留下檔案。
    #[test]
    fn program_files_is_accepted_when_elevated_and_never_falls_back() {
        let program_files = PathBuf::from(std::env::var_os("ProgramFiles").unwrap());
        let dir = program_files.join(format!("rdswitch-update-test-{}", std::process::id()));
        let elevated = match fs::create_dir(&dir) {
            Ok(()) => true,
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => false,
            Err(e) => panic!("{e}"),
        };
        let mut launched = false;
        let e = Stage::new(&dir)
            .run(DATA, &mut |p| {
                assert!(p.starts_with(&program_files));
                launched = true;
                Err(io::ErrorKind::Other.into())
            })
            .unwrap_err();
        assert_eq!(launched, elevated, "{e:?}");
        assert_eq!(matches!(e, StageError::Launch(_)), elevated, "{e:?}");
        assert!(!dir.exists());
    }

    #[test]
    fn installer_arguments_match_the_updater_contract() {
        let args = |minimized| {
            installer_command(Path::new(r"C:\x\setup.exe"), minimized)
                .get_args()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(args(false), ["/P", "/UPDATE", "/R", "/ARGS"]);
        assert_eq!(args(true), ["/P", "/UPDATE", "/R", "/ARGS", "--minimized"]);
    }
}
