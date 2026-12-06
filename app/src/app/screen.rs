//! 設定画面（パネルの中に重ねて出す）と、設定の画面への反映（一覧の列、コマンドバー、並べ方など）。
//! 変更はすぐ反映し、OK で保存、キャンセルで開いたときの値に戻す（C# 版と同じ OK／キャンセル方式）。
//! 自動起動の登録・解除は OK のときに行う（キャンセルで戻す手間をなくすため）

use super::{later, with, App, PC_PARSING_NAME};
use crate::settings::{
    self, AppSettings, CmdSlot, HideMode, ListColumns, NewPaneFolder, PaneArrange, PanelEdge, Place, ThemeChoice, ThemeDef, ThemeMode, TriggerMode,
    PRESETS,
};
use crate::{panel, shell, BarItem, CmdItem, SettingsApi, SettingsData, TagItem, ThemeItem};
use slint::{Color, ComponentHandle, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};

/// 開いている設定画面の状態
#[derive(Default)]
struct Screen {
    /// 開いたときの設定（キャンセルで戻す）
    orig: Option<AppSettings>,
    /// 開く前に固定していたか（閉じたら戻す。開いている間は固定する）
    pinned_before: bool,
}

thread_local! {
    static SCREEN: RefCell<Option<Screen>> = const { RefCell::new(None) };
    /// ホットキーの欄に入力中か（その間はホットキーを外しておく）
    static CAPTURING: Cell<bool> = const { Cell::new(false) };
    /// 入っているフォントの名前（設定画面を初めて開いたときに取る）
    static FONTS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
}

/// 設定画面を開いているか
pub(super) fn is_open() -> bool {
    SCREEN.with(|c| c.borrow().is_some())
}

/// 設定画面を開いたときの設定（開いていなければ None。保存のときに確定前の値を書かないために使う）
pub(super) fn orig() -> Option<AppSettings> {
    SCREEN.with(|c| c.borrow().as_ref().and_then(|s| s.orig.clone()))
}

/// コマンドバーのボタンの絵・名前・説明（ショートカットキー付き）
fn cmd_info(id: &str) -> (&'static str, &'static str, &'static str) {
    match id {
        "new" => ("\u{E8F4}", "新しいフォルダー（横の矢印でショートカット・テキスト等）", "新しいフォルダー (Ctrl+Shift+N)"),
        "open" => ("\u{E8E5}", "開く（既定のアプリ。横の矢印でアプリを選ぶ）", "既定のアプリで開く (Enter)"),
        "cut" => ("\u{E8C6}", "切り取り", "切り取り (Ctrl+X)"),
        "copy" => ("\u{E8C8}", "コピー", "コピー (Ctrl+C)"),
        "paste" => ("\u{E77F}", "貼り付け", "貼り付け (Ctrl+V)"),
        "rename" => ("\u{E8AC}", "名前の変更", "名前の変更 (F2)"),
        "delete" => ("\u{E74D}", "削除", "削除 (Delete)。Shift+Delete で完全に削除"),
        "undo" => ("\u{E7A7}", "元に戻す", "元に戻す (Ctrl+Z)"),
        "redo" => ("\u{E7A6}", "やり直し", "やり直し (Ctrl+Y)"),
        "select-all" => ("\u{E8B3}", "すべて選択", "すべて選択 (Ctrl+A)"),
        "select-none" => ("\u{E8E6}", "選択の解除", "選択の解除"),
        "invert-selection" => ("\u{E8AB}", "選択の切り替え", "選択の切り替え"),
        "properties" => ("\u{E946}", "プロパティ", "プロパティ (Alt+Enter)"),
        "copy-path" => ("\u{E71B}", "パスのコピー", "パスのコピー"),
        "open-terminal" => ("\u{E756}", "ターミナルで開く", "ターミナルで開く"),
        "open-in-explorer" => ("\u{EC50}", "標準エクスプローラーで開く", "標準エクスプローラーで開く"),
        "add-favorite" => ("\u{E734}", "お気に入りに追加", "お気に入りに追加"),
        "go-pc" => ("\u{E7F8}", "PC を開く", "PC を開く"),
        _ => ("", "", ""),
    }
}

/// コマンドバーの「…」のメニューに出す名前
pub(super) fn cmd_label(id: &str) -> &'static str {
    match id {
        "new" => "新しいフォルダー",
        "open" => "開く",
        _ => cmd_info(id).1,
    }
}

fn parse_color(s: &str) -> Option<Color> {
    // C# 版の "#AARRGGBB" も読む（サイドバーの表示と同じ）
    let h = s.trim().strip_prefix('#')?;
    let v = u32::from_str_radix(h, 16).ok()?;
    match h.len() {
        6 => Some(Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8)),
        8 => Some(Color::from_argb_u8((v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8)),
        _ => None,
    }
}

/// 画面に出す色（読めない書き方なら既定の色）
fn shown_color(s: &str, default: Color) -> Color {
    parse_color(s).unwrap_or(default)
}

const GROUP_COLOR: Color = Color::from_rgb_u8(0x37, 0x47, 0x4F);

/// JSON のファイルを読む（BOM 付きも読む）
fn read_json(file: &str) -> Result<serde_json::Value, String> {
    let bytes = std::fs::read(file).map_err(|e| e.to_string())?;
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
    serde_json::from_slice(bytes).map_err(|e| e.to_string())
}

/// ファイル名に使えない文字を除く
fn safe_file_name(name: &str) -> String {
    let s: String = name.chars().filter(|c| !"\\/:*?\"<>|".contains(*c)).collect();
    if s.trim().is_empty() {
        "theme".into()
    } else {
        s.trim().to_string()
    }
}

fn color_text(c: Color) -> String {
    format!("#{:02X}{:02X}{:02X}", c.red(), c.green(), c.blue())
}

/// 設定画面の項目の既定値（「既定に戻す」で入れる値。既定から変わった項目の印もこれと比べる）。
/// コマンドバーは C# 版の並びから読み替えず、既定の構成にする
fn defaults() -> AppSettings {
    let mut d = AppSettings::default();
    d.set_command_bar(&settings::default_command_bar());
    d
}

/// テーマの色（読めなければ下地の既定の色）
/// （パネル全体・ペイン・サイドバー・コマンドバー・アクセント・トリガー領域）
fn theme_colors(th: &ThemeDef) -> [Color; 6] {
    let def = settings::preset((th.base == ThemeMode::Light) as usize);
    let c = |v: &str, d: &str| parse_color(v).or_else(|| parse_color(d)).unwrap_or_default();
    [
        c(&th.panel, &def.panel),
        c(&th.pane, &def.pane),
        c(&th.sidebar, &def.sidebar),
        c(&th.command_bar, &def.command_bar),
        c(&th.accent, &def.accent),
        c(th.trigger_color(), &th.accent),
    ]
}

/// フォントの選択欄の番号（0 は既定。一覧に無いフォントも 0）
fn font_index(font: &str) -> i32 {
    let font = font.trim();
    if font.is_empty() {
        return 0;
    }
    FONTS.with(|f| f.borrow().iter().position(|n| n.eq_ignore_ascii_case(font)).map_or(0, |i| i as i32 + 1))
}

/// テーマの一覧（ビルトイン、カスタムの順）の番号
fn theme_index(c: ThemeChoice) -> i32 {
    match c {
        ThemeChoice::Preset(i) => i as i32,
        ThemeChoice::Custom(i) => (PRESETS.len() + i) as i32,
    }
}

