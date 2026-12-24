//! 操作閘門：會動到設定的操作一次只進行一個，而且程式結束或安裝更新之前要等它做完。
//!
//! 切換途中結束行程，會留下新舊混合的設定，或是 RustDesk 被關閉後沒有重新開啟。
//!
//! 同一台電腦的其他使用者（或同一人的另一個工作階段）也可能正在執行 rdswitch：
//! 每個操作另外持有跨行程的鎖（`Exclusion`），兩邊的切換才不會交錯寫入 RustDesk 的服務設定。

use crate::i18n::tr;
use crate::platform;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

/// 本程式所有會動到設定的操作（切換、profile、最愛、語言、開機啟動，以及安裝更新）。
pub static OPERATIONS: Gate<OtherProcesses> = Gate::new(OtherProcesses);

/// 與其他行程的互斥。
pub trait Exclusion {
    /// 丟棄時釋放。
    type Held;
    /// 在有限的時間內取得；取得不到時回傳給使用者看的原因。
    fn acquire(&self) -> Result<Self::Held, String>;
    /// 同 `acquire`，但不等待；取得不到時回傳 `None`。
    fn try_acquire(&self) -> Option<Self::Held>;
    /// 只與同一個帳號的行程互斥，保護自己的設定檔；取得不到也不影響操作。
    fn acquire_own(&self) -> Option<Self::Held>;
}

/// 與其他 rdswitch 行程互斥（見 `platform::hold_operation_lock`）。
pub struct OtherProcesses;

impl Exclusion for OtherProcesses {
    type Held = platform::OperationLock;

    fn acquire(&self) -> Result<Self::Held, String> {
        platform::hold_operation_lock()
    }

    fn try_acquire(&self) -> Option<Self::Held> {
        platform::try_operation_lock()
    }

    fn acquire_own(&self) -> Option<Self::Held> {
        Some(platform::hold_preferences_lock())
    }
}

pub struct Gate<X> {
    others: X,
    /// 操作進行期間持有；值為「是否已關閉」，關閉後不再開始新的操作。
    closed: Mutex<bool>,
    failures: AtomicU32,
    /// 正在執行 `finish` 的操作（安裝更新）。
    finishing: AtomicBool,
    /// 已決定不等安裝做完就結束程式。
    abandoned: AtomicBool,
}

/// `close` 的結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closing {
    /// 沒有操作在進行，也不會再開始新的操作。
    Closed,
    /// 等待期間有操作失敗，沒有關閉。
    Failed,
    /// 安裝更新超過時限仍未做完，不再等待。
    Abandoned,
}

impl<X: Exclusion> Gate<X> {
    pub const fn new(others: X) -> Self {
        Self {
            others,
            closed: Mutex::new(false),
            failures: AtomicU32::new(0),
            finishing: AtomicBool::new(false),
            abandoned: AtomicBool::new(false),
        }
    }

    /// 等前一個操作結束後執行 `f`；已關閉，或其他行程的操作一直沒做完時，不執行並回傳錯誤。操作可能持續數秒以上
    /// （例如等待使用者輸入密碼），不可在主執行緒呼叫。
    ///
    /// 因為其他行程而不執行時，先以 `refused` 留下紀錄再釋放閘門：`f` 裡的操作紀錄這時還沒有機會寫。
    pub fn run<T>(
        &self,
        refused: impl FnOnce(&str),
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        self.next(|| self.exclusively(refused, f))
    }

    /// 沒有任何操作在進行（包含其他行程）時執行 `f`，期間也不會有新的操作開始。
    /// 有操作在進行或已關閉時不等待，回傳 `None`，由呼叫端稍後再試。用於可以延後的整理工作。
    pub fn when_idle<T>(&self, f: impl FnOnce() -> T) -> Option<T> {
        let closed = self.try_lock()?;
        if *closed {
            return None;
        }
        let _held = self.others.try_acquire()?;
        Some(f())
    }

