//! 日誌：應用程式／錯誤日誌與操作紀錄（audit）分檔，皆為 JSON Lines。
//!
//! - 業務程式只依賴 `AppLog`／`AuditLog`；輸出端（`LineSink`）與時鐘由建構時注入。
//! - 寫日誌失敗只寫到 stderr，絕不影響主功能。
//! - 位置見 `platform::log_dir`：提權執行時放在只有管理員可寫的系統資料夾，
//!   因為輪替與刪除是以路徑操作，放在使用者可寫處會被 symlink/junction 導向系統檔案。
//!   資料夾另以 `platform::securefs` 檢查並在執行期間保持開啟。
//! - 同時登入多人時，全機的 rdswitch 共用同一組日誌，以資料夾內的鎖檔互斥（見 `sink`）。

// `config` 與 `sink` 也給 macOS 的 root 小工具使用（src/machelper/auditfile.rs）
pub(crate) mod config;
mod hidden;
mod record;
mod retention;
pub(crate) mod sink;

pub use hidden::{message as hide_message, secret};
#[cfg(test)]
pub use record::sanitize;
pub use record::{Actor, Level, Outcome};

use crate::platform::filelock::FileLock;
use crate::platform::{self, securefs};
use sink::{Clock, LineSink, RotatingSink};
use std::cell::{Cell, RefCell};
use std::io::{self, Write};
use std::sync::LazyLock;
use std::time::SystemTime;

/// 應用程式與錯誤日誌。
pub trait AppLog {
    fn log(&self, level: Level, module: &str, message: &str, stack: Option<&str>);
}

/// 操作紀錄。
pub trait AuditLog {
    fn audit(&self, action: &str, target: &str, result: Outcome);

    /// 以指定的人記錄：事後補記時，執行本程式的未必是當初操作的人。
    fn audit_as(&self, actor: &Actor, action: &str, target: &str, result: Outcome);

    /// 讓已寫出的紀錄落盤；行程即將結束或重啟時呼叫。
    fn sync(&self);
}

/// 全域 logger 的操作紀錄介面，供需要注入 `AuditLog` 的呼叫端使用。
pub struct Global;

impl AuditLog for Global {
    fn audit(&self, action: &str, target: &str, result: Outcome) {
        audit(action, target, result);
    }

    fn audit_as(&self, actor: &Actor, action: &str, target: &str, result: Outcome) {
        with_logger(|l| l.audit_as(actor, action, target, result));
    }

    fn sync(&self) {
        with_logger(|l| l.sync());
    }
}

/// 把紀錄格式化後交給輸出端的 logger。
pub struct Logger {
    app: Box<dyn LineSink>,
    audit: Box<dyn LineSink>,
    level: Level,
    clock: Clock,
    /// 沒有在任何操作範圍內時使用的 correlation ID（代表本次執行）。
    session: String,
    /// 寫進操作紀錄的作業系統帳號。
    actor: Actor,
    /// 持有期間日誌資料夾無法被改名或替換。
    _dir: Option<securefs::SecureDir>,
}

/// 無法寫日誌時的最後手段。不用 `eprintln!`：stderr 寫入失敗時它會 panic。
fn warn_stderr(message: &str) {
    let _ = writeln!(io::stderr(), "rdswitch log: {message}");
}

impl Logger {
    fn emit(sink: &dyn LineSink, line: serde_json::Result<String>) {
        let result = line
            .map_err(io::Error::other)
            .and_then(|l| sink.write_line(&l));
        if let Err(e) = result {
            warn_stderr(&format!("write failed: {e}"));
        }
    }

    fn correlation_id(&self) -> String {
        CORRELATION
            .with(|c| c.borrow().clone())
            .unwrap_or_else(|| self.session.clone())
    }
}

impl AppLog for Logger {
    fn log(&self, level: Level, module: &str, message: &str, stack: Option<&str>) {
        if level >= self.level {
            let line = record::app_line(
                (self.clock)(),
                level,
                module,
                &self.correlation_id(),
                message,
                stack,
            );
            Self::emit(self.app.as_ref(), line);
        }
    }
}

impl AuditLog for Logger {
    fn audit(&self, action: &str, target: &str, result: Outcome) {
        self.audit_as(&self.actor, action, target, result);
    }

    fn audit_as(&self, actor: &Actor, action: &str, target: &str, result: Outcome) {
        let line = record::audit_line(
            (self.clock)(),
            &self.correlation_id(),
            actor,
            action,
            target,
            result,
        );
        Self::emit(self.audit.as_ref(), line);
    }

