// 帳號的比對規則為純函式，所有平台都編譯以便測試；實際只有 Windows 會換成另一個帳號
#[cfg_attr(not(windows), allow(dead_code))]
mod account;
mod atomicfile;
// 純函式，所有平台都編譯以便測試；實際只在 Windows 的開機排程使用
#[cfg_attr(not(windows), allow(dead_code))]
mod autostart;
mod backup;
mod cache;
mod elevate;
mod gate;
mod i18n;
mod logging;
// macOS root 小工具的核心，由 helper/main.rs 使用（docs/adr/0001）；主程式只用到型別與查詢的部分。
// 所有平台都編譯，讓三個平台的 CI 都會檢查與測試
#[allow(dead_code)]
mod machelper;
mod parse;
// macOS 伺服器切換服務的介面端。除了 `system` 都不分平台，實際只有 macOS 能使用
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod passwordless;
mod platform;
mod probe;
mod profiles;
mod settings;
mod switch;
mod tomledit;
// 判斷邏輯為純函式，所有平台都編譯以便測試；實際上 Linux 用於提權執行 RustDesk，
// macOS 用於更新，各只用到一部分
#[allow(dead_code)]
mod trust;
mod updater;
mod validate;

use account::Restrictions;
use cache::Cache;
use gate::{Closing, OPERATIONS};
use i18n::{tr, trf};
use profiles::Profile;
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;
use tauri::menu::{
    CheckMenuItem, CheckMenuItemBuilder, IsMenuItem, Menu, MenuBuilder, MenuItemBuilder,
    SubmenuBuilder,
};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, RunEvent, WebviewWindowBuilder, WindowEvent, Wry};
#[cfg(not(windows))]
use tauri_plugin_autostart::ManagerExt as _;

const TRAY_ID: &str = "main";
/// 作業系統直接要求結束（例如 macOS 的 Cmd+Q）時，最多等進行中的操作多久。
const EXIT_WAIT: Duration = Duration::from_secs(90);
/// 從選單結束時，最多等安裝更新多久：密碼視窗的 5 分鐘，加上安裝的時間。
/// 之後不等也安全：安裝由系統的安裝程式自行做完，見 `linuxupdate` 與 `macupdate`。
const INSTALL_WAIT: Duration = Duration::from_secs(7 * 60);

/// 要啟動外部程式才能得知的狀態。查詢可能要數秒，不可在主執行緒進行。
#[derive(Clone)]
struct Observed {
    /// 執行本程式的帳號是不是登入者。
    account: account::Status,
    /// 見 `profiles::current`。
    current: Option<Profile>,
    autostart: bool,
    /// 見 `foreign_autostart_task`。
    autostart_foreign: Option<String>,
}

/// 系統匣選單與主視窗接連更新時共用同一次查詢；使用者在別處改了設定，最多這麼久之後就會重新查詢。
static OBSERVED: Cache<Observed> = Cache::new(Duration::from_secs(10));

fn observe(app: &AppHandle) -> Observed {
    OBSERVED.get(|| {
        let account = platform::account_status();
        Observed {
            account,
            current: profiles::current(account),
            // 只供顯示；查不到時顯示為未啟用（原因已寫入日誌）
            autostart: autostart_enabled(app).unwrap_or(false),
            autostart_foreign: foreign_autostart_task(),
        }
    })
}

#[derive(Serialize, Clone)]
struct Toast {
    ok: bool,
    msg: String,
    /// 這則訊息是哪一個操作的結果（前端呼叫時給的編號）；不是由前端發起的操作為 `None`。
    op: Option<u32>,
}

const MAIN_WINDOW: &str = "main";

