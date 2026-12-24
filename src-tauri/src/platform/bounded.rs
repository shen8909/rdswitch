//! 執行外部指令，並限制等待時間。
//!
//! `Command::output` 會一直等到指令結束；指令卡住時，呼叫端（通常持有操作鎖）也跟著卡住，
//! 之後的切換與更新都無法進行。這裡只負責「執行、等待、逾時就結束它」，不含任何指令的知識。

use crate::i18n::tr;
use std::fmt;
use std::io::{self, Read, Write};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::sync::mpsc::{channel, Receiver};
use std::thread;
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(20);
/// 指令結束（或被強制結束）之後，等待系統收尾與讀完剩餘輸出的時間。
const GRACE: Duration = Duration::from_secs(2);

#[derive(Debug)]
pub enum RunError {
    /// 沒有在時限內完成，已強制結束。
    TimedOut,
    /// 指令已自行結束，但它留下的行程仍占用輸出，拿不到完整內容。指令的工作可能已經做完，
    /// 不可當成「沒有執行」。
    OutputHeld(ExitStatus),
    Io(io::Error),
}

impl From<io::Error> for RunError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TimedOut => f.write_str(&tr("err.command_timeout")),
            Self::OutputHeld(_) => f.write_str(&tr("err.command_output_held")),
            Self::Io(e) => e.fmt(f),
        }
    }
}

/// 等待與結束行程所需的操作；抽出來才能測試「無法結束」的情況。
trait Supervised {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>>;
    fn wait(&mut self) -> io::Result<ExitStatus>;
    fn kill(&mut self) -> io::Result<()>;
}

impl Supervised for Child {
    fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        Child::try_wait(self)
    }
    fn wait(&mut self) -> io::Result<ExitStatus> {
        Child::wait(self)
    }
    fn kill(&mut self) -> io::Result<()> {
        Child::kill(self)
    }
}

/// 執行指令並取得輸出，與 `Command::output` 相同（不提供標準輸入），但最多等待 `limit`。
///
/// 只結束指令本身，不結束它另外啟動的行程。那些行程若仍占用輸出就回傳 `OutputHeld`，
/// 不把可能不完整的輸出當成結果。
pub fn output(command: &mut Command, limit: Duration) -> Result<Output, RunError> {
    run(command, None, limit)
}

/// 與 `output` 相同，並把 `input` 寫到標準輸入。
#[cfg(any(test, all(unix, not(target_os = "macos"))))]
pub fn output_with_input(
    command: &mut Command,
    input: Vec<u8>,
    limit: Duration,
) -> Result<Output, RunError> {
    run(command, Some(input), limit)
}

fn run(command: &mut Command, input: Option<Vec<u8>>, limit: Duration) -> Result<Output, RunError> {
    let deadline = Instant::now() + limit;
    let mut child = command
        .stdin(if input.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    if let Some((mut pipe, data)) = child.stdin.take().zip(input) {
        thread::spawn(move || {
            // 指令沒讀完就結束（例如沒有取得授權）是正常的，結果以結束碼為準
            if let Err(e) = pipe.write_all(&data) {
                crate::logging::warn("platform", &format!("指令沒有收下全部的輸入：{e}"));
            }
        });
    }
    // 邊執行邊讀，否則輸出超過管線容量時指令會停住
    let stdout = drain(child.stdout.take());
    let stderr = drain(child.stderr.take());
    let status = supervise(&mut child, deadline)?;
    let until = deadline.max(Instant::now() + GRACE);
    let read = |pipe| collect(pipe, until)?.ok_or(RunError::OutputHeld(status));
    Ok(Output {
        status,
        stdout: read(&stdout)?,
        stderr: read(&stderr)?,
    })
}

/// 等到行程結束；超過 `deadline` 就結束它並回傳 `TimedOut`。
///
/// 無法結束時繼續等，不可當成逾時放手：經使用者授權後以更高權限執行的行程
/// （pkexec 通過驗證之後）就是如此，它仍在變更設定，此時釋放操作鎖會讓兩個操作交錯。
fn supervise(process: &mut dyn Supervised, deadline: Instant) -> Result<ExitStatus, RunError> {
    if let Some(status) = wait_until(process, deadline)? {
        return Ok(status);
    }
    if process.kill().is_err() {
        return Ok(process.wait()?);
    }
    match wait_until(process, Instant::now() + GRACE)? {
        // 剛好在時限到的那一刻自行結束：工作已經做完，不可當成逾時
        Some(status) if !is_killed(status) => Ok(status),
        _ => Err(RunError::TimedOut),
    }
}

/// 結束狀態是不是由 `kill` 造成的。Windows 以結束碼 1 強制結束，與指令自己回傳 1 無法分辨，
/// 此時視為逾時（兩者都是失敗）。
fn is_killed(status: ExitStatus) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        status.signal() == Some(libc::SIGKILL)
    }
    #[cfg(windows)]
    {
        status.code() == Some(1)
    }
}

