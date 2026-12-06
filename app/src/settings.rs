//! 設定の読み書き。保存先は exe と同じフォルダの `Settings\`（ポータブル方式。`%APPDATA%` だと
//! ダブルクリック起動時にだけ別の内容が見える環境があったため）。
//!
//! - 3 つのファイルに分ける: `settings.json`（設定画面の項目など）、`favorites.json`（お気に入り）、
//!   `panes.json`（前回のペイン構成）。それぞれ書き出し・読み込みもできる
//! - 以前の 1 ファイルの形（お気に入り・ペインも settings.json に入っている）も読める。次の保存で分かれる
//! - 項目名はパスカルケース、列挙値は名前の文字列。C# 版との互換は考えない（形式は C# 版から引き継いだまま）
//! - 読めなかったときは既定値で続行する。知らない項目は `extra` に保持し、保存時に書き戻す

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// テーマの下地（文字・ボタン等の配色）
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum ThemeMode {
    Light,
    #[default]
    Dark,
}

/// テーマ（下地と、領域ごとの背景色・アクセント色、フォント。色は "#RRGGBB"）。カスタムテーマの保存と書き出しの形
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct ThemeDef {
    pub name: String,
    pub base: ThemeMode,
    pub panel: String,
    pub pane: String,
    pub sidebar: String,
    pub command_bar: String,
    pub accent: String,
    /// 画面の文字のフォント名（空なら既定の Segoe UI Variable）
    pub font: String,
    /// 画面端のトリガー領域の色（空ならアクセント色）
    pub trigger: String,
    /// マウスが乗ったらトリガー領域を光らせる
    pub trigger_highlight: bool,
    /// トリガー領域の不透明度（普段・乗ったとき。1〜255）
    pub trigger_idle_alpha: i32,
    pub trigger_hover_alpha: i32,
}

impl ThemeDef {
    /// トリガー領域の色（決めていなければアクセント色）
    pub fn trigger_color(&self) -> &str {
        if self.trigger.trim().is_empty() {
            &self.accent
        } else {
            &self.trigger
        }
    }
}

impl Default for ThemeDef {
    fn default() -> Self {
        preset(0)
    }
}

/// ビルトインのテーマ（ID、名前、下地、パネル全体・ペイン・サイドバー・コマンドバー・アクセントの色）。先頭が既定
pub const PRESETS: [(&str, &str, ThemeMode, [&str; 5]); 6] = [
    ("Dark", "ダーク", ThemeMode::Dark, ["#1C1C1C", "#1C1C1C", "#1C1C1C", "#1C1C1C", "#0078D4"]),
    ("Light", "ライト", ThemeMode::Light, ["#FAFAFA", "#FAFAFA", "#FAFAFA", "#FAFAFA", "#0078D4"]),
    ("Navy", "ネイビー", ThemeMode::Dark, ["#172131", "#1B2738", "#131C2A", "#1F2C40", "#3D8BFD"]),
    ("Forest", "フォレスト", ThemeMode::Dark, ["#17201A", "#1C2720", "#131B16", "#203026", "#3FA35B"]),
    ("Sepia", "セピア", ThemeMode::Light, ["#F2EADC", "#FBF7F0", "#ECE1CD", "#E6D8C0", "#A0522D"]),
    ("Slate", "スレート", ThemeMode::Light, ["#E8ECF1", "#F7F9FB", "#DFE5EC", "#D9E1EA", "#4A6FA5"]),
];

/// ビルトインのテーマ（範囲外なら既定のダーク）
pub fn preset(i: usize) -> ThemeDef {
    let (_, name, base, c) = PRESETS.get(i).copied().unwrap_or(PRESETS[0]);
    ThemeDef {
        name: name.into(),
        base,
        panel: c[0].into(),
        pane: c[1].into(),
        sidebar: c[2].into(),
        command_bar: c[3].into(),
        accent: c[4].into(),
        font: String::new(),
        // ビルトインのテーマはアクセント色と同じ
        trigger: String::new(),
        trigger_highlight: true,
        trigger_idle_alpha: 1,
        trigger_hover_alpha: 50,
    }
}

/// 選んでいるテーマ
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThemeChoice {
    /// PRESETS の番号
    Preset(usize),
    /// カスタムテーマの番号
    Custom(usize),
}

/// パネルを貼り付ける画面の辺
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum PanelEdge {
    Left,
    Top,
    #[default]
    Right,
    Bottom,
}

/// 画面端の領域をどう操作したらパネルが出るか
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TriggerMode {
    #[default]
    Hover,
    Click,
}

/// パネルを自動で閉じる条件
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum HideMode {
    /// パネルの外がクリックされたら閉じる
    #[default]
    OutsideClick,
    /// マウスがパネルの外に出たら閉じる
    MouseLeave,
    /// 外がクリックされたときも、マウスが外に出たときも閉じる
    OutsideClickOrMouseLeave,
    /// 自動では閉じない
    Never,
}

/// お気に入りを置く側
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum FavoritesSide {
    #[default]
    Left,
    Right,
    Top,
    Bottom,
}

/// 階層お気に入りの 1 ノード。`path` が無いものはグループで、配下に子を持てる
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct FavoriteNode {
    pub name: String,
    /// ナビゲート先。None ならグループ
    pub path: Option<String>,
    pub expanded: bool,
    /// 色（"#RRGGBB"）。グループは行の色、フォルダーは色の印として使う
    pub color: Option<String>,
    pub children: Vec<FavoriteNode>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for FavoriteNode {
    fn default() -> Self {
        Self { name: String::new(), path: None, expanded: true, color: None, children: Vec::new(), extra: Map::new() }
    }
}

impl FavoriteNode {
    pub fn folder(name: &str, path: &str) -> Self {
        Self { name: name.to_string(), path: Some(path.to_string()), ..Default::default() }
    }
}

/// 1 ペインぶんの保存内容（履歴は保存しない）
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct PaneSettings {
    /// ナビゲート先。C# 版では仮想フォルダの場合 "::{GUID}" が入る
    pub path: String,
    pub display_name: String,
    /// C# 版（Vanara）の表示モード名。Rust 版は詳細表示だけなので、読み書きするだけ
    pub view_mode: String,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for PaneSettings {
    fn default() -> Self {
        Self { path: String::new(), display_name: String::new(), view_mode: "Details".into(), extra: Map::new() }
    }
}

/// アプリ全体の設定。既定値は C# 版 `AppSettings` と同じ
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "PascalCase", default)]
pub struct AppSettings {
    // --- 表示位置とサイズ ---
    pub edge: PanelEdge,
    /// 左右に貼り付けたときの幅（作業領域に対する割合）
    pub panel_width_percent: i32,
    /// 上下に貼り付けたときの高さ（作業領域に対する割合）
    pub panel_height_percent: i32,
    /// ペインを左右に並べる（true）か、上下に積む（false）か
    pub side_by_side_panes: bool,

    // --- 開き方 ---
    pub edge_trigger_enabled: bool,
    pub trigger_mode: TriggerMode,
    pub trigger_dwell_ms: i32,
    pub trigger_thickness_px: i32,
    pub trigger_length_percent: i32,
    pub all_monitors: bool,
    pub suppress_on_full_screen: bool,
    pub hotkey: String,
    pub pause_hotkey: String,
    /// コマンドバーに表示するボタンの ID（表示順）
    pub command_bar_buttons: Vec<String>,

