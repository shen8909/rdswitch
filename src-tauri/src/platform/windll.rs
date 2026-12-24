//! 限制執行期間以檔名載入 DLL 時的搜尋範圍。
//!
//! 啟動前就載入的相依 DLL 由連結參數 /DEPENDENTLOADFLAG 限制（見 build.rs），但它不影響之後的
//! `LoadLibrary`：視窗套件會以檔名載入 uxtheme.dll 等檔案，WebView2 的元件會載入 VERSION.dll，
//! 預設都先找程式所在的資料夾。兩者都要限制才完整。

use std::io;
use windows_sys::Win32::System::LibraryLoader::{
    SetDefaultDllDirectories, LOAD_LIBRARY_SEARCH_SYSTEM32,
};

/// 之後只給檔名的 DLL 都只從 System32 載入。設定後在這個行程內無法復原，也不會傳給子行程。
/// 以完整路徑載入的檔案（例如 WebView2 執行階段）不受影響。
pub fn restrict_search() -> io::Result<()> {
    // SAFETY: 只傳入常數旗標，沒有指標參數。
    if unsafe { SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use windows_sys::Win32::Foundation::{FreeLibrary, ERROR_MOD_NOT_FOUND};
    use windows_sys::Win32::System::LibraryLoader::LoadLibraryW;

    /// 放在程式旁邊的 DLL，測試結束時移除。
    struct Planted(PathBuf);

    impl Drop for Planted {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.0);
        }
    }

    fn load_by_name(name: &str) -> io::Result<()> {
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: wide 以 NUL 結尾；載入的是系統內建 DLL 或其副本，成功後只釋放一次。
        unsafe {
            let module = LoadLibraryW(wide.as_ptr());
            if module.is_null() {
                return Err(io::Error::last_os_error());
            }
            assert_ne!(FreeLibrary(module), 0);
        }
        Ok(())
    }

    /// 先確認沒有限制時真的會從程式的資料夾載入，再確認限制後不會，而系統的 DLL 仍可載入。
    /// 限制無法復原，所以整個測試行程只有這裡呼叫 `restrict_search`。
    #[test]
    fn a_dll_next_to_the_app_is_not_loaded_by_name() {
        let system = crate::platform::known_folder(&crate::platform::FOLDERID_SYSTEM).unwrap();
        // 副檔名故意不用 .dll：依檔名搜尋的順序相同，但同時進行的測試檢查這個資料夾時
        // （見 winexetrust.rs，所有 .dll 都會開啟檢查）不會碰到這個正在建立或移除的檔案。
        let name = format!("rdswitch-planted-{}.planted", std::process::id());
        let planted = Planted(std::env::current_exe().unwrap().with_file_name(&name));
        fs::copy(system.join("version.dll"), &planted.0).unwrap();

        load_by_name(&name).unwrap();
        restrict_search().unwrap();
        let refused = load_by_name(&name).unwrap_err();
        assert_eq!(refused.raw_os_error(), Some(ERROR_MOD_NOT_FOUND as i32));
        load_by_name("version.dll").unwrap();
    }
}
