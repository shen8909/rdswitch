//! 更新時「由 root 核對內容後才安裝」的共用部分（Linux 的 deb/rpm 與 macOS）。
//!
//! 要安裝的內容一定會經過同一使用者的其他行程碰得到的地方（管線或暫存檔），所以 root
//! 不信任收到的內容：先複製到只有 root 可寫的暫存區，再核對 SHA-256 與長度，相符才安裝。
//! 雜湊由本程式從「已通過簽章驗證、還在記憶體裡的內容」算出，放在提權指令的參數裡；
//! 授權之後就無法再改變。

use super::bounded::RunError;
use sha2::{Digest, Sha256};
use std::io;
use std::process::Output;

/// 提權腳本以這個結束碼表示「內容與預期不符」。dpkg、rpm、tar 都不會用到它。
pub const TAMPERED_EXIT: i32 = 65;
/// 提權腳本以這個結束碼表示「無法確認更新內容或已安裝的版本」。
pub const UNVERIFIABLE_EXIT: i32 = 66;
/// 提權腳本以這個結束碼表示「已安裝的版本相同或較新」。
pub const NOT_NEWER_EXIT: i32 = 68;
/// 提權腳本以這個結束碼表示「同一版本的 deb 套件尚未完成設定」。
pub const HALF_CONFIGURED_EXIT: i32 = 69;

/// 提權腳本共用的 sh 函式 `require_newer 新版本 已安裝的版本`：不是較新就以 `NOT_NEWER_EXIT` 結束，
/// 任一版本無法辨識時以 66 結束，都不會安裝。
///
/// 執行中的程式可能比磁碟上的舊（已由別的途徑更新、還沒重新啟動），它找到的「新版本」就可能是
/// 降級；所以要由 root 在安裝前與磁碟上的版本比對，不能依本程式自己的版本。
///
/// 依 SemVer 的順序比較，與更新外掛一致。不用 `dpkg --compare-versions`：它把 `0.3.0-rc.1` 的
/// `-rc.1` 當成套件修訂號，會認為比 `0.3.0` 新，預發行版就無法更新到正式版。
pub const REQUIRE_NEWER: &str = r#"require_newer() {
  if LC_ALL=C /usr/bin/awk '
    function valid(v) {
      return v ~ /^[0-9]+[.][0-9]+[.][0-9]+([-~][0-9A-Za-z.-]+)?([+][0-9A-Za-z.-]+)?$/
    }
    function newer(a, b,   x, y, p, q, n, m, i) {
      sub(/[+].*/, "", a); sub(/[+].*/, "", b)
      sub(/~/, "-", a); sub(/~/, "-", b)
      x = index(a, "-"); y = index(b, "-")
      split(x ? substr(a, 1, x - 1) : a, p, "."); split(y ? substr(b, 1, y - 1) : b, q, ".")
      for (i = 1; i <= 3; i++) if (p[i] + 0 != q[i] + 0) return (p[i] + 0 > q[i] + 0)
      if (!x || !y) return (!x && y)
      n = split(substr(a, x + 1), p, "."); m = split(substr(b, y + 1), q, ".")
      for (i = 1; i <= n && i <= m; i++) {
        if ((p[i] "") == (q[i] "")) continue
        x = (p[i] ~ /^[0-9]+$/); y = (q[i] ~ /^[0-9]+$/)
        if (x && y) return (p[i] + 0 > q[i] + 0)
        if (x != y) return y
        return ((p[i] "") > (q[i] ""))
      }
      return (n > m)
    }
    BEGIN {
      if (!valid(ARGV[1]) || !valid(ARGV[2])) exit 2
      exit !newer(ARGV[1], ARGV[2])
    }' "$1" "$2"
  then return 0; else code=$?; fi
  if [ "$code" = 1 ]; then
    echo "rdswitch: $2 is installed; $1 is not newer" >&2
    exit 68
  fi
  echo "rdswitch: could not compare the update with the installed version" >&2
  exit 66
}
"#;