    // --- 閉じ方 ---
    pub hide_mode: HideMode,
    pub auto_hide_delay_ms: i32,
    pub open_animation_ms: i32,
    pub close_animation_ms: i32,

    // --- お気に入り ---
    pub show_favorites: bool,
    pub favorites_side: FavoritesSide,
    pub favorites_width: i32,
    pub favorites_height: i32,
    pub tree_above_favorites: bool,
    pub favorites_group_color: String,
    pub favorites: Vec<FavoriteNode>,
    pub expanded_tree_items: Vec<String>,

    // --- ファイルピッカー拡張 ---
    pub file_picker_enabled: bool,

    // --- 外観 ---
    /// 既定の表示（"Details"＝詳細、"Icons"＝アイコン（大きさは IconViewSize））。フォルダーごとに覚えた表示が無いときに使う
    pub default_view_mode: String,
    /// アイコン表示の大きさ（"Small"／"Medium"／"Large"／"ExtraLarge"）。右下のボタンでアイコン表示にしたときの大きさ
    pub icon_view_size: String,
    /// フォルダーごとに覚えた表示（キーは小文字のパス。PC は空文字。値は VIEW_NAMES のどれか）
    pub folder_views: std::collections::BTreeMap<String, String>,

    // --- 起動 ---
    pub run_at_startup: bool,
    pub restore_panes: bool,
    /// 起動・一時停止・一時停止の解除で通知を出す
    pub show_notifications: bool,

    // --- ペイン ---
    pub panes: Vec<PaneSettings>,

    /// C# 版に無い項目や知らない項目。読み込んだまま保存時に書き戻す
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            edge: PanelEdge::Right,
            panel_width_percent: 33,
            panel_height_percent: 45,
            side_by_side_panes: false,
            edge_trigger_enabled: true,
            trigger_mode: TriggerMode::Hover,
            trigger_dwell_ms: 250,
            trigger_thickness_px: 3,
            trigger_length_percent: 60,
            all_monitors: false,
            suppress_on_full_screen: true,
            hotkey: String::new(),
            pause_hotkey: String::new(),
            command_bar_buttons: [
                "back", "forward", "up", "refresh", "new-folder", "open-in-explorer", "copy-path", "open-terminal",
                "add-favorite", "go-pc", "properties",
            ]
            .iter()
            .map(|s| s.to_string())
            .collect(),
            hide_mode: HideMode::OutsideClick,
            auto_hide_delay_ms: 600,
            open_animation_ms: 180,
            close_animation_ms: 180,
            show_favorites: true,
            favorites_side: FavoritesSide::Left,
            favorites_width: 220,
            favorites_height: 160,
            tree_above_favorites: true,
            favorites_group_color: "#37474F".into(),
            favorites: Vec::new(),
            expanded_tree_items: Vec::new(),
            file_picker_enabled: false,
            default_view_mode: "Details".into(),
            icon_view_size: "Large".into(),
            folder_views: std::collections::BTreeMap::new(),
            run_at_startup: false,
            restore_panes: true,
            show_notifications: true,
            panes: Vec::new(),
            extra: Map::new(),
        }
    }
}

impl AppSettings {
    /// 初回起動時の設定（C# 版 `CreateDefault` と同じ内容）
    pub fn create_default() -> Self {
        let home = known_folder(KnownFolder::Profile).unwrap_or_default();
        let docs = known_folder(KnownFolder::Documents).unwrap_or_default();
        let desktop = known_folder(KnownFolder::Desktop).unwrap_or_default();
        Self {
            panes: vec![PaneSettings { path: home.clone(), display_name: home.clone(), ..Default::default() }],
            favorites: vec![
                FavoriteNode::folder("デスクトップ", &desktop),
                FavoriteNode::folder("ドキュメント", &docs),
                FavoriteNode::folder("ユーザーフォルダ", &home),
            ],
            ..Default::default()
        }
    }
}

// ------------------------------------------------------------ C# 版に無い項目（extra に保存する）

/// ペインの並べ方の決め方（値は "ToggleAndWidth" ／ "WidthOnly" ／ "ToggleOnly"）
pub const KEY_PANE_ARRANGE: &str = "PaneArrangeMode";
/// 「ペインを追加」で開くフォルダー（"Active" ／ "PC" ／ "UserFolder" ／ "Custom"）
pub const KEY_NEW_PANE_FOLDER: &str = "NewPaneFolder";
/// NewPaneFolder が "Custom" のときに開くフォルダーのパス
pub const KEY_NEW_PANE_PATH: &str = "NewPanePath";
/// 固定／解除のホットキー（パネルを開いているときだけ効く。空なら使わない）
pub const KEY_PIN_HOTKEY: &str = "PinHotkey";
/// 新しいペインを開くホットキー（既定は使わない）
pub const KEY_NEW_PANE_HOTKEY: &str = "NewPaneHotkey";
/// 新しい単独のウィンドウを開くホットキー（既定は使わない）
pub const KEY_NEW_WINDOW_HOTKEY: &str = "NewWindowHotkey";
/// 固定／解除のホットキーの既定
/// （一時停止によく使う Ctrl+Alt+P と重ならないもの）
const DEFAULT_PIN_HOTKEY: &str = "Ctrl+Alt+F";
/// 一覧に出す列（名前のほかに "Date"・"Type"・"Size"）
pub const KEY_LIST_COLUMNS: &str = "ListColumns";
/// 「検索」ボタンを出すか
pub const KEY_SHOW_SEARCH: &str = "ShowSearchButton";
/// フォルダーツリーの見出しを開いているか（起動時に開いておくか）
pub const KEY_SHOW_TREE: &str = "ShowFolderTree";
/// お気に入りの色の印のラベル（TAG_COLORS の順に 6 つ）
pub const KEY_TAG_LABELS: &str = "FavoriteTagLabels";
/// お気に入りの長い名前を折り返すか
pub const KEY_WRAP_FAV_NAMES: &str = "WrapFavoriteNames";
/// コマンドバーの構成（"id"＝バー、"id:more"＝… の中、"id:hidden"＝出さない、"|"＝バーの区切り線、"|:more"＝… の中の区切り線）
pub const KEY_COMMAND_BAR: &str = "CommandBar";
/// 選んでいるテーマ（PRESETS の ID か、"Custom"）
pub const KEY_THEME_NAME: &str = "ThemeName";
/// カスタムテーマの一覧（ThemeDef の配列）
pub const KEY_CUSTOM_THEMES: &str = "CustomThemes";
/// ThemeName が "Custom" のとき、選んでいるカスタムテーマの番号
pub const KEY_CUSTOM_INDEX: &str = "CustomThemeIndex";
/// 起動時に新しい版があるか確かめるか（既定はオン）
pub const KEY_CHECK_UPDATES: &str = "CheckUpdates";

/// 設定画面で扱う C# 版に無い項目（キャンセル・既定に戻す・保存のときに丸ごと写す）
const SCREEN_EXTRA_KEYS: [&str; 16] = [
    KEY_PANE_ARRANGE,
    KEY_PIN_HOTKEY,
    KEY_NEW_PANE_HOTKEY,
    KEY_NEW_WINDOW_HOTKEY,
    KEY_NEW_PANE_FOLDER,
    KEY_NEW_PANE_PATH,
    KEY_LIST_COLUMNS,
    KEY_SHOW_SEARCH,
    KEY_SHOW_TREE,
    KEY_TAG_LABELS,
    KEY_WRAP_FAV_NAMES,
    KEY_COMMAND_BAR,
    KEY_THEME_NAME,
    KEY_CUSTOM_THEMES,
    KEY_CUSTOM_INDEX,
    KEY_CHECK_UPDATES,
];

