//! トースト通知（起動、一時停止、一時停止の解除）。
//! トレイアイコンのバルーン（`Shell_NotifyIconW` の `NIF_INFO`）で出す。Windows 10/11 ではトーストとして出る。
//! WinRT のトースト（`ToastNotificationManager`）は、パッケージに入っていないアプリだとスタートメニューの
//! ショートカット等の登録が要り、レジストリに送り主の名前を書いただけでは通知センターに入るだけで画面に出なかった。
//! トレイアイコンは Slint（i-slint-core の `system_tray/windows.rs`）が作る。そのウィンドウ（クラス `SlintSystemTrayWindow`）と
//! アイコンの番号（`TRAY_UID` = 1）に合わせて送る（Slint の版は Cargo.toml で固定。上げるときはここを確かめる）。
//! 出せなくても動作には関わらないので、失敗は黙って捨てる

use windows::core::w;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{Shell_NotifyIconW, NIF_INFO, NIIF_NONE, NIIF_RESPECT_QUIET_TIME, NIM_MODIFY, NOTIFYICONDATAW};
use windows::Win32::UI::WindowsAndMessaging::{FindWindowExW, GetWindowThreadProcessId};

/// Slint のトレイアイコンの番号（i-slint-core の TRAY_UID）
const TRAY_UID: u32 = 1;

thread_local! {
    /// 通知を出すか（設定の「通知を出す」）
    static ENABLED: std::cell::Cell<bool> = const { std::cell::Cell::new(true) };
}

/// 設定の「通知を出す」を反映する
pub fn set_enabled(on: bool) {
    ENABLED.with(|e| e.set(on));
}

/// このプロセスの Slint のトレイのウィンドウ
fn tray_window() -> Option<HWND> {
    let me = unsafe { GetCurrentProcessId() };
    let mut after: Option<HWND> = None;
    loop {
        let h = unsafe { FindWindowExW(None, after, w!("SlintSystemTrayWindow"), None) }.ok()?;
        let mut pid = 0u32;
        unsafe { GetWindowThreadProcessId(h, Some(&mut pid)) };
        if pid == me {
            return Some(h);
        }
        after = Some(h);
    }
}

/// 文字列を固定長の配列に入れる（入らない分は切る。最後は必ず 0）
fn fill<const N: usize>(s: &str) -> [u16; N] {
    let mut out = [0u16; N];
    for (i, c) in s.encode_utf16().take(N - 1).enumerate() {
        out[i] = c;
    }
    out
}

fn show(title: &str, body: &str) {
    if !ENABLED.with(|e| e.get()) {
        return;
    }
    let Some(hwnd) = tray_window() else { return };
    let data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: TRAY_UID,
        uFlags: NIF_INFO,
        szInfo: fill(body),
        szInfoTitle: fill(title),
        dwInfoFlags: NIIF_NONE | NIIF_RESPECT_QUIET_TIME,
        ..Default::default()
    };
    unsafe {
        let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
    }
}

/// 起動した。edge は画面端で開けるか、hotkey は開閉のホットキー（空なら無し）
pub fn started(edge: bool, hotkey: &str) {
    show("ExploLauncher を起動しました", &started_body(edge, hotkey));
}

fn started_body(edge: bool, hotkey: &str) -> String {
    let mut ways = Vec::new();
    if edge {
        ways.push("画面端に触れる".to_string());
    }
    if !hotkey.is_empty() {
        ways.push(format!("{hotkey} を押す"));
    }
    ways.push("トレイアイコンをクリックする".to_string());
    format!("{}と、パネルが開きます", ways.join("か、"))
}

/// 新しい版がある（起動時の確認で見つけたとき）
pub fn update_available(version: &str) {
    show(&format!("新しい版 {version} があります"), "設定の「バージョン情報」から更新できます");
}

/// 一時停止した／解除した
pub fn paused(on: bool) {
    if on {
        show("一時停止しました", "画面端に触れてもパネルは開きません。トレイメニューか一時停止のホットキーで解除できます");
    } else {
        show("一時停止を解除しました", "画面端に触れるとパネルが開きます");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn started_body_lists_the_ways_to_open() {
        assert_eq!(started_body(true, "Ctrl+Alt+E"), "画面端に触れるか、Ctrl+Alt+E を押すか、トレイアイコンをクリックすると、パネルが開きます");
        assert_eq!(started_body(false, ""), "トレイアイコンをクリックすると、パネルが開きます");
    }

    #[test]
    fn fill_truncates_and_terminates() {
        let a: [u16; 4] = fill("abcdef");
        assert_eq!(a, [b'a' as u16, b'b' as u16, b'c' as u16, 0]);
    }
}
