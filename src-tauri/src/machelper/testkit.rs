//! 測試用的假系統：記憶體內的檔案與 launchd，記錄每個操作，並能讓指定的操作失敗。

use super::approved::{self, ApprovedList};
use super::paths;
use super::ports::{
    AppTrust, AppVerifier, Audit, Held, InstallFiles, Job, Launchd, Pause, RootFiles, Stamp,
    SudoersCheck, Trail,
};
use super::request::Uid;
use super::server::{Fields, Server};
use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

pub const AGENT: &str = "gui/501/com.carriez.RustDesk_server";
pub const SERVICE: &str = "system/com.carriez.RustDesk_service";
pub const CONFIG: &str = paths::ROOT_CONFIG;
pub const OLD_CONFIG: &[u8] =
    b"serial = 0\n\n[options]\ncustom-rendezvous-server = '198.51.100.2:21116'\nkey = 'abc'\n";

pub fn uid() -> Uid {
    Uid::new(501).unwrap()
}

/// 只設定 ID 伺服器的一組設定。
pub fn server(host: &str) -> Server {
    Server::try_from(Fields {
        server: host.into(),
        relay: String::new(),
        api: String::new(),
        key: String::new(),
    })
    .unwrap()
}

type Files = BTreeMap<String, (Vec<u8>, u32)>;

/// 符合 `prefix` 的操作：前 `skip` 次正常，之後的 `times` 次失敗。
struct Rule {
    prefix: String,
    skip: u32,
    times: u32,
    after_effect: bool,
}

/// 操作要失敗時，是否先讓它生效。
#[derive(PartialEq)]
enum Fate {
    Normal,
    FailAfterEffect,
}

fn injected() -> io::Error {
    io::Error::other("injected failure")
}

#[derive(Default)]
pub struct FakeSystem {
    files: RefCell<Files>,
    dirs: RefCell<BTreeSet<String>>,
    loaded: RefCell<BTreeSet<String>>,
    /// 已 bootout 但還要再被查詢幾次才會消失的工作。
    dying: RefCell<BTreeMap<String, u32>>,
    slow: Cell<u32>,
    locked: Rc<Cell<bool>>,
    /// 下一次等待時出現的檔案（另一個行程寫入的）。
    on_pause: RefCell<Option<(String, Vec<u8>)>>,
    /// 接下來幾次取鎖會回報忙碌。
    busy: Cell<u32>,
    events: RefCell<Vec<String>>,
    rules: RefCell<Vec<Rule>>,
    nth: Cell<Option<(usize, bool)>>,
    /// `begin` 時（檢查之後、停止之前）被管理員停止的工作。
    unload_at_begin: Cell<Option<&'static str>>,
    /// None 代表官方簽署。
    app: Cell<Option<AppTrust>>,
    on_bootout: RefCell<Option<Vec<u8>>>,
    on_bootstrap: RefCell<Option<Vec<u8>>>,
    pub audit: RefCell<Vec<(Trail, String)>>,
}

impl FakeSystem {
    /// 乾淨的 macOS：RustDesk 已裝成服務並執行中，小工具尚未安裝。
    pub fn macos() -> Self {
        let sys = Self::default();
        for d in [
            "/Library/PrivilegedHelperTools",
            "/Library/Application Support",
            "/private/etc/sudoers.d",
            "/private/var/root/Library/Preferences/com.carriez.RustDesk",
        ] {
            sys.dirs.borrow_mut().insert(d.into());
        }
        sys.put(CONFIG, OLD_CONFIG);
        sys.put(paths::SERVICE_PLIST, b"<plist/>");
        sys.put(paths::AGENT_PLIST, b"<plist/>");
        sys.loaded
            .borrow_mut()
            .extend([AGENT.to_string(), SERVICE.to_string()]);
        sys
    }

