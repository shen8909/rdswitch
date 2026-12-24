//! 經管理員授權後，由 root 執行的腳本。
//!
//! 腳本只做一件事：確認要執行的小工具只有 root 能改，然後以固定的幾個指令呼叫它。
//! 安裝、核准與解除安裝的邏輯都在小工具裡（`machelper::admin`）。
//!
//! App 內的小工具在一般使用者可寫的位置，授權視窗開著的時候可能被換掉，所以 root 先把它複製到
//! 只有 root 可寫的地方，核對 SHA-256 之後才執行複製出來的那一份。

use crate::elevate::{sh_quote, valid_abs_path};
use crate::machelper::request::Uid;
use crate::machelper::server::{Server, ServerId};
use sha2::{Digest, Sha256};

/// 收到的小工具與預期不符。
pub const TAMPERED_EXIT: i32 = 65;
/// 系統資料夾或已安裝的小工具，一般使用者可以更改。
pub const UNSAFE_EXIT: i32 = 66;

/// 一項管理操作，對應小工具的一個指令。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Operation {
    Install(Uid),
    Uninstall,
    Approve(Server),
    Remove(ServerId),
}

impl Operation {
    /// 小工具的指令與它的輸入。輸入都來自已驗證的型別。
    fn words(&self) -> Result<(&'static str, String), String> {
        Ok(match self {
            Self::Install(uid) => ("install", uid.to_string()),
            Self::Uninstall => ("uninstall", String::new()),
            Self::Approve(server) => (
                "approve",
                serde_json::to_string(server).map_err(|e| e.to_string())?,
            ),
            Self::Remove(id) => ("remove", id.to_string()),
        })
    }
}

/// 由 root 安置的小工具：`path` 是使用者可寫位置的檔案，內容以雜湊與長度核對。
pub struct Staged<'a> {
    pub path: &'a str,
    pub content: &'a [u8],
}

