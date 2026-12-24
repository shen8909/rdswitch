//! 解除安裝時移除 WebView2 留下的資料夾。
//!
//! 由解除安裝程式（windows/remove-data.nsh）以系統管理員權限執行 `rdswitch.exe --remove-data`，只做這件事就
//! 結束，不啟動畫面。不交給 NSIS 刪除：它的 `RMDir /r` 不檢查連結（Source/exehead/util.c 的 myDelete），
//! 會進入 junction 並刪除它指向的內容。
//!
//! 標準函式庫的 `remove_dir_all` 由上層的 handle 逐層開啟項目，而且開啟的是連結本身，所以只移除連結，
//! 不會進入它的目標。但這只保護傳入路徑的最後一段與它的內容；更上層的資料夾仍照一般方式解析，會經過連結。
//! 因此依「誰能更改上層」使用不同的權限：
//! - `Program Files\rdswitch-webview-data`：上層只有系統管理員能更改，以系統管理員權限移除。資料夾本身也只有
//!   系統管理員能存取，但使用者以檔案總管開啟並按「繼續」時，Windows 會加入他自己的權限，所以內容仍不可信。
//! - 使用者自己的 `dev.rdswitch.app`（0.2.0 與更早版本使用）：位置由使用者的登錄決定，上層也都能更改，
//!   可以指向任何資料夾。以桌面使用者的一般權限移除（見 `winimpersonate`），取不到時不移除。

use super::winimpersonate::DesktopUser;
use super::winwebdata;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fs, io, thread};
use windows_sys::Win32::Foundation::{
    ERROR_DIR_NOT_EMPTY, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION,
};

/// 與 windows/remove-data.nsh 的約定。
const REMOVE_DATA: &str = "--remove-data";
/// 使用者勾選「刪除應用程式資料」時加上。
const APP_DATA: &str = "--app-data";

/// 範本「刪除應用程式資料」的資料夾名稱，就是 tauri.conf.json 的 identifier。
const IDENTIFIER: &str = "dev.rdswitch.app";

/// 瀏覽器的行程可能比本程式晚結束，期間檔案刪不掉。
const ATTEMPTS: u32 = 10;
const INTERVAL: Duration = Duration::from_millis(500);

const DONE: i32 = 0;
const INCOMPLETE: i32 = 1;
const INVALID: i32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scope {
    /// 所有帳號共用的 WebView2 使用者資料夾。
    Shared,
    /// 另外包含桌面使用者自己的資料夾。
    SharedAndOwn,
}

/// 命令列（不含程式名稱）要求移除資料時照做並回傳結束碼；不是這個命令時回傳 `None`，照常啟動。
pub fn run(args: impl Iterator<Item = OsString>) -> Option<i32> {
    let args: Vec<OsString> = args.collect();
    let Some(scope) = parse(&args)? else {
        crate::logging::error("uninstall", "移除資料的參數不正確，沒有移除任何資料");
        return Some(INVALID);
    };
    let mut done = remove_shared();
    if scope == Scope::SharedAndOwn {
        done &= remove_own();
    }
    Some(if done { DONE } else { INCOMPLETE })
}

fn remove_shared() -> bool {
    let folder = super::known_folder(&super::FOLDERID_PROGRAM_FILES)
        .map(|path| path.join(winwebdata::FOLDER_NAME));
    remove_each([folder], &|folder| remove(folder, &thread::sleep))
}

/// 桌面使用者的資料夾。以另一個管理員帳號通過 UAC 時，移除的仍是桌面使用者的；那個管理員自己的
/// 資料夾沒有對應的一般權限可用，所以保留，只有曾以該帳號執行 0.2.0 或更早的版本才會有。
fn remove_own() -> bool {
    let user = match DesktopUser::current() {
        Ok(user) => user,
        Err(e) => {
            let message =
                format!("沒有桌面使用者的一般權限可用，不移除使用者的 {IDENTIFIER} 資料夾：{e:?}");
            crate::logging::error("uninstall", &message);
            return false;
        }
    };
    let folders = [
        &super::FOLDERID_ROAMING_APP_DATA,
        &super::FOLDERID_LOCAL_APP_DATA,
    ]
    .map(|id| super::known_folder_of(id, user.token()).map(|path| path.join(IDENTIFIER)));
    remove_each(folders, &|folder| {
        user.run(|| remove(folder, &thread::sleep))?
    })
}

