//! ファイルピッカー拡張（Win32 側）。開く／保存のダイアログを見張り、ダイアログが手前にある間だけ、
//! 横に一覧のウィンドウを出す。一覧の行を押すと、ダイアログの参照先をそのフォルダーへ移す（C# 版 Picker/ と同じ方法）。
//!
//! - 見つけ方: WinEvent（作成・表示・破棄、手前のウィンドウの変化）。クラス `#32770` で、子にシェルのビュー
//!   （`DUIViewWndClassName` か `SHELLDLL_DefView`）とファイル名の `Edit` があるもの。子は作られた直後には
//!   揃っていないので、150ms おきに 12 回まで調べ直す
//! - 移し方: ファイル名の欄にパスを書いて OK を押した扱いにする（`WM_SETTEXT`、`WM_COMMAND` IDOK）。
//!   保存のダイアログは移るとファイル名が消えるので、600ms 後に元の名前を書き戻す
//! - 他のプロセスの欄は `GetWindowText` では読めないので `SendMessageTimeout` を使う。管理者権限のアプリ（UIPI）は書けない
//! - WinEvent の手続きの中では処理せず、Timer の 0 秒後に回す（SendMessageTimeout の待ちの間にも届くため）
//! - 一覧のウィンドウは WS_EX_NOACTIVATE。押してもダイアログからフォーカスを奪わない

use crate::hooks;
use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;
use windows::core::BOOL;
use windows::Win32::Foundation::{HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{MonitorFromRect, MONITOR_DEFAULTTONEAREST};
use windows::Win32::UI::Accessibility::{SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK};
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumChildWindows, EnumWindows, GetAncestor, GetClassNameW, GetDlgCtrlID, GetDlgItem, GetForegroundWindow, GetParent,
    GetWindowRect, GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, PostMessageW, SendMessageTimeoutW,
    SetWindowPos, ShowWindow, EVENT_OBJECT_CREATE, EVENT_OBJECT_DESTROY, EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_SHOW,
    EVENT_SYSTEM_FOREGROUND, GA_ROOT, HWND_TOPMOST, SMTO_ABORTIFHUNG, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE,
    WINEVENT_OUTOFCONTEXT, WM_COMMAND, WM_GETTEXT, WM_SETTEXT,
};

/// 一覧の幅（96 DPI のときの px）とダイアログとの間
const WIDTH: i32 = 260;
const GAP: i32 = 6;
/// 子が揃うのを待つ間隔と回数
const PROBE_INTERVAL: Duration = Duration::from_millis(150);
const PROBE_TRIES: u32 = 12;
const MAX_CANDIDATES: usize = 8;
/// 移ったあと、元のファイル名を書き戻すまで
const RESTORE_DELAY: Duration = Duration::from_millis(600);
/// 付いている間に、ダイアログが手前かを確かめ直す間隔（通知の届く順番で出しそびれる・隠しそびれることがあるため）
const POLL_INTERVAL: Duration = Duration::from_millis(300);
/// 他のプロセスへ送るメッセージの待ち時間
const SEND_TIMEOUT_MS: u32 = 1500;
const IDOK: i32 = 1;
const OBJID_WINDOW: i32 = 0;
const CHILDID_SELF: i32 = 0;

struct State {
    /// 一覧のウィンドウ
    win: HWND,
    /// 一覧を作り直す（付いたとき、ダイアログが手前に来たとき）
    on_refresh: Rc<dyn Fn()>,
    hooks: Vec<HWINEVENTHOOK>,
    /// 付いているダイアログ（ルート）と、その位置の変化の見張り
    dialog: Option<HWND>,
    loc_hook: Option<HWINEVENTHOOK>,
    /// 一覧を出しているか
    shown: bool,
    /// × で隠した（次に別のダイアログへ付くまで出さない）
    closed: bool,
    /// 調べ直している候補と回数（子が揃うのを待つ間に、ほかの #32770（確認の画面など）が出ても取り違えないよう複数持つ）
    candidates: Vec<(HWND, u32)>,
    probe_timer: slint::Timer,
    restore_timer: slint::Timer,
    poll_timer: slint::Timer,
}

