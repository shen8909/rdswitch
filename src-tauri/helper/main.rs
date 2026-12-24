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

/// 主程式的日誌輪替（稽核檔使用）。只引入檔案輪替需要的部分，不含主程式的全域 logger。
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../src/logging"]
mod logging {
    pub mod config;
    mod hidden;
    mod record;
    mod retention;
    pub mod sink;

    /// 輪替時的清理警告。執行中的行程沒有 stderr，所以送到系統日誌。
    fn warn_stderr(message: &str) {
        crate::machelper::system::syslog(message);
    }
}

/// `logging::sink` 的型別需要的模組。稽核檔另有自己的鎖（見 `machelper::auditfile`），
/// 小工具不會呼叫它們。
#[cfg(unix)]
#[allow(dead_code)]
#[path = "../src/platform"]
mod platform {
    pub mod filelock;
    pub mod securefs;
}

#[cfg_attr(not(unix), allow(dead_code))]
#[path = "../src/machelper/mod.rs"]
mod machelper;

#[cfg(unix)]
fn main() -> ExitCode {
    use machelper::auditfile::AuditFiles;
    use machelper::cli::{abandon, accept, perform, Invocation, Ports};
    use machelper::fault::{Code, Fault};
    use machelper::rootfs::RootFs;
    use machelper::switch::{ConfigState, Failure, ServiceState};
    use machelper::system::{
        effective_uid, harden, run_detached, Clock, Codesign, Launchctl, Visudo,
    };
    use std::ffi::OsString;

    let euid = effective_uid();
    // 一般使用者直接執行時無法調整資源限制；之後會因為不是 root 而被拒絕
    if euid == 0 {
        if let Err(e) = harden() {
            eprintln!("rdswitch-helper: cannot prepare the process: {e}");
            return ExitCode::FAILURE;
        }
    }
    let ports = Ports {
        files: &RootFs::system(),
        launchd: &Launchctl,
        app: &Codesign,
        sudoers: &Visudo,
        pause: &Clock,
        stamp: &Clock,
        audit: &AuditFiles::new(RootFs::system()),
    };
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let accepted = accept(
        &mut Invocation {
            args: &args,
            euid,
            sudo_uid: std::env::var_os("SUDO_UID"),
            stdin: &mut std::io::stdin().lock(),
        },
        ports.stamp,
        ports.audit,
    );
    let task = match accepted {
        Ok(task) => task,
        Err(report) => return finish(report.to_json(), false),
    };
    // 從這裡開始不受呼叫者與 sudo 影響：這個行程被殺掉，工作仍會做完
    let done = run_detached(|| {
        let report = perform(&task, &ports);
        (report.to_json(), report.is_ok())
    });
    let failure = match done {
        Ok(d) if !d.output.is_empty() => {
            return finish(String::from_utf8_lossy(&d.output).into_owned(), d.success)
        }
        Ok(_) => Failure {
            fault: Fault::new(Code::Interrupted, "the worker process ended unexpectedly"),
            config: ConfigState::Unknown,
            services: ServiceState::Unconfirmed,
        },
        Err(e) => Fault::new(Code::IsolateFailed, format!("start worker: {e}")).into(),
    };
    finish(abandon(&task, failure, &ports).to_json(), false)
}

/// 輸出結果。呼叫者不讀取也不影響已完成的工作。
#[cfg(unix)]
fn finish(line: String, success: bool) -> ExitCode {
    use std::io::Write;
    let written = writeln!(std::io::stdout(), "{line}");
    if success && written.is_ok() {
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
