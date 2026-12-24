//! macOS 上的實作：以一般使用者身分查詢狀態、呼叫 sudo，以及要求管理員授權。
//!
//! 外部程式一律用絕對路徑並清空環境變數。

use super::host::{AdminError, Facts, Privileged, Ran, SwitchError};
use super::script::{self, Operation, Staged};
use crate::elevate::SAFE_PATH;
use crate::machelper::admin::MAX_HELPER;
use crate::machelper::approved::{self, ApprovedList};
use crate::machelper::fault::Fault;
use crate::machelper::paths;
use crate::machelper::ports::{AppTrust, AppVerifier, RootFiles};
use crate::machelper::request::Uid;
use crate::machelper::rootfs::RootFs;
use crate::machelper::server::ServerId;
use crate::machelper::system::Codesign;
use crate::platform;
use crate::platform::bounded::{self, RunError};
use crate::platform::macauth;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

const SUDO: &str = "/usr/bin/sudo";
/// App 內的小工具，與主程式在同一個資料夾（Contents/MacOS）。
const PACKAGED: &str = "rdswitch-helper";
/// 小工具的每一步都有自己的時限，正常約 5 秒；還要停止、還原時最久約數分鐘，這裡只防止永遠等下去。
const SWITCH_LIMIT: Duration = Duration::from_secs(10 * 60);

pub struct System;

impl Facts for System {
    fn user(&self) -> Option<Uid> {
        // SAFETY: getuid 不接受參數、不會失敗，也沒有副作用。
        Uid::new(unsafe { libc::getuid() })
    }

    fn service_installed(&self) -> bool {
        platform::service_installed()
    }

    /// 與小工具使用相同的檢查：路徑上每一層都必須由 root 擁有，否則視為清單無效。
    fn approved(&self) -> Result<ApprovedList, Fault> {
        approved::load(&RootFs::system())
    }

    fn installed_helper(&self) -> io::Result<Option<Vec<u8>>> {
        RootFs::system().read(paths::HELPER, MAX_HELPER)
    }

    fn rule_exists(&self) -> bool {
        fs::symlink_metadata(paths::SUDOERS).is_ok()
    }

    fn packaged_helper(&self) -> io::Result<Option<Vec<u8>>> {
        let exe = std::env::current_exe()?.canonicalize()?;
        read_packaged(&exe.with_file_name(PACKAGED))
    }

    fn rustdesk_trust(&self) -> io::Result<AppTrust> {
        Codesign.verify(paths::RUSTDESK_APP)
    }
}

fn read_packaged(path: &Path) -> io::Result<Option<Vec<u8>>> {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("not a regular file"));
    }
    let mut data = Vec::new();
    file.take(MAX_HELPER + 1).read_to_end(&mut data)?;
    if data.is_empty() || data.len() as u64 > MAX_HELPER {
        return Err(io::Error::other("unexpected size"));
    }
    Ok(Some(data))
}

fn sudo_command() -> Command {
    let mut c = Command::new(SUDO);
    // -n：規則不存在時立即失敗，不要求輸入密碼。不帶任何參數才符合 sudoers 規則
    c.args(["-n", "--", paths::HELPER])
        .env_clear()
        .env("PATH", SAFE_PATH)
        .env("LC_ALL", "C")
        .current_dir("/");
    c
}

/// 執行並取得輸出。已經結束但拿不到完整輸出時，當成沒有輸出（結果不明），不可當成沒有執行。
fn run_switch(command: &mut Command, id: &ServerId, limit: Duration) -> Result<Ran, SwitchError> {
    let input = format!("{id}\n").into_bytes();
    match bounded::output_with_input(command, input, limit) {
        Ok(out) => Ok(Ran {
            stdout: String::from_utf8_lossy(&out.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&out.stderr).into_owned(),
        }),
        Err(RunError::OutputHeld(_)) => Ok(Ran {
            stdout: String::new(),
            stderr: String::new(),
        }),
        Err(RunError::TimedOut) => Err(SwitchError::TimedOut),
        Err(RunError::Io(e)) => Err(SwitchError::Start(e.to_string())),
    }
}

/// 把要安裝的小工具放進只有自己能進入的暫存資料夾，交給 root 複製。離開作用域時自動刪除。
/// 內容取自已讀入記憶體、算過雜湊的那一份，App 之後被替換也不影響。
fn stage(content: &[u8]) -> io::Result<(tempfile::TempDir, PathBuf)> {
    let dir = tempfile::Builder::new()
        .prefix("rdswitch-helper-")
        .permissions(fs::Permissions::from_mode(0o700)) // 預設依 umask，其他人可能進得來
        .tempdir()?;
    let path = dir.path().join(PACKAGED);
    let mut file = File::create_new(&path)?;
    file.write_all(content)?;
    file.sync_all()?;
    Ok((dir, path))
}

