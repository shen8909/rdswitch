//! `rdswitch-helper`：以 root 執行的 macOS 小工具（設計見 docs/adr/0001）。
//!
//! 只負責組裝：把 `src/machelper` 的流程接上真正的檔案系統與系統程式。直接以原始檔引入需要的
//! 模組、不連結 `rdswitch_lib`，讓 root 執行的程式不帶 Tauri／WebKit。
//!
//! 不放在 `src/bin/`：Tauri 打包時會掃描那個資料夾，把裡面的程式都當成要打包的執行檔。

use std::process::ExitCode;

// 共用的模組有這個程式用不到的函式
#[allow(dead_code)]
#[path = "../src/tomledit.rs"]
mod tomledit;
#[allow(dead_code)]
#[path = "../src/validate.rs"]
mod validate;

#[cfg_attr(not(unix), allow(dead_code))]
#[path = "../src/machelper/mod.rs"]
mod machelper;

#[cfg(unix)]
fn main() -> ExitCode {
    use machelper::cli::{execute, Invocation, Ports};
    use machelper::rootfs::RootFs;
    use machelper::system::{effective_uid, harden, Clock, Codesign, Launchctl, Syslog, Visudo};
    use std::ffi::OsString;
    use std::io::Write;

    let euid = effective_uid();
    // 一般使用者直接執行時無法調整資源限制；之後會因為不是 root 而被拒絕
    if euid == 0 {
        if let Err(e) = harden() {
            eprintln!("rdswitch-helper: cannot prepare the process: {e}");
            return ExitCode::FAILURE;
        }
    }
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let report = execute(
        &mut Invocation {
            args: &args,
            euid,
            sudo_uid: std::env::var_os("SUDO_UID"),
            stdin: &mut std::io::stdin().lock(),
        },
        &Ports {
            files: &RootFs::system(),
            launchd: &Launchctl,
            app: &Codesign,
            sudoers: &Visudo,
            pause: &Clock,
            stamp: &Clock,
            audit: &Syslog,
        },
    );
    // 到這裡 RustDesk 已經重新啟動；呼叫者不讀取輸出也不影響結果（稽核紀錄已寫入）
    let written = writeln!(std::io::stdout(), "{}", report.to_json());
    if report.is_ok() && written.is_ok() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(not(unix))]
fn main() -> ExitCode {
    eprintln!("rdswitch-helper only runs on macOS");
    ExitCode::FAILURE
}
