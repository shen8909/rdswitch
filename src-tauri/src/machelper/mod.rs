//! macOS 伺服器切換服務：root 小工具 `rdswitch-helper` 的核心（設計與取捨見 docs/adr/0001）。
//!
//! RustDesk 裝成系統服務時，要改 root 擁有的設定檔並重新啟動服務才能切換。小工具以 root 執行，
//! 由 sudoers 規則讓一位使用者呼叫而不詢問密碼，但那條規則只允許「不帶任何參數」的呼叫：
//! - 不帶參數 = 切換：stdin 只收一個伺服器 ID，而且必須在 root 擁有的核准清單內。
//! - 帶參數 = 安裝、核准、移除、解除安裝：規則不涵蓋，一律需要管理員授權。
//!
//! 小工具不執行 RustDesk，也不寫入任何一般使用者可寫的路徑。重新啟動服務會讓 launchd 以 root
//! 執行 RustDesk，所以停止服務之前先確認它是官方簽署的。stdin、核准清單、設定檔與環境變數
//! 都視為不可信。
//!
//! 分層：
//! - 純邏輯：`server`、`approved`、`config`、`request`、`report`
//! - 流程：`switch`（切換與還原）、`admin`（安裝與核准）、`cli`（分派與稽核）
//! - 抽象：`ports`；實作只在 Unix 編譯：`rootfs`（檔案）、`auditfile`（稽核檔）、
//!   `system`（行程隔離、launchctl、codesign、visudo、syslog）
//!
//! 這個模組同時被兩個 crate 編譯：主程式的 lib（介面用到的型別與查詢，以及測試），以及 `helper/main.rs`
//! （以 `#[path]` 引入，讓 root 執行的程式不連結 Tauri／WebKit）。後者的巢狀模組要能找到檔案，
//! 所以這裡用 `mod.rs`；對外只能依賴 `crate::validate`、`crate::tomledit` 與 `crate::logging`
//! 的輪替功能（它另外需要 `crate::platform` 的 `filelock`、`securefs`）。

pub mod admin;
pub mod approved;
#[cfg(unix)]
pub mod auditfile;
pub mod cli;
pub mod config;
pub mod fault;
pub mod ports;
pub mod report;
pub mod request;
#[cfg(unix)]
pub mod rootfs;
pub mod server;
pub mod switch;
#[cfg(unix)]
pub mod system;
#[cfg(test)]
pub(crate) mod testkit;

/// 固定路徑。macOS 的 `/etc` 與 `/var` 是指向 `/private` 的 symlink，而檔案層不跟隨任何
/// symlink，所以一律寫實際路徑。
pub mod paths {
    /// 小工具本體（root:wheel 0755）。
    pub const HELPER: &str = "/Library/PrivilegedHelperTools/rdswitch-helper";
    /// 安裝來源：管理員授權的安裝腳本先把小工具複製到這裡（root 擁有）再執行，
    /// 小工具不從使用者可寫的 App 路徑讀取自己。
    pub const HELPER_STAGED: &str = "/Library/PrivilegedHelperTools/rdswitch-helper.new";
    /// 小工具的資料夾（0755）：核准清單、鎖定檔、備份。
    pub const DATA_DIR: &str = "/Library/Application Support/rdswitch";
    /// 核准清單（0644，介面可讀）。
    pub const APPROVED: &str = "/Library/Application Support/rdswitch/approved.json";
    /// 避免同時執行的鎖定檔（0600，一般使用者無法開啟來佔住鎖）。
    pub const LOCK: &str = "/Library/Application Support/rdswitch/lock";
    /// root 設定檔的備份（0700；設定檔可能含敏感選項，不讓一般使用者讀取）。
    pub const BACKUP_DIR: &str = "/Library/Application Support/rdswitch/backups";
    /// 稽核紀錄（0700）。解除安裝後仍保留，否則解除安裝就能清掉紀錄。
    pub const LOG_DIR: &str = "/Library/Application Support/rdswitch/logs";
    /// 稽核紀錄的保留設定（可省略；格式同主程式的 logging.json）。
    pub const LOG_CONFIG: &str = "/Library/Application Support/rdswitch/logs/logging.json";
    /// sudoers 規則檔（0440）。
    pub const SUDOERS: &str = "/private/etc/sudoers.d/rdswitch";
    /// RustDesk 服務以 root 執行時使用的設定檔。
    pub const ROOT_CONFIG: &str =
        "/private/var/root/Library/Preferences/com.carriez.RustDesk/RustDesk2.toml";
    /// RustDesk 的服務與代理程式都從這個 App 執行；admin 群組可以替換它，所以要檢查簽章。
    pub const RUSTDESK_APP: &str = "/Applications/RustDesk.app";
    /// RustDesk 的系統服務（system domain）。
    pub const SERVICE_PLIST: &str = "/Library/LaunchDaemons/com.carriez.RustDesk_service.plist";
    /// RustDesk 的使用者代理程式 `--server`（gui/<uid> domain）。
    pub const AGENT_PLIST: &str = "/Library/LaunchAgents/com.carriez.RustDesk_server.plist";

    pub const DATA_DIR_MODE: u32 = 0o755;
    /// 只有 root 能進入的資料夾。
    pub const PRIVATE_DIR_MODE: u32 = 0o700;
}