    fn sync(&self) {
        for sink in [&self.audit, &self.app] {
            if let Err(e) = sink.sync() {
                warn_stderr(&format!("sync failed: {e}"));
            }
        }
    }
}

// ---- 組裝 ----

/// 丟棄所有內容：日誌資料夾無法使用，或在測試中。
struct NullSink;

impl LineSink for NullSink {
    fn write_line(&self, _line: &str) -> io::Result<()> {
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}

impl Logger {
    fn disabled() -> Self {
        Logger {
            app: Box::new(NullSink),
            audit: Box::new(NullSink),
            level: Level::Error,
            clock: SystemTime::now,
            session: new_correlation_id(),
            actor: Actor::default(),
            _dir: None,
        }
    }

    /// 依 `platform::log_dir` 建立檔案 logger。
    fn to_files() -> io::Result<Self> {
        let (dir, strict) = platform::log_dir();
        let guard = securefs::prepare_private_dir(&dir, strict)?;
        let (cfg, config_error) =
            match securefs::read_no_follow(&dir.join(config::FILE_NAME), strict) {
                Ok(data) => config::parse(Some(&data)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => config::parse(None),
                Err(e) => (config::unusable(), Some(e.to_string())),
            };
        let clock: Clock = SystemTime::now;
        // 無法上鎖不可讓日誌停用：操作紀錄比「多人同時寫入時的保證」重要
        let mut lock_error = None;
        let mut lock = |name: &str| {
            FileLock::open(&guard, name, strict)
                .map_err(|e| lock_error = Some(e))
                .ok()
        };
        let (app_lock, audit_lock) = (lock("app.lock"), lock("audit.lock"));
        let logger = Logger {
            app: Box::new(RotatingSink::open(&dir, "app", cfg.app, app_lock, clock)?),
            audit: Box::new(RotatingSink::open(
                &dir, "audit", cfg.audit, audit_lock, clock,
            )?),
            level: cfg.level,
            clock,
            session: new_correlation_id(),
            actor: current_actor(),
            _dir: Some(guard),
        };
        if let Some(e) = config_error {
            let message =
                format!("日誌設定檔無法使用，改用預設值（操作紀錄保留期限暫用上限）：{e}");
            logger.log(Level::Warn, "logging", &message, None);
        }
        if let Some(e) = lock_error {
            let message = format!("無法開啟日誌的鎖檔，同時執行多個 rdswitch 時可能遺失紀錄：{e}");
            logger.log(Level::Warn, "logging", &message, None);
        }
        Ok(logger)
    }
}

/// 第一次寫日誌時才開檔：被 single-instance 擋下的第二個行程不會碰日誌檔。
static LOGGER: LazyLock<Logger> = LazyLock::new(|| {
    // 測試不可寫進真實的系統資料夾
    if cfg!(test) {
        return Logger::disabled();
    }
    Logger::to_files().unwrap_or_else(|e| {
        warn_stderr(&format!("logging disabled: {e}"));
        Logger::disabled()
    })
});

thread_local! {
    static CORRELATION: RefCell<Option<String>> = const { RefCell::new(None) };
    static IN_LOGGER: Cell<bool> = const { Cell::new(false) };
    /// 本執行緒最近一筆「開始」紀錄的（動作, correlation ID）。
    static STARTED: RefCell<Option<(String, String)>> = const { RefCell::new(None) };
}

/// 取用全域 logger。寫日誌途中又要寫日誌（例如 logger 內部 panic 觸發 hook）時直接略過，
/// 避免死結。
fn with_logger(f: impl FnOnce(&Logger)) {
    if IN_LOGGER.with(|flag| flag.replace(true)) {
        return;
    }
    f(&LOGGER);
    IN_LOGGER.with(|flag| flag.set(false));
}

// ---- 呼叫端使用的函式 ----

pub fn info(module: &str, message: &str) {
    with_logger(|l| l.log(Level::Info, module, message, None));
}

pub fn warn(module: &str, message: &str) {
    with_logger(|l| l.log(Level::Warn, module, message, None));
}

pub fn error(module: &str, message: &str) {
    with_logger(|l| l.log(Level::Error, module, message, None));
}

/// 反覆檢查的狀態只在問題改變時記錄。畫面每次更新都會重新查詢，同樣的原因只記一次，
/// 才不會洗掉其他紀錄；恢復正常之後再次發生會重新記錄。
pub struct OnChange(std::sync::Mutex<Option<String>>);

impl OnChange {
    pub const fn new() -> Self {
        Self(std::sync::Mutex::new(None))
    }

