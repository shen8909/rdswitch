//! Windows 開機排程工作（最高權限）的安全檢查：純函式，不呼叫系統 API，方便測試。
//!
//! - 執行身分：必須是明確的 `DOMAIN\user`（不可為空，不可退回環境變數）。
//! - 執行檔位置：必須在一般使用者無法寫入的系統安裝資料夾（Program Files）之內，
//!   否則任何以該使用者身分執行的程式都能替換執行檔，在下次登入時取得最高權限。

use std::path::{Component, Path, PathBuf};

/// 帳號名稱長度上限（DOMAIN 最長 255 + `\` + 使用者名稱最長 256）。
const MAX_ACCOUNT_LEN: usize = 512;

/// SAM 帳號名稱不允許的字元（另外拒絕所有控制字元）。
const FORBIDDEN_IN_USER: &[char] = &[
    '"', '/', '\\', '[', ']', ':', ';', '|', '=', ',', '+', '*', '?', '<', '>',
];

/// 驗證 `GetUserNameExW(NameSamCompatible)` 的結果：必須是 `DOMAIN\user`，
/// 兩段都不可為空、不含控制字元、引號或其他不允許的字元。
pub fn validate_account(s: &str) -> Option<&str> {
    if s.is_empty() || s.chars().count() > MAX_ACCOUNT_LEN || s.chars().any(char::is_control) {
        return None;
    }
    let (domain, user) = s.split_once('\\')?;
    let bad = |part: &str| {
        part.trim().is_empty() || part != part.trim() || part.contains(FORBIDDEN_IN_USER)
    };
    if bad(domain) || bad(user) {
        return None;
    }
    Some(s)
}

/// 比較用的路徑元件：Windows 路徑不分大小寫。
fn key(c: Component) -> String {
    c.as_os_str().to_string_lossy().to_lowercase()
}

/// `path` 是否位於任一 `roots` 之內（必須是更深的子路徑，不能等於 root 本身）。
/// 兩邊都應該是 `canonicalize` 過的實際路徑，元件逐一比對，避免 `C:\Program Files Evil` 這類字首誤判。
pub fn is_within(path: &Path, roots: &[PathBuf]) -> bool {
    let p: Vec<String> = path.components().map(key).collect();
    roots.iter().any(|root| {
        let r: Vec<String> = root.components().map(key).collect();
        !r.is_empty() && p.len() > r.len() && p[..r.len()] == r[..]
    })
}