    /// 小工具已安裝，清單內除了官方預設還有 `servers`。
    pub fn installed(servers: &[Server]) -> Self {
        let sys = Self::macos();
        for d in [paths::DATA_DIR, paths::BACKUP_DIR] {
            sys.dirs.borrow_mut().insert(d.into());
        }
        let mut list = ApprovedList::new(uid());
        for s in servers {
            list.add(s.clone()).unwrap();
        }
        approved::save(&sys, &list).unwrap();
        sys.clear_events();
        sys
    }

    pub fn put(&self, path: &str, data: &[u8]) {
        self.files
            .borrow_mut()
            .insert(path.into(), (data.to_vec(), 0));
    }

    pub fn get(&self, path: &str) -> Option<Vec<u8>> {
        self.files.borrow().get(path).map(|(d, _)| d.clone())
    }

    pub fn mode(&self, path: &str) -> Option<u32> {
        self.files.borrow().get(path).map(|(_, m)| *m)
    }

    pub fn delete(&self, path: &str) {
        self.files.borrow_mut().remove(path);
    }

    pub fn has_dir(&self, path: &str) -> bool {
        self.dirs.borrow().contains(path)
    }

    pub fn snapshot(&self) -> Files {
        self.files.borrow().clone()
    }

    pub fn backups(&self) -> Vec<String> {
        self.names(paths::BACKUP_DIR)
    }

    fn names(&self, dir: &str) -> Vec<String> {
        self.files
            .borrow()
            .keys()
            .filter_map(|p| p.strip_prefix(dir)?.strip_prefix('/'))
            .filter(|n| !n.contains('/'))
            .map(String::from)
            .collect()
    }

    pub fn is_running(&self, job: &str) -> bool {
        self.loaded.borrow().contains(job) && !self.dying.borrow().contains_key(job)
    }

    pub fn all_loaded(&self) -> bool {
        self.is_running(AGENT) && self.is_running(SERVICE)
    }

    /// 管理員停止了某個工作。
    pub fn unload(&self, job: &str) {
        self.loaded.borrow_mut().remove(job);
    }

    pub fn put_on_pause(&self, path: &str, data: &[u8]) {
        *self.on_pause.borrow_mut() = Some((path.into(), data.to_vec()));
    }

    pub fn busy_for(&self, tries: u32) {
        self.busy.set(tries);
    }

    pub fn unload_at_begin(&self, job: &'static str) {
        self.unload_at_begin.set(Some(job));
    }

    /// 給 `Switcher::begin` 使用。
    pub fn begin(&self) {
        self.events.borrow_mut().push("begin".into());
        if let Some(job) = self.unload_at_begin.get() {
            self.unload(job);
        }
    }

    pub fn clear_events(&self) {
        self.events.borrow_mut().clear();
    }

    pub fn event_count(&self) -> usize {
        self.events.borrow().len()
    }

    pub fn event(&self, n: usize) -> Option<String> {
        self.events.borrow().get(n).cloned()
    }

    /// 會改變系統的操作（不含讀取與查詢）。
    pub fn changes(&self) -> Vec<String> {
        const CHANGES: [&str; 6] = ["write", "remove", "mkdir", "rmdir", "bootout", "bootstrap"];
        self.events
            .borrow()
            .iter()
            .filter(|e| {
                e.split_once(' ')
                    .is_some_and(|(op, _)| CHANGES.contains(&op))
            })
            .cloned()
            .collect()
    }

    fn rule(&self, prefix: &str, skip: u32, times: u32, after_effect: bool) {
        self.rules.borrow_mut().push(Rule {
            prefix: prefix.into(),
            skip,
            times,
            after_effect,
        });
    }

    pub fn fail_always(&self, prefix: &str) {
        self.rule(prefix, 0, u32::MAX, false);
    }

    /// 前 `skip` 次正常，之後一律失敗。
    pub fn fail_from(&self, prefix: &str, skip: u32) {
        self.rule(prefix, skip, u32::MAX, false);
    }

