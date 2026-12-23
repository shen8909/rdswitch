//! 設定類檔案（profiles、favorites、settings、RustDesk2.toml）共用的安全寫入。
//!
//! 流程：同資料夾建立隨機檔名的暫存檔（create_new）-> 寫入並同步到磁碟 -> 原子取代目標檔。
//! - 中途失敗（磁碟滿、當機）時原檔保持完整，也不留下殘缺的暫存檔；
//! - 檔名不可預測且不覆蓋既有檔案，無法事先放好同名的 symlink；
//! - 以系統管理員/root 執行時（`strict`），路徑上任何一層是 symlink/junction 都拒絕；
//! - Unix：沿用原檔的權限與擁有者，新檔案為 0600。
//!
//! 作業系統相依的部分在 `platform::securefs`；亂數由呼叫端注入，方便測試。

use crate::i18n::trf;
use crate::platform::{self, securefs};
use std::fs::File;
use std::io::{self, Write};
use std::path::Path;

pub struct AtomicWriter<'a> {
    /// 以系統管理員/root 執行時為 true。
    pub strict: bool,
    pub nonce: &'a dyn Fn() -> Result<u64, String>,
}

impl AtomicWriter<'static> {
    /// 正式環境：依目前行程的權限決定是否採嚴格檢查，亂數來自作業系統。
    pub fn system() -> Self {
        Self {
            strict: platform::is_elevated(),
            nonce: &crate::backup::os_random_u64,
        }
    }
}

fn err(key: &str, path: &Path, e: impl ToString) -> String {
    trf(
        key,
        &[
            ("path", &path.display().to_string()),
            ("err", &e.to_string()),
        ],
    )
}

/// 寫入內容並確保到達磁碟；檔案在返回時關閉（Windows 取代前必須先關閉）。
fn fill(mut f: File, data: &[u8]) -> io::Result<()> {
    f.write_all(data)?;
    f.sync_all()
}

