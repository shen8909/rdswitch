//! 主程式以系統管理員權限執行，相依的 DLL 必須只從 System32 載入（見 build.rs 的 /DEPENDENTLOADFLAG）。
//! 只讀取編譯出來的執行檔（PE32+ 格式），不執行它。
#![cfg(all(windows, target_env = "msvc", target_pointer_width = "64"))]

const LOAD_LIBRARY_SEARCH_SYSTEM32: u16 = 0x800;

/// 選用標頭中 load config 目錄項目的位置：112 是目錄表的起點，10 是 IMAGE_DIRECTORY_ENTRY_LOAD_CONFIG。
const LOAD_CONFIG_ENTRY: usize = 112 + 10 * 8;
/// IMAGE_LOAD_CONFIG_DIRECTORY64 的 DependentLoadFlags 欄位位置。
const DEPENDENT_LOAD_FLAGS: usize = 78;

fn u16_at(data: &[u8], at: usize) -> Option<u16> {
    let bytes = data.get(at..at.checked_add(2)?)?;
    Some(u16::from_le_bytes(bytes.try_into().ok()?))
}

fn u32_at(data: &[u8], at: usize) -> Option<usize> {
    let bytes = data.get(at..at.checked_add(4)?)?;
    usize::try_from(u32::from_le_bytes(bytes.try_into().ok()?)).ok()
}

/// 讀出 PE32+ 執行檔的 DependentLoadFlags；格式不符或沒有 load config 時為 None。
fn dependent_load_flags(exe: &[u8]) -> Option<u16> {
    let pe = u32_at(exe, 0x3c)?;
    if exe.get(pe..pe.checked_add(4)?)? != b"PE\0\0" {
        return None;
    }
    let sections = usize::from(u16_at(exe, pe + 6)?);
    let optional = pe + 24;
    let table = optional + usize::from(u16_at(exe, pe + 20)?);
    if u16_at(exe, optional)? != 0x20b {
        return None;
    }
    let config = u32_at(exe, optional + LOAD_CONFIG_ENTRY)?;
    if config == 0 {
        return None;
    }
    // 目錄記的是載入後的位址，要經過區段表換算成檔案中的位置
    (0..sections).find_map(|i| {
        let section = table + i * 40;
        let size = u32_at(exe, section + 16)?;
        let offset = config.checked_sub(u32_at(exe, section + 12)?)?;
        if offset >= size {
            return None;
        }
        u16_at(
            exe,
            u32_at(exe, section + 20)? + offset + DEPENDENT_LOAD_FLAGS,
        )
    })
}

#[test]
fn the_app_loads_its_dependencies_only_from_system32() {
    let exe = std::fs::read(env!("CARGO_BIN_EXE_rdswitch")).unwrap();
    assert_eq!(
        dependent_load_flags(&exe),
        Some(LOAD_LIBRARY_SEARCH_SYSTEM32)
    );
}

/// 測試執行檔本身沒有加這個連結參數：確認讀取方式分得出有沒有設定，而不是永遠通過。
#[test]
fn an_executable_without_the_flag_is_detected() {
    let exe = std::fs::read(std::env::current_exe().unwrap()).unwrap();
    assert_eq!(dependent_load_flags(&exe), Some(0));
    assert_eq!(dependent_load_flags(b"MZ"), None);
}
