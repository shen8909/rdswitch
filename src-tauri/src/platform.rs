//! 平台設定適配層：所有「作業系統不同」的知識都集中在這個檔案，
//! 其餘模組不得自行判斷作業系統。

use self::bounded::RunError;
#[cfg(windows)]
use crate::account::{self, Lookup, Relation};
use crate::account::{Issue, Status};
#[cfg(windows)]
use crate::autostart::TaskStatus;
use crate::elevate;
use crate::i18n::{tr, trf};
use crate::switch::{self, ReadError};
#[cfg(unix)]
use crate::trust;
use std::collections::HashMap;
use std::env;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use service::ServiceState;

mod bounded;
pub mod filelock;
// 除了讀取 /proc 的部分，所有平台都編譯以便測試；實際只在 Linux 使用
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
mod linuxgui;
#[cfg(all(unix, not(target_os = "macos")))]
mod linuxupdate;
// Linux 也編譯它來測試由 root 執行的腳本；實際只在 macOS 使用
#[cfg(any(target_os = "macos", all(test, unix)))]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macupdate;
#[cfg(unix)]
mod rootstep;
pub mod securefs;
mod service;
#[cfg(windows)]
mod winaccount;
#[cfg(windows)]
mod winacl;
#[cfg(windows)]
mod winadminfile;
#[cfg(windows)]
mod windll;
#[cfg(windows)]
mod winexetrust;
#[cfg(windows)]
mod winimpersonate;
#[cfg(windows)]
mod wininstall;
#[cfg(windows)]
mod winlaunch;
#[cfg(windows)]
mod winproc;
#[cfg(windows)]
mod winreg;
#[cfg(windows)]
mod winservice;
#[cfg(windows)]
mod winuninstall;
#[cfg(windows)]
mod winupdate;
#[cfg(windows)]
mod winwebdata;
#[cfg(windows)]
mod winwebview;

pub const CONFIG_NAME: &str = "RustDesk2.toml";

/// 作業系統內建工具（查詢行程、排程工作等）的時限。
const TOOL_LIMIT: Duration = Duration::from_secs(10);
/// 單次 `rustdesk --option` 的時限。正常不到一秒；留時間給剛開機、防毒軟體掃描等較慢的情況。
const RUSTDESK_LIMIT: Duration = Duration::from_secs(15);
/// 等其他行程變更設定的時限：足夠一次正常的切換；更久都沒做完就回報，由使用者決定何時再試。
const OTHERS_LIMIT: Duration = Duration::from_secs(15);
/// 等待使用者在系統的密碼或授權視窗回應的時限。
const AUTHORIZATION_LIMIT: Duration = Duration::from_secs(5 * 60);

/// 建立子行程指令；Windows 下不彈出主控台視窗。路徑原樣傳遞，不經過有損的文字轉換，
/// 確保執行的就是先前檢查過的那個檔案。
#[allow(unused_mut)]
fn command(program: impl AsRef<std::ffi::OsStr>) -> Command {
    let mut c = Command::new(program);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        c.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    c
}

fn env_path(key: &str) -> PathBuf {
    env::var_os(key).map(PathBuf::from).unwrap_or_default()
}

fn home() -> PathBuf {
    let key = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    env_path(key)
}

fn xdg_config() -> PathBuf {
    match env::var_os("XDG_CONFIG_HOME") {
        Some(v) if !v.is_empty() => PathBuf::from(v),
        _ => home().join(".config"),
    }
}

/// 目前使用者的 RustDesk 設定目錄（GUI 使用）。
pub fn user_config_dir() -> PathBuf {
    if cfg!(windows) {
        env_path("APPDATA").join("RustDesk").join("config")
    } else if cfg!(target_os = "macos") {
        home().join("Library/Preferences/com.carriez.RustDesk")
    } else {
        xdg_config().join("rustdesk")
    }
}

/// RustDesk 背景服務的設定目錄（需系統管理員/root 才能寫入）。
pub fn service_config_dir() -> PathBuf {
    #[cfg(windows)]
    {
        windows_dir().join("ServiceProfiles/LocalService/AppData/Roaming/RustDesk/config")
    }
    #[cfg(not(windows))]
    {
        if cfg!(target_os = "macos") {
            PathBuf::from("/var/root/Library/Preferences/com.carriez.RustDesk")
        } else {
            PathBuf::from(LINUX_ROOT_HOME).join(".config/rustdesk")
        }
    }
}

/// Windows 資料夾。由 SHGetKnownFolderPath 取得，不使用可被使用者在 HKCU\Environment
/// 覆寫的環境變數 SystemRoot（以管理員身分讀取的服務設定路徑不可受一般使用者影響）。
/// 查詢失敗時退回固定的 `C:\Windows`（同樣不受使用者控制）。
#[cfg(windows)]
fn windows_dir() -> PathBuf {
    known_folder(&FOLDERID_WINDOWS).unwrap_or_else(|_| PathBuf::from(r"C:\Windows"))
}

/// Linux 上 root 的家目錄。提權腳本把 HOME 固定成它（見 elevate.rs），
/// 服務設定的位置也由它推導，兩者必須一致。
const LINUX_ROOT_HOME: &str = "/root";

/// 本工具自己的資料目錄（profiles、設定、備份）。
pub fn app_data_dir() -> PathBuf {
    if cfg!(windows) {
        env_path("APPDATA").join("rdswitch")
    } else if cfg!(target_os = "macos") {
        home().join("Library/Application Support/rdswitch")
    } else {
        xdg_config().join("rdswitch")
    }
}

/// 日誌資料夾，以及是否要以嚴格模式檢查路徑（提權執行時）。
///
/// Windows 版一律以管理員身分執行（manifest），固定使用 `<Windows>\Logs\rdswitch`
/// （一般使用者只能讀取）；Unix 以 root 執行時用系統日誌資料夾，否則用自己的資料目錄。
pub fn log_dir() -> (PathBuf, bool) {
    #[cfg(windows)]
    {
        (windows_dir().join("Logs").join("rdswitch"), true)
    }
    #[cfg(not(windows))]
    {
        // 權限不明時視為提升：改用系統資料夾並做嚴格檢查
        if !elevation().requires_strict_checks() {
            (app_data_dir().join("logs"), false)
        } else if cfg!(target_os = "macos") {
            (PathBuf::from("/Library/Logs/rdswitch"), true)
        } else {
            (PathBuf::from("/var/log/rdswitch"), true)
        }
    }
}

/// 持有中的操作鎖；`None` 代表這個環境無法上鎖，且不影響其他使用者。
pub type OperationLock = Option<filelock::Held<filelock::FileLock>>;

/// Linux 上 root 的家目錄可被其他人讀取時，改用這個檔案上鎖（只有 root 能在 `/run` 建立檔案）。
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
const ROOT_LOCK_FILE: &str = "/run/rdswitch.lock";

/// 取得「變更設定」的跨行程鎖，在有限的時間內等待；丟棄回傳值時釋放。
///
/// 具有管理員權限時由全機共用，無法上鎖就拒絕操作。沒有權限時（一般的 Unix 使用者；停用 UAC 的
/// Windows 一般帳號）只會變更自己的設定，改用自己的資料夾，無法上鎖時記錄後照常執行；
/// Linux 的服務設定由提權腳本另外上鎖。
pub fn hold_operation_lock() -> Result<OperationLock, String> {
    // 測試不可寫進真實的系統資料夾
    if cfg!(test) {
        return Ok(None);
    }
    let strict = elevation().requires_strict_checks();
    let (path, held) = lock_operations(strict, OTHERS_LIMIT);
    operation_lock_result(held, &path, strict, |m| crate::logging::warn("platform", m))
}

/// 同 `hold_operation_lock`，但不等待：供可以延後的工作使用。其他行程正持有是正常情況，不留警告。
pub fn try_operation_lock() -> Option<OperationLock> {
    // 測試不可寫進真實的系統資料夾
    if cfg!(test) {
        return Some(None);
    }
    let strict = elevation().requires_strict_checks();
    let (path, held) = lock_operations(strict, Duration::ZERO);
    if matches!(held, Err(filelock::LockError::Busy)) {
        return None;
    }
    operation_lock_result(held, &path, strict, |m| crate::logging::warn("platform", m)).ok()
}

/// 開啟並取得操作鎖，最多等 `limit`；路徑見 `open_operation_lock`。
fn lock_operations(
    strict: bool,
    limit: Duration,
) -> (
    PathBuf,
    Result<filelock::Held<filelock::FileLock>, filelock::LockError>,
) {
    let (path, lock) = open_operation_lock(strict);
    let held = lock
        .map_err(filelock::LockError::from)
        .and_then(|lock| filelock::hold(lock, limit));
    (path, held)
}

/// 取得自己的設定檔（profile、最愛、語言）的鎖：同一個帳號可能同時有兩個工作階段，
/// 兩邊各自讀出、修改、寫回時，後寫的會蓋掉先寫的。檔案都以原子方式取代，沒有鎖也不會損毀，
/// 所以等不到或開不了時記錄後照常執行。
pub fn hold_preferences_lock() -> OperationLock {
    const LIMIT: Duration = Duration::from_secs(2);
    // 測試不可寫進真實的資料夾
    if cfg!(test) {
        return None;
    }
    let dir = app_data_dir().join("lock");
    let strict = elevation().requires_strict_checks();
    filelock::open_preferences(&dir, strict)
        .map_err(filelock::LockError::from)
        .and_then(|lock| filelock::hold(lock, LIMIT))
        .inspect_err(|e| {
            let message = format!("無法取得個人設定的鎖，照常執行（{}）：{e}", dir.display());
            crate::logging::warn("platform", &message);
        })
        .ok()
}

/// Windows 的鎖檔所在資料夾，位於 `<Windows>\Logs`。安裝與解除安裝程式也使用同一個鎖
/// （windows/operation-lock.nsh），並在解除安裝後移除它。
#[cfg(windows)]
const OPERATION_LOCK_DIR: &str = "rdswitch-lock";

/// 開啟操作鎖；路徑供錯誤訊息使用，是可以放心刪除重建的那一個。
fn open_operation_lock(strict: bool) -> (PathBuf, std::io::Result<filelock::FileLock>) {
    if !strict {
        let dir = app_data_dir().join("lock");
        let lock = filelock::open_own(&dir, false);
        return (dir, lock);
    }
    #[cfg(windows)]
    {
        let dir = windows_dir().join("Logs").join(OPERATION_LOCK_DIR);
        let lock = filelock::open_shared(&dir);
        (dir, lock)
    }
    #[cfg(target_os = "macos")]
    {
        let (dir, strict) = log_dir();
        let lock = filelock::open_own(&dir, strict);
        (dir.join(filelock::OPERATION_LOCK), lock)
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let file = PathBuf::from(ROOT_LOCK_FILE);
        let lock = filelock::open_shared(std::path::Path::new(LINUX_ROOT_HOME), &file);
        (file, lock)
    }
}

/// 無法使用全機的操作鎖時的錯誤：指出是哪個位置，以及如何修復。
pub fn operation_lock_error(path: &str, reason: &str) -> String {
    trf("err.operation_lock", &[("path", path), ("err", reason)])
}

/// 不能取得鎖時一定留下原因與位置；操作紀錄只記得到被拒絕，由呼叫端寫（見 `Gate::run`）。
fn operation_lock_result<T>(
    lock: Result<T, filelock::LockError>,
    path: &std::path::Path,
    strict: bool,
    warn: impl FnOnce(&str),
) -> Result<Option<T>, String> {
    let e = match lock {
        Ok(held) => return Ok(Some(held)),
        Err(e) => e,
    };
    let path = path.display().to_string();
    let (outcome, result) = match &e {
        filelock::LockError::Busy => ("拒絕這個操作", Err(tr("err.operation_busy"))),
        filelock::LockError::Io(e) if strict => (
            "拒絕這個操作",
            Err(operation_lock_error(&path, &e.to_string())),
        ),
        filelock::LockError::Io(_) => ("照常執行", Ok(None)),
    };
    warn(&format!("無法取得操作鎖，{outcome}（{path}）：{e}"));
    result
}

/// 操作紀錄用的作業系統帳號：Windows 為 `DOMAIN\user`，Unix 為 `uid:N`。
/// 取不到時為 `unknown`（不退回可被竄改的環境變數）。
pub fn account_label() -> String {
    #[cfg(windows)]
    {
        current_account().unwrap_or_else(|_| "unknown".into())
    }
    #[cfg(unix)]
    {
        // SAFETY: getuid 不接受參數、不會失敗，也沒有副作用。
        format!("uid:{}", unsafe { libc::getuid() })
    }
}

