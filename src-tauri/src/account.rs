//! 「登入這個工作階段的帳號」與「執行本程式的帳號」是不是同一個，以及不同時要停用什麼。
//! 純函式；帳號由呼叫端注入（`AccountSource`），可以不建立真實帳號就測試每一種情況。
//!
//! Windows 的 UAC 可以輸入另一個系統管理員的帳號，本程式就會以那個帳號執行：`%APPDATA%`
//! 與「目前的帳號」都是那個管理員的。這時寫入 RustDesk 的使用者設定、建立登入時啟動的排程，
//! 改到的都不是坐在電腦前的人的，卻會顯示成功。

use crate::i18n::{tr, trf};
use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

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
    /// 整台電腦停用了 UAC，而且這個權杖沒有權限分離。
    pub uac_disabled: bool,
}

impl<Id> Desktop<Id> {
    /// 可以代表登入者的帳號。
    ///
    /// 登入時由系統啟動的檔案總管是一般權限。已提升的檔案總管可能是有人在 UAC 輸入另一個
    /// 管理員之後，由已提升的程式重新啟動的，它的帳號就是那個管理員：拿來比對會把別人當成
    /// 登入者。停用 UAC 的電腦例外：桌面本來就是已提升的，也沒有 UAC 可以輸入另一個帳號。
    /// 以內建 Administrator 登入時桌面同樣是已提升的，但 UAC 仍在，和前一種情況無法分辨，
    /// 所以不採用；這只影響連工作階段紀錄都查不到的時候。
    fn signed_in(self) -> io::Result<Id> {
        if self.elevated && !self.uac_disabled {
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

/// 比對帳號並記住結果，每次最多等待指定的時間。
///
/// 由帳號名稱查 SID 可能要等網域控制站回應，離線時會等很久，而且不能中止。因此在另一個執行緒
/// 查詢，呼叫端等到時限就先繼續；查詢仍會做完，結果晚到時以 `on_change` 通知。
pub struct Lookup {
    query: Box<dyn Fn() -> Relation + Send + Sync>,
    on_change: OnceLock<Box<dyn Fn() + Send + Sync>>,
    progress: Mutex<Progress>,
    finished: Condvar,
}

#[derive(Default)]
struct Progress {
    /// 最近一次的結果；第一次查詢完成前是 `None`。
    last: Option<Relation>,
    running: bool,
    /// 這次查詢期間有呼叫端等不到結果，用的是 `last`。
    overdue: bool,
}

impl Lookup {
    pub fn new(query: impl Fn() -> Relation + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            query: Box::new(query),
            on_change: OnceLock::new(),
            progress: Mutex::default(),
            finished: Condvar::new(),
        })
    }

    /// 設定結果晚到、而且結論與呼叫端先前拿到的不同時的通知（在背景執行緒呼叫）；只有第一次設定有效。
    pub fn on_change(&self, notify: impl Fn() + Send + Sync + 'static) {
        let _ = self.on_change.set(Box::new(notify));
    }

    /// 取得結果，最多等待 `limit`；等不到時是上一次的結果，第一次查詢完成前是 `None`。
    /// 還不確定時每次都重新查詢，例如登入時桌面還沒準備好。不可在主執行緒呼叫。
    pub fn get(self: &Arc<Self>, limit: Duration) -> Option<Relation> {
        self.start();
        let (mut progress, _) = self
            .finished
            .wait_timeout_while(self.lock(), limit, |p| p.running)
            .unwrap_or_else(|e| e.into_inner());
        progress.overdue |= progress.running;
        progress.last.clone()
    }

    /// 已經確定，或正在查詢時不做任何事。
    fn start(self: &Arc<Self>) {
        {
            let mut progress = self.lock();
            let settled = progress.last.as_ref().is_some_and(Relation::is_settled);
            if settled || progress.running {
                return;
            }
            progress.running = true;
            progress.overdue = false;
        }
        let this = Arc::clone(self);
        let spawned = std::thread::Builder::new()
            .name("account-lookup".into())
            .spawn(move || this.finish((this.query)()));
        if let Err(e) = spawned {
            self.finish(Relation::Unknown(format!("lookup thread: {e}")));
        }
    }

    fn finish(&self, relation: Relation) {
        // 只比較結論：原因的文字每次可能不同，而通知會讓畫面更新、再次查詢，不可因此循環
        let conclusion = |r: &Relation| r.issue(true);
        let outdated = {
            let mut progress = self.lock();
            let before = progress.last.as_ref().map(conclusion);
            let changed = before != Some(conclusion(&relation));
            progress.last = Some(relation);
            progress.running = false;
            changed && progress.overdue
        };
        self.finished.notify_all();
        if let (true, Some(notify)) = (outdated, self.on_change.get()) {
            notify();
        }
    }

    fn lock(&self) -> MutexGuard<'_, Progress> {
        self.progress.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// 畫面要顯示的查詢結果。只供顯示；執行操作前要等到確定的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// 第一次查詢還沒完成，等不到結果。
    Pending,
    Known(Option<Issue>),
}

impl Status {
    /// 要顯示的限制原因。查詢中不限制，以免同一個帳號先閃過警告；這時執行的操作會等待結果。
    pub fn issue(self) -> Option<Issue> {
        match self {
            Self::Pending => None,
            Self::Known(issue) => issue,
        }
    }