/// 依 tauri.conf.json 的設定建立主視窗。設定檔裡是 `create: false`，不由 Tauri 自動建立，才能指定
/// `webview_data`：WebView 的使用者資料夾（見 `platform::secure_webview`），`None` 代表預設的位置。
fn create_main_window(app: &AppHandle, webview_data: Option<PathBuf>) -> tauri::Result<()> {
    let windows = &app.config().app.windows;
    let config = windows
        .iter()
        .find(|w| w.label == MAIN_WINDOW)
        .ok_or(tauri::Error::WindowNotFound)?;
    let mut builder = WebviewWindowBuilder::from_config(app, config)?;
    if let Some(folder) = webview_data {
        builder = builder.data_directory(folder);
    }
    builder.build()?;
    Ok(())
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window(MAIN_WINDOW) {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn toast(app: &AppHandle, ok: bool, msg: impl Into<String>) {
    toast_for(app, None, ok, msg);
}

/// 通知前端編號為 `op` 的操作結果。
fn toast_for(app: &AppHandle, op: Option<u32>, ok: bool, msg: impl Into<String>) {
    let _ = app.emit(
        "toast",
        Toast {
            ok,
            msg: msg.into(),
            op,
        },
    );
    if !ok {
        show_window(app); // 失敗時一定要讓使用者看到
    }
}

/// 目前生效的設定在畫面上的名稱：相符的 profile 名稱；都不相符時顯示伺服器位址。
/// `current` 由呼叫端查詢一次後傳入（已安裝服務時每次查詢都要啟動 RustDesk）；`None` 代表無法得知。
fn current_label(ps: &[Profile], current: Option<&Profile>) -> String {
    let Some(current) = current else {
        return tr("tray.unknown");
    };
    // Default 的四個欄位都是空的，所以目前沒有任何自訂時會比對到 Default
    if let Some(p) = ps.iter().find(|p| p.same_config(current)) {
        p.name.clone()
    } else if !current.server.is_empty() {
        current.server.clone()
    } else if current.is_empty_config() {
        tr("tray.official")
    } else {
        tr("tray.custom") // 官方伺服器，但中繼、API 或公鑰是自訂的
    }
}

// ---- 開機自動啟動：Windows 用最高權限排程工作，其他平台用 plugin ----

/// 目前是否開機自動啟動；查不到時記入日誌並回傳錯誤。
#[allow(unused_variables)]
fn autostart_enabled(app: &AppHandle) -> Result<bool, String> {
    static UNKNOWN: logging::OnChange = logging::OnChange::new();
    #[cfg(windows)]
    let query = platform::autostart_enabled();
    #[cfg(not(windows))]
    let query = app.autolaunch().is_enabled().map_err(|e| e.to_string());
    UNKNOWN.observe(query.as_ref().err().cloned(), |reason| {
        logging::warn(
            "autostart",
            &format!("無法查詢是否已開機自動啟動：{reason}"),
        )
    });
    query.map_err(|e| trf("err.autostart_query", &[("err", &e)]))
}

const AUTOSTART_ON: &str = "autostart:on";
const AUTOSTART_OFF: &str = "autostart:off";

/// 選單項目的 ID 帶著「點了之後要變成什麼」，由使用者看到的狀態決定。執行時才看目前狀態的話，
/// 等待期間連點兩下，第二下會把第一下的結果又改回去。
fn autostart_item_id(shown: bool) -> &'static str {
    if shown {
        AUTOSTART_OFF
    } else {
        AUTOSTART_ON
    }
}

/// 變更成 `target`；已經是這個狀態就不做事。不知道目前的狀態時不變更並回報原因。
fn change_to(
    target: bool,
    current: Result<bool, String>,
    set: impl FnOnce(bool) -> Result<(), String>,
) -> Result<(), String> {
    if current? == target {
        return Ok(());
    }
    set(target)
}

/// 開機時會以最高權限執行「別的程式」的排程（例如舊版留下的），回傳它的路徑。
/// 只有 Windows 使用最高權限的排程，其他平台沒有這個問題。
fn foreign_autostart_task() -> Option<String> {
    #[cfg(windows)]
    {
        platform::foreign_autostart_task()
    }
    #[cfg(not(windows))]
    {
        None
    }
}

/// 操作紀錄的對象。同名排程原本指向別的程式時要分得出來：關閉是移除它，開啟是覆蓋它，
/// 都不是單純切換本程式的設定。
fn autostart_audit_target(enabled: bool, foreign_task: bool) -> &'static str {
    match (enabled, foreign_task) {
        (true, false) => "on",
        (true, true) => "on (replace other_exe task)",
        (false, false) => "off",
        (false, true) => "off (remove other_exe task)",
    }
}

/// 開機自動啟動的帳號檢查，在取得操作鎖之前呼叫。只有 Windows 會換成另一個帳號。
#[allow(unused_variables)]
fn check_autostart_account(enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    checked_first(
        "autostart.set",
        autostart_audit_target(enabled, false),
        || platform::ensure_autostart_account(enabled),
    )?;
    Ok(())
}

/// 同 `run_exclusive`。沒有執行時不查詢排程原本指向哪裡，只記要變成什麼。
fn run_autostart(enabled: bool, f: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    run_exclusive("autostart.set", autostart_audit_target(enabled, false), f)
}

fn set_autostart_inner(app: &AppHandle, enabled: bool) -> Result<(), String> {
    let target = autostart_audit_target(enabled, foreign_autostart_task().is_some());
    let result = logging::audited("autostart.set", target, || apply_autostart(app, enabled));
    OBSERVED.invalidate();
    result
}

#[allow(unused_variables)]
fn apply_autostart(app: &AppHandle, enabled: bool) -> Result<(), String> {
    #[cfg(windows)]
    {
        platform::set_autostart(enabled)
    }
    #[cfg(not(windows))]
    {
        let al = app.autolaunch();
        (if enabled { al.enable() } else { al.disable() }).map_err(|e| e.to_string())
    }
}

/// 是不是目前生效的設定；無法得知目前設定時，沒有任何一個是。
fn is_active(p: &Profile, current: Option<&Profile>) -> bool {
    current.is_some_and(|c| p.same_config(c))
}

