//! 免密碼切換的狀態與核准清單的檢視（純函式）。

use crate::machelper::approved::ApprovedList;
use crate::machelper::fault::Code;
use crate::machelper::request::Uid;
use crate::machelper::server::{Fields, Server, ServerId};
use crate::profiles::Profile;
use serde::Serialize;

/// 小工具在這台 Mac 上的狀態。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    /// 沒有安裝。
    Absent,
    Ready,
    /// 替另一個使用者帳號安裝的；重新安裝會重設核准清單。
    OtherUser,
    /// 缺少一部分或清單損毀；重新安裝可以修復。
    Damaged,
}

/// 小工具的執行檔。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Helper {
    Absent,
    /// 存在，而且只有 root 能更改。
    Protected,
    /// 存在，但一般使用者可能可以更改，或無法確認。免密碼規則還在時，等於任何人都能取得 root，
    /// 所以不可當成可以使用。
    Unsafe,
}

/// 小工具各個部分的現況。
pub struct Parts {
    pub helper: Helper,
    pub rule: bool,
    pub list: Result<ApprovedList, Code>,
}

impl Parts {
    pub fn status(&self, user: Uid) -> Status {
        match &self.list {
            Err(Code::NotInstalled) if self.helper == Helper::Absent && !self.rule => {
                Status::Absent
            }
            Ok(list) if self.helper == Helper::Protected && self.rule => {
                if list.uid() == user {
                    Status::Ready
                } else {
                    Status::OtherUser
                }
            }
            _ => Status::Damaged,
        }
    }
}

/// 核准清單畫面的一列：一組伺服器設定。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Entry {
    pub id: String,
    /// 使用這組設定的 profile；已核准但沒有對應的 profile 時是空的。
    pub names: Vec<String>,
    /// 供辨識的位址；RustDesk 官方預設是空字串。
    pub address: String,
    pub approved: bool,
    /// RustDesk 官方預設（介面上的 Default），安裝時會一併核准。
    pub official: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct View {
    pub enabled: bool,
    pub status: Status,
    /// RustDesk 安裝成系統服務；沒有的話不需要小工具。
    pub service: bool,
    /// 這份 App 附帶小工具，可以安裝。
    pub packaged: bool,
    /// 已安裝的小工具與這份 App 附帶的不同。
    pub outdated: bool,
    /// 再次安裝會沿用現有的核准清單；否則清單會重設成只有官方預設。
    pub keeps_list: bool,
    pub servers: Vec<Entry>,
}

/// profile 的四個欄位；不合格（profiles.json 被直接修改）時為 `None`，也就無法核准。
pub fn server_of(p: &Profile) -> Option<Server> {
    Server::try_from(Fields {
        server: p.server.clone(),
        relay: p.relay.clone(),
        api: p.api.clone(),
        key: p.key.clone(),
    })
    .ok()
}

fn address_of(server: &Server) -> String {
    server
        .options()
        .iter()
        .map(|(_, value)| *value)
        .find(|v| !v.is_empty())
        .unwrap_or_default()
        .to_string()
}

/// 已儲存的伺服器（內容相同的合併成一列），後面接著已核准但沒有對應 profile 的項目：
/// 那些仍然可以免密碼切換，所以一定要列出來讓使用者能取消。
pub fn entries(profiles: &[Profile], approved: Option<&ApprovedList>) -> Vec<Entry> {
    let official = Server::official_default();
    let entry = |server: &Server| {
        let id = server.id();
        Entry {
            id: id.to_string(),
            names: Vec::new(),
            address: address_of(server),
            approved: approved.is_some_and(|l| l.find(&id).is_some()),
            official: *server == official,
        }
    };
    let mut out: Vec<Entry> = Vec::new();
    for p in profiles {
        let Some(server) = server_of(p) else { continue };
        let id = server.id().to_string();
        let at = out.iter().position(|e| e.id == id).unwrap_or_else(|| {
            out.push(entry(&server));
            out.len() - 1
        });
        out[at].names.push(p.name.clone());
    }
    for server in approved.map(ApprovedList::servers).unwrap_or_default() {
        let id = server.id().to_string();
        if !out.iter().any(|e| e.id == id) {
            out.push(entry(server));
        }
    }
    out
}