/// お気に入りの色の印（色の名前、色、既定のラベル）
pub const TAG_COLORS: [(&str, &str, &str); 6] = [
    ("赤", "#E53935", "重要"),
    ("橙", "#FB8C00", "作業中"),
    ("黄", "#FDD835", "確認待ち"),
    ("緑", "#43A047", "納品"),
    ("青", "#1E88E5", "参考"),
    ("紫", "#8E24AA", "保留"),
];

/// 「ペインを追加」で開くフォルダー
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum NewPaneFolder {
    /// 選択中のペインと同じフォルダー（既定）
    Active,
    Pc,
    UserFolder,
    /// 指定したパス（NewPanePath）
    Custom,
}

/// ペインの並べ方の決め方
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PaneArrange {
    /// 見出しのボタンで左右／上下を切り替え、左右でも幅が足りなければ上下に積む（既定）
    ToggleAndWidth,
    /// 幅が足りれば左右、足りなければ上下（切り替えボタンは出さない）
    WidthOnly,
    /// 見出しのボタンのとおりにする（幅が足りなくても左右に並べる）
    ToggleOnly,
}

/// 一覧に出す列（名前は常に出す）
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ListColumns {
    pub date: bool,
    pub kind: bool,
    pub size: bool,
}

/// コマンドバーのボタンの置き場所
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Place {
    Bar,
    More,
    Hidden,
}

/// コマンドバーの構成の 1 つ（区切り線か、ボタンと置き場所）。区切り線はバーか … の中にだけ置く
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum CmdSlot {
    Sep(Place),
    Button(String, Place),
}

/// コマンドバーに置けるボタン（既定の並び。"|" は区切り線。2026-12-06 ユーザー指定の構成）
const DEFAULT_COMMAND_BAR: [&str; 23] = [
    "new",
    "|",
    "open",
    "|",
    "cut",
    "copy",
    "paste",
    "rename",
    "delete",
    "|",
    "undo",
    "redo",
    "|",
    "copy-path",
    "open-terminal",
    "|",
    "properties",
    "select-all:more",
    "select-none:more",
    "invert-selection:more",
    "open-in-explorer:more",
    "add-favorite:more",
    "go-pc:hidden",
];

/// C# 版の CommandBarButtons の既定（この並びのままなら、Rust 版の既定の構成を使う）
const CSHARP_COMMAND_BAR: [&str; 11] =
    ["back", "forward", "up", "refresh", "new-folder", "open-in-explorer", "copy-path", "open-terminal", "add-favorite", "go-pc", "properties"];

fn parse_slot(s: &str) -> Option<CmdSlot> {
    if s == "|" {
        return Some(CmdSlot::Sep(Place::Bar));
    }
    if s == "|:more" {
        return Some(CmdSlot::Sep(Place::More));
    }
    let (id, place) = match s.split_once(':') {
        Some((id, "more")) => (id, Place::More),
        Some((id, "hidden")) => (id, Place::Hidden),
        Some(_) => return None,
        None => (s, Place::Bar),
    };
    Some(CmdSlot::Button(id.to_string(), place))
}

/// 既定のコマンドバーの構成
pub fn default_command_bar() -> Vec<CmdSlot> {
    DEFAULT_COMMAND_BAR.iter().filter_map(|s| parse_slot(s)).collect()
}

/// コマンドバーのボタンの ID（既定の並び）
pub fn command_ids() -> Vec<String> {
    default_command_bar()
        .into_iter()
        .filter_map(|c| match c {
            CmdSlot::Button(id, _) => Some(id),
            CmdSlot::Sep(_) => None,
        })
        .collect()
}

/// コマンドバーの構成を保存する形にする
pub fn format_command_bar(slots: &[CmdSlot]) -> Vec<String> {
    slots
        .iter()
        .filter_map(|c| {
            Some(match c {
                CmdSlot::Sep(Place::Bar) => "|".to_string(),
                CmdSlot::Sep(Place::More) => "|:more".to_string(),
                CmdSlot::Sep(Place::Hidden) => return None,
                CmdSlot::Button(id, Place::Bar) => id.clone(),
                CmdSlot::Button(id, Place::More) => format!("{id}:more"),
                CmdSlot::Button(id, Place::Hidden) => format!("{id}:hidden"),
            })
        })
        .collect()
}

/// 知らない ID と重複を除き、足りないボタン（新しく増えたもの）は既定の置き場所で末尾に足す
fn normalize_command_bar(mut slots: Vec<CmdSlot>) -> Vec<CmdSlot> {
    let known = command_ids();
    let mut seen = std::collections::HashSet::new();
    slots.retain(|c| match c {
        CmdSlot::Sep(p) => *p != Place::Hidden,
        CmdSlot::Button(id, _) => known.contains(id) && seen.insert(id.clone()),
    });
    for c in default_command_bar() {
        if let CmdSlot::Button(id, _) = &c {
            if !seen.contains(id) {
                slots.push(c);
            }
        }
    }
    slots
}

impl AppSettings {
    fn ext_bool(&self, key: &str, default: bool) -> bool {
        self.extra.get(key).and_then(Value::as_bool).unwrap_or(default)
    }

    fn ext_str(&self, key: &str) -> Option<&str> {
        self.extra.get(key).and_then(Value::as_str)
    }

    pub fn set_ext(&mut self, key: &str, value: Value) {
        self.extra.insert(key.to_string(), value);
    }

    pub fn pane_arrange(&self) -> PaneArrange {
        match self.ext_str(KEY_PANE_ARRANGE) {
            Some("WidthOnly") => PaneArrange::WidthOnly,
            Some("ToggleOnly") => PaneArrange::ToggleOnly,
            _ => PaneArrange::ToggleAndWidth,
        }
    }

    pub fn set_pane_arrange(&mut self, v: PaneArrange) {
        let s = match v {
            PaneArrange::ToggleAndWidth => "ToggleAndWidth",
            PaneArrange::WidthOnly => "WidthOnly",
            PaneArrange::ToggleOnly => "ToggleOnly",
        };
        self.set_ext(KEY_PANE_ARRANGE, s.into());
    }

    /// 「ペインを追加」で開くフォルダー（知らない値なら選択中のペインと同じ）
    pub fn new_pane_folder(&self) -> NewPaneFolder {
        match self.ext_str(KEY_NEW_PANE_FOLDER) {
            Some("PC") => NewPaneFolder::Pc,
            Some("UserFolder") => NewPaneFolder::UserFolder,
            Some("Custom") => NewPaneFolder::Custom,
            _ => NewPaneFolder::Active,
        }
    }

    pub fn set_new_pane_folder(&mut self, v: NewPaneFolder) {
        let s = match v {
            NewPaneFolder::Active => "Active",
            NewPaneFolder::Pc => "PC",
            NewPaneFolder::UserFolder => "UserFolder",
            NewPaneFolder::Custom => "Custom",
        };
        self.set_ext(KEY_NEW_PANE_FOLDER, s.into());
    }

    /// 「ペインを追加」で開くフォルダーを指定したときのパス
    pub fn new_pane_path(&self) -> String {
        self.ext_str(KEY_NEW_PANE_PATH).unwrap_or_default().to_string()
    }

    pub fn set_new_pane_path(&mut self, path: &str) {
        self.set_ext(KEY_NEW_PANE_PATH, path.into());
    }