/// 操作紀錄用的「登入這個工作階段的帳號」（`DOMAIN\user`），可能與執行本程式的帳號不同。
/// 查不到時為 `unknown`。其他平台不會以 UAC 換成另一個帳號，沒有這個欄位。
pub fn session_account_label() -> Option<String> {
    #[cfg(windows)]
    {
        Some(winaccount::session_account_name().unwrap_or_else(|_| "unknown".into()))
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 執行本程式的帳號不是（或無法確認是）登入者時的原因。此時「每個帳號各自一份」的設定
/// （`user_config_dir`、開機排程）屬於別人，不可代表登入者變更。
///
/// 執行操作前使用：會等待查詢完成，不可在主執行緒呼叫。畫面請用 `account_status`。
/// 等到時限仍沒有結果就當成無法確認，讓使用者看到原因，也不會一直占住操作閘門。
pub fn account_issue() -> Option<Issue> {
    #[cfg(windows)]
    {
        ACCOUNT
            .get(TOOL_LIMIT)
            .unwrap_or_else(|| Relation::Unknown("the account lookup timed out".into()))
            .issue(elevation().requires_strict_checks())
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 同 `account_issue`，供畫面顯示：只稍微等待，還沒有結果時是 `Pending`，完成後由
/// `watch_account` 通知。不可在主執行緒呼叫。
pub fn account_status() -> Status {
    #[cfg(windows)]
    {
        /// 平常不到一秒；網域控制站沒有回應時，視窗不可跟著等。
        const LIMIT: Duration = Duration::from_secs(1);
        ACCOUNT.get(LIMIT).map_or(Status::Pending, |r| {
            Status::Known(r.issue(elevation().requires_strict_checks()))
        })
    }
    #[cfg(not(windows))]
    {
        Status::Known(None)
    }
}

/// 設定帳號的查詢結果晚到時的通知；在背景執行緒呼叫 `on_change`。
#[allow(unused_variables)]
pub fn watch_account(on_change: impl Fn() + Send + Sync + 'static) {
    #[cfg(windows)]
    ACCOUNT.on_change(on_change);
}

#[cfg(windows)]
static ACCOUNT: std::sync::LazyLock<std::sync::Arc<Lookup>> = std::sync::LazyLock::new(|| {
    Lookup::new(|| {
        static PROBLEMS: crate::logging::OnChange = crate::logging::OnChange::new();
        let relation: Relation = account::relation(&winaccount::CurrentSession);
        PROBLEMS.observe(relation.log_message(), |m| {
            crate::logging::warn("platform", m);
        });
        relation
    })
});

/// 系統的顯示語言（語系字串，如 `zh-TW`、`ja-JP`、`en_US.UTF-8`）；偵測不到回傳空字串。
pub fn system_locale() -> String {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        extern "system" {
            fn GetUserDefaultUILanguage() -> u16;
            fn LCIDToLocaleName(locale: u32, name: *mut u16, cch: i32, flags: u32) -> i32;
        }
        let mut buf = [0u16; 85];
        // SAFETY: 兩個都是無副作用的唯讀系統呼叫；buf 長度與傳入的 cch 一致。
        let n = unsafe {
            LCIDToLocaleName(
                GetUserDefaultUILanguage() as u32,
                buf.as_mut_ptr(),
                buf.len() as i32,
                0,
            )
        };
        if n > 1 {
            return String::from_utf16_lossy(&buf[..n as usize - 1]);
        }
        String::new()
    }
    #[cfg(not(windows))]
    {
        #[cfg(target_os = "macos")]
        if let Ok(o) = bounded::output(
            command("defaults").args(["read", "-g", "AppleLanguages"]),
            TOOL_LIMIT,
        ) {
            // 輸出形如 ( "zh-Hant-TW", "en-TW" )，取第一個引號內的字串
            let text = String::from_utf8_lossy(&o.stdout).to_string();
            if let Some(first) = text.split('"').nth(1) {
                return first.to_string();
            }
        }
        for k in ["LC_ALL", "LC_MESSAGES", "LANG"] {
            if let Ok(v) = env::var(k) {
                if !v.is_empty() {
                    return v;
                }
            }
        }
        String::new()
    }
}

/// 本行程是否具有系統管理員/root 權限。查不到時是 `Unknown`，刻意不折成 true 或 false：
/// 「能不能執行需要管理員的操作」與「要不要做嚴格檢查」的安全方向相反，
/// 呼叫端必須選用下面其中一個方法，各自往較嚴格的方向走。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Elevation {
    Elevated,
    Standard,
    Unknown,
}

impl Elevation {
    fn from_query(query: std::io::Result<bool>) -> Self {
        match query {
            Ok(true) => Self::Elevated,
            Ok(false) => Self::Standard,
            Err(e) => {
                crate::logging::warn(
                    "platform",
                    &format!("無法查詢本程式的權限狀態，改採較嚴格的處理：{e}"),
                );
                Self::Unknown
            }
        }
    }

    /// 可否執行需要系統管理員/root 的操作：確定已提升才可以。
    pub fn allows_admin_operations(self) -> bool {
        self == Self::Elevated
    }

    /// 是否要以「可能握有高權限」的標準做嚴格檢查：除非確定未提升，否則一律要。
    pub fn requires_strict_checks(self) -> bool {
        self != Self::Standard
    }
}

pub fn elevation() -> Elevation {
    #[cfg(windows)]
    {
        Elevation::from_query(winproc::current_process_is_elevated())
    }
    #[cfg(unix)]
    {
        // 直接問核心，不呼叫外部的 `id`（避免 PATH 被換成假的 id 而誤判權限）
        // SAFETY: geteuid 不接受參數、不會失敗，也沒有副作用。
        Elevation::from_query(Ok(unsafe { libc::geteuid() } == 0))
    }
}

/// Windows：本程式的安裝位置可能被非系統管理員更改時，說明原因並結束程式（見 `wininstall`）。
/// 其他平台平常不以 root 執行，不檢查。`download_page`：說明中附上的下載網址，沒有時是空字串。
#[cfg_attr(not(windows), allow(unused_variables))]
pub fn refuse_unsafe_install(download_page: &str) {
    #[cfg(windows)]
    wininstall::enforce(download_page);
}

/// Windows：由解除安裝程式以 `--remove-data` 執行時，移除 WebView2 留下的資料夾並回傳結束碼
/// （見 `winuninstall`）；其他情況回傳 `None`，照常啟動。`args` 是不含程式名稱的命令列。
pub fn remove_data_if_asked(args: impl Iterator<Item = std::ffi::OsString>) -> Option<i32> {
    #[cfg(windows)]
    {
        winuninstall::run(args)
    }
    #[cfg(not(windows))]
    {
        let _ = args;
        None
    }
}

/// Windows：以系統管理員權限執行時，指定只有系統管理員能更改的全機版 WebView2 與使用者資料夾；
/// 沒有可以安全使用的版本或資料夾時，說明原因並結束程式（見 `winwebview`）。必須在建立視窗之前呼叫。
/// 回傳建立視窗時要指定的使用者資料夾，`None` 代表使用預設的位置。
pub fn secure_webview() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        winwebview::enforce()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// RustDesk 在 Windows 的實際安裝路徑：優先讀服務登錄的 ImagePath（使用者可能裝在 D: 等非預設位置）。
/// 只負責尋找；安裝位置可能讓一般使用者寫入，執行前必須經過 `winexetrust::verify`。
#[cfg(windows)]
fn windows_rustdesk_exe() -> Option<PathBuf> {
    let value = windows_service_image_path().ok()?;
    let p = PathBuf::from(exe_from_service_image_path(&value)?);
    p.exists().then_some(p)
}

/// RustDesk 服務登錄中的 ImagePath。
#[cfg(windows)]
fn windows_service_image_path() -> std::io::Result<String> {
    winreg::hklm_string(r"SYSTEM\CurrentControlSet\Services\RustDesk", "ImagePath")
}

/// 由讀取 ImagePath 的結果判斷服務是否存在。只有「不存在」才算沒有安裝；讀不到時視為已安裝，
/// 否則會改用只改設定檔的方式切換，對執行中的服務沒有作用。
#[cfg(windows)]
fn service_exists(image_path: std::io::Result<String>) -> bool {
    !matches!(image_path, Err(e) if e.kind() == std::io::ErrorKind::NotFound)
}

/// 由服務的 ImagePath（如 `"C:\Program Files\RustDesk\RustDesk.exe" --service`）取出執行檔路徑。
#[cfg(windows)]
fn exe_from_service_image_path(value: &str) -> Option<&str> {
    let value = value.trim();
    let path = match value.strip_prefix('"') {
        Some(rest) => rest.split('"').next()?,
        None => value.split(" --").next()?.trim(),
    };
    (!path.is_empty()).then_some(path)
}

/// 一個 RustDesk GUI 行程（不含 --service / --server 背景行程）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuiProcess {
    pid: String,
    /// 用來重新啟動同一個程式的執行檔。Windows 是作業系統回報的路徑；Linux 由 /proc 查出
    /// （AppImage 為映像檔本身），以 root 執行時不採信而為 `None`；macOS 的啟動方式固定，不需要。
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    exe: Option<PathBuf>,
    /// 是否以 `--tray` 啟動
    tray: bool,
}

impl GuiProcess {
    /// 由命令列判斷是不是 GUI；背景行程回傳 `None`。命令列可由啟動者任意填寫，
    /// 因此只用來辨識旗標，執行檔路徑要由呼叫端以作業系統的紀錄提供。
    fn from_command_line(pid: String, exe: Option<PathBuf>, cmd: &str) -> Option<Self> {
        (!is_background_command(cmd)).then(|| Self {
            pid,
            exe,
            tray: cmd.contains("--tray"),
        })
    }
}

fn is_background_command(cmd: &str) -> bool {
    cmd.contains("--service") || cmd.contains("--server")
}

/// 關閉 GUI 時的失敗。即使失敗，`stopped` 仍列出「已經被關掉」的行程，
/// 讓呼叫端能把它們重新啟動（失敗時還原資源）。
#[derive(Debug)]
pub struct StopFailed {
    pub stopped: Vec<GuiProcess>,
    pub message: String,
}

/// 等待 GUI 完全結束的上限與輪詢間隔。
const STOP_TIMEOUT: Duration = Duration::from_secs(8);
const STOP_POLL: Duration = Duration::from_millis(200);

/// 解析 `pgrep -xa` 的輸出為 (pid, 命令列)，排除 --service / --server 背景行程。
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))] // 只在 Linux 使用；保留讓所有平台都能測試
fn parse_gui_processes(pgrep_output: &str) -> Vec<(String, String)> {
    pgrep_output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (pid, cmd) = line.split_once(' ').unwrap_or((line, ""));
            (!pid.is_empty() && !is_background_command(cmd))
                .then(|| (pid.to_string(), cmd.to_string()))
        })
        .collect()
}

/// 行程的使用者身分。有效與實際使用者都要比對：只看有效使用者的話，
/// 一般使用者執行的 setuid 程式（有效使用者是 root）會被當成 root 自己的行程。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct UserIds {
    effective: u32,
    real: u32,
}

#[cfg(unix)]
impl UserIds {
    /// 本程式的身分；只有同一個使用者的 GUI 使用本程式要修改的設定檔。
    fn current() -> Self {
        // SAFETY: geteuid 與 getuid 不接受參數、不會失敗，也沒有副作用。
        let (effective, real) = unsafe { (libc::geteuid(), libc::getuid()) };
        Self { effective, real }
    }
}

/// 本程式是否以 root 執行；此時不可執行一般使用者能左右的檔案。
#[cfg(unix)]
fn runs_as_root() -> bool {
    UserIds::current().effective == 0
}

/// `pgrep` 的參數：名稱剛好是 rustdesk、且使用者身分是 `ids` 的行程（條件之間是「且」）。
/// 不限制使用者的話，會把同一台機器上其他人的 RustDesk 當成要關閉的對象。
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn pgrep_args(ids: UserIds) -> [String; 6] {
    [
        "-u".into(),
        ids.effective.to_string(),
        "-U".into(),
        ids.real.to_string(),
        "-xa".into(),
        "rustdesk".into(),
    ]
}

/// 取出一行的第一個欄位（以空白分隔）與其餘部分。
fn split_field(line: &str) -> Option<(&str, &str)> {
    let (field, rest) = line.trim().split_once(char::is_whitespace)?;
    Some((field, rest.trim()))
}

/// 解析 macOS `ps` 的輸出：只取使用者身分是 `ids`、且執行檔名剛好是 `exe_name` 的行程，
/// 並排除 --service / --server。`commands` 是 uid、ruid、pid、command 欄位，`executables` 是
/// pid、comm 欄位：command 是以空白串接的參數，無法分辨路徑中的空白，執行檔必須另外取得。
/// 只出現在其中一份的行程是在兩次查詢之間結束的，略過。
/// macOS 的 `pgrep -a` 不會輸出命令列（意思是「含祖先行程」），所以不能沿用 Linux 的 `pgrep -xa`。
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn parse_ps_gui_processes(
    commands: &str,
    executables: &str,
    exe_name: &str,
    ids: UserIds,
) -> Vec<(String, String)> {
    let exe_by_pid: HashMap<&str, &str> = executables.lines().filter_map(split_field).collect();
    commands
        .lines()
        .filter_map(|line| {
            let (effective, rest) = split_field(line)?;
            let (real, rest) = split_field(rest)?;
            if effective.parse() != Ok(ids.effective) || real.parse() != Ok(ids.real) {
                return None;
            }
            let (pid, cmd) = split_field(rest)?;
            let is_target = std::path::Path::new(exe_by_pid.get(pid)?)
                .file_name()
                .is_some_and(|n| n == exe_name);
            (is_target && !is_background_command(cmd)).then(|| (pid.to_string(), cmd.to_string()))
        })
        .collect()
}

/// 取出命令列的第一個詞；支援以雙引號包住含空白的路徑。命令列可由啟動者偽造：只在 Linux 上、
/// 不以 root 執行時，用來取出同一個使用者的 RustDesk 執行檔（見 `gui_processes`）。
#[cfg_attr(any(windows, target_os = "macos"), allow(dead_code))]
fn exe_from_command_line(cmd: &str) -> Option<String> {
    let cmd = cmd.trim();
    let exe = if let Some(rest) = cmd.strip_prefix('"') {
        rest.split('"').next()?
    } else {
        cmd.split_whitespace().next()?
    };
    (!exe.is_empty()).then(|| exe.to_string())
}

/// 逾時時只把「確定已經結束」的行程留在清單中：仍在執行的不能再重啟，否則會同時有兩個實例。
fn exited_only(stopped: Vec<GuiProcess>, still_running: &[GuiProcess]) -> Vec<GuiProcess> {
    stopped
        .into_iter()
        .filter(|s| !still_running.iter().any(|r| r.pid == s.pid))
        .collect()
}

#[cfg(windows)]
const GUI_IMAGE_NAME: &str = "rustdesk.exe";

/// 目前登入工作階段中，執行檔名為 `image_name` 的 GUI。背景服務跑在 session 0，不在範圍內；
/// 使用者工作階段裡的 `--server` 由命令列排除，否則以管理員身分執行時會誤殺它。
#[cfg(windows)]
fn windows_gui(image_name: &str) -> std::io::Result<Vec<(winproc::Process, GuiProcess)>> {
    let mut found = vec![];
    for p in winproc::in_current_session(image_name)? {
        let described = p.command_line().and_then(|cmd| {
            let exe = p.image_path()?;
            Ok(GuiProcess::from_command_line(
                p.pid().to_string(),
                Some(exe),
                &cmd,
            ))
        });
        match described {
            Ok(Some(gui)) => found.push((p, gui)),
            Ok(None) => {}
            // 正在結束的行程會查詢失敗，但還沒完全退出；等它退出，不可誤報成無法查詢
            Err(_) if p.exited_within(STOP_TIMEOUT)? => {}
            Err(e) => return Err(e),
        }
    }
    Ok(found)
}

/// 目前執行中的 GUI（不含 --service / --server）。查詢本身失敗回傳 Err，不可當成「沒有在執行」。
#[cfg(windows)]
fn running_gui() -> Result<Vec<GuiProcess>, String> {
    let running = windows_gui(GUI_IMAGE_NAME).map_err(|e| e.to_string())?;
    Ok(running.into_iter().map(|(_, gui)| gui).collect())
}

