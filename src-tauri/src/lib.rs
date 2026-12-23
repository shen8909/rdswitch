// 帳號的比對規則為純函式，所有平台都編譯以便測試；實際只有 Windows 會換成另一個帳號
#[cfg_attr(not(windows), allow(dead_code))]
mod account;
mod atomicfile;
// 純函式，所有平台都編譯以便測試；實際只在 Windows 的開機排程使用
#[cfg_attr(not(windows), allow(dead_code))]
mod autostart;
mod backup;
mod elevate;
mod i18n;
mod logging;
mod parse;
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
use i18n::{tr, trf};
use profiles::Profile;
use serde::Serialize;
use std::sync::Mutex;
use tauri::menu::{
    CheckMenuItem, CheckMenuItemBuilder, IsMenuItem, Menu, MenuBuilder, MenuItemBuilder,
    SubmenuBuilder,
};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, WindowEvent, Wry};
#[cfg(not(windows))]
use tauri_plugin_autostart::ManagerExt as _;

const TRAY_ID: &str = "main";
/// 同一時間只允許一個會動到設定的操作（切換，以及 profile、最愛、語言設定的「讀出-修改-寫回」）。
static OP_LOCK: Mutex<()> = Mutex::new(());

/// 持有 `OP_LOCK` 執行 `f`。切換可能持續數秒以上（例如等待使用者輸入密碼），
/// 因此會用到它的前端命令都要標成 `async`，在背景執行緒等待，不可卡住主執行緒。
fn exclusive<T>(f: impl FnOnce() -> T) -> T {
    let _g = OP_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

#[derive(Serialize, Clone)]
struct Toast {
    ok: bool,
    msg: String,
}

fn show_window(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.unminimize();
        let _ = w.show();
        let _ = w.set_focus();
    }
}