fn theme_choice_of(k: i32) -> ThemeChoice {
    let k = k.max(0) as usize;
    if k < PRESETS.len() {
        ThemeChoice::Preset(k)
    } else {
        ThemeChoice::Custom(k - PRESETS.len())
    }
}

/// テーマの一覧（見本に使う色付き）
fn theme_items(s: &AppSettings) -> Vec<ThemeItem> {
    let presets = (0..PRESETS.len()).map(settings::preset);
    presets
        .map(|th| (th, false))
        .chain(s.custom_themes().into_iter().map(|th| (th, true)))
        .map(|(th, custom)| {
            let c = theme_colors(&th);
            ThemeItem {
                name: th.name.as_str().into(),
                custom,
                dark: th.base == ThemeMode::Dark,
                panel: c[0],
                pane: c[1],
                side: c[2],
                bar: c[3],
                accent: c[4],
                trigger: c[5],
                font: th.font.trim().into(),
            }
        })
        .collect()
}

fn to_data(s: &AppSettings) -> SettingsData {
    let cols = s.list_columns();
    let th = s.current_theme();
    let tc = theme_colors(&th);
    SettingsData {
        theme: theme_index(s.theme_choice()),
        t_name: th.name.as_str().into(),
        t_base: (th.base == ThemeMode::Dark) as i32,
        t_panel: tc[0],
        t_pane: tc[1],
        t_side: tc[2],
        t_bar: tc[3],
        t_accent: tc[4],
        t_trigger: tc[5],
        t_font: font_index(&th.font),
        t_highlight: th.trigger_highlight,
        t_idle_alpha: th.trigger_idle_alpha,
        t_hover_alpha: th.trigger_hover_alpha,
        autostart: s.run_at_startup,
        restore_panes: s.restore_panes,
        notifications: s.show_notifications,
        check_updates: s.check_updates(),
        edge: match s.edge {
            PanelEdge::Right => 0,
            PanelEdge::Left => 1,
            PanelEdge::Top => 2,
            PanelEdge::Bottom => 3,
        },
        width_percent: s.panel_width_percent.clamp(15, 95) as f32,
        height_percent: s.panel_height_percent.clamp(15, 95) as f32,
        arrange: match s.pane_arrange() {
            PaneArrange::ToggleAndWidth => 0,
            PaneArrange::WidthOnly => 1,
            PaneArrange::ToggleOnly => 2,
        },
        new_pane: match s.new_pane_folder() {
            NewPaneFolder::Active => 0,
            NewPaneFolder::Pc => 1,
            NewPaneFolder::UserFolder => 2,
            NewPaneFolder::Custom => 3,
        },
        new_pane_path: s.new_pane_path().into(),
        col_date: cols.date,
        col_kind: cols.kind,
        view_mode: (s.default_view_level() > 0) as i32,
        icon_size: s.icon_level() - 1,
        col_size: cols.size,
        open_ms: s.open_animation_ms,
        close_ms: s.close_animation_ms,
        show_search: s.show_search(),
        trigger_enabled: s.edge_trigger_enabled,
        trigger_mode: (s.trigger_mode == TriggerMode::Click) as i32,
        dwell_ms: s.trigger_dwell_ms,
        thickness: s.trigger_thickness_px,
        length_percent: s.trigger_length_percent,
        all_monitors: s.all_monitors,
        suppress_full: s.suppress_on_full_screen,
        hotkey: s.hotkey.as_str().into(),
        pause_hotkey: s.pause_hotkey.as_str().into(),
        pin_hotkey: s.pin_hotkey().into(),
        new_pane_hotkey: s.new_pane_hotkey().into(),
        new_window_hotkey: s.new_window_hotkey().into(),
        hide_click: matches!(s.hide_mode, HideMode::OutsideClick | HideMode::OutsideClickOrMouseLeave),
        hide_leave: matches!(s.hide_mode, HideMode::MouseLeave | HideMode::OutsideClickOrMouseLeave),
        hide_delay: s.auto_hide_delay_ms,
        show_favs: s.show_favorites,
        favs_width: s.favorites_width,
        tree_open: s.show_tree(),
        group_color: shown_color(&s.favorites_group_color, GROUP_COLOR),
        wrap_names: s.wrap_fav_names(),
        file_picker: s.file_picker_enabled,
    }
}

/// 画面の値を設定へ写す（色は画面で変えたときだけ写す。C# 版で書いた "#AARRGGBB" 等をそのまま残すため）
fn from_data(d: &SettingsData, s: &mut AppSettings) {
    // テーマの選択と、選んでいるカスタムテーマの中身（ビルトインは書き換えない）
    let choice = theme_choice_of(d.theme);
    if let ThemeChoice::Custom(i) = choice {
        let mut themes = s.custom_themes();
        if let Some(th) = themes.get_mut(i) {
            // 色は画面で変えたときだけ写す（手で書いた書き方をほかの項目の変更で変えない）。
            // 比べる値は、下地を変える前に画面に出していた色
            let shown = theme_colors(th);
            // フォントも選び直したときだけ写す（一覧に無いフォントを、ほかの項目の変更で既定に戻さない）
            if font_index(&th.font) != d.t_font {
                th.font = FONTS.with(|f| f.borrow().get((d.t_font - 1).max(0) as usize).cloned()).filter(|_| d.t_font > 0).unwrap_or_default();
            }
            th.name = d.t_name.to_string();
            th.base = if d.t_base == 0 { ThemeMode::Light } else { ThemeMode::Dark };
            th.trigger_highlight = d.t_highlight;
            th.trigger_idle_alpha = d.t_idle_alpha;
            th.trigger_hover_alpha = d.t_hover_alpha;
            let now = [d.t_panel, d.t_pane, d.t_side, d.t_bar, d.t_accent, d.t_trigger];
            let fields = [&mut th.panel, &mut th.pane, &mut th.sidebar, &mut th.command_bar, &mut th.accent, &mut th.trigger];
            for ((f, old), new) in fields.into_iter().zip(shown).zip(now) {
                if old != new {
                    *f = color_text(new);
                }
            }
        }
        if themes != s.custom_themes() {
            s.set_custom_themes(&themes);
        }
    }
    if choice != s.theme_choice() {
        s.set_theme_choice(choice);
    }
    s.run_at_startup = d.autostart;
    s.restore_panes = d.restore_panes;
    s.show_notifications = d.notifications;
    s.set_ext(settings::KEY_CHECK_UPDATES, d.check_updates.into());
    s.edge = match d.edge {
        1 => PanelEdge::Left,
        2 => PanelEdge::Top,
        3 => PanelEdge::Bottom,
        _ => PanelEdge::Right,
    };
    s.panel_width_percent = d.width_percent.round() as i32;
    s.panel_height_percent = d.height_percent.round() as i32;
    s.set_pane_arrange(match d.arrange {
        1 => PaneArrange::WidthOnly,
        2 => PaneArrange::ToggleOnly,
        _ => PaneArrange::ToggleAndWidth,
    });
    s.set_new_pane_folder(match d.new_pane {
        1 => NewPaneFolder::Pc,
        2 => NewPaneFolder::UserFolder,
        3 => NewPaneFolder::Custom,
        _ => NewPaneFolder::Active,
    });
    // パスは書き換えたときだけ写す（未設定のまま項目を増やさない）
    if d.new_pane_path.as_str() != s.new_pane_path() {
        s.set_new_pane_path(&d.new_pane_path);
    }
    s.set_list_columns(ListColumns { date: d.col_date, kind: d.col_kind, size: d.col_size });
    s.default_view_mode = if d.view_mode == 1 { "Icons" } else { "Details" }.into();
    s.icon_view_size = settings::ICON_SIZE_NAMES.get(d.icon_size as usize).copied().unwrap_or("Large").into();
    s.open_animation_ms = d.open_ms.max(0);
    s.close_animation_ms = d.close_ms.max(0);
    s.set_ext(settings::KEY_SHOW_SEARCH, d.show_search.into());
    s.edge_trigger_enabled = d.trigger_enabled;
    s.trigger_mode = if d.trigger_mode == 1 { TriggerMode::Click } else { TriggerMode::Hover };
    s.trigger_dwell_ms = d.dwell_ms.max(0);
    s.trigger_thickness_px = d.thickness;
    s.trigger_length_percent = d.length_percent;
    s.all_monitors = d.all_monitors;
    s.suppress_on_full_screen = d.suppress_full;
    s.hotkey = d.hotkey.to_string();
    s.pause_hotkey = d.pause_hotkey.to_string();
    s.set_pin_hotkey(&d.pin_hotkey);
    s.set_new_pane_hotkey(&d.new_pane_hotkey);
    s.set_new_window_hotkey(&d.new_window_hotkey);
    s.hide_mode = match (d.hide_click, d.hide_leave) {
        (true, true) => HideMode::OutsideClickOrMouseLeave,
        (true, false) => HideMode::OutsideClick,
        (false, true) => HideMode::MouseLeave,
        (false, false) => HideMode::Never,
    };
    s.auto_hide_delay_ms = d.hide_delay.max(0);
    s.show_favorites = d.show_favs;
    s.favorites_width = d.favs_width.max(140);
    s.set_ext(settings::KEY_SHOW_TREE, d.tree_open.into());
    if shown_color(&s.favorites_group_color, GROUP_COLOR) != d.group_color {
        s.favorites_group_color = color_text(d.group_color);
    }
    s.set_ext(settings::KEY_WRAP_FAV_NAMES, d.wrap_names.into());
    s.file_picker_enabled = d.file_picker;
}

