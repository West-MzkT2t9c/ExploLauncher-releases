// ExploLauncher（Rust + Slint 版）。画面端から引き出すペイン型ファイラー。
// 計画とデザインの決定事項は docs/slint-port-plan.md、開発上の注意は CLAUDE.md。
#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod accent;
mod app;
mod crashlog;
mod detach;
mod draglabel;
mod drop;
mod fileop;
mod fsops;
mod hooks;
mod host;
mod hotkey;
mod monitor;
mod panel;
mod picker;
mod settings;
mod shell;
mod startup;
mod toast;
mod trigger;
mod update;
mod watch;

slint::include_modules!();

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use settings::{AppSettings, ThemeMode};
use std::cell::{Cell, RefCell};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowLongPtrW, SetWindowLongPtrW, ShowWindow, GWL_EXSTYLE, GWL_STYLE, SW_HIDE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_MINIMIZEBOX,
};

thread_local! {
    /// ランチャーの一時停止中か。保存はしない（起動時は常に再開状態。C# 版と同じ）
    static PAUSED: Cell<bool> = const { Cell::new(false) };
    static TRAY: RefCell<Option<slint::Weak<Tray>>> = const { RefCell::new(None) };
    static PANEL: RefCell<Option<slint::Weak<Panel>>> = const { RefCell::new(None) };
    /// 今のトリガーの設定（モニター構成が変わったら、これで置き直す）
    static TRIGGER_CFG: RefCell<Option<trigger::TriggerConfig>> = const { RefCell::new(None) };
    /// 登録しているホットキー（開閉、一時停止、新しいペイン、新しいウィンドウ）。変わったときだけ登録し直す
    static HOTKEYS: RefCell<[String; 4]> = const { RefCell::new([String::new(), String::new(), String::new(), String::new()]) };
    /// 登録に失敗したホットキー（設定画面で値を変えるたびにやり直す）
    static HOTKEY_FAILED: Cell<[bool; 4]> = const { Cell::new([false; 4]) };
    /// 固定／解除のホットキー（パネルを開いている間だけ登録する）と、前回の登録に失敗したか
    static PIN_HOTKEY: RefCell<(String, bool)> = const { RefCell::new((String::new(), false)) };
}

/// 設定をパネル・トリガー・ホットキーへ反映する（設定画面で変えるたびに呼ぶ）。
/// 画面の中身（列、コマンドバー等）は app 側で反映する。ホットキーを登録できなかったときは理由を返す
pub fn apply_settings(s: &AppSettings) -> Vec<String> {
    let theme = theme_mode(s.current_theme().base);
    if let Some(ui) = PANEL.with(|p| p.borrow().as_ref().and_then(|w| w.upgrade())) {
        if ui.get_theme_mode() != theme {
            ui.set_theme_mode(theme);
            shell::allow_dark_mode(panel_hwnd(&ui).unwrap_or(0), theme);
        }
        ui.set_inner_left(s.edge != settings::PanelEdge::Left);
        ui.set_panel_edge(edge_index(s.edge));
        ui.set_show_sidebar(s.show_favorites);
        apply_colors(&ui, s);
    }
    panel::set_config(panel::PanelConfig::from_settings(s));
    let cfg = trigger::TriggerConfig::from_settings(s);
    if TRIGGER_CFG.with(|t| t.borrow().as_ref() != Some(&cfg)) {
        place_triggers(&cfg);
    }
    let mut errors = Vec::new();
    for (k, (which, text)) in always_hotkeys(s).into_iter().enumerate() {
        // 変わっていなければ登録し直さない。ただし登録に失敗したものは毎回やり直し、知らせ続ける
        if HOTKEYS.with(|h| h.borrow()[k] == text) && !HOTKEY_FAILED.with(|f| f.get()[k]) {
            continue;
        }
        HOTKEYS.with(|h| h.borrow_mut()[k] = text.clone());
        let failed = host::set_hotkey(which, &text).map_err(|e| errors.push(format!("ホットキーを登録できませんでした: {e}"))).is_err();
        HOTKEY_FAILED.with(|f| {
            let mut v = f.get();
            v[k] = failed;
            f.set(v);
        });
    }
    let pin = s.pin_hotkey();
    if PIN_HOTKEY.with(|p| p.borrow().0 != pin) {
        PIN_HOTKEY.with(|p| *p.borrow_mut() = (pin.clone(), false));
        if panel::is_visible() {
            if let Err(e) = register_pin_hotkey(true) {
                errors.push(format!("ホットキーを登録できませんでした: {e}"));
            }
        } else if !pin.trim().is_empty() && hotkey::parse(&pin).is_none() {
            errors.push(format!("ホットキーを登録できませんでした: {pin}: キーの指定を解釈できませんでした"));
        }
    }
    errors
}

