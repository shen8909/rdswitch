//! 短時間內共用同一次查詢的結果。
//!
//! 查詢目前設定要逐項啟動外部程式，而一次操作之後系統匣選單與主視窗會接連各查一次。
//! 結果只在 `max_age` 內有效；會改變結果的操作完成後，由呼叫端 `invalidate`。

use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

pub struct Cache<T> {
    max_age: Duration,
    slot: Mutex<Option<(Instant, T)>>,
}

impl<T: Clone> Cache<T> {
    pub const fn new(max_age: Duration) -> Self {
        Self {
            max_age,
            slot: Mutex::new(None),
        }
    }

    /// 取得仍有效的結果，否則以 `load` 查詢。同時有多個呼叫端時只查詢一次，其他的等待結果，
    /// 因此不可在主執行緒呼叫。
    pub fn get(&self, load: impl FnOnce() -> T) -> T {
        self.get_at(Instant::now, load)
    }

    fn get_at(&self, now: impl Fn() -> Instant, load: impl FnOnce() -> T) -> T {
        let mut slot = self.lock();
        if let Some((at, value)) = slot.as_ref() {
            if now().saturating_duration_since(*at) < self.max_age {
                return value.clone();
            }
        }
        let value = load();
        // 從查詢完成起算：查詢本身很慢時，結果不會一產生就過期
        *slot = Some((now(), value.clone()));
        value
    }

    /// 捨棄結果。進行中的查詢可能讀到操作之前的狀態，因此會等它完成再捨棄。
    pub fn invalidate(&self) {
        *self.lock() = None;
    }

    fn lock(&self) -> MutexGuard<'_, Option<(Instant, T)>> {
        self.slot.lock().unwrap_or_else(|e| e.into_inner())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::sync::atomic::{AtomicU32, Ordering::SeqCst};

    const AGE: Duration = Duration::from_secs(10);

    #[test]
    fn reuses_the_result_until_it_expires_or_is_invalidated() {
        let cache = Cache::new(AGE);
        let start = Instant::now();
        let elapsed = Cell::new(Duration::ZERO);
        let loads = Cell::new(0);
        let get = || {
            cache.get_at(
                || start + elapsed.get(),
                || {
                    loads.set(loads.get() + 1);
                    loads.get()
                },
            )
        };
        assert_eq!([get(), get()], [1, 1]);
        elapsed.set(AGE - Duration::from_millis(1));
        assert_eq!(get(), 1);
        elapsed.set(AGE);
        assert_eq!(get(), 2, "過期後要重新查詢");
        cache.invalidate();
        assert_eq!(get(), 3, "狀態改變後不可沿用舊結果");
    }

    #[test]
    fn a_slow_query_is_not_expired_on_arrival() {
        let cache = Cache::new(AGE);
        let start = Instant::now();
        let elapsed = Cell::new(Duration::ZERO);
        let now = || start + elapsed.get();
        cache.get_at(now, || elapsed.set(AGE * 3));
        cache.get_at(now, || panic!("不應重新查詢"));
    }

    #[test]
    fn concurrent_callers_share_one_query() {
        let cache = Cache::new(AGE);
        let loads = AtomicU32::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    cache.get(|| {
                        std::thread::sleep(Duration::from_millis(20));
                        loads.fetch_add(1, SeqCst);
                    })
                });
            }
        });
        assert_eq!(loads.load(SeqCst), 1);
    }
}
