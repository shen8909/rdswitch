//! Profile 儲存與套用。
//!
//! 套用方式依 RustDesk 的安裝型態而定：
//! - 已安裝為系統服務：執行中的服務行程把設定放在記憶體，只改檔案不會生效
//!   （實測：檔案已改，服務仍連舊伺服器）。必須用 `rustdesk --option`（需系統管理員/root）通知它。
//! - 免安裝/無服務：關閉 GUI -> 備份 -> 原子寫入設定檔 -> 重啟 GUI。

use crate::account::{self, Issue, Status};
use crate::atomicfile::AtomicWriter;
use crate::backup;
use crate::i18n::{path_error, tr, trf};
use crate::logging;
use crate::passwordless;
use crate::platform::{self, CONFIG_NAME};
use crate::switch::{self, OptionStore, ReadError};
use crate::tomledit::{self, Change};
use crate::validate::{self, Invalid};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

/// 欄位留空 = 回到官方預設。
#[derive(Serialize, Deserialize, Clone, Default, Debug, PartialEq)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    pub server: String, // ID/Rendezvous 伺服器，例如 host:21116
    pub relay: String,
    pub api: String,
    pub key: String, // 公鑰
}

/// 切換時當成一個整體處理的 RustDesk 選項（依寫入順序）。
const OPTION_KEYS: [&str; 4] = [
    "custom-rendezvous-server",
    "relay-server",
    "api-server",
    "key",
];

