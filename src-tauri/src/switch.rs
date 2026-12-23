//! 切換一組 RustDesk 選項：記下原值 -> 逐項寫入 -> 讀回驗證；任何一步失敗就還原。
//!
//! RustDesk 一次只能設定一個選項，中途失敗會留下新舊混合的設定（例如新伺服器配舊公鑰），
//! 因此四個欄位要當成一個整體處理。選項的讀寫由呼叫端注入（`OptionStore`），
//! 可以用假資料測試每一種失敗的時機。

use crate::i18n::{tr, trf};
use crate::logging;

/// 一組（選項名稱, 值）；空字串代表官方預設。
pub type Options<'a> = [(&'a str, &'a str)];

/// RustDesk 的設定被停用時，`--option` 不論讀寫都只輸出這一行，而且結束碼仍是 0。
pub const SETTINGS_DISABLED: &str = "Settings are disabled!";

/// 讀不到選項的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadError {
    /// RustDesk 的設定已被停用。
    Disabled,
    /// RustDesk 沒有在時限內回應。
    TimedOut,
    /// 其他原因：無法執行、權限不足、輸出不是恰好一行等。
    Unreadable,
}

impl ReadError {
    /// 給使用者看的訊息；`fallback` 是一般讀取失敗時的訊息鍵（帶 `{key}`）。
    fn message(self, fallback: &str, key: &str) -> String {
        match self {
            Self::Disabled => tr("err.settings_disabled"),
            Self::TimedOut => timed_out(),
            Self::Unreadable => trf(fallback, &[("key", key)]),
        }
    }
}

/// RustDesk 沒有在時限內回應的錯誤訊息。
pub fn timed_out() -> String {
    trf("err.run_rustdesk", &[("err", &tr("err.command_timeout"))])
}

/// 讀寫執行中的 RustDesk 選項。
pub trait OptionStore {
    /// 讀不到時回傳錯誤（不可用空字串代替，空字串是合法的值）。
    fn get(&self, key: &str) -> Result<String, ReadError>;
    fn set(&self, key: &str, value: &str) -> Result<(), String>;
}

/// 從 `rustdesk --option <名稱>` 的原始輸出取得選項的值（規則見 `single_line`）。
/// 「設定已停用」的訊息剛好也是一行，不可當成值。
pub fn parse_reading(stdout: &[u8]) -> Result<&str, ReadError> {
    match single_line(stdout) {
        Some(SETTINGS_DISABLED) => Err(ReadError::Disabled),
        Some(value) => Ok(value),
        None => Err(ReadError::Unreadable),
    }
}

/// 輸出中是否有「設定已停用」的訊息（寫入選項時用；寫入成功時 RustDesk 不輸出內容）。
pub fn reports_disabled(output: &str) -> bool {
    output.lines().any(|l| l.trim() == SETTINGS_DISABLED)
}

/// 取出原始輸出的內容：必須恰為一行，且以換行結尾。
/// RustDesk 以 println 輸出值，空值是「一個空行」；完全沒有輸出、多於一行（混入其他訊息）
/// 或內含控制字元都視為讀不到。不可用 trim：空值前面若多一行雜訊，會把雜訊當成值，
/// 還原時就寫回錯誤的設定。
fn single_line(stdout: &[u8]) -> Option<&str> {
    let line = std::str::from_utf8(stdout).ok()?.strip_suffix('\n')?;
    let line = line.strip_suffix('\r').unwrap_or(line);
    (!line.chars().any(char::is_control)).then_some(line)
}

/// 逐項比對讀回的值，回傳第一個不符（或讀不到）的錯誤訊息。
pub fn verify(
    expected: &Options,
    get: impl Fn(&str) -> Result<String, ReadError>,
) -> Result<(), String> {
    for (key, want) in expected {
        match get(key) {
            Ok(now) if now == *want => {}
            Ok(now) => return Err(mismatch(key, &now, want)),
            Err(e) => return Err(e.message("err.option_unreadable", key)),
        }
    }
    Ok(())
}

