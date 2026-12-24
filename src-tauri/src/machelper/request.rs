//! 呼叫者輸入的解析：參數、stdin、呼叫者 uid。全部不可信，只接受白名單格式。
//!
//! 不變條件：沒有任何參數就只能是「切換」。sudoers 規則只允許不帶參數的呼叫，所以不詢問密碼的
//! 路徑到不了其他指令；其他指令也不可以改由 stdin 或環境變數觸發。

use super::fault::{Code, Fault};
use super::server::{Server, ServerId};
use std::ffi::{OsStr, OsString};
use std::fmt;
use std::io::Read;

/// 一般使用者的 uid。拒絕 0（root）與 500 以下的系統帳號，也拒絕 nobody（-2）之類的特殊值。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Uid(u32);

impl Uid {
    const MIN: u32 = 500;
    const MAX: u32 = i32::MAX as u32;

    pub fn new(n: u32) -> Option<Self> {
        (Self::MIN..=Self::MAX).contains(&n).then_some(Self(n))
    }

    /// 只接受純十進位數字，不接受正負號、空白或前置的 0。
    pub fn parse(s: &str) -> Option<Self> {
        let canonical = !s.is_empty()
            && s.len() <= 10
            && !s.starts_with('0')
            && s.bytes().all(|b| b.is_ascii_digit());
        if !canonical {
            return None;
        }
        s.parse().ok().and_then(Self::new)
    }

    pub fn get(self) -> u32 {
        self.0
    }
}

impl fmt::Display for Uid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// 唯一不帶參數的指令，也是唯一不詢問密碼就能執行的指令。
    Switch,
    /// 安裝小工具，並允許這位使用者切換而不詢問密碼。
    Install(Uid),
    /// 把 stdin 的伺服器設定加入核准清單。
    Approve,
    /// 把 stdin 的 ID 移出核准清單。
    Remove,
    Uninstall,
}

impl Command {
    pub fn name(self) -> &'static str {
        match self {
            Self::Switch => "switch",
            Self::Install(_) => "install",
            Self::Approve => "approve",
            Self::Remove => "remove",
            Self::Uninstall => "uninstall",
        }
    }
}

/// `args` 不含程式名稱。
pub fn parse_args(args: &[OsString]) -> Result<Command, Fault> {
    let usage = || Fault::new(Code::Usage, "unknown arguments");
    let args = args
        .iter()
        .map(|a| a.to_str().ok_or_else(usage))
        .collect::<Result<Vec<_>, _>>()?;
    match args.as_slice() {
        [] => Ok(Command::Switch),
        ["install", uid] => Uid::parse(uid).map(Command::Install).ok_or_else(usage),
        ["approve"] => Ok(Command::Approve),
        ["remove"] => Ok(Command::Remove),
        ["uninstall"] => Ok(Command::Uninstall),
        _ => Err(usage()),
    }
}

/// 由 sudo 設定的 `SUDO_UID` 取得呼叫者。sudo 一律覆寫這個變數，呼叫者無法偽造；
/// 取得後仍要與核准清單內的 uid 比對。
pub fn caller_uid(sudo_uid: Option<&OsStr>) -> Result<Uid, Fault> {
    sudo_uid
        .and_then(OsStr::to_str)
        .and_then(Uid::parse)
        .ok_or_else(|| Fault::new(Code::BadCaller, "SUDO_UID is missing or not a user"))
}

/// 讀到結尾；超過 `max` 位元組就拒絕，不會無限制地占用記憶體。
fn read_bounded(input: &mut dyn Read, max: u64) -> Result<Vec<u8>, Fault> {
    let mut data = Vec::new();
    input
        .take(max + 1)
        .read_to_end(&mut data)
        .map_err(Fault::io(Code::BadRequest, "stdin"))?;
    if data.len() as u64 > max {
        return Err(Fault::new(Code::BadRequest, "stdin is too long"));
    }
    Ok(data)
}

/// stdin 只能是一個 ID，最後可以有一個換行。
pub fn read_id(input: &mut dyn Read) -> Result<ServerId, Fault> {
    let data = read_bounded(input, 65)?;
    let id = data.strip_suffix(b"\n").unwrap_or(&data);
    ServerId::parse(id).ok_or_else(|| Fault::new(Code::BadRequest, "stdin is not a server id"))
}

