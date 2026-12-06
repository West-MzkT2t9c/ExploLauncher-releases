//! ペインの切り離し。パネルのペインの見出しをパネルの外へドラッグすると、そのフォルダーを単独のウィンドウで開く。
//! 単独のウィンドウは同じ exe を別のプロセスとして起動したもの（`--detached`）で、ペイン 1 つと移動の操作だけを出す。
//!
//! - 本体（パネル）と単独のウィンドウは、本体の受け皿のウィンドウ（host.rs）への WM_COPYDATA でやり取りする
//!   （"view"＝フォルダーの表示を覚える、"drag"＝見出しをドラッグ中、"drop"＝見出しを離した）
//! - 単独のウィンドウは設定ファイルに書かない（本体と同時に書くと内容が消えるため）。フォルダーの表示は本体に保存させる
//! - 見出しを画面端（パネルの辺）までドラッグするとパネルが開き、パネルの上で離すとパネルのペインに戻る
//! - 本体を終了すると、単独のウィンドウも閉じる（次の起動では開き直さない）
//! - 常駐中にもう一度起動されたら、本体に新しい単独のウィンドウを開かせて終わる（"new-window"）
//! - `--quit` で起動されたら、本体を終了させる（"quit"。インストーラーが上書き・アンインストールの前に使う）
//! - 単独のウィンドウ自体（タイトルバー）をドラッグしても、見出しと同じくパネルへ戻せる

use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetCursorPos, GetWindowThreadProcessId, SendMessageTimeoutW, SMTO_ABORTIFHUNG, WM_COPYDATA,
};

/// WM_COPYDATA の印（ほかのアプリからのデータと区別する）
const MAGIC: usize = 0x454C_4454;

/// 単独のウィンドウとして起動したときの引数
pub struct Args {
    pub path: String,
    /// 本体の受け皿のウィンドウ
    pub owner: isize,
    /// ウィンドウの位置と大きさ（物理ピクセル）
    pub rect: RECT,
}

thread_local! {
    /// 単独のウィンドウのとき、本体の受け皿のウィンドウ（0 なら本体）
    static OWNER: Cell<isize> = const { Cell::new(0) };
    /// 本体が起動した単独のウィンドウ
    static CHILDREN: RefCell<Vec<std::process::Child>> = const { RefCell::new(Vec::new()) };
}

/// 起動の引数を読む（`--detached <パス> --owner <ウィンドウ> --rect <左,上,幅,高さ>`）。単独のウィンドウでなければ None
pub fn parse_args() -> Option<Args> {
    let args: Vec<String> = std::env::args().collect();
    let value = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let path = value("--detached")?;
    let owner = value("--owner").and_then(|v| v.parse().ok()).unwrap_or(0);
    let n: Vec<i32> = value("--rect").unwrap_or_default().split(',').filter_map(|v| v.trim().parse().ok()).collect();
    let rect = if n.len() == 4 {
        RECT { left: n[0], top: n[1], right: n[0] + n[2], bottom: n[1] + n[3] }
    } else {
        RECT { left: 200, top: 120, right: 1100, bottom: 760 }
    };
    Some(Args { path, owner, rect })
}

pub fn set_owner(owner: isize) {
    OWNER.with(|o| o.set(owner));
}

/// 単独のウィンドウとして動いているか
pub fn is_detached() -> bool {
    OWNER.with(|o| o.get()) != 0
}

// ------------------------------------------------------------ 本体の側