/// 把 `canonicalize` 產生的 `\\?\C:\...` 轉回 `C:\...` 給 schtasks 使用。
/// 只接受本機磁碟路徑；UNC 或其他形式回傳 None（排程不應指向網路位置）。
pub fn task_command_path(canonical: &Path) -> Option<String> {
    let s = canonical.to_str()?;
    let rest = s.strip_prefix(r"\\?\")?;
    let b = rest.as_bytes();
    let is_disk = b.len() > 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && b[2] == b'\\';
    (is_disk && !rest.contains('"')).then(|| rest.to_string())
}

/// 解碼工作排程器儲存的工作定義（UTF-16LE，開頭有 BOM）。格式不符回傳 None。
pub fn decode_task_xml(bytes: &[u8]) -> Option<String> {
    let body = bytes.strip_prefix(&[0xff, 0xfe])?;
    let (pairs, rest) = body.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    let units: Vec<u16> = pairs.iter().map(|p| u16::from_le_bytes(*p)).collect();
    String::from_utf16(&units).ok()
}

/// 編碼成工作排程器使用的格式（UTF-16LE，開頭有 BOM），與 `decode_task_xml` 相反。
pub fn encode_task_xml(xml: &str) -> Vec<u8> {
    [0xff, 0xfe]
        .into_iter()
        .chain(xml.encode_utf16().flat_map(u16::to_le_bytes))
        .collect()
}

/// 把文字放進 XML 元素內容前的轉義。
fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// 開機排程的工作定義：`user` 登入時，以他的最高權限在他的桌面執行 `exe`。
///
/// 使用 XML 而不是 `schtasks` 的參數，因為參數無法設定下列項目，而預設值不適合常駐程式：
/// 使用電池時不啟動、拔掉電源就結束、執行滿 72 小時就結束。
pub fn task_xml(exe: &str, user: &str) -> String {
    let (exe, user) = (xml_escape(exe), xml_escape(user));
    format!(
        r#"<?xml version="1.0" encoding="UTF-16"?>
<Task version="1.2" xmlns="http://schemas.microsoft.com/windows/2004/02/mit/task">
  <Triggers>
    <LogonTrigger>
      <Enabled>true</Enabled>
      <UserId>{user}</UserId>
    </LogonTrigger>
  </Triggers>
  <Principals>
    <Principal id="Author">
      <UserId>{user}</UserId>
      <LogonType>InteractiveToken</LogonType>
      <RunLevel>HighestAvailable</RunLevel>
    </Principal>
  </Principals>
  <Settings>
    <MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>
    <DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>
    <StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>
    <ExecutionTimeLimit>PT0S</ExecutionTimeLimit>
    <Enabled>true</Enabled>
  </Settings>
  <Actions Context="Author">
    <Exec>
      <Command>{exe}</Command>
      <Arguments>--minimized</Arguments>
    </Exec>
  </Actions>
</Task>
"#
    )
}

/// 還原 XML 預先定義的五個實體（`&amp;` 必須最後處理，否則會重複還原）。
fn xml_unescape(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&amp;", "&")
}

/// 工作要執行的程式。不是剛好一個 `<Command>`、或內容為空就回傳 None（本程式建立的工作只有一個動作）。
fn task_command(xml: &str) -> Option<String> {
    let mut parts = xml.split("<Command>").skip(1);
    let (command, _) = parts.next()?.split_once("</Command>")?;
    if parts.next().is_some() {
        return None;
    }
    let command = xml_unescape(command.trim());
    let command = command.trim_matches('"');
    (!command.is_empty()).then(|| command.to_string())
}

/// 工作本身是否已停用（`Settings/Enabled`；省略時預設為啟用）。
/// 觸發程序與其他區段也有名為 `Enabled` 的元素，因此只看 `Settings` 之內。
fn task_disabled(xml: &str) -> bool {
    let between = |s: &str, open: &str, close: &str| -> Option<String> {
        let (_, rest) = s.split_once(open)?;
        Some(rest.split_once(close)?.0.trim().to_string())
    };
    between(xml, "<Settings>", "</Settings>")
        .and_then(|settings| between(&settings, "<Enabled>", "</Enabled>"))
        .is_some_and(|enabled| enabled == "false" || enabled == "0")
}

/// 登入時，與本程式同名的排程工作會執行什麼。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TaskStatus {
    /// 沒有工作，或工作已停用：不會執行任何程式。
    Inactive,
    /// 執行目前這個執行檔。
    ThisExe,
    /// 以最高權限執行別的程式；無法判斷是哪一個時為 None（仍要提醒使用者）。
    OtherExe(Option<String>),
}