/// コマンドバーの構成を、バーに出す並びにする（「…」の中・出さないものを除き、区切り線は続けて出さない・端に出さない）
fn bar_items(slots: &[CmdSlot]) -> Vec<BarItem> {
    let mut out: Vec<BarItem> = Vec::new();
    let mut pending_sep = false;
    for c in slots {
        match c {
            CmdSlot::Sep(Place::Bar) => pending_sep = !out.is_empty(),
            CmdSlot::Sep(_) => {}
            CmdSlot::Button(id, Place::Bar) => {
                if pending_sep {
                    out.push(BarItem { sep: true, ..Default::default() });
                    pending_sep = false;
                }
                let (glyph, _, tip) = cmd_info(id);
                out.push(BarItem { id: id.as_str().into(), sep: false, glyph: glyph.into(), tip: tip.into() });
            }
            CmdSlot::Button(..) => {}
        }
    }
    out
}

/// 設定画面のコマンドバーの一覧の 1 行。枠（バー・… の中・表示しない）の見出しと、その中の項目を 1 列に並べる
#[derive(Clone, Debug, PartialEq)]
enum CmdRow {
    Header(Place),
    Slot(CmdSlot),
}

const ZONES: [Place; 3] = [Place::Bar, Place::More, Place::Hidden];

/// 構成を枠ごとの 1 列にする。区切り線はバーと … の中の枠にだけ置く
fn cmd_rows(slots: &[CmdSlot]) -> Vec<CmdRow> {
    let mut rows = Vec::new();
    for zone in ZONES {
        rows.push(CmdRow::Header(zone));
        for c in slots {
            let here = match c {
                CmdSlot::Sep(p) | CmdSlot::Button(_, p) => *p == zone,
            };
            if here {
                rows.push(CmdRow::Slot(c.clone()));
            }
        }
    }
    rows
}

/// 1 列から構成に戻す。項目の置き場所は、その上にある見出しの枠。「表示しない」の枠の区切り線は捨てる
fn slots_of(rows: &[CmdRow]) -> Vec<CmdSlot> {
    let mut zone = Place::Bar;
    let mut out = Vec::new();
    for r in rows {
        match r {
            CmdRow::Header(z) => zone = *z,
            CmdRow::Slot(CmdSlot::Sep(_)) => {
                if zone != Place::Hidden {
                    out.push(CmdSlot::Sep(zone));
                }
            }
            CmdRow::Slot(CmdSlot::Button(id, _)) => out.push(CmdSlot::Button(id.clone(), zone)),
        }
    }
    out
}

/// 1 列の from の行を to の行の前へ移す（to は 0〜行数）。見出しは動かさず、先頭の見出しより前には入れない
fn move_row(rows: &mut Vec<CmdRow>, from: usize, to: usize) {
    if from >= rows.len() || to > rows.len() || matches!(rows[from], CmdRow::Header(_)) {
        return;
    }
    let item = rows.remove(from);
    // 抜いた分だけ後ろの位置が前へずれる
    let to = if to > from { to - 1 } else { to };
    rows.insert(to.max(1), item);
}

fn zone_index(p: Place) -> i32 {
    match p {
        Place::Bar => 0,
        Place::More => 1,
        Place::Hidden => 2,
    }
}

fn cmd_items(slots: &[CmdSlot]) -> Vec<CmdItem> {
    let rows = cmd_rows(slots);
    let mut zone = 0;
    let mut items: Vec<CmdItem> = Vec::new();
    for (i, r) in rows.iter().enumerate() {
        // 次の行が見出し（か終わり）なら、この行が枠の最後
        let last = !matches!(rows.get(i + 1), Some(CmdRow::Slot(_)));
        items.push(match r {
            CmdRow::Header(z) => {
                zone = zone_index(*z);
                let label = match z {
                    Place::Bar => "バーに表示",
                    Place::More => "「…」の中",
                    Place::Hidden => "表示しない",
                };
                CmdItem { header: true, empty: last, last, label: label.into(), place: zone, ..Default::default() }
            }
            CmdRow::Slot(CmdSlot::Sep(_)) => CmdItem { sep: true, last, place: zone, ..Default::default() },
            CmdRow::Slot(CmdSlot::Button(id, _)) => {
                let (glyph, label, _) = cmd_info(id);
                CmdItem { glyph: glyph.into(), label: label.into(), last, place: zone, ..Default::default() }
            }
        });
    }
    items
}

fn tag_items(s: &AppSettings) -> Vec<TagItem> {
    settings::TAG_COLORS
        .iter()
        .zip(s.tag_labels())
        .map(|((name, color, _), label)| TagItem {
            color: parse_color(color).unwrap_or_default(),
            name: (*name).into(),
            label: label.into(),
        })
        .collect()
}