/// フォルダーを単独のウィンドウで開く。rect は物理ピクセル
pub fn spawn(path: &str, rect: RECT) -> Result<(), String> {
    let owner = crate::host::hwnd();
    if owner == 0 {
        return Err("内部のウィンドウを作れませんでした".into());
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let child = std::process::Command::new(exe)
        .arg("--detached")
        .arg(path)
        .arg("--owner")
        .arg(owner.to_string())
        .arg("--rect")
        .arg(format!("{},{},{},{}", rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top))
        .spawn()
        .map_err(|e| e.to_string())?;
    CHILDREN.with(|c| {
        let mut c = c.borrow_mut();
        // 閉じたウィンドウのプロセスは手放す
        c.retain_mut(|p| matches!(p.try_wait(), Ok(None)));
        c.push(child);
    });
    Ok(())
}

/// 本体を終了するとき、単独のウィンドウをすべて閉じ、終わるまで待つ（最大 3 秒。残れば止める）。
/// 各プロセスの受け皿のウィンドウへ "quit" を送る。トップレベルのウィンドウすべてへ WM_CLOSE を送ると、
/// winit の内部のウィンドウ（Winit Thread Event Target）まで壊れて、終わらずに残った（#31）
pub fn close_all() {
    let mut children: Vec<std::process::Child> = CHILDREN.with(|c| std::mem::take(&mut *c.borrow_mut()));
    children.retain_mut(|p| matches!(p.try_wait(), Ok(None)));
    if children.is_empty() {
        return;
    }
    let pids: Vec<u32> = children.iter().map(|p| p.id()).collect();
    unsafe extern "system" fn each(hwnd: HWND, lp: LPARAM) -> windows::core::BOOL {
        let found = &mut *(lp.0 as *mut (Vec<u32>, Vec<isize>));
        let mut pid = 0u32;
        GetWindowThreadProcessId(hwnd, Some(&mut pid));
        if found.0.contains(&pid) {
            let mut name = [0u16; 64];
            let n = GetClassNameW(hwnd, &mut name) as usize;
            if String::from_utf16_lossy(&name[..n]) == "ExploLauncherHost" {
                found.1.push(hwnd.0 as isize);
            }
        }
        true.into()
    }
    let mut found: (Vec<u32>, Vec<isize>) = (pids, Vec::new());
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
    }
    for host in found.1 {
        send_to(host, "quit");
    }
    let start = std::time::Instant::now();
    for child in children.iter_mut() {
        loop {
            match child.try_wait() {
                Ok(None) if start.elapsed() < std::time::Duration::from_secs(3) => {
                    std::thread::sleep(std::time::Duration::from_millis(50));
                }
                Ok(None) => {
                    let _ = child.kill();
                    break;
                }
                _ => break,
            }
        }
    }
}

/// 受け皿のウィンドウに届いた WM_COPYDATA（単独のウィンドウから）。戻り値は送り主に返す
pub fn on_copydata(lp: LPARAM) -> isize {
    let Some(text) = (unsafe { read_copydata(lp) }) else { return 0 };
    let parts: Vec<&str> = text.split('\t').collect();
    let num = |i: usize| parts.get(i).and_then(|v| v.parse::<i32>().ok());
    match parts.first().copied() {
        // フォルダーの表示を覚える（設定は本体だけが書く）
        Some("view") if parts.len() == 3 => {
            let (key, mode) = (parts[1].to_string(), parts[2].to_string());
            slint::Timer::single_shot(std::time::Duration::ZERO, move || crate::app::remember_view(key, mode));
            1
        }
        // インストーラーから: 終了する（トレイメニューの「終了」と同じ）
        Some("quit") => {
            slint::Timer::single_shot(std::time::Duration::ZERO, || {
                let _ = slint::quit_event_loop();
            });
            1
        }
        // 二重起動: 新しい単独のウィンドウを開く
        Some("new-window") => {
            slint::Timer::single_shot(std::time::Duration::ZERO, crate::app::open_new_window);
            1
        }
        // 見出しをドラッグ中。パネルの辺の画面端まで来たらパネルを開く
        Some("drag") => {
            if let (Some(x), Some(y)) = (num(1), num(2)) {
                if let Some(m) = crate::panel::edge_monitor_at(x, y) {
                    slint::Timer::single_shot(std::time::Duration::ZERO, move || crate::panel::show_on(m));
                }
            }
            0
        }
        // 見出しを離した。パネルの上で、ペインを増やせるならパネルのペインに戻す（1 を返すと送り主は閉じる）
        Some("drop") if parts.len() == 4 => {
            let (Some(x), Some(y)) = (num(1), num(2)) else { return 0 };
            let inside = crate::panel::is_visible() && crate::panel::rect().is_some_and(|r| x >= r.left && x < r.right && y >= r.top && y < r.bottom);
            if !inside || !crate::app::can_add_pane() {
                return 0;
            }
            let path = parts[3].to_string();
            slint::Timer::single_shot(std::time::Duration::ZERO, move || crate::app::attach_pane(path, x, y));
            1
        }
        _ => 0,
    }
}

