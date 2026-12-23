fn main() {
    let mut attrs = tauri_build::Attributes::new();
    let is_windows = std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows");

    // RustDesk 已安裝為系統服務時，切換伺服器必須以系統管理員身分呼叫 `rustdesk --option`。
    if is_windows {
        attrs = attrs.windows_attributes(
            tauri_build::WindowsAttributes::new()
                .app_manifest(include_str!("windows-admin.manifest")),
        );
    }

    // 測試執行檔（只限測試，不含正式的主程式，它已經有自己的 manifest）：
    // 嵌入宣告 Common-Controls v6 的一般權限 manifest，否則使用 mock 應用程式的測試在 Windows 上
    // 會因找不到新版控制項的函式而無法啟動（STATUS_ENTRYPOINT_NOT_FOUND）。
    if is_windows && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        let dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
        println!("cargo:rustc-link-arg-tests=/MANIFEST:EMBED");
        println!("cargo:rustc-link-arg-tests=/MANIFESTINPUT:{dir}/windows-test.manifest");
        println!("cargo:rerun-if-changed=windows-test.manifest");

        // 主程式以系統管理員權限執行，而 Windows 在任何程式碼執行之前就會載入相依的 DLL，
        // 預設先找程式所在的資料夾。限制為只從 System32 載入（0x800 = LOAD_LIBRARY_SEARCH_SYSTEM32），
        // 放在程式旁邊的同名 DLL 不會被載入。Windows 10 1607 起有效，更舊的版本會忽略。
        // tests/dll_search.rs 檢查執行檔確實帶有這個值。
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }

    // 需要系統管理員權限的測試以 `cfg(ci)` 決定要不要執行：CI 以管理員執行，一定要真的跑；
    // 本機通常沒有提權，標成 ignored，不會沒有驗證卻顯示通過。只影響測試，不影響主程式。
    println!("cargo:rustc-check-cfg=cfg(ci)");
    println!("cargo:rerun-if-env-changed=CI");
    if std::env::var_os("CI").is_some() {
        println!("cargo:rustc-cfg=ci");
    }

    tauri_build::try_build(attrs).expect("failed to run tauri-build");
}
