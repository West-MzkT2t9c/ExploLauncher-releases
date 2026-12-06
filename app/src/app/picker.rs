//! ファイルピッカー拡張の一覧のウィンドウ（中身を作る側）。ダイアログの見張りと位置は crate::picker。
//! 中身は C# 版と同じ 3 つ: お気に入り（グループごとの見出し）、ペインで開いているフォルダー、開いているエクスプローラー。
//! ダイアログに入れられるのは実在のフォルダーだけなので、ほか（ファイル、仮想フォルダー、無くなったフォルダー）は出さない

use super::{icon_key, with, App, Waiter};
use crate::settings::FavoriteNode;
use crate::{picker, shell, PickerRow, PickerWindow};
use slint::{Color, ComponentHandle, ModelRc, VecModel};
use std::cell::RefCell;
use std::time::Duration;

/// 一覧の 1 行（アイコンは出すときに付ける）
#[derive(Clone)]
pub(super) struct Entry {
    header: bool,
    label: String,
    path: String,
    tint: Option<Color>,
    /// 見出しの記号（グループの見出しは色の丸を出すので使わない）
    glyph: &'static str,
}

/// 見出しの記号（Segoe Fluent Icons）
const GLYPH_FAVORITES: &str = "\u{E734}";
const GLYPH_PANES: &str = "\u{E8A9}";
const GLYPH_EXPLORER: &str = "\u{EC50}";

thread_local! {
    static WINDOW: RefCell<Option<PickerWindow>> = const { RefCell::new(None) };
    static ENTRIES: RefCell<Vec<Entry>> = const { RefCell::new(Vec::new()) };
}

/// 出してよいフォルダーか。ネットワーク上は調べずに出す（オフラインの共有で長く止まるため。移せなければダイアログが知らせる）
fn is_dir(p: &str) -> bool {
    !p.is_empty() && (picker::is_remote(p) || std::path::Path::new(p).is_dir())
}

fn header(label: &str, tint: Option<Color>, glyph: &'static str) -> Entry {
    Entry { header: true, label: label.into(), path: String::new(), tint, glyph }
}

fn folder(label: String, path: &str) -> Entry {
    Entry { header: false, label, path: path.into(), tint: None, glyph: "" }
}

/// お気に入りを平らにする。見出しは直属のグループの名前（いちばん外は「お気に入り」）。実在のフォルダーだけ
fn flatten_favorites(nodes: &[FavoriteNode], group_color: Color) -> Vec<Entry> {
    fn walk(nodes: &[FavoriteNode], title: &str, tint: Option<Color>, group_color: Color, out: &mut Vec<Entry>, last: &mut Option<String>) {
        for n in nodes {
            match &n.path {
                None => {
                    let c = n.color.as_deref().and_then(crate::accent::parse).unwrap_or(group_color);
                    walk(&n.children, &n.name, Some(c), group_color, out, last);
                }
                Some(p) if is_dir(p) => {
                    // 見出しは並びの中でグループが変わったところに出す
                    let key = format!("{title}\u{1}{:?}", tint.map(|c| c.as_argb_encoded()));
                    if last.as_deref() != Some(key.as_str()) {
                        out.push(header(title, tint, GLYPH_FAVORITES));
                        *last = Some(key);
                    }
                    out.push(folder(super::sidebar::fav_label(n), p));
                }
                Some(_) => {}
            }
        }
    }
    let mut out = Vec::new();
    walk(nodes, "お気に入り", None, group_color, &mut out, &mut None);
    out
}

/// 見出しと、同じパスを 1 つにまとめたフォルダーの並び
fn section(title: &str, glyph: &'static str, items: Vec<(String, String)>) -> Vec<Entry> {
    let mut seen: Vec<String> = Vec::new();
    let mut out = Vec::new();
    for (label, path) in items {
        let key = path.trim_end_matches('\\').to_lowercase();
        if !is_dir(&path) || seen.contains(&key) {
            continue;
        }
        seen.push(key);
        if out.is_empty() {
            out.push(header(title, None, glyph));
        }
        out.push(folder(label, &path));
    }
    out
}

/// フォルダーの名前（ドライブの直下はパスのまま）
fn leaf(path: &str) -> String {
    let t = path.trim_end_matches('\\');
    match t.rsplit_once('\\') {
        Some((_, name)) if !name.is_empty() => name.to_string(),
        _ => path.to_string(),
    }
}