impl App {
    /// 設定のうち、パネルの中身に関わるもの（列、検索、並べ方、コマンドバー、サイドバー）を画面へ反映する
    pub(super) fn apply_view_settings(&self) {
        let ui = self.ui();
        let s = self.settings.borrow();
        let cols = s.list_columns();
        let kind_changed = super::SHOW_KIND.with(|k| k.replace(cols.kind)) != cols.kind;
        ui.set_col_date(cols.date);
        ui.set_col_kind(cols.kind);
        ui.set_col_size(cols.size);
        ui.set_show_search(s.show_search());
        ui.set_arrange(match s.pane_arrange() {
            PaneArrange::ToggleAndWidth => 0,
            PaneArrange::WidthOnly => 1,
            PaneArrange::ToggleOnly => 2,
        });
        ui.set_side_by_side(s.side_by_side_panes);
        ui.set_wrap_favs(s.wrap_fav_names());
        let bar = s.command_bar();
        ui.set_has_more(bar.iter().any(|c| matches!(c, CmdSlot::Button(_, Place::More))));
        ui.set_bar_items(ModelRc::new(VecModel::from(bar_items(&bar))));
        ui.set_sidebar_width((s.favorites_width.max(140)) as f32);
        let tree_open = s.show_tree();
        drop(s);
        if ui.get_tree_open() != tree_open {
            ui.set_tree_open(tree_open);
            self.render_tree();
        }
        // 種類の列を出したら、出ている行を作り直して種類を入れる
        if kind_changed {
            for p in &self.panes {
                p.model.notify.reset();
            }
        }
        self.render_favs();
    }

    /// 設定ボタン: 設定画面を開く
    fn open_settings(&self) {
        // 外で書き換えられた設定ファイルが読めないときは開かない（保存できないため）
        if !self.refresh_settings() {
            return;
        }
        let mut s = self.settings.borrow().clone();
        s.run_at_startup = crate::startup::is_enabled();
        let ui = self.ui();
        let api = ui.global::<SettingsApi>();
        // フォントの一覧は初めて開いたときに取る（to_data がフォントの番号に使う）
        let fonts = FONTS.with(|f| {
            let mut f = f.borrow_mut();
            if f.is_empty() {
                *f = shell::font_families();
            }
            f.clone()
        });
        let names: Vec<slint::SharedString> =
            std::iter::once("既定（Segoe UI Variable）".into()).chain(fonts.iter().map(|n| n.as_str().into())).collect();
        api.set_fonts(ModelRc::new(VecModel::from(names)));
        api.set_data(to_data(&s));
        api.set_tags(ModelRc::new(VecModel::from(tag_items(&s))));
        api.set_cmds(ModelRc::new(VecModel::from(cmd_items(&s.command_bar()))));
        api.set_themes(ModelRc::new(VecModel::from(theme_items(&s))));
        api.set_preset_count(PRESETS.len() as i32);
        api.set_orig(to_data(&defaults()));
        api.set_message("".into());
        api.set_version(env!("CARGO_PKG_VERSION").into());
        api.set_settings_path(settings::settings_dir().to_string_lossy().as_ref().into());
        let pinned_before = self.pinned.get();
        SCREEN.with(|c| *c.borrow_mut() = Some(Screen { orig: Some(s), pinned_before }));
        self.mark_lists();
        // 開いている間はパネルを閉じない（色を選ぶ画面などで外を押しても閉じないように）
        panel::set_pinned(true);
        ui.set_settings_open(true);
    }

    fn close_settings(&self) {
        let screen = SCREEN.with(|c| c.borrow_mut().take());
        if CAPTURING.with(|c| c.replace(false)) {
            crate::suspend_hotkeys(false);
        }
        let ui = self.ui();
        ui.set_settings_open(false);
        if let Some(sc) = screen {
            panel::set_pinned(sc.pinned_before);
            self.pinned.set(sc.pinned_before);
            ui.set_pinned(sc.pinned_before);
        }
        ui.invoke_focus_list();
    }

    /// 今の設定を反映する（パネル・トリガー・ホットキーと、パネルの中身）。ホットキーの失敗は画面の下に出す
    fn apply_all(&self) {
        let errors = crate::apply_settings(&self.settings.borrow());
        self.apply_view_settings();
        self.apply_views();
        super::picker::sync(self);
        crate::toast::set_enabled(self.settings.borrow().show_notifications);
        // ホットキーの欄に入力中は、登録し直したホットキーをまた外す
        if CAPTURING.with(|c| c.get()) {
            crate::suspend_hotkeys(true);
        }
        let ui = self.ui();
        let api = ui.global::<SettingsApi>();
        api.set_message(errors.join(" ").into());
        api.set_message_ok(false);
    }

    /// 画面の値が変わった
    fn settings_changed(&self) {
        let d = self.ui().global::<SettingsApi>().get_data();
        from_data(&d, &mut self.settings.borrow_mut());
        // カスタムテーマの名前・色を変えたら一覧の見本も変える
        self.fill_themes();
        self.apply_all();
    }

    fn fill_themes(&self) {
        let items = theme_items(&self.settings.borrow());
        let ui = self.ui();
        let api = ui.global::<SettingsApi>();
        let model = api.get_themes();
        // 数が同じなら行ごとに入れ替える（一覧を作り直すと、見本の上のホバー等が消えるため）
        if model.row_count() == items.len() {
            for (i, it) in items.into_iter().enumerate() {
                if model.row_data(i).as_ref() != Some(&it) {
                    model.set_row_data(i, it);
                }
            }
        } else {
            api.set_themes(ModelRc::new(VecModel::from(items)));
        }
    }

    fn settings_ok(&self) {
        let ui = self.ui();
        let api = ui.global::<SettingsApi>();
        // キー操作で変えたスライダーなど、changed を通らなかった値も拾う
        from_data(&api.get_data(), &mut self.settings.borrow_mut());
        // 開いている間に外で書き換えられていたら、読み直したものに設定画面の項目だけを写して保存する
        // （お気に入り等を手で書き換えた内容を消さないため）。読めなければ何も変えずに知らせる
        let now = super::settings_file_mtime();
        if now != [None; 3] && now != self.settings_mtime.get() {
            let read = settings::read_dir(&settings::settings_dir(), &mut self.settings.borrow_mut());
            match read {
                Ok(mut fresh) => {
                    settings::copy_screen_fields(&self.settings.borrow(), &mut fresh);
                    *self.settings.borrow_mut() = fresh;
                }
                Err(settings::ReadError::Missing) => {}
                Err(settings::ReadError::Unreadable(e) | settings::ReadError::Invalid(e)) => {
                    api.set_message(format!("設定ファイルを読み直せないため、保存できません（書式を確認してください）: {e}").into());
                    return;
                }
            }
        }
        // 自動起動の登録・解除（失敗したら画面を閉じずに知らせる）
        let want = self.settings.borrow().run_at_startup;
        if want != crate::startup::is_enabled() {
            if let Err(e) = crate::startup::set_enabled(want) {
                api.set_message(format!("自動起動を変更できませんでした: {e}").into());
                return;
            }
        }
        // 確定したので、保存で開いたときの値に戻さないようにする
        SCREEN.with(|c| {
            if let Some(sc) = c.borrow_mut().as_mut() {
                sc.orig = None;
            }
        });
        self.save_settings();
        self.apply_all();
        self.close_settings();
    }

    fn settings_cancel(&self) {
        let orig = SCREEN.with(|c| c.borrow().as_ref().and_then(|s| s.orig.clone()));
        if let Some(orig) = orig {
            settings::copy_screen_fields(&orig, &mut self.settings.borrow_mut());
            self.apply_all();
        }
        self.close_settings();
    }

    /// パネルが閉じたとき。設定画面が開いていればキャンセル扱いで閉じる（閉じると固定が外れ、
    /// 開き直すと外のクリック等で閉じるようになるため）。固定は外れたままにする
    pub(super) fn settings_screen_hidden(&self) {
        let open = SCREEN.with(|c| match c.borrow_mut().as_mut() {
            Some(sc) => {
                sc.pinned_before = false;
                true
            }
            None => false,
        });
        if open {
            self.settings_cancel();
        }
    }