impl Profile {
    /// 每個選項應有的值；空字串代表官方預設。
    fn options(&self) -> [(&'static str, &str); 4] {
        let values = [&self.server, &self.relay, &self.api, &self.key];
        std::array::from_fn(|i| (OPTION_KEYS[i], values[i].as_str()))
    }

    /// 由選項值組成（沒有名稱）；任何一個讀不到就回傳它的錯誤，不拿部分結果充數。
    /// 第一個讀不到就停止：每一項都可能要等到逾時。
    fn from_options<E>(get: impl Fn(&str) -> Result<String, E>) -> Result<Self, E> {
        let [server, relay, api, key] = OPTION_KEYS;
        Ok(Self {
            name: String::new(),
            server: get(server)?,
            relay: get(relay)?,
            api: get(api)?,
            key: get(key)?,
        })
    }

    /// 四個欄位是否完全相同（不比較名稱）。只比 server 會分不出伺服器相同、
    /// 公鑰或中繼不同的 profile。
    pub fn same_config(&self, other: &Self) -> bool {
        self.options() == other.options()
    }

    fn changes(&self) -> Vec<Change> {
        self.options()
            .into_iter()
            .map(|(key, v)| Change {
                key,
                value: (!v.is_empty()).then(|| v.to_string()),
            })
            .collect()
    }
}

/// 內建的預設 profile（所有欄位留空 = RustDesk 官方預設），不存檔、不可修改或刪除。
pub const DEFAULT_NAME: &str = "Default";

pub fn is_default_name(name: &str) -> bool {
    name.trim().eq_ignore_ascii_case(DEFAULT_NAME)
}

pub fn default_profile() -> Profile {
    Profile {
        name: DEFAULT_NAME.into(),
        ..Default::default()
    }
}

impl Profile {
    pub fn is_empty_config(&self) -> bool {
        self.server.is_empty()
            && self.relay.is_empty()
            && self.api.is_empty()
            && self.key.is_empty()
    }
}

/// 欄位格式（白名單）。名稱以外的欄位可為空；套用前與儲存前都要檢查，
/// 因為 profiles.json 可能被其他程式或使用者直接修改。
fn validate_fields(p: &Profile) -> Result<(), String> {
    let msg = |e: Invalid, field: &str| {
        let key = match e {
            Invalid::Name => "err.invalid_name",
            Invalid::HostPort => "err.invalid_hostport",
            Invalid::Url => "err.invalid_url",
            Invalid::Key => "err.invalid_key",
        };
        trf(key, &[("field", field)])
    };
    crate::logging::secret(&p.key); // 公鑰不可出現在日誌
    validate::host_port(&p.server).map_err(|e| msg(e, "server"))?;
    validate::host_port(&p.relay).map_err(|e| msg(e, "relay"))?;
    validate::api_url(&p.api).map_err(|e| msg(e, "api"))?;
    validate::key(&p.key).map_err(|e| msg(e, "key"))
}

/// 儲存前的檢查：名稱與欄位格式；保留名稱 Default；欄位全空等同 Default，沒有存在意義。
fn validate(p: &Profile) -> Result<(), String> {
    validate::name(&p.name).map_err(|_| tr("err.invalid_name"))?;
    validate_fields(p)?;
    if is_default_name(&p.name) {
        return Err(trf("err.default_reserved", &[("name", DEFAULT_NAME)]));
    }
    if p.is_empty_config() {
        return Err(trf("err.empty_config", &[("name", DEFAULT_NAME)]));
    }
    Ok(())
}

fn profiles_path() -> PathBuf {
    platform::app_data_dir().join("profiles.json")
}

fn write_json<T: Serialize + ?Sized>(path: &Path, value: &T) -> Result<(), String> {
    let text = serde_json::to_string_pretty(value).map_err(|e| e.to_string())?;
    AtomicWriter::system().write(path, text.as_bytes())
}

/// 使用者自訂的 profiles（不含內建的 Default）。
/// 舊版留下的「欄位全空」profile（例如 official）等同 Default，載入時略過。
pub fn load() -> Result<Vec<Profile>, String> {
    Ok(load_raw()?
        .into_iter()
        .filter(|p| !p.is_empty_config() && !is_default_name(&p.name))
        .collect())
}

/// Default 加上所有自訂 profiles。
pub fn all() -> Result<Vec<Profile>, String> {
    let mut v = vec![default_profile()];
    v.extend(load()?);
    Ok(v)
}

fn load_raw() -> Result<Vec<Profile>, String> {
    let raw = match fs::read_to_string(profiles_path()) {
        Ok(s) => s,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => return Err(e.to_string()),
    };
    if let Ok(v) = serde_json::from_str::<Vec<Profile>>(&raw) {
        return Ok(v);
    }
    // 相容舊格式 {名稱: {server,relay,api,key}}
    let legacy: HashMap<String, Profile> = serde_json::from_str(&raw)
        .map_err(|e| format_error("err.profiles_format", "profiles.json", &e))?;
    let mut v: Vec<Profile> = legacy
        .into_iter()
        .map(|(name, p)| Profile { name, ..p })
        .collect();
    v.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(v)
}

fn save(mut ps: Vec<Profile>) -> Result<(), String> {
    ps.sort_by(|a, b| a.name.cmp(&b.name));
    write_json(&profiles_path(), &ps)
}

pub fn find(name: &str) -> Result<Profile, String> {
    all()?
        .into_iter()
        .find(|p| p.name == name)
        .ok_or_else(|| trf("err.not_found", &[("name", name)]))
}

/// 儲存 profile。`old` 為 None 代表新增（名稱不可與現有的重複，避免無聲覆蓋）；
/// 為 Some(原名稱) 代表編輯，名稱可以更改，「我的最愛」會跟著改名。
pub fn save_as(old: Option<&str>, p: Profile) -> Result<(), String> {
    validate(&p)?;
    let mut ps = load()?;
    let exists = |n: &str, ps: &[Profile]| ps.iter().any(|x| x.name == n);
    match old {
        None => {
            if exists(&p.name, &ps) {
                return Err(trf("err.name_exists", &[("name", &p.name)]));
            }
            ps.push(p);
            save(ps)
        }
        Some(old) => {
            if is_default_name(old) {
                return Err(trf("err.default_no_edit", &[("name", DEFAULT_NAME)]));
            }
            let idx = ps
                .iter()
                .position(|x| x.name == old)
                .ok_or_else(|| trf("err.not_found", &[("name", old)]))?;
            if p.name != old && exists(&p.name, &ps) {
                return Err(trf("err.name_exists", &[("name", &p.name)]));
            }
            let new_name = p.name.clone();
            // 先讀最愛：讀不到就整個操作都不做，避免 profile 已改名、最愛卻沒跟上又回報失敗
            let fav_update = if new_name != old {
                renamed_favorite(&load_favorites()?, old, &new_name)
            } else {
                None
            };
            ps[idx] = p;
            save(ps)?;
            if let Some(fav) = fav_update {
                write_favorites(&fav)?;
            }
            Ok(())
        }
    }
}

/// 把最愛清單中的 `old` 改成 `new`；沒有變動時回傳 None。
fn renamed_favorite(fav: &[String], old: &str, new: &str) -> Option<Vec<String>> {
    fav.iter().any(|n| n == old).then(|| {
        fav.iter()
            .map(|n| if n == old { new.to_string() } else { n.clone() })
            .collect()
    })
}

pub fn delete(name: &str) -> Result<(), String> {
    if is_default_name(name) {
        return Err(trf("err.default_no_delete", &[("name", DEFAULT_NAME)]));
    }
    let mut ps = load()?;
    // 先讀最愛：讀不到就不刪除，避免 profile 已刪除卻回報失敗
    let fav = load_favorites()?;
    ps.retain(|p| p.name != name);
    save(ps)?;
    if fav.iter().any(|n| n == name) {
        let rest: Vec<String> = fav.into_iter().filter(|n| n != name).collect();
        write_favorites(&rest)?;
    }
    Ok(())
}

fn write_favorites(fav: &[String]) -> Result<(), String> {
    write_json(&favorites_path(), fav)
}

// ---- 我的最愛（以名稱記錄，Default 也可以加入）----

fn favorites_path() -> PathBuf {
    platform::app_data_dir().join("favorites.json")
}

/// 檔案不存在視為沒有最愛；讀取或解析失敗必須回報，
/// 否則下一次寫入會用殘缺的清單蓋掉原本的檔案（資料遺失）。
pub fn load_favorites() -> Result<Vec<String>, String> {
    parse_favorites(read_optional(&favorites_path())?.as_deref())
}

fn parse_favorites(raw: Option<&str>) -> Result<Vec<String>, String> {
    match raw {
        None => Ok(vec![]),
        Some(s) => serde_json::from_str(s)
            .map_err(|e| format_error("err.favorites_format", "favorites.json", &e)),
    }
}

/// 解析錯誤可能引用檔案內容：畫面照舊顯示，日誌只記行列。
fn format_error(key: &str, file: &str, e: &serde_json::Error) -> String {
    crate::logging::hide_message(
        trf(key, &[("err", &e.to_string())]),
        format!("{file} 格式錯誤（第 {} 行第 {} 欄）", e.line(), e.column()),
    )
}

/// 讀取文字檔；不存在回傳 None，其他錯誤往上傳。
fn read_optional(path: &Path) -> Result<Option<String>, String> {
    match fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(trf(
            "err.read_failed",
            &[
                ("path", &path.display().to_string()),
                ("err", &e.to_string()),
            ],
        )),
    }
}

pub fn set_favorite(name: &str, on: bool) -> Result<(), String> {
    let mut fav = load_favorites()?;
    fav.retain(|n| n != name);
    if on {
        if !all()?.iter().any(|p| p.name == name) {
            return Err(trf("err.not_found", &[("name", name)]));
        }
        fav.push(name.to_string());
    }
    write_favorites(&fav)
}

fn user_config() -> PathBuf {
    platform::user_config_dir().join(CONFIG_NAME)
}

