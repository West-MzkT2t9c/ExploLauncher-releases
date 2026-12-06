//! パネルの開閉（位置・大きさ・スライド）と、自動で閉じる判定（C# 版 SidePanelForm と同じ規則）。
//! すべてメインスレッド（Slint のイベントループ）で動く。
//!
//! - 位置と大きさ: 開くモニターの作業領域に貼り付ける。左右なら幅、上下なら高さを作業領域に対する割合で決める
//! - スライド: 開くときは画面外から、閉じるときは画面外へ。時間 0 ならアニメーションなし（ease-out）
//! - 自動で閉じる: 外側クリック／マウスがパネルから離れる／自動では閉じない。どれでも（自動で閉じない以外）
//!   他のアプリが手前に出たら閉じる
//! - 閉じない場面: 固定中、ボタン押下中（ドラッグ中）、右クリックメニュー・ドラッグの最中と直後 500ms

use crate::hooks;
use crate::monitor::{self, Monitor};
use crate::settings::{AppSettings, HideMode, PanelEdge};
use std::cell::RefCell;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetWindowRect, SetWindowPos, ShowWindow, WindowFromPoint, EVENT_SYSTEM_FOREGROUND, HWND_TOPMOST,
    SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WINEVENT_OUTOFCONTEXT,
};

/// ドラッグや右クリックメニューが終わった直後に、遅れて届くフォアグラウンド変化で閉じないための猶予
const GRACE: Duration = Duration::from_millis(500);
/// マウス離脱の判定間隔
const LEAVE_POLL: Duration = Duration::from_millis(100);
const SLIDE_INTERVAL: Duration = Duration::from_millis(10);
/// パネルの最小の大きさ（物理 px。C# 版 MinimumSize と同じ）
const MIN_WIDTH: i32 = 320;
const MIN_HEIGHT: i32 = 200;

#[derive(Clone, Debug)]
pub struct PanelConfig {
    pub edge: PanelEdge,
    pub width_percent: i32,
    pub height_percent: i32,
    pub open_ms: u64,
    pub close_ms: u64,
    pub hide_mode: HideMode,
    pub auto_hide_delay_ms: u64,
}

impl PanelConfig {
    pub fn from_settings(s: &AppSettings) -> Self {
        Self {
            edge: s.edge,
            width_percent: s.panel_width_percent.clamp(10, 100),
            height_percent: s.panel_height_percent.clamp(10, 100),
            open_ms: s.open_animation_ms.max(0) as u64,
            close_ms: s.close_animation_ms.max(0) as u64,
            hide_mode: s.hide_mode,
            auto_hide_delay_ms: s.auto_hide_delay_ms.max(0) as u64,
        }
    }
}

/// 開いたときの位置（final）と、画面外の位置（start）。C# 版 ComputeBounds と同じ
pub fn compute_bounds(work: RECT, cfg: &PanelConfig) -> (RECT, RECT) {
    let (ww, wh) = (work.right - work.left, work.bottom - work.top);
    let size = match cfg.edge {
        PanelEdge::Left | PanelEdge::Right => (ww * cfg.width_percent / 100).clamp(MIN_WIDTH.min(ww), ww),
        PanelEdge::Top | PanelEdge::Bottom => (wh * cfg.height_percent / 100).clamp(MIN_HEIGHT.min(wh), wh),
    };
    bounds_of(work, cfg.edge, size)
}

/// 辺と大きさ（左右なら幅、上下なら高さ。物理 px）から、開いたときの位置と画面外の位置
fn bounds_of(work: RECT, edge: PanelEdge, size: i32) -> (RECT, RECT) {
    match edge {
        PanelEdge::Left | PanelEdge::Right => {
            let w = size;
            if edge == PanelEdge::Right {
                (
                    RECT { left: work.right - w, top: work.top, right: work.right, bottom: work.bottom },
                    RECT { left: work.right, top: work.top, right: work.right + w, bottom: work.bottom },
                )
            } else {
                (
                    RECT { left: work.left, top: work.top, right: work.left + w, bottom: work.bottom },
                    RECT { left: work.left - w, top: work.top, right: work.left, bottom: work.bottom },
                )
            }
        }
        PanelEdge::Top | PanelEdge::Bottom => {
            let h = size;
            if edge == PanelEdge::Bottom {
                (
                    RECT { left: work.left, top: work.bottom - h, right: work.right, bottom: work.bottom },
                    RECT { left: work.left, top: work.bottom, right: work.right, bottom: work.bottom + h },
                )
            } else {
                (
                    RECT { left: work.left, top: work.top, right: work.right, bottom: work.top + h },
                    RECT { left: work.left, top: work.top - h, right: work.right, bottom: work.top },
                )
            }
        }
    }
}

