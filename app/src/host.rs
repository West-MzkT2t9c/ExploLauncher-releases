//! 画面に出さない受け皿のウィンドウ。グローバルホットキー（WM_HOTKEY）と、
//! モニター構成・解像度の変化（WM_DISPLAYCHANGE）を受け取る。パネルの表示に関係なく常に働く。
//! メインスレッドで作るので、メッセージは Slint のイベントループで配られる。

use crate::hotkey;
use std::cell::RefCell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, KillTimer, RegisterClassExW, SetTimer, WINDOW_EX_STYLE, WM_DISPLAYCHANGE,
    WM_COPYDATA, WM_HOTKEY, WM_SETTINGCHANGE, WM_TIMER, WNDCLASSEXW, WS_POPUP,
};

const CLASS_NAME: PCWSTR = w!("ExploLauncherHost");
/// モニター構成の変化は続けて届くので、落ち着いてから 1 回だけ処理する
const DISPLAY_TIMER: usize = 1;
const DISPLAY_SETTLE_MS: u32 = 500;
/// OS の配色の変化のあと、アクセント色を入れ直すまでの待ち
const ACCENT_TIMER: usize = 2;
const ACCENT_SETTLE_MS: u32 = 300;
/// DWM の色（アクセント色）が変わった（windows クレートの機能フラグに依らないよう値で持つ）
const WM_DWMCOLORIZATIONCOLORCHANGED: u32 = 0x0320;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hotkey {
    /// パネルの開閉
    Toggle = 1,
    /// ランチャーの一時停止／再開
    Pause = 2,
    /// パネルの固定／解除（パネルを開いている間だけ登録する）
    Pin = 3,
    /// 新しいペインを開く（閉じていればパネルを開いてから）
    NewPane = 4,
    /// 新しい単独のウィンドウを開く
    NewWindow = 5,
}

/// 本体の受け皿のウィンドウの名前（二重起動のときに探す。単独のウィンドウの受け皿とは名前で分ける）
const MAIN_TITLE: PCWSTR = w!("ExploLauncher Host");
const DETACHED_TITLE: PCWSTR = w!("ExploLauncher Detached Host");

/// 常駐している本体の受け皿のウィンドウ（無ければ 0）
pub fn find_main() -> isize {
    use windows::Win32::UI::WindowsAndMessaging::FindWindowW;
    unsafe { FindWindowW(CLASS_NAME, MAIN_TITLE).map_or(0, |h| h.0 as isize) }
}

#[derive(Default)]
struct State {
    hwnd: Option<HWND>,
    on_hotkey: Option<Box<dyn Fn(Hotkey)>>,
    on_display_changed: Option<Box<dyn Fn()>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

/// main は本体か（単独のウィンドウなら false）
pub fn init(main: bool, on_hotkey: impl Fn(Hotkey) + 'static, on_display_changed: impl Fn() + 'static) {
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        // WM_DISPLAYCHANGE はトップレベルウィンドウに届く（メッセージ専用ウィンドウには届かない）ので、
        // 表示しないトップレベルウィンドウにする
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS_NAME,
            if main { MAIN_TITLE } else { DETACHED_TITLE },
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .ok();
        STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.hwnd = hwnd;
            s.on_hotkey = Some(Box::new(on_hotkey));
            s.on_display_changed = Some(Box::new(on_display_changed));
        });
    }
}

/// 受け皿のウィンドウ（単独のウィンドウからのやり取りの宛先。作れていなければ 0）
pub fn hwnd() -> isize {
    STATE.with(|s| s.borrow().hwnd.map_or(0, |h| h.0 as isize))
}

/// ホットキーを登録し直す。空文字なら解除だけ。失敗したら理由を返す
pub fn set_hotkey(which: Hotkey, text: &str) -> Result<(), String> {
    let Some(hwnd) = STATE.with(|s| s.borrow().hwnd) else { return Err("内部のウィンドウを作れませんでした".into()) };
    unsafe {
        let _ = UnregisterHotKey(Some(hwnd), which as i32);
    }
    if text.trim().is_empty() {
        return Ok(());
    }
    let (mods, vk) = hotkey::parse(text).ok_or_else(|| format!("{text}: キーの指定を解釈できませんでした"))?;
    unsafe { RegisterHotKey(Some(hwnd), which as i32, HOT_KEY_MODIFIERS(mods | hotkey::MOD_NOREPEAT), vk) }
        .map_err(|_| format!("{text}: 他のアプリが既に使用している可能性があります"))
}

fn call_hotkey(which: Hotkey) {
    let f = STATE.with(|s| s.borrow_mut().on_hotkey.take());
    if let Some(f) = f {
        f(which);
        STATE.with(|s| s.borrow_mut().on_hotkey = Some(f));
    }
}

fn call_display_changed() {
    let f = STATE.with(|s| s.borrow_mut().on_display_changed.take());
    if let Some(f) = f {
        f();
        STATE.with(|s| s.borrow_mut().on_display_changed = Some(f));
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_HOTKEY => {
            match wp.0 {
                1 => call_hotkey(Hotkey::Toggle),
                2 => call_hotkey(Hotkey::Pause),
                3 => call_hotkey(Hotkey::Pin),
                4 => call_hotkey(Hotkey::NewPane),
                5 => call_hotkey(Hotkey::NewWindow),
                _ => {}
            }
            LRESULT(0)
        }
        // 単独のウィンドウ（切り離したペイン）から
        WM_COPYDATA => LRESULT(crate::detach::on_copydata(lp)),
        WM_DISPLAYCHANGE => {
            SetTimer(Some(hwnd), DISPLAY_TIMER, DISPLAY_SETTLE_MS, None);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == DISPLAY_TIMER => {
            let _ = KillTimer(Some(hwnd), DISPLAY_TIMER);
            call_display_changed();
            LRESULT(0)
        }
        // OS の配色・アクセント色が変わった。Slint が OS のアクセント色に戻すので、そのあとで指定の色を入れ直す
        WM_SETTINGCHANGE | WM_DWMCOLORIZATIONCOLORCHANGED => {
            SetTimer(Some(hwnd), ACCENT_TIMER, ACCENT_SETTLE_MS, None);
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_TIMER if wp.0 == ACCENT_TIMER => {
            let _ = KillTimer(Some(hwnd), ACCENT_TIMER);
            crate::reapply_accent();
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