    /// `problem`：這次檢查的結果，`None` 代表正常。
    pub fn observe(&self, problem: Option<String>, log: impl FnOnce(&str)) {
        let mut last = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if *last != problem {
            if let Some(reason) = &problem {
                log(reason);
            }
            *last = problem;
        }
    }
}

pub fn audit(action: &str, target: &str, result: Outcome) {
    if result == Outcome::Started {
        let started = current_id().map(|id| (action.to_string(), id));
        STARTED.with(|s| *s.borrow_mut() = started);
    }
    with_logger(|l| l.audit(action, target, result));
}

/// 正在執行本程式的人。
pub fn current_actor() -> Actor {
    Actor {
        account: platform::account_label(),
        session_account: platform::session_account_label(),
    }
}

/// 本執行緒目前範圍的 correlation ID。
pub fn current_id() -> Option<String> {
    CORRELATION.with(|c| c.borrow().clone())
}

/// 取走本執行緒剛記下的 `action`「開始」紀錄的 correlation ID，讓結果紀錄沿用。
/// 必須與記「開始」的地方在同一執行緒，且中間沒有讓出執行權（`await`）。
pub fn take_started(action: &str) -> Option<String> {
    STARTED.with(|s| {
        s.borrow_mut()
            .take_if(|(started, _)| started == action)
            .map(|(_, id)| id)
    })
}

/// 產生 16 位十六進位的 correlation ID。
pub fn new_correlation_id() -> String {
    // 亂數來源失敗只影響紀錄的關聯，不可影響主功能
    format!(
        "{:016x}",
        crate::backup::os_random_u64().unwrap_or_default()
    )
}

/// 在 `f` 執行期間，本執行緒的紀錄都使用 `id`。
pub fn in_scope<T>(id: &str, f: impl FnOnce() -> T) -> T {
    let previous = CORRELATION.with(|c| c.replace(Some(id.to_string())));
    let out = f();
    CORRELATION.with(|c| *c.borrow_mut() = previous);
    out
}

/// 執行一個會改變狀態的操作：記下操作紀錄（成功或失敗），失敗時另記錯誤日誌。
/// 操作中的所有紀錄共用同一個 correlation ID。回傳值原樣傳回。
pub fn audited<T>(
    action: &str,
    target: &str,
    f: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    in_scope(&new_correlation_id(), || {
        let result = f();
        match &result {
            Ok(_) => audit(action, target, Outcome::Success),
            Err(e) => failure(action, target, e),
        }
        result
    })
}

/// 記下失敗的操作與原因。
pub fn failure(action: &str, target: &str, reason: &str) {
    audit(action, target, Outcome::Failure);
    error("operation", &format!("{action} 失敗：{reason}"));
}

fn panic_message(payload: &dyn std::any::Any) -> &str {
    payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("(non-string panic payload)")
}

/// release 版是 `panic = "abort"`：hook 是行程結束前唯一能留下紀錄的地方。
pub fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info
            .location()
            .map(|l| format!("{}:{}", l.file(), l.line()))
            .unwrap_or_default();
        let message = format!("panic at {location}: {}", panic_message(info.payload()));
        let stack = std::backtrace::Backtrace::force_capture().to_string();
        with_logger(|l| l.log(Level::Error, "panic", &message, Some(&stack)));
        previous(info);
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};
    use std::time::UNIX_EPOCH;

    /// 畫面反覆更新時不重複記錄；原因改變，或恢復之後再次發生，都要再記一次。
    #[test]
    fn the_same_problem_is_logged_once_until_something_changes() {
        let problems = OnChange::new();
        let mut logged = vec![];
        for problem in [
            Some("a"),
            Some("a"),
            Some("b"),
            None,
            None,
            Some("b"),
            Some("b"),
        ] {
            problems.observe(problem.map(str::to_string), |r| logged.push(r.to_string()));
        }
        assert_eq!(logged, ["a", "b", "b"]);
    }

    #[derive(Clone, Default)]
    struct Memory(Arc<Mutex<Vec<String>>>);

    impl LineSink for Memory {
        fn write_line(&self, line: &str) -> io::Result<()> {
            self.0.lock().unwrap().push(line.to_string());
            Ok(())
        }