/// 常に登録するホットキー（HOTKEYS と同じ順）
fn always_hotkeys(s: &AppSettings) -> [(host::Hotkey, String); 4] {
    [
        (host::Hotkey::Toggle, s.hotkey.clone()),
        (host::Hotkey::Pause, s.pause_hotkey.clone()),
        (host::Hotkey::NewPane, s.new_pane_hotkey()),
        (host::Hotkey::NewWindow, s.new_window_hotkey()),
    ]
}

/// 固定／解除のホットキーを登録する（on）／外す。パネルを開いている間だけ登録し、他のアプリの入力を奪わない
fn register_pin_hotkey(on: bool) -> Result<(), String> {
    let text = PIN_HOTKEY.with(|p| p.borrow().0.clone());
    let r = host::set_hotkey(host::Hotkey::Pin, if on { &text } else { "" });
    if on {
        PIN_HOTKEY.with(|p| p.borrow_mut().1 = r.is_err());
    }
    r
}

/// パネルを開いた／閉じたとき。固定のホットキーの登録に失敗したら、同じ値では 1 回だけ知らせる
fn pin_hotkey_on_visible(visible: bool) {
    let failed_before = PIN_HOTKEY.with(|p| p.borrow().1);
    if let Err(e) = register_pin_hotkey(visible) {
        if !failed_before {
            app::show_error(format!("ホットキーを登録できませんでした: {e}"));
        }
    }
}

/// テーマの領域ごとの背景色とアクセント色を入れる（読めない色は下地の既定の色）
/// 画面へ渡す、パネルを貼り付ける辺の番号（0=右、1=左、2=上、3=下）
fn edge_index(e: settings::PanelEdge) -> i32 {
    match e {
        settings::PanelEdge::Right => 0,
        settings::PanelEdge::Left => 1,
        settings::PanelEdge::Top => 2,
        settings::PanelEdge::Bottom => 3,
    }
}

fn apply_colors(ui: &Panel, s: &AppSettings) {
    let th = s.current_theme();
    let none = slint::Color::from_argb_u8(0, 0, 0, 0);
    let c = |v: &str| accent::parse(v).unwrap_or(none);
    let look = ui.global::<Look>();
    look.set_panel_color(c(&th.panel));
    look.set_pane_color(c(&th.pane));
    look.set_sidebar_color(c(&th.sidebar));
    look.set_bar_color(c(&th.command_bar));
    look.set_font_family(th.font.trim().into());
    accent::set(ui.window(), accent::parse(&th.accent));
}

/// OS の配色が変わったあと、指定のアクセント色を入れ直す（受け皿のウィンドウから呼ぶ）
pub fn reapply_accent() {
    if let Some(ui) = PANEL.with(|p| p.borrow().as_ref().and_then(|w| w.upgrade())) {
        accent::apply(ui.window());
    }
}

/// ホットキーを一時的に外す／戻す（設定画面でホットキーの欄に入力している間は外す。
/// 登録したままだと、その組み合わせを押したときにパネルの開閉が動いてしまう）
pub fn suspend_hotkeys(on: bool) {
    let keys = HOTKEYS.with(|h| h.borrow().clone());
    for (k, which) in [host::Hotkey::Toggle, host::Hotkey::Pause, host::Hotkey::NewPane, host::Hotkey::NewWindow].into_iter().enumerate() {
        let _ = host::set_hotkey(which, if on { "" } else { &keys[k] });
    }
    let _ = register_pin_hotkey(!on && panel::is_visible());
}

fn panel_hwnd(ui: &Panel) -> Option<isize> {
    window_hwnd(ui.window())
}

/// Slint のウィンドウのハンドル（イベントループが始まってウィンドウが作られるまでは None）
pub fn window_hwnd(w: &slint::Window) -> Option<isize> {
    let handle = w.window_handle();
    match handle.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(h) => Some(h.hwnd.get()),
        _ => None,
    }
}