    /// すべての項目を既定値に戻す（自動起動はそのまま。お気に入り・ペイン・ツリーの開閉は設定画面の項目ではないので残る）
    fn settings_reset(&self) {
        {
            let mut s = self.settings.borrow_mut();
            let autostart = s.run_at_startup;
            let tree = s.show_tree();
            let themes = s.custom_themes();
            settings::copy_screen_fields(&defaults(), &mut s);
            s.run_at_startup = autostart;
            // ツリーの開閉と、作ったカスタムテーマは残す
            s.set_ext(settings::KEY_SHOW_TREE, tree.into());
            if !themes.is_empty() {
                s.set_custom_themes(&themes);
            }
        }
        self.fill_screen();
        self.apply_all();
    }

    /// 設定画面の表示を今の設定に合わせる
    fn fill_screen(&self) {
        let ui = self.ui();
        let api = ui.global::<SettingsApi>();
        let s = self.settings.borrow();
        api.set_data(to_data(&s));
        api.set_tags(ModelRc::new(VecModel::from(tag_items(&s))));
        api.set_cmds(ModelRc::new(VecModel::from(cmd_items(&s.command_bar()))));
        api.set_themes(ModelRc::new(VecModel::from(theme_items(&s))));
        drop(s);
        self.mark_lists();
    }

    /// 色の印のラベル・コマンドバーの構成が、既定値と違うかを画面に知らせる（既定から変わった項目の印）
    fn mark_lists(&self) {
        let d = defaults();
        let (tags, cmds) = {
            let s = self.settings.borrow();
            (s.tag_labels() != d.tag_labels(), s.command_bar() != d.command_bar())
        };
        let ui = self.ui();
        let api = ui.global::<SettingsApi>();
        api.set_tags_changed(tags);
        api.set_cmds_changed(cmds);
    }

    /// 今の色（1=グループの既定色、2〜7=カスタムテーマのアクセント・パネル全体・ペイン・サイドバー・コマンドバー・トリガー領域）
    fn color_of(&self, which: i32) -> String {
        let s = self.settings.borrow();
        match which {
            1 => s.favorites_group_color.clone(),
            k => {
                let th = s.current_theme();
                let c = theme_colors(&th);
                color_text(c[[4, 0, 1, 2, 3, 5][(k - 2).clamp(0, 5) as usize]])
            }
        }
    }

    /// 色を決める（color_of と同じ番号。カスタムテーマの色は、カスタムテーマを選んでいるときだけ）
    fn set_color(&self, which: i32, c: String) {
        {
            let mut s = self.settings.borrow_mut();
            match which {
                1 => s.favorites_group_color = c,
                k => {
                    let ThemeChoice::Custom(i) = s.theme_choice() else { return };
                    let mut themes = s.custom_themes();
                    let Some(th) = themes.get_mut(i) else { return };
                    match k {
                        2 => th.accent = c,
                        3 => th.panel = c,
                        4 => th.pane = c,
                        5 => th.sidebar = c,
                        6 => th.command_bar = c,
                        _ => th.trigger = c,
                    }
                    s.set_custom_themes(&themes);
                }
            }
        }
        self.ui().global::<SettingsApi>().set_data(to_data(&self.settings.borrow()));
        self.fill_themes();
        self.apply_all();
    }

    fn pick_color(&self, which: i32) {
        // 画面にだけ入っている値（キー操作で変えたスライダー等）を、下の set_data で消さないよう先に拾う
        from_data(&self.ui().global::<SettingsApi>().get_data(), &mut self.settings.borrow_mut());
        let current = self.color_of(which);
        panel::set_suppress(true);
        let picked = shell::choose_color(self.hwnd.get(), &current);
        panel::set_suppress(false);
        // 色を選んでいる間にパネルが閉じられたら（設定画面はキャンセル済み）何もしない
        let Some(c) = picked.filter(|_| is_open()) else { return };
        self.set_color(which, c);
    }

    /// 16 進数の欄に入力した色（"#RRGGBB" か "RRGGBB"。読めなければ何もしない）
    fn hex_color(&self, which: i32, text: &str) {
        let t = text.trim();
        let t = t.strip_prefix('#').unwrap_or(t);
        if t.len() != 6 || u32::from_str_radix(t, 16).is_err() {
            return;
        }
        let c = format!("#{}", t.to_ascii_uppercase());
        if parse_color(&c) == parse_color(&self.color_of(which)) {
            return;
        }
        from_data(&self.ui().global::<SettingsApi>().get_data(), &mut self.settings.borrow_mut());
        self.set_color(which, c);
    }

    // -------------------------------------------------------- テーマ

    /// テーマを選ぶ（一覧の番号）
    fn theme_select(&self, k: i32) {
        let ui = self.ui();
        let api = ui.global::<SettingsApi>();
        // 今のカスタムテーマへの変更を先に拾う
        from_data(&api.get_data(), &mut self.settings.borrow_mut());
        self.settings.borrow_mut().set_theme_choice(theme_choice_of(k));
        api.set_data(to_data(&self.settings.borrow()));
        self.fill_themes();
        self.apply_all();
    }

    /// カスタムテーマを足して選ぶ
    fn add_theme(&self, th: ThemeDef) {
        let n = {
            let mut s = self.settings.borrow_mut();
            let mut themes = s.custom_themes();
            themes.push(th);
            s.set_custom_themes(&themes);
            themes.len()
        };
        self.theme_select((PRESETS.len() + n - 1) as i32);
    }

    /// 新しいカスタムテーマ（今のテーマの写し）
    fn theme_new(&self) {
        from_data(&self.ui().global::<SettingsApi>().get_data(), &mut self.settings.borrow_mut());
        let (mut th, names) = {
            let s = self.settings.borrow();
            (s.current_theme(), s.custom_themes().into_iter().map(|t| t.name).collect::<Vec<_>>())
        };
        th.name = (1..).map(|n| format!("カスタム {n}")).find(|n| !names.contains(n)).unwrap_or_default();
        self.add_theme(th);
    }

    /// 選んでいるカスタムテーマを消す（キャンセルで戻る）
    fn theme_delete(&self) {
        from_data(&self.ui().global::<SettingsApi>().get_data(), &mut self.settings.borrow_mut());
        let ThemeChoice::Custom(i) = self.settings.borrow().theme_choice() else { return };
        {
            let mut s = self.settings.borrow_mut();
            let mut themes = s.custom_themes();
            if i < themes.len() {
                themes.remove(i);
            }
            s.set_custom_themes(&themes);
        }
        // 消したら、その下地のビルトイン（ダーク／ライト）にする
        let light = self.ui().global::<SettingsApi>().get_data().t_base == 0;
        self.settings.borrow_mut().set_theme_choice(ThemeChoice::Preset(light as usize));
        self.ui().global::<SettingsApi>().set_data(to_data(&self.settings.borrow()));
        self.fill_themes();
        self.apply_all();
    }

    /// 今のテーマを書き出す
    fn theme_export(&self) {
        from_data(&self.ui().global::<SettingsApi>().get_data(), &mut self.settings.borrow_mut());
        let th = self.settings.borrow().current_theme();
        let name = format!("{}.json", safe_file_name(&th.name));
        let Some(file) = self.choose_file(true, "テーマを書き出す", &name) else { return };
        let r = serde_json::to_string_pretty(&th).map_err(|e| e.to_string()).and_then(|j| settings::write_file(std::path::Path::new(&file), &j));
        self.report(r.map(|_| format!("テーマを書き出しました: {file}")));
    }