fn profile_item(
    app: &AppHandle,
    p: &Profile,
    current: Option<&Profile>,
    enabled: bool,
) -> tauri::Result<CheckMenuItem<Wry>> {
    let label = if profiles::is_default_name(&p.name) {
        trf("tray.default_item", &[("name", &p.name)])
    } else {
        p.name.clone()
    };
    CheckMenuItemBuilder::with_id(format!("use:{}", p.name), label)
        .checked(is_active(p, current))
        .enabled(enabled)
        .build(app)
}

/// 執行本程式的帳號不是登入者時的限制；沒有這個問題時不會查詢是否安裝服務。
fn account_restrictions(observed: &Observed) -> Restrictions {
    Restrictions::of(observed.account.issue(), platform::service_installed)
}

fn build_menu(app: &AppHandle, observed: &Observed) -> tauri::Result<Menu<Wry>> {
    let current = observed.current.as_ref();
    let restricted = account_restrictions(observed);
    // 讀取失敗時不能讓選單默默變空：退回內建 Default，並在選單最上方顯示錯誤
    let mut load_errors: Vec<String> = Vec::new();
    let ps = profiles::all().unwrap_or_else(|e| {
        load_errors.push(e);
        vec![profiles::default_profile()]
    });
    let fav = profiles::load_favorites().unwrap_or_else(|e| {
        load_errors.push(e);
        Vec::new()
    });
    load_errors.extend(settings::load().err());
    for e in &load_errors {
        logging::error("tray", e);
    }
    let (favs, others): (Vec<&Profile>, Vec<&Profile>) =
        ps.iter().partition(|p| fav.contains(&p.name));

    let fav_items = favs
        .iter()
        .map(|p| profile_item(app, p, current, !restricted.switch))
        .collect::<tauri::Result<Vec<_>>>()?;
    let other_items = others
        .iter()
        .map(|p| profile_item(app, p, current, !restricted.switch))
        .collect::<tauri::Result<Vec<_>>>()?;

    let update_item = match updater::pending_info(app) {
        Some(u) => Some(
            MenuItemBuilder::with_id("update", trf("tray.update", &[("version", &u.version)]))
                .build(app)?,
        ),
        None => None,
    };
    let header = MenuItemBuilder::with_id(
        "current",
        trf("tray.current", &[("name", &current_label(&ps, current))]),
    )
    .enabled(false)
    .build(app)?;
    let error_items = load_errors
        .iter()
        .enumerate()
        .map(|(i, e)| {
            MenuItemBuilder::with_id(
                format!("load-error:{i}"),
                trf("tray.load_error", &[("err", e)]),
            )
            .enabled(false)
            .build(app)
        })
        .collect::<tauri::Result<Vec<_>>>()?;
    let mut mb = MenuBuilder::new(app);
    for it in &error_items {
        mb = mb.item(it);
    }
    if !error_items.is_empty() {
        mb = mb.separator();
    }
    if let Some(it) = &update_item {
        mb = mb.item(it).separator();
    }
    let mut mb = mb.item(&header);
    if restricted.switch {
        // 選單放不下完整說明，只指出要到主視窗看
        let notice = MenuItemBuilder::with_id("switch-blocked", tr("tray.switch_blocked"))
            .enabled(false)
            .build(app)?;
        mb = mb.item(&notice);
    }
    let mut mb = mb.separator();
    if fav_items.is_empty() {
        // 還沒有最愛：全部直接列出
        for it in &other_items {
            mb = mb.item(it);
        }
    } else {
        // 最愛直接列出，其餘收進子選單
        for it in &fav_items {
            mb = mb.item(it);
        }
        if !other_items.is_empty() {
            let refs: Vec<&dyn IsMenuItem<Wry>> = other_items
                .iter()
                .map(|i| i as &dyn IsMenuItem<Wry>)
                .collect();
            let sub = SubmenuBuilder::new(app, tr("tray.more"))
                .items(&refs)
                .build()?;
            mb = mb.separator().item(&sub);
        }
    }

    let autostart =
        CheckMenuItemBuilder::with_id(autostart_item_id(observed.autostart), tr("tray.autostart"))
            .checked(observed.autostart)
            .enabled(observed.autostart || !restricted.autostart)
            .build(app)?;

    mb.separator()
        .text("manage", tr("tray.open"))
        .separator()
        .item(&autostart)
        .separator()
        .text("quit", tr("tray.quit"))
        .build()
}

/// 啟動時先顯示的選單：查詢目前設定之前就能開啟視窗與結束程式。
fn initial_menu(app: &AppHandle) -> tauri::Result<Menu<Wry>> {
    MenuBuilder::new(app)
        .text("manage", tr("tray.open"))
        .separator()
        .text("quit", tr("tray.quit"))
        .build()
}

