//! 日誌紀錄的格式（JSON Lines）與內容清理。純函式。

use super::hidden;
use regex::{Captures, Regex};
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use std::time::SystemTime;

/// 單一訊息與目標的字元上限，避免一筆紀錄撐爆日誌檔。
const MAX_MESSAGE_CHARS: usize = 2_000;
const MAX_STACK_CHARS: usize = 8_000;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "UPPERCASE")]
pub enum Level {
    #[serde(alias = "debug")]
    Debug,
    #[serde(alias = "info")]
    Info,
    #[serde(alias = "warn")]
    Warn,
    #[serde(alias = "error")]
    Error,
}

/// 操作紀錄的結果。
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Outcome {
    /// 已開始但結果可能無法回報（例如安裝更新時行程會被安裝程式結束）。
    Started,
    Success,
    Failure,
    /// 事後無法判定成敗。
    Unknown,
}

/// 控制字元、行分隔字元與雙向文字控制碼：會偽造新行或讓檢視畫面誤導人。
fn is_unsafe_char(c: char) -> bool {
    c.is_control()
        || matches!(c, '\u{2028}' | '\u{2029}' | '\u{200e}' | '\u{200f}')
        || ('\u{202a}'..='\u{202e}').contains(&c)
        || ('\u{2066}'..='\u{2069}').contains(&c)
}

/// 把不安全的字元換成空白。
fn neutralize(s: &str) -> String {
    s.chars()
        .map(|c| if is_unsafe_char(c) { ' ' } else { c })
        .collect()
}

fn pattern(re: &str) -> Regex {
    Regex::new(re).expect("內建的正規表示式必須正確（有測試涵蓋）")
}

/// 遮蔽可能的機密：`key=…` 之類的指派、網址中的帳密與查詢字串、長的 base64 字串
/// （RustDesk 公鑰、token、簽章）。寧可多遮，不可漏記機密。
fn redact(s: &str) -> String {
    static BEARER: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?i)(\bbearer\s+|--password\s+)[A-Za-z0-9._~+/=!@#$%^&*-]+"));
    // 名稱可以有前綴（permanent_password、api-key），也涵蓋 JSON 的 "key":"…"
    static ASSIGN: LazyLock<Regex> = LazyLock::new(|| {
        pattern(
            r#"(?i)\b([\w-]*(?:key|password|passwd|token|secret|authorization))(["']?\s*[=:]\s*["']?)[^\s"']+"#,
        )
    });
    static USERINFO: LazyLock<Regex> = LazyLock::new(|| pattern(r"(?i)(https?://)[^/\s@]+@"));
    static QUERY: LazyLock<Regex> =
        LazyLock::new(|| pattern(r"(?i)(https?://[^\s?#]+)[?#][^\s)]*"));
    static LONG: LazyLock<Regex> = LazyLock::new(|| pattern(r"[A-Za-z0-9+/_-]{32,}={0,2}"));

    let s = BEARER.replace_all(s, "${1}[redacted]");
    let s = ASSIGN.replace_all(&s, "${1}${2}[redacted]");
    let s = USERINFO.replace_all(&s, "${1}[redacted]@");
    let s = QUERY.replace_all(&s, "${1}?[redacted]");
    LONG.replace_all(&s, |c: &Captures| {
        let t = &c[0];
        // 長路徑也落在這個字元集；只遮看起來像 base64 的內容
        let looks_random = t.ends_with('=')
            || (t.bytes().any(|b| b.is_ascii_digit())
                && t.bytes().any(|b| b.is_ascii_uppercase())
                && t.bytes().any(|b| b.is_ascii_lowercase()));
        if looks_random {
            "[redacted]".to_string()
        } else {
            t.to_string()
        }
    })
    .into_owned()
}

/// 超過上限就截斷（以字元計，不切壞 UTF-8）。
fn truncate(mut s: String, max_chars: usize) -> String {
    if let Some((i, _)) = s.char_indices().nth(max_chars) {
        s.truncate(i);
        s.push('…');
    }
    s
}

/// 寫入日誌前的清理：換掉登記過的內容、中和控制字元、遮蔽機密、限制長度。
pub fn sanitize(s: &str) -> String {
    truncate(redact(&neutralize(&hidden::apply(s))), MAX_MESSAGE_CHARS)
}

/// UTC、RFC 3339（結尾為 Z）。時間超出可表示範圍時退回 epoch。
pub fn utc_text(t: SystemTime) -> String {
    jiff::Timestamp::try_from(t)
        .unwrap_or(jiff::Timestamp::UNIX_EPOCH)
        .to_string()
}

#[derive(Serialize)]
struct AppRecord<'a> {
    time: String,
    level: Level,
    module: &'a str,
    correlation_id: &'a str,
    message: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    stack: Option<String>,
}

/// 操作紀錄中的「誰」。名稱由作業系統提供並已驗證格式。
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Actor {
    /// 執行本程式的作業系統帳號。
    pub account: String,
    /// 登入這個工作階段的帳號，可能與 `account` 不同（UAC 輸入了另一個管理員）；
    /// 沒有這種區別的平台為 `None`，不輸出這個欄位。
    pub session_account: Option<String>,
}

#[derive(Serialize)]
struct AuditRecord<'a> {
    time: String,
    log_type: &'static str,
    level: Level,
    module: &'static str,
    correlation_id: &'a str,
    account: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_account: Option<String>,
    message: String,
    action: &'a str,
    target: String,
    result: Outcome,
}

