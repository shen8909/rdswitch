//! 切換流程：停止 RustDesk -> 備份並改寫 root 設定 -> 啟動 -> 讀回驗證；失敗就還原。
//!
//! 不變條件：
//! - 可預期的失敗都在停止任何工作之前檢查完（`preflight`）。
//! - 由我們停止的工作，不論之後哪一步失敗，都會重新啟動並確認已載入。
//! - 原本就沒有在執行的工作不會被啟動：那可能是管理員刻意停止的。
//!   發佈版的 panic 是直接中止、不會執行 Drop，所以啟動寫成明確的步驟，不依賴 Drop。
//! - 執行期間不輸出任何內容：呼叫者若不讀取 stdout，寫入會卡住，RustDesk 就會停在關閉狀態。
//!
//! 執行中的 RustDesk 把設定放在記憶體，結束時可能回寫，所以必須先停止再改檔
//! （macOS 27.3 實測：兩個工作都 bootout 後修改、再 bootstrap，設定會保留並同步給使用者）。

use super::approved;
use super::config;
use super::fault::{Code, Fault};
use super::paths;
use super::ports::{AppTrust, AppVerifier, Domain, Job, Launchd, Pause, RootFiles, Stamp};
use super::request::Uid;
use super::server::{Server, ServerId};
use std::io;
use std::time::Duration;

/// 備份保留份數（與主程式的設定檔備份一致）。
const KEEP_BACKUPS: usize = 20;
const BACKUP_SUFFIX: &str = "-root-RustDesk2.toml";
/// 只有 root 讀得到（設定檔可能含敏感選項）。
const PRIVATE: u32 = 0o600;
/// launchd 工作定義的大小上限。
const MAX_PLIST: u64 = 64 * 1024;

/// bootout 之後等待工作消失：每 250 毫秒查一次，最多 25 秒（launchd 預設 20 秒後強制結束行程）。
const STOP_CHECKS: u32 = 100;
const STOP_INTERVAL: Duration = Duration::from_millis(250);
/// 啟動：每秒檢查一次，未載入就再試，最多 15 次。
const START_ROUNDS: u32 = 15;
/// 連續幾次都已載入才算啟動成功（避免把「正在移除中」誤認為執行中）。
const START_STABLE: u32 = 3;
/// 啟動後連續幾次讀回都正確才算成功（RustDesk 啟動後可能以舊設定覆寫）。
const VERIFY_CHECKS: u32 = 3;
const ONE_SECOND: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigState {
    /// 與切換前相同（沒有改過，或已還原）。
    Original,
    /// 還原失敗，內容不確定。
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceState {
    /// 沒有停止過任何工作（也就沒有改變任何東西）。
    Untouched,
    /// 已重新啟動並確認。
    Running,
    /// 無法確認已重新啟動。
    Unconfirmed,
}

/// 切換失敗時的原因與目前狀態，讓介面能說明「還能不能用、需不需要處理」。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub fault: Fault,
    pub config: ConfigState,
    pub services: ServiceState,
}

/// 尚未改變任何東西時的失敗。
impl From<Fault> for Failure {
    fn from(fault: Fault) -> Self {
        Self {
            fault,
            config: ConfigState::Original,
            services: ServiceState::Untouched,
        }
    }
}

/// 切換成功；`warning` 是不影響結果的問題（舊備份清理失敗）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Switched {
    pub warning: Option<Fault>,
}

/// 已改寫的設定檔：原本的內容用於還原。
struct Replaced {
    original: Option<Vec<u8>>,
    warning: Option<Fault>,
}

const SERVICE: Job = Job {
    domain: Domain::System,
    label: "com.carriez.RustDesk_service",
    plist: paths::SERVICE_PLIST,
};

fn agent_of(uid: Uid) -> Job {
    Job {
        domain: Domain::Gui(uid),
        label: "com.carriez.RustDesk_server",
        plist: paths::AGENT_PLIST,
    }
}