/// 更新系統匣選單並通知主視窗。會查詢外部程式，不可在主執行緒呼叫。
fn refresh_tray(app: &AppHandle) {
    // 依序進行，較早開始的更新才不會蓋掉較新的內容
    static REFRESHING: Mutex<()> = Mutex::new(());
    let _refreshing = REFRESHING.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let observed = observe(app);
        match build_menu(app, &observed) {
            Ok(m) => {
                if let Err(e) = tray.set_menu(Some(m)) {
                    logging::error("tray", &format!("設定系統匣選單失敗：{e}"));
                }
            }
            Err(e) => logging::error("tray", &format!("建立系統匣選單失敗：{e}")),
        }
        let ps = profiles::all().unwrap_or_else(|_| vec![profiles::default_profile()]);
        let what = current_label(&ps, observed.current.as_ref());
        let _ = tray.set_tooltip(Some(trf("tray.tooltip", &[("name", &what)])));
    }
    let _ = app.emit("changed", ());
}

/// 操作還沒開始就被拒絕時，留下失敗的操作紀錄，與操作本身失敗時相同。
fn record_refusal(action: &str, target: &str, reason: &str) {
    logging::in_scope(&logging::new_correlation_id(), || {
        logging::failure(action, target, reason)
    });
}

/// 取得操作鎖之前的檢查；不通過時留下操作紀錄。
fn checked_first(
    action: &str,
    target: &str,
    check: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    check().inspect_err(|e| record_refusal(action, target, e))
}

/// 執行與其他行程互斥、自己會記錄結果的操作；等不到其他行程而沒有執行時，由這裡記錄。
fn run_exclusive<T>(
    action: &str,
    target: &str,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    OPERATIONS.run(|e| record_refusal(action, target, e), f)
}

fn do_switch(name: &str) -> Result<(), String> {
    checked_first("profile.switch", name, profiles::ensure_account)?;
    run_exclusive("profile.switch", name, || {
        let result = logging::audited("profile.switch", name, || {
            // 切換途中行程可能被結束，先留下「已開始」
            logging::audit("profile.switch", name, logging::Outcome::Started);
            profiles::apply(&profiles::find(name)?)
        });
        OBSERVED.invalidate(); // 失敗時也可能只還原了一部分
        result
    })
}

/// 在背景執行緒切換，完成後以 toast 事件通知；`op` 原樣帶回，讓前端認得是哪一次切換。
fn switch_async(app: AppHandle, name: String, op: Option<u32>) {
    std::thread::spawn(move || {
        match do_switch(&name) {
            Ok(()) => toast_for(&app, op, true, trf("toast.switched", &[("name", &name)])),
            Err(e) => toast_for(&app, op, false, e),
        }
        refresh_tray(&app);
    });
}

/// 等進行中的操作做完再結束，避免留下只改了一半的設定，或 RustDesk 被關閉後沒有重新開啟。
fn quit(app: &AppHandle) {
    logging::info("app", "使用者結束程式");
    if OPERATIONS.is_busy() {
        show_window(app);
        toast(app, true, tr("toast.quit_waiting"));
    }
    let app = app.clone();
    std::thread::spawn(move || match OPERATIONS.close(INSTALL_WAIT) {
        Closing::Closed => app.exit(0),
        Closing::Failed => logging::warn("app", "等待期間有操作失敗，取消結束以顯示錯誤"),
        Closing::Abandoned => {
            logging::warn("app", "安裝更新太久沒有完成，不再等待；安裝程式會自行做完");
            app.exit(0);
        }
    });
}

fn handle_menu(app: &AppHandle, id: &str) {
    match id {
        "quit" => quit(app),
        "manage" | "update" => show_window(app),
        AUTOSTART_ON | AUTOSTART_OFF => {
            let app = app.clone();
            let target = id == AUTOSTART_ON;
            std::thread::spawn(move || {
                let changed = check_autostart_account(target).and_then(|()| {
                    run_autostart(target, || {
                        change_to(target, autostart_enabled(&app), |on| {
                            set_autostart_inner(&app, on)
                        })
                    })
                });
                if let Err(e) = changed {
                    toast(&app, false, e);
                }
                OBSERVED.invalidate(); // 沒有變更時，選單顯示的可能就是過時的狀態
                refresh_tray(&app);
            });
        }
        other => {
            if let Some(name) = other.strip_prefix("use:") {
                switch_async(app.clone(), name.to_string(), None);
            }
        }
    }
}

// ---- 前端呼叫的命令 ----