thread_local! {
    static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut State) -> R) -> Option<R> {
    STATE.with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.as_mut().map(f)))
}

/// 見張りを始める。win は一覧のウィンドウ（作ったあと隠しておく）
pub fn start(win: isize, on_refresh: impl Fn() + 'static) {
    stop();
    let mut hooks = Vec::new();
    unsafe {
        // 作成〜表示（間に破棄も入る）と、手前のウィンドウの変化
        for (from, to) in [(EVENT_OBJECT_CREATE, EVENT_OBJECT_SHOW), (EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND)] {
            let h = SetWinEventHook(from, to, None, Some(event_proc), 0, 0, WINEVENT_OUTOFCONTEXT);
            if !h.is_invalid() {
                hooks.push(h);
            }
        }
    }
    STATE.with(|s| {
        *s.borrow_mut() = Some(State {
            win: HWND(win as *mut _),
            on_refresh: Rc::new(on_refresh),
            hooks,
            dialog: None,
            loc_hook: None,
            shown: false,
            closed: false,
            candidates: Vec::new(),
            probe_timer: slint::Timer::default(),
            restore_timer: slint::Timer::default(),
            poll_timer: slint::Timer::default(),
        })
    });
    // すでに開いているダイアログ
    if let Some(d) = find_open_dialog() {
        attach(d);
    }
}

/// 見張りをやめて、一覧を隠す
pub fn stop() {
    let Some(s) = STATE.with(|s| s.borrow_mut().take()) else { return };
    unsafe {
        for h in s.hooks.iter().chain(s.loc_hook.iter()) {
            let _ = UnhookWinEvent(*h);
        }
        let _ = ShowWindow(s.win, SW_HIDE);
    }
}

pub fn is_running() -> bool {
    STATE.with(|s| s.borrow().is_some())
}

/// × で隠す（ダイアログが手前に戻っても出さない。次のダイアログで出す）
pub fn close_by_user() {
    let _ = with(|s| s.closed = true);
    hide();
}

/// 付いているダイアログの参照先を path へ移す。書けなかったときは理由を返す
pub fn navigate(path: &str) -> Result<(), String> {
    let Some(dialog) = with(|s| s.dialog).flatten() else { return Err("ダイアログが見つかりません".into()) };
    if !alive(dialog) {
        detach();
        return Err("ダイアログが閉じられました".into());
    }
    // 一覧を作ったあとでフォルダーが無くなっていると、保存のダイアログはそのパスの名前で保存して閉じてしまう
    if !is_remote(path) && !std::path::Path::new(path).is_dir() {
        return Err("フォルダーが見つかりません（移動か削除された可能性があります）".into());
    }
    let Some(edit) = find_edit(dialog) else { return Err("ファイル名の欄が見つかりません".into()) };
    let old = read_text(edit).unwrap_or_default();
    if !write_text(edit, path) {
        return Err("このダイアログは操作できません（管理者権限で動いているアプリなど）".into());
    }
    unsafe {
        let ok = GetDlgItem(Some(dialog), IDOK).ok();
        let lp = ok.map(|h| LPARAM(h.0 as isize)).unwrap_or(LPARAM(0));
        // MAKEWPARAM(IDOK, BN_CLICKED=0)
        let _ = PostMessageW(Some(dialog), WM_COMMAND, WPARAM(IDOK as usize), lp);
    }
    // 移るとファイル名が消える（保存のとき）ので書き戻す。元が空か、フォルダーの絶対パスなら空にする
    // （名前だけのときに調べると、このアプリのカレントフォルダーで判定してしまう。ネットワーク上は調べない）
    let folder = is_absolute(&old) && !is_remote(&old) && std::path::Path::new(&old).is_dir();
    let restore = if old.is_empty() || folder { String::new() } else { old };
    let _ = with(|s| {
        s.restore_timer.start(slint::TimerMode::SingleShot, RESTORE_DELAY, move || {
            if let Some(d) = with(|s| s.dialog).flatten() {
                if d == dialog && alive(d) {
                    if let Some(e) = find_edit(d) {
                        write_text(e, &restore);
                    }
                }
            }
        })
    });
    Ok(())
}

