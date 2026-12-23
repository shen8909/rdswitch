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
    } else {
        Err(RootStepError::Failed {
            status: out.status.to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).trim().to_string(),
        })
    }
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