    /// 固定／解除のホットキー（項目が無ければ既定、空なら使わない）
    pub fn pin_hotkey(&self) -> String {
        self.ext_str(KEY_PIN_HOTKEY).unwrap_or(DEFAULT_PIN_HOTKEY).to_string()
    }

    pub fn set_pin_hotkey(&mut self, text: &str) {
        self.set_ext(KEY_PIN_HOTKEY, text.into());
    }

    pub fn new_pane_hotkey(&self) -> String {
        self.ext_str(KEY_NEW_PANE_HOTKEY).unwrap_or_default().to_string()
    }

    pub fn set_new_pane_hotkey(&mut self, text: &str) {
        self.set_ext(KEY_NEW_PANE_HOTKEY, text.into());
    }

    pub fn new_window_hotkey(&self) -> String {
        self.ext_str(KEY_NEW_WINDOW_HOTKEY).unwrap_or_default().to_string()
    }

    pub fn set_new_window_hotkey(&mut self, text: &str) {
        self.set_ext(KEY_NEW_WINDOW_HOTKEY, text.into());
    }

    pub fn list_columns(&self) -> ListColumns {
        match self.extra.get(KEY_LIST_COLUMNS).and_then(Value::as_array) {
            Some(a) => {
                let has = |n: &str| a.iter().any(|v| v.as_str() == Some(n));
                ListColumns { date: has("Date"), kind: has("Type"), size: has("Size") }
            }
            None => ListColumns { date: true, kind: false, size: true },
        }
    }

    pub fn set_list_columns(&mut self, c: ListColumns) {
        let mut v = Vec::new();
        for (on, name) in [(c.date, "Date"), (c.kind, "Type"), (c.size, "Size")] {
            if on {
                v.push(Value::from(name));
            }
        }
        self.set_ext(KEY_LIST_COLUMNS, Value::Array(v));
    }

    pub fn show_search(&self) -> bool {
        self.ext_bool(KEY_SHOW_SEARCH, true)
    }

    pub fn check_updates(&self) -> bool {
        self.ext_bool(KEY_CHECK_UPDATES, true)
    }

    pub fn show_tree(&self) -> bool {
        self.ext_bool(KEY_SHOW_TREE, false)
    }

    pub fn wrap_fav_names(&self) -> bool {
        self.ext_bool(KEY_WRAP_FAV_NAMES, false)
    }

    /// 色の印のラベル（TAG_COLORS の順）。無い・空のものは既定のラベル
    pub fn tag_labels(&self) -> Vec<String> {
        let saved = self.extra.get(KEY_TAG_LABELS).and_then(Value::as_array);
        TAG_COLORS
            .iter()
            .enumerate()
            .map(|(i, (_, _, def))| {
                saved
                    .and_then(|a| a.get(i))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(def)
                    .to_string()
            })
            .collect()
    }

    pub fn set_tag_labels(&mut self, labels: &[String]) {
        self.set_ext(KEY_TAG_LABELS, Value::Array(labels.iter().map(|s| Value::from(s.trim())).collect()));
    }

    /// 色（"#RRGGBB"）に添えるラベル。決まった 6 色以外は空
    pub fn tag_label(&self, color: &str) -> String {
        TAG_COLORS
            .iter()
            .position(|(_, c, _)| c.eq_ignore_ascii_case(color.trim()))
            .map(|i| self.tag_labels().swap_remove(i))
            .unwrap_or_default()
    }

    /// コマンドバーの構成。無ければ既定の構成に、C# 版で外したボタンを「出さない」として読み替える
    pub fn command_bar(&self) -> Vec<CmdSlot> {
        if let Some(a) = self.extra.get(KEY_COMMAND_BAR).and_then(Value::as_array) {
            return normalize_command_bar(a.iter().filter_map(Value::as_str).filter_map(parse_slot).collect());
        }
        let mut slots = default_command_bar();
        let csharp: Vec<&str> = self.command_bar_buttons.iter().map(String::as_str).collect();
        if csharp != CSHARP_COMMAND_BAR {
            for c in slots.iter_mut() {
                let CmdSlot::Button(id, place) = c else { continue };
                let name = if id == "new" { "new-folder" } else { id.as_str() };
                if !CSHARP_COMMAND_BAR.contains(&name) {
                    continue;
                }
                if !csharp.contains(&name) {
                    *place = Place::Hidden;
                } else if *place == Place::Hidden {
                    *place = Place::More;
                }
            }
        }
        slots
    }

    pub fn set_command_bar(&mut self, slots: &[CmdSlot]) {
        self.set_ext(KEY_COMMAND_BAR, Value::Array(format_command_bar(slots).into_iter().map(Value::from).collect()));
    }

    /// カスタムテーマの一覧（読めない項目は飛ばす）
    pub fn custom_themes(&self) -> Vec<ThemeDef> {
        match self.extra.get(KEY_CUSTOM_THEMES) {
            Some(Value::Array(a)) => a.iter().filter_map(|v| serde_json::from_value(v.clone()).ok()).collect(),
            _ => Vec::new(),
        }
    }

    pub fn set_custom_themes(&mut self, themes: &[ThemeDef]) {
        self.set_ext(KEY_CUSTOM_THEMES, serde_json::to_value(themes).unwrap_or(Value::Array(Vec::new())));
    }

    /// 選んでいるテーマ（無いカスタムテーマや知らない ID なら既定のダーク）
    pub fn theme_choice(&self) -> ThemeChoice {
        match self.ext_str(KEY_THEME_NAME) {
            Some("Custom") => {
                let i = self.extra.get(KEY_CUSTOM_INDEX).and_then(Value::as_u64).unwrap_or(0) as usize;
                if i < self.custom_themes().len() {
                    ThemeChoice::Custom(i)
                } else {
                    ThemeChoice::Preset(0)
                }
            }
            Some(id) => ThemeChoice::Preset(PRESETS.iter().position(|p| p.0 == id).unwrap_or(0)),
            None => ThemeChoice::Preset(0),
        }
    }

    pub fn set_theme_choice(&mut self, c: ThemeChoice) {
        match c {
            ThemeChoice::Preset(i) => {
                self.set_ext(KEY_THEME_NAME, PRESETS.get(i).unwrap_or(&PRESETS[0]).0.into());
                self.extra.remove(KEY_CUSTOM_INDEX);
            }
            ThemeChoice::Custom(i) => {
                self.set_ext(KEY_THEME_NAME, "Custom".into());
                self.set_ext(KEY_CUSTOM_INDEX, (i as u64).into());
            }
        }
    }

    /// 使うテーマ
    pub fn current_theme(&self) -> ThemeDef {
        match self.theme_choice() {
            ThemeChoice::Preset(i) => preset(i),
            ThemeChoice::Custom(i) => self.custom_themes().swap_remove(i),
        }
    }

