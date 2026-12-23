//! Linux：記住 RustDesk GUI 是從哪裡啟動的，切換後從同一個位置重新啟動。
//!
//! AppImage 執行時會把內容掛載到暫時的目錄，行程的執行檔路徑在結束後就消失，
//! 而且通常不在 PATH 中；要重新啟動必須執行 AppImage 檔案本身（環境變數 APPIMAGE）。
//!
//! 執行檔與環境變數都由行程的擁有者決定，可以偽造。同一個使用者之間不構成問題，
//! 但本程式以 root 執行時採信它們，等於讓別人決定 root 要執行什麼，因此 root 一律
//! 只執行通過信任檢查的 RustDesk（見 trust.rs），沒有就不重新啟動。
//!
//! 除了讀取 /proc 的部分，其餘不依賴 Linux，所有平台都編譯以便測試。

use std::path::{Path, PathBuf};
use std::process::Command;

/// 找不到原本的執行檔時的備援：由 PATH 尋找套件安裝的 rustdesk。
const FALLBACK_PROGRAM: &str = "rustdesk";

/// 從 `KEY=value` 以 NUL 分隔的環境區塊（/proc/<pid>/environ）取出一個變數。
fn env_value(environ: &[u8], key: &str) -> Option<String> {
    environ.split(|b| *b == 0).find_map(|entry| {
        let value = entry.strip_prefix(key.as_bytes())?.strip_prefix(b"=")?;
        String::from_utf8(value.to_vec()).ok()
    })
}

/// 重新啟動時要執行的檔案。只有執行檔確實位於 AppImage 的掛載目錄（APPDIR）內才採用 APPIMAGE：
/// 這兩個變數會被子行程繼承，由其他 AppImage（包括本程式）啟動的 RustDesk 也會帶著它們，
/// 直接採用會變成啟動別的程式。
fn launch_target(exe: &Path, environ: &[u8]) -> PathBuf {
    let in_app_dir = env_value(environ, "APPDIR")
        .filter(|dir| !dir.is_empty())
        .is_some_and(|dir| exe.starts_with(dir));
    env_value(environ, "APPIMAGE")
        .filter(|image| in_app_dir && !image.is_empty())
        .map_or_else(|| exe.to_path_buf(), PathBuf::from)
}

/// 組出可用來重新啟動的命令列：執行檔以雙引號包住（路徑可能含空白），後面接原本的參數。
/// 路徑無法以這個格式表示時回傳 None。
fn restart_command_line(exe: &Path, environ: &[u8], cmdline: &[u8]) -> Option<String> {
    let target = launch_target(exe, environ);
    let target = target.to_str().filter(|t| !t.contains('"'))?;
    let mut line = format!("\"{target}\"");
    for arg in cmdline.split(|b| *b == 0).skip(1).filter(|a| !a.is_empty()) {
        line.push(' ');
        line.push_str(&String::from_utf8_lossy(arg));
    }
    Some(line)
}

/// 查出行程實際的啟動位置；讀不到（行程剛結束、權限不足）時沿用 `pgrep` 的命令列。
/// 結果可由行程的擁有者偽造，以 root 執行時不可使用。
#[cfg(all(unix, not(target_os = "macos")))]
pub fn resolve_command_line(pid: &str, pgrep_cmd: String) -> String {
    let resolve = || {
        let proc_dir = Path::new("/proc").join(pid.parse::<u32>().ok()?.to_string());
        let exe = std::fs::read_link(proc_dir.join("exe")).ok()?;
        let environ = std::fs::read(proc_dir.join("environ")).ok()?;
        let cmdline = std::fs::read(proc_dir.join("cmdline")).ok()?;
        restart_command_line(&exe, &environ, &cmdline)
    };
    resolve().unwrap_or(pgrep_cmd)
}