/// 逐一移除並記錄結果；其中一個找不到位置或移除失敗時，仍處理其他的。全部完成才回傳 `true`。
fn remove_each(
    folders: impl IntoIterator<Item = Result<PathBuf, String>>,
    remove: &dyn Fn(&Path) -> io::Result<()>,
) -> bool {
    let mut done = true;
    for folder in folders {
        let result = match &folder {
            Ok(folder) => remove(folder)
                .map(|()| format!("已移除資料夾 {}", folder.display()))
                .map_err(|e| format!("無法移除資料夾 {}：{e}", folder.display())),
            Err(e) => Err(format!("找不到要移除的資料夾：{e}")),
        };
        match result {
            Ok(message) => crate::logging::info("uninstall", &message),
            Err(message) => {
                crate::logging::error("uninstall", &message);
                done = false;
            }
        }
    }
    done
}

/// 外層的 `None`：不是移除資料的命令。內層的 `None`：參數不認得，不可猜測後就刪除。
fn parse(args: &[OsString]) -> Option<Option<Scope>> {
    let (command, options) = args.split_first()?;
    if command != REMOVE_DATA {
        return None;
    }
    Some(match options {
        [] => Some(Scope::Shared),
        [option] if option == APP_DATA => Some(Scope::SharedAndOwn),
        _ => None,
    })
}

/// 移除資料夾與裡面的一切，不進入連結；本來就不存在也算完成。只有使用中才重試。
fn remove(folder: &Path, sleep: &dyn Fn(Duration)) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        match fs::remove_dir_all(folder) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) if in_use(&e) && attempt < ATTEMPTS => {
                attempt += 1;
                sleep(INTERVAL);
            }
            result => return result,
        }
    }
}

/// 有程式還開著裡面的檔案。資料夾「不是空的」是因為已刪除的項目要等最後一個代碼關閉才會消失。
fn in_use(e: &io::Error) -> bool {
    const CODES: [u32; 3] = [
        ERROR_SHARING_VIOLATION,
        ERROR_LOCK_VIOLATION,
        ERROR_DIR_NOT_EMPTY,
    ];
    e.raw_os_error()
        .is_some_and(|code| CODES.contains(&code.cast_unsigned()))
}

#[cfg(test)]
mod tests {
    use super::super::winimpersonate::test_support::lowered;
    use super::super::{known_folder_of, FOLDERID_LOCAL_APP_DATA, FOLDERID_ROAMING_APP_DATA};
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::os::windows::fs::OpenOptionsExt;
    use std::process::Command;

    fn args(list: &[&str]) -> Vec<OsString> {
        list.iter().map(Into::into).collect()
    }

    fn junction(link: &Path, target: &Path) {
        let done = Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([link, target])
            .output()
            .unwrap();
        assert!(done.status.success(), "{done:?}");
    }

    fn must_not_wait(_: Duration) {
        panic!("must finish at the first attempt");
    }

    #[test]
    fn only_the_exact_command_removes_anything() {
        for start in [&[][..], &["--minimized"], &["--minimized", REMOVE_DATA]] {
            assert_eq!(parse(&args(start)), None, "{start:?}");
        }
        assert_eq!(parse(&args(&[REMOVE_DATA])), Some(Some(Scope::Shared)));
        assert_eq!(
            parse(&args(&[REMOVE_DATA, APP_DATA])),
            Some(Some(Scope::SharedAndOwn))
        );
        for unknown in [
            &[REMOVE_DATA, "--appdata"][..],
            &[REMOVE_DATA, r"C:\Windows"],
            &[REMOVE_DATA, APP_DATA, APP_DATA],
        ] {
            assert_eq!(parse(&args(unknown)), Some(None), "{unknown:?}");
        }
    }

