//! macOS 的更新安裝：能直接替換就以使用者身分替換；需要授權時由 root 自行核對、解壓並安裝。
//!
//! 不使用更新外掛的安裝步驟：它需要授權時，是讓 root 把「使用者解壓好的 App」搬進去，
//! 授權視窗開著的時候可以被換掉，而且裝好的 App 仍屬於該使用者，之後隨時能被改寫，
//! 其他人（包括管理員）執行的就是被改過的程式。這裡改為 root 只收壓縮檔，核對後自己解壓。
//!
//! 不能「先檢查權限，可寫才交給外掛」：檢查之後權限或旗標可以再被改掉，外掛就會走回它的授權步驟。

use super::rootstep::{self, Fingerprint, RootStepError};
use crate::elevate::{sh_quote, valid_abs_path, SAFE_PATH};
use crate::trust::{self, NodeFacts};
use std::fs;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// root 的家目錄：只有 root 可讀寫，且與 /Applications 在同一個磁碟卷宗，能以改名的方式搬移。
pub const ROOT_WORK: &str = "/private/var/root";
/// macOS 的 admin 群組。
const ADMIN_GID: u32 = 80;
const SH: &str = "/bin/sh";
const TAR: &str = "/usr/bin/tar";
const LOCALE: &str = "en_US.UTF-8";
/// osascript 回報「使用者取消」的錯誤編號。
const USER_CANCELED: i32 = -128;

/// 以參數傳入指令與提示文字，不把它們拼進 AppleScript。
const APPLESCRIPT: [&str; 3] = [
    "on run argv",
    "do shell script (item 1 of argv) with prompt (item 2 of argv) with administrator privileges",
    "end run",
];

/// 以 root 執行的腳本。參數：
/// `$1` 暫存區的上層、`$2` 更新壓縮檔、`$3` SHA-256、`$4` 位元組數、`$5` 要替換的 App。
///
/// - 只使用複製到暫存區、核對過的那一份；`$2` 在使用者可寫的位置，之後不再讀取。
/// - 解壓到只有 root 可進入的資料夾。tar 預設就拒絕 `..`、絕對路徑與穿過 symlink 的項目；
///   解壓後再確認只有一般檔案與資料夾（目前的 App 不含任何連結；日後若內含 framework 要一併調整）。
/// - 不採用壓縮檔記載的擁有者與 setuid 等權限：結果由 root 擁有，其他人只能讀取與執行。
/// - 替換期間忽略訊號，不會停在 App 已移走、新的還沒放好的狀態；放不進去就還原，
///   還原也失敗則保留舊版。
const SCRIPT: &str = r#"set -eu
PATH=/usr/bin:/bin:/usr/sbin:/sbin; export PATH
LC_ALL=en_US.UTF-8; export LC_ALL
umask 022
cd /
fail() { echo "rdswitch: $2" >&2; exit "$1"; }
if [ -L "$5" ] || [ ! -d "$5" ]; then fail 66 "not an app folder: $5"; fi
work=$(/usr/bin/mktemp -d "$1/rdswitch-update.XXXXXXXXXX")
keep=
trap '[ -n "$keep" ] || /bin/rm -rf "$work"' EXIT
trap 'exit 129' HUP INT TERM
/usr/bin/head -c "$4" < "$2" > "$work/update.tar.gz"
sum=$(/usr/bin/shasum -a 256 "$work/update.tar.gz")
if [ "${sum%% *}" != "$3" ]; then fail 65 "checksum mismatch"; fi
new="$work/new.app"
/bin/mkdir "$new"
/usr/bin/tar -x -z -f "$work/update.tar.gz" -C "$new" --strip-components 1 --no-same-owner --no-same-permissions
odd=$(/usr/bin/find "$new" ! -type f ! -type d -o -type f -links +1)
if [ -n "$odd" ]; then fail 66 "the update contains links or special files"; fi
if [ ! -f "$new/Contents/Info.plist" ] || [ ! -d "$new/Contents/MacOS" ]; then fail 66 "the update is not an app"; fi
/bin/chmod -R u+rwX,go+rX,go-w "$new"
trap '' HUP INT TERM
/bin/mv "$5" "$work/old.app"
if ! /bin/mv "$new" "$5"; then
  if /bin/mv "$work/old.app" "$5"; then fail 67 "could not move the new version into place"; fi
  keep=1
  fail 68 "could not move the new version into place; the previous version is in $work"
