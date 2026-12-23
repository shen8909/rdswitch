//! 操作閘門：會動到設定的操作一次只進行一個，而且程式結束或安裝更新之前要等它做完。
//!
//! 切換途中結束行程，會留下新舊混合的設定，或是 RustDesk 被關閉後沒有重新開啟。

use crate::i18n::tr;
use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
use std::sync::{Mutex, MutexGuard, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

/// 本程式所有會動到設定的操作（切換、profile、最愛、語言、開機啟動，以及安裝更新）。
pub static OPERATIONS: Gate = Gate::new();

pub struct Gate {
    /// 操作進行期間持有；值為「是否已關閉」，關閉後不再開始新的操作。
    closed: Mutex<bool>,
    failures: AtomicU32,
}

impl Gate {
    pub const fn new() -> Self {
        Self {
            closed: Mutex::new(false),
            failures: AtomicU32::new(0),
        }
    }

    /// 等前一個操作結束後執行 `f`；已關閉時不執行並回傳錯誤。操作可能持續數秒以上
    /// （例如等待使用者輸入密碼），不可在主執行緒呼叫。
    pub fn run<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let closed = self.lock();
        if *closed {
            return Err(tr("err.closing"));
        }
        self.counted(f())
    }

    /// 執行最後一個操作：成功後就關閉。失敗時維持開放，程式可以繼續使用。
    /// 等待期間有操作失敗就不執行（理由同 `close`）。
    pub fn finish<T>(&self, f: impl FnOnce() -> Result<T, String>) -> Result<T, String> {
        let before = self.failures.load(SeqCst);
        let mut closed = self.lock();
        if *closed {
            return Err(tr("err.closing"));
        }
        if self.failures.load(SeqCst) != before {
            return Err(tr("err.previous_failed"));
        }
        let result = self.counted(f());
        *closed = result.is_ok();
        result
    }

    /// 等進行中的操作結束後關閉。等待期間有操作失敗就不關閉並回傳 `false`：
    /// 此時結束程式，使用者會看不到失敗的原因。
    pub fn close(&self) -> bool {
        let before = self.failures.load(SeqCst);
        let mut closed = self.lock();
        let ok = self.failures.load(SeqCst) == before;
        *closed |= ok;
        ok
    }

    /// 與 `close` 相同，但最多等待 `limit`，且不理會失敗；供無法取消的結束流程使用。
    /// 回傳是否等到操作結束。
    pub fn close_within(&self, limit: Duration) -> bool {
        const POLL: Duration = Duration::from_millis(50);
        let deadline = Instant::now() + limit;
        loop {
            if let Some(mut closed) = self.try_lock() {
                *closed = true;
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            thread::sleep(POLL);
        }
    }

    pub fn is_busy(&self) -> bool {
        self.try_lock().is_none()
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
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::channel;

    const STEP: Duration = Duration::from_millis(100);

    /// 同時進行的「讀出-修改-寫回」必須依序執行，否則後寫的會蓋掉先寫的變更。
    #[test]
    fn operations_are_serialized() {
        let gate = Gate::new();
        let value = AtomicU32::new(0);
        thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    gate.run(|| {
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
        gate: &Gate,
        result: Result<(), String>,
        closing: impl FnOnce(&Gate) -> T + Send,
    ) -> (T, bool) {
        let done = AtomicBool::new(false);
        let (started, wait_started) = channel();
        thread::scope(|s| {
            s.spawn(|| {
                gate.run(|| {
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

    fn refuses_new_operations(gate: &Gate) -> bool {
        gate.run(|| Ok(())) == Err(tr("err.closing"))
    }

    #[test]
    fn closing_waits_for_the_running_operation_and_refuses_new_ones() {
        let gate = Gate::new();
        assert_eq!(close_during(&gate, Ok(()), Gate::close), (true, true));
        assert!(refuses_new_operations(&gate));
        assert!(gate.finish(|| Ok(())).is_err(), "結束途中不可再安裝更新");
        assert!(gate.close(), "重複關閉不可卡住");
    }

    #[test]
    fn a_failure_while_waiting_keeps_the_app_open() {
        let gate = Gate::new();
        let failed = close_during(&gate, Err("boom".into()), Gate::close);
        assert_eq!(failed, (false, true));
        assert!(!refuses_new_operations(&gate));
        assert!(gate.close(), "使用者看過錯誤後可以再次結束");
    }

    #[test]
    fn bounded_closing_gives_up_at_the_limit() {
        let gate = Gate::new();
        let gave_up = close_during(&gate, Ok(()), |g| g.close_within(STEP));
        assert_eq!(gave_up, (false, false));
        assert!(!refuses_new_operations(&gate));

        let failed = close_during(&gate, Err("boom".into()), |g| g.close_within(STEP * 100));
        assert_eq!(failed, (true, true));
        assert!(refuses_new_operations(&gate));
    }

    #[test]
    fn the_final_operation_closes_only_on_success() {
        let gate = Gate::new();
        assert_eq!(gate.finish(|| Err::<(), _>("x".into())), Err("x".into()));
        assert!(!refuses_new_operations(&gate));
        assert_eq!(gate.finish(|| Ok(7)), Ok(7));
        assert!(refuses_new_operations(&gate));
    }

    /// 安裝更新要等切換做完才開始；切換失敗就不安裝，否則使用者會看不到錯誤。
    #[test]
    fn the_final_operation_waits_and_is_skipped_after_a_failure() {
        let gate = Gate::new();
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