#[cfg(not(windows))]
fn running_gui() -> Result<Vec<GuiProcess>, String> {
    gui_processes()
}

/// 以 `ps` 列出所有行程的指定欄位（不含標題列、不截斷）。
/// 每個欄位各用一個 `-o`：BSD 的 ps 會把 `=` 之後的整串文字（含逗號）當成標題。
#[cfg(target_os = "macos")]
fn ps_columns(columns: &[&str]) -> Result<String, String> {
    let mut c = command("ps");
    c.arg("-axww");
    for column in columns {
        c.args(["-o", &format!("{column}=")]);
    }
    let out = bounded::output(&mut c, TOOL_LIMIT).map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// 執行中、屬於目前使用者的 GUI 行程。重新啟動時固定用 `open -a`，不需要執行檔路徑。
#[cfg(target_os = "macos")]
fn gui_processes() -> Result<Vec<GuiProcess>, String> {
    let commands = ps_columns(&["uid", "ruid", "pid", "command"])?;
    let executables = ps_columns(&["pid", "comm"])?;
    Ok(
        parse_ps_gui_processes(&commands, &executables, "RustDesk", UserIds::current())
            .into_iter()
            .filter_map(|(pid, cmd)| GuiProcess::from_command_line(pid, None, &cmd))
            .collect(),
    )
}

/// 執行中、屬於目前使用者的 GUI 行程，含可用來重新啟動的執行檔。
#[cfg(all(not(windows), not(target_os = "macos")))]
fn gui_processes() -> Result<Vec<GuiProcess>, String> {
    let mut pgrep = command("pgrep");
    pgrep.args(pgrep_args(UserIds::current()));
    let out = bounded::output(&mut pgrep, TOOL_LIMIT).map_err(|e| e.to_string())?;
    // pgrep 找不到行程時結束碼為 1（stdout 為空），屬於正常；其他結束碼才是查詢失敗
    if !out.status.success() && out.status.code() != Some(1) {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    Ok(parse_gui_processes(&String::from_utf8_lossy(&out.stdout))
        .into_iter()
        .filter_map(|(pid, cmd)| {
            // 以 root 執行時不採信行程自己的資料，重新啟動時也不會用到（見 linuxgui）
            let exe = if runs_as_root() {
                None
            } else {
                exe_from_command_line(&linuxgui::resolve_command_line(&pid, cmd.clone()))
                    .map(PathBuf::from)
            };
            GuiProcess::from_command_line(pid, exe, &cmd)
        })
        .collect())
}

/// 關閉 RustDesk GUI（不得動到 --service / --server 背景行程），並確認它真的結束了。
/// 回傳被關閉的 GUI；空陣列代表原本就沒有開著（之後不需要重啟）。
/// 無法關閉、或逾時仍在執行時回傳 `StopFailed`：此時不可繼續改設定檔，
/// 否則 RustDesk 結束時會把舊設定寫回去，造成「顯示已切換、實際沒生效」。
pub fn stop_gui() -> Result<Vec<GuiProcess>, StopFailed> {
    let fail = |stopped: Vec<GuiProcess>, err: String| StopFailed {
        message: trf("err.stop_gui_failed", &[("err", &err)]),
        stopped,
    };
    let stopped = request_gui_stop().map_err(|(s, e)| fail(s, e))?;
    if stopped.is_empty() {
        return Ok(stopped);
    }
    let deadline = Instant::now() + STOP_TIMEOUT;
    loop {
        match running_gui() {
            Ok(r) if r.is_empty() => return Ok(stopped),
            Ok(_) if Instant::now() < deadline => std::thread::sleep(STOP_POLL),
            Ok(still) => {
                return Err(StopFailed {
                    message: tr("err.stop_gui_timeout"),
                    stopped: exited_only(stopped, &still),
                })
            }
            Err(e) => return Err(fail(stopped, e)),
        }
    }
}

/// 送出關閉要求；回傳實際被要求關閉的行程。失敗時 Err 內仍帶有已關閉的部分。
#[cfg(windows)]
fn request_gui_stop() -> Result<Vec<GuiProcess>, (Vec<GuiProcess>, String)> {
    stop_windows_gui(GUI_IMAGE_NAME)
}

/// 查詢與關閉之間行程可能已自行結束：那正是我們要的結果，不算失敗；
/// 其他錯誤（例如存取被拒）照樣中止。是否真的結束由 stop_gui 的輪詢確認。
#[cfg(windows)]
fn stop_windows_gui(image_name: &str) -> Result<Vec<GuiProcess>, (Vec<GuiProcess>, String)> {
    let mut stopped = vec![];
    for (process, gui) in windows_gui(image_name).map_err(|e| (vec![], e.to_string()))? {
        if let Err(e) = process.terminate() {
            return Err((stopped, e.to_string()));
        }
        stopped.push(gui);
    }
    Ok(stopped)
}

#[cfg(target_os = "macos")]
fn request_gui_stop() -> Result<Vec<GuiProcess>, (Vec<GuiProcess>, String)> {
    let running = running_gui().map_err(|e| (vec![], e))?;
    if running.is_empty() {
        return Ok(vec![]);
    }
    let mut quit = command(OSASCRIPT);
    quit.args(["-e", "tell application \"RustDesk\" to quit"]);
    // 逾時的時候關閉要求可能已經送達：視為已關閉，讓呼叫端重新開啟（已開啟時 `open` 不會重複開啟）
    // 第一次會跳出「允許控制 RustDesk」的授權視窗，要留時間給使用者閱讀
    let status = bounded::output(&mut quit, AUTHORIZATION_LIMIT)
        .map_err(|e| (running.clone(), e.to_string()))?
        .status;
    if !status.success() {
        return Err((vec![], format!("osascript {status}")));
    }
    Ok(running)
}

#[cfg(all(not(windows), not(target_os = "macos")))]
fn request_gui_stop() -> Result<Vec<GuiProcess>, (Vec<GuiProcess>, String)> {
    // 啟動位置必須在關閉前查好：行程結束後 /proc 的資料與 AppImage 的掛載目錄都會消失
    let running = gui_processes().map_err(|e| (vec![], e))?;
    let mut stopped = vec![];
    for gui in running {
        let pid = &gui.pid;
        let status = bounded::output(command("kill").arg(pid), TOOL_LIMIT)
            .map_err(|e| (stopped.clone(), e.to_string()))?
            .status;
        // kill 失敗時，若該行程其實已經不在了（查詢與關閉之間自行結束），視為成功
        let still_alive = || {
            bounded::output(command("kill").args(["-0", pid]), TOOL_LIMIT)
                .is_ok_and(|o| o.status.success())
        };
        if !status.success() && still_alive() {
            return Err((stopped, format!("kill {pid}: {status}")));
        }
        stopped.push(gui);
    }
    Ok(stopped)
}

/// 原本執行的那一個 GUI 執行檔（免安裝版不在登錄或 Program Files）；已經不存在時回傳 `None`。
#[cfg(windows)]
fn original_gui_exe(stopped: &[GuiProcess]) -> Option<&std::path::Path> {
    stopped
        .iter()
        .filter_map(|g| g.exe.as_deref())
        .find(|p| p.is_file())
}

/// 啟動程式的方式（執行檔、參數）；由呼叫端注入，讓重新啟動的規則可以不真的啟動程式就測試。
#[cfg(windows)]
type Launcher<'a> = &'a dyn Fn(&std::path::Path, &[&str]) -> Result<(), winlaunch::LaunchError>;

/// 執行檔可能位於一般使用者可寫入的位置（免安裝版），因此以桌面使用者的權限啟動，
/// 失敗就回報，不改以本程式的權杖啟動。桌面沒有權限分離（例如停用 UAC）時，
/// 桌面使用者的權限本來就是管理員，見 `winlaunch`。
#[cfg(windows)]
fn restart_windows_gui(stopped: &[GuiProcess], launch: Launcher) -> Result<(), String> {
    use winlaunch::LaunchError;
    let installed; // 持有到啟動之後，確認過的檔案才不會被替換
    let exe = match original_gui_exe(stopped) {
        Some(p) => p,
        // 退回安裝路徑時採用與管理員執行相同的檢查：沒有權限分離的桌面會以管理員權限啟動它
        None => {
            installed = rustdesk_exe()?;
            installed.path()
        }
    };
    let args: &[&str] = if stopped.iter().any(|g| g.tray) {
        &["--tray"]
    } else {
        &[]
    };
    launch(exe, args).map_err(|e| match e {
        LaunchError::NoDesktop => tr("err.unelevated_no_desktop"),
        LaunchError::DesktopElevated => tr("err.unelevated_desktop_is_admin"),
        LaunchError::Os(e) => trf("err.unelevated_failed", &[("err", &e.to_string())]),
    })
}

/// 重新啟動先前被 stop_gui 關閉的 GUI（沿用 --tray 等啟動方式）。啟動失敗要回報，不可吞掉。
pub fn start_gui(stopped: &[GuiProcess]) -> Result<(), String> {
    if stopped.is_empty() {
        return Ok(());
    }
    #[cfg(windows)]
    {
        restart_windows_gui(stopped, &winlaunch::launch_as_desktop_user)
    }
    #[cfg(not(windows))]
    {
        start_unix_gui(stopped)
    }
}

#[cfg(not(windows))]
fn start_unix_gui(stopped: &[GuiProcess]) -> Result<(), String> {
    if cfg!(target_os = "macos") {
        let status = bounded::output(command("open").args(["-a", "RustDesk"]), TOOL_LIMIT)
            .map_err(|e| e.to_string())?
            .status;
        status
            .success()
            .then_some(())
            .ok_or_else(|| format!("open {status}"))
    } else {
        // 路徑只從通過信任檢查的 `RustdeskExe` 取出。這裡不會在 Windows 執行，取出後不需要
        // 繼續持有它：Unix 版不鎖定檔案，靠的是整條路徑都只有 root 能更改
        let trusted_exe = || rustdesk_exe().map(|exe| exe.path().to_path_buf());
        linuxgui::start(
            stopped
                .iter()
                .filter_map(|g| g.exe.as_deref()?.to_str().map(str::to_string)),
            stopped.iter().any(|g| g.tray),
            runs_as_root().then_some(&trusted_exe as &dyn Fn() -> _),
        )
    }
}

/// 已確認一般使用者無法更改、可以用系統管理員/root 權限執行的 RustDesk。
/// 只能由 `rustdesk_exe` 取得，因此以管理員權限執行的函式不會收到沒檢查過的路徑。
/// 必須持有到執行結束：Windows 上它同時鎖住整條路徑，避免檢查後、執行前被替換。
pub struct RustdeskExe {
    #[cfg(windows)]
    inner: winexetrust::TrustedExe,
    #[cfg(not(windows))]
    inner: PathBuf,
}

impl RustdeskExe {
    fn path(&self) -> &std::path::Path {
        #[cfg(windows)]
        {
            self.inner.path()
        }
        #[cfg(not(windows))]
        {
            &self.inner
        }
    }
}

/// 找出 RustDesk 執行檔的位置（還沒檢查是否可信）。
#[cfg(windows)]
fn locate_windows_rustdesk() -> Result<PathBuf, String> {
    if let Some(p) = windows_rustdesk_exe() {
        return Ok(p);
    }
    // 備援：Program Files 由 SHGetKnownFolderPath 取得，不使用可被使用者在
    // HKCU\Environment 覆寫的環境變數 ProgramFiles（否則能讓管理員執行假的 RustDesk.exe）
    let roots = protected_install_roots().map_err(|e| trf("err.run_rustdesk", &[("err", &e)]))?;
    default_install_candidates(&roots)
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| tr("err.no_exe"))
}

/// 某個位置不可信的原因，用於畫面上的說明。
#[cfg(windows)]
fn trust_reason(reason: &winexetrust::Reason) -> String {
    use winacl::Violation;
    use winexetrust::Reason;
    match reason {
        Reason::NotLocalPath => tr("trust.not_local"),
        Reason::Redirected => tr("trust.redirected"),
        Reason::WrongType => tr("trust.wrong_type"),
        Reason::TooMany => tr("trust.too_many"),
        Reason::Acl(Violation::Owner(sid)) => trf("trust.owner", &[("sid", sid)]),
        Reason::Acl(Violation::Writable { sid, .. }) => trf("trust.writable", &[("sid", sid)]),
        Reason::Acl(Violation::NoAcl) => tr("trust.no_acl"),
        Reason::Acl(Violation::UnknownEntry) => tr("trust.unknown_entry"),
        Reason::Unreadable(e) => trf("trust.unreadable", &[("err", &e.to_string())]),
    }
}

/// 拒絕執行的說明：哪一層資料夾或檔案有問題、原因，以及使用者可以怎麼處理。
#[cfg(windows)]
fn unprotected_exe_message(u: &winexetrust::Untrusted) -> String {
    let reason = trust_reason(&u.reason);
    trf(
        "err.unprotected_exe",
        &[("path", &u.path.display().to_string()), ("reason", &reason)],
    )
}

#[cfg(not(target_os = "macos"))]
static REFUSALS: crate::logging::OnChange = crate::logging::OnChange::new();

#[cfg(not(target_os = "macos"))]
fn log_refusal(reason: &str) {
    crate::logging::warn(
        "platform",
        &format!("拒絕以管理員權限執行 RustDesk：{reason}"),
    );
}

/// RustDesk 可執行檔（含 `--option` 命令列介面）。找不到回傳 `err.no_exe`；
/// 找到但可能被一般使用者更改或替換時也回傳錯誤，不改試其他位置，也絕不退回 PATH 搜尋。
/// macOS 不以管理員權限執行 RustDesk（見 `ensure_service_switch_supported`），一律回傳錯誤。
pub fn rustdesk_exe() -> Result<RustdeskExe, String> {
    #[cfg(windows)]
    {
        let checked = winexetrust::verify(&locate_windows_rustdesk()?);
        REFUSALS.observe(checked.as_ref().err().map(ToString::to_string), log_refusal);
        let inner = checked.map_err(|u| unprotected_exe_message(&u))?;
        Ok(RustdeskExe { inner })
    }
    #[cfg(target_os = "macos")]
    {
        Err(tr("err.service_unsupported_macos"))
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let checked = trust::find_trusted_exe(trust::LINUX_RUSTDESK, &unix_realpath, &unix_lstat);
        let refusal = checked.as_ref().err();
        REFUSALS.observe(
            refusal.map(|u| format!("{}: {}", u.path().display(), u.reason())),
            log_refusal,
        );
        checked
            .map_err(|u| {
                trf(
                    "err.untrusted_exe",
                    &[
                        ("path", &u.path().display().to_string()),
                        ("reason", &u.reason()),
                    ],
                )
            })?
            .map(|inner| RustdeskExe { inner })
            .ok_or_else(|| tr("err.no_exe"))
    }
}

/// Windows：RustDesk 預設安裝位置的候選（每個受保護的安裝根目錄下的 `RustDesk\RustDesk.exe`）。
#[cfg_attr(not(windows), allow(dead_code))]
fn default_install_candidates(roots: &[PathBuf]) -> Vec<PathBuf> {
    roots
        .iter()
        .map(|r| r.join("RustDesk").join("RustDesk.exe"))
        .collect()
}

/// 解析所有 symlink 後的實際路徑（realpath）。
#[cfg(all(unix, not(target_os = "macos")))]
fn unix_realpath(p: &std::path::Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(p)
}

/// 不跟隨 symlink 取得檔案的種類、擁有者與權限，交給 trust 模組判斷。
#[cfg(unix)]
fn unix_lstat(p: &std::path::Path) -> std::io::Result<trust::NodeFacts> {
    use std::os::unix::fs::MetadataExt;
    let m = std::fs::symlink_metadata(p)?;
    let ft = m.file_type();
    let kind = if ft.is_symlink() {
        trust::NodeKind::Symlink
    } else if ft.is_file() {
        trust::NodeKind::File
    } else if ft.is_dir() {
        trust::NodeKind::Dir
    } else {
        trust::NodeKind::Other
    };
    Ok(trust::NodeFacts {
        kind,
        uid: m.uid(),
        gid: m.gid(),
        mode: m.mode(),
    })
}

/// RustDesk 是否安裝為系統服務。已安裝服務時，執行中的服務行程把設定放在記憶體，
/// 只改設定檔不會生效，必須透過 `rustdesk --option`（需系統管理員/root）通知它。
pub fn service_installed() -> bool {
    #[cfg(windows)]
    {
        service_exists(windows_service_image_path())
    }
    #[cfg(not(windows))]
    {
        if cfg!(target_os = "macos") {
            std::path::Path::new("/Library/LaunchDaemons/com.carriez.RustDesk_service.plist")
                .exists()
        } else {
            [
                "/usr/lib/systemd/system/rustdesk.service",
                "/etc/systemd/system/rustdesk.service",
                "/lib/systemd/system/rustdesk.service",
            ]
            .iter()
            .any(|p| std::path::Path::new(p).exists())
        }
    }
}

/// Linux 查詢 RustDesk 服務狀態的指令，正在執行時輸出 `active`。使用固定的絕對路徑，不經過 PATH。
fn linux_service_query() -> Option<[&'static str; 3]> {
    ["/usr/bin/systemctl", "/bin/systemctl"]
        .into_iter()
        .find(|p| std::path::Path::new(p).is_file())
        .map(|systemctl| [systemctl, "is-active", "rustdesk.service"])
}

/// 已安裝的 RustDesk 服務目前的狀態（為什麼需要確認見 `service` 模組）。
fn service_state() -> ServiceState {
    #[cfg(windows)]
    {
        bounded::call(TOOL_LIMIT, || winservice::state("RustDesk"))
            .unwrap_or_else(|e| ServiceState::Unknown(e.to_string()))
    }
    #[cfg(target_os = "macos")]
    {
        // 不支援切換服務型態的 RustDesk（見 `SERVICE_SWITCH_SUPPORTED`），沒有實作查詢
        ServiceState::Unknown("not supported on macOS".into())
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let Some([systemctl, args @ ..]) = linux_service_query() else {
            return ServiceState::Unknown("systemctl not found".into());
        };
        match bounded::output(command(systemctl).args(args), TOOL_LIMIT) {
            Ok(o) => service::parse_is_active(
                &String::from_utf8_lossy(&o.stdout),
                &String::from_utf8_lossy(&o.stderr),
            ),
            Err(e) => ServiceState::Unknown(e.to_string()),
        }
    }
}

/// `--option` 讀寫的是不是執行中的服務；不確定時回傳 false。
pub fn service_running() -> bool {
    service_state() == ServiceState::Running
}

/// 服務沒有執行，或無法確認時，回傳可翻譯的錯誤。
pub fn ensure_service_running() -> Result<(), String> {
    service_state().ensure_running()
}

/// 必須在程式一開始、建立視窗之前呼叫：Windows 上此後只從系統資料夾尋找 DLL（見 windll.rs）。
pub fn restrict_library_search() -> std::io::Result<()> {
    #[cfg(windows)]
    windll::restrict_search()?;
    Ok(())
}

const NEED_ADMIN_MSG: &str = "privileges required";

/// 直接以管理員權限執行 RustDesk 的指令。
///
/// Windows 會從工作目錄與 PATH 尋找 DLL 和子程式，而本程式的這兩個值來自啟動它的使用者環境，
/// 因此都不沿用：工作目錄改為 RustDesk 的資料夾（`exe` 已確認只有管理員能更改），PATH 只留系統資料夾。
#[allow(unused_mut)]
fn rustdesk_command(exe: &RustdeskExe) -> Result<Command, String> {
    let mut c = command(exe.path());
    #[cfg(windows)]
    {
        let folder = exe.path().parent().ok_or("RustDesk has no folder")?;
        c.current_dir(folder).env("PATH", system_search_path()?);
    }
    Ok(c)
}

/// 只含系統資料夾的 PATH：與 Windows 預設的系統 PATH 相同，都只有管理員能寫入。
#[cfg(windows)]
fn system_search_path() -> Result<std::ffi::OsString, String> {
    let system = known_folder(&FOLDERID_SYSTEM)?;
    env::join_paths([
        system.clone(),
        known_folder(&FOLDERID_WINDOWS)?,
        system.join("Wbem"),
        system.join(r"WindowsPowerShell\v1.0"),
    ])
    .map_err(|e| e.to_string())
}

/// 透過 `rustdesk --option <key> <value>` 設定執行中的 RustDesk（空字串 = 清除）。
pub fn rustdesk_set_option(exe: &RustdeskExe, key: &str, value: &str) -> Result<(), String> {
    let run_failed = |e: String| trf("err.run_rustdesk", &[("err", &e)]);
    let mut set = rustdesk_command(exe).map_err(run_failed)?;
    set.args(["--option", key, value]);
    let out = bounded::output(&mut set, RUSTDESK_LIMIT).map_err(|e| run_failed(e.to_string()))?;
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    if text.to_lowercase().contains(NEED_ADMIN_MSG) {
        return Err(tr("err.rustdesk_needs_admin"));
    }
    if switch::reports_disabled(&text) {
        return Err(tr("err.settings_disabled")); // 結束碼仍是 0，但設定沒有生效
    }
    if !out.status.success() {
        return Err(trf(
            "err.option_failed",
            &[("key", key), ("status", &out.status.to_string())],
        ));
    }
    Ok(())
}

/// 提權用的系統程式一律用絕對路徑，不經 PATH 搜尋（PATH 可被一般使用者改寫）。
const PKEXEC: &str = "/usr/bin/pkexec";
const SH: &str = "/bin/sh";
/// macOS 只用來請 RustDesk 視窗自行結束（一般權限），不用於提權。
#[cfg(target_os = "macos")]
const OSASCRIPT: &str = "/usr/bin/osascript";

/// 這個平台能否切換「已安裝為系統服務」的 RustDesk。
///
/// macOS 暫不支援：/Applications 是 root:admin 0775、App 通常屬於使用者本人，
/// 無法確認要以 root 執行的 RustDesk 不會被一般使用者替換；放寬檢查又會留下
/// 「檢查後、執行前被換掉」的空窗（TOCTOU）。因此 macOS 完全不以管理員權限執行 RustDesk。
const SERVICE_SWITCH_SUPPORTED: bool = !cfg!(target_os = "macos");

pub fn service_switch_supported() -> bool {
    SERVICE_SWITCH_SUPPORTED
}

/// 不支援時回傳可翻譯、說明原因與替代方案的錯誤（不顯示對 macOS 無效的「請提升權限」）。
pub fn ensure_service_switch_supported() -> Result<(), String> {
    if SERVICE_SWITCH_SUPPORTED {
        Ok(())
    } else {
        Err(tr("err.service_unsupported_macos"))
    }
}

/// 目前不是管理員/root 時，能否在「切換當下」才要求提升權限（跳出系統密碼視窗）。
/// 只有 Linux（pkexec）支援。Windows 沒有對應機制（啟動時由 manifest 要求管理員）；
/// macOS 不支援提權切換（見 `SERVICE_SWITCH_SUPPORTED`）。
pub fn can_elevate_on_demand() -> bool {
    if cfg!(windows) || !SERVICE_SWITCH_SUPPORTED {
        false
    } else {
        std::path::Path::new(PKEXEC).is_file() && std::path::Path::new(SH).is_file()
    }
}

/// 以系統密碼視窗提升權限，一次執行所有 `--option` 設定並逐項讀回驗證；失敗時在同一次授權內還原。
/// 整批只問一次密碼；使用者取消會回傳明確的錯誤。`dumps` 是要由 root 讀出、
/// 交回本程式備份的檔案（root 擁有的服務設定）。root 不寫入任何使用者可控的路徑（見 elevate.rs）。
/// 回傳 `dumps` 的內容；設定已生效但輸出無法解析時回傳 `Ok(Err(..))`，讓呼叫端知道變更已生效。
pub fn rustdesk_set_options_elevated(
    exe: &RustdeskExe,
    changes: &[(&str, &str)],
    dumps: &[&str],
) -> Result<Result<elevate::Dumps, String>, String> {
    if !can_elevate_on_demand() {
        return Err(tr("err.need_admin"));
    }
    let service_query = linux_service_query()
        .ok_or_else(|| trf("err.service_unknown", &[("err", "systemctl not found")]))?;
    let script = elevate::build_script(&elevate::Plan {
        exe: &exe.path().to_string_lossy(),
        service_query: &service_query,
        changes,
        dumps,
        root_home: LINUX_ROOT_HOME,
        option_limit: RUSTDESK_LIMIT,
        lock_wait: OTHERS_LIMIT,
        lock_file: ROOT_LOCK_FILE,
    })?;
    // 通過驗證之前 pkexec 仍屬於使用者，逾時可以結束它，此時腳本還沒開始；通過之後它屬於 root，
    // 結束不了，會等腳本做完（腳本內的每一步都另有時限），不會在變更途中放手
    let mut elevated = command(PKEXEC);
    elevated.args([SH, "-c", &script]);
    let out = match bounded::output(&mut elevated, AUTHORIZATION_LIMIT) {
        Ok(out) => out,
        Err(e) => return elevated_run_error(e),
    };

    let stdout = String::from_utf8_lossy(&out.stdout);
    if !out.status.success() {
        return Err(elevate::describe_failure(
            &elevate::Failure {
                code: out.status.code(),
                status: &out.status.to_string(),
                stdout: &stdout,
                stderr: &String::from_utf8_lossy(&out.stderr),
            },
            changes,
        ));
    }
    Ok(elevate::parse_dumps(&stdout, dumps.len()))
}

/// 提權切換沒有取得完整結果時的錯誤。只有確定腳本沒有開始（逾時、無法執行）才能說「未做任何變更」；
/// 外層的意義同 `rustdesk_set_options_elevated`。
fn elevated_run_error(e: RunError) -> Result<Result<elevate::Dumps, String>, String> {
    match e {
        RunError::TimedOut => Err(tr("err.elevate_timeout")),
        RunError::Io(e) => Err(trf("err.run_rustdesk", &[("err", &e.to_string())])),
        // 腳本成功結束代表已寫入並讀回驗證，缺的只是要備份的內容
        RunError::OutputHeld(status) if status.success() => Ok(Err(tr("err.command_output_held"))),
        RunError::OutputHeld(_) => Err(tr("err.elevate_unknown")),
    }
}

/// 向執行中的 RustDesk 詢問某個 option 目前的值；讀不到（權限、輸出異常、設定已停用）回傳原因。
pub fn rustdesk_get_option(exe: &RustdeskExe, key: &str) -> Result<String, ReadError> {
    let mut get = rustdesk_command(exe).map_err(|_| ReadError::Unreadable)?;
    get.args(["--option", key]);
    let out = bounded::output(&mut get, RUSTDESK_LIMIT).map_err(|e| match e {
        RunError::TimedOut => ReadError::TimedOut,
        RunError::OutputHeld(_) | RunError::Io(_) => ReadError::Unreadable,
    })?;
    if !out.status.success() {
        return Err(ReadError::Unreadable);
    }
    let text = switch::parse_reading(&out.stdout)?;
    if text.to_lowercase().contains(NEED_ADMIN_MSG) {
        return Err(ReadError::Unreadable);
    }
    Ok(text.to_string())
}

// ---- 開機自動啟動 ----
// Windows：本程式要求系統管理員權限，Run 登錄值無法在登入時啟動需提升權限的程式，
// 因此改用「最高權限」的排程工作。其他平台使用 tauri-plugin-autostart。

#[cfg(windows)]
const TASK_NAME: &str = "rdswitch";

/// 同名的排程工作在登入時會執行什麼；工作存在但讀不到內容時為錯誤。
#[cfg(windows)]
fn autostart_status() -> Result<TaskStatus, String> {
    // 取不到自己的路徑時為空字串，不會與任何工作相符
    let current = env::current_exe()
        .and_then(std::fs::canonicalize)
        .ok()
        .and_then(|p| crate::autostart::task_command_path(&p))
        .unwrap_or_default();
    Ok(match registered_task_xml()? {
        Some(xml) => crate::autostart::task_status(&xml, &current),
        None => TaskStatus::Inactive,
    })
}

/// 開機排程是否會啟動「目前這個執行檔」。同名工作指向別處（例如舊版安裝在使用者可寫入的位置）、
/// 或已停用時都視為未啟用；使用者重新啟用時會覆蓋掉舊的工作。讀不到內容時回傳錯誤，
/// 不可當成「未啟用」。
#[cfg(windows)]
pub fn autostart_enabled() -> Result<bool, String> {
    autostart_status().map(|s| s == TaskStatus::ThisExe)
}

/// 開機排程會以最高權限執行「別的程式」時，回傳要顯示給使用者看的路徑。
/// 可用 `set_autostart(false)` 移除，不受本程式安裝位置的限制。
#[cfg(windows)]
pub fn foreign_autostart_task() -> Option<String> {
    foreign_command(autostart_status())
}

/// 讀不到內容時視為「執行別的程式」：無法確認就要提醒使用者，不可當成沒有工作。
#[cfg(windows)]
fn foreign_command(status: Result<TaskStatus, String>) -> Option<String> {
    match status {
        Ok(TaskStatus::Inactive | TaskStatus::ThisExe) => None,
        Ok(TaskStatus::OtherExe(Some(command))) => Some(command),
        Ok(TaskStatus::OtherExe(None)) | Err(_) => Some(tr("autostart.unknown_command")),
    }
}

/// 工作定義檔的大小上限。本程式的只有數 KB；超過的部分不讀，避免異常的大檔耗盡記憶體。
#[cfg(windows)]
const MAX_TASK_BYTES: u64 = 1024 * 1024;

/// 已登錄的工作定義；不存在時為 `Ok(None)`，存在但讀不到或格式不符時為 `Err`。
/// 直接讀工作排程器儲存的檔案：`schtasks /Query /XML` 的輸出會轉成主控台字碼頁，
/// 路徑中該字碼頁沒有的字元會遺失，無法正確比對。
#[cfg(windows)]
fn registered_task_xml() -> Result<Option<String>, String> {
    use std::io::Read;
    let path = known_folder(&FOLDERID_SYSTEM)?
        .join("Tasks")
        .join(TASK_NAME);
    let file = match std::fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.to_string()),
    };
    let mut bytes = vec![];
    file.take(MAX_TASK_BYTES)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    crate::autostart::decode_task_xml(&bytes)
        .map(Some)
        .ok_or_else(|| "unexpected task file format".to_string())
}