    /// 以前の形（Theme ＝ System ／ Light ／ Dark、CustomTheme・ThemeColors・AccentColor）をテーマの選択に読み替える
    pub fn migrate_theme(&mut self) {
        // トリガー領域の光らせ方・不透明度はテーマへ移した（前の版の項目は使わない）
        for k in ["HighlightTrigger", "TriggerIdleAlpha", "TriggerHoverAlpha"] {
            self.extra.remove(k);
        }
        const OLD: [&str; 4] = ["Theme", "CustomTheme", "ThemeColors", "AccentColor"];
        if self.extra.contains_key(KEY_THEME_NAME) || !OLD.iter().any(|k| self.extra.contains_key(*k)) {
            return;
        }
        let light = self.ext_str("Theme") == Some("Light");
        let mut def = preset(light as usize);
        if self.ext_bool("CustomTheme", false) {
            let colors = self.extra.get("ThemeColors").cloned().unwrap_or(Value::Null);
            let get = |k: &str| colors.get(k).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
            def.name = "カスタム".into();
            def.panel = get("Panel").unwrap_or(def.panel);
            def.pane = get("Pane").unwrap_or(def.pane);
            def.sidebar = get("Sidebar").unwrap_or(def.sidebar);
            def.command_bar = get("CommandBar").unwrap_or(def.command_bar);
            if let Some(a) = self.ext_str("AccentColor").map(str::trim).filter(|s| !s.is_empty()) {
                def.accent = a.to_string();
            }
            let mut themes = self.custom_themes();
            themes.push(def);
            self.set_custom_themes(&themes);
            self.set_theme_choice(ThemeChoice::Custom(themes.len() - 1));
        } else {
            self.set_theme_choice(ThemeChoice::Preset(light as usize));
        }
        for k in OLD {
            self.extra.remove(k);
        }
    }
}

/// 表示の段階の名前（番号が段階。0＝詳細、1〜4＝小・中・大・特大アイコン）。FolderViews の値
pub const VIEW_NAMES: [&str; 5] = ["Details", "SmallIcons", "MediumIcons", "LargeIcons", "ExtraLargeIcons"];
/// IconViewSize の値（番号 + 1 が表示の段階）
pub const ICON_SIZE_NAMES: [&str; 4] = ["Small", "Medium", "Large", "ExtraLarge"];

/// 表示の段階の名前を番号にする（知らない値は None）
pub fn view_level(name: &str) -> Option<i32> {
    VIEW_NAMES.iter().position(|n| *n == name).map(|i| i as i32)
}

/// 番号を表示の段階の名前にする（範囲外は詳細）
pub fn view_name(level: i32) -> &'static str {
    VIEW_NAMES.get(level as usize).copied().unwrap_or(VIEW_NAMES[0])
}

impl AppSettings {
    /// アイコン表示の大きさの段階（1〜4。知らない値は大）
    pub fn icon_level(&self) -> i32 {
        ICON_SIZE_NAMES.iter().position(|n| *n == self.icon_view_size).map_or(3, |i| i as i32 + 1)
    }

    /// 覚えた表示が無いフォルダーの表示の段階
    pub fn default_view_level(&self) -> i32 {
        match self.default_view_mode.as_str() {
            "Icons" => self.icon_level(),
            m => view_level(m).unwrap_or(0),
        }
    }
}

/// フォルダーごとの表示を覚えるときのキー
pub fn folder_view_key(path: &str) -> String {
    path.trim_end_matches('\\').to_lowercase()
}

/// 設定画面で扱う項目だけを from から to へ写す（お気に入り・ペイン・ツリーの開閉などはそのまま）
pub fn copy_screen_fields(from: &AppSettings, to: &mut AppSettings) {
    to.run_at_startup = from.run_at_startup;
    to.restore_panes = from.restore_panes;
    to.show_notifications = from.show_notifications;
    to.default_view_mode = from.default_view_mode.clone();
    to.icon_view_size = from.icon_view_size.clone();
    to.edge = from.edge;
    to.panel_width_percent = from.panel_width_percent;
    to.panel_height_percent = from.panel_height_percent;
    to.open_animation_ms = from.open_animation_ms;
    to.close_animation_ms = from.close_animation_ms;
    to.edge_trigger_enabled = from.edge_trigger_enabled;
    to.trigger_mode = from.trigger_mode;
    to.trigger_dwell_ms = from.trigger_dwell_ms;
    to.trigger_thickness_px = from.trigger_thickness_px;
    to.trigger_length_percent = from.trigger_length_percent;
    to.all_monitors = from.all_monitors;
    to.suppress_on_full_screen = from.suppress_on_full_screen;
    to.hotkey = from.hotkey.clone();
    to.pause_hotkey = from.pause_hotkey.clone();
    to.hide_mode = from.hide_mode;
    to.auto_hide_delay_ms = from.auto_hide_delay_ms;
    to.show_favorites = from.show_favorites;
    to.favorites_width = from.favorites_width;
    to.favorites_group_color = from.favorites_group_color.clone();
    to.file_picker_enabled = from.file_picker_enabled;
    for key in SCREEN_EXTRA_KEYS {
        match from.extra.get(key) {
            Some(v) => {
                to.extra.insert(key.to_string(), v.clone());
            }
            None => {
                to.extra.remove(key);
            }
        }
    }
}

// ------------------------------------------------------------ 既知のフォルダー

#[derive(Clone, Copy)]
pub enum KnownFolder {
    Profile,
    Documents,
    Desktop,
    Downloads,
    Pictures,
    Music,
    Videos,
}

/// ユーザーフォルダ等の実際のパス（OneDrive へリダイレクトされていてもその先を返す）
pub fn known_folder(kind: KnownFolder) -> Option<String> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{
        FOLDERID_Desktop, FOLDERID_Documents, FOLDERID_Downloads, FOLDERID_Music, FOLDERID_Pictures, FOLDERID_Profile,
        FOLDERID_Videos, SHGetKnownFolderPath, KF_FLAG_DEFAULT,
    };
    let id = match kind {
        KnownFolder::Profile => &FOLDERID_Profile,
        KnownFolder::Documents => &FOLDERID_Documents,
        KnownFolder::Desktop => &FOLDERID_Desktop,
        KnownFolder::Downloads => &FOLDERID_Downloads,
        KnownFolder::Pictures => &FOLDERID_Pictures,
        KnownFolder::Music => &FOLDERID_Music,
        KnownFolder::Videos => &FOLDERID_Videos,
    };
    unsafe {
        let p = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

// ------------------------------------------------------------ 読み書き

/// 読み込みの結果。LoadFailed は「ファイルはあるのに読めなかった」異常系
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LoadResult {
    Loaded,
    FileMissing,
    LoadFailed,
}

/// `Settings` フォルダ（exe と同じフォルダの中）
pub fn settings_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Settings")
}

pub const SETTINGS_FILE: &str = "settings.json";
pub const FAVORITES_FILE: &str = "favorites.json";
pub const PANES_FILE: &str = "panes.json";

/// お気に入りのファイルの中身
#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct FavoritesFile {
    pub favorites: Vec<FavoriteNode>,
}

/// 前回のペイン構成のファイルの中身
#[derive(Serialize, Deserialize, Default)]
#[serde(rename_all = "PascalCase", default)]
pub struct PanesFile {
    pub panes: Vec<PaneSettings>,
}

/// 3 つのファイルの更新時刻（外で書き換えられたかを見分ける）
pub type Stamp = [Option<std::time::SystemTime>; 3];

pub fn stamp() -> Stamp {
    stamp_in(&settings_dir())
}

pub fn stamp_in(dir: &Path) -> Stamp {
    [SETTINGS_FILE, FAVORITES_FILE, PANES_FILE].map(|f| std::fs::metadata(dir.join(f)).and_then(|m| m.modified()).ok())
}

thread_local! {
    /// 起動時に開けなかった（他のアプリが掴んでいた）ファイル（settings・favorites・panes の順）。
    /// 中身を読めていないので、読み直せるまで書かない（空の内容で上書きして消さないため）
    static HELD: std::cell::Cell<[bool; 3]> = const { std::cell::Cell::new([false; 3]) };
}