/// 參數：`$1` 小工具的資料夾、`$2` 要安置的小工具（空字串 = 使用已安裝的）、`$3` SHA-256、
/// `$4` 位元組數；其餘每兩個一組，是指令與它的輸入。
///
/// - 小工具的資料夾與它的上層都必須只有 root 能更改，否則執行前會被換掉。資料夾不存在就建立
///   （新的 Mac 可能沒有）。
/// - 不論成敗，每個指令都印出小工具的輸出（一行）；失敗就不再執行後面的指令。腳本本身仍以 0 結束，
///   因為 `do shell script` 在結束碼不是 0 時會丟掉輸出。
const SCRIPT: &str = r#"set -eu
PATH=/usr/bin:/bin:/usr/sbin:/sbin; export PATH
LC_ALL=C; export LC_ALL
umask 077
cd /
fail() { echo "rdswitch: $2" >&2; exit "$1"; }
root_only() {
  if [ -L "$1" ] || [ ! -O "$1" ]; then return 1; fi
  case "$(/bin/ls -ld "$1")" in
    ?????[!w]??[!w]*) return 0 ;;
  esac
  return 1
}
dir=$1; source=$2; sum=$3; size=$4
shift 4
parent=${dir%/*}
if [ ! -d "$parent" ] || ! root_only "$parent"; then fail 66 "$parent is not protected"; fi
if [ ! -e "$dir" ] && [ ! -L "$dir" ]; then /bin/mkdir -m 0755 "$dir"; fi
if [ ! -d "$dir" ] || ! root_only "$dir"; then fail 66 "$dir is not protected"; fi
installed="$dir/rdswitch-helper"
if [ -n "$source" ]; then
  helper="$installed.new"
  trap '/bin/rm -f "$helper"' EXIT
  trap 'exit 129' HUP INT TERM PIPE
  /bin/rm -f "$helper"
  /usr/bin/head -c "$size" < "$source" > "$helper"
  got=$(/usr/bin/shasum -a 256 "$helper")
  if [ "${got%% *}" != "$sum" ]; then fail 65 "checksum mismatch"; fi
  /bin/chmod 0755 "$helper"
else
  helper=$installed
  if [ ! -f "$helper" ] || ! root_only "$helper"; then fail 66 "$helper is missing or not protected"; fi
fi
run=$helper
while [ "$#" -ge 2 ]; do
  ok=yes
  case "$1" in
    install)
      out=$("$run" install "$2" < /dev/null) || ok=no
      run=$installed ;;
    uninstall) out=$("$run" uninstall < /dev/null) || ok=no ;;
    approve|remove) out=$(printf '%s' "$2" | "$run" "$1") || ok=no ;;
    *) fail 64 "unknown operation" ;;
  esac
  printf '%s\n' "$out"
  if [ "$ok" = no ]; then exit 0; fi
  shift 2
done
"#;

fn sha256_hex(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// 組出給 `do shell script` 執行的一行指令；每個參數都以單引號包住。
/// `dir` 是小工具的資料夾（正式環境見 `machelper::paths::HELPER`）。
pub fn command(
    dir: &str,
    staged: Option<&Staged>,
    operations: &[Operation],
) -> Result<String, String> {
    let (path, sum, size) = match staged {
        Some(s) if valid_abs_path(s.path) => {
            (s.path, sha256_hex(s.content), s.content.len().to_string())
        }
        Some(_) => return Err("unsupported characters in the path".into()),
        None => ("", String::new(), String::new()),
    };
    let mut words = vec![
        sh_quote(SCRIPT),
        "rdswitch-helper-setup".into(),
        sh_quote(dir),
        sh_quote(path),
        sh_quote(&sum),
        sh_quote(&size),
    ];
    for op in operations {
        let (verb, input) = op.words()?;
        words.push(verb.into());
        words.push(sh_quote(&input));
    }
    Ok(format!("/bin/sh -c {}", words.join(" ")))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machelper::testkit::{server, uid};

    #[test]
    fn only_known_verbs_and_validated_input_reach_the_command() {
        let id = server("a.example.com").id();
        let staged = Staged {
            path: "/private/tmp/x/helper",
            content: b"abc",
        };
        let line = command(
            "/Library/PrivilegedHelperTools",
            Some(&staged),
            &[
                Operation::Install(uid()),
                Operation::Approve(server("a.example.com")),
                Operation::Remove(id),
                Operation::Uninstall,
            ],
        )
        .unwrap();
        let tail = line.rsplit_once("rdswitch-helper-setup ").unwrap().1;
        assert_eq!(
            tail,
            format!(
                "'/Library/PrivilegedHelperTools' '/private/tmp/x/helper' \
                 'ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad' '3' \
                 install '501' \
                 approve '{{\"server\":\"a.example.com\",\"relay\":\"\",\"api\":\"\",\"key\":\"\"}}' \
                 remove '{id}' uninstall ''"
            )
        );
        for path in ["relative/helper", "/tmp/a\nb", ""] {
            let staged = Staged { path, content: b"" };
            assert!(command("/d", Some(&staged), &[]).is_err(), "{path:?}");
        }
    }

    /// root 執行的程式都要用絕對路徑，不靠 PATH 尋找（shell 內建的指令除外）。
    #[test]
    fn programs_are_called_by_absolute_path() {
        for name in ["ls", "rm", "mkdir", "chmod", "head", "shasum"] {
            for (at, _) in SCRIPT.match_indices(&format!("{name} ")) {
                let before = SCRIPT[..at].chars().next_back();
                assert!(
                    before.is_none_or(|c| c == '/' || c.is_alphanumeric()),
                    "{name}：{}",
                    &SCRIPT[at.saturating_sub(20)..at + name.len()]
                );
            }
        }
    }
}

/// 以真正的 shell 與假的小工具執行腳本。測試以自己的帳號代替 root：腳本檢查的是「由執行者擁有」。
#[cfg(all(test, unix))]
mod shell_tests {
    use super::*;
    use crate::machelper::testkit::{server, uid};
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::path::PathBuf;
    use std::process::{Command, Output};

    const OK: &str = r#"{"protocol":1,"ok":true}"#;

    /// 假的小工具：記下自己的路徑、參數與輸入；安裝時像真的一樣把自己放到正式位置。
    /// `fail` 是要失敗的指令。
    fn fake_helper(log: &str, fail: &str) -> String {
        format!(
            r#"#!/bin/sh
printf '%s [%s] <%s>\n' "${{0##*/}}" "$*" "$(cat)" >> '{log}'
if [ "$1" = "{fail}" ]; then echo '{{"protocol":1,"ok":false,"code":"busy"}}'; exit 1; fi
if [ "$1" = install ]; then cp "$0" "${{0%.new}}"; rm -f "$0"; fi
echo '{OK}'
"#
        )
    }

    struct Mac {
        root: tempfile::TempDir,
    }

    impl Mac {
        /// 一般使用者的 umask 可能讓資料夾群組可寫，所以明確設定權限。
        fn new() -> Self {
            let mac = Self {
                root: tempfile::tempdir().unwrap(),
            };
            fs::create_dir(mac.path("Library")).unwrap();
            mac.chmod("Library", 0o755);
            mac
        }

        fn path(&self, name: &str) -> PathBuf {
            self.root.path().join(name)
        }

        fn text(&self, name: &str) -> String {
            self.path(name).to_str().unwrap().to_string()
        }

        fn chmod(&self, name: &str, mode: u32) {
            fs::set_permissions(self.path(name), fs::Permissions::from_mode(mode)).unwrap();
        }

        fn helper(&self, fail: &str) -> String {
            fake_helper(&self.text("log"), fail)
        }

        /// 小工具已安裝在正式位置。
        fn install(&self, content: &str) {
            fs::create_dir(self.path("Library/Tools")).unwrap();
            self.chmod("Library/Tools", 0o755);
            fs::write(self.path("Library/Tools/rdswitch-helper"), content).unwrap();
            self.chmod("Library/Tools/rdswitch-helper", 0o755);
        }

        /// `expected` 是本程式核對過的內容；實際交給 root 的檔案內容是 `actual`。
        fn run(&self, staged: Option<(&str, &str)>, operations: &[Operation]) -> Output {
            let app = self.text("app-helper");
            if let Some((_, actual)) = staged {
                fs::write(&app, actual).unwrap();
            }
            let staged = staged.map(|(expected, _)| Staged {
                path: &app,
                content: expected.as_bytes(),
            });
            let line = command(&self.text("Library/Tools"), staged.as_ref(), operations).unwrap();
            // 與 do shell script 相同：再經過一層 shell
            Command::new("/bin/sh")
                .args(["-c", &line])
                .output()
                .unwrap()
        }

        fn log(&self) -> Vec<String> {
            fs::read_to_string(self.path("log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_string)
                .collect()
        }

        fn assert_refused(&self, out: &Output, code: i32) {
            assert_eq!(out.status.code(), Some(code), "{out:?}");
            assert_eq!(out.stdout, b"");
            assert_eq!(self.log(), Vec::<String>::new(), "小工具不可被執行");
            assert!(!self.path("Library/Tools/rdswitch-helper.new").exists());
        }
    }

    fn lines(out: &Output) -> Vec<String> {
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .map(str::to_string)
            .collect()
    }

    /// 一次授權完成安裝與核准：先以 root 安置的那一份安裝，之後改用正式位置的那一份。
    #[test]
    fn installs_and_approves_in_one_go() {
        let mac = Mac::new();
        let helper = mac.helper("");
        let a = server("a.example.com");
        let out = mac.run(
            Some((&helper, &helper)),
            &[Operation::Install(uid()), Operation::Approve(a.clone())],
        );
        assert!(out.status.success(), "{out:?}");
        assert_eq!(lines(&out), [OK, OK]);
        assert_eq!(
            mac.log(),
            [
                "rdswitch-helper.new [install 501] <>".to_string(),
                format!(
                    "rdswitch-helper [approve] <{}>",
                    serde_json::to_string(&a).unwrap()
                ),
            ]
        );
        assert!(!mac.path("Library/Tools/rdswitch-helper.new").exists());
        let mode = fs::metadata(mac.path("Library/Tools")).unwrap();
        assert_eq!(mode.permissions().mode() & 0o777, 0o755);
    }

    #[test]
    fn stops_at_the_first_failure_and_still_reports_it() {
        let mac = Mac::new();
        let helper = mac.helper("install");
        let out = mac.run(
            Some((&helper, &helper)),
            &[
                Operation::Install(uid()),
                Operation::Approve(server("a.example.com")),
            ],
        );
        assert!(out.status.success(), "{out:?}");
        assert_eq!(lines(&out), [r#"{"protocol":1,"ok":false,"code":"busy"}"#]);
        assert_eq!(mac.log().len(), 1);
        assert!(!mac.path("Library/Tools/rdswitch-helper.new").exists());
    }

    #[test]
    fn a_swapped_helper_is_never_executed() {
        let mac = Mac::new();
        let helper = mac.helper("");
        let evil = helper.replacen("cat", "id;", 1);
        assert_eq!(evil.len(), helper.len());
        let install = [Operation::Install(uid())];
        let out = mac.run(Some((&helper, &evil)), &install);
        mac.assert_refused(&out, TAMPERED_EXIT);
        // 被截斷的也一樣
        let out = mac.run(Some((&helper, &helper[..helper.len() - 1])), &install);
        mac.assert_refused(&out, TAMPERED_EXIT);
    }

    #[test]
    fn folders_others_can_change_are_refused() {
        let install = [Operation::Install(uid())];
        for mode in [0o775, 0o757, 0o777] {
            let mac = Mac::new();
            let helper = mac.helper("");
            mac.chmod("Library", mode);
            let out = mac.run(Some((&helper, &helper)), &install);
            mac.assert_refused(&out, UNSAFE_EXIT);

            mac.chmod("Library", 0o755);
            fs::create_dir(mac.path("Library/Tools")).unwrap();
            mac.chmod("Library/Tools", mode);
            let out = mac.run(Some((&helper, &helper)), &install);
            mac.assert_refused(&out, UNSAFE_EXIT);
        }
        // 小工具的資料夾是連結或一般檔案
        let mac = Mac::new();
        let helper = mac.helper("");
        fs::create_dir(mac.path("elsewhere")).unwrap();
        symlink(mac.path("elsewhere"), mac.path("Library/Tools")).unwrap();
        let out = mac.run(Some((&helper, &helper)), &install);
        mac.assert_refused(&out, UNSAFE_EXIT);
        assert_eq!(fs::read_dir(mac.path("elsewhere")).unwrap().count(), 0);
        fs::remove_file(mac.path("Library/Tools")).unwrap();
        fs::write(mac.path("Library/Tools"), "").unwrap();
        let out = mac.run(Some((&helper, &helper)), &install);
        mac.assert_refused(&out, UNSAFE_EXIT);
    }

    #[test]
    fn changes_use_the_installed_helper_only_when_it_is_protected() {
        let id = server("a.example.com").id();
        let remove = [Operation::Remove(id)];
        let mac = Mac::new();
        mac.assert_refused(&mac.run(None, &remove), UNSAFE_EXIT); // 沒有安裝
        let mac = Mac::new();
        mac.install(&mac.helper(""));
        let out = mac.run(None, &remove);
        assert_eq!(lines(&out), [OK], "{out:?}");
        assert_eq!(mac.log(), [format!("rdswitch-helper [remove] <{id}>")]);

        let mac = Mac::new();
        mac.install(&mac.helper(""));
        mac.chmod("Library/Tools/rdswitch-helper", 0o775);
        mac.assert_refused(&mac.run(None, &remove), UNSAFE_EXIT);
    }

    /// 解除安裝一律用 App 附帶的那一份，已安裝的損毀了也能移除。
    #[test]
    fn uninstall_does_not_depend_on_the_installed_helper() {
        let mac = Mac::new();
        mac.install("broken");
        let helper = mac.helper("");
        let out = mac.run(Some((&helper, &helper)), &[Operation::Uninstall]);
        assert_eq!(lines(&out), [OK], "{out:?}");
        assert_eq!(mac.log(), ["rdswitch-helper.new [uninstall] <>"]);
        assert!(!mac.path("Library/Tools/rdswitch-helper.new").exists());
    }

    /// 小工具沒有輸出就中斷時，仍留下一行空的輸出，讓介面知道結果不明。
    #[test]
    fn a_helper_that_dies_leaves_no_result() {
        let mac = Mac::new();
        let helper = "#!/bin/sh\nkill -9 $$\n";
        let out = mac.run(
            Some((helper, helper)),
            &[Operation::Install(uid()), Operation::Uninstall],
        );
        assert!(out.status.success(), "{out:?}");
        assert_eq!(out.stdout, b"\n");
    }
}
