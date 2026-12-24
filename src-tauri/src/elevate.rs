//! 提升權限執行 `rustdesk --option` 的指令組裝與結果解析。
//!
//! 這裡不判斷作業系統、不啟動行程，方便測試；實際呼叫 pkexec 在 platform.rs。
//! 除了 `describe_failure` 會登記日誌遮蔽與還原的操作紀錄，其餘都是純函式。
//! （macOS 暫不支援提權切換，見 `platform::ensure_service_switch_supported`。）
//!
//! 安全重點：值會被放進 shell 腳本，由系統以 root 身分執行。
//! 所以要正確跳脫，並且拒絕控制字元與不合法的 option 名稱，不信任任何輸入。
//!
//! 四個選項視為一個整體：腳本先記下原值，寫入後逐項讀回比對，任何一步失敗就在同一次授權內
//! 還原（否則還原時還要使用者再輸入一次密碼）。
//!
//! root 完全不接觸使用者可控的路徑：
//! - 腳本固定 `HOME`（root 的家目錄）、清除 `XDG_*`，並 `cd /`，root 的 rustdesk 只會讀寫
//!   root 自己的設定（pkexec 本身也會清空環境並把 HOME 設成目標使用者的家目錄，這裡再明確固定一次）。
//! - 除了上述的空鎖檔，腳本中沒有任何寫入、複製、chown 或刪除檔案的指令；唯一讀取的是 `dumps`
//!   （root 擁有的服務設定），以 base64 印到 stdout。
//! - 多個使用者可能同時切換：腳本在讀取任何設定之前先鎖住 root 的家目錄（唯讀開啟，不建立檔案）。
//!   一般使用者開得了它的系統改鎖 `/run` 下只有 root 能存取的空檔案，這是腳本唯一會建立的檔案。
//! - 使用者設定檔的備份由本程式在提權前以一般權限完成；服務設定的備份由本程式以一般權限
//!   寫入（見 profiles.rs）。

use crate::i18n::{tr, trf};
use crate::logging;
use crate::platform;
use crate::switch;
use std::time::Duration;

/// 腳本輸出中的標記（各自獨立一行）。
/// 還原已執行：後面接 `ok`（完全還原）或 `fail`（可能新舊混合）。沒有出現代表變更前就中止。
const ROLLBACK: &str = "__RDSWITCH_ROLLBACK__";
/// 讀回的值不符：後面接選項的編號，下一行是讀回的值。
const MISMATCH: &str = "__RDSWITCH_MISMATCH__";
/// RustDesk 回報設定已停用時，腳本印到 stderr 的一行。
const DISABLED_NOTE: &str = "rdswitch: RustDesk settings are disabled";
/// RustDesk 沒有在時限內回應時，腳本印到 stderr 的一行。
const TIMEOUT_NOTE: &str = "rdswitch: RustDesk did not respond in time";
/// 其他人的切換一直沒做完時，腳本印到 stderr 的一行。
const BUSY_NOTE: &str = "rdswitch: another switch is in progress";
/// 找不到一般使用者開不了的鎖檔時，腳本印到 stderr 的一行；後面接路徑。
const LOCK_UNUSABLE: &str = "rdswitch: unsafe lock file: ";
/// RustDesk 服務沒有執行時，腳本印到 stderr 的一行。
const STOPPED_NOTE: &str = "rdswitch: the RustDesk service is not running";
/// 逾時送出 TERM 之後，再等幾秒仍不結束就強制結束。
const KILL_AFTER_SECS: u64 = 5;

/// 以單引號包住字串給 POSIX shell；字串內的單引號寫成 `'\''`。
pub fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

/// option 名稱只允許小寫英文字母與連字號（例如 `custom-rendezvous-server`）。
fn valid_key(k: &str) -> bool {
    !k.is_empty() && k.chars().all(|c| c.is_ascii_lowercase() || c == '-')
}

/// 換行、NUL 等控制字元會讓腳本被截斷或夾帶指令，一律拒絕。
fn clean(s: &str) -> bool {
    !s.chars().any(|c| c.is_control())
}

/// 正規化的絕對路徑：以 `/` 開頭、不是根目錄本身、不以 `/` 結尾、
/// 沒有空的區段（`//`）、沒有 `.`/`..`，且不含控制字元。
pub fn valid_abs_path(p: &str) -> bool {
    let Some(rest) = p.strip_prefix('/') else {
        return false;
    };
    clean(p)
        && !rest.is_empty()
        && rest
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// 要以管理員身分執行的工作。
pub struct Plan<'a> {
    /// 要執行的 rustdesk（已通過 trust 檢查的絕對路徑）。
    pub exe: &'a str,
    /// 查詢 RustDesk 服務狀態的指令與參數（第一項是絕對路徑），正在執行時恰好輸出 `active`。
    pub service_query: &'a [&'a str],
    pub changes: &'a [(&'a str, &'a str)],
    /// 設定之前由 root 讀出並印到 stdout 的檔案（以 `parse_dump` 取回）；不存在就略過，
    /// 是 symlink 就中止。只應是 root 擁有的路徑（服務設定）。
    pub dumps: &'a [&'a str],
    /// root 的家目錄（Linux 為 `/root`）。腳本把 HOME 固定成它，root 的 rustdesk
    /// 因此只會使用 root 自己的設定檔，不會寫到使用者的家目錄。
    pub root_home: &'a str,
    /// 每次執行 rustdesk 的時限。腳本以 root 執行，本程式無法從外部結束它，所以要由腳本自己限制。
    pub option_limit: Duration,
    /// 等其他使用者的切換做完的時限。
    pub lock_wait: Duration,
    /// root 的家目錄可被其他人讀取時改用的鎖檔；所在的資料夾只有 root 可寫。
    pub lock_file: &'a str,
}

/// 安全的 PATH：腳本內的 base64 等指令不受呼叫者環境影響。
pub const SAFE_PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";

/// 會改變設定檔位置的環境變數；pkexec 已清空環境，這裡再明確清除一次。
const UNSET_VARS: &str =
    "XDG_CONFIG_HOME XDG_DATA_HOME XDG_CACHE_HOME XDG_STATE_HOME XDG_RUNTIME_DIR";

/// 腳本開頭：失敗即中止、固定 PATH 與 HOME、清除 XDG_*、切到 `/`，並定義讀取用的輔助函式。
///
/// `rds_dump <編號> <路徑>`：路徑是 symlink 就中止；是一般檔案就以 base64 印出（唯讀）。
fn prelude(root_home: &str) -> String {
    format!(
        "set -e; PATH={SAFE_PATH}; export PATH; HOME={}; export HOME; unset {UNSET_VARS}; cd /; {}",
        sh_quote(root_home),
        r#"rds_dump() { if [ -L "$2" ]; then echo "rdswitch: refusing symlink: $2" >&2; exit 1; fi; if [ -f "$2" ]; then echo "__RDSWITCH_DUMP_BEGIN_$1__"; base64 < "$2"; echo "__RDSWITCH_DUMP_END_$1__"; fi; }"#
    )
}