/// ウィンドウに exe のアイコン（build.rs で入れた番号 1 のアイコン）を付ける。
/// Slint（winit）のウィンドウはアイコンが無く、Slint の `icon` を指定しても小さいアイコン（ICON_SMALL）しか付かないため、
/// タスクバー・Alt+Tab が使う大きいアイコン（ICON_BIG）も自分で付ける
pub fn set_window_icon(hwnd: isize) {
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{LPARAM, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetSystemMetrics, LoadImageW, SendMessageW, ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, SM_CXICON, SM_CXSMICON, WM_SETICON,
    };
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else { return };
        let id = PCWSTR(1 as *const u16);
        for (which, metric) in [(ICON_BIG, SM_CXICON), (ICON_SMALL, SM_CXSMICON)] {
            let size = GetSystemMetrics(metric);
            if let Ok(icon) = LoadImageW(Some(module.into()), id, IMAGE_ICON, size, size, LR_DEFAULTCOLOR) {
                SendMessageW(HWND(hwnd as *mut _), WM_SETICON, Some(WPARAM(which as usize)), Some(LPARAM(icon.0 as isize)));
            }
        }
    }
}

/// 一時停止／再開。画面端トリガーだけを止め、トレイとホットキーからの操作は効かせたままにする
fn set_paused(paused: bool) {
    let changed = PAUSED.with(|p| p.replace(paused)) != paused;
    trigger::arm(!paused && !panel::is_visible());
    if let Some(tray) = TRAY.with(|t| t.borrow().as_ref().and_then(|w| w.upgrade())) {
        tray.set_paused(paused);
    }
    if changed {
        toast::paused(paused);
    }
}

fn theme_mode(theme: ThemeMode) -> i32 {
    match theme {
        ThemeMode::Light => 1,
        ThemeMode::Dark => 2,
    }
}

fn main() {
    crashlog::install();
    if let Err(e) = run() {
        crashlog::write(&format!("起動に失敗しました: {e}"));
    }
}