fi
/usr/bin/touch "$5"
"#;

#[derive(Debug)]
pub enum MacUpdateError {
    /// 執行中的程式不在 `.app` 裡（例如開發時直接執行）。
    NotInBundle(PathBuf),
    /// App 的位置無法安全地以 root 替換。
    UnsafeLocation {
        path: PathBuf,
        reason: String,
    },
    Io(io::Error),
    /// 替換失敗，舊版也沒能放回原位；舊版保留在這個路徑。
    NotRestored(PathBuf),
    RootStep(RootStepError),
}

impl From<io::Error> for MacUpdateError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

/// 執行檔所在的 App（`X.app/Contents/MacOS/程式`）。`exe` 必須已解析 symlink。
pub fn bundle_of(exe: &Path) -> Result<&Path, MacUpdateError> {
    let find = || {
        let macos = exe.parent()?;
        let contents = macos.parent()?;
        let bundle = contents.parent()?;
        (macos.file_name()? == "MacOS"
            && contents.file_name()? == "Contents"
            && bundle.extension()? == "app")
            .then_some(bundle)
    };
    find().ok_or_else(|| MacUpdateError::NotInBundle(exe.to_path_buf()))
}

/// 以 `archive`（已通過簽章驗證的 .app.tar.gz）替換 `bundle`。
///
/// 先以使用者身分替換；只有在權限不足時才呼叫 `as_root`，傳入壓縮檔的位置與它應有的指紋。
/// `temp` 是使用者的暫存資料夾。
pub fn install(
    bundle: &Path,
    archive: &[u8],
    temp: &Path,
    as_root: &dyn Fn(&Path, &Fingerprint) -> Result<(), MacUpdateError>,
) -> Result<(), MacUpdateError> {
    let staging = staging_dir(bundle, temp)?;
    let dir = staging.path().canonicalize()?;
    let package = dir.join("update.app.tar.gz");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&package)?
        .write_all(archive)?;
    let (staged, backup) = (dir.join("new.app"), dir.join("old.app"));
    extract(&package, &staged)?;
    match replace(bundle, &staged, &backup) {
        Ok(()) => {
            // 讓 Finder 與 LaunchServices 重新讀取 App；失敗不影響更新
            let now = std::time::SystemTime::now();
            if let Err(e) = fs::File::open(bundle).and_then(|f| f.set_modified(now)) {
                crate::logging::warn("updater", &format!("無法更新 App 的修改時間：{e}"));
            }
            Ok(())
        }
        Err(ReplaceError::Denied) => as_root(&package, &Fingerprint::of(archive)),
        Err(ReplaceError::Failed(e)) => Err(e.into()),
        Err(ReplaceError::NotRestored) => {
            let _ = staging.keep();
            Err(MacUpdateError::NotRestored(backup))
        }
    }
}

/// 只有自己可進入的暫存資料夾，與 App 在同一個磁碟卷宗（改名無法跨卷宗）：
/// 優先放在使用者的暫存資料夾，不同卷宗時放在 App 旁邊。
fn staging_dir(bundle: &Path, temp: &Path) -> io::Result<tempfile::TempDir> {
    let volume = fs::symlink_metadata(bundle)?.dev();
    let parent = bundle.parent().unwrap_or(temp);
    let base = [temp, parent]
        .into_iter()
        .find(|d| d.metadata().is_ok_and(|m| m.dev() == volume))
        .ok_or_else(|| io::Error::other("no temporary folder on the app's volume"))?;
    tempfile::Builder::new()
        .prefix("rdswitch-update-")
        .permissions(fs::Permissions::from_mode(0o700))
        .tempdir_in(base)
}

