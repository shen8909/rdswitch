//! macOS 伺服器切換服務的介面端：安裝與管理 root 小工具，以及切換時呼叫它（docs/adr/0001）。
//!
//! 這裡的程式都以一般使用者身分執行，不可信也不需要被信任：能不能切換由 root 小工具依它自己的
//! 核准清單決定，這裡的檢查只是為了先說明原因、少問一次密碼。
//!
//! 分層：
//! - 純邏輯：`model`（狀態與清單檢視）、`reply`（小工具的輸出）、`messages`（錯誤訊息）、
//!   `script`（交給 root 執行的腳本）
//! - 流程：`usecase`
//! - 抽象：`host`；實作在 `system`，只有 macOS 使用
//! - 命令（Controller）：`commands`

pub mod commands;
mod host;
mod messages;
mod model;
mod reply;
mod script;
// Linux 也編譯它來檢查與測試；實際只在 macOS 使用
#[cfg(any(target_os = "macos", all(test, unix)))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod system;
mod usecase;

use crate::profiles::Profile;
use crate::settings;
use host::Preference;
use usecase::Passwordless;

/// 使用者的選擇，存在 settings.json：是否使用（預設關閉），以及是否已經主動顯示過安裝畫面。
struct SavedPreference;

impl Preference for SavedPreference {
    /// 設定檔損毀或讀不到時視為關閉。
    fn enabled(&self) -> bool {
        settings::load().unwrap_or_default().passwordless
    }

    fn set_enabled(&self, on: bool) -> Result<(), String> {
        settings::update(|s| s.passwordless = on)
    }

    /// 設定檔損毀或讀不到時視為顯示過：那時也記不下來，會每次開啟都跳出來。
    fn offered(&self) -> bool {
        settings::load().map_or(true, |s| s.passwordless_offered)
    }

    fn set_offered(&self) -> Result<(), String> {
        settings::update(|s| s.passwordless_offered = true)
    }
}

/// 以這台電腦的實作執行 `f`；macOS 以外的平台一律回傳錯誤。
#[cfg(target_os = "macos")]
fn with_system<T>(f: impl FnOnce(&Passwordless) -> Result<T, String>) -> Result<T, String> {
    f(&Passwordless {
        facts: &system::System,
        root: &system::System,
        preference: &SavedPreference,
        audit: &crate::logging::Global,
        pause: &crate::machelper::system::Clock,
    })
}

#[cfg(not(target_os = "macos"))]
fn with_system<T>(_: impl FnOnce(&Passwordless) -> Result<T, String>) -> Result<T, String> {
    Err(crate::i18n::tr("helper.unsupported"))
}

/// 使用者是否開啟了伺服器切換服務（不代表小工具可以使用，見 `ready`）。
pub fn enabled() -> bool {
    cfg!(target_os = "macos") && SavedPreference.enabled()
}

/// 已開啟，而且小工具可以使用。
pub fn ready() -> bool {
    enabled() && with_system(|p| Ok(p.ready())).unwrap_or(false)
}

/// 以 root 小工具切換。`synced` 回報使用者的設定檔是否已經是新的內容（只影響畫面何時更新）。
pub fn switch_to(p: &Profile, synced: &dyn Fn() -> bool) -> Result<(), String> {
    with_system(|passwordless| passwordless.switch(p, synced))
}
