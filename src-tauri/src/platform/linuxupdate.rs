//! Linux deb/rpm 的更新安裝：由 root 收下內容、核對後才交給 dpkg/rpm。
//!
//! 不使用更新外掛的安裝步驟，它有兩個同帳號的程式可利用、進而取得 root 的地方：
//! - 以 `pkexec dpkg` 執行，pkexec 會用呼叫者的 PATH 尋找 `dpkg`，可以放一個假的。
//! - 套件放在使用者可寫的暫存資料夾，授權視窗開著的時候可以被換掉。
//!
//! 這裡的程式一律用絕對路徑；內容從標準輸入交給 root，root 只安裝核對過的那一份。
//! 沒有 pkexec 或授權失敗就中止，不會像外掛那樣改用 zenity/kdialog/sudo 自己收密碼。

use super::bounded;
use super::rootstep::{self, Fingerprint, RootStepError};
use crate::elevate;
use std::io;
use std::process::Command;
use std::time::Duration;
use tauri::utils::config::BundleType;

/// 只有 root 可寫、重新開機就清空的位置。
const WORK_ROOT: &str = "/run";

/// 以 root 執行的腳本。參數：
/// `$1` 暫存區的上層、`$2` SHA-256、`$3` 位元組數、`$4` 安裝程式、`$5` 安裝程式的參數。
///
/// 收到訊號時改為正常結束，才會執行清除；正在安裝時會等安裝程式做完。
/// 安裝程式的訊息先寫到暫存檔：本程式若在途中結束，直接寫到管線會讓安裝程式被 SIGPIPE 中斷，
/// 留下只裝了一半的套件。
///
/// 這一段收下並核對內容；之後依序是 `Installer::guard` 與 `INSTALL`，由 `script` 組合。
const RECEIVE: &str = r#"set -eu
PATH=/usr/bin:/bin:/usr/sbin:/sbin; export PATH
umask 022
cd /
work=$(/bin/mktemp -d "$1/rdswitch-update.XXXXXXXXXX")
trap '/bin/rm -rf "$work"' EXIT
trap 'exit 129' HUP INT TERM PIPE
/usr/bin/head -c "$3" > "$work/package"
sum=$(/usr/bin/sha256sum "$work/package")
if [ "${sum%% *}" != "$2" ]; then
  echo "rdswitch: checksum mismatch" >&2
  exit 65
fi
"#;

const INSTALL: &str = r#"if "$4" "$5" "$work/package" < /dev/null > /dev/null 2> "$work/log"; then exit 0; else code=$?; fi
/bin/cat "$work/log" >&2
exit "$code"
"#;

/// deb 的版本檢查：`dpkg -i` 會照樣降級，所以要先與已安裝的版本比對。
/// 套件已被移除時（可能留有設定檔）沒有可比對的版本，照常安裝。
const DEB_GUARD: &str = r#"name=$(/usr/bin/dpkg-deb --field "$work/package" Package)
version=$(/usr/bin/dpkg-deb --field "$work/package" Version)
if found=$(/usr/bin/dpkg-query --show --showformat='${db:Status-Status} ${Version}' "$name" 2> "$work/log"); then :; else
  code=$?
  # 1 表示沒有這個套件；其他是查詢失敗
  if [ "$code" != 1 ]; then /bin/cat "$work/log" >&2; exit "$code"; fi
  found="not-installed "
fi
case "$found" in
  "not-installed "* | "config-files "*) ;;
  # 同一版本只解開到一半：configure 修不好，重裝才行
  "half-installed $version") ;;
  "unpacked $version" | "half-configured $version")
    echo "rdswitch: $version is not fully configured" >&2
    exit 69 ;;
  *) require_newer "$version" "${found#* }" ;;
esac
"#;

fn script(guard: &str) -> String {
    [rootstep::REQUIRE_NEWER, RECEIVE, guard, INSTALL].concat()
}

/// 安裝步驟使用的程式、參數與安裝前的檢查。
struct Installer<'a> {
    tool: &'a str,
    flag: &'a str,
    /// 插在核對內容之後、安裝之前的 sh 片段；中止時自行結束。
    guard: &'a str,
}

/// 套件格式。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Package {
    Deb,
    Rpm,
}

