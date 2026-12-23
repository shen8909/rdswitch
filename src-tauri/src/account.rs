//! 「登入這個工作階段的帳號」與「執行本程式的帳號」是不是同一個，以及不同時要停用什麼。
//! 純函式；帳號由呼叫端注入（`AccountSource`），可以不建立真實帳號就測試每一種情況。
//!
//! Windows 的 UAC 可以輸入另一個系統管理員的帳號，本程式就會以那個帳號執行：`%APPDATA%`
//! 與「目前的帳號」都是那個管理員的。這時寫入 RustDesk 的使用者設定、建立登入時啟動的排程，
//! 改到的都不是坐在電腦前的人的，卻會顯示成功。

use crate::i18n::{tr, trf};
use std::io;

/// 查詢帳號；識別碼要能直接比較（Windows 為 SID，不可用會重複或改名的顯示名稱）。
pub trait AccountSource {
    type Id: PartialEq;
    /// 執行本程式的帳號。
    fn process(&self) -> io::Result<Self::Id>;
    /// 登入這個工作階段的帳號。
    fn session(&self) -> io::Result<Self::Id>;
    /// 桌面 shell 使用的帳號；只在 `session` 查不到時使用。
    fn desktop(&self) -> io::Result<Desktop<Self::Id>>;
}

/// 桌面 shell（檔案總管）的帳號與權限。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Desktop<Id> {
    pub account: Id,
    pub elevated: bool,
}