#[derive(Serialize)]
struct State {
    platform: &'static str,
    elevated: bool,
    /// RustDesk 已安裝為系統服務：切換需要系統管理員/root，且目前無法取得（請以提升權限重新啟動）。
    needs_admin: bool,
    /// RustDesk 已安裝為系統服務，但這個平台不支援切換（macOS）；提升權限也無效，要先安裝伺服器切換服務。
    service_unsupported: bool,
    /// macOS 的伺服器切換服務已開啟而且可以使用。
    passwordless: bool,
    /// 執行本程式的帳號不是（或無法確認是）登入者時，已翻譯的說明；前端據此顯示警告。
    account_warning: Option<String>,
    /// 因為上述原因停用切換，以及停用「開啟」開機自動啟動（仍可關閉）。
    switch_blocked: bool,
    autostart_blocked: bool,
    autostart: bool,
    /// 同名的開機排程會以最高權限執行別的程式：它的路徑。前端據此顯示警告與移除按鈕。
    autostart_foreign: Option<String>,
    /// 有效語言代碼（已解析 auto）與使用者的設定值（auto 或代碼）
    lang: &'static str,
    lang_setting: String,
    /// 目前執行的版本，以及已找到、等待使用者決定的更新
    version: String,
    update: Option<updater::UpdateInfo>,
    /// 目前生效的 ID 伺服器位址（空字串 = 官方預設）；哪個 profile 使用中見 `ProfileView::active`。
    current: String,
    /// 無法得知目前的設定（見 `profiles::current`）；此時 `current` 是空字串，不代表官方預設。
    current_unknown: bool,
    profiles: Vec<ProfileView>,
    /// 最愛檔損毀（或無法讀取）時的已翻譯錯誤訊息；此時 `profiles` 的最愛一律視為空，
    /// 原檔不會被修改。前端據此顯示警告並停用星號。
    favorites_error: Option<String>,
}

/// 主視窗上方要顯示哪一種與系統服務有關的警告（至多一種）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ServiceWarning {
    None,
    /// 需要以提升權限重新啟動本程式（Windows 未以管理員執行、或 Linux 沒有 pkexec）。
    NeedsAdmin,
    /// 平台不支援切換服務型態的 RustDesk（macOS），提升權限也無效，不可叫使用者重新啟動。
    Unsupported,
}

impl ServiceWarning {
    fn of(service: bool, supported: bool, elevated: bool, can_elevate: bool) -> Self {
        match (service, supported) {
            (false, _) => Self::None,
            (true, false) => Self::Unsupported,
            (true, true) if !elevated && !can_elevate => Self::NeedsAdmin,
            (true, true) => Self::None,
        }
    }
}

#[derive(Serialize)]
struct ProfileView {
    #[serde(flatten)]
    profile: Profile,
    /// 內建的 Default：不可修改、不可刪除。
    builtin: bool,
    favorite: bool,
    /// 四個欄位都與目前生效的設定相同（使用中）。
    active: bool,
}

/// 組出 profile 檢視。最愛讀取失敗時退回空清單並回報錯誤，不讓整個視窗打不開；
/// profiles 本身（主要資料）的錯誤由呼叫端另行傳遞。
fn build_profile_views(
    favorites: Result<Vec<String>, String>,
    profiles: Vec<Profile>,
    current: Option<&Profile>,
) -> (Vec<ProfileView>, Option<String>) {
    let (fav, favorites_error) = match favorites {
        Ok(f) => (f, None),
        Err(e) => (Vec::new(), Some(e)),
    };
    let views = profiles
        .into_iter()
        .map(|p| ProfileView {
            builtin: profiles::is_default_name(&p.name),
            favorite: fav.contains(&p.name),
            active: is_active(&p, current),
            profile: p,
        })
        .collect();
    (views, favorites_error)
}

#[tauri::command(async)]
fn get_state(app: AppHandle) -> Result<State, String> {
    let observed = observe(&app);
    let elevated = platform::elevation().allows_admin_operations();
    let service = platform::service_installed();
    let restricted = Restrictions::of(observed.account.issue(), || service);
    let passwordless = passwordless::ready();
    let warn = if passwordless {
        ServiceWarning::None
    } else {
        ServiceWarning::of(
            service,
            platform::service_switch_supported(),
            elevated,
            platform::can_elevate_on_demand(),
        )
    };
    let (profiles, favorites_error) = build_profile_views(
        profiles::load_favorites(),
        profiles::all().inspect_err(|e| logging::error("command", e))?,
        observed.current.as_ref(),
    );
    Ok(State {
        platform: std::env::consts::OS,
        elevated,
        needs_admin: warn == ServiceWarning::NeedsAdmin,
        service_unsupported: warn == ServiceWarning::Unsupported,
        passwordless,
        account_warning: restricted.warning,
        switch_blocked: restricted.switch,
        autostart_blocked: restricted.autostart,
        autostart: observed.autostart,
        autostart_foreign: observed.autostart_foreign,
        lang: i18n::get().code(),
        // 讀取失敗的原因顯示在系統匣選單；修改語言時也會回報
        lang_setting: settings::load().unwrap_or_default().language,
        version: app.package_info().version.to_string(),
        update: updater::pending_info(&app),
        current_unknown: observed.current.is_none(),
        current: observed.current.map(|c| c.server).unwrap_or_default(),
        profiles,
        favorites_error,
    })
}