/// 原本執行的檔案中第一個仍存在的；都不在了才退回 PATH 中的 rustdesk。
/// 只接受絕對路徑：相對路徑會依本程式的目前目錄解析，可能找到不相干的檔案。
fn program_to_start(original_exes: impl IntoIterator<Item = String>) -> PathBuf {
    original_exes
        .into_iter()
        .map(PathBuf::from)
        .find(|p| p.is_absolute() && p.is_file())
        .unwrap_or_else(|| PathBuf::from(FALLBACK_PROGRAM))
}

/// 啟動子行程並在背景等待它結束，回傳 pid。
/// 不等待的話，它結束後會變成殭屍行程，仍被 `pgrep` 找到，下次切換就會等到逾時。
fn spawn_reaped(mut command: Command) -> std::io::Result<u32> {
    let mut child = command.spawn()?;
    let pid = child.id();
    let reaper = std::thread::Builder::new()
        .name("rustdesk-reaper".into())
        .spawn(move || {
            if let Err(e) = child.wait() {
                crate::logging::warn("linuxgui", &format!("無法等待 RustDesk 行程結束：{e}"));
            }
        });
    if let Err(e) = reaper {
        // RustDesk 已經啟動成功，不當成啟動失敗回報
        crate::logging::warn(
            "linuxgui",
            &format!("無法建立等待 RustDesk 結束的執行緒：{e}"),
        );
    }
    Ok(pid)
}

/// 尋找通過信任檢查的 RustDesk 執行檔。
type FindTrustedExe<'a> = &'a dyn Fn() -> Result<PathBuf, String>;

/// 決定要執行的檔案。有 `trusted_only`（以 root 執行）時只用它的結果，
/// 失敗就回傳錯誤，不退回原本的執行檔或 PATH。
fn choose_program(
    original_exes: impl IntoIterator<Item = String>,
    trusted_only: Option<FindTrustedExe>,
) -> Result<PathBuf, String> {
    match trusted_only {
        Some(find) => find(),
        None => Ok(program_to_start(original_exes)),
    }
}

