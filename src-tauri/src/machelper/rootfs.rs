//! `RootFiles`／`InstallFiles` 的 Unix 實作。
//!
//! 每次操作都從根目錄開始，逐層以 `openat(O_NOFOLLOW|O_DIRECTORY)` 走下去，並在已開啟的 fd 上
//! 確認擁有者與權限；最後一段也相對於已開啟的資料夾操作。檢查與使用的是同一個 fd，
//! 路徑在途中被換掉也只會失敗（避免 TOCTOU）。
//!
//! 只看擁有者與權限位元，不看 macOS 的 ACL：要在 root 擁有的項目上加 ACL 需要 root 權限。
//! 不檢查 hard link 數：一般使用者可以對讀得到的檔案建立 hard link，但改不了內容；
//! 若因此拒絕，反而讓任何人都能使小工具失效。
//!
//! `platform/securefs.rs` 有類似的 openat 包裝，但它依賴主程式的其他模組、規則也不同
//! （建立使用者自己的 0700 資料夾），所以這裡不共用。

use super::ports::{Held, InstallFiles, RootFiles};
use super::system::random_u64;
use std::ffi::CString;
use std::fs::{self, File, Metadata, Permissions, TryLockError};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{fchown, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

const DIR_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
/// O_NONBLOCK：路徑若是 FIFO，開啟時不會卡住（之後檢查種類會拒絕）。
const READ_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
const CREATE_FLAGS: libc::c_int =
    libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL | libc::O_NOFOLLOW | libc::O_CLOEXEC;
const LOCK_FLAGS: libc::c_int =
    libc::O_RDWR | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
/// 新檔案先以最小權限建立，寫完才放寬成目標權限。openat 是可變參數函式，mode 必須是 c_uint。
const NEW_FILE_MODE: libc::c_uint = 0o600;
const NEW_DIR_MODE: libc::mode_t = 0o700;
const GROUP_OTHER_WRITE: u32 = 0o022;

/// 以 `base` 為根目錄的檔案操作。
#[derive(Clone)]
pub struct RootFs {
    base: PathBuf,
    owner: u32,
    /// 新檔案的群組；None 代表沿用系統預設（只用於測試）。
    group: Option<u32>,
}

impl RootFs {
    /// 正式環境：根目錄是 `/`，擁有者必須是 root，新檔案屬於 root:wheel。
    pub fn system() -> Self {
        Self {
            base: PathBuf::from("/"),
            owner: 0,
            group: Some(0),
        }
    }

    fn check(&self, m: &Metadata, what: &str) -> io::Result<()> {
        if m.uid() != self.owner {
            return Err(denied(format!("{what}: unexpected owner")));
        }
        if m.mode() & GROUP_OTHER_WRITE != 0 {
            return Err(denied(format!("{what}: writable by group or others")));
        }
        Ok(())
    }

    /// 開啟並檢查一個檔案：必須是一般檔案，擁有者與權限符合規則。
    fn check_file(&self, f: &File, what: &str) -> io::Result<Metadata> {
        let m = f.metadata()?;
        if !m.is_file() {
            return Err(denied(format!("{what}: not a regular file")));
        }
        self.check(&m, what)?;
        Ok(m)
    }

    fn open_dir(&self, segments: &[&str]) -> io::Result<File> {
        let mut dir = fs::OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
            .open(&self.base)?;
        self.check(&dir.metadata()?, "base directory")?;
        for name in segments {
            dir = open_at(&dir, name, DIR_FLAGS, 0)?;
            self.check(&dir.metadata()?, name)?;
        }
        Ok(dir)
    }

    fn open_parent<'p>(&self, path: &'p str) -> io::Result<(File, &'p str)> {
        let (parents, leaf) = split(path)?;
        Ok((self.open_dir(&parents)?, leaf))
    }

    /// 給外部程式（visudo）、日誌輪替與列出資料夾使用的路徑；只在確認過整條路徑之後使用。
    /// 路徑上每一層都只有 root 能改，所以確認之後不會被其他人換掉。
    pub fn absolute(&self, path: &str) -> PathBuf {
        self.base.join(path.trim_start_matches('/'))
    }

    fn set_owner_and_mode(&self, f: &File, mode: u32) -> io::Result<()> {
        if let Some(group) = self.group {
            fchown(f, Some(self.owner), Some(group))?;
        }
        f.set_permissions(Permissions::from_mode(mode))
    }
}