/// 應用程式／錯誤日誌的一行（不含換行）。
pub fn app_line(
    time: SystemTime,
    level: Level,
    module: &str,
    correlation_id: &str,
    message: &str,
    stack: Option<&str>,
) -> serde_json::Result<String> {
    serde_json::to_string(&AppRecord {
        time: utc_text(time),
        level,
        module,
        correlation_id,
        message: sanitize(message),
        // 呼叫堆疊只含符號與原始碼位置，不套用機密遮蔽（會把符號遮掉），但仍須中和換行
        stack: stack.map(|s| truncate(neutralize(s), MAX_STACK_CHARS)),
    })
}

/// 操作紀錄的一行（不含換行）。
pub fn audit_line(
    time: SystemTime,
    correlation_id: &str,
    actor: &Actor,
    action: &str,
    target: &str,
    result: Outcome,
) -> serde_json::Result<String> {
    let target = sanitize(target);
    serde_json::to_string(&AuditRecord {
        time: utc_text(time),
        log_type: "audit",
        level: Level::Info,
        module: "audit",
        correlation_id,
        // 帳號由作業系統提供並已驗證格式，只需中和控制字元
        account: neutralize(&actor.account),
        session_account: actor.session_account.as_deref().map(neutralize),
        message: format!("{action} {target}"),
        action,
        target,
        result,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn control_and_line_characters_are_neutralized() {
        let dirty = "a\r\nb\tc\0d\u{1b}[31me\u{2028}f\u{202e}g\u{85}h";
        let clean = sanitize(dirty);
        assert!(!clean.chars().any(is_unsafe_char), "{clean:?}");
        assert_eq!(clean, "a  b c d [31me f g h");
    }

    #[test]
    fn a_record_is_one_json_line_with_utc_time() {
        let t = UNIX_EPOCH + Duration::from_secs(86_400);
        let line = app_line(
            t,
            Level::Error,
            "updater",
            "abc",
            "第一行\n{\"level\":\"INFO\"}",
            Some("frame 1\nframe 2"),
        )
        .unwrap();
        assert!(!line.contains('\n'));
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["time"], "1970-01-02T00:00:00Z");
        assert_eq!(v["level"], "ERROR");
        assert_eq!(v["module"], "updater");
        assert_eq!(v["correlation_id"], "abc");
        assert_eq!(v["message"], "第一行 {\"level\":\"INFO\"}");
        assert_eq!(v["stack"], "frame 1 frame 2");
    }

    #[test]
    fn audit_line_carries_action_target_and_result() {
        let line = |session_account: Option<&str>| {
            let actor = Actor {
                account: "PC\\admin".into(),
                session_account: session_account.map(Into::into),
            };
            let line = audit_line(
                UNIX_EPOCH,
                "c1",
                &actor,
                "profile.delete",
                "lab\nx",
                Outcome::Failure,
            );
            serde_json::from_str::<serde_json::Value>(&line.unwrap()).unwrap()
        };
        let v = line(Some("PC\\alice\n"));
        assert_eq!(v["log_type"], "audit");
        assert_eq!(v["account"], "PC\\admin");
        assert_eq!(v["session_account"], "PC\\alice ");
        assert_eq!(v["action"], "profile.delete");
        assert_eq!(v["target"], "lab x");
        assert_eq!(v["result"], "failure");
        // 沒有這種區別的平台不輸出欄位，而不是輸出 null
        assert!(!line(None)
            .as_object()
            .unwrap()
            .contains_key("session_account"));
    }

    #[test]
    fn keys_tokens_and_url_secrets_are_redacted() {
        // RustDesk 公鑰長度的 base64（測試用假值）
        let key = "AbCd1234EfGh5678IjKl9012MnOp3456QrSt7890Uv0=";
        for text in [
            format!("rustdesk --option key {key} failed"),
            format!("key={key}"),
            "password: hunter2".to_string(),
            "GET https://user:pw123@example.com/x".to_string(),
            "https://example.com/latest.json?token=abc123&sig=zzz".to_string(),
        ] {
            let out = sanitize(&text);
            for secret in [key, "hunter2", "pw123", "abc123", "zzz"] {
                assert!(!out.contains(secret), "{text} -> {out}");
            }
        }
    }

    #[test]
    fn prefixed_names_bearer_and_json_forms_are_redacted() {
        for text in [
            "permanent_password=Ab1",
            "--option permanent_password: Ab1",
            "api-key=Ab1",
            r#"{"key":"Ab1"}"#,
            "Authorization: Bearer Ab1.cd2",
            "got bearer Ab1",
            "rustdesk --password Ab1",
        ] {
            let out = sanitize(text);
            assert!(!out.contains("Ab1"), "{text} -> {out}");
        }
    }

    #[test]
    fn ordinary_text_and_paths_are_kept() {
        for text in [
            r"無法寫入 C:\Users\someone\AppData\Roaming\rdswitch\profiles.json",
            "/home/someone/projects/abcdefghijklmnopqrstuvwxyz/profiles",
            "server rs.example.com:21116",
        ] {
            assert_eq!(sanitize(text), text);
        }
    }

    #[test]
    fn long_messages_are_truncated_on_char_boundaries() {
        let out = sanitize(&"中".repeat(MAX_MESSAGE_CHARS + 10));
        assert_eq!(out.chars().count(), MAX_MESSAGE_CHARS + 1);
        assert!(out.ends_with('…'));
    }
}