/// 指定の矩形を、貼り付いている辺の外側へそのままずらした位置（閉じるときの行き先）
fn offscreen_of(r: RECT, edge: PanelEdge) -> RECT {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    match edge {
        PanelEdge::Right => RECT { left: r.right, right: r.right + w, ..r },
        PanelEdge::Left => RECT { left: r.left - w, right: r.left, ..r },
        PanelEdge::Top => RECT { top: r.top - h, bottom: r.top, ..r },
        PanelEdge::Bottom => RECT { top: r.bottom, bottom: r.bottom + h, ..r },
    }
}

struct Slide {
    from: RECT,
    to: RECT,
    started: Instant,
    duration: Duration,
    opening: bool,
}

struct State {
    hwnd: HWND,
    cfg: PanelConfig,
    visible: bool,
    pinned: bool,
    /// 右クリックメニュー・ドラッグの最中
    suppress: bool,
    grace_until: Option<Instant>,
    /// ファイル操作の最中と、終わった直後の猶予の期限（その間は、他のアプリが手前に出ても閉じない）
    file_op: bool,
    file_op_grace: Option<Instant>,
    slide: Option<Slide>,
    slide_timer: slint::Timer,
    leave_timer: slint::Timer,
    away: Duration,
    foreground_hook: Option<HWINEVENTHOOK>,
    /// 内側の境目をドラッグして大きさを変えている最中（作業領域と、カーソルから大きさへの補正）
    resizing: Option<(RECT, i32)>,
    on_visible: Box<dyn Fn(bool)>,
    on_pinned: Box<dyn Fn(bool)>,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

/// パネルのウィンドウと設定を渡して使えるようにする。on_visible はトリガーの出し入れ、on_pinned は固定ボタンの表示用
pub fn init(hwnd: isize, cfg: PanelConfig, on_visible: impl Fn(bool) + 'static, on_pinned: impl Fn(bool) + 'static) {
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            hwnd: HWND(hwnd as *mut _),
            cfg,
            visible: false,
            pinned: false,
            suppress: false,
            grace_until: None,
            file_op: false,
            file_op_grace: None,
            slide: None,
            slide_timer: slint::Timer::default(),
            leave_timer: slint::Timer::default(),
            away: Duration::ZERO,
            foreground_hook: None,
            resizing: None,
            on_visible: Box::new(on_visible),
            on_pinned: Box::new(on_pinned),
        })
    });
}

/// 設定を変える（設定画面から）。開いていれば、今のモニターで新しい辺・大きさに置き直す
pub fn set_config(cfg: PanelConfig) {
    let _ = with(|s| {
        s.cfg = cfg;
        if !s.visible || s.slide.is_some() {
            return;
        }
        let m = unsafe {
            windows::Win32::Graphics::Gdi::MonitorFromWindow(s.hwnd, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST)
        };
        if let Some(m) = monitor::info(m) {
            let (final_rect, _) = compute_bounds(m.work, &s.cfg);
            place(s.hwnd, final_rect, false);
        }
    });
}