    /// 第一次會生效但回報失敗。
    pub fn fail_after_effect(&self, prefix: &str) {
        self.rule(prefix, 0, 1, true);
    }

    /// 第 `n` 個操作失敗一次。
    pub fn fail_nth(&self, n: usize, after_effect: bool) {
        self.nth.set(Some((n, after_effect)));
    }

    pub fn set_app_trust(&self, trust: AppTrust) {
        self.app.set(Some(trust));
    }

    /// bootout 之後，工作還要再被查詢 `checks` 次才會消失。
    pub fn slow_bootout(&self, checks: u32) {
        self.slow.set(checks);
    }

    /// 服務結束時寫入設定檔（模擬 RustDesk 的回寫）。
    pub fn on_bootout(&self, config: &[u8]) {
        *self.on_bootout.borrow_mut() = Some(config.to_vec());
    }

    /// 服務第一次啟動時覆寫設定檔。
    pub fn on_bootstrap_once(&self, config: &[u8]) {
        *self.on_bootstrap.borrow_mut() = Some(config.to_vec());
    }

    fn op(&self, event: String) -> io::Result<Fate> {
        let index = self.events.borrow().len();
        self.events.borrow_mut().push(event.clone());
        let fate = |after_effect| {
            if after_effect {
                Ok(Fate::FailAfterEffect)
            } else {
                Err(injected())
            }
        };
        if let Some((n, after_effect)) = self.nth.get() {
            if n == index {
                return fate(after_effect);
            }
        }
        for r in self.rules.borrow_mut().iter_mut() {
            if !event.starts_with(&r.prefix) || r.times == 0 {
                continue;
            }
            if r.skip > 0 {
                r.skip -= 1;
                continue;
            }
            r.times -= 1;
            return fate(r.after_effect);
        }
        Ok(Fate::Normal)
    }

    fn need_parent(&self, path: &str) -> io::Result<()> {
        let parent = path.rsplit_once('/').map_or("", |(p, _)| p);
        if self.has_dir(parent) {
            Ok(())
        } else {
            Err(io::ErrorKind::NotFound.into())
        }
    }
}

fn finish<T>(fate: Fate, value: T) -> io::Result<T> {
    if fate == Fate::FailAfterEffect {
        Err(injected())
    } else {
        Ok(value)
    }
}

struct FakeLock(Rc<Cell<bool>>);

impl Held for FakeLock {}

impl Drop for FakeLock {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

impl RootFiles for FakeSystem {
    fn read(&self, path: &str, max: u64) -> io::Result<Option<Vec<u8>>> {
        let fate = self.op(format!("read {path}"))?;
        let data = self.get(path);
        if data.as_ref().is_some_and(|d| d.len() as u64 > max) {
            return Err(io::ErrorKind::FileTooLarge.into());
        }
        finish(fate, data)
    }

    fn write(&self, path: &str, data: &[u8], mode: u32) -> io::Result<()> {
        self.write_checked(path, data, mode, &|_| Ok(()))
    }

    fn remove(&self, path: &str) -> io::Result<()> {
        let fate = self.op(format!("remove {path}"))?;
        self.delete(path);
        finish(fate, ())
    }

    fn list(&self, dir: &str) -> io::Result<Vec<String>> {
        let fate = self.op(format!("list {dir}"))?;
        if !self.has_dir(dir) {
            return Err(io::ErrorKind::NotFound.into());
        }
        finish(fate, self.names(dir))
    }

    fn lock(&self, path: &str) -> io::Result<Box<dyn Held>> {
        let fate = self.op(format!("lock {path}"))?;
        self.need_parent(path)?;
        if self.busy.get() > 0 {
            self.busy.set(self.busy.get() - 1);
            return Err(io::ErrorKind::WouldBlock.into());
        }
        if self.locked.replace(true) {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        let held: Box<dyn Held> = Box::new(FakeLock(self.locked.clone()));
        finish(fate, held)
    }
}

impl InstallFiles for FakeSystem {
    fn ensure_dir(&self, path: &str, mode: u32) -> io::Result<()> {
        let fate = self.op(format!("mkdir {path} {mode:o}"))?;
        self.need_parent(path)?;
        self.dirs.borrow_mut().insert(path.into());
        finish(fate, ())
    }

