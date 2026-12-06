//! 画面端トリガー。モニターの辺に沿って細い半透明のウィンドウを置き、マウスが乗ったら薄く光らせる。
//! ホバーなら滞留時間の経過で、クリックなら押した時点で、パネルを開く（C# 版 EdgeTriggerWindow と同じ）。
//!
//! - 低レベルマウスフックを使わずに済むので、常時の負荷が小さい
//! - 不透明度 0 だとヒットテストされない環境があるため、1 未満は 1 に切り上げる
//! - その辺の先に別のモニターがつながっている画面には置かない（モニター間の移動で誤って開くため）
//! - すべてメインスレッド（Slint のイベントループ）で動く。ウィンドウのメッセージもそこで配られる
//! - ファイルをドラッグしたまま乗っても開く（ドロップ先として登録し、開き方の設定に関係なく滞留時間で開く。
//!   ドラッグ中はクリックできないため）。開いたパネルの一覧やお気に入り欄へ、そのままドロップできる

use crate::monitor::{self, Monitor};
use crate::settings::{AppSettings, PanelEdge, TriggerMode};
use std::cell::RefCell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, HBRUSH, HGDIOBJ, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Ole::{IDropTarget, IDropTarget_Impl, RegisterDragDrop, RevokeDragDrop, DROPEFFECT, DROPEFFECT_NONE};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::Foundation::POINTL;
use windows::Win32::System::Com::IDataObject;
use windows_core::{implement, Ref};
use windows::Win32::UI::Input::KeyboardAndMouse::{TrackMouseEvent, TME_LEAVE, TRACKMOUSEEVENT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, GetClassNameW, GetForegroundWindow, GetWindowRect, KillTimer,
    LoadCursorW, RegisterClassExW, IDC_ARROW, SetLayeredWindowAttributes, SetTimer, SetWindowPos, ShowWindow, HWND_TOPMOST, LWA_ALPHA,
    SWP_NOACTIVATE, SW_HIDE, SW_SHOWNOACTIVATE, WM_ERASEBKGND, WM_LBUTTONDOWN, WM_MOUSEACTIVATE, WM_MOUSEMOVE,
    WM_PAINT, WM_TIMER, WNDCLASSEXW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
};

const CLASS_NAME: PCWSTR = w!("ExploLauncherEdgeTrigger");
const DWELL_TIMER: usize = 1;
const WM_MOUSELEAVE: u32 = 0x02A3;
const MA_NOACTIVATE: isize = 3;

/// トリガーの設定（settings.json から作る）
#[derive(Clone, Debug, PartialEq)]
pub struct TriggerConfig {
    pub enabled: bool,
    pub edge: PanelEdge,
    pub mode: TriggerMode,
    pub dwell_ms: u32,
    pub thickness: i32,
    pub length_percent: i32,
    pub idle_alpha: u8,
    pub hover_alpha: u8,
    pub color: COLORREF,
    pub all_monitors: bool,
    pub suppress_on_full_screen: bool,
}

impl TriggerConfig {
    pub fn from_settings(s: &AppSettings) -> Self {
        // 色・光らせ方・不透明度はテーマで決まる
        let th = s.current_theme();
        let idle = th.trigger_idle_alpha.clamp(1, 255) as u8;
        Self {
            enabled: s.edge_trigger_enabled,
            edge: s.edge,
            mode: s.trigger_mode,
            dwell_ms: s.trigger_dwell_ms.max(1) as u32,
            thickness: s.trigger_thickness_px.clamp(1, 60),
            length_percent: s.trigger_length_percent.clamp(5, 100),
            idle_alpha: idle,
            // 「乗ったら光らせる」をやめているときは、乗っても不透明度を変えない
            hover_alpha: if th.trigger_highlight { th.trigger_hover_alpha.clamp(1, 255) as u8 } else { idle },
            color: parse_color(th.trigger_color()).unwrap_or(COLORREF(0x00B1_6300)),
            all_monitors: s.all_monitors,
            suppress_on_full_screen: s.suppress_on_full_screen,
        }
    }
}