/// 由前端傳來的 ID 找出已儲存的伺服器。前端只能指定 ID，內容一律取自 profiles.json 並重新驗證；
/// 任何一個找不到就回傳 `None`，不核准使用者沒有看到的東西。
pub fn chosen(ids: &[String], profiles: &[Profile]) -> Option<Vec<Server>> {
    let saved: Vec<Server> = profiles.iter().filter_map(server_of).collect();
    ids.iter()
        .map(|id| {
            let id = ServerId::parse(id.as_bytes())?;
            saved.iter().find(|s| s.id() == id).cloned()
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::machelper::testkit::{server, uid};

    fn profile(name: &str, server: &str) -> Profile {
        Profile {
            name: name.into(),
            server: server.into(),
            ..Profile::default()
        }
    }

    fn list(user: u32, servers: &[&str]) -> ApprovedList {
        let mut l = ApprovedList::new(Uid::new(user).unwrap());
        for s in servers {
            l.add(server(s)).unwrap();
        }
        l
    }

    /// 只有三個部分都在、而且是替目前的使用者安裝的，才算可以使用。
    #[test]
    fn anything_incomplete_is_damaged() {
        use Helper::{Absent, Protected, Unsafe};
        let status = |helper, rule, list| Parts { helper, rule, list }.status(uid());
        let missing = || Err(Code::NotInstalled);
        assert_eq!(status(Absent, false, missing()), Status::Absent);
        assert_eq!(status(Protected, true, Ok(list(501, &[]))), Status::Ready);
        assert_eq!(
            status(Protected, true, Ok(list(502, &[]))),
            Status::OtherUser
        );
        for (helper, rule) in [
            (Protected, false),
            (Absent, true),
            (Absent, false),
            (Unsafe, true),
            (Unsafe, false),
        ] {
            assert_eq!(
                status(helper, rule, Ok(list(501, &[]))),
                Status::Damaged,
                "{helper:?} {rule}"
            );
        }
        // 規則或小工具還留著時不可顯示成「沒有安裝」
        for (helper, rule) in [
            (Protected, false),
            (Unsafe, false),
            (Absent, true),
            (Protected, true),
        ] {
            assert_eq!(status(helper, rule, missing()), Status::Damaged);
        }
        assert_eq!(
            status(Protected, true, Err(Code::ListInvalid)),
            Status::Damaged
        );
    }

    #[test]
    fn approvals_without_a_profile_are_still_listed() {
        let ps = [
            profile("Default", ""),
            profile("a", "a.example.com"),
            profile("b", "b.example.com"),
            profile("a copy", "a.example.com"),
        ];
        let approved = list(501, &["b.example.com", "old.example.com"]);
        let rows: Vec<(String, String, bool, bool)> = entries(&ps, Some(&approved))
            .into_iter()
            .map(|e| (e.names.join("|"), e.address, e.approved, e.official))
            .collect();
        let row = |n: &str, a: &str, ok, official| (n.to_string(), a.to_string(), ok, official);
        assert_eq!(
            rows,
            [
                row("Default", "", true, true),
                row("a|a copy", "a.example.com", false, false),
                row("b", "b.example.com", true, false),
                row("", "old.example.com", true, false),
            ]
        );
        assert!(entries(&ps, None).iter().all(|e| !e.approved));
    }

    /// 改過任何一個欄位就是另一組設定，要重新核准。
    #[test]
    fn an_edited_profile_is_no_longer_approved() {
        let approved = list(501, &["a.example.com"]);
        let mut p = profile("a", "a.example.com");
        assert!(entries(&[p.clone()], Some(&approved))[0].approved);
        p.key = "NEWKEY".into();
        let rows = entries(&[p], Some(&approved));
        assert!(!rows[0].approved);
        assert!(rows.iter().any(|e| e.names.is_empty() && e.approved));
    }

    #[test]
    fn invalid_profiles_cannot_be_listed_or_chosen() {
        let bad = profile("bad", "h'; id #");
        assert_eq!(entries(std::slice::from_ref(&bad), None), []);
        let good = profile("a", "a.example.com");
        let id = server("a.example.com").id().to_string();
        let ps = [bad, good];
        assert_eq!(
            chosen(std::slice::from_ref(&id), &ps),
            Some(vec![server("a.example.com")])
        );
        assert_eq!(chosen(&[], &ps), Some(vec![]));
        for unknown in [
            "",
            "a.example.com",
            &server("other.example.com").id().to_string(),
            &id.to_uppercase(),
        ] {
            assert_eq!(chosen(&[id.clone(), unknown.to_string()], &ps), None);
        }
    }
}