/// 讀回的值與預期不符的錯誤訊息：畫面顯示兩個值，日誌只記選項名稱。
pub fn mismatch(key: &str, now: &str, expected: &str) -> String {
    logging::hide_message(
        trf(
            "err.mismatch",
            &[("field", key), ("now", now), ("expected", expected)],
        ),
        format!("{key} 讀回的值與預期不符"),
    )
}

/// 把還原的結果併入原本的錯誤：使用者必須知道目前的設定是完整的舊設定，還是可能新舊混合。
pub fn with_rollback(cause: &str, rollback: Result<(), String>) -> String {
    match rollback {
        Ok(()) => trf("err.rolled_back", &[("err", cause)]),
        Err(e) => trf("err.rollback_failed", &[("err", cause), ("detail", &e)]),
    }
}

/// 還原執行完畢：留下操作紀錄，並回傳併入還原結果的錯誤訊息（見 `with_rollback`）。
/// `target` 是被還原的設定（`user` 或 `service`，與備份的標籤一致）；
/// 還原發生在切換的操作範圍內，以 correlation ID 對應到那次切換。
pub fn finish_rollback(target: &str, cause: &str, rollback: Result<(), String>) -> String {
    const ACTION: &str = "profile.rollback";
    match &rollback {
        Ok(()) => logging::audit(ACTION, target, logging::Outcome::Success),
        Err(e) => logging::failure(ACTION, target, e),
    }
    with_rollback(cause, rollback)
}

/// 把所有選項寫成 `values`，再讀回驗證。`keep_going`：寫入失敗後是否繼續寫其餘選項
/// （切換時一失敗就停；還原時要盡量多還原幾項）。
fn write_all(store: &dyn OptionStore, values: &Options, keep_going: bool) -> Result<(), String> {
    let mut first_error = None;
    for (key, value) in values {
        if let Err(e) = store.set(key, value) {
            if !keep_going {
                return Err(e);
            }
            first_error.get_or_insert(e);
        }
    }
    first_error.map_or(Ok(()), Err)?;
    verify(values, |k| store.get(k))
}