    /// テーマのファイルを読み込み、カスタムテーマとして足す
    fn theme_import(&self) {
        let Some(file) = self.choose_file(false, "テーマを読み込む", "") else { return };
        let r = read_json(&file).and_then(|v| {
            // テーマの項目が 1 つも無いファイル（別の設定のファイル等）は読まない
            if !["Base", "Panel", "Pane", "Sidebar", "CommandBar", "Accent"].iter().any(|k| v.get(*k).is_some()) {
                return Err("テーマのファイルではありません".to_string());
            }
            serde_json::from_value::<ThemeDef>(v).map_err(|e| e.to_string())
        });
        match r {
            Ok(mut th) => {
                if th.name.trim().is_empty() {
                    th.name = "読み込んだテーマ".into();
                }
                from_data(&self.ui().global::<SettingsApi>().get_data(), &mut self.settings.borrow_mut());
                let name = th.name.clone();
                self.add_theme(th);
                self.report(Ok(format!("テーマ「{name}」を読み込みました（OK で確定します）")));
            }
            Err(e) => self.report(Err(format!("テーマを読み込めませんでした: {e}"))),
        }
    }

    // -------------------------------------------------------- 設定の書き出し・読み込み（0=設定画面の項目、1=お気に入り、2=前回のペイン構成）

    fn choose_file(&self, save: bool, title: &str, name: &str) -> Option<String> {
        panel::set_suppress(true);
        let r = shell::choose_json_file(self.hwnd.get(), save, title, name);
        panel::set_suppress(false);
        match r {
            // 選んでいる間にパネルが閉じられたら（設定画面はキャンセル済み）何もしない
            Ok(f) => f.filter(|_| is_open()),
            Err(e) => {
                self.report(Err(e));
                None
            }
        }
    }

    /// 画面の下に結果を出す
    fn report(&self, r: Result<String, String>) {
        let ok = r.is_ok();
        let text = r.unwrap_or_else(|e| e);
        let ui = self.ui();
        let api = ui.global::<SettingsApi>();
        api.set_message(text.into());
        api.set_message_ok(ok);
    }

    fn data_export(&self, kind: i32) {
        from_data(&self.ui().global::<SettingsApi>().get_data(), &mut self.settings.borrow_mut());
        let (title, name) = match kind {
            0 => ("設定を書き出す", settings::SETTINGS_FILE),
            1 => ("お気に入りを書き出す", settings::FAVORITES_FILE),
            _ => ("ペイン構成を書き出す", settings::PANES_FILE),
        };
        let Some(file) = self.choose_file(true, title, name) else { return };
        let r = {
            let s = self.settings.borrow();
            match kind {
                0 => settings::main_json(&s),
                1 => settings::favorites_json(&s),
                _ => settings::panes_json(&s),
            }
        };
        let r = r.and_then(|j| settings::write_file(std::path::Path::new(&file), &j));
        self.report(r.map(|_| format!("書き出しました: {file}")));
    }

    fn data_import(&self, kind: i32) {
        let title = match kind {
            0 => "設定を読み込む",
            1 => "お気に入りを読み込む",
            _ => "ペイン構成を読み込む",
        };
        let Some(file) = self.choose_file(false, title, "") else { return };
        let v = match read_json(&file) {
            Ok(v) => v,
            Err(e) => return self.report(Err(format!("読み込めませんでした: {e}"))),
        };
        // 別の種類のファイルを読んで、中身を空にしてしまわないよう、その種類の項目があるか確かめる
        let key = match kind {
            0 => "Edge",
            1 => "Favorites",
            _ => "Panes",
        };
        if v.get(key).is_none() {
            return self.report(Err(format!("{title}ことができません: このファイルには {key} の項目がありません")));
        }
        match kind {
            0 => {
                let imported = match serde_json::from_value::<AppSettings>(v) {
                    Ok(mut s) => {
                        s.migrate_theme();
                        s
                    }
                    Err(e) => return self.report(Err(format!("読み込めませんでした: {e}"))),
                };
                {
                    let mut s = self.settings.borrow_mut();
                    // 自動起動はこの PC の登録のまま（OK で確定するまでは画面だけ変わる）
                    let autostart = s.run_at_startup;
                    // カスタムテーマは置き換えず、手元のものに読み込んだもの（同じ内容のものを除く）を足す
                    let mut themes = s.custom_themes();
                    for th in imported.custom_themes() {
                        if !themes.contains(&th) {
                            themes.push(th);
                        }
                    }
                    // 読み込んだ設定で選んでいたカスタムテーマを、足したあとの一覧で選ぶ
                    let choice = match imported.theme_choice() {
                        ThemeChoice::Custom(_) => {
                            let th = imported.current_theme();
                            ThemeChoice::Custom(themes.iter().position(|t| *t == th).unwrap_or(0))
                        }
                        c => c,
                    };
                    settings::copy_screen_fields(&imported, &mut s);
                    s.run_at_startup = autostart;
                    s.set_custom_themes(&themes);
                    s.set_theme_choice(choice);
                }
                self.fill_screen();
                self.apply_all();
                self.report(Ok("設定を読み込みました。OK で確定し、キャンセルで元に戻ります".into()));
            }
            1 => {
                let f: settings::FavoritesFile = match serde_json::from_value(v) {
                    Ok(f) => f,
                    Err(e) => return self.report(Err(format!("読み込めませんでした: {e}"))),
                };
                // 確かめている間にパネルが閉じられたら（設定画面はキャンセル済み）何もしない
                if !self.confirm("お気に入りを、読み込んだ内容で置き換えます（キャンセルでは戻りません）。よろしいですか？") || !is_open() {
                    return;
                }
                let n = f.favorites.len();
                let ok = self.edit_favs(false, |favs| {
                    *favs = f.favorites;
                    true
                });
                self.report(if ok {
                    Ok(format!("お気に入りを読み込みました（{n} 件）"))
                } else {
                    Err("お気に入りを置き換えられませんでした（設定ファイルを読み直せません。書式を確認してください）".into())
                });
            }
            _ => {
                let p: settings::PanesFile = match serde_json::from_value(v) {
                    Ok(p) => p,
                    Err(e) => return self.report(Err(format!("読み込めませんでした: {e}"))),
                };
                if p.panes.is_empty() {
                    return self.report(Err("ペインが 1 つも入っていません".into()));
                }
                if !self.confirm("開いているペインを、読み込んだ構成に置き換えます（キャンセルでは戻りません）。よろしいですか？") || !is_open() {
                    return;
                }
                self.report(if self.load_panes(&p.panes) {
                    Ok("ペイン構成を読み込みました".into())
                } else {
                    Err("ペイン構成を開きましたが、保存できませんでした（設定ファイルを読み直せません。書式を確認してください）".into())
                });
            }
        }
    }

    fn hotkey_key(&self, which: i32) {
        let Some(text) = crate::hotkey::pressed() else { return };
        self.set_hotkey_text(which, text);
    }

    fn set_hotkey_text(&self, which: i32, text: String) {
        let ui = self.ui();
        let api = ui.global::<SettingsApi>();
        let mut d = api.get_data();
        match which {
            0 => d.hotkey = text.into(),
            1 => d.pause_hotkey = text.into(),
            2 => d.pin_hotkey = text.into(),
            3 => d.new_pane_hotkey = text.into(),
            _ => d.new_window_hotkey = text.into(),
        }
        api.set_data(d);
        self.settings_changed();
    }

