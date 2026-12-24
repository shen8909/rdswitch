//! WebView2 的使用者資料夾：以系統管理員權限執行時，放在只有系統管理員能存取的位置。
//!
//! 瀏覽器行程與本程式的權限相同，會讀取這個資料夾裡的設定、快取與元件。預設的位置在
//! `%LOCALAPPDATA%`，一般權限的程式可以事先放入或更改內容，因此改放在
//! `Program Files\rdswitch-webview-data\<執行本程式的帳號的 SID>`：
//! - 不放在 `%ProgramData%`：一般使用者可以在那裡搶先建立同名的資料夾，讓本程式無法啟動。
//! - 不放在安裝資料夾內，避免解除安裝時因資料夾不是空的而留下；由 windows/hooks.nsh 移除。
//! - 依帳號分開：不同帳號同時執行本程式時，瀏覽器不能共用同一個資料夾。
//!
//! 建立時就帶有最終的權限，沒有「建立後、收緊前」的空窗。既有的資料夾要通過相同的檢查才使用，
//! 不嘗試修正：權限曾經開放過的資料夾，內容已經不能相信。資料夾裡的項目不逐一檢查，
//! 因為只有系統管理員能在裡面建立東西。
//!
//! 裡面只有瀏覽器可以重新產生的資料，刪除或換位置都不會遺失設定：profile 與設定由後端存放在
//! `%APPDATA%`，畫面（src/app.js）不使用 localStorage 等瀏覽器的儲存空間。

use super::winaccount::{CurrentSession, Sid};
use super::winadminfile;
use super::winexetrust::{self, TrustedFolder, Untrusted};
use crate::account::AccountSource;
use std::path::{Path, PathBuf};
use std::{fmt, io, thread};

/// 所有帳號共用的上層資料夾；windows/hooks.nsh 以相同的名稱移除它。
pub const FOLDER_NAME: &str = "rdswitch-webview-data";

/// 沒有可以使用的資料夾的原因。
#[derive(Debug)]
pub enum Unusable {
    /// 查不到應有的位置，或無法建立。
    Create { path: PathBuf, error: io::Error },
    /// 非系統管理員可以更改，或無法確認。
    Untrusted(Untrusted),
}

/// 寫入日誌用的技術描述；畫面上的說明由呼叫端翻譯。
impl fmt::Display for Unusable {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Create { path, error } => {
                write!(f, "{}: cannot be created: {error}", path.display())
            }
            Self::Untrusted(u) => u.fmt(f),
        }
    }
}

/// 執行本程式的帳號使用的資料夾，不存在時建立。回傳的是解析連結之後的實際位置。
pub fn for_current_account() -> Result<PathBuf, Unusable> {
    let unknown = |path: PathBuf, error| Unusable::Create { path, error };
    let parent = super::known_folder(&super::FOLDERID_PROGRAM_FILES)
        .map_err(|e| unknown("Program Files".into(), io::Error::other(e)))?;
    let account = CurrentSession
        .process()
        .map_err(|e| unknown(parent.join(FOLDER_NAME), e))?;
    prepare(&parent, &account, &winadminfile::create_dir, &|folder| {
        winexetrust::retry_while_in_use(
            &|| winexetrust::verify_closed_folder(folder),
            &thread::sleep,
        )
    })
}