/// "#RRGGBB" → COLORREF（0x00BBGGRR）
pub fn parse_color(s: &str) -> Option<COLORREF> {
    let hex = s.trim().strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(hex, 16).ok()?;
    let (r, g, b) = ((v >> 16) & 0xFF, (v >> 8) & 0xFF, v & 0xFF);
    Some(COLORREF(r | (g << 8) | (b << 16)))
}

/// 辺に沿って中央寄せの細長い領域（C# 版 CalculateBounds と同じ）
pub fn bounds_for(work: RECT, cfg: &TriggerConfig) -> RECT {
    let (w, h) = (work.right - work.left, work.bottom - work.top);
    match cfg.edge {
        PanelEdge::Left | PanelEdge::Right => {
            let len = (h * cfg.length_percent / 100).clamp(40.min(h), h);
            let top = work.top + (h - len) / 2;
            let x = if cfg.edge == PanelEdge::Left { work.left } else { work.right - cfg.thickness };
            RECT { left: x, top, right: x + cfg.thickness, bottom: top + len }
        }
        PanelEdge::Top | PanelEdge::Bottom => {
            let len = (w * cfg.length_percent / 100).clamp(40.min(w), w);
            let left = work.left + (w - len) / 2;
            let y = if cfg.edge == PanelEdge::Top { work.top } else { work.bottom - cfg.thickness };
            RECT { left, top: y, right: left + len, bottom: y + cfg.thickness }
        }
    }
}

struct Trigger {
    hwnd: HWND,
    monitor: Monitor,
    rect: RECT,
    tracking: bool,
    brush: HBRUSH,
}

#[derive(Default)]
struct State {
    triggers: Vec<Trigger>,
    config: Option<TriggerConfig>,
    armed: bool,
    on_trigger: Option<Box<dyn Fn(Monitor)>>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State { armed: true, ..Default::default() });
}

/// トリガーが働いたときの処理（パネルを開く）を登録する
pub fn set_handler(f: impl Fn(Monitor) + 'static) {
    STATE.with(|s| s.borrow_mut().on_trigger = Some(Box::new(f)));
}

/// 設定に従ってトリガーを置き直す。置けた数を返す
pub fn rebuild(cfg: TriggerConfig) -> usize {
    destroy_all();
    let mut created = Vec::new();
    if cfg.enabled {
        register_class();
        let all = monitor::all();
        for m in all.iter().filter(|m| cfg.all_monitors || m.primary) {
            if !monitor::edge_is_free(m, cfg.edge, &all) {
                continue;
            }
            if let Some(t) = create(m, &cfg) {
                created.push(t);
            }
        }
    }
    let n = created.len();
    let armed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.triggers = created;
        s.config = Some(cfg);
        s.armed
    });
    // 作り直した直後は表示されているので、パネル表示中・一時停止中なら隠し直す
    arm(armed);
    n
}

/// パネル表示中・一時停止中はトリガーを隠して黙らせる
pub fn arm(armed: bool) {
    // ShowWindow 等の中から同じウィンドウ処理（wndproc）が呼ばれることがあるので、状態を借りたまま Win32 を呼ばない
    let (targets, idle) = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.armed = armed;
        for t in s.triggers.iter_mut() {
            t.tracking = false;
        }
        let idle = s.config.as_ref().map(|c| c.idle_alpha).unwrap_or(1);
        (s.triggers.iter().map(|t| (t.hwnd, t.rect)).collect::<Vec<_>>(), idle)
    });
    for (hwnd, r) in targets {
        unsafe {
            let _ = KillTimer(Some(hwnd), DWELL_TIMER);
            if armed {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), idle, LWA_ALPHA);
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                // 他の最前面ウィンドウ（タスクバー等）に隠れないよう、表示のたびに当て直す
                let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), r.left, r.top, r.right - r.left, r.bottom - r.top, SWP_NOACTIVATE);
            } else {
                let _ = ShowWindow(hwnd, SW_HIDE);
            }
        }
    }
}

fn destroy_all() {
    let old = STATE.with(|s| std::mem::take(&mut s.borrow_mut().triggers));
    for t in old {
        unsafe {
            let _ = RevokeDragDrop(t.hwnd);
            let _ = DestroyWindow(t.hwnd);
            let _ = DeleteObject(HGDIOBJ(t.brush.0));
        }
    }
}

