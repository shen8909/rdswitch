//! 一組伺服器設定與它的 ID。
//!
//! `Server` 只能經由驗證建立，拿到它就代表欄位都通過 `validate` 的白名單；反序列化也走同一條路，
//! 所以核准清單與 stdin 的內容不可能繞過檢查。

use crate::validate;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fmt;

/// 未驗證的欄位（JSON 格式）。欄位缺少或多出未知欄位都視為錯誤。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Fields {
    pub server: String,
    pub relay: String,
    pub api: String,
    pub key: String,
}

/// 已驗證的伺服器設定。欄位留空代表使用 RustDesk 官方預設。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "Fields", into = "Fields")]
pub struct Server(Fields);

impl TryFrom<Fields> for Server {
    /// 不合格的欄位名稱（不含內容）。
    type Error = &'static str;

    fn try_from(f: Fields) -> Result<Self, Self::Error> {
        validate::host_port(&f.server).map_err(|_| "invalid server")?;
        validate::host_port(&f.relay).map_err(|_| "invalid relay")?;
        validate::api_url(&f.api).map_err(|_| "invalid api")?;
        validate::key(&f.key).map_err(|_| "invalid key")?;
        Ok(Self(f))
    }
}

impl From<Server> for Fields {
    fn from(s: Server) -> Self {
        s.0
    }
}

/// ID 雜湊的用途標記與版本；欄位或編碼方式改變時要換版本。
const ID_DOMAIN: &[u8] = b"rdswitch-approved-server-v1\0";

impl Server {
    /// RustDesk 官方預設（介面上的 Default）：所有欄位留空。
    pub fn official_default() -> Self {
        Self(Fields {
            server: String::new(),
            relay: String::new(),
            api: String::new(),
            key: String::new(),
        })
    }

    /// RustDesk 設定檔 `[options]` 內的名稱與值。順序是 ID 的一部分，不可變動。
    pub fn options(&self) -> [(&'static str, &str); 4] {
        [
            ("custom-rendezvous-server", &self.0.server),
            ("relay-server", &self.0.relay),
            ("api-server", &self.0.api),
            ("key", &self.0.key),
        ]
    }

    /// 欄位內容的 SHA-256。每個值前面加上長度，內容在欄位之間搬移不會得到相同的 ID。
    pub fn id(&self) -> ServerId {
        let mut h = Sha256::new();
        h.update(ID_DOMAIN);
        for (_, value) in self.options() {
            h.update((value.len() as u64).to_be_bytes());
            h.update(value.as_bytes());
        }
        ServerId(h.finalize().into())
    }
}

/// 核准清單的 ID：64 個小寫十六進位字元。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ServerId([u8; 32]);

impl ServerId {
    /// 只接受剛好 64 個小寫十六進位字元；前後不可有其他內容。
    pub fn parse(s: &[u8]) -> Option<Self> {
        if s.len() != 64 {
            return None;
        }
        let digit = |b: u8| match b {
            b'0'..=b'9' => Some(b - b'0'),
            b'a'..=b'f' => Some(b - b'a' + 10),
            _ => None,
        };
        let mut out = [0u8; 32];
        for (byte, [hi, lo]) in out.iter_mut().zip(s.as_chunks::<2>().0) {
            *byte = (digit(*hi)? << 4) | digit(*lo)?;
        }
        Some(Self(out))
    }
}

impl fmt::Display for ServerId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
    }
}

#[cfg(test)]
mod tests {
    use super::super::testkit::server;
    use super::*;

    #[test]
    fn rejects_unsafe_fields() {
        for (s, r, a, k) in [
            ("bad host", "", "", ""),
            ("h:21116\nkey = 'x'", "", "", ""),
            ("h'", "", "", ""),
            ("", "h:0", "", ""),
            ("", "", "file:///etc/passwd", ""),
            ("", "", "https://a'b", ""),
            ("", "", "", "a b"),
            ("", "", "", "a\0"),
        ] {
            let f = Fields {
                server: s.into(),
                relay: r.into(),
                api: a.into(),
                key: k.into(),
            };
            assert!(Server::try_from(f).is_err(), "{s:?} {r:?} {a:?} {k:?}");
        }
    }

    #[test]
    fn json_goes_through_validation() {
        let ok = r#"{"server":"rs.example.com","relay":"","api":"","key":""}"#;
        assert!(serde_json::from_str::<Server>(ok).is_ok());
        for bad in [
            r#"{"server":"bad host","relay":"","api":"","key":""}"#,
            r#"{"server":"h\n","relay":"","api":"","key":""}"#,
            r#"{"server":"h","relay":"","api":""}"#,
            r#"{"server":"h","relay":"","api":"","key":"","extra":""}"#,
            r#"{"server":"h","server":"i","relay":"","api":"","key":""}"#,
            r#"{"server":null,"relay":"","api":"","key":""}"#,
            r#"["h","","",""]trailing"#,
        ] {
            assert!(serde_json::from_str::<Server>(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn id_parse_accepts_only_canonical_form() {
        let id = server("rs.example.com:21116").id().to_string();
        assert_eq!(id.len(), 64);
        assert_eq!(
            ServerId::parse(id.as_bytes()).map(|i| i.to_string()),
            Some(id.clone())
        );
        for bad in [
            String::new(),
            id.to_uppercase(),
            format!("{id}0"),
            id[1..].to_string(),
            format!(" {}", &id[1..]),
            format!("{}\n", &id[1..]),
            format!("g{}", &id[1..]),
            format!("+{}", &id[1..]),
            "é".repeat(32),
        ] {
            assert_eq!(ServerId::parse(bad.as_bytes()), None, "{bad:?}");
        }
    }

    #[test]
    fn id_covers_every_field_and_its_position() {
        let make = |s: &str, r: &str, a: &str, k: &str| {
            Server::try_from(Fields {
                server: s.into(),
                relay: r.into(),
                api: a.into(),
                key: k.into(),
            })
            .unwrap()
            .id()
        };
        let ids = [
            make("", "", "", ""),
            make("ab", "", "", ""),
            make("", "ab", "", ""),
            make("a", "b", "", ""),
            make("", "", "", "ab"),
            make("", "", "http://ab", ""),
        ];
        for (i, a) in ids.iter().enumerate() {
            for b in &ids[i + 1..] {
                assert_ne!(a, b);
            }
        }
    }

    /// 固定向量（以 sha256sum 另外算出）：演算法或編碼改變會讓既有的核准清單全部失效，
    /// 必須是刻意的決定。
    #[test]
    fn id_is_stable() {
        assert_eq!(
            Server::official_default().id().to_string(),
            "375d6a0ce8328e679476e7f9f0bdd30ade010d6d919a36c90a2a9fc83a1f1596"
        );
        assert_eq!(
            server("192.0.2.10:21116").id().to_string(),
            "6a8fd4c1bbe37dccfa1e4b26f001d63ada95d27ae573b758a066b174c7ad2af9"
        );
    }
}