impl Package {
    /// 執行中的程式是由哪種套件安裝的（打包時寫入執行檔）；AppImage 等其他形式為 None。
    pub fn current() -> Option<Self> {
        Self::from_bundle(tauri::utils::platform::bundle_type())
    }

    fn from_bundle(bundle: Option<BundleType>) -> Option<Self> {
        match bundle? {
            BundleType::Deb => Some(Self::Deb),
            BundleType::Rpm => Some(Self::Rpm),
            _ => None,
        }
    }

    fn installer(self) -> Installer<'static> {
        match self {
            Self::Deb => Installer {
                tool: "/usr/bin/dpkg",
                flag: "-i",
                guard: DEB_GUARD,
            },
            // `-U` 本身就拒絕相同與較舊的版本
            Self::Rpm => Installer {
                tool: "/usr/bin/rpm",
                flag: "-U",
                guard: "",
            },
        }
    }

    /// 內容的開頭是否符合這種套件；不符就不必要求授權。
    fn matches(self, data: &[u8]) -> bool {
        data.starts_with(match self {
            Self::Deb => b"!<arch>\n",
            Self::Rpm => b"\xed\xab\xee\xdb",
        })
    }
}

/// 以 root 安裝已通過簽章驗證的套件。`pkexec`、`sh` 必須是絕對路徑。
///
/// `limit` 只限制等待授權的時間：授權之前 pkexec 仍屬於使用者，逾時可以結束它，腳本還沒開始；
/// 授權之後它屬於 root，本程式結束不了，會等它做完。dpkg/rpm 途中中斷會留下只裝了一半的套件，
/// 因此刻意不另設時限。
pub fn install(
    package: Package,
    data: &[u8],
    pkexec: &str,
    sh: &str,
    limit: Duration,
) -> Result<(), RootStepError> {
    if !package.matches(data) {
        return Err(RootStepError::Start(io::Error::new(
            io::ErrorKind::InvalidData,
            format!("not a {package:?} package"),
        )));
    }
    let mut c = Command::new(pkexec);
    c.arg(sh);
    run(
        c,
        WORK_ROOT,
        &package.installer(),
        &Fingerprint::of(data),
        data,
        limit,
    )
}

