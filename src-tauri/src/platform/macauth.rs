//! 以 macOS 內建的授權視窗要求管理員授權，並以 root 執行一行指令。
//!
//! 只負責授權與執行，不含任何指令的知識；指令由呼叫端組好，參數必須已經加上引號。
//!
//! 刻意不設時限：osascript 一直屬於使用者，隨時結束得了，但結束它不保證 root 的指令也停止，
//! 會變成一邊回報「已取消」、一邊仍在執行。授權視窗由使用者自行取消。

use crate::elevate::SAFE_PATH;
use std::io;
use std::process::{Command, Output, Stdio};

const OSASCRIPT: &str = "/usr/bin/osascript";
const LOCALE: &str = "en_US.UTF-8";
/// osascript 回報「使用者取消」的錯誤編號。
const USER_CANCELED: i32 = -128;

/// 以參數傳入指令與提示文字，不把它們拼進 AppleScript。
const APPLESCRIPT: [&str; 3] = [
    "on run argv",
    "do shell script (item 1 of argv) with prompt (item 2 of argv) with administrator privileges",
    "end run",
];

/// 授權視窗關閉、指令也結束之後的結果。
#[derive(Debug)]
pub struct Finished {
    pub output: Output,
    /// 指令的結束碼；成功或無法得知時為 `None`。
    pub code: Option<i32>,
    /// 使用者沒有授權，指令沒有開始。
    pub cancelled: bool,
}

/// 要求管理員授權後以 root 執行 `command`。`prompt` 是授權視窗的說明。
/// 回傳錯誤代表 osascript 本身無法啟動。
pub fn run(command: &str, prompt: &str) -> io::Result<Finished> {
    let output = Command::new(OSASCRIPT)
        .env_clear()
        .env("PATH", SAFE_PATH)
        .env("LC_ALL", LOCALE)
        .current_dir("/")
        .args(APPLESCRIPT.iter().flat_map(|line| ["-e", line]))
        .args([command, prompt])
        .stdin(Stdio::null())
        .output()?;
    Ok(finished(output))
}

fn finished(output: Output) -> Finished {
    let code = error_number(&String::from_utf8_lossy(&output.stderr));
    Finished {
        cancelled: code == Some(USER_CANCELED),
        code,
        output,
    }
}

/// osascript 的錯誤訊息以 `(編號)` 結尾；`do shell script` 的編號就是指令的結束碼。
fn error_number(stderr: &str) -> Option<i32> {
    let (_, tail) = stderr.trim_end().strip_suffix(')')?.rsplit_once('(')?;
    tail.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn failed(stderr: &str) -> Finished {
        finished(Output {
            status: std::process::ExitStatus::from_raw(1 << 8),
            stdout: Vec::new(),
            stderr: stderr.into(),
        })
    }

    #[test]
    fn only_the_cancel_number_means_cancelled() {
        let f = failed("0:78: execution error: User canceled. (-128)\n");
        assert!(f.cancelled);
        let f = failed("0:78: execution error: rdswitch: checksum mismatch (65)\n");
        assert_eq!((f.cancelled, f.code), (false, Some(65)));
        // 沒有編號時不可當成取消：root 的指令可能已經執行
        let f = failed("osascript: something else\n");
        assert_eq!((f.cancelled, f.code), (false, None));
        for odd in ["", "execution error (x)", "(-128) User canceled."] {
            assert_eq!(error_number(odd), None, "{odd:?}");
        }
    }

    /// AppleScript 語法正確（只編譯、不執行，不會跳出授權視窗）。
    #[cfg(target_os = "macos")]
    #[test]
    fn the_applescript_compiles() {
        let dir = tempfile::tempdir().unwrap();
        let out = Command::new("/usr/bin/osacompile")
            .arg("-o")
            .arg(dir.path().join("t.scpt"))
            .args(APPLESCRIPT.iter().flat_map(|line| ["-e", line]))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
}
