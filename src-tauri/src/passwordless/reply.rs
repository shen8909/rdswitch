//! 解讀小工具的輸出（每次執行一行 JSON，格式見 `machelper::report`）。
//!
//! 看不懂的內容一律當成「不知道結果」，不可猜測成功或失敗。

use crate::machelper::fault::Code;
use crate::machelper::report::PROTOCOL;
use serde::Deserialize;

/// 輸出的欄位。未知的欄位略過，讓較新的小工具可以增加說明。
#[derive(Deserialize)]
struct Line {
    protocol: u32,
    ok: bool,
    list: Option<String>,
    warning: Option<String>,
    code: Option<String>,
    config: Option<String>,
    services: Option<String>,
}

/// 失敗之後 RustDesk 服務的狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Services {
    /// 從未停止，也就沒有改變任何東西。
    Untouched,
    Running,
    /// 無法確認是否在執行。
    Unconfirmed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    /// 不認得的代碼（較新的小工具）為 `None`。
    pub code: Option<Code>,
    /// 代碼原文，只含小寫字母與底線，可以放進訊息。
    pub text: String,
    /// 設定是否確定與執行之前相同。
    pub config_original: bool,
    pub services: Services,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    Done {
        /// 安裝時重設了原有的核准清單。
        list_reset: bool,
        /// 不影響結果的問題（代碼）。
        warning: Option<String>,
    },
    Failed(Problem),
    /// 沒有輸出、格式不符，或小工具的版本與本程式不相容。
    Unreadable,
}

/// 只留下代碼該有的字元，避免把任意內容帶進訊息與日誌。
fn code_text(raw: &str) -> String {
    let ok = !raw.is_empty()
        && raw.len() <= 40
        && raw.bytes().all(|b| b.is_ascii_lowercase() || b == b'_');
    if ok { raw } else { "unknown" }.to_string()
}

pub fn parse(line: &str) -> Reply {
    let Ok(l) = serde_json::from_str::<Line>(line.trim()) else {
        return Reply::Unreadable;
    };
    if l.protocol != PROTOCOL {
        return Reply::Unreadable;
    }
    if l.ok {
        return Reply::Done {
            list_reset: l.list.as_deref() == Some("reset"),
            warning: l.warning.as_deref().map(code_text),
        };
    }
    let text = code_text(l.code.as_deref().unwrap_or_default());
    Reply::Failed(Problem {
        code: Code::parse(&text),
        text,
        config_original: l.config.as_deref() == Some("original"),
        services: match l.services.as_deref() {
            Some("untouched") => Services::Untouched,
            Some("running") => Services::Running,
            _ => Services::Unconfirmed,
        },
    })
}

/// 多項操作的輸出。AppleScript 會把換行改成 CR，所以兩種都接受。
pub fn parse_all(output: &str) -> Vec<Reply> {
    output
        .split(['\n', '\r'])
        .filter(|l| !l.trim().is_empty())
        .map(parse)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machelper::admin::ListOutcome;
    use crate::machelper::fault::Fault;
    use crate::machelper::report::{Report, Success};
    use crate::machelper::switch::{ConfigState, Failure, ServiceState};

    fn done(list: Option<ListOutcome>, warning: Option<Fault>) -> Reply {
        let success = Success {
            list,
            warning,
            ..Success::default()
        };
        parse(&Report(Ok(success)).to_json())
    }

    /// 以小工具真正的輸出測試，兩邊的格式不會各走各的。
    #[test]
    fn understands_what_the_helper_writes() {
        let plain = Reply::Done {
            list_reset: false,
            warning: None,
        };
        assert_eq!(done(None, None), plain);
        assert_eq!(done(Some(ListOutcome::Kept), None), plain);
        assert_eq!(done(Some(ListOutcome::Created), None), plain);
        assert_eq!(
            done(
                Some(ListOutcome::Reset),
                Some(Fault::new(Code::BackupFailed, "x"))
            ),
            Reply::Done {
                list_reset: true,
                warning: Some("backup_failed".into()),
            }
        );
        for (services, want) in [
            (ServiceState::Untouched, Services::Untouched),
            (ServiceState::Running, Services::Running),
            (ServiceState::Unconfirmed, Services::Unconfirmed),
        ] {
            for (config, original) in [(ConfigState::Original, true), (ConfigState::Unknown, false)]
            {
                let failure = Failure {
                    fault: Fault::new(Code::StartFailed, "detail"),
                    config,
                    services,
                };
                assert_eq!(
                    parse(&Report(Err(failure)).to_json()),
                    Reply::Failed(Problem {
                        code: Some(Code::StartFailed),
                        text: "start_failed".into(),
                        config_original: original,
                        services: want,
                    })
                );
            }
        }
    }

    #[test]
    fn unknown_output_is_never_taken_as_a_result() {
        for bad in [
            "",
            "ok",
            "[]",
            r#"{"ok":true}"#,
            r#"{"protocol":2,"ok":true}"#,
            r#"{"protocol":1}"#,
            r#"{"protocol":1,"ok":"true"}"#,
            r#"{"ok":false,"code":"internal"}"#,
            r#"{"protocol":1,"ok":true} {"protocol":1,"ok":true}"#,
        ] {
            assert_eq!(parse(bad), Reply::Unreadable, "{bad}");
        }
    }

    /// 缺少狀態時往壞的方向想；不認得的代碼不可把任意文字帶出去。
    #[test]
    fn missing_details_are_treated_as_unconfirmed() {
        let failed = |code: &str| match parse(&format!(
            r#"{{"protocol":1,"ok":false,"code":{code},"future":1}}"#
        )) {
            Reply::Failed(p) => p,
            other => panic!("{other:?}"),
        };
        let p = failed(r#""new_code""#);
        assert_eq!((p.code, p.text.as_str()), (None, "new_code"));
        assert_eq!(
            (p.config_original, p.services),
            (false, Services::Unconfirmed)
        );
        for odd in [
            "null",
            r#""a b\n""#,
            r#""<b>""#,
            &format!("{:?}", "x".repeat(41)),
        ] {
            assert_eq!(failed(odd).text, "unknown", "{odd}");
        }
    }

    #[test]
    fn several_lines_with_either_line_ending() {
        let ok = r#"{"protocol":1,"ok":true}"#;
        for output in [
            format!("{ok}\n{ok}\n"),
            format!("{ok}\r{ok}\n"),
            format!("{ok}\r\n\r\n{ok}"),
        ] {
            assert_eq!(parse_all(&output).len(), 2, "{output:?}");
        }
        assert_eq!(parse_all("\n"), []);
    }
}