/// 執行腳本並把內容寫到它的標準輸入。`shell` 是最後會執行 sh 的指令，尚未加上參數。
fn run(
    mut shell: Command,
    work_root: &str,
    installer: &Installer,
    expected: &Fingerprint,
    data: &[u8],
    limit: Duration,
) -> Result<(), RootStepError> {
    shell
        .args(["-c", &script(installer.guard), "rdswitch-update", work_root])
        .args([&expected.sha256, &expected.len.to_string()])
        .args([installer.tool, installer.flag]);
    let out = rootstep::finished(bounded::output_with_input(&mut shell, data.to_vec(), limit))?;
    let code = out.status.code();
    rootstep::check(&out, code, elevate::is_cancelled(code))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::io::Write;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use std::process::Stdio;

    const DEB: &[u8] = b"!<arch>\nverified package";
    const SH: &str = "/bin/sh";
    const LIMIT: Duration = Duration::from_secs(60);

    /// 假的安裝程式：記下參數並複製收到的套件。
    struct Sandbox {
        dir: tempfile::TempDir,
    }

    impl Sandbox {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            fs::create_dir(dir.path().join("work root")).unwrap(); // 含空白，同時驗證引號
            let s = Self { dir };
            s.tool("installer", "exit 0");
            s
        }

        fn path(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        fn tool(&self, name: &str, tail: &str) -> PathBuf {
            let (path, out) = (self.path(name), self.path("installed"));
            let body = format!(
                "#!/bin/sh\nprintf '%s' \"$1\" > '{0}.flag'\n/bin/cat \"$2\" > '{0}'\n{tail}\n",
                out.display()
            );
            fs::write(&path, body).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        }

        fn run_with(&self, shell: Command, expected: &Fingerprint, data: &[u8]) -> Outcome {
            self.run_guarded(shell, "", expected, data)
        }

        fn run_guarded(
            &self,
            shell: Command,
            guard: &str,
            expected: &Fingerprint,
            data: &[u8],
        ) -> Outcome {
            let result = run(
                shell,
                self.path("work root").to_str().unwrap(),
                &Installer {
                    tool: self.path("installer").to_str().unwrap(),
                    flag: "-i",
                    guard,
                },
                expected,
                data,
                LIMIT,
            );
            // 不論成敗都不留下暫存區
            assert_eq!(fs::read_dir(self.path("work root")).unwrap().count(), 0);
            Outcome {
                result,
                installed: fs::read(self.path("installed")).ok(),
            }
        }

        fn run(&self, expected: &Fingerprint, data: &[u8]) -> Outcome {
            self.run_with(Command::new(SH), expected, data)
        }
    }

    struct Outcome {
        result: Result<(), RootStepError>,
        installed: Option<Vec<u8>>,
    }

    #[test]
    fn installs_exactly_the_verified_bytes() {
        let s = Sandbox::new();
        // 大於管線緩衝區，確認寫入與等待不會互相卡住
        let big: Vec<u8> = (0..3_000_000u32).map(|i| i as u8).collect();
        let r = s.run(&Fingerprint::of(&big), &big);
        r.result.unwrap();
        assert_eq!(r.installed.unwrap(), big);
        assert_eq!(fs::read_to_string(s.path("installed.flag")).unwrap(), "-i");
    }

    /// 收到的內容與已驗證的不同：不可執行安裝程式。
    #[test]
    fn changed_bytes_are_never_installed() {
        let expected = Fingerprint::of(DEB);
        let mut flipped = DEB.to_vec();
        *flipped.last_mut().unwrap() ^= 1;
        for bad in [&flipped[..], &DEB[..DEB.len() - 1], b""] {
            let r = Sandbox::new().run(&expected, bad);
            assert!(matches!(r.result, Err(RootStepError::Tampered)));
            assert_eq!(r.installed, None);
        }
        // 後面多出來的內容不會進到安裝程式
        let r = Sandbox::new().run(&expected, &[DEB, b"extra"].concat());
        assert_eq!(r.installed.as_deref(), Some(DEB));
    }

    /// 呼叫者的 PATH、TMPDIR 被改掉也不影響：不執行假的程式，暫存區也不換位置。
    #[test]
    fn a_hostile_environment_is_ignored() {
        let s = Sandbox::new();
        let bin = s.path("bin");
        fs::create_dir(&bin).unwrap();
        let hit = s.path("hit");
        for name in ["mktemp", "head", "sha256sum", "rm", "cat", "dpkg"] {
            let p = bin.join(name);
            fs::write(&p, format!("#!/bin/sh\n: > '{}'\n", hit.display())).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let mut shell = Command::new(SH);
        shell.env("PATH", &bin).env("TMPDIR", &bin);
        let r = s.run_with(shell, &Fingerprint::of(DEB), DEB);
        r.result.unwrap();
        assert_eq!(r.installed.as_deref(), Some(DEB));
        assert!(!hit.exists());
    }

    /// 腳本本身不靠 PATH 找任何程式：PATH 指向不存在的位置仍能完成。
    #[test]
    fn the_script_uses_absolute_paths_only() {
        assert!(RECEIVE.contains(&format!("PATH={}; ", elevate::SAFE_PATH)));
        let s = Sandbox::new();
        let script = script("").replace(elevate::SAFE_PATH, "/nonexistent");
        let expected = Fingerprint::of(DEB);
        let mut c = Command::new(SH);
        c.args(["-c", &script, "t", s.path("work root").to_str().unwrap()])
            .args([&expected.sha256, &expected.len.to_string()])
            .args([s.path("installer").to_str().unwrap(), "-i"]);
        let out = bounded::output_with_input(&mut c, DEB.to_vec(), LIMIT).unwrap();
        assert!(out.status.success(), "{out:?}");
        for installer in [Package::Deb.installer(), Package::Rpm.installer()] {
            assert!(Path::new(installer.tool).is_absolute());
        }
    }

    /// 以假的 dpkg-deb、dpkg-query 執行 deb 的版本檢查；`query` 是 dpkg-query 的內容。
    fn install_deb_over(query: &str) -> Outcome {
        let s = Sandbox::new();
        let fake = |name: &str, body: &str| {
            let path = s.path(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path.to_str().unwrap().to_string()
        };
        let field =
            r#"case "$3" in Package) echo rdswitch ;; Version) echo 0.3.0 ;; *) exit 2 ;; esac"#;
        let guard = DEB_GUARD
            .replace("/usr/bin/dpkg-deb", &fake("dpkg-deb", field))
            .replace("/usr/bin/dpkg-query", &fake("dpkg-query", query));
        s.run_guarded(Command::new(SH), &guard, &Fingerprint::of(DEB), DEB)
    }

    /// 磁碟上已是相同或較新的版本（執行中的是舊行程）：不可執行安裝程式。
    #[test]
    fn a_deb_never_replaces_the_same_or_a_newer_version() {
        for state in ["installed", "unpacked", "half-configured"] {
            for version in ["0.3.0", "0.3.1", "0.4.0-rc.1", "1.0.0"] {
                // 同一版本尚未完成設定是另一種情況，見下一個測試
                if state != "installed" && version == "0.3.0" {
                    continue;
                }
                let r = install_deb_over(&format!("printf '{state} {version}'"));
                match r.result {
                    Err(RootStepError::Failed { stderr, .. }) => {
                        assert_eq!(stderr, crate::i18n::tr("err.update_not_newer"));
                    }
                    other => panic!("{state} {version}: {other:?}"),
                }
                assert_eq!(r.installed, None);
            }
        }
    }

    /// 上次安裝中斷、同一版本尚未完成設定：不重裝，改請使用者完成設定。
    #[test]
    fn a_half_configured_deb_of_the_same_version_asks_to_configure() {
        for state in ["unpacked", "half-configured"] {
            let r = install_deb_over(&format!("printf '{state} 0.3.0'"));
            assert!(
                matches!(r.result, Err(RootStepError::HalfConfigured)),
                "{state}: {:?}",
                r.result
            );
            assert_eq!(r.installed, None);
        }
    }

    #[test]
    fn a_deb_replaces_older_versions_and_removed_packages() {
        for query in [
            "printf 'half-installed 0.3.0'", // 上次解開到一半就中斷，重裝修復
            "printf 'installed 0.2.0'",
            "printf 'installed 0.3.0-rc.1'", // dpkg 自己的順序會認為它比 0.3.0 新
            "printf 'config-files 0.9.0'",
            "echo 'no packages found matching rdswitch' >&2; exit 1",
        ] {
            let r = install_deb_over(query);
            assert!(r.result.is_ok(), "{query}: {:?}", r.result);
            assert_eq!(r.installed.as_deref(), Some(DEB), "{query}");
        }
    }

    /// 查不到或看不懂已安裝的版本：不安裝。
    #[test]
    fn a_deb_is_not_installed_when_the_installed_version_is_unknown() {
        let r = install_deb_over("echo locked >&2; exit 2");
        assert!(matches!(r.result, Err(RootStepError::Failed { .. })));
        assert_eq!(r.installed, None);
        for query in ["exit 0", "printf 'installed '"] {
            let r = install_deb_over(query);
            assert!(
                matches!(r.result, Err(RootStepError::Unverifiable)),
                "{query}: {:?}",
                r.result
            );
            assert_eq!(r.installed, None, "{query}");
        }
    }

    #[test]
    fn installer_failures_are_reported_with_the_reason() {
        let s = Sandbox::new();
        s.tool("installer", "echo 'dpkg: error: locked' >&2; exit 2");
        match s.run(&Fingerprint::of(DEB), DEB).result {
            Err(RootStepError::Failed { stderr, .. }) => assert_eq!(stderr, "dpkg: error: locked"),
            other => panic!("{other:?}"),
        }
    }

    /// 沒有授權：沒讀內容就結束，要回報為取消，而不是寫入錯誤。
    #[test]
    fn a_declined_prompt_is_reported_as_cancelled() {
        let s = Sandbox::new();
        let declined = s.path("declined");
        fs::write(&declined, "#!/bin/sh\nexit 126\n").unwrap();
        fs::set_permissions(&declined, fs::Permissions::from_mode(0o755)).unwrap();
        let data = vec![b'x'; 1_000_000];
        let r = s.run_with(Command::new(&declined), &Fingerprint::of(&data), &data);
        assert!(matches!(r.result, Err(RootStepError::Cancelled)));
        assert_eq!(r.installed, None);
    }

    /// 遲遲沒有授權：取消並回報逾時，什麼都沒有安裝。
    #[test]
    fn an_unanswered_prompt_times_out_without_installing() {
        let s = Sandbox::new();
        let waiting = s.path("waiting");
        fs::write(&waiting, "#!/bin/sh\nexec /bin/sleep 60\n").unwrap();
        fs::set_permissions(&waiting, fs::Permissions::from_mode(0o755)).unwrap();
        let r = run(
            Command::new(&waiting),
            s.path("work root").to_str().unwrap(),
            &Installer {
                tool: s.path("installer").to_str().unwrap(),
                flag: "-i",
                guard: "",
            },
            &Fingerprint::of(DEB),
            DEB,
            Duration::from_millis(300),
        );
        assert!(matches!(r, Err(RootStepError::TimedOut)), "{r:?}");
        assert!(!s.path("installed").exists());
    }

    /// 本程式在安裝途中結束（輸出的另一端已關閉）：安裝程式仍要做完，也不留下暫存區。
    #[test]
    fn the_installation_survives_the_app_exiting() {
        let s = Sandbox::new();
        let done = s.path("done");
        s.tool(
            "installer",
            &format!(
                "/bin/sleep 1; echo out; echo err >&2; /bin/echo more >&2; : > '{}'; exit 2",
                done.display()
            ),
        );
        let expected = Fingerprint::of(DEB);
        let mut child = Command::new(SH)
            .args([
                "-c",
                &script(""),
                "t",
                s.path("work root").to_str().unwrap(),
            ])
            .args([&expected.sha256, &expected.len.to_string()])
            .args([s.path("installer").to_str().unwrap(), "-i"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        child.stdin.take().unwrap().write_all(DEB).unwrap();
        drop((child.stdout.take(), child.stderr.take()));
        assert!(!child.wait().unwrap().success());
        assert!(done.exists(), "安裝程式被中斷");
        assert_eq!(fs::read_dir(s.path("work root")).unwrap().count(), 0);
    }

    #[test]
    fn wrong_formats_and_a_missing_pkexec_stop_before_anything_runs() {
        for (package, data) in [
            (Package::Deb, &b"\x7fELF"[..]),
            (Package::Deb, b"\xed\xab\xee\xdb"),
            (Package::Rpm, DEB),
            (Package::Rpm, b""),
        ] {
            let r = install(package, data, "/nonexistent/pkexec", SH, LIMIT);
            assert!(
                matches!(&r, Err(RootStepError::Start(e)) if e.kind() == io::ErrorKind::InvalidData),
                "{r:?}"
            );
        }
        let r = install(Package::Deb, DEB, "/nonexistent/pkexec", SH, LIMIT);
        assert!(
            matches!(&r, Err(RootStepError::Start(e)) if e.kind() == io::ErrorKind::NotFound),
            "{r:?}"
        );
    }

    #[test]
    fn only_deb_and_rpm_are_installed_as_root() {
        assert_eq!(
            Package::from_bundle(Some(BundleType::Deb)),
            Some(Package::Deb)
        );
        assert_eq!(
            Package::from_bundle(Some(BundleType::Rpm)),
            Some(Package::Rpm)
        );
        assert_eq!(Package::from_bundle(Some(BundleType::AppImage)), None);
        assert_eq!(Package::from_bundle(None), None);
    }

    /// 以真正的 pkexec 安裝 `RDS_ROOT_INSTALL_PACKAGE` 指定的 .deb 或 .rpm。會改變系統，只在測試用的機器執行。
    #[test]
    #[ignore = "會以 root 安裝套件，需要 pkexec 與 RDS_ROOT_INSTALL_PACKAGE"]
    fn installs_a_real_package_through_pkexec() {
        let path = PathBuf::from(std::env::var_os("RDS_ROOT_INSTALL_PACKAGE").unwrap());
        let package = match path.extension().and_then(|e| e.to_str()) {
            Some("deb") => Package::Deb,
            Some("rpm") => Package::Rpm,
            other => panic!("不支援的套件：{other:?}"),
        };
        let data = fs::read(&path).unwrap();
        install(package, &data, "/usr/bin/pkexec", SH, LIMIT).unwrap();
    }
}