impl<Id> Desktop<Id> {
    /// 可以代表登入者的帳號。
    ///
    /// 登入時由系統啟動的檔案總管是一般權限。已提升的檔案總管可能是有人在 UAC 輸入另一個
    /// 管理員之後，由已提升的程式重新啟動的，它的帳號就是那個管理員：拿來比對會把別人當成
    /// 登入者。停用 UAC 或以內建 Administrator 登入時，桌面本來就是已提升的，和前一種情況
    /// 無法分辨，所以同樣不採用；這只影響連工作階段紀錄都查不到的時候。
    fn signed_in(self) -> io::Result<Id> {
        if self.elevated {
            Err(io::Error::other("the desktop shell is elevated"))
        } else {
            Ok(self.account)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Relation {
    Same,
    Other,
    /// 查不到其中一方；內容是原因，只寫入日誌。
    Unknown(String),
}

/// 比對兩個帳號。任何一方查不到都是 `Unknown`，不可當成相同。
pub fn relation<S: AccountSource>(source: &S) -> Relation {
    let process = match source.process() {
        Ok(id) => id,
        Err(e) => return Relation::Unknown(format!("process account: {e}")),
    };
    let session = source.session().or_else(|session_error| {
        source
            .desktop()
            .and_then(Desktop::signed_in)
            .map_err(|e| format!("session account: {session_error}; desktop account: {e}"))
    });
    match session {
        Ok(id) if id == process => Relation::Same,
        Ok(_) => Relation::Other,
        Err(reason) => Relation::Unknown(reason),
    }
}

impl Relation {
    /// 是否已經確定。工作階段與行程的帳號在本程式執行期間不會改變，確定後不必再查。
    pub fn is_settled(&self) -> bool {
        !matches!(self, Self::Unknown(_))
    }

    /// 要不要限制功能。`strict`（已提升權限，或無法確定）時，查不到也要限制：
    /// 只有提升權限時才可能換成另一個帳號，一般權限下查不到不影響使用。
    pub fn issue(&self, strict: bool) -> Option<Issue> {
        match self {
            Self::Same => None,
            Self::Other => Some(Issue::Other),
            Self::Unknown(_) => strict.then_some(Issue::Unknown),
        }
    }

    /// 寫入日誌的說明；沒有問題時為 `None`。
    pub fn log_message(&self) -> Option<String> {
        match self {
            Self::Same => None,
            Self::Other => Some("登入工作階段的帳號與執行本程式的帳號不同".into()),
            Self::Unknown(reason) => Some(format!("無法確認登入工作階段的帳號：{reason}")),
        }
    }
}

/// 不能代表登入者變更「每個帳號各自一份」的設定的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Issue {
    /// 確定是不同的帳號。
    Other,
    /// 無法確認是不是同一個帳號。
    Unknown,
}

impl Issue {
    /// 以 `key`（帶有 `{reason}`）組成給使用者看的說明。
    fn describe(self, key: &str) -> String {
        let reason = tr(match self {
            Self::Other => "account.other",
            Self::Unknown => "account.unknown",
        });
        trf(key, &[("reason", &reason)])
    }
}

/// 有問題時拒絕操作；`key` 是帶有 `{reason}` 的錯誤訊息鍵。
pub fn ensure_same(issue: Option<Issue>, key: &str) -> Result<(), String> {
    issue.map_or(Ok(()), |i| Err(i.describe(key)))
}

/// 畫面上要停用的功能與說明。這裡只決定顯示；真正的拒絕在執行操作的地方（`ensure_same`）。
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Restrictions {
    /// 已翻譯的說明；沒有限制時為 `None`。
    pub warning: Option<String>,
    /// 停用切換。
    pub switch: bool,
    /// 停用「開啟」開機自動啟動。關閉仍然允許，才能移除先前綁錯帳號的排程。
    pub autostart: bool,
}

impl Restrictions {
    /// RustDesk 安裝為系統服務時，切換的是整台電腦共用的服務設定，與執行本程式的帳號無關，
    /// 所以只停用開機自動啟動。`service_installed` 只在需要時才查詢。
    pub fn of(issue: Option<Issue>, service_installed: impl FnOnce() -> bool) -> Self {
        let Some(issue) = issue else {
            return Self::default();
        };
        let switch = !service_installed();
        let key = if switch {
            "warn.account_switch"
        } else {
            "warn.account_autostart"
        };
        Self {
            warning: Some(issue.describe(key)),
            switch,
            autostart: true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `None` 代表查詢失敗。
    struct Fake {
        process: Option<u32>,
        session: Option<u32>,
        desktop: Option<u32>,
        elevated_desktop: bool,
    }

    fn answer(id: Option<u32>, what: &str) -> io::Result<u32> {
        id.ok_or_else(|| io::Error::other(format!("no {what}")))
    }

    impl AccountSource for Fake {
        type Id = u32;
        fn process(&self) -> io::Result<u32> {
            answer(self.process, "process")
        }
        fn session(&self) -> io::Result<u32> {
            answer(self.session, "session")
        }
        fn desktop(&self) -> io::Result<Desktop<u32>> {
            Ok(Desktop {
                account: answer(self.desktop, "desktop")?,
                elevated: self.elevated_desktop,
            })
        }
    }

    const A: Option<u32> = Some(1001);
    const B: Option<u32> = Some(1002);

    fn check(process: Option<u32>, session: Option<u32>, desktop: Option<u32>) -> Relation {
        relation(&Fake {
            process,
            session,
            desktop,
            elevated_desktop: false,
        })
    }

    #[test]
    fn same_account_is_never_restricted() {
        for r in [check(A, A, A), check(A, A, None), check(A, None, A)] {
            assert_eq!(r, Relation::Same);
            assert!(r.is_settled());
            for strict in [true, false] {
                assert_eq!(r.issue(strict), None);
            }
        }
    }

    /// UAC 輸入另一個管理員：不論是否確定已提升，都要限制。
    #[test]
    fn another_account_is_always_restricted() {
        for r in [check(B, A, A), check(B, A, None), check(B, None, A)] {
            assert_eq!(r, Relation::Other);
            assert!(r.is_settled());
            for strict in [true, false] {
                assert_eq!(r.issue(strict), Some(Issue::Other));
            }
        }
    }

    /// 工作階段紀錄優先：從已提升的程式重新啟動檔案總管時，桌面會變成管理員的，登入者仍然不同。
    #[test]
    fn session_record_wins_over_the_desktop() {
        assert_eq!(check(B, A, B), Relation::Other);
        assert_eq!(check(A, A, B), Relation::Same);
    }

    /// 已提升的檔案總管可能屬於 UAC 輸入的那個管理員：不論它是誰，都不能當成登入者。
    #[test]
    fn elevated_desktop_does_not_identify_the_user() {
        for desktop in [A, B] {
            let mut source = Fake {
                process: B,
                session: None,
                desktop,
                elevated_desktop: true,
            };
            let r = relation(&source);
            assert!(matches!(r, Relation::Unknown(_)), "{r:?}");
            assert_eq!(r.issue(true), Some(Issue::Unknown));
            // 工作階段紀錄查得到時不需要桌面，不受影響
            source.session = B;
            assert_eq!(relation(&source), Relation::Same);
        }
    }

    /// 查不到就不能當成相同；只有已提升（或無法確定）時才限制，一般權限下不影響使用。
    #[test]
    fn unknown_account_is_restricted_only_when_elevated() {
        for r in [check(A, None, None), check(None, A, A)] {
            assert!(matches!(r, Relation::Unknown(_)), "{r:?}");
            assert!(!r.is_settled());
            assert_eq!(r.issue(true), Some(Issue::Unknown));
            assert_eq!(r.issue(false), None);
        }
        let Relation::Unknown(reason) = check(A, None, None) else {
            unreachable!()
        };
        assert!(reason.contains("no session") && reason.contains("no desktop"));
    }

    #[test]
    fn only_problems_are_logged() {
        assert_eq!(check(A, A, A).log_message(), None);
        for r in [check(B, A, A), check(None, A, A)] {
            assert!(r.log_message().is_some());
        }
    }

    #[test]
    fn refusal_names_the_reason() {
        assert_eq!(ensure_same(None, "err.account_switch"), Ok(()));
        for (issue, reason) in [
            (Issue::Other, "account.other"),
            (Issue::Unknown, "account.unknown"),
        ] {
            for key in ["err.account_switch", "err.account_autostart"] {
                let e = ensure_same(Some(issue), key).unwrap_err();
                assert!(e.contains(&tr(reason)), "{e}");
                assert!(!e.contains('{'), "{e}");
            }
        }
    }

    #[test]
    fn restrictions_depend_on_the_kind_of_installation() {
        let unused = || panic!("沒有問題時不必查詢是否安裝服務");
        assert_eq!(Restrictions::of(None, unused), Restrictions::default());
        for issue in [Issue::Other, Issue::Unknown] {
            let portable = Restrictions::of(Some(issue), || false);
            assert!(portable.switch && portable.autostart);
            let service = Restrictions::of(Some(issue), || true);
            assert!(!service.switch && service.autostart);
            assert!(portable.warning.is_some() && service.warning.is_some());
            assert_ne!(portable.warning, service.warning);
        }
    }
}