unsafe fn read_copydata(lp: LPARAM) -> Option<String> {
    let cds = (lp.0 as *const COPYDATASTRUCT).as_ref()?;
    if cds.dwData != MAGIC || cds.lpData.is_null() {
        return None;
    }
    let bytes = std::slice::from_raw_parts(cds.lpData as *const u8, cds.cbData as usize);
    String::from_utf8(bytes.to_vec()).ok()
}

// ------------------------------------------------------------ 単独のウィンドウの側

/// 常駐している本体があれば、新しい単独のウィンドウを開くよう頼んで true（この起動は終える）
pub fn notify_running() -> bool {
    let host = crate::host::find_main();
    if host == 0 {
        return false;
    }
    send_to(host, "new-window");
    true
}

/// 常駐している本体があれば終了させ、プロセスが終わるまで待つ（最大 10 秒）
pub fn quit_running() {
    let host = crate::host::find_main();
    if host == 0 {
        return;
    }
    let mut pid = 0u32;
    unsafe {
        GetWindowThreadProcessId(HWND(host as *mut _), Some(&mut pid));
    }
    send_to(host, "quit");
    if pid == 0 {
        return;
    }
    unsafe {
        use windows::Win32::Foundation::CloseHandle;
        use windows::Win32::System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE};
        if let Ok(h) = OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            WaitForSingleObject(h, 10_000);
            let _ = CloseHandle(h);
        }
    }
}

/// 本体へ送る。届かなければ（本体が終了している等）0
fn send(text: &str) -> isize {
    send_to(OWNER.with(|o| o.get()), text)
}

fn send_to(owner: isize, text: &str) -> isize {
    if owner == 0 {
        return 0;
    }
    let cds = COPYDATASTRUCT { dwData: MAGIC, cbData: text.len() as u32, lpData: text.as_ptr() as *mut _ };
    let mut result = 0usize;
    unsafe {
        let r = SendMessageTimeoutW(
            HWND(owner as *mut _),
            WM_COPYDATA,
            WPARAM(0),
            LPARAM(&cds as *const _ as isize),
            SMTO_ABORTIFHUNG,
            2000,
            Some(&mut result),
        );
        if r.0 == 0 {
            return 0;
        }
    }
    result as isize
}

fn cursor() -> POINT {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    pt
}

/// フォルダーの表示を覚えるよう本体に頼む
pub fn remember_view(key: &str, mode: &str) {
    send(&format!("view\t{key}\t{mode}"));
}

/// 見出しをウィンドウの外へドラッグしている（本体は画面端でパネルを開く）
pub fn drag_moved() {
    let pt = cursor();
    send(&format!("drag\t{}\t{}", pt.x, pt.y));
}

/// 見出しをウィンドウの外で離した。本体がパネルのペインに戻したら true（このウィンドウを閉じる）
pub fn try_return(path: &str) -> bool {
    let pt = cursor();
    // 戻したあと本体がパネルを手前にできるよう許す（このウィンドウは閉じるので、手前が別のアプリへ移ってパネルが閉じないように）
    let owner = OWNER.with(|o| o.get());
    unsafe {
        use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
        let mut pid = 0u32;
        GetWindowThreadProcessId(HWND(owner as *mut _), Some(&mut pid));
        if pid != 0 {
            let _ = AllowSetForegroundWindow(pid);
        }
    }
    send(&format!("drop\t{}\t{}\t{path}", pt.x, pt.y)) == 1
}