fn run() -> Result<(), slint::PlatformError> {
    // シェルの API（表示名・アイコン等）を使うので、メインスレッドで最初に COM（STA）を初期化する。
    // winit も後で OLE を初期化するが、それはウィンドウを作ってからなので、起動直後のパンくず作成に間に合わない
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
    }
    // 既定はソフトウェア描画（OpenGL の FemtoVG より常駐メモリが約 40 MB 少ない。計測結果は README）。
    // SLINT_BACKEND を指定すればそちらを使う（例: winit-femtovg）
    if std::env::var_os("SLINT_BACKEND").is_none() {
        std::env::set_var("SLINT_BACKEND", "winit-software");
    }
    // インストーラーから: 常駐しているアプリを終了させて終わる（上書き・アンインストールの前）
    if std::env::args().any(|a| a == "--quit") {
        detach::quit_running();
        return Ok(());
    }
    // 切り離したペイン（単独のウィンドウ）として起動された
    if let Some(args) = detach::parse_args() {
        return run_detached(args);
    }
    // 常駐中にもう一度起動されたら、常駐している方に新しい単独のウィンドウを開かせて終わる
    if detach::notify_running() {
        return Ok(());
    }

    // 設定は C# 版と同じ Settings\settings.json（exe と同じフォルダ）
    let (mut app_settings, load_result) = settings::load();
    // 自動起動は設定ではなく実際のレジストリに合わせる（C# 版と同じ）
    app_settings.run_at_startup = startup::is_enabled();
    let theme = theme_mode(app_settings.current_theme().base);
    let trigger_cfg = trigger::TriggerConfig::from_settings(&app_settings);
    let panel_cfg = panel::PanelConfig::from_settings(&app_settings);
    let hotkeys = always_hotkeys(&app_settings);
    let started_note = (app_settings.edge_trigger_enabled, app_settings.hotkey.clone());
    let check_updates = app_settings.check_updates();
    toast::set_enabled(app_settings.show_notifications);
    HOTKEYS.with(|h| *h.borrow_mut() = hotkeys.clone().map(|(_, t)| t));
    PIN_HOTKEY.with(|p| *p.borrow_mut() = (app_settings.pin_hotkey(), false));

    // OS 標準の右クリックメニューのテーマ（ウィンドウ生成前に呼ぶ）
    shell::allow_dark_mode(0, theme);
    let ui = Panel::new()?;
    PANEL.with(|p| *p.borrow_mut() = Some(ui.as_weak()));
    ui.set_theme_mode(theme);
    // 閉じる・固定は画面の内側に寄せる（左端に出すときだけ右側に置く）
    ui.set_inner_left(app_settings.edge != settings::PanelEdge::Left);
    ui.set_panel_edge(edge_index(app_settings.edge));
    ui.set_show_sidebar(app_settings.show_favorites);
    apply_colors(&ui, &app_settings);

    let tray = Tray::new()?;
    TRAY.with(|t| *t.borrow_mut() = Some(tray.as_weak()));
    tray.on_toggle(panel::request_toggle);
    tray.on_open_panel(panel::show_at_cursor);
    tray.on_new_window(app::open_new_window);
    tray.on_pause_changed(set_paused);
    tray.on_open_settings(app::open_settings_from_tray);
    tray.on_quit(|| {
        let _ = slint::quit_event_loop();
    });

    let _app = app::setup(&ui, app_settings, load_result);
    ui.show()?;

    // ウィンドウはイベントループ開始後に作られるので、ハンドルが取れるまで待ってから Win32 側の設定をする
    let weak = ui.as_weak();
    let setup_timer = slint::Timer::default();
    let done = std::rc::Rc::new(Cell::new(false));
    setup_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(20), move || {
        if done.get() {
            return;
        }
        let Some(ui) = weak.upgrade() else { return };
        let Some(hwnd) = panel_hwnd(&ui) else { return };
        done.set(true);
        unsafe {
            let h = HWND(hwnd as *mut _);
            // タスクバーに出さない
            let ex = GetWindowLongPtrW(h, GWL_EXSTYLE);
            SetWindowLongPtrW(h, GWL_EXSTYLE, ex | WS_EX_TOOLWINDOW.0 as isize | WS_EX_TOPMOST.0 as isize);
            // 最小化させない（Win+M 等で最小化されると、開いたままの扱いで画面端のトリガーが出なくなった）
            let style = GetWindowLongPtrW(h, GWL_STYLE);
            SetWindowLongPtrW(h, GWL_STYLE, style & !(WS_MINIMIZEBOX.0 as isize));
            let _ = ShowWindow(h, SW_HIDE);
        }
        shell::allow_dark_mode(hwnd, theme);
        set_window_icon(hwnd);
        // ウィンドウを作ったときに Slint が OS のアクセント色を入れ直すので、ここで指定の色に戻す
        accent::apply(ui.window());
        app::set_hwnd(hwnd);
        app::install_mouse_navigation(hwnd);
        drop::register(hwnd);

        // パネルを開いている間と一時停止中は、画面端トリガーを黙らせる
        panel::init(
            hwnd,
            panel_cfg.clone(),
            |visible| {
                trigger::arm(!visible && !PAUSED.with(|p| p.get()));
                pin_hotkey_on_visible(visible);
                if visible {
                    app::panel_shown();
                } else {
                    app::panel_hidden();
                }
            },
            app::sync_pinned,
        );
        trigger::set_handler(panel::show_on);
        place_triggers(&trigger_cfg);

        host::init(
            true,
            |which| match which {
                host::Hotkey::Toggle => panel::toggle_at_cursor(),
                host::Hotkey::Pause => set_paused(!PAUSED.with(|p| p.get())),
                // パネルを開いているときだけ効く（閉じている間は登録していない）
                host::Hotkey::Pin => {
                    if panel::is_visible() {
                        app::toggle_pin();
                    }
                }
                host::Hotkey::NewPane => app::new_pane_hotkey(),
                host::Hotkey::NewWindow => app::open_new_window(),
            },
            // モニターの抜き差し・解像度の変更では、トリガーを置き直さないと古い位置のまま反応しなくなる
            || {
                if let Some(cfg) = TRIGGER_CFG.with(|t| t.borrow().clone()) {
                    place_triggers(&cfg);
                }
            },
        );
        let mut hotkey_ok = true;
        for (which, text) in hotkeys.iter() {
            if let Err(e) = host::set_hotkey(*which, text) {
                app::show_error(format!("ホットキーを登録できませんでした: {e}"));
                hotkey_ok &= *which != host::Hotkey::Toggle;
            }
        }
        toast::started(started_note.0, if hotkey_ok { &started_note.1 } else { "" });
        // 新しい版があるか調べる（起動の通知と重ならないよう少し置く）。前回の更新で落としたインストーラーは消す
        slint::Timer::single_shot(std::time::Duration::from_secs(8), move || {
            update::cleanup();
            if check_updates {
                update::check(false);
            }
        });
    });

    slint::run_event_loop_until_quit()?;
    // 切り離したウィンドウも閉じる（次の起動では開き直さない）
    detach::close_all();
    drop(setup_timer);
    drop(tray);
    Ok(())
}

