//! 應用程式內更新（Tauri updater 外掛）。
//!
//! 流程：定期檢查 → 有新版本就記下並通知前端 → 使用者按「立即更新」才下載、驗證簽章、安裝並重啟。
//! 簽章驗證由外掛使用內嵌公鑰（tauri.conf.json 的 plugins.updater.pubkey）完成；簽章不符一律拒絕。
//! 維護者尚未設定公鑰與更新來源時，整個功能視為停用（不會對外連線）。

mod audit;

use crate::gate::OPERATIONS;
use crate::i18n::trf;
use serde::Serialize;
use std::sync::Mutex;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_updater::{Update, UpdaterExt};

/// 啟動後多久做第一次檢查（讓視窗與系統匣先就緒）。
const FIRST_CHECK_DELAY: Duration = Duration::from_secs(5);
/// 之後的檢查間隔。
const CHECK_INTERVAL: Duration = Duration::from_secs(6 * 60 * 60);

/// 正在下載的更新；程式在下載途中結束時，用來補記結果。
static DOWNLOADING: audit::Downloading = audit::Downloading::new();

/// 程式即將結束時呼叫：下載中的更新記為失敗。強制終止行程時不會執行到。
pub fn record_interrupted_download() {
    DOWNLOADING.interrupted(&crate::logging::Global);
}

/// 指令層記下更新失敗後呼叫：結束程式時不必再補記。
pub fn failure_recorded(correlation_id: &str) {
    DOWNLOADING.recorded(correlation_id);
}

/// 找到、尚未安裝的更新。
#[derive(Default)]
pub struct Pending(pub Mutex<Option<Update>>);

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct UpdateInfo {
    pub version: String,
    pub current: String,
    pub notes: Option<String>,
}

#[derive(Serialize)]
pub struct UpdateCheck {
    /// "available" | "uptodate" | "unconfigured"
    pub state: &'static str,
    pub info: Option<UpdateInfo>,
}

#[derive(Serialize, Clone)]
struct Progress {
    downloaded: u64,
    total: Option<u64>,
}

/// 範本裡的更新網址佔位字串；還沒換成真實的 `<owner>/<repo>` 就視為未設定。
const PLACEHOLDER: &str = "OWNER/REPO";

/// 設定是否完整：公鑰不是空的，且每個更新網址都已不是範本佔位字串。
pub fn config_complete(cfg: &serde_json::Value) -> bool {
    let pubkey_ok = cfg
        .get("pubkey")
        .and_then(|v| v.as_str())
        .is_some_and(|s| !s.trim().is_empty());
    let endpoints_ok = cfg
        .get("endpoints")
        .and_then(|v| v.as_array())
        .is_some_and(|a| {
            !a.is_empty()
                && a.iter().all(|e| {
                    e.as_str()
                        .is_some_and(|u| !u.trim().is_empty() && !u.contains(PLACEHOLDER))
                })
        });
    pubkey_ok && endpoints_ok
}

fn config(app: &AppHandle) -> Option<&serde_json::Value> {
    app.config().plugins.0.get("updater")
}

pub fn configured(app: &AppHandle) -> bool {
    config(app).is_some_and(config_complete)
}

/// 手動下載的頁面：由內嵌設定的更新網址推得（GitHub 的 `releases/latest`），
/// 不使用更新清單裡的網址，清單本身沒有簽章。
fn download_page(cfg: &serde_json::Value) -> Option<&str> {
    let endpoint = cfg.get("endpoints")?.get(0)?.as_str()?;
    Some(
        endpoint
            .strip_suffix("/download/latest.json")
            .unwrap_or(endpoint),
    )
}

/// 手動下載的頁面；沒有設定更新來源時是空字串。只需要設定，應用程式建立之前也能使用。
pub fn manual_page_in(config: &tauri::Config) -> &str {
    let updater = config.plugins.0.get("updater");
    updater.and_then(download_page).unwrap_or_default()
}