pub fn lock_fault(e: io::Error) -> Fault {
    let code = match e.kind() {
        io::ErrorKind::WouldBlock => Code::Busy,
        io::ErrorKind::NotFound => Code::NotInstalled,
        _ => Code::ListInvalid,
    };
    Fault::new(code, format!("lock: {e}"))
}

pub struct Switcher<'a> {
    pub files: &'a dyn RootFiles,
    pub launchd: &'a dyn Launchd,
    pub app: &'a dyn AppVerifier,
    pub pause: &'a dyn Pause,
    pub stamp: &'a dyn Stamp,
    /// 檢查都通過、即將停止工作時呼叫（寫入「開始」的稽核紀錄）。
    pub begin: &'a dyn Fn(),
}

impl Switcher<'_> {
    /// 切換到清單內的 `id`。`caller` 必須是安裝時核准的使用者。
    pub fn run(&self, caller: Uid, id: &ServerId) -> Result<Switched, Failure> {
        let _lock = self.files.lock(paths::LOCK).map_err(lock_fault)?;
        let list = approved::load(self.files)?;
        if list.uid() != caller {
            return Err(Fault::new(Code::CallerMismatch, "caller is not the approved user").into());
        }
        let server = list
            .find(id)
            .ok_or_else(|| Fault::new(Code::NotApproved, "id is not in the approved list"))?;
        let jobs = self.preflight(caller, server)?;
        (self.begin)();
        self.change(&jobs, server)
    }

    /// 停止任何工作之前的檢查：服務正在執行、要重新啟動的工作定義都在且安全、
    /// 備份資料夾可用、目前的設定檔可以安全改寫、RustDesk 是官方簽署的。
    /// 回傳要停止並重新啟動的工作，依停止的順序：先代理程式、後服務（與實機驗證的相同）。
    fn preflight(&self, caller: Uid, server: &Server) -> Result<Vec<Job>, Fault> {
        self.check_plist(&SERVICE)?;
        if !self.is_loaded(&SERVICE)? {
            return Err(stopped_by_others(&SERVICE));
        }
        let mut jobs = Vec::new();
        let agent = agent_of(caller);
        if self.is_loaded(&agent)? {
            self.check_plist(&agent)?;
            jobs.push(agent);
        }
        jobs.push(SERVICE);
        self.files
            .list(paths::BACKUP_DIR)
            .map_err(Fault::io(Code::BackupFailed, "backup directory"))?;
        config::rewrite(self.read_config()?.as_deref(), server)?;
        self.check_app()?; // 放在最後，縮短「檢查」到「重新啟動」之間的空窗
        Ok(jobs)
    }

    fn check_plist(&self, job: &Job) -> Result<(), Fault> {
        self.files
            .read(job.plist, MAX_PLIST)
            .map_err(Fault::io(Code::ServiceMissing, job.plist))?
            .map(|_| ())
            .ok_or_else(|| Fault::new(Code::ServiceMissing, format!("{} is missing", job.plist)))
    }

    /// 重新啟動服務等於讓 launchd 以 root 執行 App 內的程式，而 admin 群組可以替換這個 App。
    /// 不是官方簽署、被改過或無法確認，就不切換（執行中的服務維持原狀）。
    fn check_app(&self) -> Result<(), Fault> {
        let refuse = |code, why: &str| {
            let app = paths::RUSTDESK_APP;
            Err(Fault::new(code, format!("{app}: {why}")))
        };
        match self.app.verify(paths::RUSTDESK_APP) {
            Ok(AppTrust::Official) => Ok(()),
            Ok(AppTrust::NotOfficial) => refuse(
                Code::AppNotOfficial,
                "not signed by the official RustDesk team",
            ),
            Ok(AppTrust::Invalid) => refuse(
                Code::AppSignatureInvalid,
                "missing, unsigned or modified after signing",
            ),
            Err(e) => refuse(Code::AppCheckFailed, &format!("cannot run codesign: {e}")),
        }
    }

    fn change(&self, jobs: &[Job], server: &Server) -> Result<Switched, Failure> {
        let mut stopped = Vec::new(); // 由我們停止、必須重新啟動的工作
        let replaced = match self.stop_all(jobs, &mut stopped) {
            Ok(()) => self.replace_config(server),
            Err(fault) => Err((fault, ConfigState::Original)),
        };
        let started = self.start_all(&stopped); // 不論上面成敗都要執行
        let replaced = match replaced {
            Ok(r) => r,
            Err((fault, config)) => {
                return Err(Failure {
                    fault,
                    config,
                    services: service_state(&stopped, &started),
                })
            }
        };
        match started.and_then(|()| self.verify(server)) {
            Ok(()) => Ok(Switched {
                warning: replaced.warning,
            }),
            Err(fault) => Err(self.roll_back(&stopped, fault, replaced.original.as_deref())),
        }
    }

    /// 啟動後才發現失敗：再停一次、還原、啟動。停不下來就不改檔（執行中的 RustDesk 會覆寫），
    /// 回報內容不確定。
    fn roll_back(&self, jobs: &[Job], fault: Fault, original: Option<&[u8]>) -> Failure {
        let unloaded = jobs.iter().try_for_each(|job| {
            if self.is_loaded(job)? {
                self.unload(job)
            } else {
                Ok(())
            }
        });
        let config = match unloaded {
            Ok(()) => self.restore(original),
            Err(_) => ConfigState::Unknown,
        };
        let started = self.start_all(jobs);
        Failure {
            fault,
            config,
            services: service_state(jobs, &started),
        }
    }

    fn is_loaded(&self, job: &Job) -> Result<bool, Fault> {
        self.launchd
            .is_loaded(job)
            .map_err(|e| Fault::new(Code::LaunchdQuery, format!("{}: {e}", job.target())))
    }

    /// 依序停止。每個工作在停止之前先記進 `stopped`，中途失敗時才知道哪些要重新啟動。
    /// 檢查之後才被別人停止的工作不記入，也就不會由我們啟動。
    fn stop_all(&self, jobs: &[Job], stopped: &mut Vec<Job>) -> Result<(), Fault> {
        for job in jobs {
            if !self.is_loaded(job)? {
                return Err(stopped_by_others(job));
            }
            stopped.push(*job);
            self.unload(job)?;
        }
        Ok(())
    }

    /// bootout 的結束碼不可靠（可能回報「進行中」），以查詢到的狀態為準。
    fn unload(&self, job: &Job) -> Result<(), Fault> {
        let result = self.launchd.bootout(job);
        for _ in 0..STOP_CHECKS {
            if !self.is_loaded(job)? {
                return Ok(());
            }
            self.pause.pause(STOP_INTERVAL);
        }
        let why = result.map_or_else(|e| e.to_string(), |()| "still loaded".into());
        Err(Fault::new(
            Code::StopFailed,
            format!("bootout {}: {why}", job.target()),
        ))
    }

    /// 啟動 `jobs`（順序與停止相反），直到連續數次確認都已載入。bootout 剛結束時 bootstrap 可能暫時失敗，
    /// 所以每一輪都重試；一個工作失敗不影響另一個。
    fn start_all(&self, jobs: &[Job]) -> Result<(), Fault> {
        if jobs.is_empty() {
            return Ok(());
        }
        let mut stable = 0;
        let mut last = String::from("not stable");
        for _ in 0..START_ROUNDS {
            let mut all = true;
            for job in jobs.iter().rev() {
                if matches!(self.launchd.is_loaded(job), Ok(true)) {
                    continue;
                }
                all = false;
                if let Err(e) = self.launchd.bootstrap(job) {
                    last = format!("bootstrap {}: {e}", job.target());
                }
            }
            stable = if all { stable + 1 } else { 0 };
            if stable == START_STABLE {
                return Ok(());
            }
            self.pause.pause(ONE_SECOND);
        }
        Err(Fault::new(Code::StartFailed, last))
    }

    fn read_config(&self) -> Result<Option<Vec<u8>>, Fault> {
        self.files
            .read(paths::ROOT_CONFIG, config::MAX_BYTES)
            .map_err(Fault::io(Code::ConfigUnreadable, "read root config"))
    }

    /// 備份並改寫設定檔。RustDesk 結束時可能回寫，所以停止之後要重新讀取。
    /// 失敗時設定檔維持或還原成原本的內容。
    fn replace_config(&self, server: &Server) -> Result<Replaced, (Fault, ConfigState)> {
        let untouched = |f: Fault| (f, ConfigState::Original);
        let original = self.read_config().map_err(untouched)?;
        let new = config::rewrite(original.as_deref(), server).map_err(untouched)?;
        let warning = match &original {
            Some(data) => self.back_up(data).map_err(untouched)?,
            None => None,
        };
        let written = self
            .files
            .write(paths::ROOT_CONFIG, &new, PRIVATE)
            .map_err(Fault::io(Code::WriteFailed, "write root config"))
            .and_then(|()| self.check_config(server));
        match written {
            Ok(()) => Ok(Replaced { original, warning }),
            // 寫入回報失敗時檔案仍可能已被取代，所以一律還原
            Err(fault) => Err((fault, self.restore(original.as_deref()))),
        }
    }

    fn check_config(&self, server: &Server) -> Result<(), Fault> {
        if config::matches(self.read_config()?.as_deref(), server)? {
            Ok(())
        } else {
            Err(Fault::new(
                Code::VerifyFailed,
                "root config does not match the requested server",
            ))
        }
    }

    fn verify(&self, server: &Server) -> Result<(), Fault> {
        for i in 0..VERIFY_CHECKS {
            if i > 0 {
                self.pause.pause(ONE_SECOND);
            }
            self.check_config(server)?;
        }
        Ok(())
    }

    /// 還原成 `original`，並讀回確認；原本不存在就刪除。
    fn restore(&self, original: Option<&[u8]>) -> ConfigState {
        let same = || matches!(self.read_config(), Ok(now) if now.as_deref() == original);
        if !same() {
            // 結果以讀回的內容為準，這裡的錯誤不需要另外處理
            let _ = match original {
                Some(data) => self.files.write(paths::ROOT_CONFIG, data, PRIVATE),
                None => self.files.remove(paths::ROOT_CONFIG),
            };
        }
        if same() {
            ConfigState::Original
        } else {
            ConfigState::Unknown
        }
    }

    /// 寫入一份新的備份，再清掉過舊的。備份失敗就取消切換；清理失敗只是警告。
    fn back_up(&self, data: &[u8]) -> Result<Option<Fault>, Fault> {
        let nonce = self
            .stamp
            .nonce()
            .map_err(Fault::io(Code::BackupFailed, "random"))?;
        let name = format!("{}-{nonce:016x}{BACKUP_SUFFIX}", self.stamp.unix_secs());
        self.files
            .write(&format!("{}/{name}", paths::BACKUP_DIR), data, PRIVATE)
            .map_err(Fault::io(Code::BackupFailed, "write backup"))?;
        Ok(self
            .prune_backups(&name)
            .err()
            .map(Fault::io(Code::BackupFailed, "prune backups")))
    }

    fn prune_backups(&self, newest: &str) -> io::Result<()> {
        let names = self.files.list(paths::BACKUP_DIR)?;
        for name in expired_backups(&names, newest) {
            self.files
                .remove(&format!("{}/{name}", paths::BACKUP_DIR))?;
        }
        Ok(())
    }
}