/// 切換到 `target`。原值讀不到時不做任何變更（否則失敗了也無法還原）。
pub fn switch(store: &dyn OptionStore, target: &Options) -> Result<(), String> {
    let old = target
        .iter()
        .map(|(key, _)| {
            store
                .get(key)
                .map(|v| (*key, v))
                .map_err(|e| e.message("err.snapshot_failed", key))
        })
        .collect::<Result<Vec<_>, _>>()?;
    write_all(store, target, false).map_err(|cause| {
        let old: Vec<(&str, &str)> = old.iter().map(|(k, v)| (*k, v.as_str())).collect();
        finish_rollback("service", &cause, write_all(store, &old, true))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    const KEYS: [&str; 4] = [
        "custom-rendezvous-server",
        "relay-server",
        "api-server",
        "key",
    ];

    /// 假的 RustDesk：可指定第幾次寫入開始失敗、哪個選項讀不到或寫了沒效果。
    #[derive(Default)]
    struct Fake {
        values: RefCell<HashMap<String, String>>,
        sets: Cell<usize>,
        fail_sets: Vec<usize>,
        unreadable: Option<&'static str>,
        /// 寫入幾次之後設定被停用：讀不到，寫入也不生效。
        disabled_after: Option<usize>,
        /// 讀取時 RustDesk 沒有回應。
        hung: bool,
        /// 這個選項寫入新值時回報成功但沒有生效。
        ignores: Option<(&'static str, &'static str)>,
    }

    impl Fake {
        fn with(values: [&str; 4]) -> Self {
            let f = Self::default();
            for (k, v) in KEYS.iter().zip(values) {
                f.values.borrow_mut().insert(k.to_string(), v.into());
            }
            f
        }

        fn disabled(&self) -> bool {
            self.disabled_after.is_some_and(|n| self.sets.get() >= n)
        }

        fn now(&self) -> Vec<String> {
            KEYS.iter()
                .map(|k| self.values.borrow()[*k].clone())
                .collect()
        }
    }

    impl OptionStore for Fake {
        fn get(&self, key: &str) -> Result<String, ReadError> {
            if self.disabled() {
                return Err(ReadError::Disabled);
            }
            if self.hung {
                return Err(ReadError::TimedOut);
            }
            if self.unreadable == Some(key) {
                return Err(ReadError::Unreadable);
            }
            Ok(self.values.borrow()[key].clone())
        }

        fn set(&self, key: &str, value: &str) -> Result<(), String> {
            if self.disabled() {
                return Err(tr("err.settings_disabled"));
            }
            self.sets.set(self.sets.get() + 1);
            if self.fail_sets.contains(&self.sets.get()) {
                return Err(format!("set #{} failed", self.sets.get()));
            }
            if self.ignores != Some((key, value)) {
                self.values.borrow_mut().insert(key.into(), value.into());
            }
            Ok(())
        }
    }

    const OLD: [&str; 4] = ["old:1", "old-relay", "", "OLDKEY"];
    const NEW: [&str; 4] = ["new:1", "", "https://new.example.com", "NEWKEY"];

    fn target() -> Vec<(&'static str, &'static str)> {
        KEYS.into_iter().zip(NEW).collect()
    }

    #[test]
    fn switches_all_four_options() {
        let f = Fake::with(OLD);
        switch(&f, &target()).unwrap();
        assert_eq!(f.now(), NEW);
        assert_eq!(f.sets.get(), 4);
    }

    #[test]
    fn any_failed_write_restores_every_option() {
        for n in 1..=4 {
            let f = Fake {
                fail_sets: vec![n],
                ..Fake::with(OLD)
            };
            let e = switch(&f, &target()).unwrap_err();
            assert_eq!(
                e,
                trf("err.rolled_back", &[("err", &format!("set #{n} failed"))])
            );
            assert_eq!(f.now(), OLD, "第 {n} 次寫入失敗");
        }
    }

    #[test]
    fn a_silently_ignored_field_is_detected_and_restored() {
        for (key, new) in target() {
            let f = Fake {
                ignores: Some((key, new)),
                ..Fake::with(OLD)
            };
            let e = switch(&f, &target()).unwrap_err();
            assert!(e.contains(key), "{key}: {e}");
            assert_eq!(f.now(), OLD, "{key}");
        }
    }

    /// 讀回不符的訊息含有欄位值：畫面照舊顯示，外層再包上還原結果後，日誌仍不可出現任何值。
    #[test]
    fn field_values_in_errors_never_reach_the_log() {
        const OLD: [&str; 4] = ["before.test:1", "before-relay.test", "", "BeforeKey"];
        for (key, new) in KEYS.into_iter().zip([
            "after.test:1",
            "after-relay.test",
            "https://after.test",
            "AfterKey",
        ]) {
            let f = Fake {
                ignores: Some((key, new)),
                ..Fake::with(OLD)
            };
            let e = switch(&f, &[(key, new)]).unwrap_err();
            assert!(e.contains(new), "畫面訊息不變：{e}");
            let logged = logging::sanitize(&format!("profile.switch 失敗：{e}"));
            assert!(logged.contains(key), "{logged}");
            for value in ["before", "Before", "after", "After"] {
                assert!(!logged.contains(value), "{logged}");
            }
        }
    }

    #[test]
    fn unreadable_original_value_cancels_before_any_change() {
        for key in KEYS {
            let f = Fake {
                unreadable: Some(key),
                ..Fake::with(OLD)
            };
            assert_eq!(
                switch(&f, &target()).unwrap_err(),
                trf("err.snapshot_failed", &[("key", key)])
            );
            assert_eq!(f.sets.get(), 0);
        }
    }

    /// RustDesk 沒有回應：不做任何變更，並說明是逾時。
    #[test]
    fn a_hung_rustdesk_cancels_the_switch_with_an_explanation() {
        let f = Fake {
            hung: true,
            ..Fake::with(OLD)
        };
        let e = switch(&f, &target()).unwrap_err();
        assert_eq!(e, timed_out());
        assert!(e.contains(&tr("err.command_timeout")), "{e}");
        assert_eq!(f.sets.get(), 0);
    }

    /// 設定已停用：不做任何變更，並說明原因（不是籠統的「讀不到」）。
    #[test]
    fn disabled_settings_cancel_the_switch_with_an_explanation() {
        let f = Fake {
            disabled_after: Some(0),
            ..Fake::with(OLD)
        };
        assert_eq!(
            switch(&f, &target()).unwrap_err(),
            tr("err.settings_disabled")
        );
        assert_eq!(f.sets.get(), 0);
        assert_eq!(f.now(), OLD);
        // 切換途中才被停用：還原也做不到，必須如實回報
        let f = Fake {
            disabled_after: Some(2),
            ..Fake::with(OLD)
        };
        let reason = tr("err.settings_disabled");
        assert_eq!(
            switch(&f, &target()).unwrap_err(),
            with_rollback(&reason, Err(reason.clone()))
        );
    }

    #[test]
    fn disabled_notice_is_never_a_value() {
        use ReadError::{Disabled, Unreadable};
        assert_eq!(parse_reading(b"Settings are disabled!\n"), Err(Disabled));
        assert_eq!(parse_reading(b"Settings are disabled!\r\n"), Err(Disabled));
        assert_eq!(parse_reading(b"\n"), Ok(""));
        assert_eq!(parse_reading(b"h:1\n"), Ok("h:1"));
        assert_eq!(parse_reading(b""), Err(Unreadable));
        assert_eq!(parse_reading(b"noise\n\n"), Err(Unreadable));
        assert!(reports_disabled("x\r\nSettings are disabled!\r\n"));
        assert!(!reports_disabled(""));
        assert!(!reports_disabled("other\n"));
    }

    #[test]
    fn failed_rollback_is_reported_and_still_restores_the_rest() {
        // 第 2 次寫入失敗；還原時（第 3 次起）第一個選項也失敗
        let f = Fake {
            fail_sets: vec![2, 3],
            ..Fake::with(OLD)
        };
        let e = switch(&f, &target()).unwrap_err();
        assert_eq!(
            e,
            trf(
                "err.rollback_failed",
                &[("err", "set #2 failed"), ("detail", "set #3 failed")]
            )
        );
        assert_eq!(f.now(), ["new:1", "old-relay", "", "OLDKEY"]);
    }

    #[test]
    fn single_line_accepts_exactly_one_terminated_line() {
        assert_eq!(single_line(b"\n"), Some("")); // 合法的空值
        assert_eq!(single_line(b"\r\n"), Some(""));
        assert_eq!(single_line(b"h:21116\n"), Some("h:21116"));
        assert_eq!(single_line(b"h:21116\r\n"), Some("h:21116"));
        assert_eq!(single_line(b" a \n"), Some(" a "), "不可更動原值");
        for bad in [
            &b""[..],        // 零輸出
            b"h:21116",      // 沒有行尾：輸出被截斷
            b"noise\n\n",    // 雜訊 + 空值
            b"\nnoise\n",    // 空值 + 雜訊
            b"noise\nh:1\n", // 雜訊 + 有值
            b"a\rb\n",
            b"\xff\n",
        ] {
            assert_eq!(single_line(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn verify_treats_unreadable_as_failure() {
        assert!(verify(&[("key", "")], |_| Ok(String::new())).is_ok());
        assert!(verify(&[("key", "")], |_| Err(ReadError::Unreadable)).is_err());
        assert!(verify(&[("key", "a")], |_| Ok("b".into())).is_err());
    }
}
