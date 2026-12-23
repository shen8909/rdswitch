//! 跨行程的互斥鎖：對檔案上鎖，持有者當掉時由作業系統釋放。
//!
//! 同一台電腦同時登入多人時，每個工作階段各有一個 rdswitch（single-instance 只擋同一個
//! 工作階段），日誌與 RustDesk 服務設定卻是共用的。不用具名 mutex：一般使用者可以搶先建立
//! 同名的 mutex 並一直佔住；鎖檔放在一般使用者開不了的地方就沒有這個問題。

use super::securefs::{self, SecureDir};
use std::borrow::Borrow;
use std::fmt;
use std::fs::{File, TryLockError};
use std::io;
use std::path::Path;
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug)]
pub enum LockError {
    /// 時限內一直由其他行程持有。
    Busy,
    /// 無法開啟或鎖定檔案。
    Io(io::Error),
}

impl fmt::Display for LockError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("the lock is held by another process"),
            Self::Io(e) => e.fmt(f),
        }
    }
}

impl std::error::Error for LockError {}

impl From<io::Error> for LockError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// 已開啟、可以上鎖的檔案。
pub struct FileLock {
    file: File,
}

impl FileLock {
    /// 開啟 `dir` 內的鎖檔（見 `SecureDir::open_lock_file`）。
    pub fn open(dir: &SecureDir, name: &str, strict: bool) -> io::Result<Self> {
        let file = dir.open_lock_file(name, strict)?;
        Ok(Self { file })
    }
}

/// 持有中的鎖；丟棄時釋放。
pub struct Held<L: Borrow<FileLock>>(L);

impl<L: Borrow<FileLock>> Drop for Held<L> {
    fn drop(&mut self) {
        // 失敗也無妨：檔案關閉時作業系統會釋放
        let _ = self.0.borrow().file.unlock();
    }
}

/// 取得鎖，最多等 `limit`；時限為零時只試一次。同一個 `FileLock` 不可重複取得。
pub fn hold<L: Borrow<FileLock>>(lock: L, limit: Duration) -> Result<Held<L>, LockError> {
    const POLL: Duration = Duration::from_millis(20);
    let deadline = Instant::now() + limit;
    loop {
        match lock.borrow().file.try_lock() {
            Ok(()) => return Ok(Held(lock)),
            Err(TryLockError::Error(e)) => return Err(LockError::Io(e)),
            Err(TryLockError::WouldBlock) if Instant::now() >= deadline => {
                return Err(LockError::Busy)
            }
            Err(TryLockError::WouldBlock) => thread::sleep(POLL),
        }
    }
}

const OPERATION_LOCK: &str = "operation.lock";

/// 取得「變更設定」的鎖。`dir`、`strict` 見 `platform::log_dir`：嚴格模式下由全機共用，
/// 否則只有同一個使用者的行程會用到。
pub fn hold_operation(
    dir: &Path,
    strict: bool,
    limit: Duration,
) -> Result<Held<FileLock>, LockError> {
    hold(open_operation(dir, strict)?, limit)
}

fn open_operation(dir: &Path, strict: bool) -> io::Result<FileLock> {
    // Linux 的一般使用者以 pkexec 切換時，由 root 執行的腳本鎖住 root 的家目錄（見 elevate.rs），
    // 直接以 root 執行的本程式必須鎖同一個對象
    #[cfg(all(unix, not(target_os = "macos")))]
    if strict {
        let file = securefs::prepare_dir(Path::new(super::LINUX_ROOT_HOME), true)?.into_file();
        return Ok(FileLock { file });
    }
    FileLock::open(
        &securefs::prepare_private_dir(dir, strict)?,
        OPERATION_LOCK,
        strict,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Command, Stdio};

    const STEP: Duration = Duration::from_millis(100);
    const LONG: Duration = Duration::from_secs(30);
    /// 有設定時，`holder_process` 測試會鎖住這個資料夾並一直持有。
    const HOLD_DIR: &str = "RDSWITCH_TEST_HOLD_DIR";

    fn try_hold(dir: &Path, limit: Duration) -> Result<Held<FileLock>, LockError> {
        hold_operation(dir, false, limit)
    }

    #[test]
    fn a_second_holder_is_refused_at_the_limit_and_admitted_after_release() {
        let d = tempfile::tempdir().unwrap();
        let first = try_hold(d.path(), Duration::ZERO).unwrap();
        let started = Instant::now();
        assert!(matches!(try_hold(d.path(), STEP), Err(LockError::Busy)));
        assert!(started.elapsed() >= STEP && started.elapsed() < LONG);
        drop(first);
        assert!(try_hold(d.path(), Duration::ZERO).is_ok());
    }

    #[test]
    fn waiting_ends_as_soon_as_the_lock_is_released() {
        let d = tempfile::tempdir().unwrap();
        let first = try_hold(d.path(), Duration::ZERO).unwrap();
        thread::scope(|s| {
            let waiter = s.spawn(|| try_hold(d.path(), LONG).is_ok());
            thread::sleep(STEP);
            assert!(!waiter.is_finished());
            drop(first);
            assert!(waiter.join().unwrap());
        });
    }

    #[test]
    fn a_link_is_never_used_as_the_lock_file() {
        let d = tempfile::tempdir().unwrap();
        let link = d.path().join(OPERATION_LOCK);
        let target = d.path().join("target");
        std::fs::create_dir(&target).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&target, &link).unwrap();
        #[cfg(windows)]
        std::fs::create_dir(&link).unwrap(); // 建立 symlink 需要額外的權限，改用資料夾
        assert!(matches!(
            try_hold(d.path(), Duration::ZERO),
            Err(LockError::Io(_))
        ));
    }

    /// 不是真正的測試：由 `another_process_...` 以子行程執行，持有鎖直到被結束。
    #[test]
    fn holder_process() {
        let Some(dir) = std::env::var_os(HOLD_DIR) else {
            return;
        };
        let dir = Path::new(&dir);
        let _held = try_hold(dir, LONG).unwrap();
        std::fs::write(dir.join("ready"), "").unwrap();
        thread::sleep(LONG * 2);
    }

    /// 另一個行程持有時要等；它當掉（未正常釋放）之後要能取得，不會永遠卡住。
    #[test]
    fn another_process_excludes_us_until_it_dies() {
        let d = tempfile::tempdir().unwrap();
        let mut holder = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "platform::filelock::tests::holder_process",
                "--nocapture",
            ])
            .env(HOLD_DIR, d.path())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let deadline = Instant::now() + LONG;
        while !d.path().join("ready").exists() && Instant::now() < deadline {
            thread::sleep(STEP / 5);
        }
        let while_running = try_hold(d.path(), STEP).err();
        holder.kill().unwrap();
        holder.wait().unwrap();
        assert!(
            matches!(while_running, Some(LockError::Busy)),
            "{while_running:?}"
        );
        assert!(try_hold(d.path(), LONG).is_ok());
    }
}