/// ネットワーク上のパス（UNC、ネットワークドライブ）。存在の確認は相手しだいで長く止まるので、調べずに扱う
pub fn is_remote(path: &str) -> bool {
    use windows::core::PCWSTR;
    use windows::Win32::Storage::FileSystem::GetDriveTypeW;
    const DRIVE_REMOTE: u32 = 4;
    if path.starts_with(r"\\") {
        return true;
    }
    let b = path.as_bytes();
    if b.len() < 2 || b[1] != b':' {
        return false;
    }
    let root: Vec<u16> = format!("{}:\\", &path[..1]).encode_utf16().chain(std::iter::once(0)).collect();
    unsafe { GetDriveTypeW(PCWSTR(root.as_ptr())) == DRIVE_REMOTE }
}

fn is_absolute(path: &str) -> bool {
    let b = path.as_bytes();
    path.starts_with(r"\\") || (b.len() >= 3 && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/'))
}

// ------------------------------------------------------------ イベント

unsafe extern "system" fn event_proc(
    _hook: HWINEVENTHOOK,
    event: u32,
    hwnd: HWND,
    id_object: i32,
    id_child: i32,
    _thread: u32,
    _time: u32,
) {
    if id_object != OBJID_WINDOW || id_child != CHILDID_SELF || hwnd.0.is_null() {
        return;
    }
    let raw = hwnd.0 as isize;
    // 手続きの中では処理しない（他のプロセスへのメッセージの待ちの間にも届くため）
    slint::Timer::single_shot(Duration::ZERO, move || handle(event, HWND(raw as *mut _)));
}

fn handle(event: u32, hwnd: HWND) {
    if !is_running() {
        return;
    }
    let root = unsafe { GetAncestor(hwnd, GA_ROOT) };
    let root = if root.0.is_null() { hwnd } else { root };
    let dialog = with(|s| s.dialog).flatten();
    match event {
        EVENT_OBJECT_DESTROY => {
            if dialog == Some(hwnd) {
                detach();
            }
        }
        EVENT_OBJECT_CREATE | EVENT_OBJECT_SHOW => consider(root),
        EVENT_SYSTEM_FOREGROUND => {
            // 自分のウィンドウ（一覧を出した瞬間の通知、パネル）では何もしない
            if hooks::is_own_window(hwnd) {
                return;
            }
            if let Some(d) = dialog {
                if !alive(d) {
                    detach();
                } else if d == root {
                    show(true);
                } else {
                    hide();
                }
            }
            consider(root);
        }
        EVENT_OBJECT_LOCATIONCHANGE => {
            if dialog == Some(hwnd) {
                if !alive(hwnd) {
                    detach();
                } else if unsafe { IsIconic(hwnd) }.as_bool() {
                    hide();
                } else if with(|s| s.shown).unwrap_or(false) {
                    place();
                } else if is_foreground(hwnd) {
                    show(false);
                }
            }
        }
        _ => {}
    }
}

/// ダイアログかもしれないウィンドウ。子が揃うまで調べ直す
fn consider(root: HWND) {
    if with(|s| s.dialog == Some(root) || s.candidates.iter().any(|c| c.0 == root)).unwrap_or(true) {
        return;
    }
    if class_of(root) != "#32770" || hooks::is_own_window(root) {
        return;
    }
    let _ = with(|s| {
        if s.candidates.len() >= MAX_CANDIDATES {
            s.candidates.remove(0);
        }
        s.candidates.push((root, 0));
        s.probe_timer.start(slint::TimerMode::Repeated, PROBE_INTERVAL, probe_tick);
    });
    probe_tick();
}

fn probe_tick() {
    let list: Vec<HWND> = with(|s| s.candidates.iter().map(|c| c.0).collect()).unwrap_or_default();
    if let Some(&found) = list.iter().find(|&&c| is_file_dialog(c)) {
        let _ = with(|s| {
            s.candidates.clear();
            s.probe_timer.stop();
        });
        attach(found);
        return;
    }
    let _ = with(|s| {
        // 作られた直後はまだ見えないので、見えないことではあきらめない（消えたらやめる）
        s.candidates.retain_mut(|c| {
            c.1 += 1;
            c.1 < PROBE_TRIES && unsafe { IsWindow(Some(c.0)) }.as_bool()
        });
        if s.candidates.is_empty() {
            s.probe_timer.stop();
        }
    });
}

fn attach(dialog: HWND) {
    detach();
    let mut pid = 0u32;
    let tid = unsafe { GetWindowThreadProcessId(dialog, Some(&mut pid)) };
    // 位置の変化は量が多いので、ダイアログのスレッドに限って見張る
    let hook = unsafe {
        SetWinEventHook(EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_LOCATIONCHANGE, None, Some(event_proc), pid, tid, WINEVENT_OUTOFCONTEXT)
    };
    let _ = with(|s| {
        s.dialog = Some(dialog);
        s.loc_hook = (!hook.is_invalid()).then_some(hook);
        s.closed = false;
        s.poll_timer.start(slint::TimerMode::Repeated, POLL_INTERVAL, poll);
    });
    poll();
}

/// ダイアログが手前なら出し、ほかのアプリが手前なら隠す（自分のウィンドウが手前のときはそのまま）
fn poll() {
    let Some(Some(d)) = with(|s| s.dialog) else { return };
    if !alive(d) {
        detach();
        return;
    }
    let shown = with(|s| s.shown).unwrap_or(false);
    if is_foreground(d) && !unsafe { IsIconic(d) }.as_bool() {
        if !shown {
            show(true);
        }
    } else if shown && !own_foreground() {
        hide();
    }
}

fn own_foreground() -> bool {
    let fg = unsafe { GetForegroundWindow() };
    !fg.0.is_null() && hooks::is_own_window(fg)
}

fn detach() {
    let hook = with(|s| {
        s.dialog = None;
        s.restore_timer.stop();
        s.poll_timer.stop();
        s.loc_hook.take()
    })
    .flatten();
    if let Some(h) = hook {
        unsafe {
            let _ = UnhookWinEvent(h);
        }
    }
    hide();
}

/// 一覧を出す（refresh なら中身を取り直す）
fn show(refresh: bool) {
    let Some((closed, refresh_fn)) = with(|s| (s.closed, s.on_refresh.clone())) else { return };
    if closed {
        return;
    }
    if refresh {
        refresh_fn();
    }
    let _ = with(|s| s.shown = true);
    place();
}

fn hide() {
    let _ = with(|s| {
        if s.shown {
            s.shown = false;
            unsafe {
                let _ = ShowWindow(s.win, SW_HIDE);
            }
        }
    });
}

/// ダイアログの右（入らなければ左）に、ダイアログと同じ高さで置く（作業領域の中に収める）
fn place() {
    let Some((win, Some(dialog))) = with(|s| (s.win, s.dialog)) else { return };
    let mut r = RECT::default();
    if unsafe { GetWindowRect(dialog, &mut r) }.is_err() {
        return;
    }
    let mon = unsafe { MonitorFromRect(&r, MONITOR_DEFAULTTONEAREST) };
    let Some(work) = crate::monitor::info(mon).map(|m| m.work) else { return };
    let (mut dx, mut dy) = (96u32, 96u32);
    let _ = unsafe { GetDpiForMonitor(mon, MDT_EFFECTIVE_DPI, &mut dx, &mut dy) };
    let (x, y, w, h) = layout(r, work, dx as i32);
    unsafe {
        // 別の DPI のモニターへ移ると、ウィンドウが DPI の変化に合わせて大きさを変えるので、もう一度合わせる
        for _ in 0..2 {
            let _ = SetWindowPos(win, Some(HWND_TOPMOST), x, y, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        }
    }
}

/// 一覧の位置と大きさ（物理 px）
fn layout(dialog: RECT, work: RECT, dpi: i32) -> (i32, i32, i32, i32) {
    let w = WIDTH * dpi / 96;
    let gap = GAP * dpi / 96;
    let h = (dialog.bottom - dialog.top).min(work.bottom - work.top).max(1);
    let mut x = dialog.right + gap;
    if x + w > work.right {
        x = dialog.left - gap - w;
    }
    x = x.clamp(work.left, (work.right - w).max(work.left));
    let y = dialog.top.clamp(work.top, (work.bottom - h).max(work.top));
    (x, y, w, h)
}

// ------------------------------------------------------------ ダイアログを調べる

fn alive(h: HWND) -> bool {
    unsafe { IsWindow(Some(h)).as_bool() && IsWindowVisible(h).as_bool() }
}

fn is_foreground(h: HWND) -> bool {
    let fg = unsafe { GetForegroundWindow() };
    !fg.0.is_null() && unsafe { GetAncestor(fg, GA_ROOT) } == h
}

fn class_of(h: HWND) -> String {
    let mut buf = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..n.max(0) as usize])
}