#[tauri::command(async)]
fn save_profile(
    app: AppHandle,
    mut profile: Profile,
    old_name: Option<String>,
) -> Result<(), String> {
    profile.name = profile.name.trim().to_string();
    if profile.name.is_empty() {
        return Err(tr("err.name_required"));
    }
    // 只記名稱（改名時含原名稱），不記任何欄位值
    let (action, target) = match old_name.as_deref() {
        None => ("profile.create", profile.name.clone()),
        Some(old) if old == profile.name => ("profile.update", profile.name.clone()),
        Some(old) => ("profile.update", format!("{old} -> {}", profile.name)),
    };
    run_exclusive(action, &target, || {
        logging::audited(action, &target, || {
            profiles::save_as(old_name.as_deref(), profile)
        })
    })?;
    refresh_tray(&app);
    Ok(())
}

#[tauri::command(async)]
fn delete_profile(app: AppHandle, name: String) -> Result<(), String> {
    run_exclusive("profile.delete", &name, || {
        logging::audited("profile.delete", &name, || profiles::delete(&name))
    })?;
    refresh_tray(&app);
    Ok(())
}

#[tauri::command(async)]
fn set_favorite(app: AppHandle, name: String, favorite: bool) -> Result<(), String> {
    let action = if favorite {
        "profile.favorite"
    } else {
        "profile.unfavorite"
    };
    OPERATIONS.run_local(|| {
        logging::audited(action, &name, || profiles::set_favorite(&name, favorite))
    })?;
    refresh_tray(&app);
    Ok(())
}

#[tauri::command]
fn use_profile(app: AppHandle, name: String, op: u32) {
    switch_async(app, name, Some(op));
}

#[tauri::command]
fn parse_text(text: String) -> Result<Profile, String> {
    let mut p = parse::parse_server_text(&text)?;
    p.name = parse::default_name(&p.server);
    Ok(p)
}

/// 檢查各伺服器的連線狀態（TCP 與 UDP）。空字串（Default）不檢查；數量超過上限時整批拒絕。
#[tauri::command]
async fn check_servers(servers: Vec<String>) -> Result<Vec<probe::Reach>, String> {
    let targets = probe::targets(servers).map_err(|_| {
        trf(
            "err.too_many_servers",
            &[("max", &probe::MAX_SERVERS.to_string())],
        )
    })?;
    tauri::async_runtime::spawn_blocking(move || probe::probe_all(targets, Duration::from_secs(3)))
        .await
        .map_err(|e| e.to_string())
}

/// 設定語言：`auto` 跟隨系統，或指定語言代碼。立即生效並重建系統匣選單。
#[tauri::command(async)]
fn set_language(app: AppHandle, lang: String) -> Result<(), String> {
    if lang != "auto" && i18n::Lang::from_code(&lang).is_none() {
        return Err(format!("unsupported language: {lang}"));
    }
    OPERATIONS.run_local(|| {
        logging::audited("settings.language", &lang, || {
            settings::update(|s| s.language = lang.clone())
        })
    })?;
    i18n::set(i18n::resolve(&lang));
    refresh_tray(&app);
    Ok(())
}

/// 手動檢查更新。
#[tauri::command]
async fn check_update(app: AppHandle) -> Result<updater::UpdateCheck, String> {
    let r = updater::check(&app)
        .await
        .inspect_err(|e| logging::error("updater", e))?;
    // 選單最上方的「有新版本」要跟著更新
    tauri::async_runtime::spawn_blocking(move || refresh_tray(&app))
        .await
        .map_err(|e| e.to_string())?;
    Ok(r)
}

/// 使用者按「立即更新」後才會呼叫：下載、驗證簽章、安裝並重新啟動。
#[tauri::command]
async fn install_update(app: AppHandle) -> Result<(), String> {
    // Windows 的安裝程式會直接結束本行程，所以開始前就先記一筆
    let id = logging::new_correlation_id();
    let version = updater::pending_info(&app)
        .map(|u| u.version)
        .unwrap_or_default();
    logging::in_scope(&id, || {
        logging::audit("update.install", &version, logging::Outcome::Started)
    });
    updater::install(&app)
        .await
        .inspect_err(|e| logging::in_scope(&id, || logging::failure("update.install", &version, e)))
}

#[tauri::command(async)]
fn set_autostart(app: AppHandle, enabled: bool) -> Result<(), String> {
    check_autostart_account(enabled)?;
    run_autostart(enabled, || set_autostart_inner(&app, enabled))?;
    refresh_tray(&app);
    Ok(())
}