/// 以使用者身分解壓到新建立的 `dest`，去掉壓縮檔裡最外層的資料夾名稱。
fn extract(package: &Path, dest: &Path) -> io::Result<()> {
    fs::create_dir(dest)?;
    let out = Command::new(TAR)
        .env_clear()
        .env("PATH", SAFE_PATH)
        .env("LC_ALL", LOCALE)
        .args(["-x", "-z", "-f"])
        .arg(package)
        .arg("-C")
        .arg(dest)
        .args(["--strip-components", "1"])
        .args(["--no-same-owner", "--no-same-permissions"])
        .stdin(Stdio::null())
        .output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(io::Error::other(format!("tar: {stderr}")));
    }
    if !dest.join("Contents/Info.plist").is_file() || !dest.join("Contents/MacOS").is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the update is not an app",
        ));
    }
    // 其他使用者也要能執行
    fs::set_permissions(dest, fs::Permissions::from_mode(0o755))
}

#[derive(Debug)]
enum ReplaceError {
    /// 權限不足；`target` 沒有變動。
    Denied,
    /// 其他原因；`target` 沒有變動。
    Failed(io::Error),
    /// `target` 已移到備份位置而且放不回去。
    NotRestored,
}

impl From<io::Error> for ReplaceError {
    fn from(e: io::Error) -> Self {
        if e.kind() == io::ErrorKind::PermissionDenied {
            Self::Denied
        } else {
            Self::Failed(e)
        }
    }
}

/// 把 `staged` 放到 `target`。檔案系統支援時一次對調，途中不會沒有 App；
/// 不支援時改為兩次改名，第二次失敗就還原。
fn replace(target: &Path, staged: &Path, backup: &Path) -> Result<(), ReplaceError> {
    match swap(staged, target) {
        Ok(()) => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => return Err(e.into()),
        Err(e) => crate::logging::info("updater", &format!("無法直接對調，改用改名：{e}")),
    }
    fs::rename(target, backup)?;
    if let Err(e) = fs::rename(staged, target) {
        return Err(match fs::rename(backup, target) {
            Ok(()) => e.into(),
            Err(_) => ReplaceError::NotRestored,
        });
    }
    Ok(())
}

/// 對調兩個路徑（APFS 支援；其他檔案系統會回傳錯誤）。
#[cfg(target_os = "macos")]
fn swap(a: &Path, b: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let a = CString::new(a.as_os_str().as_bytes())?;
    let b = CString::new(b.as_os_str().as_bytes())?;
    // SAFETY: 兩個指標都是以 NUL 結尾的有效字串，呼叫期間不會被釋放；函式只讀取它們。
    if unsafe { libc::renamex_np(a.as_ptr(), b.as_ptr(), libc::RENAME_SWAP) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "macos"))]
fn swap(_a: &Path, _b: &Path) -> io::Result<()> {
    Err(io::ErrorKind::Unsupported.into())
}

/// 要求管理員授權，由 root 核對並安裝。`prompt` 是授權視窗的說明。
///
/// App 的上層必須全部由 root 控制（只另外允許 admin 群組可寫）；否則一般使用者能在
/// 授權後改變路徑指向的位置。
pub fn install_as_root(
    bundle: &Path,
    package: &Path,
    expected: &Fingerprint,
    prompt: &str,
    lstat: &dyn Fn(&Path) -> io::Result<NodeFacts>,
) -> Result<(), MacUpdateError> {
    check_location(bundle, lstat)?;
    if fs::symlink_metadata(bundle)?.dev() != fs::symlink_metadata(ROOT_WORK)?.dev() {
        return Err(MacUpdateError::UnsafeLocation {
            path: bundle.to_path_buf(),
            reason: "not on the system volume".into(),
        });
    }
    let command = shell_command(ROOT_WORK, package, expected, bundle)?;
    let out = Command::new("/usr/bin/osascript")
        .env_clear()
        .env("PATH", SAFE_PATH)
        .env("LC_ALL", LOCALE)
        .current_dir("/")
        .args(APPLESCRIPT.iter().flat_map(|line| ["-e", line]))
        .args([&command, prompt])
        .stdin(Stdio::null())
        .output()
        .map_err(|e| MacUpdateError::RootStep(RootStepError::Start(e)))?;
    let number = error_number(&String::from_utf8_lossy(&out.stderr));
    rootstep::check(&out, number, number == Some(USER_CANCELED)).map_err(MacUpdateError::RootStep)
}

