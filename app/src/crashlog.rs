//! 例外ログ。リリースビルドはコンソールを持たないので、パニックの内容を
//! `Settings\crash.log` に追記してから既定の処理に渡す（C# 版と同じ場所）。

use std::io::Write;

pub fn install() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        write(&format!("{info}\n{}", std::backtrace::Backtrace::force_capture()));
        default_hook(info);
    }));
}

/// これより大きくなったら crash.log.old に移して新しく始める（前の .old は消える）
const MAX_LOG: u64 = 1024 * 1024;

/// crash.log に 1 件追記する（パニック以外の致命的なエラーにも使う）。版と OS も書く
pub fn write(message: &str) {
    let dir = crate::settings::settings_dir();
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("crash.log");
    if std::fs::metadata(&path).map(|m| m.len() > MAX_LOG).unwrap_or(false) {
        let _ = std::fs::rename(&path, dir.join("crash.log.old"));
    }
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&path) {
        let _ = writeln!(f, "===== {} ExploLauncher {} / {} =====\n{message}\n", timestamp(), env!("CARGO_PKG_VERSION"), os_version());
    }
}

/// "Windows 11 24H2 (26100.2605)" の形（読めなければ "Windows"）
fn os_version() -> String {
    use windows::core::w;
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ};
    let key = w!(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion");
    let text = |name: windows::core::PCWSTR| -> String {
        let mut buf = [0u16; 128];
        let mut size = (buf.len() * 2) as u32;
        let r = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, name, RRF_RT_REG_SZ, None, Some(buf.as_mut_ptr() as *mut _), Some(&mut size)) };
        if r.is_ok() {
            let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            String::from_utf16_lossy(&buf[..end])
        } else {
            String::new()
        }
    };
    let build = text(w!("CurrentBuild"));
    let display = text(w!("DisplayVersion"));
    let mut ubr = 0u32;
    let mut size = 4u32;
    let _ = unsafe { RegGetValueW(HKEY_LOCAL_MACHINE, key, w!("UBR"), RRF_RT_REG_DWORD, None, Some(&mut ubr as *mut u32 as *mut _), Some(&mut size)) };
    if build.is_empty() {
        return "Windows".into();
    }
    // ビルド 22000 以降が Windows 11（ProductName は 11 でも "Windows 10" のままのため）
    let name = if build.parse::<u32>().unwrap_or(0) >= 22000 { "Windows 11" } else { "Windows 10" };
    format!("{name} {display} ({build}.{ubr})").replace("  ", " ")
}

/// ローカル時刻の "2026/12/05 10:00:00"
fn timestamp() -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe { GetLocalTime() };
    format!("{:04}/{:02}/{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

#[cfg(test)]
mod tests {
    #[test]
    fn os_version_names_windows() {
        let v = super::os_version();
        assert!(v.starts_with("Windows"), "{v}");
    }
}