/// 已驗證簽章的內容的指紋。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fingerprint {
    /// 小寫十六進位，與 `sha256sum`、`shasum` 的輸出格式相同。
    pub sha256: String,
    pub len: usize,
}

impl Fingerprint {
    pub fn of(data: &[u8]) -> Self {
        Self {
            sha256: Sha256::digest(data)
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect(),
            len: data.len(),
        }
    }
}

#[derive(Debug)]
pub enum RootStepError {
    /// 使用者沒有授權。
    Cancelled,
    /// 使用者遲遲沒有授權，已取消；提權腳本沒有開始。macOS 不設時限，見 `macupdate::install_as_root`。
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    TimedOut,
    /// root 收到的內容與已驗證簽章的內容不同。
    Tampered,
    /// 無法確認更新內容或已安裝的版本；細節只寫入日誌。
    Unverifiable,
    /// 同一版本的套件尚未完成設定，重裝前要先完成設定。
    HalfConfigured,
    /// 授權程式（pkexec、osascript）無法啟動。
    Start(io::Error),
    Failed {
        status: String,
        stderr: String,
    },
}

/// 執行授權程式的結果；有結束狀態時一律交給 `check` 判斷，錯誤只剩「沒有開始」的情況。
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub fn finished(result: Result<Output, RunError>) -> Result<Output, RootStepError> {
    match result {
        Ok(out) => Ok(out),
        // 只缺說明文字，成敗仍以結束碼為準
        Err(RunError::OutputHeld(status)) => Ok(Output {
            status,
            stdout: Vec::new(),
            stderr: Vec::new(),
        }),
        Err(RunError::TimedOut) => Err(RootStepError::TimedOut),
        Err(RunError::Io(e)) => Err(RootStepError::Start(e)),
    }
}

/// 由授權程式的結果判斷。`code` 是提權腳本的結束碼，`cancelled` 是「使用者沒有授權」。
pub fn check(out: &Output, code: Option<i32>, cancelled: bool) -> Result<(), RootStepError> {
    if out.status.success() {
        Ok(())
    } else if cancelled {
        Err(RootStepError::Cancelled)
    } else if code == Some(TAMPERED_EXIT) {
        Err(RootStepError::Tampered)
    } else if code == Some(HALF_CONFIGURED_EXIT) {
        Err(RootStepError::HalfConfigured)
    } else {
        let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
        if code == Some(UNVERIFIABLE_EXIT) {
            return Err(unverifiable(&stderr));
        }
        Err(RootStepError::Failed {
            status: out.status.to_string(),
            stderr: if code == Some(NOT_NEWER_EXIT) {
                crate::logging::warn("updater", &format!("已中止安裝，不降級：{stderr}"));
                crate::i18n::tr("err.update_not_newer")
            } else {
                stderr
            },
        })
    }
}