/// 目前生效的四個欄位（沒有名稱）：服務正在執行且有權限時，向執行中的 RustDesk 詢問
/// （設定檔可能與記憶體不一致）；任何一欄問不到就整組改用設定檔，不混用兩種來源。
/// 已安裝服務卻沒有執行（或無法確認）時回傳 `None`：服務的設定問不到，RustDesk 會改讀執行本程式的
/// 帳號自己的設定，卻看不出來源不同；設定檔也不是服務使用的那一份。
/// 只供顯示，不是切換與還原時的原值：RustDesk 被拒絕執行時這裡改用設定檔（原因已寫入日誌），
/// 切換則由 `apply_via_cli` 直接回報錯誤。
/// 只能看設定檔、而它屬於另一個帳號（或還沒查完）時回傳 `None`：不可把別人的設定顯示成登入者的。
/// `account` 由呼叫端查詢一次後傳入。
pub fn current(account: Status) -> Option<Profile> {
    let source = config_source(
        platform::service_installed() && platform::service_switch_supported(),
        platform::service_running,
        || platform::elevation().allows_admin_operations(),
    );
    if source == ConfigSource::Unavailable {
        return None;
    }
    if source == ConfigSource::Service {
        // 四個欄位共用同一次檢查，並持有到全部問完
        if let Ok(exe) = platform::rustdesk_exe() {
            static UNREADABLE: logging::OnChange = logging::OnChange::new();
            let asked = ask_running(|k| platform::rustdesk_get_option(&exe, k));
            UNREADABLE.observe(asked.as_ref().err().cloned(), |reason| {
                logging::warn("profiles", reason)
            });
            if let Ok(p) = asked {
                return Some(p);
            }
        }
    }
    own_config(account, || user_config_now().unwrap_or_default())
}

/// 使用者設定檔目前的四個欄位；讀不到時為 `None`。
fn user_config_now() -> Option<Profile> {
    let text = fs::read_to_string(user_config()).ok()?;
    Some(config_in(&text))
}

/// 目前的設定要從哪裡得知。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ConfigSource {
    /// 向執行中的服務詢問。
    Service,
    /// 使用者設定檔。
    File,
    Unavailable,
}

/// `service`：已安裝服務，而且平台支援查詢它（macOS 不支援，只能看設定檔）。
fn config_source(
    service: bool,
    running: impl FnOnce() -> bool,
    elevated: impl FnOnce() -> bool,
) -> ConfigSource {
    if !service {
        ConfigSource::File
    } else if !running() {
        ConfigSource::Unavailable
    } else if elevated() {
        ConfigSource::Service
    } else {
        ConfigSource::File // 沒有權限詢問；切換時才會要求提升權限
    }
}

/// 使用者設定檔屬於登入者本人時才讀取。
fn own_config(account: Status, read: impl FnOnce() -> Profile) -> Option<Profile> {
    account.is_own_account().then(read)
}

/// 向執行中的 RustDesk 詢問四個欄位。錯誤是寫入日誌用的說明，只含選項名稱與原因，不含任何值。
fn ask_running(get: impl Fn(&str) -> Result<String, ReadError>) -> Result<Profile, String> {
    Profile::from_options(|key| {
        get(key).map_err(|e| {
            format!("無法向 RustDesk 查詢目前的 {key}（{e:?}），畫面改為顯示設定檔的內容")
        })
    })
}

/// 設定檔內容中的四個欄位；沒有的選項視為官方預設（空字串）。
fn config_in(text: &str) -> Profile {
    let opts = tomledit::get_options(text);
    let Ok(p) = Profile::from_options(|k| {
        Ok::<_, std::convert::Infallible>(opts.get(k).cloned().unwrap_or_default())
    });
    p
}

/// 備份寫入器：備份資料夾位於使用者可寫的位置，以系統管理員/root 執行（或無法確定）時採嚴格檢查。
fn with_backup_writer<T>(
    f: impl FnOnce(&backup::Writer) -> Result<T, String>,
) -> Result<T, String> {
    let dir = platform::app_data_dir().join("backups");
    f(&backup::Writer {
        dir: &dir,
        strict: platform::elevation().requires_strict_checks(),
        now_secs: &backup::unix_now,
        nonce: &backup::os_random_u64,
        keep: backup::MAX_BACKUPS,
    })
}