fn wait_until(process: &mut dyn Supervised, deadline: Instant) -> io::Result<Option<ExitStatus>> {
    loop {
        if let Some(status) = process.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(POLL);
    }
}

/// 呼叫可能卡住、又不能中止的系統函式，但最多等待 `limit`。逾時後那個執行緒會留到函式返回為止，
/// 結果會被丟棄，因此只可用於沒有副作用的查詢。
#[cfg(any(windows, test))]
pub fn call<T: Send + 'static>(
    limit: Duration,
    f: impl FnOnce() -> T + Send + 'static,
) -> Result<T, RunError> {
    let (sender, receiver) = channel();
    thread::Builder::new().spawn(move || {
        let _ = sender.send(f()); // 逾時後已沒有接收端
    })?;
    receiver.recv_timeout(limit).map_err(|_| RunError::TimedOut)
}

/// 在另一個執行緒讀完管線。沒有人等待時，它會在管線關閉後自行結束。
fn drain(pipe: Option<impl Read + Send + 'static>) -> Receiver<io::Result<Vec<u8>>> {
    let (sender, receiver) = channel();
    thread::spawn(move || {
        let mut data = Vec::new();
        let result = match pipe {
            Some(mut p) => p.read_to_end(&mut data).map(|_| data),
            None => Ok(data),
        };
        let _ = sender.send(result); // 逾時後已沒有接收端
    });
    receiver
}

