//! 流程對外部資源的抽象；真正的實作見 `system`，測試以假的實作代替。

use super::script::Operation;
use crate::machelper::approved::ApprovedList;
use crate::machelper::fault::Fault;
use crate::machelper::ports::AppTrust;
use crate::machelper::request::Uid;
use crate::machelper::server::ServerId;
use std::io;

/// 查詢目前的狀態。不改變任何東西，也不需要授權。
pub trait Facts {
    /// 執行本程式的使用者；不是一般使用者帳號（例如 root）時為 `None`。
    fn user(&self) -> Option<Uid>;
    /// RustDesk 是否安裝成系統服務。
    fn service_installed(&self) -> bool;
    /// root 擁有的核准清單；沒有安裝時錯誤代碼是 `NotInstalled`。
    fn approved(&self) -> Result<ApprovedList, Fault>;
    /// 已安裝的小工具的內容；沒有安裝時為 `None`。一般使用者可以更改它，或無法確認時是錯誤。
    fn installed_helper(&self) -> io::Result<Option<Vec<u8>>>;
    /// sudoers 規則檔是否存在（內容只有 root 讀得到）。
    fn rule_exists(&self) -> bool;
    /// 這份 App 附帶的小工具的內容；沒有附帶（例如開發版）時為 `None`。
    fn packaged_helper(&self) -> io::Result<Option<Vec<u8>>>;
    /// 安裝在 /Applications 的 RustDesk 是不是官方簽署的。
    fn rustdesk_trust(&self) -> io::Result<AppTrust>;
}

/// 小工具的執行結果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ran {
    pub stdout: String,
    pub stderr: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SwitchError {
    /// 沒有在時限內結束。小工具不受 sudo 影響，仍可能做完，所以結果不明。
    TimedOut,
    /// sudo 無法啟動，什麼都沒有做。
    Start(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AdminError {
    /// 使用者沒有授權，什麼都沒有做。
    Cancelled,
    /// 還沒要求授權就失敗。
    Start(String),
    /// root 腳本中途結束；`code` 是它的結束碼（見 `script`）。
    Failed { code: Option<i32>, stderr: String },
}

/// 請 root 小工具做事。
pub trait Privileged {
    /// 切換到核准清單內的伺服器，不詢問密碼。結束碼不可靠（sudo 本身失敗也是 1），以輸出為準。
    fn switch(&self, id: &ServerId) -> Result<Ran, SwitchError>;
    /// 要求一次管理員授權，依序執行 `operations`；某一項失敗就不再繼續。
    /// 回傳每一項的輸出，各占一行。`helper` 是要由 root 先安置並核對的小工具；
    /// `None` 代表使用已安裝的那一份。
    fn manage(
        &self,
        operations: &[Operation],
        helper: Option<&[u8]>,
        prompt: &str,
    ) -> Result<String, AdminError>;
}

/// 使用者的選擇。
pub trait Preference {
    /// 是否使用伺服器切換服務。
    fn enabled(&self) -> bool;
    fn set_enabled(&self, on: bool) -> Result<(), String>;
    /// 是否已經主動顯示過安裝畫面。
    fn offered(&self) -> bool;
    fn set_offered(&self) -> Result<(), String>;
}