/// 同名的排程工作是否存在（不論它指向哪個執行檔）。
#[cfg(windows)]
pub fn autostart_task_exists() -> Result<bool, String> {
    let mut query = system_command(SystemTool::Schtasks)?;
    query.args(["/Query", "/TN", TASK_NAME]);
    task_exists(bounded::output(&mut query, TOOL_LIMIT))
}

/// 由 `schtasks /Query` 的結果判斷。結束碼 1 是「沒有這個排程」；schtasks 的其他錯誤也可能是 1，
/// 但只能靠隨系統語言改變的文字分辨，因此仍視為沒有。
#[cfg(windows)]
fn task_exists(query: Result<std::process::Output, RunError>) -> Result<bool, String> {
    let out = query.map_err(|e| e.to_string())?;
    match out.status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => Err(out.status.to_string()),
    }
}

/// 目前登入者的 `DOMAIN\user`（GetUserNameExW / NameSamCompatible），並以白名單驗證。
/// 不使用環境變數 USERNAME（可被竄改）；取不到或格式不符就回傳錯誤，絕不退回空字串。
#[cfg(windows)]
fn current_account() -> Result<String, String> {
    #[link(name = "secur32")]
    extern "system" {
        fn GetUserNameExW(name_format: u32, name_buffer: *mut u16, n_size: *mut u32) -> u8;
    }
    const NAME_SAM_COMPATIBLE: u32 = 2;
    let fail = |e: &str| trf("err.autostart_no_user", &[("err", e)]);
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: buf 可寫入 len 個 u16；成功時 len 會被設為不含結尾 NUL 的字元數。
    let ok = unsafe { GetUserNameExW(NAME_SAM_COMPATIBLE, buf.as_mut_ptr(), &mut len) };
    if ok == 0 {
        return Err(fail(&std::io::Error::last_os_error().to_string()));
    }
    let name = buf
        .get(..len as usize)
        .ok_or_else(|| fail("length out of range"))?;
    let name = String::from_utf16(name).map_err(|e| fail(&e.to_string()))?;
    crate::autostart::validate_account(&name)
        .map(str::to_string)
        .ok_or_else(|| fail("invalid account name"))
}