/// 取得讀到的內容；到了 `deadline` 管線仍未關閉時為 `None`。
fn collect(pipe: &Receiver<io::Result<Vec<u8>>>, deadline: Instant) -> io::Result<Option<Vec<u8>>> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    pipe.recv_timeout(remaining).ok().transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG: Duration = Duration::from_secs(30);
    const SHORT: Duration = Duration::from_millis(300);

    #[test]
    fn a_stuck_call_is_abandoned_at_the_limit() {
        assert_eq!(call(LONG, || 7).unwrap(), 7);
        let (release, wait) = channel::<()>();
        let started = Instant::now();
        let stuck = call(SHORT, move || wait.recv());
        assert!(matches!(stuck, Err(RunError::TimedOut)), "{stuck:?}");
        assert!(started.elapsed() < LONG / 2);
        drop(release); // 讓留下的執行緒結束
    }

    /// 以系統內建的 shell 執行一行指令。
    fn shell(line: &str) -> Command {
        let mut c;
        if cfg!(windows) {
            c = super::super::command("cmd.exe");
            c.args(["/d", "/c", line]);
        } else {
            c = super::super::command("/bin/sh");
            c.args(["-c", line]);
        }
        c
    }

    fn pick<'a>(windows: &'a str, unix: &'a str) -> &'a str {
        if cfg!(windows) {
            windows
        } else {
            unix
        }
    }

    #[test]
    fn returns_status_and_both_outputs() {
        let line = pick(
            "echo out& echo err>&2& exit 3",
            "echo out; echo err >&2; exit 3",
        );
        let out = output(&mut shell(line), LONG).unwrap();
        assert_eq!(out.status.code(), Some(3));
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), "out");
        assert_eq!(String::from_utf8_lossy(&out.stderr).trim(), "err");
    }

    /// 輸出超過管線容量時不可互相等待而誤判成逾時。
    #[test]
    fn output_larger_than_the_pipe_is_read_completely() {
        let line = pick(
            "for /L %i in (1,1,4000) do @echo 0123456789012345678901234567890123456789",
            "i=0; while [ $i -lt 4000 ]; do echo 0123456789012345678901234567890123456789; i=$((i+1)); done",
        );
        let out = output(&mut shell(line), LONG).unwrap();
        assert_eq!(String::from_utf8_lossy(&out.stdout).lines().count(), 4000);
    }

    #[test]
    fn a_hung_command_is_killed_at_the_limit() {
        let mut hung = if cfg!(windows) {
            let mut c = super::super::command("ping.exe");
            c.args(["-n", "60", "127.0.0.1"]);
            c
        } else {
            let mut c = super::super::command("sleep");
            c.arg("60");
            c
        };
        let started = Instant::now();
        assert!(matches!(output(&mut hung, SHORT), Err(RunError::TimedOut)));
        assert!(started.elapsed() < LONG, "{:?}", started.elapsed());
    }

    /// 指令已結束，但它留下的行程仍占用輸出：不可無限等待，也不可回傳不完整的輸出；
    /// 而且要與逾時分開，帶回指令自己的結束狀態。
    #[test]
    fn a_leftover_process_holding_the_output_is_not_a_timeout() {
        let line = pick("start /b ping -n 21 127.0.0.1& exit 3", "sleep 20 & exit 3");
        let started = Instant::now();
        // 時限要讓 shell 在忙碌的機器上也來得及自行結束
        let result = output(&mut shell(line), Duration::from_secs(5));
        assert!(
            matches!(&result, Err(RunError::OutputHeld(s)) if s.code() == Some(3)),
            "{result:?}"
        );
        assert!(started.elapsed() < Duration::from_secs(15));
    }

    /// 指令不讀輸入時，寫入會停在管線容量；時限仍要有效。
    #[test]
    fn unread_input_does_not_block_the_limit() {
        let big = vec![b'x'; 3_000_000];
        let mut hung = super::super::command(pick("ping.exe", "sleep"));
        hung.args(pick("-n 60 127.0.0.1", "60").split(' '));
        let started = Instant::now();
        assert!(matches!(
            output_with_input(&mut hung, big, SHORT),
            Err(RunError::TimedOut)
        ));
        assert!(started.elapsed() < LONG, "{:?}", started.elapsed());
    }

    #[test]
    fn a_missing_program_is_an_io_error() {
        let mut c = super::super::command("rdswitch-no-such-program");
        assert!(matches!(output(&mut c, LONG), Err(RunError::Io(_))));
    }

    struct Fake {
        killable: bool,
        /// `kill` 之後查到的結束狀態。
        after_kill: ExitStatus,
        killed: bool,
        waited: bool,
    }

    impl Fake {
        fn new(killable: bool, after_kill: ExitStatus) -> Self {
            Self {
                killable,
                after_kill,
                killed: false,
                waited: false,
            }
        }
    }

    /// 強制結束後的狀態。
    fn killed_status() -> ExitStatus {
        #[cfg(unix)]
        {
            std::os::unix::process::ExitStatusExt::from_raw(libc::SIGKILL)
        }
        #[cfg(windows)]
        {
            std::os::windows::process::ExitStatusExt::from_raw(1)
        }
    }

    impl Supervised for Fake {
        fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
            Ok(self.killed.then_some(self.after_kill))
        }
        fn wait(&mut self) -> io::Result<ExitStatus> {
            self.waited = true;
            Ok(ExitStatus::default())
        }
        fn kill(&mut self) -> io::Result<()> {
            if !self.killable {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.killed = true;
            Ok(())
        }
    }

    /// 結束不了的行程可能仍在變更設定：必須等到它結束，不可回報逾時。
    #[test]
    fn a_process_that_cannot_be_killed_is_waited_for() {
        let mut p = Fake::new(false, killed_status());
        assert!(supervise(&mut p, Instant::now()).is_ok());
        assert!(p.waited);

        let mut p = Fake::new(true, killed_status());
        assert!(matches!(
            supervise(&mut p, Instant::now()),
            Err(RunError::TimedOut)
        ));
        assert!(p.killed && !p.waited);
    }

    /// 時限到的那一刻剛好做完：要回報真正的結果，不可說成逾時（呼叫端會以為沒有執行）。
    #[test]
    fn finishing_right_at_the_limit_is_not_a_timeout() {
        let mut p = Fake::new(true, ExitStatus::default());
        assert!(supervise(&mut p, Instant::now()).unwrap().success());
    }
}