/// 判斷工作會執行的是不是 `exe`（`task_command_path` 的格式）。Windows 路徑不分大小寫。
/// 只看工作是否存在不夠：舊版留下的工作可能指向別的位置，登入時啟動的並不是本程式；
/// 使用者也可能在工作排程器中停用了它。
pub fn task_status(xml: &str, exe: &str) -> TaskStatus {
    if task_disabled(xml) {
        return TaskStatus::Inactive;
    }
    match task_command(xml) {
        Some(c) if c.to_lowercase() == exe.to_lowercase() => TaskStatus::ThisExe,
        other => TaskStatus::OtherExe(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn task_runs_exe(xml: &str, exe: &str) -> bool {
        task_status(xml, exe) == TaskStatus::ThisExe
    }

    #[test]
    fn accepts_domain_and_user() {
        for ok in [
            r"DESKTOP-AB12\alice",
            r"CORP\bob.smith",
            r"WORKGROUP\使用者",
            r"NT AUTHORITY\a b",
        ] {
            assert_eq!(validate_account(ok), Some(ok), "{ok}");
        }
    }

    #[test]
    fn rejects_empty_or_malformed_accounts() {
        let long = format!(r"D\{}", "a".repeat(600));
        for bad in [
            "",
            "alice",    // 沒有網域
            r"\alice",  // 網域空白
            r"DOMAIN\", // 使用者空白
            r" \alice",
            r"D\ alice", // 前後空白
            r"D\a\b",    // 多一段
            "D\\a\"b",   // 引號會破壞 schtasks 參數
            "D\\a\nb",
            "D\\a\0",
            r"D\a/b",
            r"D\a*",
            long.as_str(),
        ] {
            assert_eq!(validate_account(bad), None, "{bad:?}");
        }
    }

    // 以下兩個測試使用 Windows 路徑語法，只在 Windows 上有意義
    #[cfg(windows)]
    #[test]
    fn within_compares_whole_components_case_insensitively() {
        let roots = [
            PathBuf::from(r"\\?\C:\Program Files"),
            PathBuf::from(r"\\?\C:\Program Files (x86)"),
        ];
        let yes = [
            r"\\?\C:\Program Files\rdswitch\rdswitch.exe",
            r"\\?\c:\program files\rdswitch\rdswitch.exe",
            r"\\?\C:\Program Files (x86)\rdswitch\rdswitch.exe",
        ];
        for p in yes {
            assert!(is_within(Path::new(p), &roots), "{p}");
        }
        let no = [
            r"\\?\C:\Program Files Evil\rdswitch.exe",
            r"\\?\C:\Program Files",
            r"\\?\C:\Users\alice\AppData\Local\rdswitch\rdswitch.exe",
            r"\\?\D:\Program Files\rdswitch\rdswitch.exe",
            r"C:\Program Files\rdswitch\rdswitch.exe", // 未 canonicalize 的形式不相符（fail closed）
        ];
        for p in no {
            assert!(!is_within(Path::new(p), &roots), "{p}");
        }
        assert!(!is_within(Path::new(r"\\?\C:\x"), &[]));
    }

    #[cfg(windows)]
    #[test]
    fn task_command_path_only_accepts_local_disk_paths() {
        assert_eq!(
            task_command_path(Path::new(r"\\?\C:\Program Files\rdswitch\rdswitch.exe")).as_deref(),
            Some(r"C:\Program Files\rdswitch\rdswitch.exe")
        );
        for bad in [
            r"\\?\UNC\server\share\rdswitch.exe",
            r"C:\Program Files\rdswitch.exe",
            r"\\?\C:",
            r#"\\?\C:\a"b.exe"#,
        ] {
            assert_eq!(task_command_path(Path::new(bad)), None, "{bad}");
        }
    }

    const INSTALLED: &str = r"C:\Program Files\rdswitch\rdswitch.exe";

    fn xml_with(actions: &str) -> String {
        format!("<?xml version=\"1.0\" encoding=\"UTF-16\"?>\n<Task><Actions>{actions}</Actions></Task>")
    }

    fn exec(command: &str) -> String {
        format!("<Exec><Command>{command}</Command>\n<Arguments>--minimized</Arguments></Exec>")
    }

    #[test]
    fn task_matches_only_the_running_exe() {
        for same in [
            INSTALLED,
            r"c:\program files\RDSWITCH\rdswitch.exe",
            r#""C:\Program Files\rdswitch\rdswitch.exe""#,
            r"&quot;C:\Program Files\rdswitch\rdswitch.exe&quot;",
        ] {
            assert!(task_runs_exe(&xml_with(&exec(same)), INSTALLED), "{same}");
        }
        for other in [
            // 舊版（每位使用者各自安裝）留下的工作
            r"C:\Users\alice\AppData\Local\rdswitch\rdswitch.exe",
            r"C:\Program Files\rdswitch\rdswitch.exe.bak",
            r"%ProgramFiles%\rdswitch\rdswitch.exe",
            "rdswitch.exe",
            "",
        ] {
            assert!(
                !task_runs_exe(&xml_with(&exec(other)), INSTALLED),
                "{other}"
            );
        }
    }

    /// 使用者在工作排程器中停用工作時，登入時不會啟動，不可顯示為已啟用。
    #[test]
    fn disabled_task_does_not_match() {
        let enabled = task_xml(INSTALLED, r"PC\alice");
        let setting = "<Enabled>true</Enabled>\n  </Settings>";
        assert!(enabled.contains(setting));
        for value in ["false", " false ", "0"] {
            let disabled = enabled.replace(
                setting,
                &format!("<Enabled>{value}</Enabled>\n  </Settings>"),
            );
            assert!(!task_runs_exe(&disabled, INSTALLED), "{value}");
        }
        // 工作排程器會省略預設值；其他區段的 Enabled 不代表工作本身
        let trigger = "<Triggers><LogonTrigger><Enabled>false</Enabled></LogonTrigger></Triggers>";
        for settings in ["", "<Settings></Settings>"] {
            let xml = format!("{trigger}{settings}{}", xml_with(&exec(INSTALLED)));
            assert!(task_runs_exe(&xml, INSTALLED), "{xml}");
        }
    }

    /// 仍會以最高權限執行別的程式時要能提醒使用者；已停用的不會執行，不需要提醒。
    #[test]
    fn task_status_reports_other_exe_only_while_it_would_run() {
        let old = r"C:\Users\alice\AppData\Local\rdswitch\rdswitch.exe";
        let xml = task_xml(old, r"PC\alice");
        assert_eq!(
            task_status(&xml, INSTALLED),
            TaskStatus::OtherExe(Some(old.to_string()))
        );
        let disabled = "<Settings><Enabled>false</Enabled></Settings>";
        assert_eq!(
            task_status(&format!("{disabled}{}", xml_with(&exec(old))), INSTALLED),
            TaskStatus::Inactive
        );
        for unknown in [String::new(), xml_with(&exec(""))] {
            assert_eq!(task_status(&unknown, INSTALLED), TaskStatus::OtherExe(None));
        }
    }

    #[test]
    fn task_command_unescapes_xml_entities_once() {
        let exe = r"C:\Program Files\R&D 'x'\rdswitch.exe";
        let xml = xml_with(&exec(
            r"C:\Program Files\R&amp;D &apos;x&apos;\rdswitch.exe",
        ));
        assert!(task_runs_exe(&xml, exe));
        assert_eq!(
            task_command(&xml_with(&exec("a&amp;lt;b"))).as_deref(),
            Some("a&lt;b")
        );
    }

    #[test]
    fn task_without_exactly_one_command_does_not_match() {
        let twice = format!("{}{}", exec(INSTALLED), exec(r"C:\Temp\other.exe"));
        for xml in [
            String::new(),
            xml_with(""),
            xml_with(&twice),
            format!("<Command>{INSTALLED}"), // 沒有結尾標籤
        ] {
            assert!(!task_runs_exe(&xml, INSTALLED), "{xml}");
        }
    }

    #[test]
    fn task_xml_runs_on_battery_without_a_time_limit_and_keeps_privileges() {
        let xml = task_xml(INSTALLED, r"PC\alice");
        for line in [
            "<DisallowStartIfOnBatteries>false</DisallowStartIfOnBatteries>",
            "<StopIfGoingOnBatteries>false</StopIfGoingOnBatteries>",
            "<ExecutionTimeLimit>PT0S</ExecutionTimeLimit>",
            "<RunLevel>HighestAvailable</RunLevel>",
            "<LogonType>InteractiveToken</LogonType>",
            "<Arguments>--minimized</Arguments>",
        ] {
            assert_eq!(xml.matches(line).count(), 1, "{line}");
        }
        // 觸發條件與執行身分都限定為同一個使用者
        assert_eq!(xml.matches(r"<UserId>PC\alice</UserId>").count(), 2);
        assert!(task_runs_exe(&xml, INSTALLED));
    }

    #[test]
    fn task_xml_escapes_values_and_survives_encoding() {
        let exe = r"C:\Program Files\R&D 'x' 工具\rdswitch.exe";
        let xml = task_xml(exe, r"PC\a&b");
        assert!(xml.contains(r"<UserId>PC\a&amp;b</UserId>"), "{xml}");
        assert_eq!(xml.matches("<Command>").count(), 1);
        let decoded = decode_task_xml(&encode_task_xml(&xml)).unwrap();
        assert_eq!(decoded, xml);
        assert!(task_runs_exe(&decoded, exe));
        // 路徑中的標籤文字不可變成額外的元素
        let injected = task_xml("a</Command><Command>b", "u");
        assert_eq!(injected.matches("<Command>").count(), 1);
    }

    #[test]
    fn decode_task_xml_requires_utf16le_with_bom() {
        let utf16 = |s: &str| -> Vec<u8> { s.encode_utf16().flat_map(u16::to_le_bytes).collect() };
        let with_bom = [vec![0xff, 0xfe], utf16("<Command>工具</Command>")].concat();
        assert_eq!(
            decode_task_xml(&with_bom).as_deref(),
            Some("<Command>工具</Command>")
        );
        assert_eq!(decode_task_xml(&with_bom[..with_bom.len() - 1]), None); // 半個字元
        assert_eq!(decode_task_xml(&utf16("<Task/>")), None);
        assert_eq!(decode_task_xml(b"<Task/>"), None);
        assert_eq!(decode_task_xml(&[0xff, 0xfe, 0x00, 0xd8]), None); // 不成對的代理字元
        assert_eq!(decode_task_xml(&[]), None);
    }

    /// 開機排程只接受 Program Files 內的安裝位置，因此 Windows 安裝檔必須是 perMachine；
    /// 改回 currentUser（%LOCALAPPDATA%）會讓「開機自動啟動」永遠被拒絕。
    #[test]
    fn windows_installer_installs_per_machine() {
        let cfg: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            cfg["bundle"]["windows"]["nsis"]["installMode"],
            "perMachine"
        );
    }
}