    fn remove_dir(&self, path: &str) -> io::Result<()> {
        let fate = self.op(format!("rmdir {path}"))?;
        let prefix = format!("{path}/");
        let used = self.files.borrow().keys().any(|p| p.starts_with(&prefix))
            || self.dirs.borrow().iter().any(|d| d.starts_with(&prefix));
        if used {
            return Err(io::ErrorKind::DirectoryNotEmpty.into());
        }
        self.dirs.borrow_mut().remove(path);
        finish(fate, ())
    }

    fn write_checked(
        &self,
        path: &str,
        data: &[u8],
        mode: u32,
        check: &dyn Fn(&Path) -> io::Result<()>,
    ) -> io::Result<()> {
        let fate = self.op(format!("write {path} {mode:o}"))?;
        self.need_parent(path)?;
        check(Path::new(&format!("{path}.tmp")))?;
        self.files
            .borrow_mut()
            .insert(path.into(), (data.to_vec(), mode));
        finish(fate, ())
    }
}

impl Launchd for FakeSystem {
    fn is_loaded(&self, job: &Job) -> io::Result<bool> {
        let target = job.target();
        let fate = self.op(format!("print {target}"))?;
        let mut dying = self.dying.borrow_mut();
        if let Some(left) = dying.get_mut(&target) {
            if *left == 0 {
                dying.remove(&target);
                self.loaded.borrow_mut().remove(&target);
            } else {
                *left -= 1;
            }
        }
        finish(fate, self.loaded.borrow().contains(&target))
    }

    fn bootout(&self, job: &Job) -> io::Result<()> {
        let target = job.target();
        let fate = self.op(format!("bootout {target}"))?;
        if self.slow.get() > 0 {
            self.dying.borrow_mut().insert(target, self.slow.get());
        } else {
            self.loaded.borrow_mut().remove(&target);
            if target == SERVICE {
                if let Some(config) = self.on_bootout.borrow_mut().take() {
                    self.put(CONFIG, &config);
                }
            }
        }
        finish(fate, ())
    }

    fn bootstrap(&self, job: &Job) -> io::Result<()> {
        let target = job.target();
        let fate = self.op(format!("bootstrap {target}"))?;
        if self.loaded.borrow().contains(&target) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        self.loaded.borrow_mut().insert(target.clone());
        if target == SERVICE {
            if let Some(config) = self.on_bootstrap.borrow_mut().take() {
                self.put(CONFIG, &config);
            }
        }
        finish(fate, ())
    }
}

impl AppVerifier for FakeSystem {
    fn verify(&self, app: &str) -> io::Result<AppTrust> {
        let fate = self.op(format!("codesign {app}"))?;
        finish(fate, self.app.get().unwrap_or(AppTrust::Official))
    }
}

impl SudoersCheck for FakeSystem {
    fn check(&self, file: &Path) -> io::Result<()> {
        let fate = self.op(format!("visudo {}", file.display()))?;
        finish(fate, ())
    }
}

impl Pause for FakeSystem {
    fn pause(&self, _: Duration) {
        if let Some((path, data)) = self.on_pause.take() {
            self.put(&path, &data);
        }
    }
}

impl Stamp for FakeSystem {
    fn unix_secs(&self) -> u64 {
        1_700_000_000
    }

    fn utc_text(&self) -> String {
        "2026-01-02T03:04:05Z".into()
    }

    fn nonce(&self) -> io::Result<u64> {
        let fate = self.op("nonce".into())?;
        finish(fate, 0xabcd)
    }
}

impl Audit for FakeSystem {
    fn record(&self, trail: Trail, line: &str) {
        self.audit.borrow_mut().push((trail, line.into()));
    }
}