    fn tag_edited(&self, i: usize, text: &str) {
        {
            let mut s = self.settings.borrow_mut();
            let mut labels = s.tag_labels();
            if let Some(l) = labels.get_mut(i) {
                *l = text.to_string();
            }
            // 空にしたものは既定のラベルに戻す（保存は空のまま。表示は tag_labels で既定になる）
            s.set_tag_labels(&labels);
        }
        self.render_favs();
        self.mark_lists();
    }

    /// コマンドバーの構成を変える
    fn edit_cmds(&self, f: impl FnOnce(&mut Vec<CmdSlot>)) {
        let mut slots = self.settings.borrow().command_bar();
        f(&mut slots);
        self.settings.borrow_mut().set_command_bar(&slots);
        self.ui().global::<SettingsApi>().set_cmds(ModelRc::new(VecModel::from(cmd_items(&slots))));
        self.apply_view_settings();
        self.mark_lists();
    }

    // -------------------------------------------------------- コマンドバーのボタン

    /// コマンドバーのボタン・「…」のメニューの項目を実行する。x, y はメニューを出す位置
    pub(super) fn command(&self, id: &str, x: f32, y: f32) {
        let slot = self.cur();
        match id {
            "new" => self.new_folder(),
            "new-menu" => self.new_menu(x, y),
            "open" => self.open_selected(),
            "open-with" => self.open_with_menu(x, y),
            "cut" => self.copy_to_clipboard(true),
            "copy" => self.copy_to_clipboard(false),
            "paste" => self.paste(),
            "rename" => self.rename_selected(),
            // Shift を押しながらなら完全に削除（エクスプローラーと同じ。確認は OS が出す）
            "delete" => self.delete(unsafe {
                use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_SHIFT};
                GetKeyState(VK_SHIFT.0 as i32) < 0
            }),
            "undo" => self.undo(),
            "redo" => self.redo(),
            "select-all" => self.select_all(),
            "select-none" => self.clear_selection(slot),
            "invert-selection" => self.invert_selection(),
            "properties" => self.properties(),
            "go-pc" => {
                self.navigate(slot, String::new(), true);
            }
            "copy-path" | "open-terminal" | "open-in-explorer" | "add-favorite" => self.more_action(id),
            // 設定画面のコマンドバーの構成を開く
            "customize-bar" => {
                self.open_settings();
                if self.ui().get_settings_open() {
                    self.ui().global::<SettingsApi>().set_page(4);
                }
            }
            _ => {}
        }
    }

    /// その他の操作 …: 設定で「… の中」にしたボタン
    pub(super) fn more_menu(&self, x: f32, y: f32) {
        // "|" は区切り線（続けて出さない・端に出さない）
        let mut ids: Vec<String> = Vec::new();
        let mut pending_sep = false;
        for c in self.settings.borrow().command_bar() {
            match c {
                CmdSlot::Sep(Place::More) => pending_sep = !ids.is_empty(),
                CmdSlot::Button(id, Place::More) => {
                    if pending_sep {
                        ids.push("|".into());
                        pending_sep = false;
                    }
                    ids.push(id);
                }
                _ => {}
            }
        }
        // 新しいフォルダー・開くは、バーの横の矢印のメニュー（新規作成・プログラムから開く）を後ろに添える。
        // 「新規作成」はシェルのメニューなので、押したら OS のメニューを横に出す
        let dir = self.p(self.cur()).path.borrow().clone();
        let open_with = if ids.iter().any(|id| id == "open") { self.open_with_items() } else { None };
        let mut entries = Vec::new();
        // entries の番号 → コマンドの ID（"new-menu"、"open-with" は添えた行）
        let mut ids_of: Vec<String> = Vec::new();
        for id in &ids {
            if id == "|" {
                entries.push(super::menu::Entry::new("-"));
                ids_of.push(String::new());
                continue;
            }
            entries.push(super::menu::Entry { glyph: cmd_info(id).0.into(), ..super::menu::Entry::new(cmd_label(id)) });
            ids_of.push(id.clone());
            match id.as_str() {
                "new" if !dir.is_empty() => {
                    entries.push(super::menu::Entry { arrow: true, glyph: "\u{E710}".into(), ..super::menu::Entry::new("新規作成") });
                    ids_of.push("new-menu".into());
                }
                "open" => {
                    if let Some((_, _, sub, icons)) = &open_with {
                        let sub = sub
                            .iter()
                            .enumerate()
                            .map(|(i, (label, bold))| super::menu::Entry {
                                label: label.clone(),
                                bold: *bold,
                                icon: icons.get(i).cloned().unwrap_or_default(),
                                ..Default::default()
                            })
                            .collect();
                        entries.push(super::menu::Entry { sub, glyph: "\u{E7AC}".into(), ..super::menu::Entry::new("プログラムから開く") });
                        ids_of.push("open-with".into());
                    }
                }
                _ => {}
            }
        }
        // 末尾: 設定画面のコマンドバーの構成へ
        if !entries.is_empty() {
            entries.push(super::menu::Entry::new("-"));
            ids_of.push(String::new());
        }
        entries.push(super::menu::Entry { glyph: "\u{E713}".into(), ..super::menu::Entry::new("コマンドバーをカスタマイズ…") });
        ids_of.push("customize-bar".into());
        self.popup(x, y, entries, move |a, pick| match pick {
            super::menu::Pick::Item(k, px, py) => match ids_of.get(k).map(String::as_str) {
                Some("new-menu") => a.command("new-menu", px, py),
                Some(id) => a.command(id, x, y),
                None => {}
            },
            super::menu::Pick::Sub(i, j) => {
                if let (Some("open-with"), Some((files, handlers, _, _))) = (ids_of.get(i).map(String::as_str), &open_with) {
                    a.open_with_pick(files, handlers, j);
                }
            }
        });
    }

    /// パスのコピー、ターミナルで開く、標準エクスプローラーで開く、お気に入りに追加
    fn more_action(&self, id: &str) {
        let pane = self.p(self.cur());
        let dir = pane.path.borrow().clone();
        let selected = pane.model.selected_paths();
        let hwnd = self.hwnd.get();
        // 選んだ項目が無ければ表示中のフォルダーを対象にする
        let targets: Vec<String> = if selected.is_empty() { vec![dir.clone()] } else { selected.clone() };
        let r = match id {
            "copy-path" => {
                if dir.is_empty() && selected.is_empty() {
                    return;
                }
                // エクスプローラーの「パスのコピー」と同じく、" で囲んで改行で区切る
                let text = targets.iter().map(|p| format!("\"{p}\"")).collect::<Vec<_>>().join("\r\n");
                shell::set_clipboard_text(hwnd, &text).map(|_| self.set_status(format!("{} 件のパスをコピーしました", targets.len()), false))
            }
            "open-terminal" => {
                // フォルダーを 1 つだけ選んでいればそこで、ほかは表示中のフォルダーで開く
                let one_dir = self.single_selected_dir();
                match one_dir.or_else(|| (!dir.is_empty()).then(|| dir.clone())) {
                    Some(d) => shell::open_terminal(hwnd, &d),
                    None => return,
                }
            }
            "open-in-explorer" => {
                if dir.is_empty() {
                    shell::open_in_explorer(hwnd, PC_PARSING_NAME, &[])
                } else {
                    shell::open_in_explorer(hwnd, &dir, &selected)
                }
            }
            "add-favorite" => {
                // ファイルも追加できる（お気に入りで押すと既定のアプリで開く）
                if selected.is_empty() && dir.is_empty() {
                    return;
                }
                super::add_favorites(targets);
                Ok(())
            }
            _ => Ok(()),
        };
        if let Err(e) = r {
            self.set_status(e, true);
        }
    }
}