fn denied(why: String) -> io::Error {
    io::Error::new(io::ErrorKind::PermissionDenied, why)
}

fn cstring(name: &str) -> io::Result<CString> {
    CString::new(name).map_err(|_| io::ErrorKind::InvalidInput.into())
}

/// 把絕對路徑拆成上層資料夾與最後一段；拒絕相對路徑、空的區段、`.`、`..` 與控制字元。
fn split(path: &str) -> io::Result<(Vec<&str>, &str)> {
    let mut segments: Vec<&str> = path
        .strip_prefix('/')
        .unwrap_or_default()
        .split('/')
        .collect();
    let bad = |s: &&str| s.is_empty() || matches!(*s, "." | "..") || s.contains(char::is_control);
    match segments.pop() {
        Some(leaf) if !bad(&leaf) && !segments.iter().any(bad) => Ok((segments, leaf)),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "not a normalized absolute path",
        )),
    }
}

/// `openat` 的安全包裝；`name` 必須是單一路徑區段。
fn open_at(dir: &File, name: &str, flags: libc::c_int, mode: libc::c_uint) -> io::Result<File> {
    let name = cstring(name)?;
    // SAFETY: dir 是有效的已開啟 fd；name 是以 NUL 結尾的有效 C 字串，呼叫期間保持有效；
    // mode 以 c_uint 傳給可變參數。
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) };
    if fd < 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fd 是 openat 剛回傳、尚未被任何人擁有的有效 fd，由 File 負責關閉。
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn check_result(r: libc::c_int) -> io::Result<()> {
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// 刪除檔案（`flags` 為 0）或空的資料夾（AT_REMOVEDIR）；不存在視為成功。
fn unlink_at(dir: &File, name: &str, flags: libc::c_int) -> io::Result<()> {
    let name = cstring(name)?;
    // SAFETY: dir 是有效的已開啟 fd；name 是以 NUL 結尾的有效 C 字串。
    ignore_missing(check_result(unsafe {
        libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags)
    }))
}