fn stopped_by_others(job: &Job) -> Fault {
    Fault::new(
        Code::ServiceStopped,
        format!("{} is not running; not starting it", job.target()),
    )
}

fn service_state(stopped: &[Job], started: &Result<(), Fault>) -> ServiceState {
    match started {
        Ok(()) if stopped.is_empty() => ServiceState::Untouched,
        Ok(()) => ServiceState::Running,
        Err(_) => ServiceState::Unconfirmed,
    }
}

/// 備份檔的建立時間；不是本程式產生的名稱回傳 None（不會被刪除）。
fn backup_secs(name: &str) -> Option<u64> {
    let (secs, nonce) = name.strip_suffix(BACKUP_SUFFIX)?.split_once('-')?;
    let hex = nonce.len() == 16 && nonce.bytes().all(|b| b.is_ascii_hexdigit());
    hex.then(|| secs.parse().ok()).flatten()
}

/// 超過保留份數、應刪除的備份（最舊的）。剛寫入的 `newest` 一定保留，即使系統時鐘曾往回調。
fn expired_backups<'a>(names: &'a [String], newest: &str) -> Vec<&'a str> {
    let mut old: Vec<(u64, &str)> = names
        .iter()
        .filter(|n| *n != newest)
        .filter_map(|n| Some((backup_secs(n)?, n.as_str())))
        .collect();
    old.sort_unstable_by(|a, b| b.cmp(a));
    old.into_iter()
        .skip(KEEP_BACKUPS - 1)
        .map(|(_, n)| n)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::super::approved::ApprovedList;
    use super::super::testkit::{server, uid, FakeSystem, AGENT, CONFIG, OLD_CONFIG, SERVICE};
    use super::*;

    fn target() -> Server {
        server("192.0.2.10:21116")
    }

    fn installed() -> FakeSystem {
        FakeSystem::installed(&[target()])
    }

    fn switch(sys: &FakeSystem, id: &ServerId) -> Result<Switched, Failure> {
        Switcher {
            files: sys,
            launchd: sys,
            app: sys,
            pause: sys,
            stamp: sys,
            begin: &|| sys.begin(),
        }
        .run(uid(), id)
    }

    /// 拒絕時不可停止任何工作，也不可寫入任何檔案。
    fn assert_rejected(sys: &FakeSystem, code: Code) {
        let before = sys.snapshot();
        let failure = switch(sys, &target().id()).unwrap_err();
        assert_eq!(failure.fault.code, code, "{failure:?}");
        assert_eq!(failure.config, ConfigState::Original);
        assert_eq!(failure.services, ServiceState::Untouched);
        assert_eq!(sys.snapshot(), before);
        assert_eq!(sys.changes(), Vec::<String>::new());
    }

    #[test]
    fn rejects_when_not_installed() {
        let sys = installed();
        sys.delete(paths::APPROVED);
        assert_rejected(&sys, Code::NotInstalled);
    }

    #[test]
    fn rejects_ids_outside_the_list() {
        assert_rejected(&FakeSystem::installed(&[]), Code::NotApproved);
    }

    #[test]
    fn rejects_other_users() {
        let sys = installed();
        let list = ApprovedList::new(Uid::new(502).unwrap());
        approved::save(&sys, &list).unwrap();
        sys.clear_events();
        assert_rejected(&sys, Code::CallerMismatch);
    }

    #[test]
    fn rejects_tampered_list() {
        let sys = installed();
        sys.put(paths::APPROVED, b"{}");
        assert_rejected(&sys, Code::ListInvalid);
        // 檔案層拒絕（例如權限被放寬或變成 symlink）
        let sys = installed();
        sys.fail_always(&format!("read {}", paths::APPROVED));
        assert_rejected(&sys, Code::ListInvalid);
    }

    #[test]
    fn rejects_concurrent_runs() {
        let sys = installed();
        let _held = sys.lock(paths::LOCK).unwrap();
        assert_rejected(&sys, Code::Busy);
    }

    #[test]
    fn rejects_missing_or_unsafe_service_definitions() {
        for plist in [paths::SERVICE_PLIST, paths::AGENT_PLIST] {
            let sys = installed();
            sys.delete(plist);
            assert_rejected(&sys, Code::ServiceMissing);
            let sys = installed();
            sys.fail_always(&format!("read {plist}"));
            assert_rejected(&sys, Code::ServiceMissing);
        }
    }

    #[test]
    fn rejects_when_launchd_state_is_unknown() {
        for job in [AGENT, SERVICE] {
            let sys = installed();
            sys.fail_always(&format!("print {job}"));
            assert_rejected(&sys, Code::LaunchdQuery);
        }
    }

    #[test]
    fn rejects_unusable_config_or_backup_dir_before_stopping() {
        let sys = installed();
        sys.put(CONFIG, b"[options]\nkey = 'a'\nkey = 'b'\n");
        assert_rejected(&sys, Code::ConfigInvalid);
        let sys = installed();
        sys.fail_always(&format!("read {CONFIG}"));
        assert_rejected(&sys, Code::ConfigUnreadable);
        let sys = installed();
        sys.fail_always(&format!("list {}", paths::BACKUP_DIR));
        assert_rejected(&sys, Code::BackupFailed);
    }

    /// 可能被換掉的 RustDesk 不可由我們觸發重新啟動；原因要能分辨。
    #[test]
    fn rejects_rustdesk_that_is_not_official_or_cannot_be_checked() {
        for (trust, code) in [
            (AppTrust::Invalid, Code::AppSignatureInvalid),
            (AppTrust::NotOfficial, Code::AppNotOfficial),
        ] {
            let sys = installed();
            sys.set_app_trust(trust);
            assert_rejected(&sys, code);
        }
        let sys = installed();
        sys.fail_always("codesign");
        assert_rejected(&sys, Code::AppCheckFailed);
    }

    /// 簽章檢查緊接在停止工作之前，而且檢查的就是服務所在的 App。
    #[test]
    fn checks_the_signature_right_before_stopping() {
        let sys = installed();
        switch(&sys, &target().id()).unwrap();
        let events: Vec<String> = (0..sys.event_count())
            .filter_map(|n| sys.event(n))
            .collect();
        let check = events
            .iter()
            .position(|e| e == "codesign /Applications/RustDesk.app")
            .unwrap();
        assert_eq!(events[check + 1], "begin");
        assert_eq!(events[check + 2], format!("print {AGENT}"));
        assert_eq!(events[check + 3], format!("bootout {AGENT}"));
    }

    #[test]
    fn switches_in_the_verified_order() {
        let sys = installed();
        let done = switch(&sys, &target().id()).unwrap();
        assert_eq!(done.warning, None);
        let backup = sys.backups().pop().unwrap();
        assert_eq!(
            sys.changes(),
            [
                format!("bootout {AGENT}"),
                format!("bootout {SERVICE}"),
                format!("write {}/{backup} 600", paths::BACKUP_DIR),
                format!("write {CONFIG} 600"),
                format!("bootstrap {SERVICE}"),
                format!("bootstrap {AGENT}"),
            ]
        );
        assert!(config::matches(sys.get(CONFIG).as_deref(), &target()).unwrap());
        let saved = sys.get(&format!("{}/{backup}", paths::BACKUP_DIR));
        assert_eq!(saved.as_deref(), Some(OLD_CONFIG));
    }

    #[test]
    fn switches_to_the_official_default() {
        let sys = installed();
        let default = Server::official_default();
        switch(&sys, &default.id()).unwrap();
        assert!(config::matches(sys.get(CONFIG).as_deref(), &default).unwrap());
    }

    /// RustDesk 結束時會回寫設定：要以停止之後的內容為準，否則會蓋掉它剛存的東西。
    #[test]
    fn uses_the_config_written_while_stopping() {
        let sys = installed();
        sys.on_bootout(b"serial = 7\n\n[options]\naccess-mode = 'full'\n");
        switch(&sys, &target().id()).unwrap();
        let now = String::from_utf8(sys.get(CONFIG).unwrap()).unwrap();
        assert!(now.starts_with("serial = 7\n"), "{now}");
    }

    /// 管理員停止的服務：不切換，也不替他啟動。
    #[test]
    fn does_not_start_a_service_that_was_stopped() {
        let sys = installed();
        sys.unload(SERVICE);
        assert_rejected(&sys, Code::ServiceStopped);
        assert!(!sys.is_running(SERVICE));
        sys.unload(AGENT);
        assert_rejected(&sys, Code::ServiceStopped);
    }

    /// 只有代理程式沒有在執行：照常切換，但不啟動它；定義檔也不需要存在。
    #[test]
    fn does_not_start_an_agent_that_was_not_running() {
        let sys = installed();
        sys.unload(AGENT);
        sys.delete(paths::AGENT_PLIST);
        switch(&sys, &target().id()).unwrap();
        assert!(sys.is_running(SERVICE));
        assert!(!sys.is_running(AGENT));
        assert!(!sys.changes().contains(&format!("bootstrap {AGENT}")));
    }

    /// 檢查通過之後、停止之前才被管理員停止：仍不可由我們啟動。
    #[test]
    fn does_not_start_a_job_stopped_during_the_checks() {
        for (job, services) in [
            (AGENT, ServiceState::Untouched),
            (SERVICE, ServiceState::Running),
        ] {
            let sys = installed();
            sys.unload_at_begin(job);
            let f = switch(&sys, &target().id()).unwrap_err();
            assert_eq!(f.fault.code, Code::ServiceStopped);
            assert_eq!(f.services, services);
            assert!(!sys.is_running(job));
            let other = if job == AGENT { SERVICE } else { AGENT };
            assert!(sys.is_running(other));
            assert_eq!(sys.get(CONFIG).as_deref(), Some(OLD_CONFIG));
        }
    }

    #[test]
    fn creates_a_missing_config_and_removes_it_on_failure() {
        let sys = installed();
        sys.delete(CONFIG);
        switch(&sys, &target().id()).unwrap();
        assert!(sys.get(CONFIG).is_some());
        assert_eq!(sys.backups(), Vec::<String>::new());

        let sys = installed();
        sys.delete(CONFIG);
        sys.on_bootstrap_once(b"[options]\nrelay-server = 'other.example.com'\n");
        let f = switch(&sys, &target().id()).unwrap_err();
        assert_eq!(f.fault.code, Code::VerifyFailed);
        assert_eq!(f.config, ConfigState::Original);
        assert_eq!(sys.get(CONFIG), None);
        assert!(sys.all_loaded());
    }

    /// RustDesk 啟動後以舊設定覆寫：回報失敗並還原，而不是誤報成功。
    #[test]
    fn detects_overwrite_after_start() {
        let sys = installed();
        sys.on_bootstrap_once(b"[options]\ncustom-rendezvous-server = '198.51.100.9'\n");
        let f = switch(&sys, &target().id()).unwrap_err();
        assert_eq!(f.fault.code, Code::VerifyFailed);
        assert_eq!(f.config, ConfigState::Original);
        assert_eq!(f.services, ServiceState::Running);
        assert_eq!(sys.get(CONFIG).as_deref(), Some(OLD_CONFIG));
        assert!(sys.all_loaded());
    }

    #[test]
    fn a_job_that_will_not_stop_leaves_the_config_alone() {
        for job in [AGENT, SERVICE] {
            let sys = installed();
            sys.fail_always(&format!("bootout {job}"));
            let f = switch(&sys, &target().id()).unwrap_err();
            assert_eq!(f.fault.code, Code::StopFailed);
            assert_eq!(f.services, ServiceState::Running);
            assert!(sys.all_loaded());
            assert_eq!(sys.get(CONFIG).as_deref(), Some(OLD_CONFIG));
            assert_eq!(sys.backups(), Vec::<String>::new());
        }
    }

    /// 停止逾時後工作才消失：不可把「正在移除」誤認為執行中。
    #[test]
    fn a_job_that_disappears_late_is_started_again() {
        let sys = installed();
        sys.slow_bootout(STOP_CHECKS + 2);
        let f = switch(&sys, &target().id()).unwrap_err();
        assert_eq!(f.fault.code, Code::StopFailed);
        assert_eq!(f.services, ServiceState::Running);
        assert!(sys.all_loaded());
    }

    #[test]
    fn reports_when_a_job_cannot_be_started() {
        let sys = installed();
        sys.fail_always(&format!("bootstrap {AGENT}"));
        let f = switch(&sys, &target().id()).unwrap_err();
        assert_eq!(f.fault.code, Code::StartFailed);
        assert_eq!(f.config, ConfigState::Original);
        assert_eq!(f.services, ServiceState::Unconfirmed);
        assert!(sys.is_running(SERVICE)); // 另一個工作不受影響
        assert_eq!(sys.get(CONFIG).as_deref(), Some(OLD_CONFIG));
    }

    /// 寫入回報失敗、但檔案其實已被取代（例如資料夾同步失敗）：仍要還原。
    #[test]
    fn restores_when_a_failed_write_took_effect() {
        let sys = installed();
        sys.fail_after_effect(&format!("write {CONFIG}"));
        let f = switch(&sys, &target().id()).unwrap_err();
        assert_eq!(f.fault.code, Code::WriteFailed);
        assert_eq!(f.config, ConfigState::Original);
        assert_eq!(sys.get(CONFIG).as_deref(), Some(OLD_CONFIG));
        assert!(sys.all_loaded());
    }

    #[test]
    fn says_so_when_restoring_fails() {
        let sys = installed();
        sys.on_bootstrap_once(b"[options]\ncustom-rendezvous-server = '198.51.100.9'\n");
        sys.fail_from(&format!("write {CONFIG}"), 1);
        let f = switch(&sys, &target().id()).unwrap_err();
        assert_eq!(f.config, ConfigState::Unknown);
        assert_eq!(f.services, ServiceState::Running);
        assert!(sys.all_loaded());
    }

    /// 窮舉：讓流程中的每一個操作輪流失敗一次。不論失敗在哪裡，原本在執行的工作最後都要在
    /// 執行中、原本沒有執行的維持原狀，而且設定檔不是新的（成功）就是原本的（失敗）。
    #[test]
    fn any_single_failure_leaves_services_running_and_config_consistent() {
        for agent in [true, false] {
            check_every_single_failure(&|| {
                let sys = installed();
                if !agent {
                    sys.unload(AGENT);
                }
                sys
            });
        }
    }

    fn check_every_single_failure(setup: &dyn Fn() -> FakeSystem) {
        let clean = setup();
        let running = [AGENT, SERVICE].map(|j| clean.is_running(j));
        switch(&clean, &target().id()).unwrap();
        let total = clean.event_count();
        assert!(total > 15, "{total}");
        for n in 0..total {
            for after_effect in [false, true] {
                let sys = setup();
                sys.fail_nth(n, after_effect);
                let result = switch(&sys, &target().id());
                let context = format!("第 {n} 步 {:?}：{result:?}", sys.event(n));
                let now = [AGENT, SERVICE].map(|j| sys.is_running(j));
                assert_eq!(now, running, "{context}");
                match result {
                    Ok(_) => {
                        let now = sys.get(CONFIG);
                        assert!(config::matches(now.as_deref(), &target()).unwrap());
                    }
                    Err(f) => {
                        assert_eq!(f.config, ConfigState::Original, "{context}");
                        assert_ne!(f.services, ServiceState::Unconfirmed, "{context}");
                        assert_eq!(sys.get(CONFIG).as_deref(), Some(OLD_CONFIG), "{context}");
                    }
                }
            }
        }
    }

    #[test]
    fn keeps_the_newest_backups_only() {
        let name = |secs: u64| format!("{secs}-00000000000000aa{BACKUP_SUFFIX}");
        let mut names: Vec<String> = (100..100 + KEEP_BACKUPS as u64).map(name).collect();
        let foreign = [
            "notes.txt".to_string(),
            format!("1-xyz{BACKUP_SUFFIX}"),
            format!("x-00000000000000aa{BACKUP_SUFFIX}"),
        ];
        names.extend(foreign);
        // 時鐘往回調：剛寫入的檔名時間最舊，仍要保留
        let newest = name(5);
        names.push(newest.clone());
        assert_eq!(expired_backups(&names, &newest), [name(100)]);
        assert_eq!(expired_backups(&names[..3], &names[0]), Vec::<&str>::new());
    }

    #[test]
    fn failing_to_prune_is_only_a_warning() {
        let sys = installed();
        for i in 0..KEEP_BACKUPS {
            let path = format!("{}/{i}-00000000000000aa{BACKUP_SUFFIX}", paths::BACKUP_DIR);
            sys.put(&path, b"");
        }
        sys.fail_always("remove ");
        let done = switch(&sys, &target().id()).unwrap();
        assert_eq!(done.warning.unwrap().code, Code::BackupFailed);
    }
}
