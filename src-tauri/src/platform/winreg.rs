//! 讀取 Windows 登錄（唯讀）。直接呼叫 UTF-16 版 API：`reg query` 以主控台的 OEM 編碼輸出，
//! 當成 UTF-8 解碼會弄壞中文等非 ASCII 路徑。

use std::io;
use std::ptr::null_mut;
use windows_sys::Win32::Foundation::ERROR_SUCCESS;
use windows_sys::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_NOEXPAND, RRF_RT_REG_DWORD, RRF_RT_REG_EXPAND_SZ,
    RRF_RT_REG_SZ,
};

/// 值的長度上限（UTF-16 單位）。Windows 路徑最長 32767；超過時 API 回報錯誤，不會截斷。
const MAX_CHARS: usize = 32_768;

/// 讀取 HKLM 底下的字串值（REG_SZ 或 REG_EXPAND_SZ）；型別不符、不存在或不是合法 UTF-16 都是錯誤。
/// 不展開 `%變數%`：環境變數可被一般使用者覆寫，展開後的路徑不可信。
pub fn hklm_string(subkey: &str, value: &str) -> io::Result<String> {
    let subkey = wide(subkey)?;
    let value = wide(value)?;
    let mut buf = vec![0u16; MAX_CHARS];
    let mut bytes = u32::try_from(size_of_val(buf.as_slice())).map_err(io::Error::other)?;
    // SAFETY: 兩個名稱都以 NUL 結尾；buf 可寫入 bytes 個位元組，API 不會寫超過這個長度。
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ | RRF_NOEXPAND,
            null_mut(),
            buf.as_mut_ptr().cast(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    let chars = buf
        .get(..bytes as usize / size_of::<u16>())
        .ok_or_else(|| io::Error::other("registry value length out of range"))?;
    // API 保證以 NUL 結尾；取第一個 NUL 之前的內容
    let text = chars.split(|&c| c == 0).next().unwrap_or_default();
    String::from_utf16(text).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

/// 讀取 HKLM 底下的整數值（REG_DWORD）；型別不符或不存在都是錯誤。
pub fn hklm_dword(subkey: &str, value: &str) -> io::Result<u32> {
    let subkey = wide(subkey)?;
    let value = wide(value)?;
    let mut data = 0u32;
    let mut bytes = size_of::<u32>() as u32;
    // SAFETY: 兩個名稱都以 NUL 結尾；data 可寫入 bytes 個位元組，API 不會寫超過這個長度。
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut data).cast(),
            &mut bytes,
        )
    };
    if status != ERROR_SUCCESS {
        return Err(io::Error::from_raw_os_error(status as i32));
    }
    Ok(data)
}

/// 轉成以 NUL 結尾的 UTF-16；內含 NUL 會被 API 截斷成別的名稱，因此拒絕。
fn wide(s: &str) -> io::Result<Vec<u16>> {
    if s.contains('\0') {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    Ok(s.encode_utf16().chain([0]).collect())
}

/// 只讀取每台 Windows 都有的值，不寫入登錄。
#[cfg(test)]
mod tests {
    use super::*;

    const NT: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";

    #[test]
    fn reads_an_integer_value_of_the_right_type_only() {
        assert!(hklm_dword(NT, "CurrentMajorVersionNumber").unwrap() >= 10);
        assert!(hklm_dword(NT, "ProductName").is_err()); // 字串
        let missing = hklm_dword(NT, "rdswitch-no-such-value").unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn reads_a_string_value() {
        let root = hklm_string(NT, "SystemRoot").unwrap();
        let expected = super::super::windows_dir();
        assert!(
            root.eq_ignore_ascii_case(&expected.to_string_lossy()),
            "{root}"
        );
    }

    #[test]
    fn does_not_expand_environment_variables() {
        let key = r"SYSTEM\CurrentControlSet\Control\Session Manager\Environment";
        let raw = hklm_string(key, "ComSpec").unwrap();
        assert!(raw.starts_with('%'), "{raw}");
    }

    #[test]
    fn missing_wrong_type_and_invalid_names_are_errors() {
        let missing = hklm_string(NT, "rdswitch-no-such-value").unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        let missing = hklm_string(r"SOFTWARE\rdswitch-no-such-key", "x").unwrap_err();
        assert_eq!(missing.kind(), io::ErrorKind::NotFound);
        // DWORD 不是字串
        assert!(hklm_string(NT, "CurrentMajorVersionNumber").is_err());
        assert!(hklm_string(NT, "SystemRoot\0x").is_err());
    }
}
