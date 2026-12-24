//! 使用者設定。存在 app 資料目錄的 settings.json。

use crate::atomicfile::AtomicWriter;
use crate::i18n::path_error;
use crate::platform;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// "auto"（跟隨系統）或語言代碼（zh-TW / en / zh-CN / ja）
    pub language: String,
    /// macOS：使用伺服器切換服務，以 root 小工具切換（見 `passwordless`）。預設關閉。
    pub passwordless: bool,
    /// macOS：已經主動顯示過伺服器切換服務的安裝畫面，之後不再自動跳出。
    pub passwordless_offered: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            language: "auto".into(),
            passwordless: false,
            passwordless_offered: false,
        }
    }
}

fn path() -> PathBuf {
    platform::app_data_dir().join("settings.json")
}

/// 檔案不存在 = 預設值；讀取或解析失敗必須回報，不可靜默當成預設值
/// （否則下一次儲存會蓋掉原本的檔案）。
pub fn load() -> Result<Settings, String> {
    load_from(&path())
}

fn load_from(path: &Path) -> Result<Settings, String> {
    match fs::read_to_string(path) {
        Ok(s) => serde_json::from_str(&s).map_err(|e| {
            // 解析錯誤可能引用檔案內容：畫面照舊顯示，日誌只記行列
            let place = format!("第 {} 行第 {} 欄", e.line(), e.column());
            crate::logging::hide_message(
                path_error("err.settings_format", path, e),
                format!("settings.json 格式錯誤（{place}）"),
            )
        }),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(Settings::default()),
        Err(e) => Err(path_error("err.read_failed", path, e)),
    }
}

/// 只變更其中一部分，其餘維持原樣。現有檔案損毀或讀不到時拒絕寫入，保留原檔讓使用者處理
/// （與最愛清單的作法一致）。
pub fn update(change: impl FnOnce(&mut Settings)) -> Result<(), String> {
    update_at(&path(), change, &AtomicWriter::system())
}

fn update_at(
    path: &Path,
    change: impl FnOnce(&mut Settings),
    writer: &AtomicWriter,
) -> Result<(), String> {
    let mut settings = load_from(path)?;
    change(&mut settings);
    let text = serde_json::to_string_pretty(&settings).map_err(|e| e.to_string())?;
    writer.write(path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn corrupt_file_is_reported_and_never_overwritten() {
        let dir = std::env::temp_dir().join(format!("rds-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("settings.json");
        let writer = AtomicWriter {
            strict: false,
            nonce: &crate::backup::os_random_u64,
        };
        let ja = Settings {
            language: "ja".into(),
            ..Settings::default()
        };
        let set_language =
            |lang: &'static str| update_at(&path, |s| s.language = lang.into(), &writer);
        // 不存在：預設值，可以建立；合法的檔案可以更新
        assert_eq!(load_from(&path).unwrap(), Settings::default());
        set_language("ja").unwrap();
        assert_eq!(load_from(&path).unwrap(), ja);
        set_language("auto").unwrap();
        assert_eq!(load_from(&path).unwrap(), Settings::default());
        // 解析錯誤引用的檔案內容不可寫進日誌
        fs::write(&path, r#"{"language": 98761234}"#).unwrap();
        let e = load_from(&path).unwrap_err();
        assert!(e.contains("98761234"), "{e}");
        assert!(!crate::logging::sanitize(&e).contains("98761234"));
        // 損毀（被截斷、空檔、型別不符、不是 UTF-8）：回報錯誤，原檔一個位元組都不變
        for bad in [
            &b"{\"language\": \"ja"[..],
            b"",
            b"{\"language\": 1}",
            b"\xff\xfe",
        ] {
            fs::write(&path, bad).unwrap();
            assert!(load_from(&path).is_err(), "{bad:?}");
            assert!(set_language("ja").is_err(), "{bad:?}");
            assert_eq!(fs::read(&path).unwrap(), bad);
        }
        let _ = fs::remove_dir_all(&dir);
    }

    /// 伺服器切換服務預設關閉，也還沒顯示過安裝畫面；舊版的設定檔沒有這兩項，視為相同。
    #[test]
    fn passwordless_is_off_unless_turned_on_and_survives_other_changes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let writer = AtomicWriter {
            strict: false,
            nonce: &crate::backup::os_random_u64,
        };
        fs::write(&path, r#"{"language": "ja"}"#).unwrap();
        for old in [Settings::default(), load_from(&path).unwrap()] {
            assert!(!old.passwordless && !old.passwordless_offered);
        }
        update_at(&path, |s| s.passwordless = true, &writer).unwrap();
        update_at(&path, |s| s.passwordless_offered = true, &writer).unwrap();
        update_at(&path, |s| s.language = "en".into(), &writer).unwrap();
        let want = Settings {
            language: "en".into(),
            passwordless: true,
            passwordless_offered: true,
        };
        assert_eq!(load_from(&path).unwrap(), want);
    }
}