        fn sync(&self) -> io::Result<()> {
            self.0.lock().unwrap().push("sync".into());
            Ok(())
        }
    }

    struct Broken;

    impl LineSink for Broken {
        fn write_line(&self, _line: &str) -> io::Result<()> {
            Err(io::Error::other("disk full"))
        }

        fn sync(&self) -> io::Result<()> {
            Err(io::Error::other("disk full"))
        }
    }

    fn logger(app: impl LineSink + 'static, audit: impl LineSink + 'static) -> Logger {
        Logger {
            app: Box::new(app),
            audit: Box::new(audit),
            level: Level::Info,
            clock: || UNIX_EPOCH,
            session: "session".into(),
            actor: Actor {
                account: "PC\\tester".into(),
                session_account: Some("PC\\signed-in".into()),
            },
            _dir: None,
        }
    }

    fn field(line: &str, key: &str) -> String {
        let v: serde_json::Value = serde_json::from_str(line).unwrap();
        v[key].as_str().unwrap().to_string()
    }

    #[test]
    fn app_and_audit_records_go_to_separate_sinks() {
        let (app, audit) = (Memory::default(), Memory::default());
        let l = logger(app.clone(), audit.clone());
        l.log(Level::Debug, "m", "低於設定等級", None);
        l.log(Level::Warn, "m", "hello", None);
        l.audit("profile.create", "lab", Outcome::Success);
        assert_eq!(app.0.lock().unwrap().len(), 1);
        assert_eq!(audit.0.lock().unwrap().len(), 1);
        assert_eq!(
            field(&audit.0.lock().unwrap()[0], "action"),
            "profile.create"
        );
        assert_eq!(field(&audit.0.lock().unwrap()[0], "account"), "PC\\tester");
        assert_eq!(
            field(&audit.0.lock().unwrap()[0], "session_account"),
            "PC\\signed-in"
        );
    }

    #[test]
    fn records_in_a_scope_share_the_correlation_id() {
        let app = Memory::default();
        let l = logger(app.clone(), NullSink);
        in_scope("op-1", || l.log(Level::Info, "m", "a", None));
        l.log(Level::Info, "m", "b", None);
        let lines = app.0.lock().unwrap();
        assert_eq!(field(&lines[0], "correlation_id"), "op-1");
        assert_eq!(field(&lines[1], "correlation_id"), "session");
    }

    #[test]
    fn a_failing_sink_does_not_panic_or_propagate() {
        let l = logger(Broken, Broken);
        l.log(Level::Error, "m", "x", None);
        l.audit("a", "b", Outcome::Success);
        l.sync();
    }

    #[test]
    fn syncing_reaches_both_sinks() {
        let (app, audit) = (Memory::default(), Memory::default());
        logger(app.clone(), audit.clone()).sync();
        assert_eq!(*app.0.lock().unwrap(), ["sync"]);
        assert_eq!(*audit.0.lock().unwrap(), ["sync"]);
    }

    #[test]
    fn the_id_of_a_started_record_can_be_taken_over_once() {
        in_scope("op-7", || audit("a", "t", Outcome::Started));
        assert_eq!(take_started("other"), None);
        assert_eq!(take_started("a").as_deref(), Some("op-7"));
        assert_eq!(take_started("a"), None);
    }

    #[test]
    fn a_record_can_name_another_actor() {
        let audit = Memory::default();
        let l = logger(NullSink, audit.clone());
        let other = Actor {
            account: "PC\\other".into(),
            session_account: Some("PC\\other-signed-in".into()),
        };
        l.audit_as(&other, "a", "t", Outcome::Unknown);
        let lines = audit.0.lock().unwrap();
        assert_eq!(field(&lines[0], "account"), "PC\\other");
        assert_eq!(field(&lines[0], "session_account"), "PC\\other-signed-in");
        assert_eq!(field(&lines[0], "result"), "unknown");
    }

    #[test]
    fn audited_returns_the_operation_result() {
        assert_eq!(audited("a", "t", || Ok(7)), Ok(7));
        assert_eq!(
            audited::<()>("a", "t", || Err("boom".into())),
            Err("boom".to_string())
        );
    }

    #[test]
    fn panic_payload_is_extracted_from_both_string_types() {
        assert_eq!(panic_message(&"static"), "static");
        assert_eq!(panic_message(&String::from("owned")), "owned");
        assert_eq!(panic_message(&5_u8), "(non-string panic payload)");
    }
}
