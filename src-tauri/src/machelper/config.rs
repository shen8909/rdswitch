//! root 設定檔 `RustDesk2.toml` 的改寫與比對（純函式）。
//!
//! 改寫沿用 `tomledit`（保留其他內容與順序）。它是逐行處理的，遇到多行字串之類的內容可能認錯
//! 位置，而設定檔的部分內容可由一般使用者透過 RustDesk 影響。所以改寫前後都以完整的 TOML
//! 解析器讀過，確認「只有四個伺服器選項改變」才接受，否則拒絕。
//!
//! 只有 root 讀得到這個檔案：錯誤訊息一律不帶解析器的訊息，因為其中含有檔案內容。

use super::fault::{Code, Fault};
use super::server::Server;
use crate::tomledit::{self, Change};
use toml::{Table, Value};

/// 設定檔大小上限（實際約數 KB）。
pub const MAX_BYTES: u64 = 1024 * 1024;

fn invalid(why: &str) -> Fault {
    Fault::new(Code::ConfigInvalid, why)
}

fn parse(data: &[u8]) -> Result<(&str, Table), Fault> {
    let text = std::str::from_utf8(data).map_err(|_| invalid("config is not UTF-8"))?;
    let table = text
        .parse()
        .map_err(|_| invalid("config is not valid TOML"))?;
    Ok((text, table))
}

/// 產生切換到 `server` 之後的設定檔內容；`original` 為 None 代表檔案不存在。
pub fn rewrite(original: Option<&[u8]>, server: &Server) -> Result<Vec<u8>, Fault> {
    let (text, mut expected) = parse(original.unwrap_or_default())?;
    let options = expected
        .entry("options")
        .or_insert_with(|| Value::Table(Table::new()))
        .as_table_mut()
        .ok_or_else(|| invalid("options is not a table"))?;
    let mut changes = Vec::new();
    for (key, value) in server.options() {
        let value = (!value.is_empty()).then(|| value.to_string());
        match &value {
            Some(v) => options.insert(key.to_string(), Value::String(v.clone())),
            None => options.remove(key),
        };
        changes.push(Change { key, value });
    }

    let new = tomledit::set_options(text, &changes);
    let (_, actual) = parse(new.as_bytes())?;
    if actual != expected {
        return Err(invalid("config cannot be edited safely"));
    }
    Ok(new.into_bytes())
}

/// 設定檔目前是否指向 `server`。沒有該選項與空字串同義（都是官方預設）。
pub fn matches(data: Option<&[u8]>, server: &Server) -> Result<bool, Fault> {
    let (_, table) = parse(data.unwrap_or_default())?;
    let options = table.get("options").and_then(Value::as_table);
    Ok(server
        .options()
        .iter()
        .all(|(key, want)| match options.and_then(|o| o.get(*key)) {
            None => want.is_empty(),
            Some(v) => v.as_str() == Some(want),
        }))
}

#[cfg(test)]
mod tests {
    use super::super::server::Fields;
    use super::super::testkit::server;
    use super::*;

    const SAMPLE: &str = "rendezvous_server = '198.51.100.2:21116'\nserial = 0\n\n[options]\n\
custom-rendezvous-server = '192.0.2.10:21116'\nkey = 'abc'\naccess-mode = 'full'\n";

    fn full() -> Server {
        Server::try_from(Fields {
            server: "rs.example.com:21116".into(),
            relay: "rs.example.com:21117".into(),
            api: "https://api.example.com".into(),
            key: "bmV3".into(),
        })
        .unwrap()
    }

    /// 能讓逐行編輯認錯位置的內容：拒絕，而不是「看似成功但實際沒有切換」。
    #[test]
    fn content_that_fools_the_line_editor_is_rejected() {
        for (why, text) in [
            (
                "多行字串內有假的 [options]",
                "note = '''\n[options]\nkey = 'x'\n'''\n[options]\nkey = 'abc'\n",
            ),
            (
                "多行基本字串內有假的選項",
                "[options]\nnote = \"\"\"\nkey = 'x'\n\"\"\"\nkey = 'abc'\n",
            ),
            ("標頭後有註解", "[options] # 註解\nkey = 'abc'\n"),
            ("標頭內有空白", "[ options ]\nkey = 'abc'\n"),
            ("加引號的鍵", "[options]\n'key' = 'abc'\n"),
            ("行內表格", "options = { key = 'abc' }\n"),
            ("options 不是表格", "options = 'abc'\n"),
            ("options 是表格陣列", "[[options]]\nkey = 'abc'\n"),
        ] {
            assert_eq!(
                rewrite(Some(text.as_bytes()), &full())
                    .map(|v| String::from_utf8(v).unwrap())
                    .map_err(|e| e.code),
                Err(Code::ConfigInvalid),
                "{why}"
            );
        }
    }

    #[test]
    fn broken_files_are_rejected_without_leaking_content() {
        for data in [
            &b"[options\nsecret-token = 'abc'\n"[..],
            b"[options]\nsecret-token = 'abc\n",
            b"[options]\nsecret-token = 'a'\nsecret-token = 'b'\n",
            b"[options]\nsecret-token = '\xff'\n",
        ] {
            for e in [
                rewrite(Some(data), &full()).unwrap_err(),
                matches(Some(data), &full()).unwrap_err(),
            ] {
                assert_eq!(e.code, Code::ConfigInvalid);
                assert!(!e.detail.contains("secret"), "{}", e.detail);
            }
        }
    }

    #[test]
    fn only_server_options_change() {
        let new = rewrite(Some(SAMPLE.as_bytes()), &full()).unwrap();
        assert!(matches(Some(&new), &full()).unwrap());
        assert!(!matches(Some(SAMPLE.as_bytes()), &full()).unwrap());
        let text = String::from_utf8(new).unwrap();
        assert!(text.starts_with("rendezvous_server = '198.51.100.2:21116'\nserial = 0\n"));
        assert!(text.contains("access-mode = 'full'\n"));
    }

    #[test]
    fn default_clears_every_server_option() {
        let default = Server::official_default();
        let new = rewrite(Some(SAMPLE.as_bytes()), &default).unwrap();
        assert!(matches(Some(&new), &default).unwrap());
        let text = String::from_utf8(new).unwrap();
        assert!(!text.contains("custom-rendezvous-server") && !text.contains("key"));
    }

    #[test]
    fn missing_file_and_missing_section_are_created() {
        for original in [None, Some(&b""[..]), Some(b"serial = 0\n")] {
            let new = rewrite(original, &full()).unwrap();
            assert!(matches(Some(&new), &full()).unwrap());
        }
        assert!(matches(None, &Server::official_default()).unwrap());
        assert!(!matches(None, &full()).unwrap());
    }

    #[test]
    fn empty_value_equals_missing_but_other_types_do_not_match() {
        let default = Server::official_default();
        assert!(matches(Some(b"[options]\nkey = ''\n"), &default).unwrap());
        assert!(!matches(Some(b"[options]\nkey = 0\n"), &default).unwrap());
        assert!(!matches(Some(b"[options]\nkey = 'abc'\n"), &default).unwrap());
        // 任何一個欄位不同就不算相符
        let relay = "[options]\ncustom-rendezvous-server = 'h'\nrelay-server = 'other'\n";
        assert!(!matches(Some(relay.as_bytes()), &server("h")).unwrap());
    }
}