/// 上鎖直到腳本結束，與其他使用者的提權切換、直接以 root 執行的本程式（`filelock::open_shared`，
/// 規則必須相同）互斥。鎖的是 root 的家目錄；別人能讀取它時（能讀取就能佔住鎖）改用 `lock_file`，
/// 以 0600 建立，仍然不安全就中止。
/// 逐秒重試而不用 `-w`：BusyBox 的 flock 沒有它。沒有 `flock` 指令（util-linux）的系統無法上鎖，照常執行。
///
/// `rds_private <路徑>`：不是 symlink、屬於執行者（root），而且群組與其他人都不能讀取。
fn exclusive(wait: Duration, lock_file: &str) -> String {
    format!(
        r#"rds_private() {{ [ ! -L "$1" ] || return 1; set -- $(ls -ldn "$1"); case "$1 $3" in ????-??-*" $(id -u)") return 0;; esac; return 1; }}; if f=$(command -v flock); then if rds_private "$HOME"; then exec 9<"$HOME"; else l={file}; if (umask 077; : 9<>"$l") && rds_private "$l"; then exec 9<>"$l"; else printf '%s\n' {unusable}"$l" >&2; exit 1; fi; fi; n=0; until "$f" -n 9; do n=$((n+1)); if [ "$n" -gt {wait} ]; then echo {busy} >&2; exit 1; fi; sleep 1; done; fi"#,
        file = sh_quote(lock_file),
        unusable = sh_quote(LOCK_UNUSABLE),
        wait = wait.as_secs(),
        busy = sh_quote(BUSY_NOTE),
    )
}