/// 設定に合わせて、一覧のウィンドウを作る・見張りを始める／やめる
pub(super) fn sync(a: &App) {
    let on = a.settings.borrow().file_picker_enabled;
    if !on {
        picker::stop();
        return;
    }
    apply_look(a);
    if picker::is_running() {
        return;
    }
    if WINDOW.with(|w| w.borrow().is_some()) {
        start_watch();
        return;
    }
    let Ok(win) = PickerWindow::new() else { return };
    win.on_pick(|i| with(|a| a.picker_pick(i as usize)));
    win.on_refresh(|| with(|a| a.picker_refresh()));
    win.on_dismiss(picker::close_by_user);
    WINDOW.with(|w| *w.borrow_mut() = Some(win));
    apply_look(a);
    // 作った瞬間はふつうのウィンドウとして出て手前を取るので、隠したあとで元の手前のウィンドウに戻す
    PREV_FOREGROUND.with(|p| p.set(unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as isize));
    let shown = WINDOW.with(|w| w.borrow().as_ref().map(|w| w.show().is_ok())).unwrap_or(false);
    if !shown {
        return;
    }
    // ウィンドウはイベントループの中で作られるので、ハンドルが取れるまで待つ（パネルと同じ）
    let timer = slint::Timer::default();
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(20), || {
        if HWND_OF.with(|h| h.get()) != 0 {
            return;
        }
        let Some(hwnd) = WINDOW.with(|w| w.borrow().as_ref().and_then(|w| crate::window_hwnd(w.window()))) else { return };
        // 止めるだけにする（自分の処理の中でタイマーを捨てない）
        SETUP_TIMER.with(|t| {
            if let Some(t) = t.borrow().as_ref() {
                t.stop();
            }
        });
        prepare(hwnd);
        // 待っている間に切っていなければ始める
        if super::app().is_some_and(|a| a.settings.borrow().file_picker_enabled) {
            start_watch();
        }
    });
    SETUP_TIMER.with(|t| *t.borrow_mut() = Some(timer));
}

thread_local! {
    static SETUP_TIMER: RefCell<Option<slint::Timer>> = const { RefCell::new(None) };
    static HWND_OF: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
    static PREV_FOREGROUND: std::cell::Cell<isize> = const { std::cell::Cell::new(0) };
}

/// 作ったウィンドウを、タスクバーに出さず・押してもアクティブにならない最前面のウィンドウにして隠す
fn prepare(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowLongPtrW, IsWindow, SetForegroundWindow, SetWindowLongPtrW, ShowWindow, GWL_EXSTYLE, GWL_STYLE, SW_HIDE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_MAXIMIZEBOX, WS_MINIMIZEBOX,
    };
    HWND_OF.with(|h| h.set(hwnd));
    unsafe {
        let h = HWND(hwnd as *mut _);
        let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
        SetWindowLongPtrW(h, GWL_EXSTYLE, ex | (WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0 | WS_EX_TOPMOST.0) as isize);
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        SetWindowLongPtrW(h, GWL_STYLE, style & !((WS_MINIMIZEBOX.0 | WS_MAXIMIZEBOX.0) as isize));
        let _ = ShowWindow(h, SW_HIDE);
        let prev = HWND(PREV_FOREGROUND.with(|p| p.replace(0)) as *mut _);
        if !prev.0.is_null() && IsWindow(Some(prev)).as_bool() && GetForegroundWindow() != prev {
            let _ = SetForegroundWindow(prev);
        }
    }
    let theme = WINDOW.with(|w| w.borrow().as_ref().map(|w| w.get_theme_mode())).unwrap_or(2);
    shell::allow_dark_mode(hwnd, theme);
    set_frame(hwnd);
    crate::set_window_icon(hwnd);
    WINDOW.with(|w| {
        if let Some(w) = w.borrow().as_ref() {
            crate::accent::apply(w.window());
        }
    });
}

/// Windows 11 の角丸と、アクセント色の枠線（Windows 10 では効かないだけ）
fn set_frame(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_BORDER_COLOR, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND};
    if hwnd == 0 {
        return;
    }
    let c = crate::accent::current();
    let colorref: u32 = c.red() as u32 | (c.green() as u32) << 8 | (c.blue() as u32) << 16;
    unsafe {
        let h = HWND(hwnd as *mut _);
        let round = DWMWCP_ROUND;
        let _ = DwmSetWindowAttribute(h, DWMWA_WINDOW_CORNER_PREFERENCE, &round as *const _ as *const _, std::mem::size_of_val(&round) as u32);
        let _ = DwmSetWindowAttribute(h, DWMWA_BORDER_COLOR, &colorref as *const _ as *const _, 4);
    }
}

fn start_watch() {
    let hwnd = HWND_OF.with(|h| h.get());
    if hwnd != 0 {
        picker::start(hwnd, || with(|a| a.picker_refresh()));
    }
}