/// 子孫（EnumChildWindows は最初から孫まで回る）
fn descendants(parent: HWND) -> Vec<HWND> {
    unsafe extern "system" fn collect(h: HWND, lp: LPARAM) -> BOOL {
        let list = &mut *(lp.0 as *mut Vec<HWND>);
        list.push(h);
        true.into()
    }
    let mut out: Vec<HWND> = Vec::new();
    unsafe {
        let _ = EnumChildWindows(Some(parent), Some(collect), LPARAM(&mut out as *mut _ as isize));
    }
    out
}

fn is_file_dialog(h: HWND) -> bool {
    if !alive(h) || class_of(h) != "#32770" {
        return false;
    }
    let kids = descendants(h);
    kids.iter().any(|&c| matches!(class_of(c).as_str(), "DUIViewWndClassName" | "SHELLDLL_DefView")) && pick_edit(h, &kids).is_some()
}

fn find_edit(dialog: HWND) -> Option<HWND> {
    pick_edit(dialog, &descendants(dialog))
}

/// ファイル名の欄。ID 1001（新しい形）、1148・1152（古い形）の Edit を先に、なければコンボボックスの中の Edit、
/// それも無ければ最初の Edit。検索欄の中の Edit は除く
fn pick_edit(dialog: HWND, kids: &[HWND]) -> Option<HWND> {
    let edits: Vec<HWND> = kids.iter().copied().filter(|&c| class_of(c) == "Edit" && !has_ancestor(c, dialog, &["SearchBox", "SearchEditBox"])).collect();
    edits
        .iter()
        .copied()
        .find(|&e| matches!(unsafe { GetDlgCtrlID(e) }, 1001 | 1148 | 1152))
        .or_else(|| edits.iter().copied().find(|&e| has_ancestor(e, dialog, &["ComboBox", "ComboBoxEx32"])))
        .or_else(|| edits.first().copied())
}