    /// 這個帳號的設定檔可不可以當成登入者的來顯示；查詢中還不可以。
    pub fn is_own_account(self) -> bool {
        self == Self::Known(None)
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
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::mpsc;
    use std::time::Instant;

    /// `None` 代表查詢失敗。
    struct Fake {
        process: Option<u32>,
        session: Option<u32>,
        desktop: Option<u32>,
        elevated_desktop: bool,
        uac_disabled: bool,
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
                uac_disabled: self.uac_disabled,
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
            uac_disabled: false,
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
                uac_disabled: false,
            };
            let r = relation(&source);
            assert!(matches!(r, Relation::Unknown(_)), "{r:?}");
            assert_eq!(r.issue(true), Some(Issue::Unknown));
            // 工作階段紀錄查得到時不需要桌面，不受影響
            source.session = B;
            assert_eq!(relation(&source), Relation::Same);
        }
    }

    /// 停用 UAC 時桌面一定是已提升的：查不到工作階段帳號的 SID 也不可誤擋同一個帳號，
    /// 不同的帳號仍要分得出來。
    #[test]
    fn elevated_desktop_is_trusted_when_uac_is_disabled() {
        for (process, expected) in [(A, Relation::Same), (B, Relation::Other)] {
            let source = Fake {
                process,
                session: None,
                desktop: A,
                elevated_desktop: true,
                uac_disabled: true,
            };
            assert_eq!(relation(&source), expected);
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

    /// 由測試決定每次查詢何時完成、結果是什麼；另外回報查詢開始的次數與通知的次數。
    struct Controlled {
        lookup: Arc<Lookup>,
        answer: mpsc::Sender<Relation>,
        queries: Arc<AtomicUsize>,
        changes: mpsc::Receiver<()>,
    }

    fn controlled() -> Controlled {
        let (answer, answers) = mpsc::channel();
        let answers = Mutex::new(answers);
        let queries = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&queries);
        let lookup = Lookup::new(move || {
            counter.fetch_add(1, Ordering::SeqCst);
            let answers = answers.lock().unwrap();
            answers
                .recv_timeout(LONG)
                .unwrap_or_else(|_| unknown("test ended"))
        });
        let (changed, changes) = mpsc::channel();
        lookup.on_change(move || {
            let _ = changed.send(());
        });
        Controlled {
            lookup,
            answer,
            queries,
            changes,
        }
    }

    const LONG: Duration = Duration::from_secs(20);
    const SHORT: Duration = Duration::from_millis(50);

    fn unknown(reason: &str) -> Relation {
        Relation::Unknown(reason.into())
    }

    /// 查詢卡住時（例如網域離線）只等到時限；結果晚到時通知一次，之後不再查詢。
    #[test]
    fn stuck_lookup_is_bounded_and_reported_when_it_finishes() {
        let c = controlled();
        let started = Instant::now();
        for _ in 0..3 {
            assert_eq!(c.lookup.get(SHORT), None);
        }
        assert!(started.elapsed() < LONG / 4, "{:?}", started.elapsed());
        assert!(c.changes.try_recv().is_err());

        c.answer.send(Relation::Same).unwrap();
        c.changes.recv_timeout(LONG).unwrap();
        assert_eq!(c.lookup.get(Duration::ZERO), Some(Relation::Same));
        // 確定之後不再查詢，前面重複的要求也只查了一次
        assert_eq!(c.queries.load(Ordering::SeqCst), 1);
        assert!(c.changes.recv_timeout(SHORT).is_err());
    }

    /// 呼叫端已經等到結果時不必通知，否則啟動時每次都會重畫兩次。
    #[test]
    fn result_in_time_is_not_reported_again() {
        let c = controlled();
        c.answer.send(Relation::Other).unwrap();
        assert_eq!(c.lookup.get(LONG), Some(Relation::Other));
        assert!(c.changes.recv_timeout(SHORT).is_err());
    }

    /// 查不到時之後再查；再查太慢時沿用上次的結果，結論沒變就不通知，
    /// 否則「通知、更新畫面、再查詢」會不斷循環。
    #[test]
    fn unknown_result_is_retried_without_looping() {
        let c = controlled();
        c.answer.send(unknown("first")).unwrap();
        assert_eq!(c.lookup.get(LONG), Some(unknown("first")));

        assert_eq!(c.lookup.get(SHORT), Some(unknown("first")));
        c.answer.send(unknown("second")).unwrap();
        assert!(c.changes.recv_timeout(SHORT).is_err());

        // 上一次查詢可能還在收尾，因此等到新的結論為止
        c.answer.send(Relation::Same).unwrap();
        let deadline = Instant::now() + LONG;
        while c.lookup.get(SHORT) != Some(Relation::Same) {
            assert!(Instant::now() < deadline);
        }
        assert_eq!(c.queries.load(Ordering::SeqCst), 3);
    }

    /// 查詢中不顯示警告，也不把設定檔當成登入者的。
    #[test]
    fn pending_status_neither_warns_nor_vouches() {
        assert_eq!(Status::Pending.issue(), None);
        assert!(!Status::Pending.is_own_account());
        assert!(Status::Known(None).is_own_account());
        for issue in [Issue::Other, Issue::Unknown] {
            assert_eq!(Status::Known(Some(issue)).issue(), Some(issue));
            assert!(!Status::Known(Some(issue)).is_own_account());
        }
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