/// 一般使用者無法寫入的系統安裝資料夾（Program Files 與 Program Files (x86)），已 canonicalize。
/// 由 SHGetKnownFolderPath 取得（來源是 HKLM），不使用可被使用者改寫的環境變數 ProgramFiles。
#[cfg(windows)]
fn protected_install_roots() -> Result<Vec<PathBuf>, String> {
    [&FOLDERID_PROGRAM_FILES, &FOLDERID_PROGRAM_FILES_X86]
        .into_iter()
        .map(|id| std::fs::canonicalize(known_folder(id)?).map_err(|e| e.to_string()))
        .collect()
}

/// Known Folder 的 GUID（與 Windows SDK 的 KNOWNFOLDERID 相同配置）。
#[cfg(windows)]
#[repr(C)]
struct Guid(u32, u16, u16, [u8; 8]);

#[cfg(windows)]
const FOLDERID_PROGRAM_FILES: Guid = Guid(
    0x905e63b6,
    0xc1bf,
    0x494e,
    [0xb2, 0x9c, 0x65, 0xb7, 0x32, 0xd3, 0xd2, 0x1a],
);
#[cfg(windows)]
const FOLDERID_PROGRAM_FILES_X86: Guid = Guid(
    0x7c5a40ef,
    0xa0fb,
    0x4bfc,
    [0x87, 0x4a, 0xc0, 0xf2, 0xe0, 0xb9, 0xfa, 0x8e],
);
/// {F38BF404-1D43-42F2-9305-67DE0B28FC23}
#[cfg(windows)]
const FOLDERID_WINDOWS: Guid = Guid(
    0xf38bf404,
    0x1d43,
    0x42f2,
    [0x93, 0x05, 0x67, 0xde, 0x0b, 0x28, 0xfc, 0x23],
);

/// {1AC14E77-02E7-4E5D-B744-2EB1AE5198B7}（System32）
#[cfg(windows)]
const FOLDERID_SYSTEM: Guid = Guid(
    0x1ac14e77,
    0x02e7,
    0x4e5d,
    [0xb7, 0x44, 0x2e, 0xb1, 0xae, 0x51, 0x98, 0xb7],
);

/// {3EB685DB-65F9-4CF6-A03A-E3EF65729F3D}（%APPDATA%）。位置由使用者的登錄（HKCU）決定。
#[cfg(windows)]
const FOLDERID_ROAMING_APP_DATA: Guid = Guid(
    0x3eb685db,
    0x65f9,
    0x4cf6,
    [0xa0, 0x3a, 0xe3, 0xef, 0x65, 0x72, 0x9f, 0x3d],
);

/// {F1B32785-6FBA-4FCF-9D55-7B8E7F157091}（%LOCALAPPDATA%）。位置由使用者的登錄（HKCU）決定。
#[cfg(windows)]
const FOLDERID_LOCAL_APP_DATA: Guid = Guid(
    0xf1b32785,
    0x6fba,
    0x4fcf,
    [0x9d, 0x55, 0x7b, 0x8e, 0x7f, 0x15, 0x70, 0x91],
);

/// 本程式會呼叫的 Windows 系統工具（白名單；不接受任意字串，避免組出任意路徑）。
#[cfg(windows)]
#[derive(Clone, Copy, Debug)]
enum SystemTool {
    Schtasks,
}

/// 系統工具相對於 System32 的路徑。純函式。
#[cfg(windows)]
fn system_tool_relative(tool: SystemTool) -> &'static str {
    match tool {
        SystemTool::Schtasks => "schtasks.exe",
    }
}

/// 由 System32 資料夾組出工具的絕對路徑（純函式，資料夾由呼叫端注入，方便測試）。
/// 資料夾必須是絕對路徑，否則拒絕（避免退化成依目前目錄或 PATH 解析）。
#[cfg(windows)]
fn system_tool_in(system_dir: &std::path::Path, tool: SystemTool) -> Result<PathBuf, String> {
    if !system_dir.is_absolute() {
        return Err(format!(
            "System32 path is not absolute: {}",
            system_dir.display()
        ));
    }
    Ok(system_dir.join(system_tool_relative(tool)))
}

/// 以 Known Folder（System32）解析系統工具的絕對路徑，不使用 PATH。
/// 查詢失敗直接回傳錯誤（fail closed），不退回 PATH 或環境變數。
#[cfg(windows)]
fn system_tool(tool: SystemTool) -> Result<PathBuf, String> {
    system_tool_in(&known_folder(&FOLDERID_SYSTEM)?, tool)
}

/// 建立以 System32 絕對路徑執行的系統工具指令。
#[cfg(windows)]
fn system_command(tool: SystemTool) -> Result<Command, String> {
    Ok(command(system_tool(tool)?))
}

/// 以 SHGetKnownFolderPath 取得資料夾。系統資料夾的來源是 HKLM 與系統設定，不是可被使用者
/// 改寫的環境變數；使用者自己的資料夾則仍由使用者決定。取不到或為空字串回傳錯誤，不退回環境變數。
#[cfg(windows)]
fn known_folder(id: &Guid) -> Result<PathBuf, String> {
    query_known_folder(id, 0, std::ptr::null_mut())
}

/// 權杖所屬使用者的資料夾。位置由該使用者決定，可能指向任何地方，因此只查詢、不確認是否存在，
/// 避免以本程式的權限存取它。
#[cfg(windows)]
fn known_folder_of(
    id: &Guid,
    token: &std::os::windows::io::OwnedHandle,
) -> Result<PathBuf, String> {
    use std::os::windows::io::AsRawHandle;
    const KF_FLAG_DONT_VERIFY: u32 = 0x4000;
    query_known_folder(id, KF_FLAG_DONT_VERIFY, token.as_raw_handle())
}

/// `token` 是 null（執行本程式的使用者）或有效的權杖。
#[cfg(windows)]
fn query_known_folder(
    id: &Guid,
    flags: u32,
    token: std::os::windows::io::RawHandle,
) -> Result<PathBuf, String> {
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStringExt;
    #[link(name = "shell32")]
    extern "system" {
        fn SHGetKnownFolderPath(
            id: *const Guid,
            flags: u32,
            token: *mut c_void,
            path: *mut *mut u16,
        ) -> i32;
    }
    #[link(name = "ole32")]
    extern "system" {
        fn CoTaskMemFree(pv: *mut c_void);
    }
    const MAX_PATH_CHARS: usize = 32_768;

    let mut p: *mut u16 = std::ptr::null_mut();
    // SAFETY: id 指向有效的 GUID；token 由兩個呼叫端保證是 null 或呼叫期間有效的權杖；
    // 成功或失敗都必須以 CoTaskMemFree 釋放 p（文件要求）。
    let hr = unsafe { SHGetKnownFolderPath(id, flags, token, &mut p) };
    let path = if hr >= 0 && !p.is_null() {
        // SAFETY: 成功時 p 是以 NUL 結尾的 UTF-16 字串；以 MAX_PATH_CHARS 為上限避免越界。
        let len = (0..MAX_PATH_CHARS)
            .find(|&i| unsafe { *p.add(i) } == 0)
            .unwrap_or(0);
        let s = unsafe { std::slice::from_raw_parts(p, len) };
        Some(PathBuf::from(std::ffi::OsString::from_wide(s)))
    } else {
        None
    };
    // SAFETY: p 由 SHGetKnownFolderPath 配置（或為 null，CoTaskMemFree 接受 null）。
    unsafe { CoTaskMemFree(p.cast()) };
    path.filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| format!("SHGetKnownFolderPath failed: {hr:#x}"))
}

/// 排程要執行的路徑：本程式必須位於系統安裝資料夾內（一般使用者無法替換執行檔），
/// 否則以最高權限開機執行它等於讓任何使用者層級的程式取得管理員權限。無法判斷時拒絕。
#[cfg(windows)]
fn autostart_command_path() -> Result<String, String> {
    let exe = env::current_exe().map_err(|e| e.to_string())?;
    let unsafe_location = |reason: &str| {
        trf(
            "err.autostart_unsafe_location",
            &[("path", &exe.display().to_string()), ("err", reason)],
        )
    };
    let real = std::fs::canonicalize(&exe).map_err(|e| unsafe_location(&e.to_string()))?;
    let roots = protected_install_roots().map_err(|e| unsafe_location(&e))?;
    if !crate::autostart::is_within(&real, &roots) {
        return Err(unsafe_location("not under Program Files"));
    }
    crate::autostart::task_command_path(&real).ok_or_else(|| unsafe_location("not a local path"))
}

/// 交給 `schtasks /Create /XML` 的暫存檔，離開作用範圍時刪除。
#[cfg(windows)]
struct TaskXmlFile(PathBuf);

#[cfg(windows)]
impl TaskXmlFile {
    /// `dir` 必須是一般使用者無法寫入的資料夾：檔案在寫入後、schtasks 讀取前若能被替換
    /// （例如放在 %TEMP%），就能讓任意程式以最高權限在登入時執行。
    fn create(dir: &std::path::Path, xml: &str) -> Result<Self, String> {
        use std::io::Write;
        let nonce = crate::backup::os_random_u64()?;
        let path = dir.join(format!("rdswitch-task-{nonce:016x}.xml"));
        // create_new：絕不沿用或覆寫既有的檔案
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        let guard = Self(path);
        file.write_all(&crate::autostart::encode_task_xml(xml))
            .map_err(|e| format!("{}: {e}", guard.0.display()))?;
        Ok(guard)
    }
}

#[cfg(windows)]
impl Drop for TaskXmlFile {
    fn drop(&mut self) {
        if let Err(e) = std::fs::remove_file(&self.0) {
            crate::logging::warn(
                "autostart",
                &format!("無法刪除排程工作的暫存檔 {}：{e}", self.0.display()),
            );
        }
    }
}

/// 開啟開機自動啟動之前先確認帳號；要在取得操作鎖之前做（理由同 `profiles::ensure_account`）。
#[cfg(windows)]
pub fn ensure_autostart_account(on: bool) -> Result<(), String> {
    autostart_allowed(on, account_issue)
}

/// 移除不受限制，也不必查詢帳號。
#[cfg(windows)]
fn autostart_allowed(on: bool, issue: impl FnOnce() -> Option<Issue>) -> Result<(), String> {
    if on {
        account::ensure_same(issue(), "err.account_autostart")
    } else {
        Ok(())
    }
}

/// 建立或移除開機排程。排程會綁定執行本程式的帳號，因此不是登入者本人時拒絕建立；
/// 移除不受限制，才能清掉先前綁錯帳號的排程。
/// 建立前可能要等待帳號的查詢，不可在主執行緒呼叫。
#[cfg(windows)]
pub fn set_autostart(on: bool) -> Result<(), String> {
    set_autostart_checked(on, account_issue)
}

