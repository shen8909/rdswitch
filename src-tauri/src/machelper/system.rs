//! 小工具對作業系統的薄包裝：行程加固、launchctl、codesign、visudo、系統日誌、時間與亂數。
//!
//! 外部程式一律用絕對路徑、清空環境變數、不經過 shell，也不接觸呼叫者的 stdin/stdout。

use super::ports::{AppTrust, AppVerifier, Job, Launchd, Pause, Stamp, SudoersCheck};
use std::ffi::{CStr, CString, OsStr};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const LAUNCHCTL: &str = "/bin/launchctl";
const VISUDO: &str = "/usr/sbin/visudo";
const CODESIGN: &str = "/usr/bin/codesign";
/// 官方 RustDesk 的條件：識別碼、Apple 核發的憑證鏈、開發者的 Team ID（2026-12-23 實機確認）。
/// 開頭的 `=` 代表後面是條件本身，不是檔名。
const OFFICIAL_RUSTDESK: &str = concat!(
    r#"=identifier "com.carriez.rustdesk""#,
    " and anchor apple generic",
    r#" and certificate leaf[subject.OU] = "HZF9JMC8YN""#,
);
const SAFE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// `launchctl print` 找不到工作時的結束碼（ESRCH 類的 launchd 錯誤）。
const NOT_LOADED: i32 = 113;
/// bootout 會等行程結束（launchd 預設 20 秒後強制結束），所以要比它長。
const TIMEOUT: Duration = Duration::from_secs(40);
/// 檢查簽章要讀過整個 App；此時服務還在執行，等久一點沒有影響。
const CODESIGN_TIMEOUT: Duration = Duration::from_secs(60);
/// macOS 的預設堆疊大小。
const STACK_BYTES: libc::rlim_t = 8 * 1024 * 1024;
const POLL: Duration = Duration::from_millis(20);
const SYSLOG_IDENT: &CStr = c"rdswitch-helper";