/// パネルの内側の境目のドラッグで大きさを変える（phase: 0=押した、1=動かした、2=離した）。
/// 離したときに、作業領域に対する割合（15〜95）を返す（設定の PanelWidthPercent／PanelHeightPercent に入れる）
pub fn resize_drag(phase: i32) -> Option<i32> {
    with(|s| {
        if phase == 0 {
            s.resizing = None;
            if !s.visible || s.slide.is_some() {
                return None;
            }
            let m = unsafe {
                windows::Win32::Graphics::Gdi::MonitorFromWindow(s.hwnd, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONEAREST)
            };
            let work = monitor::info(m)?.work;
            let mut r = RECT::default();
            unsafe { GetWindowRect(s.hwnd, &mut r).ok()? };
            let size = if matches!(s.cfg.edge, PanelEdge::Left | PanelEdge::Right) { r.right - r.left } else { r.bottom - r.top };
            // 押した位置が境目の真上でなくても、大きさが飛ばないようにずれを覚えておく
            s.resizing = Some((work, size - size_at_cursor(work, s.cfg.edge)));
            return None;
        }
        let (work, offset) = s.resizing?;
        let total = if matches!(s.cfg.edge, PanelEdge::Left | PanelEdge::Right) {
            work.right - work.left
        } else {
            work.bottom - work.top
        };
        let min = if matches!(s.cfg.edge, PanelEdge::Left | PanelEdge::Right) { MIN_WIDTH } else { MIN_HEIGHT };
        // 設定画面のスライダーと同じ 15〜95%（最小の大きさは下回らない）
        let lo = (total * 15 / 100).max(min).min(total);
        let hi = (total * 95 / 100).max(lo);
        let size = (size_at_cursor(work, s.cfg.edge) + offset).clamp(lo, hi);
        // 離したときも置き直す（ウィンドウの大きさと保存する割合をそろえる）
        let (r, _) = bounds_of(work, s.cfg.edge, size);
        place(s.hwnd, r, false);
        if phase == 1 {
            return None;
        }
        s.resizing = None;
        let percent = ((size * 100 + total / 2) / total).clamp(15, 95);
        // 開き直したときにこの大きさになるよう、設定の値も今のうちに変えておく（置き直しはしない。割合の丸めで少しずれるため）
        if matches!(s.cfg.edge, PanelEdge::Left | PanelEdge::Right) {
            s.cfg.width_percent = percent;
        } else {
            s.cfg.height_percent = percent;
        }
        Some(percent)
    })
    .flatten()
}

/// カーソルの位置から決まる大きさ（貼り付いている辺からカーソルまでの距離）
fn size_at_cursor(work: RECT, edge: PanelEdge) -> i32 {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
    }
    match edge {
        PanelEdge::Right => work.right - pt.x,
        PanelEdge::Left => pt.x - work.left,
        PanelEdge::Top => pt.y - work.top,
        PanelEdge::Bottom => work.bottom - pt.y,
    }
}

/// パネルのウィンドウの矩形（物理ピクセル）
pub fn rect() -> Option<RECT> {
    let hwnd = with(|s| s.hwnd)?;
    let mut r = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut r).ok()? };
    Some(r)
}

/// (x, y)（物理ピクセル）がパネルを貼り付ける辺の画面端なら、そのモニター（閉じているときだけ）。
/// 切り離したウィンドウの見出しを画面端へドラッグしたときに開くため
pub fn edge_monitor_at(x: i32, y: i32) -> Option<Monitor> {
    let edge = with(|s| (!s.visible || s.slide.as_ref().is_some_and(|sl| !sl.opening)).then_some(s.cfg.edge)).flatten()?;
    let m = unsafe {
        windows::Win32::Graphics::Gdi::MonitorFromPoint(POINT { x, y }, windows::Win32::Graphics::Gdi::MONITOR_DEFAULTTONULL)
    };
    let m = monitor::info(m)?;
    let b = m.bounds;
    let at = match edge {
        PanelEdge::Right => x >= b.right - 2,
        PanelEdge::Left => x <= b.left + 1,
        PanelEdge::Top => y <= b.top + 1,
        PanelEdge::Bottom => y >= b.bottom - 2,
    };
    at.then_some(m)
}

pub fn is_visible() -> bool {
    with(|s| s.visible).unwrap_or(false)
}

/// 指定のモニターに開く（開いていれば何もしない）
pub fn show_on(m: Monitor) {
    let Some(opened) = with(|s| {
        let closing = s.slide.as_ref().is_some_and(|sl| !sl.opening);
        if s.visible && !closing {
            return false;
        }
        let (final_rect, start_rect) = compute_bounds(m.work, &s.cfg);
        let from = if s.cfg.open_ms > 0 { start_rect } else { final_rect };
        place(s.hwnd, from, true);
        s.visible = true;
        s.away = Duration::ZERO;
        if s.cfg.open_ms > 0 {
            s.slide = Some(Slide {
                from,
                to: final_rect,
                started: Instant::now(),
                duration: Duration::from_millis(s.cfg.open_ms),
                opening: true,
            });
            start_slide_timer(s);
        } else {
            s.slide = None;
            s.slide_timer.stop();
        }
        // 開くたびに固定は解除する（「今回だけ開いたままにする」ための一時的な指定）
        s.pinned = false;
        start_watch(s);
        true
    }) else {
        return;
    };
    if opened {
        notify(true);
    }
}