/// ダイアログまでの祖先に、名前に words のどれかを含むクラスがあるか（16 段まで）
fn has_ancestor(h: HWND, dialog: HWND, words: &[&str]) -> bool {
    let mut cur = h;
    for _ in 0..16 {
        let Ok(p) = (unsafe { GetParent(cur) }) else { return false };
        if p.0.is_null() || p == dialog {
            return false;
        }
        let c = class_of(p);
        if words.iter().any(|w| c.contains(w)) {
            return true;
        }
        cur = p;
    }
    false
}

fn read_text(edit: HWND) -> Option<String> {
    let mut buf = vec![0u16; 1024];
    let mut result = 0usize;
    let r = unsafe {
        SendMessageTimeoutW(edit, WM_GETTEXT, WPARAM(buf.len()), LPARAM(buf.as_mut_ptr() as isize), SMTO_ABORTIFHUNG, SEND_TIMEOUT_MS, Some(&mut result))
    };
    (r.0 != 0).then(|| String::from_utf16_lossy(&buf[..result.min(buf.len())]))
}

fn write_text(edit: HWND, text: &str) -> bool {
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let mut result = 0usize;
    let r = unsafe {
        SendMessageTimeoutW(edit, WM_SETTEXT, WPARAM(0), LPARAM(wide.as_ptr() as isize), SMTO_ABORTIFHUNG, SEND_TIMEOUT_MS, Some(&mut result))
    };
    r.0 != 0 && result != 0
}