    /// 同 `run`，但不與其他帳號的行程互斥：只用於自己的偏好設定（最愛、語言），
    /// 不必因為別人正在切換而等待或被拒絕。
    pub fn run_local<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        self.next(|| self.with_own(f))
    }

    fn next<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let closed = self.lock();
        if *closed {
            return Err(tr("err.closing"));
        }
        self.counted(f())
    }

    /// 執行最後一個操作：成功後就關閉。失敗時維持開放，程式可以繼續使用。
    /// 等待期間有操作失敗就不執行（理由同 `close`）。
    ///
    /// `f` 必須能在本程式結束後自行做完，或中斷也不留下半套結果：`close` 可能不等它。
    pub fn finish<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let before = self.failures.load(SeqCst);
        let mut closed = self.lock();
        if *closed {
            return Err(tr("err.closing"));
        }
        if self.failures.load(SeqCst) != before {
            return Err(tr("err.previous_failed"));
        }
        self.finishing.store(true, SeqCst);
        // 失敗一律由呼叫端記錄（見 `install_update` 指令），不必另外通知
        let result = self.counted(self.exclusively(|_| {}, f));
        self.finishing.store(false, SeqCst);
        *closed = result.is_ok();
        result
    }

    /// 等進行中的操作結束後關閉。等待期間有操作失敗就不關閉：此時結束程式，
    /// 使用者會看不到失敗的原因。
    ///
    /// 安裝更新由系統的安裝程式進行，可能卡住而且不能中止，因此最多等 `install_limit`；
    /// 其他操作的每一步都有時限，會等到做完，途中放手會留下只改了一半的設定。
    pub fn close(&self, install_limit: Duration) -> Closing {
        let before = self.failures.load(SeqCst);
        let deadline = Instant::now() + install_limit;
        let give_up = || Instant::now() >= deadline && self.finishing.load(SeqCst);
        let Some(mut closed) = self.wait_until(give_up) else {
            self.abandoned.store(true, SeqCst);
            return Closing::Abandoned;
        };
        if self.failures.load(SeqCst) != before {
            return Closing::Failed;
        }
        *closed = true;
        Closing::Closed
    }

    /// 與 `close` 相同，但不論哪種操作都最多等待 `limit`，且不理會失敗；供無法取消的結束流程使用。
    /// 回傳是否可以放心結束；`close` 已決定不等安裝時直接返回，不再等一次。
    pub fn close_within(&self, limit: Duration) -> bool {
        if self.abandoned.load(SeqCst) {
            return true;
        }
        let deadline = Instant::now() + limit;
        match self.wait_until(|| Instant::now() >= deadline) {
            Some(mut closed) => {
                *closed = true;
                true
            }
            None => false,
        }
    }

    /// 等進行中的操作結束；`give_up` 成立時放棄並回傳 `None`。
    fn wait_until(&self, give_up: impl Fn() -> bool) -> Option<MutexGuard<'_, bool>> {
        const POLL: Duration = Duration::from_millis(50);
        loop {
            if let Some(closed) = self.try_lock() {
                return Some(closed);
            }
            if give_up() {
                return None;
            }
            thread::sleep(POLL);
        }
    }

    pub fn is_busy(&self) -> bool {
        self.try_lock().is_none()
    }

    /// 持有跨行程的鎖執行 `f`；取得不到就不執行，並以 `refused` 通知原因。
    fn exclusively<T>(
        &self,
        refused: impl FnOnce(&str),
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let _held = self.others.acquire().inspect_err(|e| refused(e))?;
        self.with_own(f)
    }

    /// 持有自己的鎖執行 `f`。一律在全機的鎖之後才取得，不會與別的行程互相等待。
    fn with_own<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let _own = self.others.acquire_own();
        f()
    }

    /// 記下失敗；必須在釋放鎖之前呼叫，等待中的 `close` 與 `finish` 才看得到。
    fn counted<T>(&self, result: Result<T, String>) -> Result<T, String> {
        if result.is_err() {
            self.failures.fetch_add(1, SeqCst);
        }
        result
    }

    fn lock(&self) -> MutexGuard<'_, bool> {
        self.closed.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn try_lock(&self) -> Option<MutexGuard<'_, bool>> {
        match self.closed.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::channel;

    const STEP: Duration = Duration::from_millis(100);

    /// 沒有其他行程。
    struct Alone;

    impl Exclusion for Alone {
        type Held = ();
        fn acquire(&self) -> Result<(), String> {
            Ok(())
        }
        fn try_acquire(&self) -> Option<()> {
            Some(())
        }
        fn acquire_own(&self) -> Option<()> {
            None
        }
    }

    /// 模擬另一個行程：`busy` 時取得不到，並記下目前持有的數量。
    #[derive(Default)]
    struct Others {
        busy: AtomicBool,
        held: AtomicU32,
        own: AtomicU32,
    }

    struct Token<'a>(&'a AtomicU32);

    impl Drop for Token<'_> {
        fn drop(&mut self) {
            self.0.fetch_sub(1, SeqCst);
        }
    }

    impl<'a> Exclusion for &'a Others {
        type Held = Token<'a>;
        fn acquire(&self) -> Result<Token<'a>, String> {
            if self.busy.load(SeqCst) {
                return Err("busy".into());
            }
            self.held.fetch_add(1, SeqCst);
            Ok(Token(&self.held))
        }
        fn try_acquire(&self) -> Option<Token<'a>> {
            self.acquire().ok()
        }
        fn acquire_own(&self) -> Option<Token<'a>> {
            self.own.fetch_add(1, SeqCst);
            Some(Token(&self.own))
        }
    }

    /// 執行沒有理由被其他行程擋下的操作；操作自己的失敗不可當成被擋下。
    fn run<X: Exclusion, T>(
        gate: &Gate<X>,
        f: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        gate.run(|e| panic!("不應該被擋下：{e}"), f)
    }

    /// 其他行程正在變更設定時不可執行，也不可因此關閉閘門；執行期間持有、不論成敗都要釋放。
    #[test]
    fn operations_exclude_other_processes() {
        let others = Others::default();
        let gate = Gate::new(&others);
        let held = || others.held.load(SeqCst);
        let own = || others.own.load(SeqCst);

        others.busy.store(true, SeqCst);
        let refused = Err::<(), _>("busy".to_string());
        let mut reason = None;
        let result = gate.run(
            |e| reason = Some((e.to_string(), gate.is_busy())),
            || panic!("不應該執行"),
        );
        assert_eq!(result, refused);
        assert_eq!(
            reason,
            Some(("busy".to_string(), true)),
            "要在釋放閘門之前留下紀錄，否則等著結束程式的一方可能先離開"
        );
        assert_eq!(gate.when_idle(|| panic!("不應該執行")), None::<()>);
        assert_eq!(gate.finish(|| panic!("不應該執行")), refused);
        let local = gate.run_local(|| Ok((held(), own())));
        assert_eq!(local, Ok((0, 1)), "偏好設定不受影響，但仍持有自己的鎖");
        assert_eq!(own(), 0);

        others.busy.store(false, SeqCst);
        assert_eq!(run(&gate, || Ok((held(), own()))), Ok((1, 1)));
        assert_eq!(held(), 0);
        assert_eq!(gate.when_idle(held), Some(1));
        assert_eq!(held(), 0);
        assert_eq!(run(&gate, || Err::<(), _>("x".into())), Err("x".into()));
        assert_eq!(held(), 0);
        assert_eq!(gate.finish(|| Ok(held())), Ok(1));
        assert_eq!(held(), 0);
    }

    /// 安裝的時限為零，仍要等其他操作做完。
    fn close(gate: &Gate<Alone>) -> Closing {
        gate.close(Duration::ZERO)
    }

    /// 同時進行的「讀出-修改-寫回」必須依序執行，否則後寫的會蓋掉先寫的變更。
    #[test]
    fn operations_are_serialized() {
        let gate = Gate::new(Alone);
        let value = AtomicU32::new(0);
        thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    run(&gate, || {
                        let v = value.load(SeqCst);
                        thread::sleep(Duration::from_millis(5));
                        value.store(v + 1, SeqCst);
                        Ok(())
                    })
                });
            }
        });
        assert_eq!(value.load(SeqCst), 8);
    }

    /// 在操作 `result` 進行途中呼叫 `closing`；回傳它的結果，以及它返回時操作是否已經完成。
    fn close_during<T: Send>(
        gate: &Gate<Alone>,
        result: Result<(), String>,
        closing: impl FnOnce(&Gate<Alone>) -> T + Send,
    ) -> (T, bool) {
        let done = AtomicBool::new(false);
        let (started, wait_started) = channel();
        thread::scope(|s| {
            s.spawn(|| {
                run(gate, || {
                    started.send(()).unwrap();
                    thread::sleep(STEP * 3);
                    done.store(true, SeqCst);
                    result
                })
            });
            wait_started.recv().unwrap();
            assert!(gate.is_busy());
            let out = closing(gate);
            (out, done.load(SeqCst))
        })
    }

    fn refuses_new_operations(gate: &Gate<Alone>) -> bool {
        run(gate, || Ok(())) == Err(tr("err.closing"))
    }

    #[test]
    fn closing_waits_for_the_running_operation_and_refuses_new_ones() {
        let gate = Gate::new(Alone);
        assert_eq!(close_during(&gate, Ok(()), close), (Closing::Closed, true));
        assert!(refuses_new_operations(&gate));
        assert!(gate.finish(|| Ok(())).is_err(), "結束途中不可再安裝更新");
        assert_eq!(close(&gate), Closing::Closed, "重複關閉不可卡住");
    }

    #[test]
    fn a_failure_while_waiting_keeps_the_app_open() {
        let gate = Gate::new(Alone);
        let failed = close_during(&gate, Err("boom".into()), close);
        assert_eq!(failed, (Closing::Failed, true));
        assert!(!refuses_new_operations(&gate));
        assert_eq!(
            close(&gate),
            Closing::Closed,
            "使用者看過錯誤後可以再次結束"
        );
    }

    /// 安裝更新卡住時，「結束」不可永遠等下去；離開前的最後一次等待也要略過。
    #[test]
    fn closing_does_not_wait_forever_for_an_installation() {
        let gate = Gate::new(Alone);
        let (started, wait_started) = channel();
        let (release, wait_release) = channel::<()>();
        thread::scope(|s| {
            let gate = &gate;
            s.spawn(move || {
                gate.finish(|| {
                    started.send(()).unwrap();
                    wait_release.recv().unwrap();
                    Ok(())
                })
            });
            wait_started.recv().unwrap();
            assert_eq!(gate.close(STEP), Closing::Abandoned);
            assert!(gate.is_busy(), "安裝仍在進行");
            assert!(gate.close_within(STEP * 1000));
            release.send(()).unwrap();
        });
    }

    /// 整理工作不可等待操作，也不可在程式結束途中開始。
    #[test]
    fn idle_work_is_skipped_while_busy_or_closed() {
        let gate = Gate::new(Alone);
        let skipped = close_during(&gate, Ok(()), |g| g.when_idle(|| ()));
        assert_eq!(skipped, (None, false));
        assert_eq!(gate.when_idle(|| 7), Some(7));
        assert_eq!(close(&gate), Closing::Closed);
        assert_eq!(gate.when_idle(|| 7), None);
    }

    #[test]
    fn bounded_closing_gives_up_at_the_limit() {
        let gate = Gate::new(Alone);
        let gave_up = close_during(&gate, Ok(()), |g| g.close_within(STEP));
        assert_eq!(gave_up, (false, false));
        assert!(!refuses_new_operations(&gate));

        let failed = close_during(&gate, Err("boom".into()), |g| g.close_within(STEP * 100));
        assert_eq!(failed, (true, true));
        assert!(refuses_new_operations(&gate));
    }

    #[test]
    fn the_final_operation_closes_only_on_success() {
        let gate = Gate::new(Alone);
        assert_eq!(gate.finish(|| Err::<(), _>("x".into())), Err("x".into()));
        assert!(!refuses_new_operations(&gate));
        assert_eq!(gate.finish(|| Ok(7)), Ok(7));
        assert!(refuses_new_operations(&gate));
    }

    /// 安裝更新要等切換做完才開始；切換失敗就不安裝，否則使用者會看不到錯誤。
    #[test]
    fn the_final_operation_waits_and_is_skipped_after_a_failure() {
        let gate = Gate::new(Alone);
        let failed = close_during(&gate, Err("boom".into()), |g| {
            g.finish(|| -> Result<(), String> { panic!("不應該執行") })
        });
        assert_eq!(failed, (Err(tr("err.previous_failed")), true));
        assert!(!refuses_new_operations(&gate));

        let done = close_during(&gate, Ok(()), |g| g.finish(|| Ok(())));
        assert_eq!(done, (Ok(()), true));
        assert!(refuses_new_operations(&gate));
    }
}