pub fn load() -> (AppSettings, LoadResult) {
    let (s, r, held) = load_parts(&settings_dir());
    HELD.with(|h| h.set(held));
    (s, r)
}

/// dir の 3 つのファイルを読む。読めなかったファイルは .broken に退避し、その部分は既定値で続ける（試験用）
#[cfg(test)]
pub fn load_from(dir: &Path) -> (AppSettings, LoadResult) {
    let (s, r, _) = load_parts(dir);
    (s, r)
}

/// 書き損じのファイルを退避する（前に退避したものは上書きしない）
fn back_up(file: &Path) {
    let mut to = file.with_extension("json.broken");
    if to.exists() {
        let secs = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        to = file.with_extension(format!("json.broken-{secs}"));
    }
    let _ = std::fs::copy(file, to);
}

/// 読み込みと、開けなかったファイル（settings・favorites・panes の順）
fn load_parts(dir: &Path) -> (AppSettings, LoadResult, [bool; 3]) {
    let mut result = LoadResult::Loaded;
    let mut held = [false; 3];
    let mut failed = |k: usize, file: &Path, e: &ReadError, result: &mut LoadResult| {
        match e {
            ReadError::Invalid(_) => back_up(file),
            ReadError::Unreadable(_) => held[k] = true,
            ReadError::Missing => return,
        }
        *result = LoadResult::LoadFailed;
    };
    let main = dir.join(SETTINGS_FILE);
    let mut s = match read_from(&main) {
        Ok(s) => s,
        Err(e) => {
            if matches!(e, ReadError::Missing) {
                result = LoadResult::FileMissing;
            }
            failed(0, &main, &e, &mut result);
            AppSettings::create_default()
        }
    };
    let favs = dir.join(FAVORITES_FILE);
    match read_part::<FavoritesFile>(&favs) {
        Ok(Some(f)) => s.favorites = f.favorites,
        Ok(None) => {}
        Err(e) => failed(1, &favs, &e, &mut result),
    }
    let panes = dir.join(PANES_FILE);
    match read_part::<PanesFile>(&panes) {
        Ok(Some(p)) => s.panes = p.panes,
        Ok(None) => {}
        Err(e) => failed(2, &panes, &e, &mut result),
    }
    (s, result, held)
}

#[derive(Debug)]
pub enum ReadError {
    Missing,
    /// 開けなかった（他のアプリが掴んでいる等）
    Unreadable(String),
    /// JSON として読めなかった（手編集の書き損じ等）
    Invalid(String),
}