/// 設定画面の操作をつなぐ
pub(super) fn bind(ui: &crate::Panel) {
    ui.on_open_settings(|| with(|a| a.open_settings()));
    ui.on_command(|id, x, y| later(move |a| a.command(&id, x, y)));
    let api = ui.global::<SettingsApi>();
    api.on_changed(|| with(|a| a.settings_changed()));
    api.on_ok(|| later(|a| a.settings_ok()));
    api.on_cancel(|| later(|a| a.settings_cancel()));
    api.on_reset(|| with(|a| a.settings_reset()));
    // 色を選ぶ画面はクリックの処理を抜けてから出す
    api.on_pick_color(|w| later(move |a| a.pick_color(w)));
    api.on_hex_color(|w, t| with(|a| a.hex_color(w, &t)));
    api.on_hex_of(|c| color_text(c).into());
    api.on_theme_select(|k| with(|a| a.theme_select(k)));
    // ファイルを選ぶ画面・確認はクリックの処理を抜けてから出す
    api.on_theme_new(|| with(|a| a.theme_new()));
    api.on_theme_delete(|| with(|a| a.theme_delete()));
    api.on_theme_export(|| later(|a| a.theme_export()));
    api.on_theme_import(|| later(|a| a.theme_import()));
    api.on_data_export(|k| later(move |a| a.data_export(k)));
    api.on_data_import(|k| later(move |a| a.data_import(k)));
    api.on_hotkey_focus(|on| {
        if CAPTURING.with(|c| c.replace(on)) != on {
            crate::suspend_hotkeys(on);
        }
    });
    api.on_hotkey_key(|w| with(|a| a.hotkey_key(w)));
    api.on_hotkey_clear(|w| with(|a| a.set_hotkey_text(w, String::new())));
    api.on_open_settings_folder(super::open_settings_folder);
    api.on_check_update(|| crate::update::check(true));
    api.on_apply_update(crate::update::apply);
    api.on_tag_edited(|i, t| with(|a| a.tag_edited(i as usize, &t)));
    // 番号は一覧（枠の見出しを含む 1 列）の行の番号
    api.on_cmd_move(|from, to| {
        with(|a| {
            a.edit_cmds(|slots| {
                let mut rows = cmd_rows(slots);
                move_row(&mut rows, from as usize, to as usize);
                *slots = slots_of(&rows);
            })
        })
    });
    // 区切り線はバーの枠の終わりに足す
    api.on_cmd_add_sep(|| {
        with(|a| {
            a.edit_cmds(|slots| {
                let last_bar = slots.iter().rposition(|c| matches!(c, CmdSlot::Button(_, Place::Bar) | CmdSlot::Sep(Place::Bar)));
                slots.insert(last_bar.map_or(0, |i| i + 1), CmdSlot::Sep(Place::Bar));
            })
        })
    });
    api.on_cmd_remove(|i| {
        with(|a| {
            a.edit_cmds(|slots| {
                let mut rows = cmd_rows(slots);
                if matches!(rows.get(i as usize), Some(CmdRow::Slot(CmdSlot::Sep(_)))) {
                    rows.remove(i as usize);
                }
                *slots = slots_of(&rows);
            })
        })
    });
    api.on_cmd_reset(|| with(|a| a.edit_cmds(|slots| *slots = settings::default_command_bar())));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bar_items_drop_extra_separators() {
        let slots = vec![
            CmdSlot::Sep(Place::Bar),
            CmdSlot::Button("cut".into(), Place::Bar),
            CmdSlot::Sep(Place::Bar),
            CmdSlot::Sep(Place::Bar),
            CmdSlot::Button("copy-path".into(), Place::More),
            CmdSlot::Sep(Place::More),
            CmdSlot::Sep(Place::Bar),
            CmdSlot::Button("copy".into(), Place::Bar),
            CmdSlot::Sep(Place::Bar),
        ];
        let ids: Vec<String> = bar_items(&slots).iter().map(|b| if b.sep { "|".into() } else { b.id.to_string() }).collect();
        assert_eq!(ids, ["cut", "|", "copy"]);
    }

    #[test]
    fn command_rows_move_between_zones() {
        let b = |id: &str, p| CmdSlot::Button(id.into(), p);
        let slots = vec![b("cut", Place::Bar), CmdSlot::Sep(Place::Bar), b("copy", Place::Bar), b("copy-path", Place::More), b("go-pc", Place::Hidden)];
        let mut rows = cmd_rows(&slots);
        // 見出し(バー) cut | copy 見出し(…) copy-path 見出し(表示しない) go-pc
        assert_eq!(rows.len(), 8);
        assert_eq!(slots_of(&rows), slots);
        // go-pc を「…」の枠の先頭へ
        move_row(&mut rows, 7, 5);
        assert_eq!(slots_of(&rows)[3], b("go-pc", Place::More));
        // 区切り線を「表示しない」の枠へ移すと消える
        let mut rows = cmd_rows(&slots);
        move_row(&mut rows, 2, 8);
        assert!(!slots_of(&rows).iter().any(|c| matches!(c, CmdSlot::Sep(_))));
        // 区切り線を「…」の枠へ移すと、… の中の区切り線になる
        let mut rows = cmd_rows(&slots);
        move_row(&mut rows, 2, 6);
        assert_eq!(slots_of(&rows)[2], b("copy-path", Place::More));
        assert_eq!(slots_of(&rows)[3], CmdSlot::Sep(Place::More));
        // 見出しは動かせず、先頭の見出しより前には入らない
        let mut rows = cmd_rows(&slots);
        move_row(&mut rows, 0, 3);
        move_row(&mut rows, 3, 0);
        assert_eq!(rows[0], CmdRow::Header(Place::Bar));
        assert_eq!(rows[1], CmdRow::Slot(b("copy", Place::Bar)));
        // 枠の最後の行と、中身の無い枠の印
        let items = cmd_items(&[b("cut", Place::Bar)]);
        assert!(items[1].last && items[2].header && items[2].empty && items[3].empty);
    }

    #[test]
    fn every_command_has_info() {
        for id in settings::command_ids() {
            assert!(!cmd_info(&id).0.is_empty(), "{id}");
        }
    }

    #[test]
    fn data_round_trip_keeps_settings() {
        let mut s = AppSettings::default();
        s.edge = PanelEdge::Top;
        s.hotkey = "Ctrl+Alt+E".into();
        s.set_pane_arrange(PaneArrange::ToggleOnly);
        let mut t = s.clone();
        from_data(&to_data(&s), &mut t);
        assert_eq!(t.edge, PanelEdge::Top);
        assert_eq!(t.hotkey, "Ctrl+Alt+E");
        assert_eq!(t.pane_arrange(), PaneArrange::ToggleOnly);
        // C# 版で書いた色の書き方は、画面で変えない限りそのまま
        let mut u = s.clone();
        u.favorites_group_color = "#ff37474f".into();
        let mut v = u.clone();
        from_data(&to_data(&u), &mut v);
        assert_eq!(v.favorites_group_color, "#ff37474f");
    }
}
