//! 日誌設定：由日誌資料夾裡的 `logging.json` 取得，缺少的欄位用預設值。
//!
//! 設定檔刻意與日誌放在同一個資料夾（Windows 與以 root 執行時只有管理員可寫），
//! 一般使用者無法藉由改設定讓提權行程刪掉操作紀錄。所有值都會限制在合理範圍內，
//! 保留期限與總量上限只能調整、不能移除。

use super::record::Level;
use serde::Deserialize;
use std::time::Duration;

pub const FILE_NAME: &str = "logging.json";

const MIB: u64 = 1024 * 1024;
const DAY_SECS: u64 = 24 * 60 * 60;

/// 一組日誌檔的輪替與保留規則。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Policy {
    pub max_file_bytes: u64,
    /// 含目前使用中的檔案。
    pub max_total_bytes: u64,
    pub retention: Duration,
    pub compress: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LogConfig {
    pub level: Level,
    pub app: Policy,
    pub audit: Policy,
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Raw {
    level: Level,
    max_file_mb: u64,
    compress: bool,
    app_retention_days: u64,
    app_total_mb: u64,
    audit_retention_days: u64,
    audit_total_mb: u64,
}

impl Default for Raw {
    fn default() -> Self {
        Raw {
            level: Level::Info,
            max_file_mb: 10,
            compress: true,
            app_retention_days: 30,
            app_total_mb: 200,
            audit_retention_days: 180,
            audit_total_mb: 300,
        }
    }
}

impl Raw {
    fn into_config(self) -> LogConfig {
        let file_mb = self.max_file_mb.clamp(1, 100);
        let policy = |days: u64, total_mb: u64, max_total_mb: u64| Policy {
            max_file_bytes: file_mb * MIB,
            // 總量至少容得下使用中與一個輪替檔
            max_total_bytes: total_mb.clamp(file_mb * 2, max_total_mb.max(file_mb * 2)) * MIB,
            retention: Duration::from_secs(days * DAY_SECS),
            compress: self.compress,
        };
        LogConfig {
            level: self.level,
            app: policy(
                self.app_retention_days.clamp(1, 365),
                self.app_total_mb,
                500,
            ),
            audit: policy(
                self.audit_retention_days.clamp(30, 3650),
                self.audit_total_mb,
                2000,
            ),
        }
    }
}

impl Default for LogConfig {
    fn default() -> Self {
        Raw::default().into_config()
    }
}

/// `raw` 為設定檔內容（沒有檔案則為 None）。格式錯誤時回傳預設值與錯誤說明。
pub fn parse(raw: Option<&[u8]>) -> (LogConfig, Option<String>) {
    match raw.map(serde_json::from_slice::<Raw>) {
        None => (LogConfig::default(), None),
        Some(Ok(r)) => (r.into_config(), None),
        Some(Err(e)) => (LogConfig::default(), Some(e.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_match_the_retention_rules() {
        let (c, warn) = parse(None);
        assert_eq!(warn, None);
        assert_eq!(c.level, Level::Info);
        assert_eq!(c.app.max_file_bytes, 10 * MIB);
        assert_eq!(c.app.retention.as_secs(), 30 * DAY_SECS);
        assert_eq!(c.audit.retention.as_secs(), 180 * DAY_SECS);
        assert!(c.app.max_total_bytes + c.audit.max_total_bytes <= 500 * MIB);
    }

    #[test]
    fn values_come_from_the_file_and_are_clamped() {
        let (c, warn) = parse(Some(
            br#"{"level":"debug","max_file_mb":0,"compress":false,
                 "app_retention_days":0,"app_total_mb":999999,
                 "audit_retention_days":1,"audit_total_mb":0}"#,
        ));
        assert_eq!(warn, None);
        assert_eq!(c.level, Level::Debug);
        assert_eq!(c.app.max_file_bytes, MIB);
        assert!(!c.app.compress);
        assert_eq!(c.app.retention.as_secs(), DAY_SECS);
        assert_eq!(c.app.max_total_bytes, 500 * MIB);
        assert_eq!(c.audit.retention.as_secs(), 30 * DAY_SECS);
        assert_eq!(c.audit.max_total_bytes, 2 * MIB);
    }

    #[test]
    fn invalid_file_falls_back_to_defaults_with_a_warning() {
        for bad in [&b"not json"[..], br#"{"retention":1}"#] {
            let (c, warn) = parse(Some(bad));
            assert_eq!(c, LogConfig::default());
            assert!(warn.is_some());
        }
    }
}