/// テーマ（下地・色・フォント・アクセント色）をパネルと同じにする
fn apply_look(a: &App) {
    WINDOW.with(|w| {
        let Some(w) = w.borrow().as_ref().map(|w| w.clone_strong()) else { return };
        let s = a.settings.borrow();
        let th = s.current_theme();
        let ui = a.ui();
        w.set_theme_mode(ui.get_theme_mode());
        let none = Color::from_argb_u8(0, 0, 0, 0);
        let c = |v: &str| crate::accent::parse(v).unwrap_or(none);
        let look = w.global::<crate::Look>();
        look.set_panel_color(c(&th.panel));
        look.set_sidebar_color(c(&th.sidebar));
        look.set_font_family(th.font.trim().into());
        crate::accent::apply(w.window());
    });
    // アクセント色の指定が変わったら枠線も合わせる
    set_frame(HWND_OF.with(|h| h.get()));
}

impl App {
    /// 一覧の中身を取り直す
    pub(super) fn picker_refresh(&self) {
        let s = self.settings.borrow();
        let group_color = crate::accent::parse(&s.favorites_group_color).unwrap_or(Color::from_rgb_u8(0x37, 0x47, 0x4F));
        let mut entries = flatten_favorites(&s.favorites, group_color);
        drop(s);
        let panes = self.order.borrow().iter().map(|&slot| self.p(slot).path.borrow().clone()).map(|p| (leaf(&p), p)).collect();
        entries.extend(section("ペインで開いているフォルダー", GLYPH_PANES, panes));
        let explorers = shell::explorer_windows().into_iter().map(|w| (w.name, w.path)).collect();
        entries.extend(section("エクスプローラー", GLYPH_EXPLORER, explorers));
        ENTRIES.with(|e| *e.borrow_mut() = entries);
        self.picker_render();
        WINDOW.with(|w| {
            if let Some(w) = w.borrow().as_ref() {
                w.set_message("".into());
            }
        });
    }

    /// 行を出す（アイコンが届いたときも呼ぶ）
    pub(super) fn picker_render(&self) {
        let rows: Vec<PickerRow> = ENTRIES.with(|e| {
            e.borrow()
                .iter()
                .map(|e| PickerRow {
                    header: e.header,
                    label: e.label.as_str().into(),
                    path: e.path.as_str().into(),
                    icon: if e.header { Default::default() } else { self.icons.get(icon_key(&e.path, true), &e.path, Waiter::Picker) },
                    has_tint: e.tint.is_some(),
                    tint: e.tint.unwrap_or_default(),
                    glyph: e.glyph.into(),
                })
                .collect()
        });
        WINDOW.with(|w| {
            if let Some(w) = w.borrow().as_ref() {
                w.set_rows(ModelRc::new(VecModel::from(rows)));
            }
        });
    }

    fn picker_pick(&self, i: usize) {
        let Some(path) = ENTRIES.with(|e| e.borrow().get(i).filter(|e| !e.header).map(|e| e.path.clone())) else { return };
        let message = match picker::navigate(&path) {
            Ok(()) => String::new(),
            Err(e) => e,
        };
        WINDOW.with(|w| {
            if let Some(w) = w.borrow().as_ref() {
                w.set_message(message.into());
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(name: &str, path: Option<&str>, children: Vec<FavoriteNode>) -> FavoriteNode {
        FavoriteNode { name: name.into(), path: path.map(Into::into), children, ..Default::default() }
    }

    #[test]
    fn favorites_are_flattened_under_group_headers() {
        let tmp = std::env::temp_dir();
        let t = tmp.to_string_lossy().to_string();
        let gray = Color::from_rgb_u8(1, 2, 3);
        let favs = vec![
            node("", Some(&t), vec![]),
            node("無い", Some(r"Z:\no\such\dir"), vec![]),
            node("案件", None, vec![node("仕様", Some(&t), vec![]), node("空", None, vec![])]),
            node("後ろ", Some(&t), vec![]),
        ];
        let e = flatten_favorites(&favs, gray);
        let labels: Vec<(bool, &str)> = e.iter().map(|e| (e.header, e.label.as_str())).collect();
        assert_eq!(labels[0], (true, "お気に入り"));
        assert!(!labels[1].0);
        assert_eq!(labels[2], (true, "案件"));
        assert_eq!(labels[3], (false, "仕様"));
        // グループのあとに外のフォルダーが来たら、もう一度「お気に入り」の見出しを出す
        assert_eq!(labels[4], (true, "お気に入り"));
        assert_eq!(labels[5], (false, "後ろ"));
        assert_eq!(e.len(), 6);
        assert_eq!(e[2].tint, Some(gray));
    }

    #[test]
    fn sections_skip_missing_and_duplicate_folders() {
        let t = std::env::temp_dir().to_string_lossy().to_string();
        let e = section("ペイン", GLYPH_PANES, vec![("a".into(), t.clone()), ("b".into(), format!("{t}\\")), ("c".into(), r"Z:\none".into())]);
        assert_eq!(e.len(), 2);
        assert!(e[0].header);
        assert!(section("空", GLYPH_PANES, vec![("c".into(), String::new())]).is_empty());
        assert_eq!(leaf(r"C:\Users\me"), "me");
        assert_eq!(leaf(r"C:\"), r"C:\");
    }
}