fn check_location(
    bundle: &Path,
    lstat: &dyn Fn(&Path) -> io::Result<NodeFacts>,
) -> Result<(), MacUpdateError> {
    let parent = bundle.parent().unwrap_or(bundle);
    trust::check_admin_dir_chain(parent, ADMIN_GID, lstat).map_err(|u| {
        MacUpdateError::UnsafeLocation {
            path: u.path().to_path_buf(),
            reason: u.reason(),
        }
    })
}

/// 給 `do shell script` 執行的一行指令：每個參數都以單引號包住。
fn shell_command(
    work_root: &str,
    package: &Path,
    expected: &Fingerprint,
    bundle: &Path,
) -> Result<String, MacUpdateError> {
    let text = |p: &Path| {
        p.to_str()
            .filter(|s| valid_abs_path(s))
            .map(sh_quote)
            .ok_or_else(|| MacUpdateError::UnsafeLocation {
                path: p.to_path_buf(),
                reason: "unsupported characters in the path".into(),
            })
    };
    Ok(format!(
        "{SH} -c {} rdswitch-update {} {} {} {} {}",
        sh_quote(SCRIPT),
        sh_quote(work_root),
        text(package)?,
        sh_quote(&expected.sha256),
        expected.len,
        text(bundle)?,
    ))
}