impl AtomicWriter<'_> {
    /// 以 `data` 取代 `path` 的內容（不存在就建立，含上層資料夾）。失敗時原檔不變。
    pub fn write(&self, path: &Path, data: &[u8]) -> Result<(), String> {
        let write_err = |e: io::Error| err("err.write_failed", path, e);
        let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
        else {
            return Err(err("err.write_failed", path, "invalid path"));
        };
        let tmp = format!(".{name}.{:016x}.tmp", (self.nonce)()?);
        // 之後的操作都相對於這個已開啟的資料夾，檢查與寫入之間路徑被換掉也不會寫到別處
        let dir = securefs::prepare_dir(dir, self.strict).map_err(write_err)?;
        let file = dir.create_private_file(&tmp).map_err(write_err)?;
        let result = dir
            .inherit_permissions(name, &file)
            .and_then(|()| fill(file, data))
            .map_err(write_err)
            .and_then(|()| {
                dir.replace_file(&tmp, name)
                    .map_err(|e| err("err.replace_failed", path, e))
            });
        // 只會是剛剛建立的暫存檔；清除失敗也要一併回報，不可吞掉
        result.map_err(|e| match dir.remove_file(&tmp) {
            Ok(()) => e,
            Err(e2) => format!("{e}; cleanup failed: {e2}"),
        })
    }

    /// 刪除 `path`（還原成「原本沒有這個檔案」）；資料夾的檢查與 `write` 相同。
    pub fn remove(&self, path: &Path) -> Result<(), String> {
        let (Some(dir), Some(name)) = (path.parent(), path.file_name().and_then(|n| n.to_str()))
        else {
            return Err(err("err.write_failed", path, "invalid path"));
        };
        securefs::prepare_dir(dir, self.strict)
            .and_then(|d| d.remove_file(name))
            .map_err(|e| err("err.write_failed", path, e))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backup::os_random_u64;
    use std::fs;
    use std::path::PathBuf;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("rds-atomic-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        fs::create_dir_all(&d).unwrap();
        let d = fs::canonicalize(&d).unwrap(); // macOS 的暫存路徑本身含 symlink
        let s = d.to_string_lossy().to_string();
        PathBuf::from(s.strip_prefix(r"\\?\").unwrap_or(&s))
    }

    fn writer(strict: bool) -> AtomicWriter<'static> {
        AtomicWriter {
            strict,
            nonce: &os_random_u64,
        }
    }

    fn entries(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().to_string())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn creates_then_replaces_without_leftovers() {
        let base = temp_dir("ok");
        for strict in [false, true] {
            let dir = base.join(format!("新 資料夾-{strict}")).join("sub");
            let path = dir.join("profiles.json");
            writer(strict).write(&path, b"one").unwrap();
            assert_eq!(fs::read(&path).unwrap(), b"one");
            writer(strict).write(&path, b"2").unwrap(); // 較短的內容不可留下舊內容的尾巴
            assert_eq!(fs::read(&path).unwrap(), b"2");
            assert_eq!(entries(&dir), ["profiles.json"]);
            writer(strict).remove(&path).unwrap();
            assert!(entries(&dir).is_empty());
            assert!(writer(strict).remove(&path).is_err());
        }
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn failed_replace_keeps_the_target_and_removes_the_temp_file() {
        let base = temp_dir("replace-fail");
        let target = base.join("cfg"); // 目標是資料夾：取代會失敗
        fs::create_dir_all(target.join("sub")).unwrap();
        assert!(writer(false).write(&target, b"x").is_err());
        assert!(target.join("sub").is_dir());
        assert_eq!(entries(&base), ["cfg"]);
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn an_existing_temp_name_is_never_overwritten() {
        let base = temp_dir("collide");
        let path = base.join("a.json");
        fs::write(&path, "old").unwrap();
        let planted = base.join(".a.json.0000000000000007.tmp");
        fs::write(&planted, "planted").unwrap();
        let w = AtomicWriter {
            strict: false,
            nonce: &|| Ok(7),
        };
        assert!(w.write(&path, b"new").is_err());
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read(&planted).unwrap(), b"planted");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn random_source_failure_changes_nothing() {
        let base = temp_dir("rng");
        let path = base.join("d").join("a.json");
        let w = AtomicWriter {
            strict: false,
            nonce: &|| Err("no entropy".into()),
        };
        assert_eq!(w.write(&path, b"x").unwrap_err(), "no entropy");
        assert!(entries(&base).is_empty());
        let _ = fs::remove_dir_all(&base);
    }

    /// 上層是 junction：提權時拒絕，連結指向的資料夾不會多出或改變任何檔案。
    #[cfg(windows)]
    #[test]
    fn windows_strict_refuses_a_junction_in_the_path() {
        let base = temp_dir("junction");
        let victim = base.join("victim");
        fs::create_dir_all(victim.join("sub")).unwrap();
        fs::write(victim.join("a.json"), "original").unwrap();
        let link = base.join("rdswitch");
        let out = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(&link)
            .arg(&victim)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        assert!(writer(true).remove(&link.join("a.json")).is_err());
        for p in ["a.json", "new.json", "sub/a.json", "made/a.json"] {
            assert!(writer(true).write(&link.join(p), b"evil").is_err(), "{p}");
        }
        assert_eq!(entries(&victim), ["a.json", "sub"]);
        assert!(entries(&victim.join("sub")).is_empty());
        assert_eq!(fs::read(victim.join("a.json")).unwrap(), b"original");
        let _ = fs::remove_dir(&link);
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn unix_strict_refuses_linked_dirs_and_replaces_links_instead_of_following() {
        use std::os::unix::fs::symlink;
        let base = temp_dir("symlink");
        let victim = base.join("victim");
        fs::create_dir_all(&victim).unwrap();
        fs::write(victim.join("a.json"), "original").unwrap();
        let link = base.join("rdswitch");
        symlink(&victim, &link).unwrap();
        assert!(writer(true).write(&link.join("a.json"), b"evil").is_err());
        assert_eq!(fs::read(victim.join("a.json")).unwrap(), b"original");
        // 目標檔本身是 symlink：取代連結，不寫進它指向的檔案
        let real = base.join("real");
        fs::create_dir_all(&real).unwrap();
        symlink(victim.join("a.json"), real.join("a.json")).unwrap();
        writer(true).write(&real.join("a.json"), b"new").unwrap();
        assert_eq!(fs::read(victim.join("a.json")).unwrap(), b"original");
        assert_eq!(fs::read(real.join("a.json")).unwrap(), b"new");
        // 一般權限：使用者自己把設定資料夾連結到別處，仍可寫入
        writer(false).write(&link.join("a.json"), b"mine").unwrap();
        assert_eq!(fs::read(victim.join("a.json")).unwrap(), b"mine");
        let _ = fs::remove_dir_all(&base);
    }

    #[cfg(unix)]
    #[test]
    fn unix_keeps_existing_mode_and_defaults_to_0600() {
        use std::os::unix::fs::PermissionsExt;
        let base = temp_dir("mode");
        fs::set_permissions(&base, fs::Permissions::from_mode(0o755)).unwrap();
        let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o7777;
        let path = base.join("a.toml");
        writer(false).write(&path, b"1").unwrap();
        assert_eq!(mode(&path), 0o600);
        for m in [0o644, 0o640, 0o600] {
            fs::set_permissions(&path, fs::Permissions::from_mode(m)).unwrap();
            writer(false).write(&path, b"2").unwrap();
            assert_eq!(mode(&path), m);
        }
        assert_eq!(mode(&base), 0o755, "不可更動其他程式的資料夾權限");
        let _ = fs::remove_dir_all(&base);
    }
}