/// stdin 是一組伺服器設定（JSON）。四個欄位最長約 1 KiB。
pub fn read_server(input: &mut dyn Read) -> Result<Server, Fault> {
    let data = read_bounded(input, 4096)?;
    // serde 的錯誤訊息可能帶有輸入內容，不放進 detail
    serde_json::from_slice(&data)
        .map_err(|_| Fault::new(Code::BadRequest, "stdin is not a valid server"))
}

#[cfg(test)]
mod tests {
    use super::super::testkit::server;
    use super::*;

    fn args(a: &[&str]) -> Vec<OsString> {
        a.iter().map(OsString::from).collect()
    }

    #[test]
    fn unknown_arguments_are_rejected() {
        for bad in [
            &[""][..],
            &["switch"],
            &["approve", ""],
            &["approve", "x"],
            &["--help"],
            &["install"],
            &["install", "0"],
            &["install", "root"],
            &["install", "501", "502"],
            &["Install", "501"],
            &["remove", "id"],
            &["uninstall", "--force"],
        ] {
            assert_eq!(
                parse_args(&args(bad)).unwrap_err().code,
                Code::Usage,
                "{bad:?}"
            );
        }
    }

    /// sudoers 規則只涵蓋「不帶參數」，所以沒有參數時只能是切換，其他指令都必須帶參數。
    #[test]
    fn only_switch_is_reachable_without_arguments() {
        assert_eq!(parse_args(&[]).unwrap(), Command::Switch);
        for (a, want) in [
            (
                &["install", "501"][..],
                Command::Install(Uid::new(501).unwrap()),
            ),
            (&["approve"], Command::Approve),
            (&["remove"], Command::Remove),
            (&["uninstall"], Command::Uninstall),
        ] {
            assert_eq!(parse_args(&args(a)).unwrap(), want);
        }
    }

    #[test]
    fn caller_must_be_a_regular_user() {
        for bad in [
            "",
            "0",
            "-1",
            "+501",
            "0501",
            " 501",
            "501 ",
            "501\n",
            "0x1f5",
            "1",
            "499",
            "2147483648",
            "4294967294",
            "4294967797",
            "99999999999999999999",
            "五",
        ] {
            assert_eq!(
                caller_uid(Some(OsStr::new(bad))).unwrap_err().code,
                Code::BadCaller,
                "{bad:?}"
            );
        }
        assert_eq!(caller_uid(None).unwrap_err().code, Code::BadCaller);
        assert_eq!(caller_uid(Some(OsStr::new("501"))).unwrap().get(), 501);
    }

    #[test]
    fn stdin_must_be_exactly_one_id() {
        let id = server("rs.example.com").id();
        let text = id.to_string();
        for bad in [
            String::new(),
            "\n".into(),
            format!("{text}\n\n"),
            format!("{text}\r\n"),
            format!("\n{text}"),
            format!("{text} "),
            format!("{text}\0"),
            format!("{text}\n{text}\n"),
            text.to_uppercase(),
            "approve".into(),
            r#"{"server":"rs.example.com"}"#.into(),
            "../../etc/passwd".into(),
        ] {
            assert_eq!(
                read_id(&mut bad.as_bytes()).unwrap_err().code,
                Code::BadRequest,
                "{bad:?}"
            );
        }
        assert_eq!(read_id(&mut text.as_bytes()).unwrap(), id);
        assert_eq!(read_id(&mut format!("{text}\n").as_bytes()).unwrap(), id);
    }

    #[test]
    fn endless_stdin_is_cut_off() {
        assert_eq!(
            read_id(&mut std::io::repeat(b'a')).unwrap_err().code,
            Code::BadRequest
        );
        assert_eq!(
            read_server(&mut std::io::repeat(b' ')).unwrap_err().code,
            Code::BadRequest
        );
    }

    #[test]
    fn invalid_server_is_rejected_without_echoing_it() {
        let input = r#"{"server":"bad host","relay":"","api":"","key":""}"#;
        let e = read_server(&mut input.as_bytes()).unwrap_err();
        assert_eq!(e.code, Code::BadRequest);
        assert!(!e.detail.contains("bad host"), "{}", e.detail);
        let good = r#"{"server":"rs.example.com","relay":"","api":"","key":""}"#;
        assert_eq!(
            read_server(&mut good.as_bytes()).unwrap(),
            server("rs.example.com")
        );
    }
}