fn register_class() {
    thread_local!(static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
    if REGISTERED.with(|r| r.replace(true)) {
        return;
    }
    unsafe {
        let hinstance = GetModuleHandleW(None).unwrap_or_default();
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            // 細いトリガーの上で、直前のカーソル（リサイズの矢印など）が残らないようにする
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);
    }
}

fn create(m: &Monitor, cfg: &TriggerConfig) -> Option<Trigger> {
    let r = bounds_for(m.work, cfg);
    unsafe {
        let hinstance = GetModuleHandleW(None).ok()?;
        let hwnd = CreateWindowExW(
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST | WS_EX_LAYERED,
            CLASS_NAME,
            w!("ExploLauncher Edge Trigger"),
            WS_POPUP,
            r.left,
            r.top,
            r.right - r.left,
            r.bottom - r.top,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .ok()?;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), cfg.idle_alpha, LWA_ALPHA);
        let target: IDropTarget = DragOpener { hwnd }.into();
        let _ = RegisterDragDrop(hwnd, &target);
        Some(Trigger { hwnd, monitor: *m, rect: r, tracking: false, brush: CreateSolidBrush(cfg.color) })
    }
}

/// 手前のウィンドウがそのモニター全体を覆っているか（全画面のゲームや動画）。デスクトップとタスクバーは除く
fn foreground_is_full_screen(m: &Monitor) -> bool {
    unsafe {
        let fg = GetForegroundWindow();
        if fg.0.is_null() {
            return false;
        }
        let mut buf = [0u16; 64];
        let n = GetClassNameW(fg, &mut buf) as usize;
        let class = String::from_utf16_lossy(&buf[..n]);
        if matches!(class.as_str(), "WorkerW" | "Progman" | "Shell_TrayWnd") {
            return false;
        }
        let mut r = RECT::default();
        if GetWindowRect(fg, &mut r).is_err() {
            return false;
        }
        let b = m.bounds;
        r.left <= b.left && r.top <= b.top && r.right >= b.right && r.bottom >= b.bottom
    }
}

fn fire(hwnd: HWND) {
    let target = STATE.with(|s| {
        let s = s.try_borrow().ok()?;
        let m = s.triggers.iter().find(|t| t.hwnd == hwnd)?.monitor;
        let suppress = s.config.as_ref().is_some_and(|c| c.suppress_on_full_screen);
        Some((m, suppress))
    });
    let Some((m, suppress)) = target else { return };
    if suppress && foreground_is_full_screen(&m) {
        return;
    }
    // ハンドラーの中でトリガーを隠す（arm）ので、状態を借りたまま呼ばない
    let handler = STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.on_trigger.take()));
    if let Some(h) = handler {
        h(m);
        STATE.with(|s| {
            if let Ok(mut s) = s.try_borrow_mut() {
                if s.on_trigger.is_none() {
                    s.on_trigger = Some(h);
                }
            }
        });
    }
}

/// 光らせ始める（乗った瞬間）。滞留で開くなら、そのタイマーも仕掛ける
fn start_hover(hwnd: HWND, dwell_always: bool) {
    // 状態は短く借りるだけにし、Win32 の呼び出しは借用を外してから行う
    let start = STATE.with(|s| {
        let mut s = s.try_borrow_mut().ok()?;
        let (hover, mode, dwell) = s.config.as_ref().map(|c| (c.hover_alpha, c.mode, c.dwell_ms))?;
        let t = s.triggers.iter_mut().find(|t| t.hwnd == hwnd)?;
        if t.tracking {
            return None;
        }
        t.tracking = true;
        Some((hover, mode, dwell))
    });
    if let Some((hover, mode, dwell)) = start {
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), hover, LWA_ALPHA);
            if dwell_always || mode == TriggerMode::Hover {
                SetTimer(Some(hwnd), DWELL_TIMER, dwell, None);
            }
        }
    }
}

/// 光らせるのをやめ、滞留のタイマーを止める
fn end_hover(hwnd: HWND) {
    let idle = STATE.with(|s| {
        let mut s = s.try_borrow_mut().ok()?;
        let idle = s.config.as_ref().map(|c| c.idle_alpha).unwrap_or(1);
        let t = s.triggers.iter_mut().find(|t| t.hwnd == hwnd)?;
        t.tracking = false;
        Some(idle)
    });
    if let Some(idle) = idle {
        unsafe {
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), idle, LWA_ALPHA);
            let _ = KillTimer(Some(hwnd), DWELL_TIMER);
        }
    }
}