/// `create`：建立資料夾，已經存在時不更動。`verify`：確認它與每一層上層資料夾。
/// 兩者由外部注入，讓流程可以在一般權限下測試。
fn prepare(
    parent: &Path,
    account: &Sid,
    create: &dyn Fn(&Path) -> io::Result<()>,
    verify: &dyn Fn(&Path) -> Result<TrustedFolder, Untrusted>,
) -> Result<PathBuf, Unusable> {
    let ensure = |path: PathBuf| match create(&path) {
        Err(error) => Err(Unusable::Create { path, error }),
        Ok(()) => verify(&path).map_err(Unusable::Untrusted),
    };
    // 確認並持有上層之後，才在裡面建立下一層
    let shared = ensure(parent.join(FOLDER_NAME))?;
    let own = ensure(shared.path().join(account.to_string()))?;
    Ok(own.path().to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::winacl::{self, AclError, OthersMay};
    use crate::platform::winexetrust::Reason;
    use std::cell::RefCell;
    use std::fs::{self, File};
    use std::process::Command;

    fn account() -> Sid {
        CurrentSession.process().unwrap()
    }

    /// 測試用的上層資料夾；路徑與系統回報的實際位置相同。
    fn parent() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = winexetrust::plain_path(dir.path()).unwrap();
        (dir, path)
    }

    fn icacls(folder: &Path, args: &[&str]) {
        let done = Command::new("icacls").arg(folder).args(args).output();
        assert!(done.unwrap().status.success());
    }

    fn accept(folder: &Path) -> Result<TrustedFolder, Untrusted> {
        winexetrust::verify_folder_with(folder, &|_: &File, _: OthersMay| Ok::<(), AclError>(()))
    }

    #[test]
    fn each_account_gets_its_own_folder_and_keeps_it() {
        let (_dir, parent) = parent();
        let shared = parent.join(FOLDER_NAME);
        let own = shared.join(account().to_string());
        let created = RefCell::new(vec![]);
        for expected in [vec![&shared, &own], vec![]] {
            created.borrow_mut().clear();
            let used = prepare(
                &parent,
                &account(),
                &|path| {
                    if path.exists() {
                        return Ok(());
                    }
                    fs::create_dir(path)?;
                    created.borrow_mut().push(path.to_path_buf());
                    Ok(())
                },
                &accept,
            );
            assert_eq!(used.unwrap(), own);
            // 第二次沿用既有的資料夾
            assert!(created.borrow().iter().eq(expected));
        }
    }

    /// 上層沒有通過檢查時，不在裡面建立任何東西。
    #[test]
    fn nothing_is_created_inside_an_untrusted_folder() {
        let (_dir, parent) = parent();
        let refuse = |folder: &Path| {
            Err(Untrusted {
                path: folder.to_path_buf(),
                reason: Reason::WrongType,
            })
        };
        let e = prepare(&parent, &account(), &|p| fs::create_dir(p), &refuse).unwrap_err();
        let shared = parent.join(FOLDER_NAME);
        assert!(matches!(&e, Unusable::Untrusted(u) if u.path == shared));
        assert_eq!(fs::read_dir(&shared).unwrap().count(), 0);
    }

    #[test]
    fn a_folder_that_cannot_be_created_is_reported() {
        let (_dir, parent) = parent();
        let e = prepare(
            &parent,
            &account(),
            &|_| Err(io::ErrorKind::PermissionDenied.into()),
            &|_| panic!("不應該檢查"),
        )
        .unwrap_err();
        assert!(e.to_string().contains(FOLDER_NAME), "{e}");
        assert!(matches!(e, Unusable::Create { .. }));
    }

    /// 正式的檢查：一般使用者搶先建立的資料夾一定不使用。
    #[test]
    fn a_real_folder_made_by_a_user_is_refused() {
        let (_dir, parent) = parent();
        fs::create_dir(parent.join(FOLDER_NAME)).unwrap();
        let e = prepare(
            &parent,
            &account(),
            &winadminfile::create_dir,
            &winexetrust::verify_closed_folder,
        )
        .unwrap_err();
        // 以一般權限執行時，指定擁有者為 Administrators 也會失敗
        assert!(
            matches!(
                &e,
                Unusable::Untrusted(Untrusted {
                    reason: Reason::Acl(_),
                    ..
                }) | Unusable::Create { .. }
            ),
            "{e:?}"
        );
    }

    /// 正式的建立方式與檢查，位置換成 Program Files 底下的測試資料夾：兩層都只有系統管理員能存取，
    /// 裡面新增的檔案也是；開放給 Users 修改後就拒絕，並指出是哪一層。
    #[test]
    #[cfg_attr(
        not(ci),
        ignore = "需要系統管理員權限才能寫入 Program Files；CI 會執行"
    )]
    fn program_files_data_folder_is_admin_only() {
        struct Remove(PathBuf);
        impl Drop for Remove {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let program_files = super::super::known_folder(&super::super::FOLDERID_PROGRAM_FILES);
        let parent = program_files
            .unwrap()
            .join(format!("rdswitch-data-test-{}", std::process::id()));
        fs::create_dir(&parent).expect("這個測試需要系統管理員權限");
        let _remove = Remove(parent.clone());
        let prepare = || {
            prepare(
                &parent,
                &account(),
                &winadminfile::create_dir,
                &winexetrust::verify_closed_folder,
            )
        };
        let own = prepare().unwrap();
        assert_eq!(prepare().unwrap(), own);

        let file = own.join("x");
        fs::write(&file, b"x").unwrap();
        winacl::verify(&File::open(&file).unwrap(), OthersMay::READ).unwrap();

        for folder in [parent.join(FOLDER_NAME), own] {
            // 只能新增項目也不行
            icacls(&folder, &["/grant", "*S-1-5-32-545:(WD,AD)"]);
            let e = prepare().unwrap_err();
            assert!(matches!(&e, Unusable::Untrusted(u) if u.path == folder));
            icacls(&folder, &["/remove:g", "*S-1-5-32-545"]);
            prepare().unwrap();
        }
    }

    /// 解除安裝時由掛鉤移除；掛鉤是獨立的 NSIS 檔案，編譯器不會檢查兩邊的名稱。
    #[test]
    fn the_uninstall_hook_removes_the_same_folder() {
        let hooks = include_str!("../../windows/hooks.nsh");
        let remove = format!(r#"RMDir /r "$PROGRAMFILES64\{FOLDER_NAME}""#);
        assert!(hooks.lines().any(|line| line.trim() == remove));
    }
}