pub fn run() {
    logging::install_panic_hook();
    // 無法限制時不繼續執行（原因由 panic hook 寫入日誌）
    platform::restrict_library_search().expect("cannot restrict the DLL search path");
    // 由解除安裝程式執行時只移除資料，不讀取設定，也不啟動畫面
    if let Some(code) = platform::remove_data_if_asked(std::env::args_os().skip(1)) {
        std::process::exit(code);
    }
    // 設定檔損毀時仍要能啟動：先跟隨系統語言，錯誤由系統匣選單顯示（見 build_menu）
    i18n::set(i18n::resolve(
        &settings::load().unwrap_or_default().language,
    ));
    let context = tauri::generate_context!();
    // 必須在建立視窗、載入 WebView 等其他動作之前；只有說明要用的語言與內嵌設定先準備好
    platform::refuse_unsafe_install(updater::manual_page_in(context.config()));
    let webview_data = platform::secure_webview();
    // single-instance 必須最先註冊：再次啟動時直接叫出既有視窗
    #[allow(unused_mut)] // Windows 不註冊 autostart plugin，不會重新指派
    let mut builder = tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_window(app)
        }))
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(updater::Pending::default());
    #[cfg(not(windows))]
    {
        builder = builder.plugin(
            tauri_plugin_autostart::Builder::new()
                .args(["--minimized"])
                .build(),
        );
    }
    builder
        .invoke_handler(tauri::generate_handler![
            get_state,
            save_profile,
            delete_profile,
            use_profile,
            set_favorite,
            check_servers,
            set_language,
            check_update,
            install_update,
            parse_text,
            set_autostart,
            passwordless::commands::get_passwordless,
            passwordless::commands::install_passwordless,
            passwordless::commands::uninstall_passwordless,
            passwordless::commands::change_approvals,
            passwordless::commands::set_passwordless,
            passwordless::commands::offer_passwordless
        ])
        .on_window_event(|window, event| {
            // 關閉視窗 = 縮到系統匣；只有選單的「結束」才會真正離開
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .setup(move |app| {
            let handle = app.handle().clone();
            create_main_window(&handle, webview_data)?;
            logging::info(
                "app",
                &format!("程式啟動，版本 {}", app.package_info().version),
            );
            // 帳號的查詢太慢時畫面先顯示「無法得知」，查到之後在這裡更新
            let watcher = handle.clone();
            platform::watch_account(move || {
                OBSERVED.invalidate();
                refresh_tray(&watcher);
            });
            let menu = initial_menu(&handle)?;
            TrayIconBuilder::with_id(TRAY_ID)
                .icon(app.default_window_icon().expect("missing app icon").clone())
                .tooltip("rdswitch")
                .menu(&menu)
                .show_menu_on_left_click(false) // 左鍵開主視窗，右鍵才開選單（Linux 不支援，選單仍可用）
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_window(tray.app_handle());
                    }
                })
                .on_menu_event(|app, event| handle_menu(app, event.id().as_ref()))
                .build(app)?;
            let first = handle.clone();
            std::thread::spawn(move || refresh_tray(&first));
            updater::spawn_auto_check(handle.clone(), refresh_tray);
            if !std::env::args().any(|a| a == "--minimized") {
                show_window(&handle);
            }
            Ok(())
        })
        .build(context)
        .expect("error while running tauri application")
        .run(|_, event| {
            // 不經過選單的結束方式無法取消，只能在離開前等待；從選單結束時閘門已經關閉，不會等待
            if matches!(event, RunEvent::Exit) && !OPERATIONS.close_within(EXIT_WAIT) {
                logging::error("app", "程式結束時仍有操作在進行，設定可能不完整");
            }
        });
}

#[cfg(test)]
mod tests {
    use super::{
        autostart_audit_target, autostart_item_id, build_profile_views, change_to, current_label,
        ServiceWarning as W, AUTOSTART_OFF, AUTOSTART_ON, MAIN_WINDOW,
    };
    use crate::i18n::tr;
    use crate::profiles::Profile;

    /// 查詢失敗時不可當成「未啟用」而反過來啟用。
    #[test]
    fn an_unknown_state_is_never_changed() {
        for target in [true, false] {
            let refused = change_to(target, Err("timeout".into()), |_| panic!("不應該變更"));
            assert_eq!(refused, Err("timeout".into()));
        }
    }

    /// 同一個選單項目連點幾次，結果都是第一次點擊時要的狀態，而且只變更一次。
    #[test]
    fn repeated_clicks_do_not_undo_each_other() {
        assert_eq!(autostart_item_id(false), AUTOSTART_ON);
        assert_eq!(autostart_item_id(true), AUTOSTART_OFF);
        for shown in [true, false] {
            let target = autostart_item_id(shown) == AUTOSTART_ON;
            let (mut state, mut changes) = (shown, 0);
            for _ in 0..3 {
                change_to(target, Ok(state), |on| {
                    state = on;
                    changes += 1;
                    Ok(())
                })
                .unwrap();
            }
            assert_eq!((state, changes), (!shown, 1));
        }
        assert_eq!(
            change_to(true, Ok(false), |_| Err("x".into())),
            Err("x".into())
        );
    }

