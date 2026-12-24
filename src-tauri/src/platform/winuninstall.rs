//! 解除安裝時移除 WebView2 留下的資料夾。
//!
//! 由解除安裝程式（windows/remove-data.nsh）以系統管理員權限執行 `rdswitch.exe --remove-data`，只做這件事就
//! 結束，不啟動畫面。不交給 NSIS 刪除：它的 `RMDir /r` 不檢查連結（Source/exehead/util.c 的 myDelete），
//! 會進入 junction 並刪除它指向的內容，而這些資料夾的內容可能由一般權限的程式更改：
//! - 0.2.0 與更早版本使用的 `%LOCALAPPDATA%\dev.rdswitch.app` 本來就屬於使用者；
//! - `Program Files\rdswitch-webview-data` 只有系統管理員能存取，但使用者以檔案總管開啟並按「繼續」時，
//!   Windows 會加入他自己的權限。
//!
//! 標準函式庫的 `remove_dir_all` 由上層的 handle 逐層開啟項目，而且開啟的是連結本身，所以只移除連結，
//! 不會進入它的目標；也沒有「檢查之後才被換成連結」的空窗。

use super::winwebdata;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::time::Duration;
use std::{fs, io, thread};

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
    /// 另外包含執行解除安裝的帳號自己的資料夾。
    SharedAndOwn,
}

/// 命令列（不含程式名稱）要求移除資料時照做並回傳結束碼；不是這個命令時回傳 `None`，照常啟動。
pub fn run(args: impl Iterator<Item = OsString>) -> Option<i32> {
    let args: Vec<OsString> = args.collect();
    let Some(scope) = parse(&args)? else {
        crate::logging::error("uninstall", "移除資料的參數不正確，沒有移除任何資料");
        return Some(INVALID);
    };
    let folders = match folders(scope, &location) {
        Ok(folders) => folders,
        Err(e) => {
            crate::logging::error("uninstall", &format!("找不到要移除的資料夾：{e}"));
            return Some(INCOMPLETE);
        }
    };
    let mut code = DONE;
    for folder in folders {
        match remove(&folder, &thread::sleep) {
            Ok(()) => {
                let message = format!("已移除資料夾 {}", folder.display());
                crate::logging::info("uninstall", &message);
            }
            Err(e) => {
                let message = format!("無法移除資料夾 {}：{e}", folder.display());
                crate::logging::error("uninstall", &message);
                code = INCOMPLETE;
            }
        }
    }
    Some(code)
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    ProgramFiles,
    Roaming,
    Local,
}

/// Roaming 與 Local 的位置由使用者的登錄決定，可以指向別處；名稱是固定的，最多只會移除另一個同名的資料夾。
fn location(place: Place) -> Result<PathBuf, String> {
    super::known_folder(match place {
        Place::ProgramFiles => &super::FOLDERID_PROGRAM_FILES,
        Place::Roaming => &super::FOLDERID_ROAMING_APP_DATA,
        Place::Local => &super::FOLDERID_LOCAL_APP_DATA,
    })
}

/// 要移除的資料夾。只有這幾個固定的位置，不接受由命令列指定的路徑。
fn folders(
    scope: Scope,
    location: &dyn Fn(Place) -> Result<PathBuf, String>,
) -> Result<Vec<PathBuf>, String> {
    let shared = location(Place::ProgramFiles)?.join(winwebdata::FOLDER_NAME);
    Ok(match scope {
        Scope::Shared => vec![shared],
        Scope::SharedAndOwn => vec![
            shared,
            location(Place::Roaming)?.join(IDENTIFIER),
            location(Place::Local)?.join(IDENTIFIER),
        ],
    })
}

/// 移除資料夾與裡面的一切，不進入連結；本來就不存在也算完成。
fn remove(folder: &Path, sleep: &dyn Fn(Duration)) -> io::Result<()> {
    let mut attempt = 1;
    loop {
        match fs::remove_dir_all(folder) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(_) if attempt < ATTEMPTS => {
                attempt += 1;
                sleep(INTERVAL);
            }
            result => return result,
        }
    }
}

#[cfg(test)]
mod tests {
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
        panic!("removed at the first attempt");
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

    #[test]
    fn own_folders_are_removed_only_when_asked() {
        let place = |place| Ok(PathBuf::from(format!(r"X:\{place:?}")));
        let shared = Path::new(r"X:\ProgramFiles").join(winwebdata::FOLDER_NAME);
        assert_eq!(folders(Scope::Shared, &place).unwrap(), [shared.as_path()]);
        assert_eq!(
            folders(Scope::SharedAndOwn, &place).unwrap(),
            [
                shared,
                r"X:\Roaming\dev.rdswitch.app".into(),
                r"X:\Local\dev.rdswitch.app".into()
            ]
        );
        assert!(folders(Scope::Shared, &|_| Err("unknown".into())).is_err());
    }

    /// 只查詢位置，不移除。
    #[test]
    fn the_real_locations_can_be_found() {
        for place in [Place::ProgramFiles, Place::Roaming, Place::Local] {
            let path = location(place).unwrap();
            assert!(path.is_absolute(), "{}", path.display());
        }
        let same =
            |place, name| location(place).unwrap() == Path::new(&std::env::var_os(name).unwrap());
        assert!(same(Place::Roaming, "APPDATA") && same(Place::Local, "LOCALAPPDATA"));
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