/// 組出要交給 root 的指令；回傳的暫存資料夾要保留到執行完畢。
fn prepare(
    operations: &[Operation],
    helper: Option<&[u8]>,
) -> Result<(String, Option<tempfile::TempDir>), String> {
    let dir = Path::new(paths::HELPER)
        .parent()
        .and_then(Path::to_str)
        .ok_or("invalid helper folder")?;
    let Some(content) = helper else {
        return Ok((script::command(dir, None, operations)?, None));
    };
    let (temp, path) = stage(content).map_err(|e| e.to_string())?;
    let path = path.to_str().ok_or("unsupported characters in the path")?;
    let staged = Staged { path, content };
    Ok((script::command(dir, Some(&staged), operations)?, Some(temp)))
}

impl Privileged for System {
    fn switch(&self, id: &ServerId) -> Result<Ran, SwitchError> {
        run_switch(&mut sudo_command(), id, SWITCH_LIMIT)
    }

    fn manage(
        &self,
        operations: &[Operation],
        helper: Option<&[u8]>,
        prompt: &str,
    ) -> Result<String, AdminError> {
        let (command, _staged) = prepare(operations, helper).map_err(AdminError::Start)?;
        let done = macauth::run(&command, prompt).map_err(|e| AdminError::Start(e.to_string()))?;
        if done.cancelled {
            return Err(AdminError::Cancelled);
        }
        if !done.output.status.success() {
            return Err(AdminError::Failed {
                code: done.code,
                stderr: String::from_utf8_lossy(&done.output.stderr)
                    .trim()
                    .to_string(),
            });
        }
        Ok(String::from_utf8_lossy(&done.output.stdout).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machelper::testkit::{server, uid};

    /// 規則只允許不帶參數的呼叫；多了任何參數，sudo 就會要求密碼。
    #[test]
    fn sudo_never_prompts_and_passes_no_arguments() {
        let c = sudo_command();
        assert_eq!(c.get_program(), SUDO);
        let args: Vec<_> = c.get_args().collect();
        assert_eq!(args, ["-n", "--", paths::HELPER]);
        let env: Vec<_> = c.get_envs().map(|(k, _)| k).collect();
        assert_eq!(env, ["LC_ALL", "PATH"]);
    }

    #[test]
    fn the_id_is_sent_through_stdin() {
        let id = server("a.example.com").id();
        let shell = |script: &str| {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", script]);
            c
        };
        let limit = Duration::from_secs(20);
        let ran = run_switch(&mut shell("cat; echo note >&2; exit 1"), &id, limit).unwrap();
        assert_eq!(ran.stdout, format!("{id}\n"));
        assert_eq!(ran.stderr, "note\n");
        let slow = run_switch(&mut shell("sleep 20"), &id, Duration::from_millis(200));
        assert_eq!(slow, Err(SwitchError::TimedOut));
        let missing = run_switch(&mut Command::new("/nonexistent/sudo"), &id, limit);
        assert!(matches!(missing, Err(SwitchError::Start(_))), "{missing:?}");
    }

    #[test]
    fn the_staged_copy_is_private_and_removed_afterwards() {
        let (command, temp) = prepare(&[Operation::Install(uid())], Some(b"helper")).unwrap();
        let temp = temp.unwrap();
        let dir = temp.path().to_path_buf();
        let mode = fs::metadata(&dir).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0);
        assert_eq!(fs::read(dir.join(PACKAGED)).unwrap(), b"helper");
        assert!(command.contains(dir.to_str().unwrap()));
        drop(temp);
        assert!(!dir.exists());

        let (command, temp) = prepare(&[Operation::Uninstall], None).unwrap();
        assert!(temp.is_none());
        assert!(command.contains(" '/Library/PrivilegedHelperTools' '' '' '' uninstall ''"));
    }

    #[test]
    fn a_missing_or_odd_packaged_helper_is_told_apart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(PACKAGED);
        assert_eq!(read_packaged(&path).unwrap(), None);
        fs::write(&path, "").unwrap();
        assert!(read_packaged(&path).is_err());
        fs::write(&path, "x").unwrap();
        assert_eq!(read_packaged(&path).unwrap().unwrap(), b"x");
        assert!(read_packaged(dir.path()).is_err());
    }
}