fn toast(app: &AppHandle, ok: bool, msg: impl Into<String>) {
    let _ = app.emit(
        "toast",
        Toast {
            ok,
            msg: msg.into(),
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

#[allow(unused_variables)]
fn autostart_enabled(app: &AppHandle) -> bool {
    #[cfg(windows)]
    {
        platform::autostart_enabled()
    }
    #[cfg(not(windows))]
    {
        app.autolaunch().is_enabled().unwrap_or(false)
    }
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

fn set_autostart_inner(app: &AppHandle, enabled: bool) -> Result<(), String> {
    let target = autostart_audit_target(enabled, foreign_autostart_task().is_some());
    logging::audited("autostart.set", target, || apply_autostart(app, enabled))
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
/// 不等待帳號的查詢：完成後會更新選單與視窗（見 `platform::watch_account`）。
fn account_restrictions() -> Restrictions {
    Restrictions::of(
        platform::account_status().issue(),
        platform::service_installed,
    )
}

fn build_menu(app: &AppHandle, current: Option<&Profile>) -> tauri::Result<Menu<Wry>> {
    let restricted = account_restrictions();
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

    let autostart_on = autostart_enabled(app);
    let autostart = CheckMenuItemBuilder::with_id("autostart", tr("tray.autostart"))
        .checked(autostart_on)
        .enabled(autostart_on || !restricted.autostart)
        .build(app)?;

    mb.separator()
        .text("manage", tr("tray.open"))
        .separator()
        .item(&autostart)
        .separator()
        .text("quit", tr("tray.quit"))
        .build()
}

fn refresh_tray(app: &AppHandle) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let current = profiles::current();
        match build_menu(app, current.as_ref()) {
            Ok(m) => {
                if let Err(e) = tray.set_menu(Some(m)) {
                    logging::error("tray", &format!("設定系統匣選單失敗：{e}"));
                }
            }
            Err(e) => logging::error("tray", &format!("建立系統匣選單失敗：{e}")),
        }
        let ps = profiles::all().unwrap_or_else(|_| vec![profiles::default_profile()]);
        let what = current_label(&ps, current.as_ref());
        let _ = tray.set_tooltip(Some(trf("tray.tooltip", &[("name", &what)])));
    }
    let _ = app.emit("changed", ());
}

fn do_switch(name: &str) -> Result<(), String> {
    exclusive(|| {
        logging::audited("profile.switch", name, || {
            // 切換途中行程可能被結束，先留下「已開始」
            logging::audit("profile.switch", name, logging::Outcome::Started);
            profiles::apply(&profiles::find(name)?)
        })
    })
}

/// 在背景執行緒切換，完成後以 toast 事件通知。
fn switch_async(app: AppHandle, name: String) {
    std::thread::spawn(move || {
        match do_switch(&name) {
            Ok(()) => toast(&app, true, trf("toast.switched", &[("name", &name)])),
            Err(e) => toast(&app, false, e),
        }
        refresh_tray(&app);
    });
}

/// 在背景執行緒切換開機自動啟動：開啟前要確認帳號，可能需要等待。
fn toggle_autostart_async(app: AppHandle) {
    std::thread::spawn(move || {
        if let Err(e) = exclusive(|| set_autostart_inner(&app, !autostart_enabled(&app))) {
            toast(&app, false, e);
        }
        refresh_tray(&app);
    });
}

fn handle_menu(app: &AppHandle, id: &str) {
    match id {
        "quit" => {
            logging::info("app", "使用者結束程式");
            app.exit(0)
        }
        "manage" | "update" => show_window(app),
        "autostart" => toggle_autostart_async(app.clone()),
        other => {
            if let Some(name) = other.strip_prefix("use:") {
                switch_async(app.clone(), name.to_string());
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
    /// RustDesk 已安裝為系統服務，但這個平台不支援切換（macOS）；提升權限也無效。
    service_unsupported: bool,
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
    /// 無法得知目前的設定（設定檔屬於另一個帳號）；此時 `current` 是空字串，不代表官方預設。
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

#[tauri::command]
fn get_state(app: AppHandle) -> Result<State, String> {
    let elevated = platform::elevation().allows_admin_operations();
    let service = platform::service_installed();
    let restricted = Restrictions::of(platform::account_status().issue(), || service);
    let warn = ServiceWarning::of(
        service,
        platform::service_switch_supported(),
        elevated,
        platform::can_elevate_on_demand(),
    );
    let current = profiles::current();
    let (profiles, favorites_error) = build_profile_views(
        profiles::load_favorites(),
        profiles::all().inspect_err(|e| logging::error("command", e))?,
        current.as_ref(),
    );
    Ok(State {
        platform: std::env::consts::OS,
        elevated,
        needs_admin: warn == ServiceWarning::NeedsAdmin,
        service_unsupported: warn == ServiceWarning::Unsupported,
        account_warning: restricted.warning,
        switch_blocked: restricted.switch,
        autostart_blocked: restricted.autostart,
        autostart: autostart_enabled(&app),
        autostart_foreign: foreign_autostart_task(),
        lang: i18n::get().code(),
        // 讀取失敗的原因顯示在系統匣選單；修改語言時也會回報
        lang_setting: settings::load().unwrap_or_default().language,
        version: app.package_info().version.to_string(),
        update: updater::pending_info(&app),
        current_unknown: current.is_none(),
        current: current.map(|c| c.server).unwrap_or_default(),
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
    exclusive(|| {
        logging::audited(action, &target, || {
            profiles::save_as(old_name.as_deref(), profile)
        })
    })?;
    refresh_tray(&app);
    Ok(())
}

#[tauri::command(async)]
fn delete_profile(app: AppHandle, name: String) -> Result<(), String> {
    exclusive(|| logging::audited("profile.delete", &name, || profiles::delete(&name)))?;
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
    exclusive(|| logging::audited(action, &name, || profiles::set_favorite(&name, favorite)))?;
    refresh_tray(&app);
    Ok(())
}

#[tauri::command]
fn use_profile(app: AppHandle, name: String) {
    switch_async(app, name);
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
    tauri::async_runtime::spawn_blocking(move || {
        probe::probe_all(targets, std::time::Duration::from_secs(3))
    })
    .await
    .map_err(|e| e.to_string())
}

/// 設定語言：`auto` 跟隨系統，或指定語言代碼。立即生效並重建系統匣選單。
#[tauri::command(async)]
fn set_language(app: AppHandle, lang: String) -> Result<(), String> {
    if lang != "auto" && i18n::Lang::from_code(&lang).is_none() {
        return Err(format!("unsupported language: {lang}"));
    }
    exclusive(|| {
        logging::audited("settings.language", &lang, || {
            settings::save(&settings::Settings {
                language: lang.clone(),
            })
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
    refresh_tray(&app); // 選單最上方的「有新版本」要跟著更新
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
    exclusive(|| set_autostart_inner(&app, enabled))?;
    refresh_tray(&app);
    Ok(())
}

pub fn run() {
    logging::install_panic_hook();
    // 設定檔損毀時仍要能啟動：先跟隨系統語言，錯誤由系統匣選單顯示（見 build_menu）
    i18n::set(i18n::resolve(
        &settings::load().unwrap_or_default().language,
    ));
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
            set_autostart
        ])
        .on_window_event(|window, event| {
            // 關閉視窗 = 縮到系統匣；只有選單的「結束」才會真正離開
            if let WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .setup(|app| {
            let handle = app.handle().clone();
            logging::info(
                "app",
                &format!("程式啟動，版本 {}", app.package_info().version),
            );
            // 要在建立選單之前開始，結果才會盡早出來；晚於選單才完成時由通知更新
            let watcher = handle.clone();
            platform::watch_account(move || refresh_tray(&watcher));
            let menu = build_menu(&handle, profiles::current().as_ref())?;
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
            refresh_tray(&handle);
            updater::spawn_auto_check(handle.clone(), refresh_tray);
            if !std::env::args().any(|a| a == "--minimized") {
                show_window(&handle);
            }
            Ok(())
        })
        .run(tauri::generate_context!())
        .expect("error while running tauri application");
}

#[cfg(test)]
mod tests {
    use super::{
        autostart_audit_target, build_profile_views, current_label, exclusive, ServiceWarning as W,
    };
    use crate::i18n::tr;
    use crate::profiles::Profile;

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

    /// 同時進行的「讀出-修改-寫回」必須依序執行，否則後寫的會蓋掉先寫的變更。
    #[test]
    fn exclusive_serializes_read_modify_write() {
        use std::sync::atomic::{AtomicU32, Ordering::SeqCst};
        static VALUE: AtomicU32 = AtomicU32::new(0);
        let threads: Vec<_> = (0..8)
            .map(|_| {
                std::thread::spawn(|| {
                    exclusive(|| {
                        let v = VALUE.load(SeqCst);
                        std::thread::sleep(std::time::Duration::from_millis(5));
                        VALUE.store(v + 1, SeqCst);
                    })
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(VALUE.load(SeqCst), 8);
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
