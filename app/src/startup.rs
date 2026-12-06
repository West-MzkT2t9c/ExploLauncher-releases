//! ログオン時の自動起動。HKCU の Run キーに exe のパスを登録する（C# 版 StartupRegistration と同じ値の名前）。
//! 値の名前が C# 版と同じなので、登録すると C# 版の自動起動はこの exe に置き換わる。

use windows::core::{w, HSTRING, PCWSTR};
use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{
    RegCloseKey, RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegQueryValueExW, RegSetValueExW, HKEY,
    HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ,
};

const RUN_KEY: PCWSTR = w!(r"Software\Microsoft\Windows\CurrentVersion\Run");
const VALUE_NAME: PCWSTR = w!("ExploLauncher");

/// この exe が自動起動に登録されているか（起動時にこれで設定の RunAtStartup を実態に合わせる）。
/// 値の名前は C# 版と同じなので、C# 版の exe が登録されているときは「登録されていない」とみなす
/// （チェックを入れると、この exe に置き換わる）
pub fn is_enabled() -> bool {
    let Some(value) = registered_command() else { return false };
    let Ok(exe) = std::env::current_exe() else { return false };
    value.trim().trim_matches('"').eq_ignore_ascii_case(&exe.to_string_lossy())
}

/// Run キーに登録されている起動コマンド
fn registered_command() -> Option<String> {
    unsafe {
        let mut key = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER, RUN_KEY, Some(0), KEY_READ, &mut key) != ERROR_SUCCESS {
            return None;
        }
        let mut size = 0u32;
        let mut value = None;
        if RegQueryValueExW(key, VALUE_NAME, None, None, None, Some(&mut size)) == ERROR_SUCCESS && size > 2 {
            let mut buf = vec![0u16; (size as usize).div_ceil(2)];
            let mut len = size;
            if RegQueryValueExW(key, VALUE_NAME, None, None, Some(buf.as_mut_ptr() as *mut u8), Some(&mut len)) == ERROR_SUCCESS {
                let n = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
                value = Some(String::from_utf16_lossy(&buf[..n]));
            }
        }
        let _ = RegCloseKey(key);
        value
    }
}

/// 登録・解除する
pub fn set_enabled(enabled: bool) -> Result<(), String> {
    unsafe {
        let mut key = HKEY::default();
        let r = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            RUN_KEY,
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        );
        if r != ERROR_SUCCESS {
            return Err(format!("レジストリを開けませんでした（{}）", r.0));
        }
        let result = if enabled {
            let exe = std::env::current_exe().map_err(|e| e.to_string());
            match exe {
                Ok(exe) => {
                    let value = HSTRING::from(format!("\"{}\"", exe.display()));
                    // REG_SZ は終端の NUL を含めたバイト列で書く
                    let bytes = std::slice::from_raw_parts(value.as_ptr() as *const u8, (value.len() + 1) * 2);
                    let r = RegSetValueExW(key, VALUE_NAME, None, REG_SZ, Some(bytes));
                    if r == ERROR_SUCCESS { Ok(()) } else { Err(format!("登録できませんでした（{}）", r.0)) }
                }
                Err(e) => Err(e),
            }
        } else {
            let r = RegDeleteValueW(key, VALUE_NAME);
            // もともと無いのは成功扱い
            if r == ERROR_SUCCESS || r.0 == 2 { Ok(()) } else { Err(format!("解除できませんでした（{}）", r.0)) }
        };
        let _ = RegCloseKey(key);
        result
    }
}
