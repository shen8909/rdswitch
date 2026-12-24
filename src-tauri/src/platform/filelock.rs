//! 跨行程的互斥鎖：對檔案上鎖，持有者當掉時由作業系統釋放。
//!
//! 同一台電腦同時登入多人時，每個工作階段各有一個 rdswitch（single-instance 只擋同一個
//! 工作階段），日誌與 RustDesk 服務設定卻是共用的。不用具名 mutex：一般使用者可以搶先建立
//! 同名的 mutex 並一直佔住；鎖檔放在一般使用者開不了的地方就沒有這個問題。

use super::securefs::{self, SecureDir};
#[cfg(windows)]
use super::winadminfile;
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

/// 「變更設定」的鎖檔名稱。
pub const OPERATION_LOCK: &str = "operation.lock";

/// 開啟只有同一個使用者（或同樣以 root 執行）的行程會用到的操作鎖。
pub fn open_own(dir: &Path, strict: bool) -> io::Result<FileLock> {
    FileLock::open(
        &securefs::prepare_private_dir(dir, strict)?,
        OPERATION_LOCK,
        strict,
    )
}

/// 開啟同一個帳號的行程共用的鎖，保護這個帳號自己的設定檔。`strict` 只決定路徑的檢查：
/// 檔案放在使用者自己的資料夾，不可設成只有管理員能開啟。
pub fn open_preferences(dir: &Path, strict: bool) -> io::Result<FileLock> {
    let dir = securefs::prepare_private_dir(dir, strict)?;
    FileLock::open(&dir, "preferences.lock", false)
}

/// 開啟全機共用的操作鎖。`dir` 由這裡建立，一般使用者連開啟它都不行：能以唯讀開啟資料夾的人
/// 就能不給任何共用權限，讓其他人都開不了，所以不能放在可讀取的日誌資料夾。
#[cfg(windows)]
pub fn open_shared(dir: &Path) -> io::Result<FileLock> {
    let _dir = winadminfile::prepare_dir(dir)?; // 開檔期間資料夾不可被換掉
    let file = winadminfile::open_or_create(&dir.join(OPERATION_LOCK))?;
    Ok(FileLock { file })
}

/// 開啟全機共用的操作鎖，規則與 root 執行的切換腳本相同（見 `elevate::exclusive`），
/// 兩邊才會鎖到同一個對象：優先用 root 的家目錄；它是連結、不存在，或一般使用者開得了它時，
/// 改用 `lock_file`。
#[cfg(all(unix, not(target_os = "macos")))]
pub fn open_shared(root_home: &Path, lock_file: &Path) -> io::Result<FileLock> {
    use std::os::unix::fs::OpenOptionsExt;
    // 不建立資料夾，也不跟隨連結
    let home = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(root_home);
    if let Ok(file) = home {
        if is_private(&file)? {
            return Ok(FileLock { file });
        }
    }
    let (Some(dir), Some(name)) = (lock_file.parent(), lock_file.file_name()) else {
        return Err(io::ErrorKind::InvalidInput.into());
    };
    let dir = securefs::prepare_dir(dir, true)?;
    let file = dir.open_lock_file(&name.to_string_lossy(), true)?;
    if is_private(&file)? {
        Ok(FileLock { file })
    } else {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "readable by other users",
        ))
    }
}

/// 屬於自己，而且群組與其他人都不能讀取（能讀取就能佔住鎖）。有 ACL 時群組位元是它的上限，一併涵蓋。
#[cfg(all(unix, not(target_os = "macos")))]
fn is_private(file: &File) -> io::Result<bool> {
    use std::os::unix::fs::MetadataExt;
    let m = file.metadata()?;
    // SAFETY: geteuid 不接受參數、不會失敗，也沒有副作用。
    Ok(m.uid() == unsafe { libc::geteuid() } && m.mode() & 0o044 == 0)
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
        hold(open_own(dir, false)?, limit)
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

    /// root 的家目錄可被其他人讀取時不能用它上鎖，改用另外的鎖檔；鎖檔本身也要通過同樣的檢查。
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_readable_root_home_is_not_used_as_the_lock() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let (home, lock) = (d.path().join("home"), d.path().join("run.lock"));
        std::fs::create_dir(&home).unwrap();
        let mode = |p: &Path, m| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        for private in [0o700, 0o711] {
            mode(&home, private);
            open_shared(&home, &lock).unwrap();
            assert!(!lock.exists(), "{private:o}");
        }
        for readable in [0o755, 0o750, 0o704] {
            mode(&home, readable);
            let _held = hold(open_shared(&home, &lock).unwrap(), Duration::ZERO).unwrap();
            let made = std::fs::metadata(&lock).unwrap().permissions().mode();
            assert_eq!(made & 0o777, 0o600);
            let again = hold(open_shared(&home, &lock).unwrap(), Duration::ZERO);
            assert!(matches!(again, Err(LockError::Busy)));
        }
        // 是連結（即使指向安全的資料夾）或不存在時也一樣，而且不可把它建立出來
        std::fs::remove_file(&lock).unwrap();
        mode(&home, 0o700);
        let link = d.path().join("link");
        std::os::unix::fs::symlink(&home, &link).unwrap();
        let missing = d.path().join("missing");
        for unusable in [&link, &missing] {
            open_shared(unusable, &lock).unwrap();
            assert!(lock.exists());
            std::fs::remove_file(&lock).unwrap();
        }
        assert!(!missing.exists());

        mode(&home, 0o755);
        std::fs::write(&lock, "").unwrap();
        mode(&lock, 0o644);
        assert!(open_shared(&home, &lock).is_err());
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

    /// 提升權限時路徑檢查較嚴格，但鎖檔屬於使用者，不套用只給管理員的權限。
    #[test]
    fn the_preferences_lock_is_shared_by_the_same_account() {
        let d = tempfile::tempdir().unwrap();
        #[cfg(windows)]
        let dir = securefs::long_path(d.path()).unwrap();
        #[cfg(unix)]
        let dir = d.path().canonicalize().unwrap();
        for strict in [true, false] {
            let open = || open_preferences(&dir, strict).unwrap();
            let _held = hold(open(), Duration::ZERO).unwrap();
            let second = hold(open(), Duration::ZERO);
            assert!(matches!(second, Err(LockError::Busy)), "{strict}");
        }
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