/// カーソルのあるモニターで開閉を切り替える（ホットキー・トレイアイコンのクリック用）。
/// 開いていれば閉じるだけで、閉じている途中なら何もしない（C# 版 Toggle と同じ）。
/// 閉じる途中で開き直すと、外側クリックで閉じ始めた直後のトレイのクリックで開き直してしまう
pub fn toggle_at_cursor() {
    if is_visible() {
        hide();
    } else {
        show_at_cursor();
    }
}

/// カーソルのあるモニターで開く（トレイメニューの「パネルを開く」用）
pub fn show_at_cursor() {
    if let Some(m) = monitor::at_cursor() {
        show_on(m);
    }
}

pub fn hide() {
    let Some(done) = with(|s| {
        if !s.visible || s.slide.as_ref().is_some_and(|sl| !sl.opening) {
            return None;
        }
        stop_watch(s);
        s.pinned = false;
        if s.cfg.close_ms == 0 {
            s.slide = None;
            s.slide_timer.stop();
            finish_hide(s);
            return Some(true);
        }
        let mut current = RECT::default();
        unsafe {
            let _ = GetWindowRect(s.hwnd, &mut current);
        }
        s.slide = Some(Slide {
            from: current,
            to: offscreen_of(current, s.cfg.edge),
            started: Instant::now(),
            duration: Duration::from_millis(s.cfg.close_ms),
            opening: false,
        });
        start_slide_timer(s);
        Some(false)
    })
    .flatten() else {
        return;
    };
    if done {
        notify(false);
    }
}

fn finish_hide(s: &mut State) {
    s.visible = false;
    // 閉じるスライド中に固定を外して見張りが再開していても、閉じたら必ず止める
    stop_watch(s);
    unsafe {
        let _ = ShowWindow(s.hwnd, SW_HIDE);
    }
}

/// 状態を借りていないところで、表示の変化を知らせる（トリガーの出し入れ・固定ボタンの表示）
fn notify(visible: bool) {
    let callbacks = STATE.with(|s| {
        s.borrow_mut().as_mut().map(|st| {
            (std::mem::replace(&mut st.on_visible, Box::new(|_| {})), std::mem::replace(&mut st.on_pinned, Box::new(|_| {})))
        })
    });
    if let Some((on_visible, on_pinned)) = callbacks {
        on_visible(visible);
        on_pinned(false);
        let _ = with(|st| {
            st.on_visible = on_visible;
            st.on_pinned = on_pinned;
        });
    }
}

fn place(hwnd: HWND, r: RECT, show: bool) {
    let flags = if show { SWP_NOACTIVATE | SWP_SHOWWINDOW } else { SWP_NOACTIVATE };
    unsafe {
        let _ = SetWindowPos(hwnd, Some(drag_image().unwrap_or(HWND_TOPMOST)), r.left, r.top, r.right - r.left, r.bottom - r.top, flags);
    }
}

/// ドラッグ中の項目の画像（シェルが出す最前面のウィンドウ）。ドラッグ中にパネルを開いたとき、これより上に置くと
/// 持っている項目の表示がパネルの裏に隠れるので、そのすぐ下に置く
fn drag_image() -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::{FindWindowW, IsWindowVisible};
    unsafe {
        let h = FindWindowW(windows::core::w!("SysDragImage"), None).ok()?;
        IsWindowVisible(h).as_bool().then_some(h)
    }
}

fn start_slide_timer(s: &mut State) {
    s.slide_timer.start(slint::TimerMode::Repeated, SLIDE_INTERVAL, slide_tick);
}

