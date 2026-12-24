//! 給呼叫端的結果（stdout 的單行 JSON）與稽核紀錄（同樣是單行 JSON）。
//!
//! 結果只有穩定的代碼，不含技術細節：呼叫者沒有 root 權限，細節只進稽核紀錄。

use super::admin::ListOutcome;
use super::fault::Fault;
use super::request::{Command, Uid};
use super::server::ServerId;
use super::switch::{ConfigState, Failure, ServiceState};
use serde::Serialize;

/// 輸出格式的版本；介面以它判斷已安裝的小工具是否需要升級。
pub const PROTOCOL: u32 = 1;

/// 成功時的附加資訊。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Success {
    /// 操作的伺服器 ID。
    pub id: Option<String>,
    pub list: Option<ListOutcome>,
    /// 不影響結果的問題。
    pub warning: Option<Fault>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report(pub Result<Success, Failure>);

#[derive(Serialize)]
struct Output<'a> {
    protocol: u32,
    ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    list: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    services: Option<&'static str>,
}

fn list_name(l: ListOutcome) -> &'static str {
    match l {
        ListOutcome::Kept => "kept",
        ListOutcome::Created => "created",
        ListOutcome::Reset => "reset",
    }
}

fn config_name(c: ConfigState) -> &'static str {
    match c {
        ConfigState::Original => "original",
        ConfigState::Unknown => "unknown",
    }
}

fn services_name(s: ServiceState) -> &'static str {
    match s {
        ServiceState::Untouched => "untouched",
        ServiceState::Running => "running",
        ServiceState::Unconfirmed => "unconfirmed",
    }
}

/// 序列化固定結構不會失敗；萬一失敗也要有可解析的輸出，不可 panic。
fn to_line(value: &impl Serialize) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| r#"{"ok":false,"code":"internal"}"#.into())
}

impl Report {
    pub fn is_ok(&self) -> bool {
        self.0.is_ok()
    }

    pub fn to_json(&self) -> String {
        let empty = Output {
            protocol: PROTOCOL,
            ok: self.is_ok(),
            id: None,
            list: None,
            warning: None,
            code: None,
            config: None,
            services: None,
        };
        to_line(&match &self.0 {
            Ok(s) => Output {
                id: s.id.as_deref(),
                list: s.list.map(list_name),
                warning: s.warning.as_ref().map(|w| w.code.as_str()),
                ..empty
            },
            Err(f) => Output {
                code: Some(f.fault.code.as_str()),
                config: Some(config_name(f.config)),
                services: Some(services_name(f.services)),
                ..empty
            },
        })
    }
}

/// 一次執行的稽核資訊；開始與結束的紀錄以 `correlation_id` 對應。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AuditContext {
    pub correlation_id: String,
    /// 參數不合法時為 None。
    pub action: Option<Command>,
    /// 呼叫者；以管理員授權執行時可能沒有。
    pub uid: Option<Uid>,
    /// 操作的伺服器。
    pub target: Option<ServerId>,
}

/// 稽核紀錄。控制字元由 JSON 跳脫，無法偽造多行紀錄。
#[derive(Serialize)]
struct AuditLine<'a> {
    time: &'a str,
    log_type: &'static str,
    app: &'static str,
    correlation_id: &'a str,
    phase: &'static str,
    action: Option<&'static str>,
    uid: Option<u32>,
    /// 安裝時獲准切換而不詢問密碼的使用者（不一定是執行安裝的人）。
    #[serde(skip_serializing_if = "Option::is_none")]
    granted_uid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<&'static str>,
    /// 安裝時核准清單的處理方式；`reset` 代表原有的核准全部作廢。
    #[serde(skip_serializing_if = "Option::is_none")]
    list: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    config: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    services: Option<&'static str>,
}

impl AuditContext {
    fn line<'a>(&'a self, time: &'a str, phase: &'static str) -> AuditLine<'a> {
        AuditLine {
            time,
            log_type: "audit",
            app: "rdswitch-helper",
            correlation_id: &self.correlation_id,
            phase,
            action: self.action.map(Command::name),
            uid: self.uid.map(Uid::get),
            granted_uid: match self.action {
                Some(Command::Install(uid)) => Some(uid.get()),
                _ => None,
            },
            target: self.target.map(|id| id.to_string()),
            result: None,
            list: None,
            code: None,
            detail: None,
            config: None,
            services: None,
        }
    }

    /// 即將改變系統時的紀錄：即使之後斷電，也查得到誰做了什麼。
    pub fn start(&self, time: &str) -> String {
        to_line(&self.line(time, "start"))
    }

    pub fn finish(&self, time: &str, report: &Report) -> String {
        let base = self.line(time, "finish");
        to_line(&match &report.0 {
            Ok(s) => AuditLine {
                result: Some("success"),
                list: s.list.map(list_name),
                code: s.warning.as_ref().map(|w| w.code.as_str()),
                detail: s.warning.as_ref().map(|w| w.detail.as_str()),
                ..base
            },
            Err(f) => AuditLine {
                result: Some("failure"),
                code: Some(f.fault.code.as_str()),
                detail: Some(&f.fault.detail),
                config: Some(config_name(f.config)),
                services: Some(services_name(f.services)),
                ..base
            },
        })
    }
}

#[cfg(test)]
mod tests {
    use super::super::fault::Code;
    use super::super::testkit::uid;
    use super::*;

    fn failed(detail: &str) -> Report {
        Report(Err(Failure {
            fault: Fault::new(Code::VerifyFailed, detail),
            config: ConfigState::Unknown,
            services: ServiceState::Running,
        }))
    }

    #[test]
    fn caller_sees_the_code_but_not_the_detail() {
        assert_eq!(
            failed("internal path /private/var/root").to_json(),
            r#"{"protocol":1,"ok":false,"code":"verify_failed","config":"unknown","services":"running"}"#
        );
    }

    #[test]
    fn success_output() {
        let report = Report(Ok(Success {
            list: Some(ListOutcome::Reset),
            ..Success::default()
        }));
        assert_eq!(
            report.to_json(),
            r#"{"protocol":1,"ok":true,"list":"reset"}"#
        );
    }

    #[test]
    fn audit_lines_cannot_be_forged_with_newlines() {
        let context = AuditContext {
            correlation_id: "1".into(),
            action: Some(Command::Switch),
            uid: Some(uid()),
            target: None,
        };
        let line = context.finish("t", &failed("a\nb\0{\"log_type\":\"audit\"}"));
        assert!(!line.chars().any(char::is_control), "{line}");
        let v: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(v["action"], "switch");
        assert_eq!(v["uid"], 501);
        assert_eq!(v["result"], "failure");
    }
}