fn info_of(u: &Update) -> UpdateInfo {
    UpdateInfo {
        version: u.version.clone(),
        current: u.current_version.clone(),
        notes: u.body.clone().filter(|b| !b.trim().is_empty()),
    }
}

/// 目前已找到、等待使用者決定的更新。
pub fn pending_info(app: &AppHandle) -> Option<UpdateInfo> {
    app.state::<Pending>().0.lock().ok()?.as_ref().map(info_of)
}

/// 檢查一次；有新版本就記到 `Pending`。
pub async fn check(app: &AppHandle) -> Result<UpdateCheck, String> {
    if !configured(app) {
        return Ok(UpdateCheck {
            state: "unconfigured",
            info: None,
        });
    }
    let err = |e: tauri_plugin_updater::Error| trf("err.update_check", &[("err", &e.to_string())]);
    let found = app.updater().map_err(err)?.check().await.map_err(err)?;
    let pending = app.state::<Pending>();
    let mut slot = pending.0.lock().map_err(|e| e.to_string())?;
    match found {
        Some(u) => {
            let info = info_of(&u);
            *slot = Some(u);
            Ok(UpdateCheck {
                state: "available",
                info: Some(info),
            })
        }
        None => {
            *slot = None;
            Ok(UpdateCheck {
                state: "uptodate",
                info: None,
            })
        }
    }
}

fn manual_page(app: &AppHandle) -> &str {
    manual_page_in(app.config())
}

/// 下載、驗證簽章並安裝先前找到的更新，然後重新啟動。Windows 的安裝程式會自行結束並重新啟動本程式。
/// 下載期間仍可切換；安裝會結束本程式，因此要等進行中的操作做完，之後也不再開始新的操作。
pub async fn install(app: &AppHandle) -> Result<(), String> {
    // 沿用指令層「開始」紀錄的 correlation ID；要在第一個 await 之前取得
    let id = crate::logging::take_started(audit::ACTION)
        .unwrap_or_else(crate::logging::new_correlation_id);
    // 不能自動更新的安裝形式在下載前就說明，待安裝的更新保留著
    crate::platform::ensure_update_supported(manual_page(app))?;
    let update = app
        .state::<Pending>()
        .0
        .lock()
        .map_err(|e| e.to_string())?
        .take()
        .ok_or_else(|| crate::i18n::tr("err.update_missing"))?;
    crate::logging::in_scope(&id, || DOWNLOADING.begin(&update.version));
    let mut downloaded: u64 = 0;
    let (a, b) = (app.clone(), app.clone());
    let downloading = update
        .download(
            move |chunk, total| {
                downloaded += chunk as u64;
                let _ = a.emit("update-progress", Progress { downloaded, total });
            },
            move || {
                crate::logging::info("updater", "更新下載與簽章驗證完成，開始安裝");
                let _ = b.emit("update-installing", ());
            },
        )
        .await
        .map_err(|e| e.to_string());
    let (update, res) = match downloading {
        Ok(installer) => {
            let app = app.clone();
            // 等待與安裝都可能很久，不可占用非同步執行緒
            tauri::async_runtime::spawn_blocking(move || {
                let res = crate::logging::in_scope(&id, || {
                    OPERATIONS.finish(|| {
                        // 等待其他操作期間結束程式也要補記，所以到這裡才算下載結束。
                        // 已經補記表示程式正在結束，不可再開始安裝。
                        if !DOWNLOADING.end() {
                            return Err(crate::i18n::tr("err.closing"));
                        }
                        apply(&app, &update, &installer)?;
                        // 要在閘門釋放前寫好：等著結束程式的一方一拿到閘門就會離開。
                        // Windows 成功時 apply 不返回，不會在尚未安裝時記成功。
                        audit::installed(&crate::logging::Global, &update.version);
                        Ok(())
                    })
                });
                (update, res)
            })
            .await
            .map_err(|e| trf("err.update_install", &[("err", &e.to_string())]))?
        }
        Err(e) => (update, Err(e)),
    };
    if let Err(e) = res {
        // 失敗時把更新放回去，讓使用者可以重試
        match app.state::<Pending>().0.lock() {
            Ok(mut slot) => *slot = Some(update),
            Err(e) => crate::logging::error("updater", &format!("無法保留待安裝的更新：{e}")),
        }
        return Err(trf("err.update_install", &[("err", &e.to_string())]));
    }
    app.restart()
}