/// 組出要以管理員身分執行的 shell 腳本：等其他人的切換做完、確認服務正在執行、印出要備份的檔案、記下每個選項的原值、依序設定，
/// 最後逐項讀回比對。原值讀不到就中止（未做變更）；開始變更之後任何一步失敗，
/// 由 EXIT trap 還原所有選項並讀回確認（讀不到也算還原失敗）；還原期間忽略中斷訊號。
///
/// `rds_limit <指令…>`：在時限內執行指令。使用 coreutils 的 `timeout`（逾時的結束碼是 124，
/// 或強制結束時的 137），沒有這個指令的系統則不限時。不把鎖（fd 9）傳給它執行的程式：
/// rustdesk 若留下背景行程，鎖會一直不釋放。
///
/// `rds_run <參數…>`：在時限內執行 rustdesk；逾時視為失敗，與其他失敗一樣會還原。
///
/// `rds_ready`：確認 RustDesk 服務正在執行。服務停止時 `--option` 會改讀寫 root 自己的設定檔而且
/// 不會失敗（見 `platform::service`），使用者輸入密碼的這段時間服務也可能停止，因此在讀取原值之前
/// 確認一次，之後每次寫入（`rds_set`，包含還原）之前再確認一次。
///
/// `rds_get <名稱>`：讀取一個選項；原始輸出必須恰為一行，且不是「設定已停用」的訊息
/// （規則同 `switch::parse_reading`），否則視為讀不到。`$(...)` 會去掉所有行尾，分不出「空值」「零輸出」與「雜訊加空值」，
/// 因此在輸出後面補一個 `x` 保留行尾，再自行檢查。
pub fn build_script(plan: &Plan) -> Result<String, String> {
    let bad = || tr("err.elevate_bad_input");
    if !valid_abs_path(plan.exe)
        || !valid_abs_path(plan.root_home)
        || !valid_abs_path(plan.lock_file)
        || plan.changes.is_empty()
    {
        return Err(bad());
    }
    if !plan
        .service_query
        .first()
        .is_some_and(|p| valid_abs_path(p))
        || !plan.service_query.iter().all(|a| clean(a))
    {
        return Err(bad());
    }
    let service_query: Vec<String> = plan.service_query.iter().map(|a| sh_quote(a)).collect();
    let exe = sh_quote(plan.exe);
    let mut parts = vec![
        prelude(plan.root_home),
        exclusive(plan.lock_wait, plan.lock_file),
    ];
    parts.push(format!(
        r#"rds_limit() {{ if t=$(command -v timeout); then "$t" -k {KILL_AFTER_SECS} {limit} "$@" 9<&-; else "$@" 9<&-; fi; }}"#,
        limit = plan.option_limit.as_secs().max(1), // 0 代表不限時
    ));
    parts.push(format!(
        r#"rds_ready() {{ a=$(rds_limit {query}) || :; if [ "$a" != active ]; then echo {note} >&2; return 1; fi; }}"#,
        query = service_query.join(" "),
        note = sh_quote(STOPPED_NOTE),
    ));
    parts.push("rds_ready".into());
    for (i, src) in plan.dumps.iter().enumerate() {
        if !valid_abs_path(src) {
            return Err(bad());
        }
        parts.push(format!("rds_dump {i} {}", sh_quote(src)));
    }
    parts.push(format!(
        r#"rds_run() {{ rds_limit {exe} "$@" || {{ c=$?; case $c in 124|137) echo {note} >&2;; esac; return $c; }}; }}"#,
        note = sh_quote(TIMEOUT_NOTE),
    ));
    parts.push(r#"rds_set() { rds_ready && rds_run --option "$1" "$2"; }"#.into());
    parts.push(format!(
        r#"nl=$(printf '\nx'); nl=${{nl%x}}; rds_get() {{ v=$(rds_run --option "$1" && printf x) || exit 1; case "$v" in *"${{nl}}x") v=${{v%"${{nl}}x"}};; *) v=$nl;; esac; case "$v" in *"$nl"*) echo "rdswitch: unexpected output for $1" >&2; exit 1;; esac; if [ "$v" = {disabled} ]; then echo {note} >&2; exit 1; fi; printf '%s\n' "$v"; }}"#,
        disabled = sh_quote(switch::SETTINGS_DISABLED),
        note = sh_quote(DISABLED_NOTE),
    ));
    let (mut snapshot, mut set, mut check) = (Vec::new(), Vec::new(), Vec::new());
    let (mut undo, mut undo_check) = (Vec::new(), Vec::new());
    for (i, (key, value)) in plan.changes.iter().enumerate() {
        if !valid_key(key) || !clean(value) {
            return Err(bad());
        }
        let (key, value) = (sh_quote(key), sh_quote(value));
        snapshot.push(format!("o{i}=$(rds_get {key})"));
        set.push(format!("rds_set {key} {value}"));
        check.push(format!(
            r#"r{i}=$(rds_get {key}); if [ "$r{i}" != {value} ]; then printf '%s\n' '{MISMATCH}{i}' "$r{i}"; exit 1; fi"#
        ));
        undo.push(format!(r#"rds_set {key} "$o{i}" || rb=fail"#));
        undo_check.push(format!(
            r#"if n=$(rds_get {key}) && [ "$n" = "$o{i}" ]; then :; else rb=fail; echo "rdswitch: could not restore" {key} >&2; fi"#
        ));
    }
    parts.extend(snapshot);
    parts.push(format!(
        r#"rds_rollback() {{ rc=$?; trap '' HUP INT TERM PIPE; trap - EXIT; set +e; rb=ok; {}; {}; echo "{ROLLBACK}$rb"; [ "$rc" -ne 0 ] || rc=1; exit "$rc"; }}"#,
        undo.join("; "),
        undo_check.join("; ")
    ));
    parts.push("trap rds_rollback EXIT; trap 'exit 1' HUP INT TERM PIPE".into());
    parts.extend(set);
    parts.extend(check);
    parts.push("trap - EXIT".into());
    Ok(parts.join("; "))
}

/// 與 `Plan::dumps` 一一對應的檔案內容；None 代表檔案不存在。
pub type Dumps = Vec<Option<Vec<u8>>>;

/// 解析成功的腳本輸出。任一個印出的檔案損毀就回傳 Err。
pub fn parse_dumps(output: &str, count: usize) -> Result<Dumps, String> {
    (0..count).map(|i| parse_dump(output, i)).collect()
}

/// 腳本失敗後的還原結果；None 代表沒有執行還原（變更前就中止）。
fn parse_rollback(output: &str) -> Option<bool> {
    output
        .lines()
        .rev()
        .find_map(|l| l.strip_prefix(ROLLBACK))
        .map(|r| r == "ok")
}

/// 讀回不符的選項：（編號, 讀回的值）。
fn parse_mismatch(output: &str) -> Option<(usize, &str)> {
    let mut lines = output.lines();
    let index = lines.find_map(|l| l.strip_prefix(MISMATCH))?.parse().ok()?;
    Some((index, lines.next()?))
}

/// 提權行程失敗時的資訊。
pub struct Failure<'a> {
    pub code: Option<i32>,
    /// 供顯示的結束狀態。
    pub status: &'a str,
    pub stdout: &'a str,
    pub stderr: &'a str,
}

/// stderr 來自帶著欄位值的腳本與 RustDesk：只顯示在畫面上，不寫進日誌。
fn screen_only(stderr: &str) -> String {
    match stderr.trim() {
        "" => String::new(), // 空字串不可登記，否則日誌的每個位置都會被插入替代文字
        text => logging::hide_message(text.to_string(), "（錯誤輸出不記入日誌）".into()),
    }
}

/// 腳本回報不能使用的鎖檔路徑。
fn unusable_lock(stderr: &str) -> Option<&str> {
    stderr.lines().find_map(|l| l.strip_prefix(LOCK_UNUSABLE))
}

/// 組出給使用者的錯誤：取消、執行失敗或讀回不符，並說明設定是否已還原（還原另留操作紀錄）。
pub fn describe_failure(f: &Failure, changes: &[(&str, &str)]) -> String {
    let rollback = parse_rollback(f.stdout);
    if rollback.is_none() && is_cancelled(f.code) {
        return tr("err.elevate_cancelled");
    }
    let mismatch = parse_mismatch(f.stdout).and_then(|(i, now)| Some((changes.get(i)?, now)));
    let cause = match mismatch {
        Some(((key, expected), now)) => switch::mismatch(key, now, expected),
        None if f.stderr.lines().any(|l| l == DISABLED_NOTE) => tr("err.settings_disabled"),
        None if f.stderr.lines().any(|l| l == STOPPED_NOTE) => tr("err.service_stopped"),
        None if f.stderr.lines().any(|l| l == TIMEOUT_NOTE) => switch::timed_out(),
        None if f.stderr.lines().any(|l| l == BUSY_NOTE) => tr("err.operation_busy"),
        None if unusable_lock(f.stderr).is_some() => platform::operation_lock_error(
            unusable_lock(f.stderr).unwrap_or_default(),
            "not restricted to root",
        ),
        None => logging::hide_message(
            trf(
                "err.elevate_failed",
                &[("err", f.stderr.trim()), ("status", f.status)],
            ),
            format!("提升權限執行失敗（{}）", f.status),
        ),
    };
    match rollback {
        None => cause,
        Some(true) => switch::finish_rollback("service", &cause, Ok(())),
        Some(false) => switch::finish_rollback("service", &cause, Err(screen_only(f.stderr))),
    }
}

/// 取回 `rds_dump` 印出的第 `index` 個檔案內容。沒有印出（檔案不存在）回傳 Ok(None)；
/// 只有開頭沒有結尾、或 base64 無法解碼時回傳 Err（不可當成「沒有檔案」）。
/// base64 會自動換行（GNU 每 76 字元），解碼前去除所有空白字元（含 `\r`）。
pub fn parse_dump(output: &str, index: usize) -> Result<Option<Vec<u8>>, String> {
    use base64::Engine;
    let begin = format!("__RDSWITCH_DUMP_BEGIN_{index}__");
    let end = format!("__RDSWITCH_DUMP_END_{index}__");
    let Some((_, rest)) = output.split_once(&begin) else {
        return Ok(None);
    };
    let (body, _) = rest
        .split_once(&end)
        .ok_or_else(|| "truncated dump".to_string())?;
    let compact: String = body.chars().filter(|c| !c.is_ascii_whitespace()).collect();
    base64::engine::general_purpose::STANDARD
        .decode(compact)
        .map(Some)
        .map_err(|e| e.to_string())
}

/// 使用者是否在密碼視窗按了取消（pkexec：結束碼 126 = 未授權或對話框被關閉）。
pub fn is_cancelled(code: Option<i32>) -> bool {
    code == Some(126)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT_HOME: &str = "/root";
    const LIMIT: Duration = Duration::from_secs(15);
    const LOCK_WAIT: Duration = Duration::from_secs(2);
    const LOCK_FILE: &str = "/run/rdswitch.lock";
    const RUNNING: &[&str] = &["/bin/echo", "active"];

    /// 沒有備份的最簡單計畫。
    fn script(exe: &str, changes: &[(&str, &str)]) -> Result<String, String> {
        build_script(&Plan {
            exe,
            service_query: RUNNING,
            changes,
            dumps: &[],
            root_home: ROOT_HOME,
            option_limit: LIMIT,
            lock_wait: LOCK_WAIT,
            lock_file: LOCK_FILE,
        })
    }

    fn full_plan<'a>(dumps: &'a [&'a str], root_home: &'a str) -> Result<String, String> {
        build_script(&Plan {
            exe: "/usr/bin/rustdesk",
            service_query: RUNNING,
            changes: &[("relay-server", "x")],
            dumps,
            root_home,
            option_limit: LIMIT,
            lock_wait: LOCK_WAIT,
            lock_file: LOCK_FILE,
        })
    }

    #[test]
    fn sh_quote_wraps_and_escapes_single_quotes() {
        assert_eq!(sh_quote("abc"), "'abc'");
        assert_eq!(sh_quote(""), "''");
        assert_eq!(sh_quote("it's"), r"'it'\''s'");
    }

    /// 用真正的 /bin/sh 驗證：不論內容多惡意，都會原封不動地當成「一個參數」。
    #[cfg(unix)]
    #[test]
    fn sh_quote_survives_a_real_shell() {
        let nasty = [
            "plain",
            "a b  c",
            "'; echo INJECTED #",
            "$(echo INJECTED)",
            "`echo INJECTED`",
            "x\" ; echo INJECTED ; \"",
            r"back\slash\\",
            "semi;colon && pipe | amp &",
            "'''",
            "中文 空白",
        ];
        for s in nasty {
            let out = std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(format!("printf '%s' {}", sh_quote(s)))
                .output()
                .unwrap();
            assert_eq!(String::from_utf8_lossy(&out.stdout), s, "輸入：{s}");
        }
    }

    #[test]
    fn script_snapshots_sets_then_checks_every_option() {
        let exe = "/usr/share/rustdesk/rustdesk";
        let s = script(
            exe,
            &[
                ("custom-rendezvous-server", "203.0.113.5"),
                ("relay-server", ""),
            ],
        )
        .unwrap();
        assert!(s.starts_with("set -e; "));
        let at = |needle: &str| s.find(needle).unwrap_or_else(|| panic!("{needle}: {s}"));
        let order = [
            at("'/bin/echo' 'active'"),
            at("; rds_ready; "),
            at("o0=$(rds_get 'custom-rendezvous-server')"),
            at("o1=$(rds_get 'relay-server')"),
            at("trap rds_rollback EXIT"),
            at("; rds_set 'custom-rendezvous-server' '203.0.113.5'"),
            at("; rds_set 'relay-server' ''"),
            at("r0=$(rds_get 'custom-rendezvous-server')"),
            at("r1=$(rds_get 'relay-server')"),
        ];
        assert!(order.is_sorted(), "{order:?}");
        assert!(s.ends_with("; trap - EXIT"));
        assert!(script(exe, &[]).is_err());
    }

    /// HOME 與 PATH 在任何指令之前就被固定，XDG_* 被清除、工作目錄切到 `/`。
    #[test]
    fn script_pins_home_path_and_clears_xdg_before_anything_else() {
        let s = full_plan(&["/root/.config/rustdesk/RustDesk2.toml"], ROOT_HOME).unwrap();
        let head = format!(
            "set -e; PATH={SAFE_PATH}; export PATH; HOME='/root'; export HOME; unset {UNSET_VARS}; cd /; "
        );
        assert!(s.starts_with(&head), "{s}");
        for v in ["XDG_CONFIG_HOME", "XDG_DATA_HOME", "XDG_STATE_HOME"] {
            assert!(UNSET_VARS.split(' ').any(|x| x == v), "{v}");
        }
        // 固定之後才上鎖，上鎖之後才讀檔、執行 rustdesk
        let lock = s.find(r#"exec 9<"$HOME""#).unwrap();
        let dump = s.find("rds_dump 0 ").unwrap();
        let ready = s.find("; rds_ready; ").unwrap();
        let option = s.find("; rds_set 'relay-server' 'x'").unwrap();
        assert!(head.len() <= lock && lock < ready && ready < dump && dump < option);
    }

    /// root 不寫入、不改擁有者、不複製、不刪除任何檔案：腳本中沒有這類指令或輸出重導向。
    #[test]
    fn script_never_writes_or_chowns_any_path() {
        let s = full_plan(&["/root/.config/rustdesk/RustDesk2.toml"], ROOT_HOME).unwrap();
        for forbidden in [
            "chown", "chmod", "chgrp", "cp ", "mv ", "rm ", "ln ", "tee", "touch", "mkdir",
            "install ", "dd ", "truncate", "find ", "sed ", "rds_own",
        ] {
            assert!(!s.contains(forbidden), "不應出現 {forbidden:?}：{s}");
        }
        // 唯一的「>」是把錯誤訊息導向 stderr，以及開啟空的鎖檔；沒有任何寫入內容的重導向
        let rest = s.replace(">&2", "").replace(r#"9<>"$l""#, "");
        assert!(!rest.contains('>'), "{s}");
        // 計畫中沒有任何指向使用者家目錄的路徑
        assert!(!s.contains("/home/"), "{s}");
    }

    #[test]
    fn script_rejects_control_characters_and_bad_keys() {
        let exe = "/usr/bin/rustdesk";
        let ok = [("relay-server", "x")];
        assert!(script(exe, &ok).is_ok());
        // 換行 / NUL / 其他控制字元
        for bad in ["a\nb", "a\rb", "a\0b", "a\tb", "a\u{1b}b"] {
            assert!(script(exe, &[("relay-server", bad)]).is_err());
            assert!(script(&format!("/usr/bin/{bad}"), &ok).is_err());
        }
        // option 名稱：夾帶指令、大寫、空字串
        for key in ["relay-server; rm -rf /", "Relay", "", "a b", "k'x", "k$(x)"] {
            assert!(script(exe, &[(key, "v")]).is_err(), "{key}");
        }
        // 執行檔必須是正規化的絕對路徑
        for bad_exe in [
            "",
            "rustdesk",
            "./rustdesk",
            "/usr/../tmp/x",
            "/usr//bin/x",
            "/",
        ] {
            assert!(script(bad_exe, &ok).is_err(), "{bad_exe:?}");
        }
    }

    #[test]
    fn script_rejects_a_bad_service_query() {
        let with = |service_query: &[&str]| {
            build_script(&Plan {
                exe: "/usr/bin/rustdesk",
                service_query,
                changes: &[("relay-server", "x")],
                dumps: &[],
                root_home: ROOT_HOME,
                option_limit: LIMIT,
                lock_wait: LOCK_WAIT,
                lock_file: LOCK_FILE,
            })
        };
        assert!(with(RUNNING).is_ok());
        for bad in [&[][..], &["systemctl"], &["/usr/bin/../x"], &["/a", "b\nc"]] {
            assert!(with(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn script_rejects_bad_dump_paths_and_root_home() {
        assert!(full_plan(&["/a"], "/root").is_ok());
        for bad in [
            "",
            "rel/a",
            "/a\n; rm -rf /",
            "/a\0",
            "/a/../etc/shadow",
            "/a/./b",
            "/a//b",
            "/a/",
            "/",
        ] {
            assert!(full_plan(&[bad], "/root").is_err(), "dump {bad:?}");
            assert!(full_plan(&[], bad).is_err(), "home {bad:?}");
        }
    }

    #[test]
    fn valid_abs_path_cases() {
        assert!(valid_abs_path("/root"));
        assert!(valid_abs_path("/a b/it's.toml"));
        assert!(!valid_abs_path("/"));
        assert!(!valid_abs_path("root"));
        assert!(!valid_abs_path("/a/.."));
        assert!(!valid_abs_path("/a\u{7f}"));
    }

    #[test]
    fn dump_parsing() {
        use base64::Engine;
        let data = b"[options]\nkey = 'secret'\n\x00\xff";
        let enc = base64::engine::general_purpose::STANDARD.encode(data);
        // GNU base64 每 76 字元換行；也容忍 \r\n 或單獨的 \r
        let (a, b) = enc.split_at(10);
        let out =
            format!("noise\r__RDSWITCH_DUMP_BEGIN_0__\r{a}\r\n{b}\r__RDSWITCH_DUMP_END_0__\rnoise");
        assert_eq!(parse_dump(&out, 0).unwrap().unwrap(), data);
        assert_eq!(parse_dump(&out, 1).unwrap(), None); // 沒有印出 = 檔案不存在
        assert!(parse_dump("__RDSWITCH_DUMP_BEGIN_0__\nQUJD", 0).is_err()); // 被截斷
        assert!(parse_dump("__RDSWITCH_DUMP_BEGIN_0__\n@@@\n__RDSWITCH_DUMP_END_0__", 0).is_err());
        assert_eq!(parse_dumps(&out, 2).unwrap(), [Some(data.to_vec()), None]);
        assert!(parse_dumps("__RDSWITCH_DUMP_BEGIN_1__\nQUJD", 2).is_err());
    }

    /// 以真正的 /bin/sh 與假的 rustdesk 執行腳本的測試環境（不需要 root）。
    /// root 的家目錄以沙箱內的資料夾代替（`Plan::root_home` 由呼叫端注入）。
    #[cfg(unix)]
    struct ShellSandbox {
        dir: std::path::PathBuf,
        fake: String,
        /// 假的服務查詢：印出 `active`；寫入次數達到 `plan/stopped` 之後印出 `inactive`，
        /// 有 `plan/hang-service` 時沒有回應。
        fake_query: String,
        home: String,
        /// 假的 rustdesk 被執行過就會出現這個檔案（用來確認「中止時沒有做任何變更」）。
        ran: std::path::PathBuf,
        option_limit: Duration,
    }

    #[cfg(unix)]
    impl ShellSandbox {
        /// 假的 rustdesk：每個選項存成 `state/<名稱>`；寫入時另外印出它看到的 HOME、
        /// XDG_CONFIG_HOME、PATH 與工作目錄。`plan/` 內的檔案控制失敗情境：
        /// `fail-<第幾次寫入>` 讓那次寫入失敗、`ignore` 列出寫了也不生效的「名稱=值」、
        /// `noisy` 列出讀取時會先多印一行的選項名稱、`mute` 列出讀取時完全沒有輸出的選項名稱
        /// （寫入次數達到 `mute-after` 之後才生效）、`disabled` 內是寫入幾次之後設定被停用、`kill-<第幾次寫入>` 讓那次寫入時對腳本送出 TERM、
        /// `linger` 讓每次寫入都留下一個背景行程、`hang-<第幾次寫入>` 讓那次寫入沒有回應（`hang-0`：讀取沒有回應）。
        fn new(tag: &str) -> Self {
            use std::os::unix::fs::PermissionsExt;
            let dir = std::env::temp_dir().join(format!("rds-elev-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            // macOS 的暫存資料夾在 /var -> /private/var 之下，先解析成實際路徑
            let dir = std::fs::canonicalize(&dir).unwrap();
            let ran = dir.join("RAN");
            let home = dir.join("root's home"); // 含單引號與空白，同時驗證 HOME 的跳脫
            for d in [&home, &dir.join("state"), &dir.join("plan")] {
                std::fs::create_dir_all(d).unwrap();
            }
            std::fs::set_permissions(&home, std::fs::Permissions::from_mode(0o700)).unwrap();
            let fake = dir.join("fake rustdesk"); // 路徑含空白，同時驗證 exe 的跳脫
            let body = r#"#!/bin/sh
D=@DIR@
: > "$D/RAN"
if [ -e "$D/plan/disabled" ]; then
  n=0; if [ -e "$D/plan/count" ]; then n=$(wc -l < "$D/plan/count"); fi
  if [ "$n" -ge "$(cat "$D/plan/disabled")" ]; then echo "Settings are disabled!"; exit 0; fi
fi
if [ $# -eq 2 ]; then
  if [ -e "$D/plan/hang-0" ]; then sleep 60; fi
  if grep -qxF "$2" "$D/plan/noisy" 2>/dev/null; then echo noise; fi
  if grep -qxF "$2" "$D/plan/mute" 2>/dev/null; then
    n=0; if [ -e "$D/plan/count" ]; then n=$(wc -l < "$D/plan/count"); fi
    after=0; if [ -e "$D/plan/mute-after" ]; then after=$(cat "$D/plan/mute-after"); fi
    if [ "$n" -ge "$after" ]; then exit 0; fi
  fi
  cat "$D/state/$2" 2>/dev/null || echo
  exit 0
fi
echo "ARGS:$*"
echo "ENV:HOME=$HOME;XDG=${XDG_CONFIG_HOME-unset};PATH=$PATH;PWD=$(pwd)"
echo x >> "$D/plan/count"
n=$(wc -l < "$D/plan/count" | tr -d ' ')
if [ -e "$D/plan/kill-$n" ]; then kill -TERM "$(cat "$D/plan/pid")"; fi
if [ -e "$D/plan/hang-$n" ]; then sleep 60; fi
if [ -e "$D/plan/linger" ]; then sleep 5 </dev/null >/dev/null 2>&1 & fi
if [ -e "$D/plan/fail-$n" ]; then echo "write $n refused" >&2; exit 3; fi
if grep -qxF "$2=$3" "$D/plan/ignore" 2>/dev/null; then exit 0; fi
printf '%s\n' "$3" > "$D/state/$2"
"#;
            let body = body.replace("@DIR@", &sh_quote(&dir.to_string_lossy()));
            std::fs::write(&fake, body).unwrap();
            std::fs::set_permissions(&fake, std::fs::Permissions::from_mode(0o755)).unwrap();
            let fake_query = dir.join("fake systemctl");
            let body = r#"#!/bin/sh
D=@DIR@
[ "$*" = "is-active it's.service" ] || exit 4
if [ -e "$D/plan/hang-service" ]; then sleep 60; fi
n=0; if [ -e "$D/plan/count" ]; then n=$(wc -l < "$D/plan/count"); fi
if [ -e "$D/plan/stopped" ] && [ "$n" -ge "$(cat "$D/plan/stopped")" ]; then echo inactive; exit 3; fi
echo active
"#;
            let body = body.replace("@DIR@", &sh_quote(&dir.to_string_lossy()));
            std::fs::write(&fake_query, body).unwrap();
            std::fs::set_permissions(&fake_query, std::fs::Permissions::from_mode(0o755)).unwrap();
            let sb = Self {
                fake: fake.to_string_lossy().to_string(),
                fake_query: fake_query.to_string_lossy().to_string(),
                home: home.to_string_lossy().to_string(),
                dir,
                ran,
                option_limit: LIMIT,
            };
            for (k, v) in OLD {
                std::fs::write(sb.path(&format!("state/{k}")), format!("{v}\n")).unwrap();
            }
            sb
        }

        fn path(&self, name: &str) -> String {
            self.dir.join(name).to_string_lossy().to_string()
        }

        /// 設定失敗情境（見 `new`）。
        fn plan(&self, name: &str, content: &str) {
            std::fs::write(self.path(&format!("plan/{name}")), content).unwrap();
        }

        /// 目前四個選項的值。
        fn state(&self) -> Vec<String> {
            OLD.iter()
                .map(|(k, _)| {
                    let v = std::fs::read_to_string(self.path(&format!("state/{k}"))).unwrap();
                    v.trim_end_matches('\n').to_string()
                })
                .collect()
        }

        /// 以「呼叫者被竄改過」的環境執行，模擬攻擊者控制的 HOME / XDG / PATH。
        fn run(&self, changes: &[(&str, &str)], dumps: &[&str]) -> std::process::Output {
            let s = build_script(&Plan {
                exe: &self.fake,
                service_query: &[&self.fake_query, "is-active", "it's.service"],
                changes,
                dumps,
                root_home: &self.home,
                option_limit: self.option_limit,
                lock_wait: LOCK_WAIT,
                lock_file: &self.path("fallback.lock"),
            })
            .unwrap();
            let s = format!("echo $$ > {}; {s}", sh_quote(&self.path("plan/pid")));
            std::process::Command::new("/bin/sh")
                .arg("-c")
                .arg(&s)
                .env("HOME", self.path("attacker-home"))
                .env("XDG_CONFIG_HOME", self.path("attacker-xdg"))
                .env("PATH", self.path("attacker-bin"))
                .current_dir(&self.dir)
                .output()
                .unwrap()
        }

        /// 執行後預期失敗，回傳給使用者看的錯誤訊息。
        fn run_failing(&self) -> String {
            let out = self.run(&NEW, &[]);
            assert!(!out.status.success(), "{out:?}");
            describe_failure(
                &Failure {
                    code: out.status.code(),
                    status: &out.status.to_string(),
                    stdout: &String::from_utf8_lossy(&out.stdout),
                    stderr: &String::from_utf8_lossy(&out.stderr),
                },
                &NEW,
            )
        }
    }

    #[cfg(unix)]
    const OLD: [(&str, &str); 4] = [
        ("custom-rendezvous-server", "old.example.com:21116"),
        ("relay-server", "it's $(old) relay"),
        ("api-server", ""),
        ("key", "OLDKEY="),
    ];
    #[cfg(unix)]
    const NEW: [(&str, &str); 4] = [
        ("custom-rendezvous-server", "203.0.113.5"),
        ("relay-server", ""),
        ("api-server", "https://new.example.com"),
        ("key", "NEWKEY="),
    ];

    #[cfg(unix)]
    fn values(options: &[(&str, &str)]) -> Vec<String> {
        options.iter().map(|(_, v)| v.to_string()).collect()
    }

    #[cfg(unix)]
    impl Drop for ShellSandbox {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// 正常流程：服務設定被印出供本程式備份、不存在的檔案不會讓腳本失敗；
    /// rustdesk 看到的 HOME 是注入的 root 家目錄、XDG_CONFIG_HOME 被清除、PATH 被固定、
    /// 工作目錄是 `/`——不論呼叫者的環境被改成什麼。
    #[cfg(unix)]
    #[test]
    fn real_shell_pins_environment_and_dumps_service_config() {
        let sb = ShellSandbox::new("ok");
        let svc = sb.path("service.toml");
        std::fs::write(&svc, b"[options]\nk = 'v'\n\x00\xff").unwrap();
        let missing = sb.path("missing.toml");

        let out = sb.run(&NEW, &[&svc, &missing]);
        let text = String::from_utf8_lossy(&out.stdout).to_string();
        assert!(
            out.status.success(),
            "{text}{}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(
            parse_dump(&text, 0).unwrap().unwrap(),
            b"[options]\nk = 'v'\n\x00\xff"
        );
        assert_eq!(parse_dump(&text, 1).unwrap(), None);
        let want = format!("ENV:HOME={};XDG=unset;PATH={SAFE_PATH};PWD=/", sb.home);
        assert!(text.contains(&want), "{text}");
        assert!(!text.contains("attacker"), "{text}");
        assert!(sb.ran.exists());
        assert_eq!(sb.state(), values(&NEW));
        // root 沒有在任何地方建立檔案（只有假的 rustdesk 自己的檔案）
        let mut names: Vec<_> = std::fs::read_dir(&sb.dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            [
                "RAN",
                "fake rustdesk",
                "fake systemctl",
                "plan",
                "root's home",
                "service.toml",
                "state"
            ]
        );
        assert_eq!(std::fs::read_dir(&sb.home).unwrap().count(), 0);
    }

    /// 要印出的服務設定是 symlink：中止，不把連結目標的內容印給一般權限的程式。
    #[cfg(unix)]
    #[test]
    fn real_shell_symlinked_dump_source_aborts() {
        let sb = ShellSandbox::new("dumplink");
        std::fs::write(sb.path("secret"), "secret").unwrap();
        std::os::unix::fs::symlink(sb.dir.join("secret"), sb.dir.join("svc.toml")).unwrap();
        let out = sb.run(&NEW, &[&sb.path("svc.toml")]);
        assert!(!out.status.success());
        assert!(!String::from_utf8_lossy(&out.stdout).contains("c2VjcmV0")); // "secret" 的 base64
        assert!(!sb.ran.exists());
    }

    /// 惡意的值放進完整腳本後，確認不會執行夾帶的指令（含還原時的原值，見 `OLD`）。
    #[cfg(unix)]
    #[test]
    fn real_shell_never_executes_injected_commands() {
        let sb = ShellSandbox::new("inject");
        let evidence = sb.path("INJECTED");
        let nasty = format!("x'; touch '{evidence}'; echo '$(touch '{evidence}')");
        let out = sb.run(&[("custom-rendezvous-server", &nasty)], &[]);
        assert!(out.status.success(), "{out:?}");
        assert_eq!(sb.state()[0], nasty);
        // 惡意的值成為「原值」後，還原時同樣不可執行
        sb.plan("fail-3", "");
        assert!(!sb.run(&NEW, &[]).status.success());
        assert_eq!(sb.state()[0], nasty);
        assert!(
            !std::path::Path::new(&evidence).exists(),
            "夾帶的指令被執行了"
        );
    }

    /// 第 1 到 4 次寫入分別失敗：四個選項全部還原成原值（含空字串與特殊字元）。
    #[cfg(unix)]
    #[test]
    fn real_shell_restores_everything_when_a_write_fails() {
        for n in 1..=4 {
            let sb = ShellSandbox::new(&format!("fail{n}"));
            sb.plan(&format!("fail-{n}"), "");
            let msg = sb.run_failing();
            assert_eq!(sb.state(), values(&OLD), "第 {n} 次寫入失敗");
            assert!(msg.contains(&format!("write {n} refused")), "{msg}");
            assert!(msg.starts_with("切換失敗，已還原"), "{msg}");
        }
    }

    /// RustDesk 沒有回應：在時限內結束它。寫入時要還原，讀取原值時則不做任何變更。
    /// macOS 沒有 `timeout` 指令，也不支援提權切換。
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn real_shell_stops_a_hung_rustdesk_and_restores() {
        let started = std::time::Instant::now();
        let mut sb = ShellSandbox::new("hangset");
        sb.option_limit = Duration::from_secs(1);
        sb.plan("hang-2", "");
        assert_eq!(
            sb.run_failing(),
            switch::with_rollback(&switch::timed_out(), Ok(()))
        );
        assert_eq!(sb.state(), values(&OLD));

        let mut sb = ShellSandbox::new("hangget");
        sb.option_limit = Duration::from_secs(1);
        sb.plan("hang-0", "");
        assert_eq!(sb.run_failing(), switch::timed_out());
        assert_eq!(sb.state(), values(&OLD));
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// 其他人的切換還在進行：等到時限後放棄，不讀取也不變更任何設定；對方做完就能繼續。
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn real_shell_waits_for_another_switch_and_gives_up_at_the_limit() {
        let sb = ShellSandbox::new("busy");
        let other = std::fs::File::open(&sb.home).unwrap();
        other.lock().unwrap();
        assert_eq!(sb.run_failing(), tr("err.operation_busy"));
        assert!(!sb.ran.exists());
        assert_eq!(sb.state(), values(&OLD));

        std::thread::scope(|s| {
            let switching = s.spawn(|| sb.run(&NEW, &[]).status.success());
            std::thread::sleep(Duration::from_millis(500));
            other.unlock().unwrap();
            assert!(switching.join().unwrap());
        });
        assert_eq!(sb.state(), values(&NEW));
        other.try_lock().expect("腳本結束後必須釋放");
    }

    /// 其他人能讀取 root 的家目錄時改用鎖檔，與直接以 root 執行的本程式鎖同一個對象；
    /// 鎖檔也不安全就中止並指出路徑，不做任何變更。
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn real_shell_avoids_locks_that_other_users_can_hold() {
        use crate::platform::filelock;
        use std::os::unix::fs::PermissionsExt;
        let sb = ShellSandbox::new("lockfile");
        let mode = |p: &str, m| {
            std::fs::set_permissions(p, std::fs::Permissions::from_mode(m)).unwrap();
        };
        let file = sb.path("fallback.lock");
        mode(&sb.home, 0o755);
        let other = std::fs::File::open(&sb.home).unwrap();
        other.lock().unwrap(); // 一般使用者佔住家目錄也不影響
        assert!(sb.run(&NEW, &[]).status.success());
        let made = std::fs::metadata(&file).unwrap();
        assert_eq!((made.permissions().mode() & 0o777, made.len()), (0o600, 0));

        for home_mode in [0o700, 0o755] {
            mode(&sb.home, home_mode);
            other.unlock().unwrap();
            let lock = filelock::open_shared(sb.home.as_ref(), file.as_ref()).unwrap();
            let _held = filelock::hold(lock, Duration::ZERO).unwrap();
            assert_eq!(sb.run_failing(), tr("err.operation_busy"), "{home_mode:o}");
        }

        std::fs::remove_file(&sb.ran).unwrap();
        mode(&file, 0o644);
        let msg = sb.run_failing();
        assert!(msg.contains(&file), "{msg}");
        assert_eq!(
            msg,
            platform::operation_lock_error(&file, "not restricted to root")
        );
        assert!(!sb.ran.exists());
    }

    /// RustDesk 留下背景行程時，鎖仍要在腳本結束後釋放。
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn real_shell_does_not_leak_the_lock_to_rustdesk() {
        let sb = ShellSandbox::new("leak");
        sb.plan("linger", "");
        assert!(sb.run(&NEW, &[]).status.success());
        let home = std::fs::File::open(&sb.home).unwrap();
        home.try_lock().expect("背景行程不可持有鎖");
    }

    /// 輸入密碼期間服務停止：完全不執行 rustdesk，也不可聲稱已還原，並說明要啟動服務。
    #[cfg(unix)]
    #[test]
    fn real_shell_does_nothing_when_the_service_is_stopped() {
        let sb = ShellSandbox::new("stopped");
        sb.plan("stopped", "0");
        assert_eq!(sb.run_failing(), tr("err.service_stopped"));
        assert!(!sb.ran.exists());
        assert_eq!(sb.state(), values(&OLD));
    }

    /// 寫入途中服務停止：不再寫入（寫了會進到 root 自己的設定檔），還原也無法完成，要如實說明。
    #[cfg(unix)]
    #[test]
    fn real_shell_stops_writing_when_the_service_stops_midway() {
        let sb = ShellSandbox::new("stopped-later");
        sb.plan("stopped", "2");
        let msg = sb.run_failing();
        assert!(msg.starts_with("切換失敗，而且無法完全還原"), "{msg}");
        assert!(msg.contains(&tr("err.service_stopped")), "{msg}");
        let writes = std::fs::read_to_string(sb.path("plan/count")).unwrap();
        assert_eq!(writes.lines().count(), 2);
    }

    /// 查詢服務沒有回應時不會卡住，視為沒有執行。macOS 沒有 `timeout` 指令，也不支援提權切換。
    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn real_shell_does_not_wait_forever_for_the_service_query() {
        let started = std::time::Instant::now();
        let mut sb = ShellSandbox::new("hangservice");
        sb.option_limit = Duration::from_secs(1);
        sb.plan("hang-service", "");
        assert_eq!(sb.run_failing(), tr("err.service_stopped"));
        assert!(!sb.ran.exists());
        assert!(started.elapsed() < Duration::from_secs(30));
    }

    /// 任何一個選項寫了卻沒生效都要發現，並還原。
    #[cfg(unix)]
    #[test]
    fn real_shell_detects_a_mismatch_in_any_option_and_restores() {
        for (i, (k, v)) in NEW.iter().enumerate() {
            let sb = ShellSandbox::new(&format!("ignore{i}"));
            sb.plan("ignore", &format!("{k}={v}\n"));
            let msg = sb.run_failing();
            assert_eq!(sb.state(), values(&OLD), "{k}");
            assert_eq!(
                msg,
                switch::with_rollback(&switch::mismatch(k, OLD[i].1, v), Ok(()))
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn real_shell_reports_a_failed_rollback() {
        let sb = ShellSandbox::new("rbfail");
        sb.plan("fail-2", "");
        sb.plan("fail-3", ""); // 還原第一個選項時也失敗
        let msg = sb.run_failing();
        assert!(msg.starts_with("切換失敗，而且無法完全還原"), "{msg}");
        assert!(msg.contains("custom-rendezvous-server"), "{msg}");
        // 其餘選項仍然還原
        assert_eq!(sb.state()[0], NEW[0].1);
        assert_eq!(sb.state()[1..], values(&OLD)[1..]);
    }

    /// 設定已停用（輸出剛好一行、結束碼 0）：不可當成原值；不做變更並說明原因。
    #[cfg(unix)]
    #[test]
    fn real_shell_disabled_settings_are_not_taken_as_a_value() {
        let sb = ShellSandbox::new("disabled");
        sb.plan("disabled", "0");
        assert_eq!(sb.run_failing(), tr("err.settings_disabled"));
        assert_eq!(sb.state(), values(&OLD));

        // 寫入兩次之後才停用：說明原因，而且不可聲稱已還原
        let sb = ShellSandbox::new("disabled-later");
        sb.plan("disabled", "2");
        let msg = sb.run_failing();
        assert!(msg.starts_with("切換失敗，而且無法完全還原"), "{msg}");
        assert!(msg.contains(&tr("err.settings_disabled")), "{msg}");
    }

    /// 還原後讀不到值：即使原值是空字串，也不可當成「讀到空值、已還原」。
    #[cfg(unix)]
    #[test]
    fn real_shell_unreadable_value_after_rollback_is_not_reported_as_restored() {
        let sb = ShellSandbox::new("rbmute");
        assert_eq!(OLD[2], ("api-server", ""));
        sb.plan("fail-4", "");
        sb.plan("mute", "api-server\n");
        sb.plan("mute-after", "4");
        let msg = sb.run_failing();
        assert!(msg.starts_with("切換失敗，而且無法完全還原"), "{msg}");
        assert!(msg.contains("could not restore api-server"), "{msg}");
    }

    /// 切換途中收到 TERM：還原；還原途中再收到 TERM：忽略，仍要還原完。
    #[cfg(unix)]
    #[test]
    fn real_shell_restores_when_interrupted_by_signals() {
        for kills in [&[2][..], &[2, 5, 6]] {
            let sb = ShellSandbox::new(&format!("term{}", kills.len()));
            for n in kills {
                sb.plan(&format!("kill-{n}"), "");
            }
            let msg = sb.run_failing();
            assert_eq!(sb.state(), values(&OLD), "{kills:?}");
            assert!(msg.starts_with("切換失敗，已還原"), "{msg}");
        }
    }

    /// 原值讀不到（輸出混入其他訊息、沒有輸出，或執行檔不存在）：在變更前中止，也不執行還原。
    #[cfg(unix)]
    #[test]
    fn real_shell_aborts_before_any_change_when_the_snapshot_fails() {
        // 雜訊加有值、雜訊加空值（不可把雜訊當成原值）、零輸出（不可當成空值）
        for (mode, key) in [
            ("noisy", "key"),
            ("noisy", "api-server"),
            ("mute", "key"),
            ("mute", "api-server"),
        ] {
            let sb = ShellSandbox::new(&format!("{mode}-{key}"));
            sb.plan(mode, &format!("{key}\n"));
            let out = sb.run(&NEW, &[]);
            assert!(!out.status.success(), "{mode} {key}");
            let text = String::from_utf8_lossy(&out.stdout).to_string();
            assert!(
                !text.contains("ARGS:") && !text.contains(ROLLBACK),
                "{text}"
            );
            assert_eq!(sb.state(), values(&OLD), "{mode} {key}");
        }

        let s = script("/nonexistent/rustdesk", &[("relay-server", "x")]).unwrap();
        let out = std::process::Command::new("/bin/sh")
            .args(["-c", &s])
            .output()
            .unwrap();
        assert!(!out.status.success());
        assert_eq!(parse_rollback(&String::from_utf8_lossy(&out.stdout)), None);
    }

    /// stderr 與讀回的值只顯示在畫面上，不論有沒有還原、還原是否成功，都不寫進日誌。
    #[test]
    fn failure_details_never_reach_the_log() {
        let changes = [("key", "WantedKey")];
        for stdout in [
            "",
            "__RDSWITCH_ROLLBACK__ok\n",
            "__RDSWITCH_ROLLBACK__fail\n",
            "__RDSWITCH_MISMATCH__0\nStaleKey\n__RDSWITCH_ROLLBACK__fail\n",
        ] {
            let e = describe_failure(
                &Failure {
                    code: Some(1),
                    status: "exit 1",
                    stdout,
                    stderr: "rejected elevated.test:21116\nsecond line\n",
                },
                &changes,
            );
            assert!(e.contains("elevated.test") || e.contains("StaleKey"), "{e}");
            let logged = logging::sanitize(&format!("profile.switch 失敗：{e}"));
            for value in ["elevated.test", "second line", "WantedKey", "StaleKey"] {
                assert!(!logged.contains(value), "{stdout:?}: {logged}");
            }
        }
        assert_eq!(screen_only(" \n"), "");
        assert_eq!(logging::sanitize("未受影響"), "未受影響");
    }

    #[test]
    fn failure_messages_state_whether_settings_were_restored() {
        let changes = [("relay-server", "new"), ("key", "K")];
        let msg = |code, stdout: &str| {
            describe_failure(
                &Failure {
                    code: Some(code),
                    status: "S",
                    stdout,
                    stderr: "boom\n",
                },
                &changes,
            )
        };
        let failed = trf("err.elevate_failed", &[("err", "boom"), ("status", "S")]);
        assert_eq!(msg(126, ""), tr("err.elevate_cancelled"));
        assert_eq!(msg(1, "noise"), failed);
        // 已經開始變更之後的 126 不是「使用者取消、未做變更」
        assert_eq!(
            msg(126, "__RDSWITCH_ROLLBACK__ok\n"),
            switch::with_rollback(&failed, Ok(()))
        );
        assert_eq!(
            msg(
                1,
                "x\n__RDSWITCH_MISMATCH__1\nold\n__RDSWITCH_ROLLBACK__fail\n"
            ),
            switch::with_rollback(&switch::mismatch("key", "old", "K"), Err("boom".into()))
        );
        // 編號超出範圍：當成一般失敗，不可 panic
        assert_eq!(msg(1, "__RDSWITCH_MISMATCH__9\nx\n"), failed);
    }

    #[test]
    fn cancel_detection() {
        assert!(is_cancelled(Some(126)));
        // 127：驗證失敗或無法執行，不是「取消」，必須當成失敗回報
        assert!(!is_cancelled(Some(127)));
        assert!(!is_cancelled(Some(1)));
        assert!(!is_cancelled(None));
    }
}