    /// 一個找不到位置或移除不了，其他的仍要處理，而且結果不可算是完成。
    #[test]
    fn one_failure_does_not_stop_the_others() {
        let (good, busy) = (PathBuf::from(r"X:\good"), PathBuf::from(r"X:\busy"));
        let tried = RefCell::new(Vec::new());
        let remove = |folder: &Path| {
            tried.borrow_mut().push(folder.to_path_buf());
            if folder == busy {
                Err(io::ErrorKind::PermissionDenied.into())
            } else {
                Ok(())
            }
        };
        let unknown = || Err("unknown".to_string());
        assert!(!remove_each([unknown(), Ok(good.clone())], &remove));
        assert!(!remove_each([Ok(busy.clone()), Ok(good.clone())], &remove));
        assert_eq!(*tried.borrow(), [good.clone(), busy.clone(), good.clone()]);
        assert!(remove_each([Ok(good)], &remove));
    }

    /// 只查詢位置，不移除。權杖決定是誰的資料夾，這裡是測試行程自己的帳號。
    #[test]
    fn the_real_folders_of_the_user_can_be_found() {
        let user = lowered();
        for (id, name) in [
            (&FOLDERID_ROAMING_APP_DATA, "APPDATA"),
            (&FOLDERID_LOCAL_APP_DATA, "LOCALAPPDATA"),
        ] {
            let found = known_folder_of(id, user.token()).unwrap();
            assert_eq!(found.as_os_str(), std::env::var_os(name).unwrap(), "{name}");
        }
    }

    /// 上層被換成連結時，`remove_dir_all` 會照樣經過它（對照組），所以要以使用者自己的權限移除：
    /// 指向他不能更改的位置時會失敗，內容不變。
    #[test]
    fn a_redirected_parent_gives_nothing_beyond_the_rights_of_the_user() {
        let base = tempfile::tempdir().unwrap();
        let (real, link) = (base.path().join("real"), base.path().join("link"));
        let keep = real.join(IDENTIFIER).join("keep.txt");
        fs::create_dir_all(keep.parent().unwrap()).unwrap();
        fs::write(&keep, "keep").unwrap();
        junction(&link, &real);
        let redirected = link.join(IDENTIFIER);

        let refused = lowered()
            .run(|| remove(&redirected, &must_not_wait))
            .unwrap();
        assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(keep.is_file());

        remove(&redirected, &must_not_wait).unwrap();
        assert!(!keep.exists());
    }

    /// 真正的降權。需要在「以系統管理員身分執行」的終端機、且有已登入的桌面與啟用 UAC 時手動執行：
    /// `cargo test --lib elevated_removal_uses_the_rights_of_the_desktop_user -- --ignored --nocapture`
    /// 只在 Program Files 與暫存資料夾建立並移除自己的測試資料夾。
    #[test]
    #[ignore = "需要系統管理員權限與已登入的桌面"]
    fn elevated_removal_uses_the_rights_of_the_desktop_user() {
        let program_files =
            super::super::known_folder(&super::super::FOLDERID_PROGRAM_FILES).unwrap();
        let protected = tempfile::tempdir_in(program_files).unwrap();
        let base = tempfile::tempdir().unwrap();
        let (keep, own) = (
            protected.path().join(IDENTIFIER).join("keep.txt"),
            base.path().join("own"),
        );
        fs::create_dir(keep.parent().unwrap()).unwrap();
        fs::write(&keep, "keep").unwrap();
        junction(&base.path().join("link"), protected.path());
        let user = DesktopUser::current().unwrap();

        let redirected = base.path().join("link").join(IDENTIFIER);
        let refused = user.run(|| remove(&redirected, &must_not_wait)).unwrap();
        assert_eq!(refused.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
        assert!(keep.is_file());

        // 使用者自己建立的資料夾則可以移除
        user.run(|| {
            fs::create_dir(&own)?;
            fs::write(own.join("cache"), "x")?;
            remove(&own, &must_not_wait)
        })
        .unwrap()
        .unwrap();
        assert!(!own.exists());
    }

    /// 資料夾裡的 junction 只移除連結；NSIS 的 `RMDir /r` 會刪掉 victim 的內容。
    #[test]
    fn junctions_are_removed_without_touching_their_targets() {
        let base = tempfile::tempdir().unwrap();
        let (victim, data) = (base.path().join("victim"), base.path().join("data"));
        let profile = data.join("S-1").join("EBWebView");
        fs::create_dir_all(victim.join("sub")).unwrap();
        fs::write(victim.join("sub").join("keep.txt"), "keep").unwrap();
        fs::create_dir_all(&profile).unwrap();
        let read_only = profile.join("read-only");
        fs::write(&read_only, "x").unwrap();
        let mut permissions = fs::metadata(&read_only).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&read_only, permissions).unwrap();
        junction(&profile.join("link"), &victim);
        junction(&data.join("link"), &victim);
        assert!(data.join("link").join("sub").join("keep.txt").is_file());

        remove(&data, &must_not_wait).unwrap();
        assert!(!data.exists());
        assert!(victim.join("sub").join("keep.txt").is_file());
    }

