//! 不可原樣寫進日誌的內容。
//!
//! 有些錯誤訊息要讓使用者看到欄位值（例如讀回的伺服器位址、解析錯誤引用的檔案內容），
//! 但同一段字串之後會經由 `audited` 等路徑寫進日誌。產生訊息的地方在這裡登記日誌版本，
//! 清理紀錄時換掉；這樣錯誤型別與畫面訊息都不用改，訊息被外層再包一次也仍然有效。

use regex::{Captures, Regex};
use std::collections::VecDeque;
use std::sync::{LazyLock, Mutex, MutexGuard};

/// 各清單保留的上限（最舊的先丟）。訊息在產生後立即寫入日誌，不需要保留很多。
const CAPACITY: usize = 64;
/// 太短的值不登記：會把日誌裡一般的字也遮掉。
const MIN_SECRET_LEN: usize = 4;

#[derive(Default)]
struct Hidden {
    /// (畫面訊息, 日誌訊息)
    messages: VecDeque<(String, String)>,
    secrets: VecDeque<String>,
}

static HIDDEN: LazyLock<Mutex<Hidden>> = LazyLock::new(Mutex::default);

fn lock() -> MutexGuard<'static, Hidden> {
    HIDDEN.lock().unwrap_or_else(|e| e.into_inner())
}

fn remember<T: PartialEq>(list: &mut VecDeque<T>, item: T) {
    if !list.contains(&item) {
        if list.len() == CAPACITY {
            list.pop_front();
        }
        list.push_back(item);
    }
}

/// 登記 `shown` 寫進日誌時要改成 `logged`；回傳 `shown` 供畫面使用。
pub fn message(shown: String, logged: String) -> String {
    remember(&mut lock().messages, (shown.clone(), logged));
    shown
}

/// 登記一個機密值（例如 profile 的公鑰）；之後日誌裡的完整詞彙等於它就遮掉。
pub fn secret(value: &str) {
    if value.len() >= MIN_SECRET_LEN {
        remember(&mut lock().secrets, value.to_string());
    }
}

pub fn apply(s: &str) -> String {
    static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"[A-Za-z0-9+/=_-]+").expect("內建的正規表示式必須正確（有測試涵蓋）")
    });
    let hidden = lock();
    let mut out = s.to_string();
    for (shown, logged) in &hidden.messages {
        out = out.replace(shown.as_str(), logged);
    }
    TOKEN
        .replace_all(&out, |c: &Captures| {
            if hidden.secrets.iter().any(|v| v == &c[0]) {
                "[redacted]".to_string()
            } else {
                c[0].to_string()
            }
        })
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registered_messages_are_replaced_even_when_wrapped() {
        let shown = message("讀回值是 hidden.example.com".into(), "讀回值不符".into());
        assert_eq!(shown, "讀回值是 hidden.example.com");
        assert_eq!(
            apply(&format!("外層：{shown}（完）")),
            "外層：讀回值不符（完）"
        );
    }

    #[test]
    fn short_keys_are_hidden_as_whole_words_only() {
        secret("Zq7x");
        secret("ab");
        assert_eq!(
            apply("failed 'Zq7x' Zq7xyz ab"),
            "failed '[redacted]' Zq7xyz ab"
        );
    }
}