/// 安裝已下載並通過簽章驗證的更新。Windows 成功時直接結束本程式，不會返回。
///
/// 不使用外掛的安裝步驟：它從使用者可寫的 %TEMP% 執行安裝檔，見 `platform::winupdate`。
#[cfg(windows)]
fn apply(app: &AppHandle, update: &Update, installer: &[u8]) -> Result<(), String> {
    let minimized = std::env::args_os().any(|a| a == "--minimized");
    // 安裝程式會結束本程式，要在啟動它之前保存這次更新
    let pending = audit::FileStore::in_log_dir();
    let previous = audit::handing_over(&crate::logging::Global, &pending, &update.version);
    if let Err(e) = crate::platform::launch_update_installer(installer, minimized) {
        audit::withdraw(&pending, previous);
        return Err(e);
    }
    app.cleanup_before_exit();
    std::process::exit(0)
}

/// macOS 不使用外掛的安裝步驟，見 `platform::macupdate`。
#[cfg(target_os = "macos")]
fn apply(app: &AppHandle, update: &Update, installer: &[u8]) -> Result<(), String> {
    update.verify(installer).map_err(|e| e.to_string())?;
    crate::platform::install_app_update(installer, manual_page(app))
}

/// Linux 的 deb/rpm 不使用外掛的安裝步驟，見 `platform::linuxupdate`；
/// AppImage 不需要提升權限，仍由外掛安裝。
#[cfg(all(unix, not(target_os = "macos")))]
fn apply(app: &AppHandle, update: &Update, installer: &[u8]) -> Result<(), String> {
    update.verify(installer).map_err(|e| e.to_string())?;
    crate::platform::install_update_package(installer, manual_page(app))
        .unwrap_or_else(|| update.install(installer).map_err(|e| e.to_string()))
}

/// 上次啟動的安裝程式是否可能還在執行：它的安裝檔刪不掉，清除就會失敗。要在持有操作鎖時呼叫。
#[cfg(windows)]
fn installer_running() -> bool {
    crate::platform::clean_update_staging().is_err()
}

/// 只有 Windows 把安裝交給另一個程式。
#[cfg(not(windows))]
fn installer_running() -> bool {
    false
}

/// 啟動後的整理工作。與安裝更新使用相同的檔案，而另一個工作階段可能正在安裝或切換，
/// 所以要等沒有任何操作在進行時才做；一直忙碌就延到下一次檢查更新時。
#[derive(Default)]
struct Housekeeping {
    confirmed: bool,
    cleaned: bool,
}

impl Housekeeping {
    /// 記下上次交給安裝程式的更新結果。
    fn confirm(&mut self, version: &semver::Version) {
        Self::once(&mut self.confirmed, "確認上次更新的結果", || {
            let store = audit::FileStore::in_log_dir();
            audit::confirm(&crate::logging::Global, &store, version, &installer_running);
        });
    }

    /// 清除上次更新留下的安裝檔；失敗時留到下次啟動，不重複嘗試。
    fn clean(&mut self) {
        Self::once(&mut self.cleaned, "清除上次更新的安裝檔", || {
            #[cfg(windows)]
            if let Err(e) = crate::platform::clean_update_staging() {
                crate::logging::warn("updater", &format!("清除上次更新的安裝檔失敗：{e}"));
            }
        });
    }