/// 腳本的原文是英文的內部訊息：只寫入日誌，畫面另外顯示翻譯過的說明。
pub fn unverifiable(stderr: &str) -> RootStepError {
    crate::logging::warn("updater", &format!("無法確認更新，已中止安裝：{stderr}"));
    RootStepError::Unverifiable
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::process::ExitStatusExt;

    fn output(code: i32, stderr: &str) -> Output {
        Output {
            status: std::process::ExitStatus::from_raw(code << 8),
            stdout: Vec::new(),
            stderr: stderr.into(),
        }
    }

    #[test]
    fn fingerprint_matches_the_known_sha256() {
        let f = Fingerprint::of(b"abc");
        assert_eq!(
            f.sha256,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(f.len, 3);
        assert_ne!(f, Fingerprint::of(b"abd"));
    }

    /// 只有逾時能說「沒有開始」；已經結束的步驟要依結束碼判斷，不可當成沒有執行。
    #[test]
    fn a_finished_step_is_judged_by_its_exit_code() {
        let held = |code: i32| finished(Err(RunError::OutputHeld(output(code, "").status)));
        assert!(check(&held(0).unwrap(), Some(0), false).is_ok());
        assert!(matches!(
            check(&held(2).unwrap(), Some(2), false),
            Err(RootStepError::Failed { .. })
        ));
        assert!(matches!(
            finished(Err(RunError::TimedOut)),
            Err(RootStepError::TimedOut)
        ));
    }

    fn require_newer(new: &str, installed: &str) -> Output {
        let script = [REQUIRE_NEWER, "require_newer \"$1\" \"$2\""].concat();
        std::process::Command::new("/bin/sh")
            .args(["-c", &script, "t", new, installed])
            .output()
            .unwrap()
    }

    /// 與更新外掛使用的 SemVer 順序一致；相同版本也不安裝。
    #[test]
    fn versions_are_ordered_like_semver() {
        let versions = [
            "0.2.0",
            "0.3.0-alpha",
            "0.3.0-alpha.1",
            "0.3.0-alpha.beta",
            "0.3.0-rc.1",
            "0.3.0-rc.2",
            "0.3.0-rc.10",
            "0.3.0-rc-1",
            "0.3.0",
            "0.10.0",
            "1.0.0",
        ];
        for a in versions {
            for b in versions {
                let newer = semver::Version::parse(a).unwrap() > semver::Version::parse(b).unwrap();
                let want = if newer { 0 } else { NOT_NEWER_EXIT };
                let out = require_newer(a, b);
                assert_eq!(out.status.code(), Some(want), "{a} 對 {b}：{out:?}");
            }
        }
        // 套件格式可能以 ~ 表示預發行；建置資訊不影響順序
        assert_eq!(require_newer("0.3.0", "0.3.0~rc.1").status.code(), Some(0));
        let build = require_newer("0.3.0+2", "0.3.0+1").status.code();
        assert_eq!(build, Some(NOT_NEWER_EXIT));
    }

    /// 看不懂的版本不可當成「較舊」，也不把原文帶進錯誤訊息。
    #[test]
    fn unreadable_versions_are_never_newer() {
        for bad in ["", "1", "1.2", "v1.0.0", "1.0.0 x", "1.0.0\n2.0.0", "-x"] {
            for (new, installed) in [("9.0.0", bad), (bad, "0.1.0")] {
                let out = require_newer(new, installed);
                assert_eq!(out.status.code(), Some(66), "{bad:?}：{out:?}");
                assert_eq!(
                    String::from_utf8_lossy(&out.stderr).trim(),
                    "rdswitch: could not compare the update with the installed version"
                );
            }
        }
    }

    #[test]
    fn a_refused_downgrade_is_explained() {
        let out = output(NOT_NEWER_EXIT, "rdswitch: 2.0.0 is installed");
        match check(&out, Some(NOT_NEWER_EXIT), false) {
            Err(RootStepError::Failed { stderr, .. }) => {
                assert_eq!(stderr, crate::i18n::tr("err.update_not_newer"));
                assert_ne!(stderr, "err.update_not_newer");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn only_a_zero_exit_is_success() {
        assert!(check(&output(0, ""), Some(0), false).is_ok());
        assert!(matches!(
            check(&output(1, ""), Some(1), true),
            Err(RootStepError::Cancelled)
        ));
        assert!(matches!(
            check(&output(1, ""), Some(TAMPERED_EXIT), false),
            Err(RootStepError::Tampered)
        ));
        assert!(matches!(
            check(&output(1, ""), Some(UNVERIFIABLE_EXIT), false),
            Err(RootStepError::Unverifiable)
        ));
        assert!(matches!(
            check(&output(1, ""), Some(HALF_CONFIGURED_EXIT), false),
            Err(RootStepError::HalfConfigured)
        ));
        match check(&output(2, " dpkg: error\n"), Some(2), false) {
            Err(RootStepError::Failed { stderr, .. }) => assert_eq!(stderr, "dpkg: error"),
            other => panic!("{other:?}"),
        }
        // 被訊號中止（沒有結束碼）也是失敗
        let killed = Output {
            status: std::process::ExitStatus::from_raw(9),
            ..output(0, "")
        };
        assert!(check(&killed, None, false).is_err());
    }
}