/// 讀取 RustDesk 設定檔（備份來源，也是改寫的基礎）；不存在回傳 None。
/// 以管理員身分讀取使用者可控的連結，會把系統檔案內容複製到使用者看得到的位置，
/// 因此最後一段是 symlink/junction 一律拒絕，`strict`（已提權或無法確定）時整條路徑都不得有。
fn read_source(cfg: &Path, strict: bool) -> std::io::Result<Option<Vec<u8>>> {
    match platform::securefs::read_no_follow(cfg, strict) {
        Ok(d) => Ok(Some(d)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// `tag` 區分來源（user/service）。來源不存在就略過。
fn backup(cfg: &Path, tag: &str) -> Result<(), String> {
    let data = read_source(cfg, platform::elevation().requires_strict_checks())
        .map_err(|e| path_error("err.backup_failed", cfg, e))?;
    match data {
        Some(d) => write_backup(tag, &d),
        None => Ok(()),
    }
}

fn write_backup(tag: &str, data: &[u8]) -> Result<(), String> {
    with_backup_writer(|w| w.write(tag, data)).map(|_| ())
}

pub fn apply(p: &Profile) -> Result<(), String> {
    validate_fields(p)?; // 不信任 profiles.json 的內容
    let service = platform::service_installed();
    if service && passwordless::enabled() {
        let synced = || user_config_now().is_some_and(|now| now.same_config(p));
        return passwordless::switch_to(p, &synced);
    }
    apply_by_installation(
        service,
        platform::account_issue,
        ensure_service_ready,
        || apply_via_cli(p),
        || apply_via_file(p),
    )
}

/// 切換之前先確認帳號（規則見 `apply_by_installation`）。查詢可能要等網域控制站，
/// 要在取得操作鎖之前做，否則其他使用者也得跟著等；結果會記住，`apply` 再次確認時不必等待。
pub fn ensure_account() -> Result<(), String> {
    account_allows(platform::service_installed(), platform::account_issue)
}

fn account_allows(service: bool, issue: impl FnOnce() -> Option<Issue>) -> Result<(), String> {
    if service {
        return Ok(());
    }
    account::ensure_same(issue(), "err.account_switch")
}

/// 服務模式能不能切換。平台不支援（macOS）時先說明那個原因，不論服務有沒有執行都一樣。
fn ensure_service_ready() -> Result<(), String> {
    platform::ensure_service_switch_supported()?;
    platform::ensure_service_running()
}

/// 依安裝型態選擇切換方式。
///
/// 設定檔在執行本程式的帳號底下：不是登入者本人時，要在關閉 RustDesk 視窗與寫檔之前就拒絕。
/// 服務模式不受影響：`--option` 透過管道交給以 SYSTEM 執行的 RustDesk，改的是整台電腦共用的
/// 服務設定，與呼叫者是哪個帳號無關（執行檔與權限的檢查照舊）。這只在服務正在執行時成立，
/// 所以備份與寫入之前要先通過 `service_ready`；不會改用設定檔，那對服務沒有作用。
fn apply_by_installation(
    service: bool,
    issue: impl FnOnce() -> Option<Issue>,
    service_ready: impl FnOnce() -> Result<(), String>,
    via_cli: impl FnOnce() -> Result<(), String>,
    via_file: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    if service {
        service_ready()?;
        return via_cli();
    }
    account_allows(service, issue)?;
    via_file()
}

/// 以 `rustdesk --option` 讀寫執行中服務的選項（需已提權）。
/// 記下原值、寫入、讀回與還原都用同一個已確認可信的執行檔：檢查不過就完全不開始，
/// 也不會做到一半才被拒絕而留下無法還原的設定。
struct ServiceOptions<'a> {
    exe: &'a platform::RustdeskExe,
}

impl OptionStore for ServiceOptions<'_> {
    fn get(&self, key: &str) -> Result<String, ReadError> {
        platform::rustdesk_get_option(self.exe, key)
    }

    /// 每次寫入前都再確認：服務可能在切換途中停止，之後的寫入會進到錯的地方卻回報成功。
    fn set(&self, key: &str, value: &str) -> Result<(), String> {
        platform::ensure_service_running()?;
        platform::rustdesk_set_option(self.exe, key, value)
    }
}

/// 已安裝服務：以 `rustdesk --option` 通知執行中的服務，讀回驗證，失敗時還原。
fn apply_via_cli(p: &Profile) -> Result<(), String> {
    let elevated = platform::elevation().allows_admin_operations();
    // 不是管理員時：Linux 可在切換當下跳出系統密碼視窗；Windows 則要求以管理員啟動
    if !elevated && !platform::can_elevate_on_demand() {
        return Err(tr("err.need_admin"));
    }
    let exe = platform::rustdesk_exe()?;
    let options = p.options();
    if elevated {
        backup(&user_config(), "user")?;
        backup(&platform::service_config_dir().join(CONFIG_NAME), "service")?;
        switch::switch(&ServiceOptions { exe: &exe }, &options)
    } else {
        // 整批設定只問一次密碼。root 完全不接觸使用者可控的路徑：腳本固定 HOME 為 root 的
        // 家目錄，root 的 rustdesk 只使用 root 自己的設定；使用者設定檔由本程式以一般權限先備份；
        // 服務設定只有 root 讀得到，由腳本印出後再由本程式以一般權限寫成備份。
        backup(&user_config(), "user")?;
        with_backup_writer(|w| w.preflight())?; // 備份資料夾不安全就在變更之前取消
        let service_cfg = platform::service_config_dir()
            .join(CONFIG_NAME)
            .to_string_lossy()
            .to_string();
        let dumps = platform::rustdesk_set_options_elevated(&exe, &options, &[&service_cfg])?;
        // 走到這裡設定已經生效並驗證過；備份失敗要明確告知，不可吞掉
        let after = |e: String| trf("err.backup_after_apply", &[("err", &e)]);
        if let Some(Some(data)) = dumps.map_err(after)?.first() {
            write_backup("service", data).map_err(after)?;
        }
        Ok(())
    }
}

/// 保證先前關閉的 GUI 一定會重新啟動，避免使用者的 RustDesk 被關掉就不再開。
/// 一般流程（不論切換成功或失敗）都呼叫 `restart` 並回報結果；離開作用域時的重啟只是 panic 時的保險。
struct GuiRestart {
    stopped: Vec<platform::GuiProcess>,
    armed: bool,
}

impl GuiRestart {
    fn new(stopped: Vec<platform::GuiProcess>) -> Self {
        Self {
            stopped,
            armed: true,
        }
    }

    /// 重啟並回報結果（呼叫端要讓使用者知道有沒有成功）。
    fn restart(mut self) -> Result<(), String> {
        self.armed = false;
        platform::start_gui(&self.stopped)
    }
}

impl Drop for GuiRestart {
    fn drop(&mut self) {
        if self.armed {
            if let Err(e) = platform::start_gui(&self.stopped) {
                crate::logging::error("profiles", &format!("重新啟動 RustDesk 失敗：{e}"));
            }
        }
    }
}

/// 免安裝/無服務：關閉 GUI -> 備份 -> 原子寫入 -> 讀回驗證 -> 重新啟動 GUI。
/// GUI 一旦關閉，不論後續成功或失敗都會重新啟動；關不掉就取消，不改設定檔。
fn apply_via_file(p: &Profile) -> Result<(), String> {
    let cfg = user_config();
    // RustDesk 結束時會回寫設定，必須先確實關閉
    let (gui, applied) = match platform::stop_gui() {
        Ok(stopped) => {
            let gui = GuiRestart::new(stopped);
            let applied = write_config_file(&cfg, p, &AtomicWriter::system(), |d| {
                write_backup("user", d)
            });
            (gui, applied)
        }
        // 已被關掉的部分要還原
        Err(f) => (GuiRestart::new(f.stopped), Err(f.message)),
    };
    with_restart_result(applied, gui.restart())
}

/// 合併「切換」與「重新啟動 GUI」的結果。任何一邊失敗都要讓使用者看到：
/// 切換失敗時若 GUI 也開不回來，使用者必須知道要自行開啟。
fn with_restart_result(
    applied: Result<(), String>,
    restarted: Result<(), String>,
) -> Result<(), String> {
    match (applied, restarted) {
        (applied, Ok(())) => applied,
        (Ok(()), Err(e)) => Err(trf("err.start_gui_failed", &[("err", &e)])),
        (Err(e), Err(restart_err)) => Err(trf(
            "err.failed_and_not_restarted",
            &[("err", &e), ("restart_err", &restart_err)],
        )),
    }
}

/// 備份 -> 原子寫入 -> 讀回驗證，驗證不過就還原。只讀一次原檔，備份的內容就是被改寫的內容。
/// `writer` 與 `backup_fn` 由呼叫端注入，讓這段邏輯可以在暫存資料夾裡測試。
fn write_config_file(
    cfg: &Path,
    p: &Profile,
    writer: &AtomicWriter,
    backup_fn: impl FnOnce(&[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let read_err = |e: std::io::Error| path_error("err.read_failed", cfg, e);
    let old = read_source(cfg, writer.strict).map_err(read_err)?;
    let text = match &old {
        Some(d) => std::str::from_utf8(d).map_err(|e| path_error("err.read_failed", cfg, e))?,
        None => "",
    };
    if let Some(d) = &old {
        backup_fn(d)?;
    }
    writer.write(cfg, tomledit::set_options(text, &p.changes()).as_bytes())?;
    verify_written(cfg, p, writer.strict).map_err(|cause| {
        let restored = match &old {
            Some(d) => writer.write(cfg, d),
            None => writer.remove(cfg),
        };
        switch::finish_rollback("user", &cause, restored)
    })
}

/// 寫入後讀回，確認四個選項真的都是預期的值（與 CLI 路徑的讀回驗證一致）。
fn verify_written(cfg: &Path, p: &Profile, strict: bool) -> Result<(), String> {
    let data = read_source(cfg, strict)
        .map_err(|e| path_error("err.read_failed", cfg, e))?
        .unwrap_or_default();
    let now = tomledit::get_options(&String::from_utf8_lossy(&data));
    // 檔案中沒有這個選項 = 官方預設（空字串）
    switch::verify(&p.options(), |k| {
        Ok(now.get(k).cloned().unwrap_or_default())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn errors_that_quote_field_values_are_logged_without_them() {
        let logged = |e: &str| crate::logging::sanitize(&format!("profile.switch 失敗：{e}"));

        // 讀回值不符
        let dir = std::env::temp_dir().join(format!("rds-log-values-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let cfg = dir.join(CONFIG_NAME);
        let actual = Profile {
            server: "actual.example.com".into(),
            ..Profile::default()
        };
        fs::write(&cfg, tomledit::set_options("", &actual.changes())).unwrap();
        let expected = Profile {
            server: "expected.example.com".into(),
            ..Profile::default()
        };
        let e = verify_written(&cfg, &expected, false).unwrap_err();
        assert!(e.contains("actual.example.com"), "畫面訊息不變：{e}");
        let out = logged(&e);
        assert!(!out.contains("actual.example.com"), "{out}");
        assert!(!out.contains("expected.example.com"), "{out}");
        fs::remove_dir_all(&dir).unwrap();

        // serde 的錯誤會引用檔案內容
        let e = parse_favorites(Some("[\"ok\", 98765432]")).unwrap_err();
        assert!(e.contains("98765432"), "{e}");
        let out = logged(&e);
        assert!(!out.contains("98765432"), "{out}");
        assert!(out.contains("第 1 行"), "{out}");

        let serde =
            serde_json::from_str::<HashMap<String, Profile>>(r#"{"lab":"private.example.com"}"#)
                .unwrap_err();
        let e = format_error("err.profiles_format", "profiles.json", &serde);
        assert!(e.contains("private.example.com"), "{e}");
        assert!(!logged(&e).contains("private.example.com"));
    }

    fn p(name: &str, server: &str) -> Profile {
        Profile {
            name: name.into(),
            server: server.into(),
            ..Default::default()
        }
    }

    /// 執行本程式的帳號不是登入者（或無法確認）：不可關閉視窗或寫檔，也不可回報成功。
    #[test]
    fn file_switch_is_refused_for_another_account() {
        for issue in [Issue::Other, Issue::Unknown] {
            let e = apply_by_installation(
                false,
                || Some(issue),
                || panic!("沒有安裝服務，不必確認它是否執行"),
                || panic!("沒有安裝服務，不可呼叫 --option"),
                || panic!("不可動到另一個帳號的設定"),
            )
            .unwrap_err();
            let expected = account::ensure_same(Some(issue), "err.account_switch").unwrap_err();
            assert_eq!(e, expected);
        }
        // 同一個帳號照常切換，結果原樣傳回
        let done = |result: Result<(), String>| {
            apply_by_installation(
                false,
                || None,
                || panic!("沒有安裝服務"),
                || panic!("沒有安裝服務"),
                || result,
            )
        };
        assert_eq!(done(Ok(())), Ok(()));
        assert_eq!(done(Err("disk full".into())), Err("disk full".into()));
    }

    /// 服務設定是整台電腦共用的，不受帳號影響。
    #[test]
    fn service_switch_does_not_depend_on_the_account() {
        let r = apply_by_installation(
            true,
            || panic!("服務模式不需要查詢帳號"),
            || Ok(()),
            || Ok(()),
            || panic!("已安裝服務，不可改設定檔"),
        );
        assert_eq!(r, Ok(()));
    }

    /// 服務沒有執行時 `--option` 會改到呼叫者自己的設定，讀回還相符：完全不可開始，
    /// 也不可改用設定檔。
    #[test]
    fn service_switch_is_refused_unless_the_service_is_ready() {
        let e = apply_by_installation(
            true,
            || panic!("服務模式不需要查詢帳號"),
            || Err("not running".into()),
            || panic!("服務沒有執行，不可呼叫 --option"),
            || panic!("已安裝服務，不可改設定檔"),
        );
        assert_eq!(e, Err("not running".into()));
    }

    #[test]
    fn stopped_service_has_no_current_config() {
        use ConfigSource::{File, Service, Unavailable};
        for elevated in [true, false] {
            assert_eq!(config_source(true, || false, || elevated), Unavailable);
            let unused = || panic!("沒有安裝服務，不必查詢");
            assert_eq!(config_source(false, unused, || elevated), File);
        }
        assert_eq!(config_source(true, || true, || true), Service);
        assert_eq!(config_source(true, || true, || false), File);
    }

    /// 另一個帳號的設定檔不可顯示成登入者目前的設定。
    #[test]
    fn config_of_another_account_is_not_shown_as_current() {
        for account in [
            Status::Pending,
            Status::Known(Some(Issue::Other)),
            Status::Known(Some(Issue::Unknown)),
        ] {
            assert_eq!(own_config(account, || panic!("不可讀取")), None);
        }
        let own = p("", "h:1");
        let shown = own_config(Status::Known(None), || own.clone());
        assert_eq!(shown, Some(own.clone()));
    }

    #[test]
    fn default_is_reserved_and_immutable() {
        assert!(validate(&p("Default", "x:1")).is_err());
        assert!(validate(&p("  default ", "x:1")).is_err()); // 不分大小寫、忽略空白
        assert!(delete("Default").is_err());
        assert!(delete("DEFAULT").is_err());
    }

    #[test]
    fn invalid_fields_are_rejected() {
        let mut bad = p("lab", "192.0.2.1:21116");
        assert!(validate(&bad).is_ok());
        bad.server = "host
relay-server = 'evil'"
            .into();
        assert!(validate(&bad).is_err());
        bad = p("lab", "h:1");
        bad.api = "javascript:alert(1)".into();
        assert!(validate(&bad).is_err());
        bad = p("lab", "h:1");
        bad.key = "k
[x]"
        .into();
        assert!(validate(&bad).is_err());
        assert!(validate(&p(
            "a
b", "h:1"
        ))
        .is_err());
        // apply 與儲存都共用 validate_fields（profiles.json 可能被外部改過）；
        // 這裡直接測驗證函式，避免測試真的去關閉使用者的 RustDesk
        assert!(validate_fields(&p("lab", "bad host")).is_err());
    }

    #[test]
    fn empty_profile_is_rejected() {
        assert!(validate(&p("lab", "")).is_err());
        assert!(validate(&p("lab", "192.0.2.1")).is_ok());
    }

    /// 在暫存資料夾驗證存檔相關行為（不碰真實的使用者資料）。
    #[test]
    fn favorites_and_default_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("rdswitch-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();
        for k in ["APPDATA", "XDG_CONFIG_HOME", "HOME", "USERPROFILE"] {
            std::env::set_var(k, &tmp);
        }
        let names = || {
            all()
                .unwrap()
                .into_iter()
                .map(|p| p.name)
                .collect::<Vec<_>>()
        };

        assert_eq!(names(), ["Default"]); // 一開始只有內建的 Default

        save_as(None, p("lab", "192.0.2.1:21116")).unwrap();
        assert!(save_as(None, p("Default", "x:1")).is_err());
        assert!(save_as(None, p("lab", "192.0.2.9:1")).is_err()); // 新增不可無聲覆蓋同名項目
        assert_eq!(names(), ["Default", "lab"]);

        set_favorite("Default", true).unwrap();
        set_favorite("lab", true).unwrap();
        assert_eq!(load_favorites().unwrap(), ["Default", "lab"]);
        assert!(set_favorite("nope", true).is_err());

        set_favorite("Default", false).unwrap();
        assert_eq!(load_favorites().unwrap(), ["lab"]);

        // 改名：最愛跟著改名、內容保留；不可改成 Default 或與其他項目重名
        save_as(None, p("other", "192.0.2.5:1")).unwrap();
        assert!(save_as(Some("lab"), p("other", "192.0.2.1:21116")).is_err());
        assert!(save_as(Some("lab"), p("default", "192.0.2.1:21116")).is_err());
        assert!(save_as(Some("Default"), p("x", "192.0.2.1:21116")).is_err());
        save_as(Some("lab"), p("實驗室", "192.0.2.1:21116")).unwrap();
        assert_eq!(names(), ["Default", "other", "實驗室"]);
        assert_eq!(load_favorites().unwrap(), ["實驗室"]);
        assert_eq!(find("實驗室").unwrap().server, "192.0.2.1:21116");
        save_as(Some("實驗室"), p("實驗室", "192.0.2.7:1")).unwrap(); // 名稱不變只改內容
        assert_eq!(find("實驗室").unwrap().server, "192.0.2.7:1");
        delete("other").unwrap();
        assert!(find("lab").is_err());

        delete("實驗室").unwrap(); // 刪除 profile 時一併移出最愛
        assert!(load_favorites().unwrap().is_empty());
        assert_eq!(names(), ["Default"]);

        // 舊版遺留的「欄位全空」profile（例如 official）等同 Default，載入時略過
        fs::write(profiles_path(), r#"{"official":{}, "x":{"server":"a:1"}}"#).unwrap();
        assert_eq!(names(), ["Default", "x"]);

        // favorites.json 損毀時，刪除與改名都必須整個不做（不可留下做了一半的變更）
        save_as(None, p("keep", "192.0.2.3:1")).unwrap();
        fs::write(favorites_path(), "{壞掉").unwrap();
        assert!(delete("keep").is_err());
        assert!(find("keep").is_ok());
        assert!(save_as(Some("keep"), p("keep2", "192.0.2.3:1")).is_err());
        assert!(find("keep").is_ok() && find("keep2").is_err());

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn favorite_rename_helper() {
        let fav = vec!["a".to_string(), "b".to_string()];
        assert_eq!(renamed_favorite(&fav, "a", "c").unwrap(), ["c", "b"]);
        assert!(renamed_favorite(&fav, "x", "c").is_none());
    }

    #[test]
    fn favorites_parse_does_not_swallow_errors() {
        assert_eq!(parse_favorites(None).unwrap(), Vec::<String>::new()); // 不存在 = 沒有最愛
        assert_eq!(parse_favorites(Some(r#"["a","b"]"#)).unwrap(), ["a", "b"]);
        assert!(parse_favorites(Some("{壞掉")).is_err()); // 損毀要回報，不可當成空清單
        assert!(parse_favorites(Some(r#"{"a":1}"#)).is_err());
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rdswitch-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        d
    }

    fn writer() -> AtomicWriter<'static> {
        AtomicWriter {
            strict: false,
            nonce: &backup::os_random_u64,
        }
    }

    #[test]
    fn write_config_file_updates_backs_up_and_verifies() {
        let dir = temp_dir("write-ok");
        let cfg = dir.join(CONFIG_NAME);
        fs::write(
            &cfg,
            "[options]
key = 'old'
",
        )
        .unwrap();
        let mut backed_up = Vec::new();
        write_config_file(&cfg, &p("lab", "192.0.2.1:21116"), &writer(), |d| {
            backed_up = d.to_vec();
            Ok(())
        })
        .unwrap();
        assert_eq!(backed_up, b"[options]\nkey = 'old'\n");
        let o = tomledit::get_options(&fs::read_to_string(&cfg).unwrap());
        assert_eq!(o["custom-rendezvous-server"], "192.0.2.1:21116");
        assert!(!o.contains_key("key")); // 空欄位 = 移除
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "不可留下暫存檔");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_config_file_aborts_when_backup_fails_and_leaves_file_untouched() {
        let dir = temp_dir("write-bkfail");
        let cfg = dir.join(CONFIG_NAME);
        fs::write(
            &cfg,
            "[options]
key = 'old'
",
        )
        .unwrap();
        let r = write_config_file(
            &cfg,
            &p("lab", "h:1"),
            &writer(),
            |_| Err("備份壞了".into()),
        );
        assert_eq!(r.unwrap_err(), "備份壞了");
        assert_eq!(
            fs::read_to_string(&cfg).unwrap(),
            "[options]
key = 'old'
"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_config_file_cleans_tmp_when_replace_fails() {
        let dir = temp_dir("write-replace");
        // 目標是「資料夾」，rename 檔案到資料夾上會失敗
        let cfg = dir.join(CONFIG_NAME);
        fs::create_dir_all(cfg.join("sub")).unwrap();
        let r = write_config_file(&cfg, &p("lab", "h:1"), &writer(), |_| Ok(()));
        assert!(r.is_err());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "不可留下暫存檔");
        let _ = fs::remove_dir_all(&dir);
    }

    /// 設定資料夾是 junction（指向只有管理員讀得到的位置）：提權時不讀、不備份、不寫。
    #[cfg(windows)]
    #[test]
    fn write_config_file_refuses_a_junction_when_elevated() {
        let dir = temp_dir("write-junction");
        let victim = dir.join("victim");
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join(CONFIG_NAME), "secret = 1\n").unwrap();
        let link = dir.join("config");
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&victim)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        let strict = AtomicWriter {
            strict: true,
            nonce: &backup::os_random_u64,
        };
        let mut backed_up = false;
        let r = write_config_file(&link.join(CONFIG_NAME), &p("lab", "h:1"), &strict, |_| {
            backed_up = true;
            Ok(())
        });
        assert!(r.is_err());
        assert!(!backed_up, "不可把連結指向的內容寫進備份");
        assert_eq!(
            fs::read_to_string(victim.join(CONFIG_NAME)).unwrap(),
            "secret = 1\n"
        );
        let _ = fs::remove_dir(&link);
        let _ = fs::remove_dir_all(&dir);
    }

    /// 重複的 key（不合法的 TOML）只有第一個會被改寫，讀回仍是舊值：要發現並還原成原本的內容。
    #[test]
    fn write_config_file_restores_the_original_when_verification_fails() {
        let dir = temp_dir("write-restore");
        let cfg = dir.join(CONFIG_NAME);
        let original = "[options]\nkey = 'a'\nkey = 'b'\n";
        fs::write(&cfg, original).unwrap();
        let mut target = p("lab", "h:1");
        target.key = "NEW".into();
        let e = write_config_file(&cfg, &target, &writer(), |_| Ok(())).unwrap_err();
        assert_eq!(
            e,
            switch::with_rollback(&switch::mismatch("key", "b", "NEW"), Ok(()))
        );
        assert_eq!(fs::read_to_string(&cfg).unwrap(), original);
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1, "不可留下暫存檔");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn write_config_file_creates_a_missing_file_without_backup() {
        let dir = temp_dir("write-new");
        let cfg = dir.join("config").join(CONFIG_NAME);
        write_config_file(&cfg, &p("lab", "h:1"), &writer(), |_| {
            panic!("沒有原檔就沒有東西要備份")
        })
        .unwrap();
        assert!(verify_written(&cfg, &p("lab", "h:1"), false).is_ok());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn restart_failure_is_never_hidden() {
        let err = |s: &str| Err::<(), _>(s.to_string());
        assert_eq!(with_restart_result(Ok(()), Ok(())), Ok(()));
        assert_eq!(with_restart_result(err("寫入"), Ok(())), err("寫入"));
        let e = with_restart_result(Ok(()), err("降權")).unwrap_err();
        assert!(e.contains("降權"), "{e}");
        let e = with_restart_result(err("寫入"), err("降權")).unwrap_err();
        assert!(e.contains("寫入") && e.contains("降權"), "{e}");
    }

    #[test]
    fn verify_written_detects_mismatch() {
        let dir = temp_dir("verify");
        let cfg = dir.join(CONFIG_NAME);
        fs::write(
            &cfg,
            "[options]
custom-rendezvous-server = 'other:1'
",
        )
        .unwrap();
        let check = |q: &Profile| verify_written(&cfg, q, false);
        assert!(check(&p("lab", "h:1")).is_err());
        assert!(check(&p("lab", "other:1")).is_ok());
        // 其餘三欄同樣要驗證
        for field in ["relay", "api", "key"] {
            let mut q = p("lab", "other:1");
            match field {
                "relay" => q.relay = "r:1".into(),
                "api" => q.api = "https://a.example.com".into(),
                _ => q.key = "K".into(),
            }
            assert!(check(&q).is_err(), "{field}");
        }
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_config_compares_all_four_fields_but_not_the_name() {
        let base = Profile {
            relay: "r:1".into(),
            api: "https://a.example.com".into(),
            key: "K".into(),
            ..p("a", "h:1")
        };
        let renamed = Profile {
            name: "b".into(),
            ..base.clone()
        };
        assert!(base.same_config(&renamed));
        let edits: [fn(&mut Profile); 4] = [
            |q| q.server = "x".into(),
            |q| q.relay = "x".into(),
            |q| q.api = "x".into(),
            |q| q.key = "x".into(),
        ];
        for edit in edits {
            let mut q = base.clone();
            edit(&mut q);
            assert!(!base.same_config(&q), "{q:?}");
        }
    }

    #[test]
    fn current_config_is_read_from_all_four_options() {
        let text = "[options]\ncustom-rendezvous-server = 'h:1'\nrelay-server = 'r'\n\
api-server = 'https://a.example.com'\nkey = 'K'\n";
        let c = config_in(text);
        assert_eq!(
            [&c.server, &c.relay, &c.api, &c.key],
            ["h:1", "r", "https://a.example.com", "K"]
        );
        assert!(config_in("").same_config(&default_profile()));
        // 任何一欄讀不到就不採用部分結果
        for missing in OPTION_KEYS {
            let get = |k: &str| (k != missing).then(String::new).ok_or(());
            assert_eq!(Profile::from_options(get), Err(()), "{missing}");
        }
    }

    /// 查詢失敗的紀錄要說明是哪一項、什麼原因，但不可帶出已讀到的值。
    #[test]
    fn a_failed_query_names_the_option_and_never_a_value() {
        for (failing, reason) in [
            ("api-server", ReadError::TimedOut),
            ("key", ReadError::Unreadable),
        ] {
            let e = ask_running(|k| {
                if k == failing {
                    Err(reason)
                } else {
                    Ok(format!("SECRET-{k}"))
                }
            })
            .unwrap_err();
            assert!(
                e.contains(failing) && e.contains(&format!("{reason:?}")),
                "{e}"
            );
            assert!(!e.contains("SECRET"), "{e}");
        }
        assert!(ask_running(|_| Ok("v".into())).is_ok());
    }

    #[test]
    fn default_profile_is_empty_config() {
        let d = default_profile();
        assert_eq!(d.name, "Default");
        assert!(d.is_empty_config());
    }
}

#[cfg(test)]
mod e2e {
    use super::*;
    use std::time::Duration;

    /// 真實驗證（需以系統管理員/root 執行，且會暫時改動真實的 RustDesk 設定）：
    /// 切到 RDS_E2E_PROFILE 指定的 profile，確認 RustDesk 回報已採用，最後切回原設定。
    #[test]
    #[ignore]
    fn switch_real_profile_and_restore() {
        let name = std::env::var("RDS_E2E_PROFILE").expect("set RDS_E2E_PROFILE");
        let target = find(&name).expect("profile");
        let current = || {
            super::current(platform::account_status()).expect("請以登入 Windows 的同一個帳號執行")
        };
        let orig = Profile {
            name: "orig".into(),
            ..current()
        };

        let r = apply(&target);
        let during = current();
        println!("切換後 RustDesk 回報的設定：{during:?}");
        std::thread::sleep(Duration::from_secs(10));
        let back = apply(&orig);
        let after = current();
        println!("還原後 RustDesk 回報的設定：{after:?}");

        r.expect("apply target");
        back.expect("restore");
        assert!(during.same_config(&target));
        assert!(after.same_config(&orig));
    }

    /// 需以系統管理員執行：開機自動啟動排程工作的建立/查詢/刪除。
    /// 排程只允許指向 Program Files 內的執行檔（正式版以 NSIS perMachine 安裝在那裡）；
    /// 測試執行檔在 target 資料夾，等同「不在 Program Files 的安裝」，
    /// 因此這裡驗證的是「拒絕建立、且不留下排程工作」，刪除流程照常驗證。
    /// 「Program Files 內可以建立」需以安裝後的正式版手動驗證。
    #[cfg(windows)]
    #[test]
    #[ignore]
    fn autostart_task_roundtrip() {
        // 以「工作是否存在」把關：指向別處的工作會回報未啟用，但仍不可被這個測試刪掉
        assert_eq!(
            platform::autostart_task_exists(),
            Ok(false),
            "測試前不應已存在排程工作"
        );
        assert!(
            platform::set_autostart(true).is_err(),
            "不安全的位置必須拒絕"
        );
        assert_eq!(platform::autostart_task_exists(), Ok(false));
        platform::set_autostart(false).expect("delete");
        assert_eq!(platform::autostart_task_exists(), Ok(false));
    }
}