/// 隔離呼叫者留給行程的狀態。訊號處置、計時器與資源限制都會跨越 exec 保留：不處理的話，
/// 呼叫者可以讓小工具在「RustDesk 已停止」的時候被中斷，或讓檔案寫到一半失敗。
/// 必須在做任何事之前呼叫；失敗就不可繼續。
pub fn harden() -> io::Result<()> {
    const IGNORED: [libc::c_int; 15] = [
        libc::SIGHUP,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGPIPE,
        libc::SIGALRM,
        libc::SIGTERM,
        libc::SIGTSTP,
        libc::SIGTTIN,
        libc::SIGTTOU,
        libc::SIGXCPU,
        libc::SIGXFSZ,
        libc::SIGVTALRM,
        libc::SIGPROF,
        libc::SIGUSR1,
        libc::SIGUSR2,
    ];
    for sig in IGNORED {
        set_signal(sig, libc::SIG_IGN)?;
    }
    // 若呼叫者把 SIGCHLD 設為忽略，等待子行程會失敗
    set_signal(libc::SIGCHLD, libc::SIG_DFL)?;

    let unlimited = libc::rlimit {
        rlim_cur: libc::RLIM_INFINITY,
        rlim_max: libc::RLIM_INFINITY,
    };
    let files = libc::rlimit {
        rlim_cur: 256,
        rlim_max: 256,
    };
    let stack = libc::rlimit {
        rlim_cur: STACK_BYTES,
        rlim_max: STACK_BYTES,
    };
    let none = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    for (resource, limit) in [
        (libc::RLIMIT_CPU, &unlimited),
        (libc::RLIMIT_FSIZE, &unlimited),
        (libc::RLIMIT_DATA, &unlimited),
        (libc::RLIMIT_AS, &unlimited),
        (libc::RLIMIT_NOFILE, &files),
        (libc::RLIMIT_STACK, &stack),
        (libc::RLIMIT_CORE, &none), // 記憶體內有 root 設定檔的內容，不產生 core dump
    ] {
        // SAFETY: limit 指向有效的 rlimit，resource 是系統定義的常數。
        if unsafe { libc::setrlimit(resource, limit) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }
    // SAFETY: umask 不會失敗，也沒有記憶體安全的前提。
    unsafe { libc::umask(0o077) };
    std::env::set_current_dir("/")
}

/// 獨立行程的結果。`output` 是空的代表它意外結束。
pub struct Detached {
    pub output: Vec<u8>,
    pub success: bool,
}

/// 在脫離 sudo 的行程裡執行 `work`，等它結束並取回輸出。
///
/// sudo 收到 SIGALRM 時會對它的子行程（或整個行程群組）依序送出 SIGTERM 與 SIGKILL，而呼叫者
/// 可以先設定 alarm 再執行 sudo，因此能在 RustDesk 已停止時殺掉小工具。這裡 fork 出另一個
/// 行程並建立新的 session：sudo 只認得原本的行程，殺掉它不影響正在進行的工作。
///
/// 呼叫前必須讀完 stdin，否則呼叫者可以讓脫離的行程永遠等下去。
/// 回傳錯誤代表 `work` 完全沒有執行；開始之後的任何問題都以空的 `output` 表示。
pub fn run_detached(work: impl FnOnce() -> (String, bool)) -> io::Result<Detached> {
    let (mut reader, mut writer) = io::pipe()?; // 兩端都是 CLOEXEC，不會漏給 launchctl 等程式
                                                // SAFETY: 小工具此時只有一個執行緒，子行程沒有其他執行緒留下的鎖。
    match unsafe { libc::fork() } {
        -1 => Err(io::Error::last_os_error()),
        0 => {
            drop(reader);
            let ok = isolate().is_ok() && {
                let (output, ok) = work();
                // 原本的行程可能已被殺掉而沒有人讀取；工作已完成，紀錄也寫了
                writer.write_all(output.as_bytes()).is_ok() && ok
            };
            // SAFETY: 直接結束子行程，不執行原行程的收尾，也不會返回呼叫端。
            unsafe { libc::_exit(i32::from(!ok)) }
        }
        pid => {
            drop(writer);
            let mut output = Vec::new();
            if reader.read_to_end(&mut output).is_err() {
                output.clear();
            }
            Ok(Detached {
                output,
                success: matches!(wait_for(pid), Ok(0)),
            })
        }
    }
}

/// 建立新的 session，並放開呼叫者的 stdin/stdout/stderr（對方不讀取時寫入會卡住）。
fn isolate() -> io::Result<()> {
    let null = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/null")?;
    // SAFETY: setsid 不接受參數；剛 fork 出來的行程不是群組領導者，符合它的前提。
    if unsafe { libc::setsid() } < 0 {
        return Err(io::Error::last_os_error());
    }
    for fd in 0..=2 {
        // SAFETY: null 是有效的已開啟 fd；0 到 2 是標準輸出入，由這個行程自己擁有。
        if unsafe { libc::dup2(null.as_raw_fd(), fd) } < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

/// 等子行程結束並回傳結束碼；被訊號結束視為失敗。
fn wait_for(pid: libc::pid_t) -> io::Result<i32> {
    let mut status = 0;
    // SAFETY: status 指向有效的整數；pid 是我們剛建立、尚未等待過的子行程。
    while unsafe { libc::waitpid(pid, &mut status, 0) } < 0 {
        let e = io::Error::last_os_error();
        if e.kind() != io::ErrorKind::Interrupted {
            return Err(e);
        }
    }
    Ok(if libc::WIFEXITED(status) {
        libc::WEXITSTATUS(status)
    } else {
        -1
    })
}

fn set_signal(sig: libc::c_int, action: libc::sighandler_t) -> io::Result<()> {
    // SAFETY: action 只會是 SIG_IGN 或 SIG_DFL，沒有安裝任何處理函式。
    if unsafe { libc::signal(sig, action) } == libc::SIG_ERR {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

pub fn effective_uid() -> u32 {
    // SAFETY: geteuid 不接受參數、不會失敗，也沒有副作用。
    unsafe { libc::geteuid() }
}

/// 執行外部程式並回傳結束碼。逾時就強制結束。輸出一律丟棄，只看結束碼：
/// 不解析不穩定的文字格式，也不會因為管線塞滿而卡住。
fn run<A: AsRef<OsStr>>(program: &str, args: &[A], timeout: Duration) -> io::Result<i32> {
    let mut child = Command::new(program)
        .args(args)
        .env_clear()
        .env("PATH", SAFE_PATH)
        .current_dir("/")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()?;
    let deadline = Instant::now() + timeout;
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Err(io::ErrorKind::TimedOut.into());
        }
        std::thread::sleep(POLL);
    };
    status
        .code()
        .ok_or_else(|| io::Error::other("killed by a signal"))
}

fn expect_success(code: i32) -> io::Result<()> {
    if code == 0 {
        Ok(())
    } else {
        Err(io::Error::other(format!("exit code {code}")))
    }
}

/// `launchctl print` 的結束碼代表的意思；不認得的結束碼視為無法判斷。
fn loaded_from(code: i32) -> io::Result<bool> {
    match code {
        0 => Ok(true),
        NOT_LOADED => Ok(false),
        other => expect_success(other).map(|()| true),
    }
}

pub struct Launchctl;

impl Launchctl {
    fn domain_command(verb: &str, job: &Job) -> io::Result<()> {
        let domain = job.domain.to_string();
        run(LAUNCHCTL, &[verb, &domain, job.plist], TIMEOUT).and_then(expect_success)
    }
}

impl Launchd for Launchctl {
    fn is_loaded(&self, job: &Job) -> io::Result<bool> {
        run(LAUNCHCTL, &["print", &job.target()], TIMEOUT).and_then(loaded_from)
    }

    fn bootout(&self, job: &Job) -> io::Result<()> {
        Self::domain_command("bootout", job)
    }

    fn bootstrap(&self, job: &Job) -> io::Result<()> {
        Self::domain_command("bootstrap", job)
    }
}

/// `codesign --verify -R` 的結束碼代表的意思（見 codesign(1)）；不認得的結束碼視為無法判斷。
fn trust_from(code: i32) -> io::Result<AppTrust> {
    match code {
        0 => Ok(AppTrust::Official),
        1 => Ok(AppTrust::Invalid),
        3 => Ok(AppTrust::NotOfficial), // 簽章有效，但不符合 -R 的條件
        other => Err(io::Error::other(format!("exit code {other}"))),
    }
}

/// `--deep` 連同 App 內的其他程式（服務執行的是 Contents/MacOS/service）一起檢查。
fn codesign(path: &str, requirement: &str) -> io::Result<AppTrust> {
    let args = ["--verify", "--deep", "--strict", "-R", requirement, path];
    run(CODESIGN, &args, CODESIGN_TIMEOUT).and_then(trust_from)
}

pub struct Codesign;

impl AppVerifier for Codesign {
    fn verify(&self, app: &str) -> io::Result<AppTrust> {
        codesign(app, OFFICIAL_RUSTDESK)
    }
}

pub struct Visudo;

impl SudoersCheck for Visudo {
    fn check(&self, file: &Path) -> io::Result<()> {
        let args = [OsStr::new("-c"), OsStr::new("-f"), file.as_os_str()];
        run(VISUDO, &args, TIMEOUT).and_then(expect_success)
    }
}

/// 寫入系統日誌。macOS 的統一日誌會自動輪替，但保存期限不受我們控制，
/// 所以它只是稽核檔的副本，以及稽核檔寫不進去時的後備。
pub fn syslog(line: &str) {
    let line = CString::new(line.replace('\0', " ")).unwrap_or_default();
    // SAFETY: ident 是 'static 的 C 字串（openlog 會保留指標）；格式固定為 "%s"，
    // 內容只作為參數傳入；兩者都以 NUL 結尾並在呼叫期間有效。
    unsafe {
        libc::openlog(SYSLOG_IDENT.as_ptr(), libc::LOG_PID, libc::LOG_AUTHPRIV);
        libc::syslog(
            libc::LOG_AUTHPRIV | libc::LOG_NOTICE,
            c"%s".as_ptr(),
            line.as_ptr(),
        );
        libc::closelog();
    }
}

/// 作業系統的密碼學安全亂數。
pub fn random_u64() -> io::Result<u64> {
    let mut b = [0u8; 8];
    getrandom::fill(&mut b).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(u64::from_le_bytes(b))
}

/// 時間與亂數。
pub struct Clock;

impl Pause for Clock {
    fn pause(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

impl Stamp for Clock {
    fn unix_secs(&self) -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default() // 只影響備份檔名的排序
    }

    fn utc_text(&self) -> String {
        jiff::Timestamp::now().to_string()
    }

    fn nonce(&self) -> io::Result<u64> {
        random_u64()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(10);

    #[test]
    fn unknown_launchctl_exit_codes_are_not_guessed() {
        assert!(loaded_from(0).unwrap());
        assert!(!loaded_from(NOT_LOADED).unwrap());
        for code in [1, 5, 36, 64, 112, 125, 255] {
            assert!(loaded_from(code).is_err(), "{code}");
        }
    }

    #[test]
    fn only_exit_code_zero_means_official() {
        assert_eq!(trust_from(0).unwrap(), AppTrust::Official);
        assert_eq!(trust_from(1).unwrap(), AppTrust::Invalid);
        assert_eq!(trust_from(3).unwrap(), AppTrust::NotOfficial);
        for code in [2, 4, 126, 127, 255] {
            assert!(trust_from(code).is_err(), "{code}");
        }
    }

    #[test]
    fn requirement_names_the_official_signer() {
        assert_eq!(
            OFFICIAL_RUSTDESK,
            "=identifier \"com.carriez.rustdesk\" and anchor apple generic \
             and certificate leaf[subject.OU] = \"HZF9JMC8YN\""
        );
    }

    /// 以真正的 codesign 確認條件的語法與結束碼：Apple 自己的程式簽章有效，但不是官方 RustDesk。
    #[cfg(target_os = "macos")]
    #[test]
    fn codesign_tells_valid_official_and_unsigned_apart() {
        assert_eq!(
            codesign("/bin/ls", "=anchor apple").unwrap(),
            AppTrust::Official
        );
        assert_eq!(Codesign.verify("/bin/ls").unwrap(), AppTrust::NotOfficial);
        assert_eq!(
            Codesign.verify("/nonexistent/RustDesk.app").unwrap(),
            AppTrust::Invalid
        );
        let unsigned = std::env::temp_dir().join(format!("rdswitch-sign-{}", std::process::id()));
        std::fs::write(&unsigned, "#!/bin/sh\n").unwrap();
        let trust = Codesign.verify(unsigned.to_str().unwrap());
        std::fs::remove_file(&unsigned).unwrap();
        assert_eq!(trust.unwrap(), AppTrust::Invalid);
    }

    #[test]
    fn exit_code_is_reported() {
        assert_eq!(run("/bin/sh", &["-c", "exit 7"], LIMIT).unwrap(), 7);
        assert!(run("/nonexistent/program", &["x"], LIMIT).is_err());
        assert!(run("/bin/sh", &["-c", "kill -9 $$"], LIMIT).is_err());
    }

    #[test]
    fn caller_environment_is_not_passed_on() {
        // cargo test 一定會設定 CARGO_MANIFEST_DIR
        assert!(std::env::var_os("CARGO_MANIFEST_DIR").is_some());
        let script = r#"[ -z "$CARGO_MANIFEST_DIR" ] && [ "$(pwd)" = / ]"#;
        assert_eq!(run("/bin/sh", &["-c", script], LIMIT).unwrap(), 0);
    }

    #[test]
    fn a_program_that_hangs_is_killed() {
        let start = Instant::now();
        let e = run("/bin/sleep", &["30"], Duration::from_millis(100)).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        assert!(start.elapsed() < LIMIT);
    }

    /// `harden` 會影響整個行程，所以在獨立的子行程裡執行下面那個平時略過的測試。
    #[test]
    fn hardened_process_survives_signals() {
        let output = single_threaded("hardened_child").output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        assert!(output.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
    }

    #[test]
    #[ignore = "由 hardened_process_survives_signals 在子行程執行"]
    fn hardened_child() {
        match harden() {
            // 一般使用者的硬性限制若已被調低就無法調回；正式環境一定是 root
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied && effective_uid() != 0 => return,
            r => r.unwrap(),
        }
        for sig in [libc::SIGTERM, libc::SIGHUP, libc::SIGINT, libc::SIGALRM] {
            // SAFETY: 只對自己送出已設為忽略的訊號。
            assert_eq!(unsafe { libc::raise(sig) }, 0);
        }
        assert_eq!(run("/bin/sh", &["-c", "exit 7"], LIMIT).unwrap(), 7);
        assert_eq!(std::env::current_dir().unwrap(), Path::new("/"));
        let mut stack = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: stack 是有效且可寫入的 rlimit。
        assert_eq!(
            unsafe { libc::getrlimit(libc::RLIMIT_STACK, &mut stack) },
            0
        );
        assert_eq!((stack.rlim_cur, stack.rlim_max), (STACK_BYTES, STACK_BYTES));
    }

    /// 在另一個行程、單一執行緒執行指定的測試：fork 不可在有其他執行緒時使用。
    fn single_threaded(test: &str) -> Command {
        let (_, module) = module_path!().split_once("::").unwrap();
        let mut c = Command::new(std::env::current_exe().unwrap());
        c.args(["--exact", &format!("{module}::{test}")])
            .args(["--ignored", "--test-threads=1"]);
        c
    }

    /// 模擬 sudo：工作開始之後，以 SIGKILL 殺掉呼叫 `run_detached` 的行程。工作仍要做完。
    #[test]
    fn detached_work_survives_when_its_parent_is_killed() {
        let dir = std::env::temp_dir().join(format!("rdswitch-detach-{}", std::process::id()));
        std::fs::create_dir(&dir).unwrap();
        let wait_until = |name: &str| {
            let deadline = Instant::now() + LIMIT;
            while !dir.join(name).exists() {
                assert!(Instant::now() < deadline, "{name}");
                std::thread::sleep(POLL);
            }
        };
        let mut parent = single_threaded("detached_child")
            .env("RDSWITCH_TEST_DIR", &dir)
            .stdout(Stdio::null())
            .spawn()
            .unwrap();
        wait_until("started");
        parent.kill().unwrap();
        parent.wait().unwrap();
        assert!(!dir.join("done").exists());
        wait_until("done");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore = "由 detached_work_survives_when_its_parent_is_killed 在子行程執行"]
    fn detached_child() {
        let Some(dir) = std::env::var_os("RDSWITCH_TEST_DIR") else {
            return;
        };
        let dir = Path::new(&dir);
        let _ = run_detached(|| {
            std::fs::write(dir.join("started"), "").unwrap();
            std::thread::sleep(Duration::from_millis(500));
            std::fs::write(dir.join("done"), "").unwrap();
            (String::new(), true)
        });
    }

    #[test]
    fn detached_output_and_result_are_returned() {
        let out = single_threaded("detached_results").output().unwrap();
        let text = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{text}");
        assert!(text.contains("1 passed"), "{text}");
    }

    #[test]
    #[ignore = "由 detached_output_and_result_are_returned 在子行程執行"]
    fn detached_results() {
        for ok in [true, false] {
            let done = run_detached(|| ("result".into(), ok)).unwrap();
            assert_eq!(done.output, b"result");
            assert_eq!(done.success, ok);
        }
        // 意外結束：沒有輸出，也不算成功
        let killed = run_detached(|| {
            // SAFETY: 對自己（脫離的子行程）送出訊號，不涉及記憶體。
            unsafe { libc::raise(libc::SIGKILL) };
            ("unreachable".into(), true)
        })
        .unwrap();
        assert_eq!(killed.output, b"");
        assert!(!killed.success);
        // 脫離後是自己的 session 領導者，不在 sudo 送訊號的行程群組裡
        let leader = run_detached(|| {
            // SAFETY: 三個函式都只查詢自己的編號。
            let (sid, pgid, pid) = unsafe { (libc::getsid(0), libc::getpgrp(), libc::getpid()) };
            (format!("{}", sid == pid && pgid == pid), true)
        })
        .unwrap();
        assert_eq!(leader.output, b"true");
    }

    #[test]
    fn nonces_differ() {
        assert_ne!(Clock.nonce().unwrap(), Clock.nonce().unwrap());
    }
}
