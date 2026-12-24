//! 核准清單 `approved.json`：管理員允許免密碼切換的伺服器，以及獲准的使用者。
//!
//! 檔案由 root 擁有，但讀取時仍重新驗證每個欄位。檔案只存內容、不存 ID；ID 一律由內容重新計算，
//! 不會有「ID 與內容不一致」的狀態。任何一筆不合格就整份拒絕，不略過也不猜測。

use super::fault::{Code, Fault};
use super::paths;
use super::ports::RootFiles;
use super::request::Uid;
use super::server::{Server, ServerId};
use serde::{Deserialize, Serialize};

const VERSION: u32 = 1;
pub const MAX_ENTRIES: usize = 100;
/// 檔案大小上限；足以容納全部都是最長欄位的清單（有測試）。
const MAX_BYTES: u64 = 256 * 1024;
/// 介面要能讀取清單以顯示哪些伺服器已核准；內容（位址與公鑰）不是機密。
const MODE: u32 = 0o644;

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ListFile {
    version: u32,
    uid: u32,
    servers: Vec<Server>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApprovedList {
    uid: Uid,
    servers: Vec<Server>,
}

impl ApprovedList {
    /// 安裝時的初始清單：只有 RustDesk 官方預設（使用者已同意安裝時一併核准）。
    pub fn new(uid: Uid) -> Self {
        Self {
            uid,
            servers: vec![Server::official_default()],
        }
    }

    pub fn uid(&self) -> Uid {
        self.uid
    }

    /// 介面顯示清單時使用；小工具只以 ID 查找。
    #[allow(dead_code)]
    pub fn servers(&self) -> &[Server] {
        &self.servers
    }

    pub fn find(&self, id: &ServerId) -> Option<&Server> {
        self.servers.iter().find(|s| s.id() == *id)
    }

    /// 加入清單；已經在清單內視為成功。
    pub fn add(&mut self, server: Server) -> Result<(), Fault> {
        if self.servers.contains(&server) {
            return Ok(());
        }
        if self.servers.len() >= MAX_ENTRIES {
            return Err(Fault::new(Code::ListFull, "approved list is full"));
        }
        self.servers.push(server);
        Ok(())
    }

    /// 移出清單；不在清單內回傳錯誤，讓管理員知道沒有移除任何東西。
    pub fn remove(&mut self, id: &ServerId) -> Result<(), Fault> {
        let before = self.servers.len();
        self.servers.retain(|s| s.id() != *id);
        if self.servers.len() == before {
            return Err(Fault::new(Code::NotApproved, "id is not in the list"));
        }
        Ok(())
    }

    fn parse(data: &[u8]) -> Result<Self, Fault> {
        let bad = |why: &str| Fault::new(Code::ListInvalid, why);
        let f: ListFile =
            serde_json::from_slice(data).map_err(|_| bad("not a valid approved list"))?;
        if f.version != VERSION {
            return Err(bad("unsupported version"));
        }
        if f.servers.len() > MAX_ENTRIES {
            return Err(bad("too many entries"));
        }
        Ok(Self {
            uid: Uid::new(f.uid).ok_or_else(|| bad("invalid uid"))?,
            servers: f.servers,
        })
    }

    fn to_json(&self) -> Result<Vec<u8>, serde_json::Error> {
        let mut out = serde_json::to_vec_pretty(&ListFile {
            version: VERSION,
            uid: self.uid.get(),
            servers: self.servers.clone(),
        })?;
        out.push(b'\n');
        Ok(out)
    }
}

/// 讀取並驗證清單。檔案不存在代表小工具尚未安裝。
pub fn load(files: &dyn RootFiles) -> Result<ApprovedList, Fault> {
    let data = files
        .read(paths::APPROVED, MAX_BYTES)
        .map_err(Fault::io(Code::ListInvalid, "read approved list"))?
        .ok_or_else(|| Fault::new(Code::NotInstalled, "approved list does not exist"))?;
    ApprovedList::parse(&data)
}

pub fn save(files: &dyn RootFiles, list: &ApprovedList) -> Result<(), Fault> {
    let fail = |e: String| Fault::new(Code::WriteFailed, format!("write approved list: {e}"));
    let data = list.to_json().map_err(|e| fail(e.to_string()))?;
    files
        .write(paths::APPROVED, &data, MODE)
        .map_err(|e| fail(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::super::server::Fields;
    use super::super::testkit::{server, uid};
    use super::*;

    const ENTRY: &str = r#"{"server":"rs.example.com","relay":"","api":"","key":""}"#;

    #[test]
    fn tampered_lists_are_rejected_as_a_whole() {
        let with = |v: &str, u: &str, s: &str| {
            format!(r#"{{"version":{v},"uid":{u},"servers":[{s}]}}"#).into_bytes()
        };
        assert!(ApprovedList::parse(&with("1", "501", ENTRY)).is_ok());

        let injected = r#"{"server":"h:1'\nkey = 'x","relay":"","api":"","key":""}"#;
        let unknown = r#"{"server":"h","relay":"","api":"","key":"","cmd":"id"}"#;
        let missing = r#"{"server":"h","relay":"","api":""}"#;
        let too_many = vec![ENTRY; MAX_ENTRIES + 1].join(",");
        for (why, data) in [
            ("empty", Vec::new()),
            ("not json", b"approved".to_vec()),
            ("not utf-8", vec![0xff, 0xfe]),
            ("array", b"[]".to_vec()),
            ("version", with("2", "501", ENTRY)),
            ("root uid", with("1", "0", ENTRY)),
            ("system uid", with("1", "88", ENTRY)),
            ("negative uid", with("1", "-2", ENTRY)),
            ("text uid", with("1", "\"501\"", ENTRY)),
            ("injected", with("1", "501", injected)),
            ("unknown field", with("1", "501", unknown)),
            ("missing field", with("1", "501", missing)),
            // 只有一筆不合格也要整份拒絕
            ("one bad", with("1", "501", &format!("{ENTRY},{injected}"))),
            ("too many", with("1", "501", &too_many)),
            (
                "trailing",
                [with("1", "501", ENTRY), b"{}".to_vec()].concat(),
            ),
        ] {
            assert_eq!(
                ApprovedList::parse(&data).map_err(|e| e.code),
                Err(Code::ListInvalid),
                "{why}"
            );
        }
    }

    #[test]
    fn find_uses_the_computed_id() {
        let mut list = ApprovedList::new(uid());
        let s = server("192.0.2.10:21116");
        assert_eq!(list.find(&s.id()), None);
        list.add(s.clone()).unwrap();
        assert_eq!(list.find(&s.id()), Some(&s));
        assert_eq!(list.find(&server("192.0.2.11:21116").id()), None);
    }

    #[test]
    fn add_is_idempotent_and_bounded() {
        let mut list = ApprovedList::new(uid());
        for i in 1..MAX_ENTRIES {
            list.add(server(&format!("h{i}.example.com"))).unwrap();
        }
        list.add(server("h1.example.com")).unwrap(); // 已存在：不佔名額
        assert_eq!(
            list.add(server("one-too-many.example.com"))
                .unwrap_err()
                .code,
            Code::ListFull
        );
    }

    #[test]
    fn remove_reports_unknown_ids() {
        let mut list = ApprovedList::new(uid());
        let id = Server::official_default().id();
        list.remove(&id).unwrap();
        assert_eq!(list.find(&id), None);
        assert_eq!(list.remove(&id).unwrap_err().code, Code::NotApproved);
    }

    #[test]
    fn largest_possible_list_roundtrips_within_the_size_limit() {
        let mut list = ApprovedList::new(uid());
        for i in 1..MAX_ENTRIES {
            let long = |prefix: &str| {
                let head = format!("{prefix}{i}-");
                let pad = 256 - head.len();
                head + &"a".repeat(pad)
            };
            let host = format!(
                "{i}.{}.{}.{}",
                "a".repeat(63),
                "b".repeat(63),
                "c".repeat(63)
            );
            let fields = Fields {
                server: host.clone(),
                relay: host,
                api: long("https://"),
                key: long("k"),
            };
            list.add(Server::try_from(fields).unwrap()).unwrap();
        }
        let data = list.to_json().unwrap();
        assert!((data.len() as u64) < MAX_BYTES, "{}", data.len());
        assert_eq!(ApprovedList::parse(&data).unwrap(), list);
    }
}