fn read_bytes(file: &Path) -> Result<Vec<u8>, ReadError> {
    match std::fs::read(file) {
        // 手で編集されて BOM が付いていても読めるようにする
        Ok(b) => Ok(b.strip_prefix(b"\xEF\xBB\xBF").map(<[u8]>::to_vec).unwrap_or(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(ReadError::Missing),
        Err(e) => Err(ReadError::Unreadable(e.to_string())),
    }
}

/// settings.json の形のファイルを 1 つ読むだけ（退避や既定値への置き換えはしない）。設定の読み込みにも使う
pub fn read_from(file: &Path) -> Result<AppSettings, ReadError> {
    let text = read_bytes(file)?;
    let mut s = serde_json::from_slice::<AppSettings>(&text).map_err(|e| ReadError::Invalid(e.to_string()))?;
    s.migrate_theme();
    Ok(s)
}

/// お気に入り・ペインのファイルを読む（無ければ None）
pub fn read_part<T: serde::de::DeserializeOwned>(file: &Path) -> Result<Option<T>, ReadError> {
    match read_bytes(file) {
        Ok(text) => serde_json::from_slice::<T>(&text).map(Some).map_err(|e| ReadError::Invalid(e.to_string())),
        Err(ReadError::Missing) => Ok(None),
        Err(e) => Err(e),
    }
}

/// 3 つのファイルを読み直す（起動中に外で書き換えられたとき）。settings.json が無ければ、
/// お気に入り・ペインだけを s へ読み直して Missing を返す
pub fn read_dir(dir: &Path, current: &mut AppSettings) -> Result<AppSettings, ReadError> {
    let mut s = match read_from(&dir.join(SETTINGS_FILE)) {
        Ok(s) => s,
        Err(ReadError::Missing) => {
            read_parts_into(dir, current)?;
            return Err(ReadError::Missing);
        }
        Err(e) => return Err(e),
    };
    read_parts_into(dir, &mut s)?;
    HELD.with(|h| h.set([false; 3]));
    Ok(s)
}

/// お気に入り・ペインのファイルを s へ読む（無いファイルはそのまま）
fn read_parts_into(dir: &Path, s: &mut AppSettings) -> Result<(), ReadError> {
    if let Some(f) = read_part::<FavoritesFile>(&dir.join(FAVORITES_FILE))? {
        s.favorites = f.favorites;
    }
    if let Some(p) = read_part::<PanesFile>(&dir.join(PANES_FILE))? {
        s.panes = p.panes;
    }
    HELD.with(|h| {
        let v = h.get();
        h.set([v[0], false, false]);
    });
    Ok(())
}

/// settings.json に書く中身（お気に入り・ペインを除く）
pub fn main_json(settings: &AppSettings) -> Result<String, String> {
    let mut v = serde_json::to_value(settings).map_err(|e| e.to_string())?;
    if let Value::Object(o) = &mut v {
        o.remove("Favorites");
        o.remove("Panes");
    }
    serde_json::to_string_pretty(&v).map_err(|e| e.to_string())
}

/// 書く。途中で落ちても元のファイルが消えないよう、一時ファイルへ書いてから差し替える
pub fn write_file(file: &Path, text: &str) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let mut temp = file.as_os_str().to_owned();
    temp.push(".tmp");
    let temp = PathBuf::from(temp);
    std::fs::write(&temp, text).map_err(|e| e.to_string())?;
    // Windows の std::fs::rename は既存ファイルを置き換える（MOVEFILE_REPLACE_EXISTING）
    std::fs::rename(&temp, file).map_err(|e| e.to_string())
}

pub fn favorites_json(settings: &AppSettings) -> Result<String, String> {
    serde_json::to_string_pretty(&FavoritesFile { favorites: settings.favorites.clone() }).map_err(|e| e.to_string())
}

pub fn panes_json(settings: &AppSettings) -> Result<String, String> {
    serde_json::to_string_pretty(&PanesFile { panes: settings.panes.clone() }).map_err(|e| e.to_string())
}

/// 保存する。起動時に開けなかったファイルは書かない（読み直せたら書く）
pub fn save(settings: &AppSettings) -> Result<(), String> {
    save_parts(settings, &settings_dir(), HELD.with(|h| h.get()))
}

/// 3 つのファイルに分けて保存する（試験用）
#[cfg(test)]
pub fn save_to(settings: &AppSettings, dir: &Path) -> Result<(), String> {
    save_parts(settings, dir, [false; 3])
}

/// 3 つのファイルに分けて保存する。以前の 1 ファイルの形から移るとき、お気に入り・ペインが消えないよう先に書く
fn save_parts(settings: &AppSettings, dir: &Path, skip: [bool; 3]) -> Result<(), String> {
    if !skip[1] {
        write_file(&dir.join(FAVORITES_FILE), &favorites_json(settings)?)?;
    }
    if !skip[2] {
        write_file(&dir.join(PANES_FILE), &panes_json(settings)?)?;
    }
    if !skip[0] {
        write_file(&dir.join(SETTINGS_FILE), &main_json(settings)?)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// C# 版 v1.1.x が書き出した形式（System.Text.Json、WriteIndented、列挙は文字列、非 ASCII は \u エスケープ）
    const CSHARP_JSON: &str = r##"{
  "Edge": "Left",
  "PanelWidthPercent": 40,
  "PanelHeightPercent": 45,
  "SideBySidePanes": true,
  "EdgeTriggerEnabled": true,
  "TriggerMode": "Click",
  "TriggerDwellMs": 300,
  "TriggerThicknessPx": 3,
  "TriggerLengthPercent": 60,
  "HighlightTrigger": true,
  "TriggerIdleAlpha": 1,
  "TriggerHoverAlpha": 50,
  "TriggerColor": "#0063B1",
  "AllMonitors": false,
  "SuppressOnFullScreen": true,
  "Hotkey": "Ctrl\u002BAlt\u002BE",
  "PauseHotkey": "",
  "CommandBarButtons": [ "back", "forward", "up" ],
  "HideMode": "MouseLeave",
  "AutoHideDelayMs": 600,
  "OpenAnimationMs": 180,
  "CloseAnimationMs": 180,
  "ShowFavorites": true,
  "FavoritesSide": "Right",
  "FavoritesWidth": 220,
  "FavoritesHeight": 160,
  "TreeAboveFavorites": false,
  "FavoritesGroupColor": "#37474F",
  "Favorites": [
    {
      "Name": "\u6848\u4EF6 A",
      "Path": null,
      "Expanded": true,
      "Color": "#1565C0",
      "Children": [
        { "Name": "\u4ED5\u69D8\u66F8", "Path": "D:\\Projects\\A\\spec", "Expanded": true, "Color": "#E53935", "Children": [] }
      ]
    },
    { "Name": "Downloads", "Path": "C:\\Users\\me\\Downloads", "Expanded": true, "Color": null, "Children": [] }
  ],
  "ExpandedTreeItems": [ "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}" ],
  "FilePickerEnabled": false,
  "Theme": "Dark",
  "DefaultViewMode": "Details",
  "RunAtStartup": false,
  "RestorePanes": true,
  "Panes": [ { "Path": "C:\\Users\\me", "DisplayName": "me", "ViewMode": "Details" } ],
  "FutureOption": 42
}"##;

    /// 試験用のフォルダーの中の settings.json
    fn temp_file(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("explolauncher-settings-test-{}-{name}", std::process::id()));
        let _ = std::fs::create_dir_all(&dir);
        dir.join("settings.json")
    }

    #[test]
    fn reads_csharp_settings() {
        let f = temp_file("read");
        std::fs::write(&f, CSHARP_JSON).unwrap();
        let (s, r) = load_from(f.parent().unwrap());
        assert_eq!(r, LoadResult::Loaded);
        assert_eq!(s.edge, PanelEdge::Left);
        assert_eq!(s.panel_width_percent, 40);
        assert_eq!(s.trigger_mode, TriggerMode::Click);
        assert_eq!(s.hide_mode, HideMode::MouseLeave);
        // 以前の Theme はテーマの選択に読み替える
        assert_eq!(s.theme_choice(), ThemeChoice::Preset(0));
        assert!(!s.extra.contains_key("Theme"));
        assert_eq!(s.hotkey, "Ctrl+Alt+E");
        assert_eq!(s.favorites.len(), 2);
        assert!(s.favorites[0].path.is_none());
        assert_eq!(s.favorites[0].name, "案件 A");
        assert_eq!(s.favorites[0].children[0].path.as_deref(), Some(r"D:\Projects\A\spec"));
        assert_eq!(s.panes[0].path, r"C:\Users\me");
        // 知らない項目は保持される
        assert_eq!(s.extra.get("FutureOption"), Some(&Value::from(42)));
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    #[test]
    fn hide_mode_both_is_saved_by_name() {
        let v = serde_json::to_value(HideMode::OutsideClickOrMouseLeave).unwrap();
        assert_eq!(v, Value::from("OutsideClickOrMouseLeave"));
        assert_eq!(serde_json::from_value::<HideMode>(v).unwrap(), HideMode::OutsideClickOrMouseLeave);
    }

    #[test]
    fn view_levels_follow_names() {
        let mut s = AppSettings::default();
        assert_eq!(s.default_view_level(), 0);
        s.default_view_mode = "Icons".into();
        assert_eq!(s.default_view_level(), 3);
        s.icon_view_size = "ExtraLarge".into();
        assert_eq!(s.default_view_level(), 4);
        s.default_view_mode = "SmallIcons".into();
        assert_eq!(s.default_view_level(), 1);
        s.default_view_mode = "Unknown".into();
        assert_eq!(s.default_view_level(), 0);
        assert_eq!(view_name(view_level("MediumIcons").unwrap()), "MediumIcons");
        assert_eq!(view_name(9), "Details");
    }

    #[test]
    fn round_trip_keeps_everything() {
        let f = temp_file("roundtrip");
        std::fs::write(&f, CSHARP_JSON).unwrap();
        let (s, _) = load_from(f.parent().unwrap());
        save_to(&s, f.parent().unwrap()).unwrap();
        let (again, r) = load_from(f.parent().unwrap());
        assert_eq!(r, LoadResult::Loaded);
        assert_eq!(s, again);
        // 項目名はパスカルケース、列挙は名前で保存し、お気に入り・ペインは別のファイルに分ける
        let text = std::fs::read_to_string(&f).unwrap();
        assert!(text.contains("\"PanelWidthPercent\": 40"));
        assert!(text.contains("\"Edge\": \"Left\""));
        assert!(text.contains("\"FutureOption\": 42"));
        assert!(!text.contains("\"Favorites\"") && !text.contains("\"Panes\""));
        let favs = std::fs::read_to_string(f.with_file_name(FAVORITES_FILE)).unwrap();
        assert!(favs.contains("\"Path\": null"));
        let panes = std::fs::read_to_string(f.with_file_name(PANES_FILE)).unwrap();
        assert!(panes.contains(r#""Path": "C:\\Users\\me""#));
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    #[test]
    fn new_pane_folder_values() {
        let mut s = AppSettings::default();
        assert_eq!(s.new_pane_folder(), NewPaneFolder::Active);
        assert_eq!(s.new_pane_path(), "");
        for v in [NewPaneFolder::Pc, NewPaneFolder::UserFolder, NewPaneFolder::Custom, NewPaneFolder::Active] {
            s.set_new_pane_folder(v);
            assert_eq!(s.new_pane_folder(), v);
        }
        s.set_new_pane_folder(NewPaneFolder::Custom);
        s.set_new_pane_path(r"D:\Work");
        let json = serde_json::to_string(&s).unwrap();
        let back: AppSettings = serde_json::from_str(&json).unwrap();
        assert_eq!((back.new_pane_folder(), back.new_pane_path()), (NewPaneFolder::Custom, r"D:\Work".to_string()));
        // 知らない値は選択中のペインと同じ
        s.set_ext(KEY_NEW_PANE_FOLDER, "Bogus".into());
        assert_eq!(s.new_pane_folder(), NewPaneFolder::Active);
    }

    #[test]
    fn theme_choice_and_old_custom_theme() {
        let mut s = AppSettings::default();
        assert_eq!(s.current_theme(), preset(0));
        // トリガー領域の色は、決めていなければアクセント色
        assert_eq!(preset(2).trigger_color(), "#3D8BFD");
        assert_eq!(ThemeDef { trigger: "#123456".into(), ..preset(2) }.trigger_color(), "#123456");
        s.set_custom_themes(&[ThemeDef { name: "A".into(), ..preset(2) }]);
        s.set_theme_choice(ThemeChoice::Custom(0));
        assert_eq!(s.current_theme().name, "A");
        // 無いカスタムテーマを指していたら既定
        s.set_theme_choice(ThemeChoice::Custom(5));
        assert_eq!(s.theme_choice(), ThemeChoice::Preset(0));
        s.set_theme_choice(ThemeChoice::Preset(4));
        assert_eq!(s.current_theme().base, ThemeMode::Light);
        // 以前のカスタム（下地＋領域の色＋アクセント）はカスタムテーマになる
        let mut old: AppSettings = serde_json::from_str(
            r##"{ "Theme": "Light", "CustomTheme": true, "ThemeColors": { "Pane": "#112233" }, "AccentColor": "#E91E63" }"##,
        )
        .unwrap();
        old.migrate_theme();
        let th = old.current_theme();
        assert_eq!((th.base, th.pane.as_str(), th.accent.as_str(), th.panel.as_str()), (ThemeMode::Light, "#112233", "#E91E63", "#FAFAFA"));
        assert!(!old.extra.contains_key("ThemeColors") && !old.extra.contains_key("AccentColor"));
        // 光らせ方・不透明度の無いテーマは既定値（光らせる、1、50）。前の版の項目は捨てる
        assert_eq!((th.trigger_highlight, th.trigger_idle_alpha, th.trigger_hover_alpha), (true, 1, 50));
        let th: ThemeDef = serde_json::from_str(r#"{ "Name": "B", "TriggerHighlight": false, "TriggerIdleAlpha": 9 }"#).unwrap();
        assert_eq!((th.trigger_highlight, th.trigger_idle_alpha, th.trigger_hover_alpha), (false, 9, 50));
        let mut prev: AppSettings = serde_json::from_str(r#"{ "ThemeName": "Dark", "TriggerIdleAlpha": 9 }"#).unwrap();
        prev.migrate_theme();
        assert!(!prev.extra.contains_key("TriggerIdleAlpha"));
    }

    #[test]
    fn missing_values_use_csharp_defaults() {
        let f = temp_file("partial");
        std::fs::write(&f, r#"{ "Edge": "Top" }"#).unwrap();
        let (s, r) = load_from(f.parent().unwrap());
        assert_eq!(r, LoadResult::Loaded);
        assert_eq!(s.edge, PanelEdge::Top);
        assert_eq!(s.panel_width_percent, 33);
        assert_eq!(s.trigger_dwell_ms, 250);
        assert!(s.restore_panes);
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    #[test]
    fn broken_file_falls_back_and_is_kept() {
        let f = temp_file("broken");
        std::fs::write(&f, "{ not json").unwrap();
        let (_, r) = load_from(f.parent().unwrap());
        assert_eq!(r, LoadResult::LoadFailed);
        assert!(f.with_extension("json.broken").exists());
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    #[test]
    fn missing_file_is_normal() {
        let f = temp_file("missing");
        let _ = std::fs::remove_file(&f);
        let (s, r) = load_from(f.parent().unwrap());
        assert_eq!(r, LoadResult::FileMissing);
        assert_eq!(s.favorites.len(), 3);
        let _ = std::fs::remove_dir_all(f.parent().unwrap());
    }

    fn place_of(slots: &[CmdSlot], id: &str) -> Option<Place> {
        slots.iter().find_map(|c| match c {
            CmdSlot::Button(i, p) if i == id => Some(*p),
            _ => None,
        })
    }

    #[test]
    fn command_bar_default_and_csharp_list() {
        // 項目が無く、C# 版の既定の並びなら Rust 版の既定の構成
        assert_eq!(AppSettings::default().command_bar(), default_command_bar());
        // C# 版で外したボタンは「出さない」になる（C# 版に無いボタンは既定のまま）
        let s: AppSettings = serde_json::from_str(CSHARP_JSON).unwrap();
        let bar = s.command_bar();
        assert_eq!(place_of(&bar, "new"), Some(Place::Hidden));
        assert_eq!(place_of(&bar, "properties"), Some(Place::Hidden));
        assert_eq!(place_of(&bar, "copy-path"), Some(Place::Hidden));
        assert_eq!(place_of(&bar, "cut"), Some(Place::Bar));
        // C# 版の CommandBarButtons は書き換えない
        let mut s2 = s.clone();
        s2.set_command_bar(&bar);
        assert_eq!(s2.command_bar_buttons, s.command_bar_buttons);
    }

    #[test]
    fn command_bar_saves_and_normalizes() {
        let mut s = AppSettings::default();
        s.set_ext(
            KEY_COMMAND_BAR,
            Value::from(vec!["delete", "|", "cut:more", "unknown", "cut", "|:more", "|:hidden", "go-pc:hidden", "copy:bogus"]),
        );
        let bar = s.command_bar();
        // 知らない ID・重複・置き場所の書き損じは除き、並びと置き場所は保つ
        assert_eq!(bar[0], CmdSlot::Button("delete".into(), Place::Bar));
        assert_eq!(bar[1], CmdSlot::Sep(Place::Bar));
        assert_eq!(bar[2], CmdSlot::Button("cut".into(), Place::More));
        assert_eq!(bar[3], CmdSlot::Sep(Place::More));
        assert_eq!(bar[4], CmdSlot::Button("go-pc".into(), Place::Hidden));
        // 足りないボタンは既定の置き場所で末尾に足される
        assert_eq!(command_ids().len(), bar.iter().filter(|c| matches!(c, CmdSlot::Button(..))).count());
        assert_eq!(place_of(&bar, "copy-path"), Some(Place::Bar));
        assert_eq!(place_of(&bar, "select-all"), Some(Place::More));
        // 保存した形を読み直しても同じ
        s.set_command_bar(&bar);
        assert_eq!(s.command_bar(), bar);
        assert_eq!(s.extra.get(KEY_COMMAND_BAR).unwrap()[2], Value::from("cut:more"));
        assert_eq!(s.extra.get(KEY_COMMAND_BAR).unwrap()[3], Value::from("|:more"));
    }

    #[test]
    fn copy_screen_fields_keeps_other_data() {
        let mut from = AppSettings::default();
        from.panel_width_percent = 70;
        from.set_list_columns(ListColumns { date: false, kind: true, size: true });
        let mut to: AppSettings = serde_json::from_str(CSHARP_JSON).unwrap();
        to.set_ext(KEY_WRAP_FAV_NAMES, Value::from(true));
        copy_screen_fields(&from, &mut to);
        assert_eq!(to.panel_width_percent, 70);
        assert!(to.list_columns().kind && !to.list_columns().date);
        // from に無い画面の項目は消える（既定に戻る）
        assert!(!to.wrap_fav_names());
        // お気に入り・ペイン・知らない項目はそのまま
        assert_eq!(to.favorites.len(), 2);
        assert_eq!(to.panes[0].path, r"C:\Users\me");
        assert_eq!(to.extra.get("FutureOption"), Some(&Value::from(42)));
    }

    #[test]
    fn tag_labels_fall_back_to_defaults() {
        let mut s = AppSettings::default();
        assert_eq!(s.tag_label("#e53935"), "重要");
        s.set_tag_labels(&["急ぎ".into(), " ".into()]);
        assert_eq!(s.tag_label("#E53935"), "急ぎ");
        assert_eq!(s.tag_label("#FB8C00"), "作業中");
        assert_eq!(s.tag_label("#123456"), "");
    }
}