/// 起動時・有効にしたときに、すでに開いているダイアログ（手前のものを優先）
fn find_open_dialog() -> Option<HWND> {
    let fg = unsafe { GetForegroundWindow() };
    if !fg.0.is_null() {
        let root = unsafe { GetAncestor(fg, GA_ROOT) };
        if !hooks::is_own_window(root) && is_file_dialog(root) {
            return Some(root);
        }
    }
    unsafe extern "system" fn each(h: HWND, lp: LPARAM) -> BOOL {
        let found = &mut *(lp.0 as *mut Option<HWND>);
        if !hooks::is_own_window(h) && is_file_dialog(h) {
            *found = Some(h);
            return false.into();
        }
        true.into()
    }
    let mut found: Option<HWND> = None;
    unsafe {
        let _ = EnumWindows(Some(each), LPARAM(&mut found as *mut _ as isize));
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rc(l: i32, t: i32, r: i32, b: i32) -> RECT {
        RECT { left: l, top: t, right: r, bottom: b }
    }

    #[test]
    fn placed_right_of_dialog_when_it_fits() {
        let work = rc(0, 0, 1920, 1040);
        assert_eq!(layout(rc(100, 100, 900, 700), work, 96), (906, 100, 260, 600));
        // 150% では幅と間も 1.5 倍
        assert_eq!(layout(rc(100, 100, 900, 700), work, 144), (909, 100, 390, 600));
    }

    #[test]
    fn absolute_and_remote_paths() {
        assert!(is_absolute(r"C:\Users"));
        assert!(is_absolute(r"\\server\share"));
        assert!(!is_absolute("report.txt"));
        assert!(!is_absolute("C:report"));
        assert!(is_remote(r"\\server\share\x"));
        assert!(!is_remote("report.txt"));
        assert!(!is_remote(r"C:\Windows"));
    }

    #[test]
    fn placed_left_when_right_side_is_full() {
        let work = rc(0, 0, 1920, 1040);
        assert_eq!(layout(rc(1200, 100, 1900, 700), work, 96), (934, 100, 260, 600));
    }

    #[test]
    fn kept_inside_work_area() {
        let work = rc(0, 0, 1920, 1040);
        // 画面いっぱいのダイアログ: 左右どちらにも入らないので、左に回してから作業領域の左端に収める（C# 版と同じ）。
        // 高さは作業領域まで
        assert_eq!(layout(rc(-8, -8, 1928, 1100), work, 96), (0, 0, 260, 1040));
        // 下にはみ出す位置なら上へずらす
        assert_eq!(layout(rc(100, 800, 900, 1000), work, 96), (906, 800, 260, 200));
    }
}