    #[test]
    fn a_junction_in_place_of_the_folder_is_not_followed() {
        let base = tempfile::tempdir().unwrap();
        let (victim, data) = (base.path().join("victim"), base.path().join("data"));
        fs::create_dir(&victim).unwrap();
        fs::write(victim.join("keep.txt"), "keep").unwrap();
        junction(&data, &victim);

        remove(&data, &must_not_wait).unwrap();
        assert!(fs::symlink_metadata(&data).is_err());
        assert!(victim.join("keep.txt").is_file());
    }

    #[test]
    fn a_missing_folder_is_already_removed() {
        let base = tempfile::tempdir().unwrap();
        remove(&base.path().join("none"), &must_not_wait).unwrap();
        remove(&base.path().join("none").join("inner"), &must_not_wait).unwrap();
    }

    #[test]
    fn a_folder_in_use_is_retried_for_a_limited_time() {
        let base = tempfile::tempdir().unwrap();
        let data = base.path().join("data");
        fs::create_dir(&data).unwrap();
        fs::write(data.join("f"), "x").unwrap();
        // 不允許其他人刪除，和瀏覽器仍在使用時相同
        let open = || {
            let mut options = fs::OpenOptions::new();
            options.read(true).share_mode(1).open(data.join("f"))
        };

        let (held, waits) = (RefCell::new(Some(open().unwrap())), Cell::new(0));
        let wait = |_| waits.set(waits.get() + 1);
        assert!(remove(&data, &wait).is_err());
        assert_eq!(waits.get(), ATTEMPTS - 1);

        waits.set(0);
        remove(&data, &|t| {
            wait(t);
            if waits.get() == 3 {
                held.take();
            }
        })
        .unwrap();
        assert_eq!(waits.get(), 3);
        assert!(!data.exists());
    }

    /// 重試只為了等其他程式關閉檔案；沒有權限等其他錯誤再試也一樣，每次卻都會重新開啟路徑。
    #[test]
    fn only_errors_from_a_folder_in_use_are_retried() {
        use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_DIRECTORY};
        let error = |code: u32| io::Error::from_raw_os_error(code.cast_signed());
        for code in [
            ERROR_SHARING_VIOLATION,
            ERROR_LOCK_VIOLATION,
            ERROR_DIR_NOT_EMPTY,
        ] {
            assert!(in_use(&error(code)), "{code}");
        }
        for code in [ERROR_ACCESS_DENIED, ERROR_DIRECTORY] {
            assert!(!in_use(&error(code)), "{code}");
        }
        assert!(!in_use(&io::ErrorKind::ResourceBusy.into()));

        let base = tempfile::tempdir().unwrap();
        let file = base.path().join("not-a-folder");
        fs::write(&file, "x").unwrap();
        assert!(remove(&file, &must_not_wait).is_err());
        assert!(file.is_file());
    }

    #[test]
    fn names_match_the_installer_and_the_configuration() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../../tauri.conf.json")).unwrap();
        assert_eq!(config["identifier"], IDENTIFIER);
        let script: Vec<&str> = include_str!("../../windows/remove-data.nsh")
            .lines()
            .map(str::trim)
            .filter(|line| !line.starts_with(';'))
            .collect();
        let command = format!(r#"'"$INSTDIR\${{MAINBINARYNAME}}.exe" {REMOVE_DATA} $R9'"#);
        let runs: Vec<&&str> = script.iter().filter(|l| l.contains(REMOVE_DATA)).collect();
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert!(runs[0].ends_with(&command), "{runs:?}");
        assert!(script.contains(&format!(r#"StrCpy $R9 "{APP_DATA}""#).as_str()));
    }
}