/// ファイルをドラッグしたまま乗ったら開く。ここにはドロップさせない（開いたパネルへドロップする）
#[implement(IDropTarget)]
struct DragOpener {
    hwnd: HWND,
}

impl IDropTarget_Impl for DragOpener_Impl {
    fn DragEnter(&self, _d: Ref<IDataObject>, _k: MODIFIERKEYS_FLAGS, _pt: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        unsafe { *effect = DROPEFFECT_NONE };
        start_hover(self.hwnd, true);
        Ok(())
    }
    fn DragOver(&self, _k: MODIFIERKEYS_FLAGS, _pt: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        unsafe { *effect = DROPEFFECT_NONE };
        Ok(())
    }
    fn DragLeave(&self) -> windows_core::Result<()> {
        end_hover(self.hwnd);
        Ok(())
    }
    fn Drop(&self, _d: Ref<IDataObject>, _k: MODIFIERKEYS_FLAGS, _pt: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        unsafe { *effect = DROPEFFECT_NONE };
        end_hover(self.hwnd);
        Ok(())
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_MOUSEMOVE => {
            let was = STATE.with(|s| s.try_borrow().ok().and_then(|s| s.triggers.iter().find(|t| t.hwnd == hwnd).map(|t| t.tracking)));
            if was == Some(false) {
                // 光らせるのは開き方に関係なく、乗った瞬間
                start_hover(hwnd, false);
                let mut tme = TRACKMOUSEEVENT {
                    cbSize: std::mem::size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: hwnd,
                    dwHoverTime: 0,
                };
                let _ = TrackMouseEvent(&mut tme);
            }
            LRESULT(0)
        }
        WM_MOUSELEAVE => {
            end_hover(hwnd);
            LRESULT(0)
        }
        WM_TIMER if wp.0 == DWELL_TIMER => {
            let _ = KillTimer(Some(hwnd), DWELL_TIMER);
            fire(hwnd);
            LRESULT(0)
        }
        WM_LBUTTONDOWN => {
            let click = STATE.with(|s| s.try_borrow().ok().is_some_and(|s| s.config.as_ref().is_some_and(|c| c.mode == TriggerMode::Click)));
            if click {
                fire(hwnd);
            }
            LRESULT(0)
        }
        // クリックされても他のウィンドウからフォーカスを奪わない
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE),
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let brush = STATE.with(|s| s.try_borrow().ok().and_then(|s| s.triggers.iter().find(|t| t.hwnd == hwnd).map(|t| t.brush)));
            let mut ps = PAINTSTRUCT::default();
            let hdc = BeginPaint(hwnd, &mut ps);
            if let Some(b) = brush {
                FillRect(hdc, &ps.rcPaint, b);
            }
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(edge: PanelEdge) -> TriggerConfig {
        TriggerConfig {
            enabled: true,
            edge,
            mode: TriggerMode::Hover,
            dwell_ms: 250,
            thickness: 3,
            length_percent: 60,
            idle_alpha: 1,
            hover_alpha: 50,
            color: COLORREF(0),
            all_monitors: false,
            suppress_on_full_screen: true,
        }
    }

    #[test]
    fn bounds_follow_csharp_rules() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let r = bounds_for(work, &cfg(PanelEdge::Right));
        assert_eq!((r.left, r.right), (1917, 1920));
        assert_eq!(r.bottom - r.top, 624); // 1040 の 60%
        assert_eq!(r.top, (1040 - 624) / 2);
        let t = bounds_for(work, &cfg(PanelEdge::Top));
        assert_eq!((t.top, t.bottom), (0, 3));
        assert_eq!(t.right - t.left, 1152); // 1920 の 60%
    }

    #[test]
    fn parses_colors() {
        assert_eq!(parse_color("#0063B1"), Some(COLORREF(0x00B1_6300)));
        assert_eq!(parse_color("#ff0000"), Some(COLORREF(0x0000_00FF)));
        assert_eq!(parse_color("0063B1"), None);
        assert_eq!(parse_color("#12345"), None);
    }
}
