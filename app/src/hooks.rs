//! 「パネルの外がクリックされた」の検知（C# 版 OutsideClickWatcher と同じ）。
//!
//! フォアグラウンドの変化だけでは、すでに手前にあるウィンドウやデスクトップのクリックを拾えないため、
//! 低レベルマウスフックでクリックそのものを見張る。フックはパネルを開いている間だけ仕掛ける。
//! フックは仕掛けたスレッドで呼ばれ、そのスレッドが詰まるとマウス全体がカクつくので、専用スレッドで回す。
//! 判定はボタンを離した瞬間に行う（押した瞬間だと「ボタン押下中は閉じない」判定に毎回かかるため）。

use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc;
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentProcessId, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetAncestor, GetMessageW, GetWindowThreadProcessId, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WindowFromPoint, GA_ROOT, MSG, MSLLHOOKSTRUCT,
    WH_MOUSE_LL, WM_LBUTTONUP, WM_MBUTTONUP, WM_NCLBUTTONUP, WM_QUIT, WM_RBUTTONUP,
};

/// フック用スレッドの ID（0 は止まっている）
static THREAD_ID: AtomicU32 = AtomicU32::new(0);

/// そのウィンドウが自プロセスのものか（パネル本体、右クリックメニュー、トリガー等）
pub fn is_own_window(hwnd: HWND) -> bool {
    if hwnd.0.is_null() {
        return false;
    }
    unsafe {
        let root = GetAncestor(hwnd, GA_ROOT);
        let mut pid = 0u32;
        GetWindowThreadProcessId(if root.0.is_null() { hwnd } else { root }, Some(&mut pid));
        pid == GetCurrentProcessId()
    }
}

/// 外側クリックの見張りを始める。検知したらメインスレッドで on_outside() を呼ぶ
pub fn start_outside_click(on_outside: fn()) {
    if THREAD_ID.load(Ordering::SeqCst) != 0 {
        return;
    }
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || unsafe {
        HANDLER.with(|h| h.set(Some(on_outside)));
        let hinstance = GetModuleHandleW(None).ok();
        let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), hinstance.map(|h| h.into()), 0).ok();
        let _ = tx.send(GetCurrentThreadId());
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if let Some(h) = hook {
            let _ = UnhookWindowsHookEx(h);
        }
    });
    // フックが仕掛かる前に止められても、スレッド ID が分からなくならないよう待つ
    if let Ok(id) = rx.recv() {
        THREAD_ID.store(id, Ordering::SeqCst);
    }
}

pub fn stop_outside_click() {
    let id = THREAD_ID.swap(0, Ordering::SeqCst);
    if id != 0 {
        unsafe {
            let _ = PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0));
        }
    }
}

thread_local! {
    static HANDLER: std::cell::Cell<Option<fn()>> = const { std::cell::Cell::new(None) };
}

unsafe extern "system" fn mouse_proc(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // フックの中では判定だけして、すぐ次へ渡す（重い処理をすると入力全体が詰まる）
    if code >= 0 && matches!(wp.0 as u32, WM_LBUTTONUP | WM_RBUTTONUP | WM_MBUTTONUP | WM_NCLBUTTONUP) {
        let data = &*(lp.0 as *const MSLLHOOKSTRUCT);
        let target = WindowFromPoint(data.pt);
        if !is_own_window(target) {
            if let Some(f) = HANDLER.with(|h| h.get()) {
                let _ = slint::invoke_from_event_loop(f);
            }
        }
    }
    CallNextHookEx(None, code, wp, lp)
}