    /// 主視窗由 `create_main_window` 建立；設定檔也建立的話會重複，程式無法啟動。
    #[test]
    fn only_the_main_window_is_configured_and_tauri_does_not_create_it() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let windows = config["app"]["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0]["label"], MAIN_WINDOW);
        assert_eq!(windows[0]["create"], false);
    }

    fn prof(name: &str) -> Profile {
        Profile {
            name: name.to_string(),
            ..Profile::default()
        }
    }

    /// 移除或覆蓋指向別的程式的排程，要能和一般的開關分開辨認。
    #[test]
    fn audit_target_tells_a_foreign_task_apart() {
        assert_eq!(autostart_audit_target(true, false), "on");
        assert_eq!(autostart_audit_target(false, false), "off");
        for enabled in [true, false] {
            let target = autostart_audit_target(enabled, true);
            assert_ne!(target, autostart_audit_target(enabled, false));
            assert!(target.contains("other_exe"), "{target}");
        }
    }

    #[test]
    fn service_warning_never_asks_to_elevate_where_switching_is_unsupported() {
        // (已安裝服務, 平台支援, 已提權, 可當場提權)
        assert_eq!(W::of(false, true, false, false), W::None);
        assert_eq!(W::of(false, false, false, false), W::None);
        // macOS：不論是否已提權、能否提權，都只顯示「不支援」
        for (elevated, can) in [(false, false), (true, false), (false, true), (true, true)] {
            assert_eq!(W::of(true, false, elevated, can), W::Unsupported);
        }
        // Windows 未以管理員執行
        assert_eq!(W::of(true, true, false, false), W::NeedsAdmin);
        // Linux 可用 pkexec、或已是 root
        assert_eq!(W::of(true, true, false, true), W::None);
        assert_eq!(W::of(true, true, true, false), W::None);
    }

    #[test]
    fn views_mark_favorites_when_file_is_readable() {
        let (views, err) = build_profile_views(
            Ok(vec!["b".into()]),
            vec![prof("a"), prof("b")],
            Some(&Profile::default()),
        );
        assert_eq!(err, None);
        assert_eq!(
            views.iter().map(|v| v.favorite).collect::<Vec<_>>(),
            [false, true]
        );
    }

    fn with_key(name: &str, server: &str, key: &str) -> Profile {
        Profile {
            server: server.into(),
            key: key.into(),
            ..prof(name)
        }
    }

    /// 伺服器相同、公鑰不同的 profile：只有四欄都相符的那一個是使用中。
    #[test]
    fn active_profile_is_matched_by_every_field() {
        let ps = vec![
            prof("Default"),
            with_key("old", "h:1", "OLD"),
            with_key("new", "h:1", "NEW"),
        ];
        let active = |current: &Profile| -> Vec<bool> {
            build_profile_views(Ok(vec![]), ps.clone(), Some(current))
                .0
                .iter()
                .map(|v| v.active)
                .collect()
        };
        let current_label = |ps: &[Profile], current| current_label(ps, Some(current));
        let current = with_key("", "h:1", "NEW");
        assert_eq!(active(&current), [false, false, true]);
        assert_eq!(current_label(&ps, &current), "new");
        // 公鑰與所有 profile 都不同：不可誤稱是其中一個，顯示伺服器位址
        let other = with_key("", "h:1", "OTHER");
        assert_eq!(active(&other), [false, false, false]);
        assert_eq!(current_label(&ps, &other), "h:1");
        // 官方伺服器但公鑰是自訂的：不是 Default
        let custom = with_key("", "", "K");
        assert_eq!(active(&custom), [false, false, false]);
        assert_eq!(current_label(&ps, &custom), tr("tray.custom"));
        assert_eq!(active(&Profile::default()), [true, false, false]);
        assert_eq!(current_label(&[], &Profile::default()), tr("tray.official"));
    }

    /// 不知道目前的設定時不可猜：空白的設定檔會比對到 Default，看起來就像已經是官方預設。
    #[test]
    fn unknown_current_config_marks_nothing_as_active() {
        let ps = vec![prof("Default"), with_key("lab", "h:1", "K")];
        let (views, _) = build_profile_views(Ok(vec![]), ps.clone(), None);
        assert!(views.iter().all(|v| !v.active));
        assert_eq!(current_label(&ps, None), tr("tray.unknown"));
    }

    #[test]
    fn corrupt_favorites_fall_back_to_empty_and_report_error() {
        let (views, err) = build_profile_views(
            Err("favorites.json 格式錯誤".into()),
            vec![prof("a"), prof("b")],
            Some(&Profile::default()),
        );
        assert_eq!(err.as_deref(), Some("favorites.json 格式錯誤"));
        assert_eq!(views.len(), 2, "profiles 仍要完整回傳");
        assert!(views.iter().all(|v| !v.favorite));
    }
}
