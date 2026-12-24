//! 小工具對外部資源的抽象（檔案、launchd、visudo、時間、日誌）。
//!
//! 流程只依賴這些介面，所以在 Windows 也能以假的實作測試，包含每一步失敗時的還原行為。

use super::request::Uid;
use std::fmt;
use std::io;
use std::path::Path;
use std::time::Duration;

/// 持有期間保有鎖；丟棄時釋放。
pub trait Held {}

/// root 擁有的檔案。路徑一律是絕對路徑。
///
/// 實作必須保證：路徑上每一層與檔案本身都由 root 擁有、群組與其他人不可寫，且不跟隨任何
/// symlink；任何一項不符就回傳錯誤（fail closed）。
pub trait RootFiles {
    /// 讀取一般檔案；不存在回傳 `None`，超過 `max` 位元組視為錯誤。
    fn read(&self, path: &str, max: u64) -> io::Result<Option<Vec<u8>>>;
    /// 原子寫入：先寫同資料夾的暫存檔並同步到磁碟，再取代正式檔案。
    fn write(&self, path: &str, data: &[u8], mode: u32) -> io::Result<()>;
    /// 刪除檔案；不存在視為成功。
    fn remove(&self, path: &str) -> io::Result<()>;
    /// 資料夾內的名稱（順序不固定）。
    fn list(&self, dir: &str) -> io::Result<Vec<String>>;
    /// 取得獨占鎖，不等待；已被佔用時回傳 `ErrorKind::WouldBlock`。
    fn lock(&self, path: &str) -> io::Result<Box<dyn Held>>;
}

/// 安裝與解除安裝另外需要的操作；切換流程拿不到這些能力。
pub trait InstallFiles: RootFiles {
    /// 確保資料夾存在，並設定擁有者與權限。上一層必須已存在。
    fn ensure_dir(&self, path: &str, mode: u32) -> io::Result<()>;
    /// 刪除空的資料夾；不存在視為成功。
    fn remove_dir(&self, path: &str) -> io::Result<()>;
    /// 同 `write`，但在取代正式檔案之前先以 `check` 檢查暫存檔；檢查失敗就不取代。
    fn write_checked(
        &self,
        path: &str,
        data: &[u8],
        mode: u32,
        check: &dyn Fn(&Path) -> io::Result<()>,
    ) -> io::Result<()>;
}

/// launchd 的 domain。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Domain {
    System,
    Gui(Uid),
}

impl fmt::Display for Domain {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::System => f.write_str("system"),
            Self::Gui(uid) => write!(f, "gui/{uid}"),
        }
    }
}

/// 一個 launchd 工作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Job {
    pub domain: Domain,
    pub label: &'static str,
    pub plist: &'static str,
}

impl Job {
    /// `launchctl print` 使用的名稱，例如 `gui/501/<label>`。
    pub fn target(&self) -> String {
        format!("{}/{}", self.domain, self.label)
    }
}

pub trait Launchd {
    /// 工作是否已載入；無法判斷時回傳錯誤，不可猜測。
    fn is_loaded(&self, job: &Job) -> io::Result<bool>;
    fn bootout(&self, job: &Job) -> io::Result<()>;
    fn bootstrap(&self, job: &Job) -> io::Result<()>;
}

/// RustDesk App 的簽章檢查結果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AppTrust {
    /// 簽章有效，而且是官方簽署的。
    Official,
    /// 簽章有效，但不是官方簽署的。
    NotOfficial,
    /// 沒有簽章、內容被改過，或 App 不存在。
    Invalid,
}

pub trait AppVerifier {
    /// 檢查 `app` 是否為官方簽署且未被修改的 RustDesk；無法檢查時回傳錯誤，不可猜測。
    fn verify(&self, app: &str) -> io::Result<AppTrust>;
}

pub trait SudoersCheck {
    /// 語法檢查（`visudo -cf`）；不通過就回傳錯誤。
    fn check(&self, file: &Path) -> io::Result<()>;
}

pub trait Pause {
    fn pause(&self, d: Duration);
}

/// 時間與隨機成分（備份檔名、稽核紀錄）。
pub trait Stamp {
    fn unix_secs(&self) -> u64;
    /// 目前時間，UTC、RFC 3339。
    fn utc_text(&self) -> String;
    fn nonce(&self) -> io::Result<u64>;
}

/// 稽核紀錄分成兩組檔案，各有容量上限。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Trail {
    /// 真正開始執行的操作。
    Operations,
    /// 被拒絕、沒有改變任何東西的呼叫。不必輸入密碼的呼叫者可以大量製造這種紀錄，
    /// 分開存放才不會把上面那組擠掉。
    Denied,
}

pub trait Audit {
    /// 寫入一筆稽核紀錄（單行 JSON）。寫入失敗不可影響主要功能。
    fn record(&self, trail: Trail, line: &str);
}