/// osascript 的錯誤訊息以 `(編號)` 結尾；`do shell script` 的編號就是指令的結束碼。
fn error_number(stderr: &str) -> Option<i32> {
    let (_, tail) = stderr.trim_end().strip_suffix(')')?.rsplit_once('(')?;
    tail.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;
    use std::process::Output;

    const FILE: u8 = b'0';
    const HARD_LINK: u8 = b'1';
    const SYMLINK: u8 = b'2';
    const DIR: u8 = b'5';

    /// 手工組出 tar 項目，才能放進正常工具不會產生的惡意內容。
    fn entry(kind: u8, mode: u32, name: &str, link: &str, data: &[u8]) -> Vec<u8> {
        let mut h = vec![0u8; 512];
        let mut put = |at: usize, s: &[u8]| h[at..at + s.len()].copy_from_slice(s);
        put(0, name.as_bytes());
        put(100, format!("{mode:07o}\0").as_bytes());
        put(108, b"0001000\0");
        put(116, b"0001000\0");
        put(124, format!("{:011o}\0", data.len()).as_bytes());
        put(136, b"00000000000\0");
        put(148, b"        ");
        put(156, &[kind]);
        put(157, link.as_bytes());
        put(257, b"ustar\x0000");
        let sum: u32 = h.iter().map(|b| u32::from(*b)).sum();
        h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        h.extend_from_slice(data);
        h.resize(h.len().next_multiple_of(512), 0);
        h
    }

    fn targz(entries: &[Vec<u8>]) -> Vec<u8> {
        let mut z = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
        for e in entries {
            z.write_all(e).unwrap();
        }
        z.write_all(&[0; 1024]).unwrap();
        z.finish().unwrap()
    }

    /// 正常的更新檔，後面再加上 `extra`。
    fn update_with(extra: &[Vec<u8>]) -> Vec<u8> {
        let mut all = vec![
            entry(DIR, 0o755, "rdswitch.app/", "", b""),
            entry(DIR, 0o755, "rdswitch.app/Contents/", "", b""),
            entry(FILE, 0o644, "rdswitch.app/Contents/Info.plist", "", b"new"),
            entry(DIR, 0o755, "rdswitch.app/Contents/MacOS/", "", b""),
            entry(
                FILE,
                0o755,
                "rdswitch.app/Contents/MacOS/rdswitch",
                "",
                b"new",
            ),
        ];
        all.extend_from_slice(extra);
        targz(&all)
    }

    struct Sandbox {
        _dir: tempfile::TempDir,
        base: PathBuf,
    }

    impl Sandbox {
        /// App 的路徑含空白、單引號與雙引號，同時驗證整行指令的跳脫。
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let base = dir.path().canonicalize().unwrap(); // macOS 的 /var 是 symlink
            let s = Self { _dir: dir, base };
            for d in ["root work", "temp", "apps", "outside"] {
                fs::create_dir(s.path(d)).unwrap();
            }
            fs::create_dir_all(s.app().join("Contents/MacOS")).unwrap();
            fs::write(s.app().join("Contents/Info.plist"), "old").unwrap();
            s
        }

        fn path(&self, name: &str) -> PathBuf {
            self.base.join(name)
        }

        fn app(&self) -> PathBuf {
            self.path("apps/it's \"rd\" switch.app")
        }

        fn version(&self) -> String {
            fs::read_to_string(self.app().join("Contents/Info.plist")).unwrap()
        }

        /// 與 `do shell script` 相同：把整行指令交給 sh。`package` 是磁碟上實際的檔案。
        fn root_step(&self, package: &Path, expected: &Fingerprint) -> Output {
            let root = self.path("root work");
            let line =
                shell_command(root.to_str().unwrap(), package, expected, &self.app()).unwrap();
            let out = Command::new(SH).args(["-c", &line]).output().unwrap();
            // 不論成敗都不留下暫存區
            assert_eq!(fs::read_dir(&root).unwrap().count(), 0, "{out:?}");
            out
        }

        fn root_install(&self, archive: &[u8]) -> Output {
            let package = self.path("temp/update.tar.gz");
            fs::write(&package, archive).unwrap();
            self.root_step(&package, &Fingerprint::of(archive))
        }

        /// 執行改過的腳本，用來模擬正常情況下做不出來的環境。
        fn run_script(&self, script: &str) -> Output {
            let archive = update_with(&[]);
            let package = self.path("temp/update.tar.gz");
            fs::write(&package, &archive).unwrap();
            let expected = Fingerprint::of(&archive);
            Command::new(SH)
                .args(["-c", script, "t"])
                .arg(self.path("root work"))
                .arg(&package)
                .args([&expected.sha256, &expected.len.to_string()])
                .arg(self.app())
                .output()
                .unwrap()
        }

        /// 被拒絕：結束碼相符、舊版原封不動、App 旁邊與外部資料夾都沒有多出東西。
        #[track_caller]
        fn assert_refused(&self, out: &Output, code: i32) {
            assert_eq!(out.status.code(), Some(code), "{out:?}");
            self.assert_untouched();
        }

        #[track_caller]
        fn assert_untouched(&self) {
            assert_eq!(self.version(), "old");
            assert_eq!(fs::read_dir(self.path("apps")).unwrap().count(), 1);
            assert_eq!(fs::read_dir(self.path("outside")).unwrap().count(), 0);
        }
    }

    fn mode(p: &Path) -> u32 {
        fs::symlink_metadata(p).unwrap().mode() & 0o7777
    }

    fn never_as_root(_: &Path, _: &Fingerprint) -> Result<(), MacUpdateError> {
        panic!("不應該要求授權");
    }

    #[test]
    fn root_step_replaces_the_app_and_drops_unsafe_permissions() {
        let s = Sandbox::new();
        let exe = "rdswitch.app/Contents/MacOS/helper";
        let out = s.root_install(&update_with(&[entry(FILE, 0o6777, exe, "", b"x")]));
        assert!(out.status.success(), "{out:?}");
        assert_eq!(s.version(), "new");
        let app = s.app();
        assert_eq!(mode(&app), 0o755);
        assert_eq!(mode(&app.join("Contents/MacOS/rdswitch")), 0o755);
        assert_eq!(mode(&app.join("Contents/Info.plist")), 0o644);
        // setuid、setgid 與其他人可寫都不保留
        assert_eq!(mode(&app.join("Contents/MacOS/helper")), 0o755);
        assert_eq!(fs::read_dir(s.path("apps")).unwrap().count(), 1);
    }

    /// 授權視窗開著時壓縮檔被換掉：root 核對不符，不安裝。
    #[test]
    fn root_step_refuses_a_swapped_archive() {
        let s = Sandbox::new();
        let good = update_with(&[]);
        let evil = update_with(&[entry(FILE, 0o755, "rdswitch.app/evil", "", b"x")]);
        let package = s.path("temp/update.tar.gz");
        for bad in [&evil[..], &good[..good.len() - 1], b""] {
            fs::write(&package, bad).unwrap();
            s.assert_refused(&s.root_step(&package, &Fingerprint::of(&good)), 65);
        }
        // 換成指向機密檔案的連結：同樣不符，也不會把內容印出來
        fs::write(s.path("secret"), "TOP-SECRET").unwrap();
        fs::remove_file(&package).unwrap();
        symlink(s.path("secret"), &package).unwrap();
        let out = s.root_step(&package, &Fingerprint::of(&good));
        s.assert_refused(&out, 65);
        assert!(!format!("{out:?}").contains("TOP-SECRET"));
    }

    /// 即使指紋相符，也不接受連結、特殊檔案，或不是 App 的內容。
    #[test]
    fn root_step_refuses_links_and_archives_that_are_not_an_app() {
        let link = |kind, to: &str| entry(kind, 0o755, "rdswitch.app/Contents/l", to, b"");
        for odd in [
            link(SYMLINK, "/etc/passwd"),
            link(SYMLINK, "Info.plist"),
            link(HARD_LINK, "rdswitch.app/Contents/Info.plist"),
            entry(b'6', 0o644, "rdswitch.app/Contents/fifo", "", b""),
        ] {
            let s = Sandbox::new();
            let out = s.root_install(&update_with(&[odd]));
            assert!(!out.status.success(), "{out:?}");
            s.assert_untouched();
        }
        let s = Sandbox::new();
        let other = targz(&[entry(FILE, 0o644, "x/readme", "", b"x")]);
        s.assert_refused(&s.root_install(&other), 66);
        // 不是壓縮檔
        let out = s.root_install(b"not a gzip");
        assert!(!out.status.success());
        s.assert_untouched();
    }

    /// 路徑穿越：`..`、絕對路徑、穿過 symlink 寫入，都不可以寫到暫存區以外。
    #[test]
    fn archives_cannot_write_outside_the_staging_folder() {
        let s = Sandbox::new();
        let outside = s.path("outside");
        let target = outside.join("pwned");
        let abs = target.to_str().unwrap();
        assert!(abs.len() <= 100, "tar 的名稱欄位放不下：{abs}");
        let hostile = [
            vec![entry(
                FILE,
                0o644,
                "rdswitch.app/../../../outside/pwned",
                "",
                b"x",
            )],
            vec![entry(FILE, 0o644, "../../outside/pwned", "", b"x")],
            vec![entry(FILE, 0o644, abs, "", b"x")],
            vec![
                entry(
                    SYMLINK,
                    0o755,
                    "rdswitch.app/out",
                    outside.to_str().unwrap(),
                    b"",
                ),
                entry(FILE, 0o644, "rdswitch.app/out/pwned", "", b"x"),
            ],
        ];
        for extra in hostile {
            let archive = update_with(&extra);
            s.root_install(&archive);
            assert_eq!(fs::read_dir(&outside).unwrap().count(), 0, "root 步驟");
            let _ = install(&s.app(), &archive, &s.path("temp"), &never_as_root);
            assert_eq!(fs::read_dir(&outside).unwrap().count(), 0, "一般步驟");
        }
    }

    #[test]
    fn root_step_refuses_a_target_that_is_not_a_real_folder() {
        let s = Sandbox::new();
        let real = s.path("apps/real");
        fs::rename(s.app(), &real).unwrap();
        symlink(&real, s.app()).unwrap();
        assert_eq!(s.root_install(&update_with(&[])).status.code(), Some(66));
        assert_eq!(s.version(), "old");
        fs::remove_file(s.app()).unwrap();
        assert_eq!(s.root_install(&update_with(&[])).status.code(), Some(66));
        assert!(!s.app().exists());
    }

    /// 腳本不靠 PATH 找任何程式。GNU tar 會另外執行 gzip（macOS 的 tar 不會），所以只提供它。
    #[test]
    fn the_script_uses_absolute_paths_only() {
        assert!(SCRIPT.contains(&format!("PATH={SAFE_PATH}; ")));
        assert!(SCRIPT.contains(&format!("LC_ALL={LOCALE}; ")));
        let s = Sandbox::new();
        let bin = s.path("bin");
        fs::create_dir(&bin).unwrap();
        symlink("/usr/bin/gzip", bin.join("gzip")).unwrap();
        let out = s.run_script(&SCRIPT.replace(SAFE_PATH, bin.to_str().unwrap()));
        assert!(out.status.success(), "{out:?}");
        assert_eq!(s.version(), "new");
    }

    /// 新版放不進去：還原舊版；連還原也失敗時保留舊版並說明位置，不可清掉。
    #[test]
    fn root_step_keeps_the_previous_app_when_the_move_fails() {
        let put_new = "! /bin/mv \"$new\" \"$5\"";
        let put_back = "if /bin/mv \"$work/old.app\" \"$5\"";
        assert!(SCRIPT.contains(put_new) && SCRIPT.contains(put_back));
        let failing = SCRIPT.replace(put_new, "! false");

        let s = Sandbox::new();
        s.assert_refused(&s.run_script(&failing), 67);
        assert_eq!(fs::read_dir(s.path("root work")).unwrap().count(), 0);

        let s = Sandbox::new();
        let out = s.run_script(&failing.replace(put_back, "if false"));
        assert_eq!(out.status.code(), Some(68), "{out:?}");
        let left = fs::read_dir(s.path("root work")).unwrap().next();
        let left = left.unwrap().unwrap().path();
        assert!(String::from_utf8_lossy(&out.stderr).contains(left.to_str().unwrap()));
        let plist = left.join("old.app/Contents/Info.plist");
        assert_eq!(fs::read_to_string(plist).unwrap(), "old");
    }

    /// 使用者自己可寫的位置：直接替換，不要求授權，也不留下暫存檔。
    #[test]
    fn a_writable_app_is_replaced_without_authorization() {
        let s = Sandbox::new();
        install(&s.app(), &update_with(&[]), &s.path("temp"), &never_as_root).unwrap();
        assert_eq!(s.version(), "new");
        assert_eq!(mode(&s.app()), 0o755);
        assert_eq!(fs::read_dir(s.path("temp")).unwrap().count(), 0);
        assert_eq!(fs::read_dir(s.path("apps")).unwrap().count(), 1);
    }

    /// 權限不足：交給 root 的是原本的壓縮檔與它的指紋，不是解壓後的內容。
    #[test]
    fn a_protected_app_goes_through_the_root_step() {
        // SAFETY: geteuid 沒有前置條件，也不會失敗。
        if unsafe { libc::geteuid() } == 0 {
            eprintln!("略過：root 不受資料夾權限限制");
            return;
        }
        let s = Sandbox::new();
        let archive = update_with(&[]);
        let apps = s.path("apps");
        fs::set_permissions(&apps, fs::Permissions::from_mode(0o555)).unwrap();
        let asked = std::cell::Cell::new(false);
        let r = install(&s.app(), &archive, &s.path("temp"), &|package, expected| {
            asked.set(true);
            assert_eq!(fs::read(package).unwrap(), archive);
            assert_eq!(mode(package), 0o600);
            assert_eq!(*expected, Fingerprint::of(&archive));
            Err(MacUpdateError::RootStep(RootStepError::Cancelled))
        });
        fs::set_permissions(&apps, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(asked.get());
        assert!(matches!(
            r,
            Err(MacUpdateError::RootStep(RootStepError::Cancelled))
        ));
        s.assert_untouched();
        assert_eq!(fs::read_dir(s.path("temp")).unwrap().count(), 0);
    }

    #[test]
    fn a_failed_replacement_restores_the_previous_app() {
        let s = Sandbox::new();
        let r = replace(&s.app(), &s.path("missing.app"), &s.path("temp/old.app"));
        assert!(matches!(r, Err(ReplaceError::Failed(_))), "{r:?}");
        s.assert_untouched();
    }

    #[test]
    fn a_broken_archive_leaves_the_app_alone() {
        let s = Sandbox::new();
        for bad in [&b"not a gzip"[..], &targz(&[])] {
            let r = install(&s.app(), bad, &s.path("temp"), &never_as_root);
            assert!(matches!(r, Err(MacUpdateError::Io(_))), "{r:?}");
            s.assert_untouched();
        }
    }

    #[test]
    fn root_only_replaces_apps_in_admin_controlled_folders() {
        let facts = |uid, gid, mode| NodeFacts {
            kind: trust::NodeKind::Dir,
            uid,
            gid,
            mode,
        };
        let lstat = |p: &Path| match p.to_str().unwrap() {
            "/" | "/Users" => Ok(facts(0, 80, 0o40755)),
            "/Applications" => Ok(facts(0, ADMIN_GID, 0o40775)),
            "/Users/u" | "/Users/u/Applications" => Ok(facts(501, 20, 0o40755)),
            _ => Err(io::Error::from(io::ErrorKind::NotFound)),
        };
        check_location(Path::new("/Applications/rdswitch.app"), &lstat).unwrap();
        for bad in [
            "/Users/u/Applications/rdswitch.app",
            "/Volumes/X/rdswitch.app",
        ] {
            let r = check_location(Path::new(bad), &lstat);
            assert!(
                matches!(r, Err(MacUpdateError::UnsafeLocation { .. })),
                "{bad}"
            );
        }
    }

    #[test]
    fn unusual_paths_are_refused_before_asking_for_authorization() {
        let f = Fingerprint::of(b"x");
        let ok = Path::new("/Applications/a.app");
        assert!(shell_command(ROOT_WORK, Path::new("/tmp/p"), &f, ok).is_ok());
        for bad in ["relative.app", "/A/../b.app", "/A/b\n.app", "/"] {
            assert!(shell_command(ROOT_WORK, Path::new("/tmp/p"), &f, Path::new(bad)).is_err());
            assert!(shell_command(ROOT_WORK, Path::new(bad), &f, ok).is_err());
        }
    }

    #[test]
    fn bundle_is_found_only_inside_an_app() {
        let exe = Path::new("/Applications/rdswitch.app/Contents/MacOS/rdswitch");
        assert_eq!(
            bundle_of(exe).unwrap(),
            Path::new("/Applications/rdswitch.app")
        );
        for bad in [
            "/work/target/debug/rdswitch",
            "/x/rdswitch/Contents/MacOS/rdswitch",
            "/x/rdswitch.app/Contents/Resources/rdswitch",
            "/rdswitch",
        ] {
            assert!(bundle_of(Path::new(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn osascript_errors_are_told_apart() {
        let n = |s: &str| error_number(s);
        assert_eq!(
            n("0:97: execution error: User canceled. (-128)\n"),
            Some(USER_CANCELED)
        );
        assert_eq!(
            n("0:97: execution error: rdswitch: checksum mismatch (65)\n"),
            Some(rootstep::TAMPERED_EXIT)
        );
        assert_eq!(n("execution error (x)"), None);
        assert_eq!(n(""), None);
    }

    /// AppleScript 語法正確（只編譯、不執行，不會跳出授權視窗）。
    #[cfg(target_os = "macos")]
    #[test]
    fn the_applescript_compiles() {
        let s = Sandbox::new();
        let out = Command::new("/usr/bin/osacompile")
            .arg("-o")
            .arg(s.path("t.scpt"))
            .args(APPLESCRIPT.iter().flat_map(|line| ["-e", line]))
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
    }
}