/// `issue` 由呼叫端注入，才能不更換帳號就測試拒絕的情況。
#[cfg(windows)]
fn set_autostart_checked(on: bool, issue: impl FnOnce() -> Option<Issue>) -> Result<(), String> {
    autostart_allowed(on, issue)?;
    let mut task = system_command(SystemTool::Schtasks)?;
    // 暫存檔要保留到 schtasks 結束
    let _xml = if on {
        let exe = autostart_command_path()?;
        let user = current_account()?;
        let task_failed = |e: &str| trf("err.task_failed", &[("err", e)]);
        // 放在執行檔旁：autostart_command_path 已確認它位於 Program Files 內，
        // 能替換這個檔案的人本來就能替換執行檔。
        let dir = std::path::Path::new(&exe)
            .parent()
            .ok_or_else(|| task_failed("no parent directory"))?;
        let xml = TaskXmlFile::create(dir, &crate::autostart::task_xml(&exe, &user))
            .map_err(|e| task_failed(&e))?;
        task.args(["/Create", "/TN", TASK_NAME, "/XML"])
            .arg(&xml.0)
            .arg("/F");
        Some(xml)
    } else {
        task.args(["/Delete", "/TN", TASK_NAME, "/F"]);
        None
    };
    let out = bounded::output(&mut task, TOOL_LIMIT).map_err(|e| e.to_string())?;
    // 刪除失敗時，只有確定工作原本就不存在才算成功；不可用 autostart_enabled 判斷，
    // 它對指向別處的工作也回傳 false，會把「刪不掉」誤報成成功。
    if out.status.success() || (!on && autostart_task_exists() == Ok(false)) {
        Ok(())
    } else {
        Err(trf(
            "err.task_failed",
            &[("err", String::from_utf8_lossy(&out.stderr).trim())],
        ))
    }
}

/// 更新時由 root 執行的步驟失敗，轉成使用者看得懂的訊息。
#[cfg(unix)]
fn root_step_error(e: rootstep::RootStepError, download_page: &str) -> String {
    use rootstep::RootStepError as E;
    match e {
        E::Cancelled => tr("err.elevate_cancelled"),
        E::TimedOut => tr("err.update_auth_timeout"),
        E::Tampered => tr("err.update_tampered"),
        E::Unverifiable => trf("err.update_unverifiable", &[("url", download_page)]),
        E::HalfConfigured => tr("err.update_half_configured"),
        E::Start(e) => trf("err.update_launch", &[("err", &e.to_string())]),
        E::Failed { status, stderr } => trf(
            "err.elevate_failed",
            &[("status", &status), ("err", &stderr)],
        ),
    }
}

/// 這份安裝能否自動更新；不能時說明原因與手動下載的位置（`download_page`）。下載前先呼叫。
pub fn ensure_update_supported(download_page: &str) -> Result<(), String> {
    #[cfg(all(unix, not(target_os = "macos")))]
    if linuxupdate::Package::current().is_some() && !can_elevate_on_demand() {
        return Err(trf("err.update_no_pkexec", &[("url", download_page)]));
    }
    let _ = download_page;
    Ok(())
}

/// 由 deb/rpm 安裝的程式：以 root 核對並安裝已驗證簽章的套件。
/// 其他形式（AppImage）不需要提升權限，回傳 None，由呼叫端以更新外掛安裝。
#[cfg(all(unix, not(target_os = "macos")))]
pub fn install_update_package(data: &[u8], download_page: &str) -> Option<Result<(), String>> {
    let package = linuxupdate::Package::current()?;
    Some(
        linuxupdate::install(package, data, PKEXEC, SH, AUTHORIZATION_LIMIT)
            .map_err(|e| root_step_error(e, download_page)),
    )
}

/// 以已驗證簽章的 .app.tar.gz 替換執行中的 App；需要授權時由 root 核對並安裝。
#[cfg(target_os = "macos")]
pub fn install_app_update(archive: &[u8], download_page: &str) -> Result<(), String> {
    use macupdate::MacUpdateError as E;
    let run = || {
        let exe = env::current_exe()?.canonicalize()?;
        let bundle = macupdate::bundle_of(&exe)?;
        macupdate::install(bundle, archive, &env::temp_dir(), &|package, expected| {
            crate::logging::info("updater", "替換 App 需要管理員授權，改由 root 核對並安裝");
            let prompt = tr("update.auth_prompt");
            macupdate::install_as_root(bundle, package, expected, &prompt, &unix_lstat)
        })
    };
    let manual = |path: &std::path::Path, reason: &str| {
        trf(
            "err.update_location",
            &[
                ("path", &path.display().to_string()),
                ("err", reason),
                ("url", download_page),
            ],
        )
    };
    run().map_err(|e| match e {
        E::NotInBundle(path) => manual(&path, "not inside an app"),
        E::UnsafeLocation { path, reason } => manual(&path, &reason),
        E::Io(e) => e.to_string(),
        E::NotRestored(path) => trf(
            "err.update_not_restored",
            &[("path", &path.display().to_string())],
        ),
        E::RootStep(e) => root_step_error(e, download_page),
    })
}

/// 啟動已驗證簽章的更新安裝檔。成功後呼叫端必須立刻結束本程式，安裝程式才能替換檔案。
///
/// 安裝檔的位置全機共用：這裡與 `clean_update_staging` 都要在持有操作鎖時呼叫
/// （`gate::OPERATIONS`），否則清除會刪掉另一個工作階段剛寫好、還沒啟動的安裝檔。
#[cfg(windows)]
pub fn launch_update_installer(installer: &[u8], start_minimized: bool) -> Result<(), String> {
    use winupdate::{installer_command, temp_inside, Location, OriginalTemp, Stage, StageError};
    let original_temp = OriginalTemp::read(&|name| env::var_os(name))
        .map_err(|name| trf("err.update_invalid_temp", &[("name", name)]))?;
    let unsafe_staging =
        |path: &str, e: &str| trf("err.update_unsafe_staging", &[("path", path), ("err", e)]);
    let program_files =
        known_folder(&FOLDERID_PROGRAM_FILES).map_err(|e| unsafe_staging("Program Files", &e))?;
    let location = Location::in_folder(&program_files)
        .map_err(|u| unsafe_staging(&u.path.display().to_string(), &trust_reason(&u.reason)))?;
    let dir = location.dir();
    if let Some(name) = temp_inside(dir, &|name| env::var_os(name)) {
        return Err(trf("err.update_invalid_temp", &[("name", name)]));
    }
    Stage::new(&location)
        .run(installer, &mut |staged| {
            installer_command(staged, &original_temp, start_minimized)
                .spawn()
                .map(|_| ())
        })
        .map_err(|e| match e {
            StageError::Prepare(e) => unsafe_staging(&dir.display().to_string(), &e.to_string()),
            StageError::Launch(e) => trf("err.update_launch", &[("err", &e.to_string())]),
        })
}

/// 移除上次更新留下的安裝檔。安裝程式重新啟動本程式時可能還沒結束，刪不掉就留待下次；
/// 本程式的 TEMP、TMP 若仍在裡面（安裝掛鉤沒有還原），也留待下次。要在持有操作鎖時呼叫。
#[cfg(windows)]
pub fn clean_update_staging() -> Result<(), String> {
    let program_files = known_folder(&FOLDERID_PROGRAM_FILES)?;
    // 沒有東西可清就不檢查位置：否則位置不符合要求時每次都失敗，會被當成安裝程式還在執行
    if !winupdate::has_leftovers(&program_files).map_err(|e| e.to_string())? {
        return Ok(());
    }
    let location = winupdate::Location::in_folder(&program_files).map_err(|u| u.to_string())?;
    if let Some(name) = winupdate::temp_inside(location.dir(), &|name| env::var_os(name)) {
        return Err(format!("{name} points into {}", location.dir().display()));
    }
    winupdate::Stage::new(&location)
        .clean()
        .map_err(|e| e.to_string())
}

/// 只讀取系統資訊、不建立排程工作，一般權限即可執行。
#[cfg(all(test, windows))]
mod autostart_tests {
    use super::*;

    #[test]
    fn current_account_is_domain_backslash_user() {
        let a = current_account().unwrap();
        assert!(crate::autostart::validate_account(&a).is_some(), "{a}");
    }

