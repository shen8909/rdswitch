//! 輪替檔的保留規則：超過保留天數，或總量超過上限的舊檔案刪除。
//!
//! flexi_logger 的清理策略一次只能擇一（天數或檔案數），也沒有總容量上限，
//! 因此輪替與壓縮交給它，「何時刪除」由這裡決定。

use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// 一個輪替完成的日誌檔。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogFile {
    pub path: PathBuf,
    pub modified: SystemTime,
    pub bytes: u64,
}

/// 檔名是否為 `base` 這組日誌的輪替檔（不含使用中的 `rCURRENT`）。
fn is_rotated_name(name: &str, base: &str) -> bool {
    name.strip_prefix(base)
        .and_then(|rest| rest.strip_prefix("_r"))
        .is_some_and(|rest| {
            !rest.starts_with("CURRENT") && (rest.ends_with(".log") || rest.ends_with(".log.gz"))
        })
}

/// 列出輪替檔；只認一般檔案（不跟隨 symlink）。
pub fn rotated_files(dir: &Path, base: &str) -> io::Result<Vec<LogFile>> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if !is_rotated_name(&entry.file_name().to_string_lossy(), base) {
            continue;
        }
        let meta = entry.path().symlink_metadata()?;
        if meta.is_file() {
            out.push(LogFile {
                path: entry.path(),
                modified: meta.modified()?,
                bytes: meta.len(),
            });
        }
    }
    Ok(out)
}

/// 逐一刪除：某個檔案刪不掉（被其他程式開著等）不影響其他檔案，最後一併回報。
/// 刪除動作由呼叫端注入。
pub fn remove_all(
    paths: &[PathBuf],
    mut remove: impl FnMut(&Path) -> io::Result<()>,
) -> io::Result<()> {
    let mut failed = 0usize;
    let mut first = None;
    for path in paths {
        match remove(path) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => {
                failed += 1;
                first.get_or_insert(e);
            }
            _ => {}
        }
    }
    match first {
        None => Ok(()),
        Some(e) => Err(io::Error::new(
            e.kind(),
            format!("{failed} file(s) could not be deleted: {e}"),
        )),
    }
}

/// 挑出要刪除的檔案。由新到舊累加大小：超過 `budget`，或比 `max_age` 舊的都刪除。
pub fn select_expired(
    mut files: Vec<LogFile>,
    now: SystemTime,
    max_age: Duration,
    budget: u64,
) -> Vec<PathBuf> {
    files.sort_by(|a, b| b.modified.cmp(&a.modified).then(b.path.cmp(&a.path)));
    let mut total: u64 = 0;
    files
        .into_iter()
        .filter(|f| {
            total = total.saturating_add(f.bytes);
            // 修改時間在未來（時鐘被調整過）視為剛寫入
            let age = now.duration_since(f.modified).unwrap_or_default();
            total > budget || age > max_age
        })
        .map(|f| f.path)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn file(name: &str, secs: u64, bytes: u64) -> LogFile {
        LogFile {
            path: PathBuf::from(name),
            modified: UNIX_EPOCH + Duration::from_secs(secs),
            bytes,
        }
    }

    #[test]
    fn a_file_that_cannot_be_deleted_does_not_stop_the_cleanup() {
        let paths = [PathBuf::from("locked"), "gone".into(), "old".into()];
        let mut tried = Vec::new();
        let result = remove_all(&paths, |p| {
            tried.push(p.to_path_buf());
            match p.to_str() {
                Some("locked") => Err(io::ErrorKind::PermissionDenied.into()),
                Some("gone") => Err(io::ErrorKind::NotFound.into()),
                _ => Ok(()),
            }
        });
        assert_eq!(tried, paths);
        let e = result.unwrap_err();
        assert!(e.to_string().starts_with("1 file(s)"), "{e}");
    }

    #[test]
    fn old_files_are_selected_by_age() {
        let now = UNIX_EPOCH + Duration::from_secs(1_000);
        let files = vec![file("new", 990, 1), file("old", 100, 1)];
        assert_eq!(
            select_expired(files, now, Duration::from_secs(100), u64::MAX),
            [PathBuf::from("old")]
        );
    }

    #[test]
    fn newest_files_are_kept_within_the_size_budget() {
        let now = UNIX_EPOCH + Duration::from_secs(10);
        let files = vec![file("a", 1, 40), file("c", 3, 40), file("b", 2, 40)];
        assert_eq!(
            select_expired(files, now, Duration::from_secs(100), 80),
            [PathBuf::from("a")]
        );
    }

    #[test]
    fn only_rotated_files_of_the_same_log_are_matched() {
        assert!(is_rotated_name("app_r2026-01-02_03-04-05.log", "app"));
        assert!(is_rotated_name(
            "app_r2026-01-02_03-04-05.restart-0000.log.gz",
            "app"
        ));
        for other in [
            "app_rCURRENT.log",
            "audit_r2026-01-02_03-04-05.log",
            "logging.json",
            "app_r2026.txt",
        ] {
            assert!(!is_rotated_name(other, "app"), "{other}");
        }
    }
}