fn slide_tick() {
    let Some(finished_hiding) = with(|s| {
        let slide = s.slide.as_ref()?;
        let t = (slide.started.elapsed().as_secs_f64() / slide.duration.as_secs_f64().max(0.001)).min(1.0);
        let eased = 1.0 - (1.0 - t).powi(3);
        let lerp = |a: i32, b: i32| a + ((b - a) as f64 * eased).round() as i32;
        let r = RECT {
            left: lerp(slide.from.left, slide.to.left),
            top: lerp(slide.from.top, slide.to.top),
            right: lerp(slide.from.right, slide.to.right),
            bottom: lerp(slide.from.bottom, slide.to.bottom),
        };
        place(s.hwnd, r, false);
        if t < 1.0 {
            return Some(false);
        }
        let opening = slide.opening;
        s.slide = None;
        s.slide_timer.stop();
        if opening {
            Some(false)
        } else {
            finish_hide(s);
            Some(true)
        }
    })
    .flatten() else {
        return;
    };
    if finished_hiding {
        notify(false);
    }
}

// ------------------------------------------------------------ 自動で閉じる

fn start_watch(s: &mut State) {
    s.away = Duration::ZERO;
    if s.pinned {
        return;
    }
    let (click, leave) = match s.cfg.hide_mode {
        HideMode::Never => return,
        HideMode::MouseLeave => (false, true),
        HideMode::OutsideClick => (true, false),
        HideMode::OutsideClickOrMouseLeave => (true, true),
    };
    if leave {
        s.leave_timer.start(slint::TimerMode::Repeated, LEAVE_POLL, leave_tick);
    }
    if click {
        hooks::start_outside_click(on_outside_click);
    }
    if s.foreground_hook.is_none() {
        let hook = unsafe {
            SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(foreground_proc), 0, 0, WINEVENT_OUTOFCONTEXT)
        };
        if !hook.is_invalid() {
            s.foreground_hook = Some(hook);
        }
    }
}

fn stop_watch(s: &mut State) {
    s.leave_timer.stop();
    hooks::stop_outside_click();
    if let Some(h) = s.foreground_hook.take() {
        unsafe {
            let _ = UnhookWinEvent(h);
        }
    }
}

fn buttons_pressed() -> bool {
    unsafe {
        [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON].iter().any(|vk| (GetAsyncKeyState(vk.0 as i32) as u16 & 0x8000) != 0)
    }
}

/// いま自動で閉じてはいけない状態か
fn must_stay(s: &State) -> bool {
    !s.visible
        || s.pinned
        || s.suppress
        || s.slide.is_some()
        || s.grace_until.is_some_and(|t| Instant::now() < t)
        || buttons_pressed()
}

fn on_outside_click() {
    if with(|s| !must_stay(s)).unwrap_or(false) {
        hide();
    }
}

/// マウスがパネルから離れて一定時間たったら閉じる。矩形ではなくカーソル下のウィンドウで判定するので、
/// パネル外へはみ出した右クリックメニューの上は「外」にならない
fn leave_tick() {
    let close = with(|s| {
        if must_stay(s) {
            s.away = Duration::ZERO;
            return false;
        }
        let mut pt = POINT::default();
        unsafe {
            let _ = GetCursorPos(&mut pt);
        }
        if hooks::is_own_window(unsafe { WindowFromPoint(pt) }) {
            s.away = Duration::ZERO;
            return false;
        }
        s.away += LEAVE_POLL;
        s.away >= Duration::from_millis(s.cfg.auto_hide_delay_ms).max(LEAVE_POLL)
    })
    .unwrap_or(false);
    if close {
        hide();
    }
}

/// 他のアプリが手前に出たら閉じる。自プロセスのウィンドウ（パネル、右クリックメニュー等）は除く
unsafe extern "system" fn foreground_proc(
    _hook: HWINEVENTHOOK,
    _event: u32,
    hwnd: HWND,
    id_object: i32,
    _id_child: i32,
    _thread: u32,
    _time: u32,
) {
    const OBJID_WINDOW: i32 = 0;
    if id_object != OBJID_WINDOW || hwnd.0.is_null() || hooks::is_own_window(hwnd) {
        return;
    }
    // ファイル操作の進捗の画面が出て閉じると、手前が元のアプリ（ドラッグ元など）に戻る。それでは閉じない
    let file_op = |s: &State| s.file_op || s.file_op_grace.is_some_and(|t| Instant::now() < t);
    if with(|s| !must_stay(s) && !file_op(s)).unwrap_or(false) {
        hide();
    }
}

// ------------------------------------------------------------ 外から使う操作