    /// 還沒做過，而且沒有任何操作在進行時才執行 `work`。
    fn once(done: &mut bool, name: &str, work: impl FnOnce()) {
        if *done {
            return;
        }
        *done = OPERATIONS.when_idle(work).is_some();
        if !*done {
            crate::logging::info("updater", &format!("有其他操作正在進行，稍後再{name}"));
        }
    }
}

/// 背景定期檢查；找到新版本就通知前端並更新系統匣。失敗（例如離線）只記日誌，下次再試。
/// 啟動時先記下上次交給安裝程式的更新結果。
pub fn spawn_auto_check(app: AppHandle, on_found: impl Fn(&AppHandle) + Send + 'static) {
    std::thread::spawn(move || {
        let version = &app.package_info().version;
        let mut housekeeping = Housekeeping::default();
        housekeeping.confirm(version);
        std::thread::sleep(FIRST_CHECK_DELAY);
        loop {
            housekeeping.confirm(version);
            housekeeping.clean();
            match tauri::async_runtime::block_on(check(&app)) {
                Ok(UpdateCheck {
                    state: "available",
                    info: Some(info),
                }) => {
                    let _ = app.emit("update-available", info);
                    on_found(&app);
                }
                Ok(_) => {}
                Err(e) => crate::logging::warn("updater", &e),
            }
            std::thread::sleep(CHECK_INTERVAL);
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn config_needs_pubkey_and_a_real_endpoint() {
        let good = json!({"pubkey": "dW50cnVzdGVk...", "endpoints": ["https://github.com/acme/tool/releases/latest/download/latest.json"]});
        assert!(config_complete(&good));

        // 範本狀態：公鑰空白、網址是佔位字串 → 停用
        let template = json!({"pubkey": "", "endpoints": ["https://github.com/OWNER/REPO/releases/latest/download/latest.json"]});
        assert!(!config_complete(&template));

        // 只填了其中一項也不算完整
        assert!(!config_complete(
            &json!({"pubkey": "key", "endpoints": ["https://github.com/OWNER/REPO/releases/latest/download/latest.json"]})
        ));
        assert!(!config_complete(
            &json!({"pubkey": "  ", "endpoints": ["https://example.com/latest.json"]})
        ));
        assert!(!config_complete(&json!({"pubkey": "key", "endpoints": []})));
        assert!(!config_complete(&json!({"pubkey": "key"})));
        assert!(!config_complete(
            &json!({"endpoints": ["https://example.com/latest.json"]})
        ));
        // 多個網址時，只要有一個還是佔位字串就視為未設定
        assert!(!config_complete(
            &json!({"pubkey": "key", "endpoints": ["https://example.com/latest.json", "https://github.com/OWNER/REPO/x"]})
        ));
    }

    #[test]
    fn download_page_comes_from_the_embedded_endpoint() {
        let page = |url: &str| {
            let cfg = json!({ "endpoints": [url] });
            download_page(&cfg).map(str::to_string)
        };
        assert_eq!(
            page("https://github.com/acme/tool/releases/latest/download/latest.json").as_deref(),
            Some("https://github.com/acme/tool/releases/latest")
        );
        // 其他形式的網址原樣顯示
        assert_eq!(
            page("https://example.com/feed.json").as_deref(),
            Some("https://example.com/feed.json")
        );
        assert_eq!(download_page(&json!({ "endpoints": [] })), None);
        assert_eq!(download_page(&json!({})), None);
    }

    /// 拒絕啟動的說明在應用程式建立之前就要用到這個網址。
    #[test]
    fn the_shipped_config_alone_gives_the_releases_page() {
        let shipped: tauri::Config =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let page = manual_page_in(&shipped);
        assert!(page.starts_with("https://github.com/"), "{page}");
        assert!(page.ends_with("/releases/latest"), "{page}");
        assert_eq!(manual_page_in(&tauri::Config::default()), "");
    }

    /// 專案實際發佈用的設定檔：確認 JSON 結構是外掛看得懂的（欄位名稱、型別），並反映目前是否已設定。
    #[test]
    fn shipped_config_has_the_updater_section() {
        let raw = include_str!("../tauri.conf.json");
        let conf: serde_json::Value = serde_json::from_str(raw).unwrap();
        let up = &conf["plugins"]["updater"];
        assert!(
            up["pubkey"].is_string(),
            "plugins.updater.pubkey 必須存在（可先留空）"
        );
        assert!(
            up["endpoints"].as_array().is_some_and(|a| !a.is_empty()),
            "plugins.updater.endpoints 必須存在"
        );
        for e in up["endpoints"].as_array().unwrap() {
            assert!(
                e.as_str().unwrap().starts_with("https://"),
                "更新網址必須是 https"
            );
        }
        // 清單本身沒有簽章。簽章帶有版本資訊時，外掛一律檢查版本是否與清單一致；
        // 但沒有版本資訊的簽章（舊式簽章）在旗標關閉時會直接略過這項檢查，所以必須開啟 requireSignedVersion，
        // 讓這類簽章一律被拒絕（見 tests/updater_e2e.rs 的實測）。
        assert_eq!(
            up["requireSignedVersion"], true,
            "plugins.updater.requireSignedVersion 必須開啟"
        );
        assert!(
            up.get("dangerousInsecureTransportProtocol").is_none(),
            "不可允許不安全的傳輸協定"
        );
        assert!(up.get("allowDowngrades").is_none(), "不可允許降級");
    }

    /// Windows 由本程式自行啟動安裝檔，參數固定為 passive 模式（見 `platform::winupdate`）；
    /// 設定檔若改成其他模式不會生效，所以兩者必須一致。
    #[test]
    fn shipped_config_uses_the_passive_install_mode() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let windows = &conf["plugins"]["updater"]["windows"];
        assert_eq!(windows["installMode"], "passive");
        assert!(windows.get("installerArgs").is_none());
    }

    /// 更新時安裝程式的 TEMP、TMP 會改向受保護的資料夾，靠這個掛鉤在重新啟動本程式前還原；
    /// 少了它，更新後的程式會使用一個已被清除的暫存資料夾。
    #[test]
    fn shipped_config_includes_the_installer_hook() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert_eq!(
            conf["bundle"]["windows"]["nsis"]["installerHooks"],
            "./windows/hooks.nsh"
        );
    }

    /// 出貨的設定必須是「更新已啟用」（公鑰與網址都已填寫）。
    /// 否則發佈出去的版本會悄悄停用更新，使用者永遠收不到修正。
    #[test]
    fn shipped_config_enables_the_updater() {
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        assert!(
            config_complete(&conf["plugins"]["updater"]),
            "plugins.updater 設定不完整（公鑰或更新網址），更新功能會被停用"
        );
    }

    /// 公鑰必須是格式正確的 minisign 公鑰：能擋下貼上時被截斷、或誤貼成私鑰。
    /// （這只驗證格式；它是否真的對應到簽章用的私鑰，要靠真實發佈後的更新測試確認。）
    #[test]
    fn shipped_pubkey_is_a_valid_minisign_public_key() {
        use base64::Engine;
        let conf: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let pubkey = conf["plugins"]["updater"]["pubkey"]
            .as_str()
            .expect("pubkey 必須是字串");
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(pubkey.trim())
            .expect("pubkey 必須是 base64");
        let text = String::from_utf8(bytes).expect("pubkey 解碼後必須是文字");
        assert!(
            text.starts_with("untrusted comment: minisign public key"),
            "這不是公鑰（是不是貼成私鑰了？）：{}",
            text.lines().next().unwrap_or("")
        );
        minisign_verify::PublicKey::decode(&text).expect("公鑰格式錯誤（可能被截斷）");
    }
}