/// 重新啟動 GUI。`original_exes` 是關閉前各行程的執行檔；
/// 以 root 執行時必須提供 `trusted_only`，此時不使用 `original_exes`。
pub fn start(
    original_exes: impl IntoIterator<Item = String>,
    tray: bool,
    trusted_only: Option<FindTrustedExe>,
) -> Result<(), String> {
    let mut command = Command::new(choose_program(original_exes, trusted_only)?);
    if tray {
        command.arg("--tray");
    }
    spawn_reaped(command).map(|_| ()).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MOUNTED: &str = "/tmp/.mount_rustdeAb12/usr/share/rustdesk/rustdesk";
    const APPIMAGE_ENV: &[u8] =
        b"HOME=/home/alice\0APPDIR=/tmp/.mount_rustdeAb12\0APPIMAGE=/home/alice/My Apps/rustdesk.AppImage\0";

    #[test]
    fn appimage_restarts_from_the_image_file() {
        assert_eq!(
            restart_command_line(Path::new(MOUNTED), APPIMAGE_ENV, b"rustdesk\0--tray\0")
                .as_deref(),
            Some("\"/home/alice/My Apps/rustdesk.AppImage\" --tray")
        );
    }

    /// 由別的 AppImage 啟動的 RustDesk 會繼承它的 APPIMAGE，不可因此啟動那個程式。
    #[test]
    fn inherited_appimage_variables_are_ignored() {
        let exe = Path::new("/usr/share/rustdesk/rustdesk");
        for env in [
            APPIMAGE_ENV,
            b"APPIMAGE=/home/alice/rdswitch.AppImage\0".as_slice(),
            b"APPDIR=\0APPIMAGE=/home/alice/rdswitch.AppImage\0".as_slice(),
            b"APPDIR=/usr/share/rust\0APPIMAGE=/home/alice/rdswitch.AppImage\0".as_slice(),
            b"".as_slice(),
        ] {
            assert_eq!(launch_target(exe, env), exe);
        }
        // 位於掛載目錄內但沒有 APPIMAGE：只能沿用執行檔本身
        let env = b"APPDIR=/tmp/.mount_rustdeAb12\0APPIMAGE=\0";
        assert_eq!(launch_target(Path::new(MOUNTED), env), Path::new(MOUNTED));
    }

    #[test]
    fn env_value_matches_the_whole_key() {
        let env = b"MY_APPDIR=/a\0APPDIR_OLD=/b\0APPDIR=/c=d\0";
        assert_eq!(env_value(env, "APPDIR").as_deref(), Some("/c=d"));
        assert_eq!(env_value(env, "APPIMAGE"), None);
    }

    #[test]
    fn unquotable_path_is_not_turned_into_a_command_line() {
        assert_eq!(
            restart_command_line(Path::new("/opt/a\"b/rustdesk"), b"", b"rustdesk\0"),
            None
        );
    }

    #[test]
    fn starts_the_original_file_and_falls_back_to_path() {
        let existing = std::env::current_exe().unwrap();
        let existing_str = existing.to_str().unwrap().to_string();
        let missing = existing.with_file_name("no-such-rustdesk");
        assert_eq!(
            program_to_start([missing.to_str().unwrap().to_string(), existing_str]),
            existing
        );
        // 不存在、或是相對路徑（即使目前目錄下真的有這個檔案）都退回 PATH
        for unusable in [missing.to_str().unwrap(), "Cargo.toml", "rustdesk"] {
            assert_eq!(
                program_to_start([unusable.to_string()]),
                Path::new(FALLBACK_PROGRAM)
            );
        }
    }

    /// 以 root 執行時，原本的執行檔即使存在也不可採用；找不到可信的就拒絕，不退回 PATH。
    #[test]
    fn root_only_starts_the_trusted_exe() {
        let forged = std::env::current_exe().unwrap();
        let forged = || [forged.to_str().unwrap().to_string()];
        let trusted = || Ok(PathBuf::from("/usr/bin/rustdesk"));
        let untrusted = || Err("untrusted".to_string());
        assert_eq!(
            choose_program(forged(), Some(&trusted)),
            Ok(PathBuf::from("/usr/bin/rustdesk"))
        );
        assert_eq!(
            choose_program(forged(), Some(&untrusted)),
            Err("untrusted".to_string())
        );
        assert_eq!(
            start(forged(), false, Some(&untrusted)),
            Err("untrusted".to_string())
        );
    }

    #[test]
    fn spawn_failure_is_reported() {
        let missing = std::env::current_exe()
            .unwrap()
            .with_file_name("no-such-rustdesk");
        assert!(spawn_reaped(Command::new(missing)).is_err());
    }

    /// 子行程結束後必須被回收，不可留下殭屍行程（kill -0 對殭屍行程仍會成功）。
    #[cfg(unix)]
    #[test]
    fn finished_child_is_reaped() {
        let pid = spawn_reaped(Command::new("true")).unwrap() as libc::pid_t;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        // SAFETY: 訊號 0 只檢查行程是否存在，不會送出訊號。
        while unsafe { libc::kill(pid, 0) } == 0 {
            assert!(
                std::time::Instant::now() < deadline,
                "行程 {pid} 沒有被回收"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    /// 以真的行程驗證 /proc 的讀取：測試程式自己的執行檔與參數。
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn resolves_the_real_exe_of_a_running_process() {
        let line = resolve_command_line(&std::process::id().to_string(), "fallback".into());
        let exe = std::env::current_exe().unwrap();
        assert!(
            line.starts_with(&format!("\"{}\"", exe.display())),
            "{line}"
        );
        assert_eq!(resolve_command_line("0", "fallback".into()), "fallback");
        assert_eq!(resolve_command_line("../1", "fallback".into()), "fallback");
    }
}