    /// 安裝程式與本程式要鎖到同一個檔案。
    #[test]
    fn the_installer_uses_the_same_lock() {
        let lock = include_str!("../windows/operation-lock.nsh");
        let dir = format!(r#"!define RDSWITCH_LOCK_DIR "$WINDIR\Logs\{OPERATION_LOCK_DIR}""#);
        assert!(lock.contains(&dir));
        let name = format!(
            r#"!define RDSWITCH_LOCK_NAME "{}""#,
            filelock::OPERATION_LOCK
        );
        assert!(lock.contains(&name));
    }

    #[test]
    fn the_uninstaller_removes_the_same_task() {
        let task = include_str!("../windows/autostart-task.nsh");
        assert!(task.contains(&format!(r#"!define RDSWITCH_TASK_NAME "{TASK_NAME}""#)));
        let limit = format!("!define RDSWITCH_MAX_TASK_BYTES {MAX_TASK_BYTES}\n");
        assert!(task.replace("\r\n", "\n").contains(&limit));
    }

    #[test]
    fn protected_roots_are_program_files() {
        let roots = protected_install_roots().unwrap();
        assert_eq!(roots.len(), 2);
        for r in &roots {
            assert!(r.is_dir(), "{}", r.display());
            assert!(r.to_string_lossy().to_lowercase().contains("program files"));
        }
    }

    /// 服務設定路徑以 Known Folder 取得的 Windows 資料夾為基準（不讀環境變數 SystemRoot）。
    #[test]
    fn service_config_dir_is_under_the_known_windows_folder() {
        let win = known_folder(&FOLDERID_WINDOWS).unwrap();
        assert!(win.join("System32").is_dir(), "{}", win.display());
        assert_eq!(windows_dir(), win);
        assert!(service_config_dir().starts_with(&win));
        assert!(service_config_dir().ends_with("RustDesk/config"));
    }

    #[test]
    fn system_tool_in_joins_under_given_dir_and_rejects_relative() {
        let dir = std::path::Path::new(r"C:\Test\System32");
        assert_eq!(
            system_tool_in(dir, SystemTool::Schtasks).unwrap(),
            dir.join("schtasks.exe")
        );
        assert!(system_tool_in(std::path::Path::new("System32"), SystemTool::Schtasks).is_err());
        assert!(system_tool_in(std::path::Path::new(""), SystemTool::Schtasks).is_err());
    }

    /// 實際解析出的工具存在，且位於 Known Folder 的 System32 之下。
    #[test]
    fn system_tools_resolve_to_existing_files_under_system32() {
        let sys = known_folder(&FOLDERID_SYSTEM).unwrap();
        assert!(sys.starts_with(known_folder(&FOLDERID_WINDOWS).unwrap()));
        let p = system_tool(SystemTool::Schtasks).unwrap();
        assert!(p.is_absolute() && p.is_file(), "{}", p.display());
        assert!(p.starts_with(&sys), "{}", p.display());
    }

    /// 登錄讀取失敗不可當成「沒有安裝服務」。
    #[test]
    fn only_a_missing_service_counts_as_not_installed() {
        use std::io::ErrorKind;
        assert!(service_exists(Ok(r"C:\RustDesk.exe".into())));
        assert!(!service_exists(Err(ErrorKind::NotFound.into())));
        assert!(service_exists(Err(ErrorKind::PermissionDenied.into())));
        assert!(service_exists(Err(ErrorKind::InvalidData.into())));
    }

    /// 備援的安裝位置只來自受保護的 Program Files，不受環境變數 ProgramFiles 影響。
    #[test]
    fn default_install_candidates_are_under_protected_roots() {
        let roots = protected_install_roots().unwrap();
        let c = default_install_candidates(&roots);
        assert_eq!(c.len(), roots.len());
        for (p, r) in c.iter().zip(&roots) {
            assert!(crate::autostart::is_within(p, &roots), "{}", p.display());
            assert_eq!(p, &r.join("RustDesk").join("RustDesk.exe"));
        }
    }

    #[test]
    fn task_xml_file_is_written_as_utf16_and_removed() {
        let file = TaskXmlFile::create(&env::temp_dir(), "<Task>工具</Task>").unwrap();
        let path = file.0.clone();
        assert_eq!(
            crate::autostart::decode_task_xml(&std::fs::read(&path).unwrap()).as_deref(),
            Some("<Task>工具</Task>")
        );
        drop(file);
        assert!(!path.exists());
        assert!(TaskXmlFile::create(&path, "").is_err()); // 資料夾不存在
    }

    /// 由工作排程器自己的解析器驗證工作定義。只在記憶體中建立定義（NewTask），
    /// 不呼叫 RegisterTaskDefinition，不會登錄任何排程工作。
    #[test]
    fn task_scheduler_accepts_the_definition() {
        let exe = r"C:\Program Files\R&D 工具\rdswitch.exe";
        let user = current_account().unwrap();
        let file =
            TaskXmlFile::create(&env::temp_dir(), &crate::autostart::task_xml(exe, &user)).unwrap();
        let script = "$ErrorActionPreference = 'Stop'; \
            [Console]::OutputEncoding = [Text.Encoding]::UTF8; \
            $s = New-Object -ComObject Schedule.Service; $s.Connect(); $t = $s.NewTask(0); \
            $t.XmlText = [IO.File]::ReadAllText($env:RDSWITCH_TEST_XML); \
            $a = $t.Actions.Item(1); \
            $t.Settings.DisallowStartIfOnBatteries; $t.Settings.StopIfGoingOnBatteries; \
            $t.Settings.ExecutionTimeLimit; $t.Principal.RunLevel; $t.Principal.LogonType; \
            $t.Triggers.Count; $t.Triggers.Item(1).Type; $t.Actions.Count; $a.Path; $a.Arguments";
        let powershell = known_folder(&FOLDERID_SYSTEM)
            .unwrap()
            .join("WindowsPowerShell/v1.0/powershell.exe");
        let out = command(&powershell)
            .args(["-NoProfile", "-Command", script])
            .env("RDSWITCH_TEST_XML", &file.0)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let text = String::from_utf8_lossy(&out.stdout);
        let got: Vec<&str> = text.lines().map(str::trim).collect();
        // RunLevel 1 = 最高權限、LogonType 3 = 互動式登入、觸發程序 9 = 登入時、PT0S = 不限時間
        assert_eq!(
            got,
            [
                "False",
                "False",
                "PT0S",
                "1",
                "3",
                "1",
                "9",
                "1",
                exe,
                "--minimized"
            ]
        );
    }

    /// 測試執行檔從來不是排程的目標：不論這台機器有沒有同名工作（例如已安裝的正式版），
    /// 都不可回報已啟用（以一般權限執行測試時，可能讀不到該工作而回傳錯誤）。
    #[test]
    fn task_for_another_exe_is_not_reported_as_enabled() {
        assert_ne!(autostart_enabled(), Ok(true));
    }

    /// 測試執行檔在 target 資料夾（一般使用者可寫入），必須拒絕建立排程。
    #[test]
    fn user_writable_location_is_refused() {
        let e = autostart_command_path().unwrap_err();
        assert!(e.contains("Program Files"), "{e}");
    }

    /// 不是登入者本人（或無法確認）時，在檢查位置與呼叫排程工具之前就拒絕。
    #[test]
    fn startup_task_is_not_created_for_another_account() {
        for issue in [Issue::Other, Issue::Unknown] {
            let e = set_autostart_checked(true, || Some(issue)).unwrap_err();
            let expected = account::ensure_same(Some(issue), "err.account_autostart").unwrap_err();
            assert_eq!(e, expected);
        }
    }
}

/// 以管理員權限執行 RustDesk 之前的檢查；規則本身的測試在 `winexetrust`。
#[cfg(all(test, windows))]
mod exe_trust_tests {
    use super::*;
    use winacl::Violation;
    use winexetrust::{Reason, Untrusted};

    /// 每一種原因都要有說明，並指出有問題的位置，不可把翻譯鍵或變數名稱顯示給使用者；
    /// 日誌也要留下位置與細節（SID 不可被當成機密遮掉）。
    #[test]
    fn every_refusal_names_the_place_and_the_reason() {
        let sid = "S-1-5-21-1111111111-2222222222-3333333333-1001";
        let reasons = [
            (Reason::NotLocalPath, ""),
            (Reason::Redirected, ""),
            (Reason::WrongType, ""),
            (Reason::TooMany, ""),
            (Reason::Acl(Violation::Owner(sid.into())), sid),
            (
                Reason::Acl(Violation::Writable {
                    sid: sid.into(),
                    mask: 2,
                }),
                sid,
            ),
            (Reason::Acl(Violation::NoAcl), ""),
            (Reason::Acl(Violation::UnknownEntry), ""),
            (
                Reason::Unreadable(std::io::Error::other("模擬查詢失敗")),
                "模擬查詢失敗",
            ),
        ];
        let mut seen = std::collections::BTreeSet::new();
        for (reason, detail) in reasons {
            let path = PathBuf::from(r"D:\遠端 工具\RustDesk");
            let refusal = Untrusted { path, reason };
            let logged = crate::logging::sanitize(&refusal.to_string());
            assert!(logged.contains(r"D:\遠端 工具\RustDesk"), "{logged}");
            assert!(logged.contains(detail), "{logged}");
            assert!(seen.insert(logged.clone()), "原因無法分辨：{logged}");
            let message = unprotected_exe_message(&refusal);
            assert!(message.contains(r"D:\遠端 工具\RustDesk"), "{message}");
            assert!(message.contains(detail), "{message}");
            assert!(!message.contains("trust."), "{message}");
            assert!(!message.contains(['{', '}']), "{message}");
            assert!(seen.insert(message.clone()), "原因無法分辨：{message}");
        }
    }

    /// 工作目錄與 PATH 都不沿用使用者環境，而且只指向非管理員無法寫入的資料夾。
    #[test]
    fn rustdesk_runs_from_its_own_folder_with_system_folders_only() {
        // 只組出指令，不執行；以系統內建的程式代替 RustDesk
        let program = windows_dir().join("regedit.exe");
        let exe = RustdeskExe {
            inner: winexetrust::verify(&program).unwrap(),
        };
        let command = rustdesk_command(&exe).unwrap();
        assert_eq!(command.get_program(), exe.path());
        assert_eq!(command.get_current_dir(), exe.path().parent());
        let envs: Vec<_> = command.get_envs().collect();
        let [(name, Some(path))] = envs[..] else {
            panic!("{envs:?}");
        };
        assert_eq!(name, "PATH");
        let folders: Vec<_> = env::split_paths(path).collect();
        assert_eq!(folders.len(), 4);
        for folder in folders {
            let folder = securefs::long_path(&folder).unwrap();
            let opened = securefs::open_in_place(&folder, securefs::Sharing::ReadWrite)
                .unwrap()
                .unwrap_or_else(|| panic!("{}", folder.display()));
            winacl::verify_admin_only(&opened)
                .unwrap_or_else(|e| panic!("{}: {e}", folder.display()));
        }
    }

    /// 本機真正安裝的 RustDesk 不可被誤擋。只讀取檔案資訊，不執行也不修改 RustDesk。
    /// `cargo test --lib the_installed_rustdesk_is_trusted -- --ignored --nocapture`
    #[test]
    #[ignore = "需要本機已把 RustDesk 安裝在只有系統管理員能更改的位置"]
    fn the_installed_rustdesk_is_trusted() {
        let located = locate_windows_rustdesk().unwrap();
        eprintln!("安裝位置：{}", located.display());
        let started = Instant::now();
        let exe = rustdesk_exe().unwrap_or_else(|e| panic!("{e}"));
        eprintln!(
            "確認可信：{}（檢查並持有 {} 個項目，{:?}）",
            exe.path().display(),
            exe.inner.held_count(),
            started.elapsed()
        );
        assert!(exe.path().is_file());
    }
}

#[cfg(test)]
mod elevate_tests {
    use super::*;

    /// 對方正在變更設定時一律拒絕；無法上鎖時，會影響全機的環境才拒絕。
    #[test]
    fn an_unavailable_operation_lock_fails_closed_where_settings_are_shared() {
        use filelock::LockError::{Busy, Io};
        let broken = || Io(std::io::Error::other("no locks"));
        let path = std::path::Path::new("the-lock");
        let logged = std::cell::RefCell::new(Vec::new());
        let result = |lock, strict| {
            operation_lock_result::<i32>(lock, path, strict, |m| logged.borrow_mut().push(m.into()))
        };
        for strict in [true, false] {
            assert_eq!(result(Ok(1), strict), Ok(Some(1)));
        }
        assert!(logged.borrow().is_empty());
        for strict in [true, false] {
            assert_eq!(result(Err(Busy), strict), Err(tr("err.operation_busy")));
        }
        let refused = result(Err(broken()), true).unwrap_err();
        assert!(
            refused.contains("the-lock") && refused.contains("no locks"),
            "{refused}"
        );
        assert_eq!(result(Err(broken()), false), Ok(None));
        // 每一次取得不到都要留下紀錄，並指出是哪個鎖
        let logged: Vec<String> = logged.into_inner();
        assert_eq!(logged.len(), 4);
        assert!(logged.iter().all(|m| m.contains("the-lock")), "{logged:?}");
        assert!(logged[0].contains("拒絕") && logged[2].contains("拒絕"));
        assert!(logged[3].contains("照常執行"));
    }

    /// 兩個問題的安全方向相反：查不到時，不可執行管理員操作，但要做嚴格檢查。
    #[test]
    fn unknown_elevation_is_strict_in_both_directions() {
        let unknown = Elevation::from_query(Err(std::io::Error::other("模擬查詢失敗")));
        assert_eq!(unknown, Elevation::Unknown);
        assert!(!unknown.allows_admin_operations());
        assert!(unknown.requires_strict_checks());

        let elevated = Elevation::from_query(Ok(true));
        assert!(elevated.allows_admin_operations());
        assert!(elevated.requires_strict_checks());

        let standard = Elevation::from_query(Ok(false));
        assert!(!standard.allows_admin_operations());
        assert!(!standard.requires_strict_checks());
    }

    /// 腳本已經執行過就不可宣稱「未做任何變更」：成功時設定已生效，失敗時結果不明。
    #[test]
    fn a_finished_script_is_never_reported_as_unchanged() {
        assert_eq!(
            elevated_run_error(RunError::TimedOut),
            Err(tr("err.elevate_timeout"))
        );
        let ok = std::process::ExitStatus::default();
        assert_eq!(
            elevated_run_error(RunError::OutputHeld(ok)),
            Ok(Err(tr("err.command_output_held")))
        );
        #[cfg(unix)]
        let failed = std::os::unix::process::ExitStatusExt::from_raw(1 << 8);
        #[cfg(windows)]
        let failed = std::os::windows::process::ExitStatusExt::from_raw(1);
        assert_eq!(
            elevated_run_error(RunError::OutputHeld(failed)),
            Err(tr("err.elevate_unknown"))
        );
    }

    /// 讀不到排程內容時要提醒使用者，不可當成沒有排程。
    #[cfg(windows)]
    #[test]
    fn an_unreadable_task_is_shown_as_foreign() {
        assert_eq!(
            foreign_command(Err("denied".into())),
            Some(tr("autostart.unknown_command"))
        );
        assert_eq!(foreign_command(Ok(TaskStatus::ThisExe)), None);
        assert_eq!(foreign_command(Ok(TaskStatus::Inactive)), None);
    }

    /// 查詢逾時或異常結束不代表沒有排程，否則會把「刪不掉」誤報成已刪除。
    #[cfg(windows)]
    #[test]
    fn a_failed_task_query_is_not_reported_as_missing() {
        use std::os::windows::process::ExitStatusExt;
        let exited = |code| {
            Ok(std::process::Output {
                status: std::process::ExitStatus::from_raw(code),
                stdout: vec![],
                stderr: vec![],
            })
        };
        assert_eq!(task_exists(exited(0)), Ok(true));
        assert_eq!(task_exists(exited(1)), Ok(false));
        let ok = std::process::ExitStatus::default();
        for failed in [
            exited(0xC000_0142),
            Err(RunError::TimedOut),
            Err(RunError::OutputHeld(ok)),
            Err(RunError::Io(std::io::Error::other("x"))),
        ] {
            assert!(task_exists(failed).is_err());
        }
    }

    /// 提權腳本固定的 HOME 必須通過 elevate 的驗證，且就是服務設定所在的家目錄。
    #[test]
    fn root_home_is_accepted_and_matches_the_service_config_dir() {
        let script = elevate::build_script(&elevate::Plan {
            exe: "/usr/bin/rustdesk",
            service_query: &["/usr/bin/systemctl", "is-active", "rustdesk.service"],
            changes: &[("key", "")],
            dumps: &[],
            root_home: LINUX_ROOT_HOME,
            option_limit: RUSTDESK_LIMIT,
            lock_wait: OTHERS_LIMIT,
            lock_file: ROOT_LOCK_FILE,
        })
        .unwrap();
        assert!(script.contains("HOME='/root'; export HOME;"), "{script}");
        if cfg!(all(unix, not(target_os = "macos"))) {
            assert!(service_config_dir().starts_with(LINUX_ROOT_HOME));
        }
    }
}

/// 以假的 rustdesk 行程驗證 Linux 的關閉與重新啟動。會關閉執行測試者自己的 RustDesk，
/// 因此預設不執行；請在容器或沒有開著 RustDesk 的環境以 `--ignored` 執行。
#[cfg(all(test, unix, not(target_os = "macos")))]
mod linux_gui_tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;

    /// 名稱為 rustdesk、會一直執行的假行程；由獨立的執行緒回收，不會變成殭屍行程。
    fn spawn_fake(dir: &Path, configure: impl FnOnce(&mut Command)) -> u32 {
        std::fs::create_dir_all(dir).unwrap();
        let exe = dir.join("rustdesk");
        std::fs::copy("/bin/sleep", &exe).unwrap();
        let mut c = Command::new(exe);
        c.arg("60");
        configure(&mut c);
        let mut child = c.spawn().unwrap();
        let pid = child.id();
        std::thread::spawn(move || child.wait());
        pid
    }

    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !done() {
            assert!(Instant::now() < deadline, "逾時：{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// 假的 AppImage：執行中的假行程帶有 APPDIR 與 APPIMAGE，AppImage 本身被執行時留下記號。
    struct FakeAppImage {
        root: PathBuf,
        mount: PathBuf,
        marker: PathBuf,
    }

    impl FakeAppImage {
        fn launch(tag: &str) -> Self {
            let root = env::temp_dir().join(format!("rdswitch-{tag}-{}", std::process::id()));
            let mount = root.join("mount");
            let image = root.join("My Apps").join("rustdesk.AppImage");
            let marker = root.join("started");
            std::fs::create_dir_all(image.parent().unwrap()).unwrap();
            std::fs::write(
                &image,
                format!("#!/bin/sh\necho \"run $*\" >> '{}'\n", marker.display()),
            )
            .unwrap();
            std::fs::set_permissions(&image, std::fs::Permissions::from_mode(0o755)).unwrap();
            spawn_fake(&mount.join("usr/bin"), |c| {
                c.env("APPDIR", &mount).env("APPIMAGE", &image);
            });
            wait_until("假的 GUI 啟動", || running_gui().unwrap().len() == 1);
            Self {
                root,
                mount,
                marker,
            }
        }
    }

    impl Drop for FakeAppImage {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    /// 不是目前使用者啟動的行程：不可列入、不可關閉。需以 root 執行。
    fn assert_left_running(tag: &str, configure: impl FnOnce(&mut Command)) {
        assert!(runs_as_root(), "這個測試需要 root");
        let dir = env::temp_dir().join(format!("rdswitch-{tag}-{}", std::process::id()));
        let pid = spawn_fake(&dir, configure);
        let alive = || Path::new("/proc").join(pid.to_string()).exists();
        wait_until("假的 GUI 啟動", || {
            std::fs::read_to_string(format!("/proc/{pid}/comm")).is_ok_and(|c| c == "rustdesk\n")
        });

        assert!(running_gui().unwrap().is_empty());
        assert!(stop_gui().unwrap().is_empty());
        assert!(alive());

        // SAFETY: pid 是上面啟動、尚未結束的假行程。
        unsafe { libc::kill(pid as libc::pid_t, libc::SIGKILL) };
        wait_until("假的 GUI 結束", || !alive());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    #[ignore]
    fn as_root_other_users_gui_is_left_running() {
        use std::os::unix::process::CommandExt;
        assert_left_running("other", |c| {
            c.uid(65534);
        });
    }

    /// 一般使用者執行名為 rustdesk 的 setuid root 程式：有效使用者是 root，實際使用者不是。
    #[test]
    #[ignore]
    fn as_root_setuid_process_of_another_user_is_ignored() {
        use std::os::unix::process::CommandExt;
        assert_left_running("setuid", |c| {
            // SAFETY: 只呼叫 async-signal-safe 的 setresuid，不配置記憶體。
            unsafe {
                c.pre_exec(|| match libc::setresuid(65534, 0, 0) {
                    0 => Ok(()),
                    _ => Err(std::io::Error::last_os_error()),
                })
            };
        });
    }

    /// 以 root 執行時，即使行程身分相符也不執行它宣稱的 AppImage。
    /// 環境中不可安裝 RustDesk：找不到可信的執行檔時必須回報，不退回其他來源。
    #[test]
    #[ignore]
    fn as_root_appimage_variable_is_never_executed() {
        assert!(runs_as_root(), "這個測試需要 root");
        let fake = FakeAppImage::launch("root");
        let stopped = stop_gui().unwrap();
        assert_eq!(stopped.len(), 1);
        assert_eq!(stopped[0].exe, None);
        assert_eq!(start_gui(&stopped), Err(tr("err.no_exe")));
        // 就算清單中混入偽造的路徑也一樣
        let image = fake.root.join("My Apps").join("rustdesk.AppImage");
        let forged = GuiProcess {
            exe: Some(image),
            ..stopped[0].clone()
        };
        assert!(start_gui(&[forged]).is_err());
        std::thread::sleep(Duration::from_millis(300));
        assert!(!fake.marker.exists());
    }

    /// 需以一般使用者執行（root 不採信 AppImage 的位置）。
    #[test]
    #[ignore]
    fn as_user_appimage_is_restarted_and_can_be_switched_again() {
        assert!(!runs_as_root(), "這個測試需要一般使用者");
        let fake = FakeAppImage::launch("user");
        let stopped = stop_gui().unwrap();
        std::fs::remove_dir_all(&fake.mount).unwrap(); // AppImage 結束後掛載目錄就消失
        start_gui(&stopped).unwrap();
        wait_until("由 AppImage 重新啟動", || {
            std::fs::read_to_string(&fake.marker).is_ok_and(|s| s == "run \n")
        });
        // 重新啟動的行程結束後不可留下殭屍行程，否則下次切換會逾時
        wait_until("重新啟動的行程被回收", || {
            running_gui().unwrap().is_empty()
        });
        assert!(stop_gui().unwrap().is_empty());
    }
}

#[cfg(test)]
mod gui_tests {
    use super::*;

    fn user(id: u32) -> UserIds {
        UserIds {
            effective: id,
            real: id,
        }
    }

    #[test]
    fn parse_ps_output_matches_exe_name_and_skips_background() {
        let out = "    0     0     1 /sbin/launchd\n\
  501   501   501 /Applications/RustDesk.app/Contents/MacOS/RustDesk --tray\n\
  501   501   502 /Applications/RustDesk.app/Contents/MacOS/RustDesk --server\n\
  501   501   503 /Applications/RustDesk.app/Contents/MacOS/service --service\n\
  501   501   504 /usr/bin/vim RustDesk\n\
  501   501   505 /Applications/RustDesk.app/Contents/MacOS/RustDesk\n";
        let executables = "    1 /sbin/launchd\n\
  501 /Applications/RustDesk.app/Contents/MacOS/RustDesk\n\
  502 /Applications/RustDesk.app/Contents/MacOS/RustDesk\n\
  503 /Applications/RustDesk.app/Contents/MacOS/service\n\
  504 /usr/bin/vim\n\
  505 /Applications/RustDesk.app/Contents/MacOS/RustDesk\n";
        let got = parse_ps_gui_processes(out, executables, "RustDesk", user(501));
        assert_eq!(
            got,
            [
                (
                    "501".to_string(),
                    "/Applications/RustDesk.app/Contents/MacOS/RustDesk --tray".to_string()
                ),
                (
                    "505".to_string(),
                    "/Applications/RustDesk.app/Contents/MacOS/RustDesk".to_string()
                ),
            ]
        );
        assert!(parse_ps_gui_processes("", "", "RustDesk", user(501)).is_empty());
        assert!(parse_ps_gui_processes(out, "", "RustDesk", user(501)).is_empty());
    }

    #[test]
    fn parse_ps_output_handles_spaces_in_the_exe_path() {
        let commands = "501 501 20 /Users/a/My Apps/RustDesk.app/Contents/MacOS/RustDesk --tray\n\
501 501 21 /Users/a/My Apps/RustDesk.app/Contents/MacOS/RustDesk --server\n\
501 501 22 /Users/a/Rust Desk/RustDesk Helper --x\n\
501 501 23 /Volumes/RustDesk - Beta/RustDesk.app/Contents/MacOS/RustDesk\n";
        let executables = "20 /Users/a/My Apps/RustDesk.app/Contents/MacOS/RustDesk\n\
21 /Users/a/My Apps/RustDesk.app/Contents/MacOS/RustDesk\n\
22 /Users/a/Rust Desk/RustDesk Helper\n\
23 /Volumes/RustDesk - Beta/RustDesk.app/Contents/MacOS/RustDesk\n";
        assert_eq!(
            parse_ps_gui_processes(commands, executables, "RustDesk", user(501)),
            [
                (
                    "20".to_string(),
                    "/Users/a/My Apps/RustDesk.app/Contents/MacOS/RustDesk --tray".to_string()
                ),
                (
                    "23".to_string(),
                    "/Volumes/RustDesk - Beta/RustDesk.app/Contents/MacOS/RustDesk".to_string()
                ),
            ]
        );
    }

    /// 快速切換使用者時，其他人的 RustDesk 也會出現在 ps 的輸出中。
    #[test]
    fn parse_ps_output_skips_other_users_and_malformed_lines() {
        let out = "501 501 10 /Applications/RustDesk.app/Contents/MacOS/RustDesk\n\
502 502 11 /Applications/RustDesk.app/Contents/MacOS/RustDesk\n\
  0   0 12 /Applications/RustDesk.app/Contents/MacOS/RustDesk\n\
 -2  -2 13 /Applications/RustDesk.app/Contents/MacOS/RustDesk\n\
  x   x 14 /Applications/RustDesk.app/Contents/MacOS/RustDesk\n\
  0 502 15 /Applications/RustDesk.app/Contents/MacOS/RustDesk\n\
502   0 16 /Applications/RustDesk.app/Contents/MacOS/RustDesk\n\
502\n502 502 17\n\n";
        let executables: String = (10..=17)
            .map(|pid| format!("{pid} /Applications/RustDesk.app/Contents/MacOS/RustDesk\n"))
            .collect();
        let pids: Vec<String> = parse_ps_gui_processes(out, &executables, "RustDesk", user(502))
            .into_iter()
            .map(|(pid, _)| pid)
            .collect();
        assert_eq!(pids, ["11"]);
    }

    #[test]
    fn pgrep_is_limited_to_the_given_user() {
        let ids = UserIds {
            effective: 0,
            real: 1000,
        };
        assert_eq!(
            pgrep_args(ids),
            ["-u", "0", "-U", "1000", "-xa", "rustdesk"]
        );
    }

    /// 以真的 ps 驗證欄位格式：找得到路徑含空白的行程，且只屬於目前的使用者。
    #[cfg(target_os = "macos")]
    #[test]
    fn real_ps_output_finds_a_process_in_a_path_with_spaces() {
        let dir = env::temp_dir().join(format!("rdswitch ps {}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("rdswitch-fake-gui");
        std::os::unix::fs::symlink("/bin/sleep", &exe).unwrap();
        let mut child = Command::new(&exe).arg("60").spawn().unwrap();
        let pid = child.id().to_string();

        let commands = ps_columns(&["uid", "ruid", "pid", "command"]);
        let executables = ps_columns(&["pid", "comm"]);
        child.kill().unwrap();
        child.wait().unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        let (commands, executables) = (commands.unwrap(), executables.unwrap());
        let found = |ids| {
            parse_ps_gui_processes(&commands, &executables, "rdswitch-fake-gui", ids)
                .iter()
                .any(|(p, _)| *p == pid)
        };
        let me = UserIds::current();
        assert!(found(me));
        for other in [
            UserIds {
                effective: me.effective + 1,
                ..me
            },
            UserIds {
                real: me.real + 1,
                ..me
            },
        ] {
            assert!(!found(other));
        }
    }

    #[test]
    fn exe_from_command_line_handles_quotes() {
        assert_eq!(
            exe_from_command_line(r#""C:\Tools\rust desk\rustdesk.exe" --tray"#).as_deref(),
            Some(r"C:\Tools\rust desk\rustdesk.exe")
        );
        assert_eq!(
            exe_from_command_line("/usr/bin/rustdesk --tray").as_deref(),
            Some("/usr/bin/rustdesk")
        );
        assert_eq!(exe_from_command_line("   "), None);
        assert_eq!(exe_from_command_line("\"\" x"), None);
    }

    fn gui(pid: &str, cmd: &str) -> GuiProcess {
        GuiProcess::from_command_line(pid.to_string(), None, cmd).unwrap()
    }

    #[test]
    fn exited_only_keeps_just_confirmed_exits() {
        // 命令列相同也要能分辨是不是同一個行程
        let stopped = vec![gui("1", "rustdesk --tray"), gui("2", "rustdesk --tray")];
        assert_eq!(
            exited_only(stopped.clone(), &[gui("2", "rustdesk --tray")]),
            [gui("1", "rustdesk --tray")]
        );
        assert_eq!(exited_only(stopped.clone(), &[]), stopped);
    }

    #[test]
    fn gui_process_keeps_the_tray_flag_and_skips_background() {
        assert!(gui("1", "rustdesk --tray").tray);
        assert!(!gui("1", "rustdesk").tray);
        for cmd in ["rustdesk --service", "rustdesk --server"] {
            assert_eq!(
                GuiProcess::from_command_line("1".to_string(), None, cmd),
                None
            );
        }
    }

    #[cfg(windows)]
    #[test]
    fn service_image_path_is_parsed_with_and_without_quotes() {
        for (value, want) in [
            (
                r#""D:\遠端 工具\RustDesk\RustDesk.exe" --service"#,
                Some(r"D:\遠端 工具\RustDesk\RustDesk.exe"),
            ),
            (
                r"D:\遠端 工具\RustDesk.exe --service",
                Some(r"D:\遠端 工具\RustDesk.exe"),
            ),
            (r"C:\RustDesk.exe", Some(r"C:\RustDesk.exe")),
            ("", None),
            (r#""" --service"#, None),
        ] {
            assert_eq!(exe_from_service_image_path(value), want, "{value}");
        }
    }

    /// 重新啟動用的是作業系統回報的路徑，並沿用 --tray。
    #[cfg(windows)]
    #[test]
    fn restart_uses_the_reported_path_and_keeps_tray() {
        let exe = std::env::current_exe().unwrap(); // 任何存在的檔案都可以，這裡不會真的啟動
        for (cmd, want) in [
            (r"C:\forged.exe --tray", &["--tray"][..]),
            (r"C:\forged.exe", &[]),
        ] {
            let g = GuiProcess::from_command_line("1".to_string(), Some(exe.clone()), cmd).unwrap();
            let launched = std::cell::RefCell::new(vec![]);
            restart_windows_gui(&[g], &|exe, args| {
                assert_eq!(args, want);
                launched.borrow_mut().push(exe.to_path_buf());
                Ok(())
            })
            .unwrap();
            assert_eq!(launched.into_inner(), std::slice::from_ref(&exe));
        }
    }

    /// 降權失敗必須回報，而且只嘗試那一次（沒有改用其他方式啟動的退路）。
    #[cfg(windows)]
    #[test]
    fn restart_failure_is_reported_without_a_fallback() {
        use winlaunch::LaunchError;
        let g = GuiProcess {
            pid: "1".to_string(),
            exe: Some(std::env::current_exe().unwrap()),
            tray: true,
        };
        let failures: [fn() -> LaunchError; 3] = [
            || LaunchError::NoDesktop,
            || LaunchError::DesktopElevated,
            || LaunchError::Os(std::io::Error::other("模擬降權失敗")),
        ];
        for failure in failures {
            let calls = std::cell::Cell::new(0);
            let message = restart_windows_gui(std::slice::from_ref(&g), &|_, _| {
                calls.set(calls.get() + 1);
                Err(failure())
            })
            .unwrap_err();
            assert_eq!(calls.get(), 1);
            assert!(message.contains("RustDesk"), "{message}"); // 四種語言都含產品名稱
            if let LaunchError::Os(e) = failure() {
                assert!(message.contains(&e.to_string()), "{message}");
            }
        }
    }

    /// 完整流程（以無害的替身代替 RustDesk）：中文路徑的 GUI 關閉後，要找得回同一個執行檔；
    /// 背景行程不可被關閉。
    #[cfg(windows)]
    #[test]
    fn stopping_a_gui_in_a_non_ascii_path_keeps_its_real_path_and_spares_background() {
        let mut s = winproc::test_support::StandIn::new("stop");
        let tray = s.spawn("--tray");
        let background = s.spawn("--server");
        let stopped = stop_windows_gui(&s.image_name).unwrap();
        assert_eq!(stopped.len(), 1);
        assert_eq!(stopped[0].pid, tray.to_string());
        assert!(stopped[0].tray);
        let exe = original_gui_exe(&stopped).unwrap();
        assert_eq!(
            std::fs::canonicalize(exe).unwrap(),
            std::fs::canonicalize(s.exe()).unwrap()
        );
        // 剛被結束的行程可能還沒完全退出，這時查詢也不可以失敗（stop_gui 會馬上開始輪詢）
        windows_gui(&s.image_name).unwrap();
        for p in winproc::in_current_session(&s.image_name).unwrap() {
            assert!(p.pid() == background || p.exited_within(STOP_TIMEOUT).unwrap());
        }
        let left = winproc::in_current_session(&s.image_name).unwrap();
        assert_eq!(
            left.iter().map(|p| p.pid()).collect::<Vec<_>>(),
            [background]
        );
    }

    #[test]
    fn parse_gui_processes_skips_background_and_blank() {
        let out = "101 rustdesk --service\n102 /usr/bin/rustdesk --tray\n\n103 rustdesk --server\n104 rustdesk\n";
        let got = parse_gui_processes(out);
        assert_eq!(
            got,
            [
                ("102".to_string(), "/usr/bin/rustdesk --tray".to_string()),
                ("104".to_string(), "rustdesk".to_string()),
            ]
        );
        assert!(parse_gui_processes("").is_empty());
    }
}