fn ignore_missing(r: io::Result<()>) -> io::Result<()> {
    match r {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

fn rename_at(dir: &File, from: &str, to: &str) -> io::Result<()> {
    let (from, to) = (cstring(from)?, cstring(to)?);
    let fd = dir.as_raw_fd();
    // SAFETY: fd 有效；from 與 to 都是以 NUL 結尾的有效 C 字串。
    check_result(unsafe { libc::renameat(fd, from.as_ptr(), fd, to.as_ptr()) })
}

/// 暫存檔名。含 `.`，所以放在 sudoers.d 時會被 sudo 略過（sudo 忽略含 `.` 的檔名）。
fn temp_name(leaf: &str) -> io::Result<String> {
    Ok(format!(".{leaf}.{:016x}.tmp", random_u64()?))
}

struct FileLock(#[allow(dead_code)] File); // 關閉檔案時釋放鎖

impl Held for FileLock {}

impl RootFiles for RootFs {
    fn read(&self, path: &str, max: u64) -> io::Result<Option<Vec<u8>>> {
        let opened = self
            .open_parent(path)
            .and_then(|(dir, leaf)| open_at(&dir, leaf, READ_FLAGS, 0));
        let f = match opened {
            Ok(f) => f,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let m = self.check_file(&f, path)?;
        let mut data = Vec::new();
        if m.len() <= max {
            f.take(max + 1).read_to_end(&mut data)?;
        }
        if m.len() > max || data.len() as u64 > max {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        Ok(Some(data))
    }

    fn write(&self, path: &str, data: &[u8], mode: u32) -> io::Result<()> {
        self.write_checked(path, data, mode, &|_| Ok(()))
    }

    fn remove(&self, path: &str) -> io::Result<()> {
        match self.open_parent(path) {
            Ok((dir, leaf)) => unlink_at(&dir, leaf, 0),
            Err(e) => ignore_missing(Err(e)),
        }
    }

    fn list(&self, dir: &str) -> io::Result<Vec<String>> {
        let (mut segments, leaf) = split(dir)?;
        segments.push(leaf);
        self.open_dir(&segments)?;
        let mut names = Vec::new();
        for entry in fs::read_dir(self.absolute(dir))? {
            let name = entry?.file_name().into_string();
            names.push(name.map_err(|_| denied(format!("{dir}: unexpected file name")))?);
        }
        Ok(names)
    }

    fn lock(&self, path: &str) -> io::Result<Box<dyn Held>> {
        let (dir, leaf) = self.open_parent(path)?;
        let f = open_at(&dir, leaf, LOCK_FLAGS, NEW_FILE_MODE)?;
        self.check_file(&f, path)?;
        match f.try_lock() {
            Ok(()) => Ok(Box::new(FileLock(f))),
            Err(TryLockError::WouldBlock) => Err(io::ErrorKind::WouldBlock.into()),
            Err(TryLockError::Error(e)) => Err(e),
        }
    }
}

impl InstallFiles for RootFs {
    fn ensure_dir(&self, path: &str, mode: u32) -> io::Result<()> {
        let (parent, leaf) = self.open_parent(path)?;
        let name = cstring(leaf)?;
        // SAFETY: parent 是有效的已開啟 fd；name 是以 NUL 結尾的有效 C 字串。
        let made =
            check_result(unsafe { libc::mkdirat(parent.as_raw_fd(), name.as_ptr(), NEW_DIR_MODE) });
        match made {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {} // 已存在的項目不信任，下面重新開啟並檢查
        }
        let dir = open_at(&parent, leaf, DIR_FLAGS, 0)?;
        self.check(&dir.metadata()?, path)?;
        self.set_owner_and_mode(&dir, mode)
    }

    fn remove_dir(&self, path: &str) -> io::Result<()> {
        match self.open_parent(path) {
            Ok((dir, leaf)) => unlink_at(&dir, leaf, libc::AT_REMOVEDIR),
            Err(e) => ignore_missing(Err(e)),
        }
    }

    fn write_checked(
        &self,
        path: &str,
        data: &[u8],
        mode: u32,
        check: &dyn Fn(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let (dir, leaf) = self.open_parent(path)?;
        let tmp = temp_name(leaf)?;
        let mut f = open_at(&dir, &tmp, CREATE_FLAGS, NEW_FILE_MODE)?;
        let result = f
            .write_all(data)
            .and_then(|()| self.set_owner_and_mode(&f, mode))
            .and_then(|()| f.sync_all())
            .and_then(|()| check(&self.absolute(path).with_file_name(&tmp)))
            .and_then(|()| rename_at(&dir, &tmp, leaf));
        if let Err(e) = result {
            // 只會是剛剛以 O_EXCL 建立的檔案；清除失敗也要一併回報
            return Err(match unlink_at(&dir, &tmp, 0) {
                Ok(()) => e,
                Err(e2) => io::Error::new(e.kind(), format!("{e}; cleanup failed: {e2}")),
            });
        }
        dir.sync_all() // 讓改名本身也寫入磁碟
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::Command;
    use std::sync::atomic::{AtomicU32, Ordering};

    /// 以暫存資料夾當作根目錄；測試結束時刪除。
    pub struct Root {
        dir: PathBuf,
        pub fs: RootFs,
    }

    impl Root {
        pub fn new() -> Self {
            static N: AtomicU32 = AtomicU32::new(0);
            let n = N.fetch_add(1, Ordering::Relaxed);
            let dir =
                std::env::temp_dir().join(format!("rdswitch-rootfs-{}-{n}", std::process::id()));
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, Permissions::from_mode(0o755)).unwrap();
            let owner = fs::metadata(&dir).unwrap().uid();
            let fs = RootFs {
                base: dir.clone(),
                owner,
                group: None,
            };
            Self { dir, fs }
        }

        pub fn at(&self, path: &str) -> PathBuf {
            self.dir.join(path.trim_start_matches('/'))
        }

        pub fn mkdir(&self, path: &str) {
            fs::create_dir(self.at(path)).unwrap();
            self.chmod(path, 0o755);
        }

        fn put(&self, path: &str, data: &[u8]) {
            fs::write(self.at(path), data).unwrap();
            self.chmod(path, 0o644);
        }

        pub fn chmod(&self, path: &str, mode: u32) {
            fs::set_permissions(self.at(path), Permissions::from_mode(mode)).unwrap();
        }

        pub fn names(&self, path: &str) -> Vec<String> {
            let mut v: Vec<String> = fs::read_dir(self.at(path))
                .unwrap()
                .map(|e| e.unwrap().file_name().into_string().unwrap())
                .collect();
            v.sort();
            v
        }
    }

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.dir);
        }
    }

    fn kind<T>(r: io::Result<T>) -> io::ErrorKind {
        r.map(|_| ()).unwrap_err().kind()
    }

    #[test]
    fn rejects_paths_that_are_not_normalized() {
        let r = Root::new();
        for bad in [
            "", "/", "a", "a/b", "//a", "/a//b", "/a/", "/./a", "/a/..", "/../a", "/a\0", "/a\n",
        ] {
            assert_eq!(
                kind(r.fs.read(bad, 10)),
                io::ErrorKind::InvalidInput,
                "{bad:?}"
            );
            assert_eq!(
                kind(r.fs.write(bad, b"", 0o600)),
                io::ErrorKind::InvalidInput
            );
        }
    }

    #[test]
    fn rejects_symlinks_anywhere_in_the_path() {
        let r = Root::new();
        r.mkdir("/real");
        r.put("/real/f", b"x");
        symlink(r.at("/real"), r.at("/link")).unwrap();
        symlink(r.at("/real/f"), r.at("/real/l")).unwrap();
        for path in ["/link/f", "/real/l"] {
            assert!(r.fs.read(path, 10).is_err(), "{path}");
        }
        assert!(r.fs.write("/link/new", b"x", 0o600).is_err());
        assert!(r.fs.list("/link").is_err());
        assert!(r.fs.lock("/real/l").is_err());
        assert!(r.fs.ensure_dir("/link", 0o755).is_err());
        assert_eq!(r.names("/real"), ["f", "l"]);
    }

    /// 寫入時若目標是 symlink：取代 symlink 本身，不寫到它指向的檔案。
    #[test]
    fn write_replaces_a_symlink_instead_of_following_it() {
        let r = Root::new();
        r.put("/victim", b"old");
        symlink(r.at("/victim"), r.at("/f")).unwrap();
        r.fs.write("/f", b"new", 0o600).unwrap();
        assert_eq!(fs::read(r.at("/victim")).unwrap(), b"old");
        assert!(fs::symlink_metadata(r.at("/f")).unwrap().is_file());
    }

    #[test]
    fn rejects_anything_others_can_write() {
        let r = Root::new();
        r.mkdir("/d");
        r.put("/d/f", b"x");
        for mode in [0o664, 0o646, 0o666] {
            r.chmod("/d/f", mode);
            assert_eq!(kind(r.fs.read("/d/f", 10)), io::ErrorKind::PermissionDenied);
            assert!(r.fs.lock("/d/f").is_err());
        }
        r.chmod("/d/f", 0o644);
        for mode in [0o775, 0o757, 0o1777] {
            r.chmod("/d", mode);
            assert!(r.fs.read("/d/f", 10).is_err());
            assert!(r.fs.write("/d/g", b"x", 0o600).is_err());
            assert!(r.fs.list("/d").is_err());
            assert!(r.fs.ensure_dir("/d", 0o755).is_err());
        }
        r.chmod("/d", 0o1755); // PrivilegedHelperTools 帶有 sticky bit，仍可接受
        assert!(r.fs.read("/d/f", 10).unwrap().is_some());
        r.chmod("/", 0o777);
        assert!(r.fs.read("/d/f", 10).is_err());
    }

    #[test]
    fn rejects_other_owners() {
        let mut r = Root::new();
        r.put("/f", b"x");
        r.fs.owner += 1;
        assert_eq!(kind(r.fs.read("/f", 10)), io::ErrorKind::PermissionDenied);
        assert!(r.fs.write("/g", b"x", 0o600).is_err());
        assert_eq!(r.names("/"), ["f"]);
    }

    #[test]
    fn rejects_special_files_without_blocking() {
        let r = Root::new();
        r.mkdir("/d");
        let made = Command::new("mkfifo").arg(r.at("/pipe")).status().unwrap();
        assert!(made.success());
        r.chmod("/pipe", 0o600);
        for path in ["/d", "/pipe"] {
            assert_eq!(
                kind(r.fs.read(path, 10)),
                io::ErrorKind::PermissionDenied,
                "{path}"
            );
        }
        assert!(r.fs.lock("/pipe").is_err());
    }

    #[test]
    fn read_is_bounded_and_reports_missing_files() {
        let r = Root::new();
        r.put("/f", b"12345");
        assert_eq!(r.fs.read("/f", 5).unwrap().as_deref(), Some(&b"12345"[..]));
        assert_eq!(kind(r.fs.read("/f", 4)), io::ErrorKind::FileTooLarge);
        assert_eq!(r.fs.read("/none", 5).unwrap(), None);
        assert_eq!(r.fs.read("/none/f", 5).unwrap(), None);
    }

    #[test]
    fn write_sets_the_mode_and_leaves_no_temporary_file() {
        let r = Root::new();
        for (data, mode) in [(b"one", 0o600), (b"two", 0o440), (b"six", 0o755)] {
            r.fs.write("/f", data, mode).unwrap();
            assert_eq!(fs::read(r.at("/f")).unwrap(), data);
            let m = fs::metadata(r.at("/f")).unwrap();
            assert_eq!(m.mode() & 0o7777, mode);
        }
        assert_eq!(r.names("/"), ["f"]);
        assert_eq!(
            kind(r.fs.write("/none/f", b"", 0o600)),
            io::ErrorKind::NotFound
        );
    }

    #[test]
    fn a_failed_check_keeps_the_old_file() {
        let r = Root::new();
        r.put("/rule", b"old");
        let result = r.fs.write_checked("/rule", b"new", 0o440, &|tmp| {
            assert_eq!(fs::read(tmp).unwrap(), b"new");
            assert!(tmp.file_name().unwrap().to_str().unwrap().contains('.'));
            Err(denied("rejected".into()))
        });
        assert_eq!(kind(result), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(r.at("/rule")).unwrap(), b"old");
        assert_eq!(r.names("/"), ["rule"]);
    }

    /// 取得剛被放開的鎖。其他測試同時啟動子行程時，子行程在 exec 之前會短暫持有鎖定檔的 fd，
    /// 所以要重試；正式的小工具只有一個執行緒，沒有這個情況。
    pub fn lock_soon(fs: &RootFs, path: &str) -> Box<dyn Held> {
        for _ in 0..500 {
            match fs.lock(path) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    std::thread::sleep(std::time::Duration::from_millis(10));
                }
                other => return other.unwrap(),
            }
        }
        panic!("{path}: still locked");
    }

    #[test]
    fn lock_is_exclusive_and_released_on_drop() {
        let r = Root::new();
        let held = r.fs.lock("/lock").unwrap();
        assert_eq!(kind(r.fs.lock("/lock")), io::ErrorKind::WouldBlock);
        drop(held);
        drop(lock_soon(&r.fs, "/lock"));
        assert_eq!(kind(r.fs.lock("/none/lock")), io::ErrorKind::NotFound);
        let mode = fs::metadata(r.at("/lock")).unwrap().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn directories() {
        let r = Root::new();
        r.fs.ensure_dir("/d", 0o755).unwrap();
        r.fs.ensure_dir("/d/e", 0o700).unwrap();
        r.fs.ensure_dir("/d/e", 0o700).unwrap(); // 可重複執行
        assert_eq!(fs::metadata(r.at("/d/e")).unwrap().mode() & 0o7777, 0o700);
        assert!(r.fs.ensure_dir("/none/e", 0o700).is_err());
        r.put("/d/e/f", b"");
        assert_eq!(r.fs.list("/d/e").unwrap(), ["f"]);
        assert!(r.fs.remove_dir("/d/e").is_err()); // 不是空的
        r.fs.remove("/d/e/f").unwrap();
        r.fs.remove("/d/e/f").unwrap();
        r.fs.remove_dir("/d/e").unwrap();
        r.fs.remove_dir("/d/e").unwrap();
        assert_eq!(r.names("/d"), Vec::<String>::new());
    }
}