/// 切り離したペインを単独のウィンドウとして動かす。ペイン 1 つと移動の操作だけを出し、
/// トレイ・画面端トリガー・ホットキー・ファイルピッカー拡張は動かさない。設定ファイルには書かない（detach.rs）
fn run_detached(args: detach::Args) -> Result<(), slint::PlatformError> {
    detach::set_owner(args.owner);
    let (mut app_settings, load_result) = settings::load();
    let theme = theme_mode(app_settings.current_theme().base);
    shell::allow_dark_mode(0, theme);
    let ui = Panel::new()?;
    PANEL.with(|p| *p.borrow_mut() = Some(ui.as_weak()));
    ui.set_detached(true);
    ui.set_theme_mode(theme);
    ui.set_inner_left(true);
    ui.set_show_sidebar(false);
    apply_colors(&ui, &app_settings);
    // ペインは渡されたフォルダー 1 つだけ
    app_settings.restore_panes = true;
    app_settings.panes = vec![settings::PaneSettings { path: args.path.clone(), ..Default::default() }];
    let _app = app::setup(&ui, app_settings, load_result);
    // 閉じたら終わる（ほかにウィンドウは無い）
    ui.window().on_close_requested(|| {
        let _ = slint::quit_event_loop();
        slint::CloseRequestResponse::HideWindow
    });
    ui.show()?;

    let weak = ui.as_weak();
    let rect = args.rect;
    let setup_timer = slint::Timer::default();
    let done = std::rc::Rc::new(Cell::new(false));
    setup_timer.start(slint::TimerMode::Repeated, std::time::Duration::from_millis(20), move || {
        if done.get() {
            return;
        }
        let Some(ui) = weak.upgrade() else { return };
        let Some(hwnd) = panel_hwnd(&ui) else { return };
        done.set(true);
        unsafe {
            use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_IMMERSIVE_DARK_MODE};
            use windows::Win32::UI::WindowsAndMessaging::{SetForegroundWindow, SetWindowPos, SWP_NOZORDER};
            let h = HWND(hwnd as *mut _);
            // 見出しのバーを画面のテーマに合わせる
            let dark = windows::core::BOOL::from(theme == 2);
            let _ = DwmSetWindowAttribute(h, DWMWA_USE_IMMERSIVE_DARK_MODE, &dark as *const _ as *const _, std::mem::size_of_val(&dark) as u32);
            let _ = SetWindowPos(h, None, rect.left, rect.top, rect.right - rect.left, rect.bottom - rect.top, SWP_NOZORDER);
            let _ = SetForegroundWindow(h);
        }
        shell::allow_dark_mode(hwnd, theme);
        set_window_icon(hwnd);
        accent::apply(ui.window());
        app::set_hwnd(hwnd);
        app::install_mouse_navigation(hwnd);
        drop::register(hwnd);
        // OS の配色が変わったときにアクセント色を入れ直すための受け皿（ホットキーは登録しない）
        host::init(false, |_| {}, || {});
    });
    slint::run_event_loop_until_quit()?;
    drop(setup_timer);
    Ok(())
}

/// トリガーを置き直す。置ける画面が無かったら（その辺の先に別のモニターがある等）、黙って効かないと
/// 原因が分からないので知らせる
fn place_triggers(cfg: &trigger::TriggerConfig) {
    TRIGGER_CFG.with(|t| *t.borrow_mut() = Some(cfg.clone()));
    let n = trigger::rebuild(cfg.clone());
    if cfg.enabled && n == 0 {
        app::show_error(
            "この辺の先に別のモニターがあるため、画面端トリガーを置けませんでした（設定の「すべてのモニターに置く」をオンにすると置けます）".into(),
        );
    }
}
