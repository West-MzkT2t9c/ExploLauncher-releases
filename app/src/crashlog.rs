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

/// crash.log に 1 件追記する（パニック以外の致命的なエラーにも使う）
pub fn write(message: &str) {
    let dir = crate::settings::settings_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("crash.log")) {
        let _ = writeln!(f, "===== {} =====\n{message}\n", timestamp());
    }
}

/// ローカル時刻の "2026/12/05 10:00:00"
fn timestamp() -> String {
    use windows::Win32::System::SystemInformation::GetLocalTime;
    let t = unsafe { GetLocalTime() };
    format!("{:04}/{:02}/{:02} {:02}:{:02}:{:02}", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}