/// ファイル操作の最中は true。進捗の画面が閉じて手前のアプリが変わっても、パネルを閉じない
pub fn set_file_op(on: bool) {
    let _ = with(|s| {
        s.file_op = on;
        if !on {
            s.file_op_grace = Some(Instant::now() + GRACE);
        }
    });
}

/// 固定（自動で閉じない）の切り替え。パネルの 📌 ボタンから呼ぶ
pub fn set_pinned(pinned: bool) {
    let _ = with(|s| {
        s.pinned = pinned;
        let closing = s.slide.as_ref().is_some_and(|sl| !sl.opening);
        if pinned {
            stop_watch(s);
        } else if s.visible && !closing {
            start_watch(s);
        }
    });
}

/// 右クリックメニューやドラッグの最中は true。false に戻したあとも少しの間は閉じない
pub fn set_suppress(on: bool) {
    let _ = with(|s| {
        s.suppress = on;
        if !on {
            s.grace_until = Some(Instant::now() + GRACE);
        }
    });
}

/// パネルが最小化された（Win+M 等）。閉じた扱いにして、元の大きさに戻したうえで隠す
/// （最小化のままだと、次に開くときに SetWindowPos で出しても最小化されたままになる）
pub fn minimized() {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, SetWindowPlacement, SW_SHOWNOACTIVATE, WINDOWPLACEMENT};
    let changed = with(|s| {
        if !unsafe { IsIconic(s.hwnd) }.as_bool() {
            return false;
        }
        let was_visible = s.visible;
        s.slide = None;
        s.slide_timer.stop();
        s.pinned = false;
        stop_watch(s);
        s.visible = false;
        unsafe {
            // 画面外に戻してから隠す（戻すときに一瞬見えないように）
            let wp = WINDOWPLACEMENT {
                length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
                showCmd: SW_SHOWNOACTIVATE.0 as u32,
                rcNormalPosition: RECT { left: -32000, top: -32000, right: -31000, bottom: -31000 },
                ..Default::default()
            };
            let _ = SetWindowPlacement(s.hwnd, &wp);
            let _ = ShowWindow(s.hwnd, SW_HIDE);
        }
        was_visible
    })
    .unwrap_or(false);
    if changed {
        notify(false);
    }
}

pub fn request_hide() {
    hide();
}

pub fn request_toggle() {
    toggle_at_cursor();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(edge: PanelEdge) -> PanelConfig {
        PanelConfig {
            edge,
            width_percent: 33,
            height_percent: 45,
            open_ms: 180,
            close_ms: 180,
            hide_mode: HideMode::OutsideClick,
            auto_hide_delay_ms: 600,
        }
    }

    #[test]
    fn bounds_follow_csharp_rules() {
        let work = RECT { left: 0, top: 0, right: 1920, bottom: 1040 };
        let (fin, start) = compute_bounds(work, &cfg(PanelEdge::Right));
        assert_eq!((fin.left, fin.right, fin.top, fin.bottom), (1920 - 633, 1920, 0, 1040));
        assert_eq!((start.left, start.right), (1920, 1920 + 633));
        let (fin, start) = compute_bounds(work, &cfg(PanelEdge::Top));
        assert_eq!((fin.top, fin.bottom, fin.left, fin.right), (0, 468, 0, 1920));
        assert_eq!((start.top, start.bottom), (-468, 0));
        let (fin, _) = compute_bounds(work, &cfg(PanelEdge::Left));
        assert_eq!((fin.left, fin.right), (0, 633));
        // 割合が小さすぎても最小幅は確保する
        let narrow = PanelConfig { width_percent: 10, ..cfg(PanelEdge::Right) };
        let (fin, _) = compute_bounds(work, &narrow);
        assert_eq!(fin.right - fin.left, MIN_WIDTH);
    }

    #[test]
    fn offscreen_moves_outward() {
        let r = RECT { left: 1287, top: 0, right: 1920, bottom: 1040 };
        let o = offscreen_of(r, PanelEdge::Right);
        assert_eq!((o.left, o.right), (1920, 2553));
        let b = RECT { left: 0, top: 572, right: 1920, bottom: 1040 };
        let o = offscreen_of(b, PanelEdge::Bottom);
        assert_eq!((o.top, o.bottom), (1040, 1508));
    }
}
