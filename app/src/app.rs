//! 画面の状態と操作。Slint の処理はすべてメインスレッドで動くので、状態はスレッドローカルに 1 つ持つ。
//! ペインは最大 4 つ。枠（slot、0〜3）を固定で持ち、使っている枠を並び順（order）で並べる。
//! 操作系（戻る・進む、パンくず、検索、コマンドバー）はアクティブなペインに対して働く。

use crate::drop::Zone;
use crate::fileop::{self, Op, Record};
use crate::fsops::{self, Entry, SortKey};
use crate::settings::{self, AppSettings, FavoriteNode, LoadResult, PaneSettings};
use crate::{panel, shell, FileRow, Panel, PaneApi, PaneInfo};
use slint::platform::Key;
use slint::{ComponentHandle, Image, Model, ModelNotify, ModelRc, ModelTracker, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;
use std::time::Duration;

mod menu;
mod picker;
mod screen;
mod sidebar;
pub use sidebar::{add_favorites_at, side_target, SideTarget};

/// ペインの最大数（枠の数）
const SLOTS: usize = crate::watch::SLOTS;

// ------------------------------------------------------------ アイコンの取得とキャッシュ

enum Waiter {
    /// 枠、行、一覧の世代
    Row(usize, usize, u64),
    Fav,
    Tree,
    Explorer,
    /// パンくずの先頭（今のフォルダー）のアイコン
    Root,
    /// 「開く」ボタンのアイコン（選んだファイルの既定のアプリ）
    OpenButton,
    /// アプリのメニューの行（出した回数）
    Menu(u64),
    /// ファイルピッカー拡張の一覧の行
    Picker,
}

/// 「PC」のシェル上の名前（パンくずの先頭、ドライブ一覧のとき）
const PC_PARSING_NAME: &str = "::{20D04FE0-3AEA-1069-A2D8-08002B30309D}";

/// パンくずの各階層のパス。先頭は PC（空文字）。例: C:\Users\me → ["", "C:\", "C:\Users", "C:\Users\me"]
fn crumb_paths(path: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    if path.is_empty() {
        return out;
    }
    let trimmed = path.trim_end_matches('\\');
    // UNC（\\server\share\...）は \\server\share をひとかたまりにする
    let (root, rest) = if let Some(unc) = trimmed.strip_prefix(r"\\") {
        let mut it = unc.splitn(3, '\\');
        let server = it.next().unwrap_or_default();
        let share = it.next().unwrap_or_default();
        (format!(r"\\{server}\{share}"), it.next().unwrap_or_default().to_string())
    } else {
        let mut it = trimmed.splitn(2, '\\');
        (format!("{}\\", it.next().unwrap_or_default()), it.next().unwrap_or_default().to_string())
    };
    out.push(root.clone());
    let mut cur = root.trim_end_matches('\\').to_string();
    for part in rest.split('\\').filter(|p| !p.is_empty()) {
        cur = format!("{cur}\\{part}");
        out.push(cur.clone());
    }
    out
}

/// フォルダーの表示名（シェルの表示名。PC は空文字）
fn folder_title(path: &str) -> String {
    let target = if path.is_empty() { PC_PARSING_NAME } else { path };
    shell::display_name(target).unwrap_or_else(|| path.trim_end_matches('\\').rsplit('\\').next().unwrap_or(path).to_string())
}

struct IconCache {
    pool: shell::IconPool,
    size: i32,
    /// 画面の拡大率（アイコン表示のアイコンの大きさを物理ピクセルにする）
    scale: f32,
    images: RefCell<HashMap<String, Image>>,
    waiting: RefCell<HashMap<String, Vec<Waiter>>>,
}

/// 種類ごとに同じアイコンになるものは拡張子で、そうでないもの（exe、ショートカット、フォルダ等）はパスで覚える
fn icon_key(path: &str, dir: bool) -> String {
    if dir {
        return path.to_lowercase();
    }
    let ext = std::path::Path::new(path)
        .extension()
        .map(|e| e.to_string_lossy().to_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "" | "exe" | "lnk" | "ico" | "url" | "scr" | "cpl" | "msc" | "appref-ms" => path.to_lowercase(),
        _ => format!(".{ext}"),
    }
}

impl IconCache {
    fn get(&self, key: String, path: &str, waiter: Waiter) -> Image {
        self.get_sized(key, path, self.size, waiter)
    }

    fn get_sized(&self, key: String, path: &str, size: i32, waiter: Waiter) -> Image {
        if let Some(img) = self.images.borrow().get(&key) {
            return img.clone();
        }
        let mut waiting = self.waiting.borrow_mut();
        let list = waiting.entry(key.clone()).or_default();
        let first = list.is_empty();
        list.push(waiter);
        if first {
            self.pool.request(path.to_string(), size, move |r| {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(a) = app() {
                        a.icon_loaded(key, r.ok());
                    }
                });
            });
        }
        Image::default()
    }
}

// ------------------------------------------------------------ 一覧のモデル（見えている行だけ row_data が呼ばれる）

struct FileModel {
    /// このモデルを出している枠
    slot: usize,
    dir: RefCell<String>,
    entries: RefCell<Vec<Entry>>,
    selected: RefCell<Vec<bool>>,
    generation: Cell<u64>,
    notify: ModelNotify,
    icons: Rc<IconCache>,
    /// 表示の段階（0＝詳細、1〜4＝小・中・大・特大アイコン。アイコン表示は行に大きいアイコン・サムネイルを入れる）
    view: Cell<i32>,
}

/// アイコン表示の段階ごとのアイコンの大きさ（論理ピクセル。pane.slint の tile-icon と同じ）
fn icon_px(view: i32) -> f32 {
    match view {
        1 => 32.0,
        2 => 48.0,
        4 => 128.0,
        _ => 64.0,
    }
}

fn join(base: &str, name: &str) -> String {
    if base.is_empty() {
        name.to_string()
    } else if base.ends_with('\\') {
        format!("{base}{name}")
    } else {
        format!("{base}\\{name}")
    }
}

impl Model for FileModel {
    type Data = FileRow;

    fn row_count(&self) -> usize {
        self.entries.borrow().len()
    }

    fn row_data(&self, i: usize) -> Option<FileRow> {
        let entries = self.entries.borrow();
        let e = entries.get(i)?;
        let path = join(&self.dir.borrow(), &e.name);
        let waiter = Waiter::Row(self.slot, i, self.generation.get());
        // アイコン表示は大きいアイコンだけを取る（ファイルはサムネイル。中身ごとに違うのでパスで覚える）
        let view = self.view.get();
        let (icon, big_icon) = if view > 0 {
            let src = if e.dir { path.clone() } else { format!("{}{path}", shell::THUMB_PREFIX) };
            let px = (icon_px(view) * self.icons.scale).round() as i32;
            (Image::default(), self.icons.get_sized(format!("big{px}:{}", path.to_lowercase()), &src, px, waiter))
        } else {
            (self.icons.get(icon_key(&path, e.dir), &path, waiter), Image::default())
        };
        let kind = if SHOW_KIND.with(|k| k.get()) { shell::kind_name(&path, e.dir, self.dir.borrow().is_empty()) } else { String::new() };
        Some(FileRow {
            kind: kind.into(),
            name: e.display.as_str().into(),
            date: fsops::format_time(e.mtime).into(),
            size: fsops::format_size(e).into(),
            icon,
            big_icon,
            selected: self.selected.borrow().get(i).copied().unwrap_or(false),
            hidden: e.hidden,
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }
}

impl FileModel {
    fn set(&self, dir: &str, entries: Vec<Entry>) {
        *self.selected.borrow_mut() = vec![false; entries.len()];
        *self.entries.borrow_mut() = entries;
        *self.dir.borrow_mut() = dir.to_string();
        self.generation.set(self.generation.get() + 1);
        self.notify.reset();
    }

    fn is_selected(&self, i: usize) -> bool {
        self.selected.borrow().get(i).copied().unwrap_or(false)
    }

    fn set_selected(&self, i: usize, v: bool) {
        let changed = {
            let mut s = self.selected.borrow_mut();
            match s.get_mut(i) {
                Some(x) if *x != v => {
                    *x = v;
                    true
                }
                _ => false,
            }
        };
        if changed {
            self.notify.row_changed(i);
        }
    }

    fn clear_selection(&self) {
        let on: Vec<usize> = self.selected.borrow().iter().enumerate().filter(|(_, s)| **s).map(|(i, _)| i).collect();
        for i in on {
            self.set_selected(i, false);
        }
    }

    fn selected_indices(&self) -> Vec<usize> {
        self.selected.borrow().iter().enumerate().filter(|(_, s)| **s).map(|(i, _)| i).collect()
    }

    fn selected_paths(&self) -> Vec<String> {
        let dir = self.dir.borrow();
        let entries = self.entries.borrow();
        self.selected
            .borrow()
            .iter()
            .enumerate()
            .filter(|(_, s)| **s)
            .filter_map(|(i, _)| entries.get(i).map(|e| join(&dir, &e.name)))
            .collect()
    }
}

// ------------------------------------------------------------ アプリの状態

/// ペイン 1 つ分の状態
struct Pane {
    path: RefCell<String>,
    back: RefCell<Vec<String>>,
    fwd: RefCell<Vec<String>>,
    model: Rc<FileModel>,
    anchor: Cell<Option<usize>>,
    /// フォルダー内検索の文字（入力のまま）と、絞り込みに使う小文字。空なら絞り込まない
    search_text: RefCell<String>,
    filter: RefCell<String>,
    /// 変更を監視しているフォルダ
    watched: RefCell<String>,
    /// 並べ替えの列と向き（列見出しで切り替える。保存はしない）
    sort_key: Cell<SortKey>,
    sort_desc: Cell<bool>,
    /// 名前を変更中の項目のパス。変更中はフォルダーの変更通知による取り直しを後回しにする（入力欄が作り直されて消えるため）
    renaming: RefCell<Option<String>>,
    reload_pending: Cell<bool>,
    /// 設定から読んだこのペインの項目（C# 版の ViewMode 等を、並び順が変わってもこのペインについて保存する）
    saved: RefCell<Option<PaneSettings>>,
    /// 起動時に保存されたフォルダーを開けず、代わりのフォルダーを開いている。このペインで移動するまでは、
    /// 保存されたフォルダー（まだつながっていないドライブ等）をそのまま保存し直す
    fallback: Cell<bool>,
    /// 枠を使い直すたびに進める番号（閉じたペインの操作の結果を、同じ枠の新しいペインに出さないため）
    serial: Cell<u64>,
}

impl Pane {
    fn new(model: Rc<FileModel>) -> Self {
        Pane {
            path: RefCell::new(String::new()),
            back: RefCell::new(Vec::new()),
            fwd: RefCell::new(Vec::new()),
            model,
            anchor: Cell::new(None),
            search_text: RefCell::new(String::new()),
            filter: RefCell::new(String::new()),
            watched: RefCell::new(String::new()),
            sort_key: Cell::new(SortKey::Name),
            sort_desc: Cell::new(false),
            renaming: RefCell::new(None),
            reload_pending: Cell::new(false),
            saved: RefCell::new(None),
            fallback: Cell::new(false),
            serial: Cell::new(0),
        }
    }

    /// 閉じた枠の状態を消す（次に使うときは新しいペインとして始める）
    fn reset(&self) {
        self.path.borrow_mut().clear();
        self.back.borrow_mut().clear();
        self.fwd.borrow_mut().clear();
        self.anchor.set(None);
        self.search_text.borrow_mut().clear();
        self.filter.borrow_mut().clear();
        self.watched.borrow_mut().clear();
        self.sort_key.set(SortKey::Name);
        self.sort_desc.set(false);
        self.renaming.borrow_mut().take();
        self.reload_pending.set(false);
        self.saved.borrow_mut().take();
        self.fallback.set(false);
        self.serial.set(self.serial.get() + 1);
        self.model.set("", Vec::new());
    }
}

/// 使っていない枠の表示内容
fn unused_info() -> PaneInfo {
    PaneInfo { pos: -1, rename_index: -1, drop_row: -1, ..Default::default() }
}

pub struct App {
    ui: slint::Weak<Panel>,
    hwnd: Cell<isize>,
    /// 枠ごとのペイン（4 つ固定）と表示内容
    panes: Vec<Pane>,
    infos: Rc<VecModel<PaneInfo>>,
    /// 使っている枠を並び順に
    order: RefCell<Vec<usize>>,
    /// アクティブなペインの枠
    active: Cell<usize>,
    /// 起動時にペインを開き直している最中（終わるまで設定に保存しない）
    restoring: Cell<bool>,
    /// サイドバー（お気に入り、フォルダーツリー）と取り込みの一覧
    side: sidebar::Side,
    /// 設定（C# 版と同じ Settings\settings.json）
    settings: RefCell<AppSettings>,
    /// 最後に読み書きしたときの設定ファイルの更新日時。違っていたら外（手編集など）で書き換えられている
    settings_mtime: Cell<settings::Stamp>,
    pinned: Cell<bool>,
    icons: Rc<IconCache>,
    /// パンくず（アクティブなペイン）の各階層のパス（クリックで移動する先）と表示名
    crumb_paths: RefCell<Vec<String>>,
    crumb_names: RefCell<Vec<String>>,
    /// 元に戻す／やり直しの記録（全ペイン共通。新しいものが末尾）
    undo: RefCell<Vec<Record>>,
    redo: RefCell<Vec<Record>>,
    /// ファイル操作の待ち行列と、実行中か（1 つずつ順に実行する）
    jobs: RefCell<std::collections::VecDeque<Job>>,
    busy: Cell<bool>,
    /// 拡張子ごとの既定のアプリのアイコンを取る名前（空は無し）。「開く」ボタンに出す
    default_app_icons: RefCell<HashMap<String, String>>,
    /// 「開く」ボタンに出しているアイコンのキー
    open_icon_key: RefCell<String>,
}

/// 待ち行列に入れるファイル操作
struct Job {
    op: Op,
    kind: OpKind,
    /// 元に戻す／やり直しで取り出した記録
    orig: Option<Record>,
    /// できた項目の名前の変更をすぐ始めるか（新しいフォルダー）
    rename_after: bool,
    /// 切り取って貼り付けた項目（移動できたらクリップボードを空にする）
    clear_clip: Option<Vec<String>>,
    /// 結果を出すペインの枠（できた項目を選ぶ、エラーを出す）と、その枠の番号（enqueue で入れる）
    slot: usize,
    serial: u64,
}

/// 操作の種類（終わった後の記録の積み先）
#[derive(Clone, Copy, PartialEq)]
enum OpKind {
    Do,
    Undo,
    Redo,
}


fn on_dir_changed(slot: usize, dir: String) {
    if let Some(a) = app() {
        if a.is_used(slot) && *a.p(slot).path.borrow() == dir {
            if a.p(slot).renaming.borrow().is_some() {
                a.p(slot).reload_pending.set(true);
            } else {
                a.reload(slot);
            }
        }
    }
}

thread_local! {
    static APP: RefCell<Option<Rc<App>>> = const { RefCell::new(None) };
    /// 種類の列を出しているか（出していなければ種類の名前を調べない）
    static SHOW_KIND: Cell<bool> = const { Cell::new(false) };
}

/// 並べ替える。種類で並べるときは種類の名前を調べる（拡張子ごとに覚えるので 2 回目からは速い）
fn sort_entries(entries: &mut [Entry], key: SortKey, desc: bool, dir: &str) {
    if key == SortKey::Kind {
        fsops::sort_by_kind(entries, desc, |e| shell::kind_name(&join(dir, &e.name), e.dir, dir.is_empty()));
    } else {
        fsops::sort(entries, key, desc);
    }
}

fn app() -> Option<Rc<App>> {
    APP.with(|a| a.borrow().clone())
}

/// パスが同じフォルダーを指すか（大文字小文字と末尾の \ を区別しない）
fn same_path(a: &str, b: &str) -> bool {
    !a.is_empty() && a.trim_end_matches('\\').eq_ignore_ascii_case(b.trim_end_matches('\\'))
}

fn settings_file_mtime() -> settings::Stamp {
    settings::stamp()
}

fn contains_folder(nodes: &[FavoriteNode], path: &str) -> bool {
    nodes.iter().any(|n| n.path.as_deref() == Some(path) || contains_folder(&n.children, path))
}

/// ウィンドウ内の矩形（論理座標）: x, y, 幅, 高さ
#[derive(Clone, Copy)]
pub struct ZoneRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl ZoneRect {
    pub fn contains(&self, x: f32, y: f32) -> bool {
        self.w > 0.0 && x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

pub struct Zones {
    pub favs: ZoneRect,
    pub scale: f32,
}

/// ドロップ先の判定に使う領域（論理座標）と拡大率。一覧は drop_target で判定する
pub fn zones() -> Option<Zones> {
    let ui = app()?.ui.upgrade()?;
    // 設定画面を重ねている間は、裏の一覧・お気に入りへドロップさせない
    if ui.get_settings_open() {
        return None;
    }
    Some(Zones {
        favs: ZoneRect { x: ui.get_favs_x(), y: ui.get_favs_y(), w: ui.get_favs_width(), h: ui.get_favs_height() },
        scale: ui.window().scale_factor(),
    })
}

/// ドロップ先の強調。slot のペインの、フォルダーの行の上ならその行、ほかは一覧全体。
/// お気に入り・ツリーでは row がその行
pub fn set_drop_zone(zone: Zone, slot: usize, row: Option<usize>) {
    let Some(a) = app() else { return };
    let Some(ui) = a.ui.upgrade() else { return };
    ui.set_drop_favs(zone == Zone::Favs);
    sidebar::set_side_drop(&a, if zone == Zone::Favs { row } else { None }, if zone == Zone::Tree { row } else { None });
    for s in 0..SLOTS {
        let here = zone == Zone::List && s == slot;
        a.set_info(s, |i| {
            i.drop_list = here && row.is_none();
            i.drop_row = if here { row.map(|r| r as i32).unwrap_or(-1) } else { -1 };
        });
    }
}

/// ウィンドウ内の (x, y)（論理座標）にある一覧へのドロップ先: (枠, フォルダー, 行)。フォルダー（ドライブ）の行の上なら
/// そのフォルダーと行、ほかは表示中のフォルダー（PC のドライブ一覧の空いた所には置けない）。一覧の外なら None
pub fn drop_target(x: f32, y: f32) -> Option<(usize, String, Option<usize>)> {
    let a = app()?;
    let ui = a.ui.upgrade()?;
    let order = a.order.borrow().clone();
    for s in order {
        let g = ui.invoke_list_geom(s as i32);
        if !(ZoneRect { x: g.x, y: g.y, w: g.width, h: g.height }).contains(x, y) {
            continue;
        }
        let pane = a.p(s);
        let dir = pane.path.borrow().clone();
        if let Some(i) = a.index_at(s, x, y) {
            if let Some(e) = pane.model.entries.borrow().get(i) {
                if e.dir {
                    return Some((s, join(&dir, &e.name), Some(i)));
                }
            }
        }
        return (!dir.is_empty()).then_some((s, dir, None));
    }
    None
}

/// お気に入りの末尾に登録する
pub fn add_favorites(paths: Vec<String>) {
    with(|a| a.add_favorites_into(paths, &[], None));
}

/// 切り離したウィンドウで変えたフォルダーの表示を覚えて保存する（本体）
pub fn remember_view(key: String, mode: String) {
    with(|a| {
        if a.settings.borrow().folder_views.get(&key) == Some(&mode) || !a.refresh_settings() {
            return;
        }
        a.settings.borrow_mut().folder_views.insert(key, mode);
        a.save_settings();
    });
}

/// ペインを増やせるか（切り離したウィンドウをパネルに戻せるか）
pub fn can_add_pane() -> bool {
    app().and_then(|a| a.order.try_borrow().ok().map(|o| o.len() < SLOTS)).unwrap_or(false)
}

/// 切り離したウィンドウのフォルダーをパネルのペインに戻す。x, y はカーソルの位置（物理ピクセル）
pub fn attach_pane(path: String, x: i32, y: i32) {
    with(|a| a.attach(path, x, y));
}

/// アクティブなペインの枠
pub fn active_slot() -> usize {
    app().map(|a| a.cur()).unwrap_or(0)
}

/// ファイル操作を実行する（ドロップから呼ぶ）。結果は元に戻すの記録に積み、slot のペインに出す
pub fn run_op(op: Op, slot: usize) {
    with(|a| a.run(op, OpKind::Do, None, false, slot));
}

/// パネルを開いたとき。クリップボードは外で変わるので、貼り付けボタンの状態を取り直す
pub fn panel_shown() {
    with(|a| {
        a.update_commands();
        a.list_explorers();
    });
}

/// フォルダーの中の名前（小文字）。「新規作成」の前後で比べて、作られた項目を見つける
fn dir_names(d: &str) -> std::collections::HashSet<String> {
    fsops::list_dir(d).map(|(e, _)| e.into_iter().map(|e| e.name.to_lowercase()).collect()).unwrap_or_default()
}

/// パネルを閉じたとき。設定画面が開いていればキャンセル扱いで閉じる（閉じると固定も外れるため）
pub fn panel_hidden() {
    with(|a| {
        a.close_menu();
        a.settings_screen_hidden();
    });
}

impl App {
    fn ui(&self) -> Panel {
        self.ui.upgrade().expect("panel")
    }

    fn p(&self, slot: usize) -> &Pane {
        &self.panes[slot]
    }

    /// アクティブなペインの枠
    fn cur(&self) -> usize {
        self.active.get()
    }

    fn is_used(&self, slot: usize) -> bool {
        self.order.borrow().contains(&slot)
    }

    /// 枠の表示内容を書き換える（変わったときだけ画面に渡す）
    fn set_info(&self, slot: usize, f: impl FnOnce(&mut PaneInfo)) {
        if let Some(old) = self.infos.row_data(slot) {
            let mut new = old.clone();
            f(&mut new);
            if new != old {
                self.infos.set_row_data(slot, new);
            }
        }
    }

    fn info(&self, slot: usize) -> PaneInfo {
        self.infos.row_data(slot).unwrap_or_else(unused_info)
    }

    /// アクティブなペインのステータス欄にお知らせを出す（件数の代わりに出る。次に移動すると消える）
    fn set_status(&self, s: String, err: bool) {
        self.status(self.cur(), s, err);
    }

    fn status(&self, slot: usize, s: String, err: bool) {
        self.set_info(slot, |i| {
            i.message = s.into();
            i.message_error = err;
        });
    }

    fn clear_message(&self, slot: usize) {
        self.set_info(slot, |i| {
            i.message = "".into();
            i.message_error = false;
        });
    }

    /// 件数と、選択数・合計サイズ（ファイルのみ）を書く。選択が変わるたびに呼ぶ
    fn update_selection(&self, slot: usize) {
        let pane = self.p(slot);
        let (len, count, bytes) = {
            let entries = pane.model.entries.borrow();
            let selected = pane.model.selected.borrow();
            let (count, bytes) = selected
                .iter()
                .enumerate()
                .filter(|(_, s)| **s)
                .filter_map(|(i, _)| entries.get(i))
                .fold((0usize, 0u64), |(n, b), e| (n + 1, b + if e.dir { 0 } else { e.size }));
            (entries.len(), count, bytes)
        };
        let text = match (count, bytes) {
            (0, _) => String::new(),
            (n, 0) => format!("{n} 個の項目を選択"),
            (n, b) => format!("{n} 個の項目を選択  {}", shell::format_byte_size(b)),
        };
        self.set_info(slot, |i| {
            i.count_text = format!("{len} 個の項目").into();
            i.selection_text = text.into();
        });
        if slot == self.cur() {
            let ui = self.ui();
            ui.set_has_selection(count > 0);
            ui.set_single_selection(count == 1);
            self.update_commands();
            self.update_open_icon();
        }
    }

    /// 「開く」ボタンのアイコンを、選んだ最初のファイルの既定のアプリのアイコンにする。
    /// フォルダーだけを選んでいるときは最初のフォルダーのアイコンにし、▾（プログラムから開く）を押せなくする。無選択なら元のアイコン
    fn update_open_icon(&self) {
        let (ext, folder) = {
            let pane = self.p(self.cur());
            let entries = pane.model.entries.borrow();
            let selected: Vec<_> = pane.model.selected_indices().into_iter().filter_map(|i| entries.get(i)).collect();
            let ext = selected
                .iter()
                .find(|e| !e.dir)
                .map(|e| std::path::Path::new(&e.name).extension().map(|x| format!(".{}", x.to_string_lossy().to_lowercase())).unwrap_or_default());
            let folder = if ext.is_none() { selected.first().map(|e| join(&pane.model.dir.borrow(), &e.name)) } else { None };
            (ext, folder)
        };
        let ui = self.ui();
        ui.set_folders_only(folder.is_some());
        if let Some(path) = folder {
            let key = icon_key(&path, true);
            if *self.open_icon_key.borrow() != key {
                *self.open_icon_key.borrow_mut() = key.clone();
                ui.set_open_icon(self.icons.get(key, &path, Waiter::OpenButton));
            }
            return;
        }
        let icon = match ext {
            Some(ext) if !ext.is_empty() => {
                let cached = self.default_app_icons.borrow().get(&ext).cloned();
                cached.unwrap_or_else(|| {
                    let icon = shell::open_with_handlers(&ext).into_iter().find(|a| a.default).map(|a| a.icon).unwrap_or_default();
                    self.default_app_icons.borrow_mut().insert(ext, icon.clone());
                    icon
                })
            }
            _ => String::new(),
        };
        if icon.is_empty() {
            self.open_icon_key.borrow_mut().clear();
            ui.set_open_icon(Image::default());
            return;
        }
        let key = format!("app|{}", icon.to_lowercase());
        if *self.open_icon_key.borrow() == key {
            return;
        }
        *self.open_icon_key.borrow_mut() = key.clone();
        ui.set_open_icon(self.icons.get(key, &icon, Waiter::OpenButton));
    }

    /// コマンドバーの有効・無効（選択以外の条件のもの）
    fn update_commands(&self) {
        let ui = self.ui();
        ui.set_in_folder(!self.p(self.cur()).path.borrow().is_empty());
        ui.set_can_paste(shell::clipboard_has_files());
        ui.set_can_undo(!self.undo.borrow().is_empty());
        ui.set_can_redo(!self.redo.borrow().is_empty());
    }

    // -------------------------------------------------------- ペインの追加・閉じる・並べ方

    /// アクティブなペインを切り替え、操作系をそのペインに合わせる
    fn activate(&self, slot: usize) {
        if self.cur() == slot || !self.is_used(slot) {
            return;
        }
        self.active.set(slot);
        self.show_active();
    }

    /// 操作系（パス、パンくず、戻る・進む、検索、コマンドバー）とお気に入りの現在地を、アクティブなペインに合わせる
    fn show_active(&self) {
        let s = self.cur();
        let ui = self.ui();
        let pane = self.p(s);
        ui.set_active_slot(s as i32);
        ui.set_path(pane.path.borrow().as_str().into());
        let text = pane.search_text.borrow().clone();
        ui.set_searching(!text.is_empty());
        ui.set_search_text(text.into());
        self.update_breadcrumb();
        self.render_favs();
        self.render_tree();
        self.update_buttons();
        self.update_selection(s);
    }

    /// ペインを開き直す（起動時と、ペイン構成の読み込み）。restore が false なら 1 つだけ（ユーザーフォルダー）。
    /// 開けなければ（仮想フォルダー "::{GUID}" 等）ユーザーフォルダー、C:\ の順に試す。PC はシェルの解析名で保存している
    fn open_panes(&self, restore: bool, panes: &[PaneSettings]) {
        let mut wanted: Vec<Option<String>> = if restore {
            panes
                .iter()
                .take(SLOTS)
                .map(|p| match p.path.as_str() {
                    "" => None,
                    PC_PARSING_NAME => Some(String::new()),
                    other => Some(other.to_string()),
                })
                .collect()
        } else {
            Vec::new()
        };
        if wanted.is_empty() {
            wanted.push(None);
        }
        self.restoring.set(true);
        // 開いているペインを閉じる
        for slot in self.order.borrow().clone() {
            crate::watch::watch(slot, "", on_dir_changed);
            self.p(slot).reset();
            self.set_info(slot, |i| *i = unused_info());
        }
        *self.order.borrow_mut() = (0..wanted.len()).collect();
        self.sync_order();
        for (slot, w) in wanted.into_iter().enumerate() {
            // 設定の項目は、復元しないときも保存されていた値（ViewMode 等）を引き継ぐために持っておく
            *self.p(slot).saved.borrow_mut() = panes.get(slot).cloned();
            let had_saved = w.is_some();
            let candidates = [w, settings::known_folder(settings::KnownFolder::Profile), Some("C:\\".to_string())];
            for (k, c) in candidates.into_iter().enumerate() {
                let Some(c) = c else { continue };
                if self.navigate(slot, c, false) {
                    self.p(slot).fallback.set(had_saved && k > 0);
                    break;
                }
            }
        }
        self.restoring.set(false);
    }

    /// 読み込んだペイン構成で開き直して保存する。保存できなければ false
    pub(super) fn load_panes(&self, panes: &[PaneSettings]) -> bool {
        self.open_panes(true, panes);
        self.active.set(0);
        self.ui().invoke_equalize();
        self.show_active();
        self.remember_panes()
    }

    /// 並び順を画面に渡す。ペインの数が変わったら大きさを均等にする
    fn sync_order(&self) {
        let order = self.order.borrow().clone();
        for s in 0..SLOTS {
            let pos = order.iter().position(|&x| x == s).map(|p| p as i32).unwrap_or(-1);
            self.set_info(s, |i| i.pos = pos);
        }
        let ui = self.ui();
        let n = order.len() as i32;
        if ui.get_pane_count() != n {
            ui.set_pane_count(n);
            ui.invoke_equalize();
        }
    }

    /// ペインを追加する（最大 4 つ）。設定のフォルダー（既定は選択中のペインと同じ）を開き、
    /// 新しいペインをアクティブにする。開けなければ PC を開く
    fn add_pane(&self) {
        if (0..SLOTS).all(|s| self.is_used(s)) {
            return;
        }
        self.open_in_new_pane(self.new_pane_path(), None);
    }

    /// フォルダーを新しいペインで開いてアクティブにする（中ボタン・複製）。after を指定すると、そのペインのすぐ後ろに置く。
    /// 4 つあれば知らせるだけ。切り離したウィンドウでは何もしない（ペインは 1 つ）
    fn open_in_new_pane(&self, path: String, after: Option<usize>) {
        if crate::detach::is_detached() {
            return;
        }
        let Some(slot) = (0..SLOTS).find(|s| !self.is_used(*s)) else {
            self.set_status("ペインは 4 つまでです".into(), false);
            return;
        };
        self.p(slot).reset();
        self.set_info(slot, |i| *i = unused_info());
        {
            let mut order = self.order.borrow_mut();
            let at = after.and_then(|a| order.iter().position(|&x| x == a)).map_or(order.len(), |p| p + 1);
            order.insert(at, slot);
        }
        self.sync_order();
        if !self.navigate(slot, path, false) {
            self.navigate(slot, String::new(), false);
        }
        self.active.set(slot);
        self.show_active();
        self.ui().invoke_focus_list();
        self.remember_panes();
    }

    /// 「ペインを追加」で開くフォルダー（設定の NewPaneFolder。空は PC）
    fn new_pane_path(&self) -> String {
        let (folder, custom) = {
            let s = self.settings.borrow();
            (s.new_pane_folder(), s.new_pane_path())
        };
        match folder {
            settings::NewPaneFolder::Active => self.p(self.cur()).path.borrow().clone(),
            // 空のパスは PC
            settings::NewPaneFolder::Pc => String::new(),
            settings::NewPaneFolder::UserFolder => settings::known_folder(settings::KnownFolder::Profile).unwrap_or_default(),
            settings::NewPaneFolder::Custom => custom.trim().trim_matches('"').to_string(),
        }
    }

    /// 新しい単独のウィンドウを、カーソルのあるモニターの作業領域の中央に開く
    fn spawn_new_window(&self) {
        let path = self.new_pane_path();
        let target = if path.is_empty() { PC_PARSING_NAME.to_string() } else { path };
        let rect = match crate::monitor::at_cursor() {
            Some(m) => {
                let mut dpi = (96u32, 96u32);
                unsafe {
                    use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
                    let _ = GetDpiForMonitor(m.handle, MDT_EFFECTIVE_DPI, &mut dpi.0, &mut dpi.1);
                }
                let r = m.work;
                let scale = dpi.0.max(96) as i32;
                let w = (960 * scale / 96).min(r.right - r.left);
                let h = (680 * scale / 96).min((r.bottom - r.top) * 4 / 5);
                let left = r.left + (r.right - r.left - w) / 2;
                let top = r.top + (r.bottom - r.top - h) / 2;
                windows::Win32::Foundation::RECT { left, top, right: left + w, bottom: top + h }
            }
            None => windows::Win32::Foundation::RECT { left: 200, top: 120, right: 1160, bottom: 800 },
        };
        if let Err(e) = crate::detach::spawn(&target, rect) {
            show_error(format!("ウィンドウを開けませんでした: {e}"));
        }
    }

    /// 見出しをパネルの外で離した: ペインを単独のウィンドウで開き、パネルからは閉じる。
    /// 最後の 1 つなら閉じずに「ペインを追加」で開くフォルダーへ移る
    fn detach_pane(&self, slot: usize) {
        if !self.is_used(slot) {
            return;
        }
        let ui = self.ui();
        let path = self.p(slot).path.borrow().clone();
        // ウィンドウはペインと同じくらいの大きさで、見出しがカーソルの下に来るように置く
        let scale = ui.window().scale_factor();
        let g = ui.invoke_list_geom(slot as i32);
        let w = ((g.width + 60.0) * scale).max(640.0 * scale) as i32;
        let h = ((g.height + 200.0) * scale).max(480.0 * scale) as i32;
        let mut pt = windows::Win32::Foundation::POINT::default();
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::GetCursorPos(&mut pt);
        }
        let mut left = pt.x - w / 2;
        let mut top = pt.y - (20.0 * scale) as i32;
        let (mut w, mut h) = (w, h);
        // カーソルのあるモニターの作業領域に収める
        if let Some(m) = crate::monitor::at_cursor() {
            let r = m.work;
            w = w.min(r.right - r.left);
            // 高さは作業領域の 8 割まで（画面いっぱいの高さのペインでも、普通のウィンドウの大きさで出す）
            h = h.min((r.bottom - r.top) * 4 / 5);
            left = left.clamp(r.left, r.right - w);
            top = top.clamp(r.top, r.bottom - h);
        }
        let rect = windows::Win32::Foundation::RECT { left, top, right: left + w, bottom: top + h };
        let target = if path.is_empty() { PC_PARSING_NAME.to_string() } else { path };
        if let Err(e) = crate::detach::spawn(&target, rect) {
            self.status(slot, format!("ウィンドウを開けませんでした: {e}"), true);
            return;
        }
        if self.order.borrow().len() > 1 {
            self.close_pane(slot);
        } else {
            let next = self.new_pane_path();
            if !self.navigate(slot, next, true) {
                self.navigate(slot, String::new(), true);
            }
        }
    }

    /// 切り離したウィンドウの見出しをパネルの上で離した: そのフォルダーのペインを、離した位置に足す。
    /// x, y はカーソルの位置（物理ピクセル）
    fn attach(&self, path: String, x: i32, y: i32) {
        let Some(slot) = (0..SLOTS).find(|s| !self.is_used(*s)) else { return };
        let ui = self.ui();
        // 離した位置にあったペインの位置（足したペインをそこへ移す）
        let mut pt = windows::Win32::Foundation::POINT { x, y };
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::ScreenToClient(windows::Win32::Foundation::HWND(self.hwnd.get() as *mut _), &mut pt);
        }
        let scale = ui.window().scale_factor();
        let to = ui.invoke_pos_at(pt.x as f32 / scale, pt.y as f32 / scale).max(0) as usize;
        let path = if path == PC_PARSING_NAME { String::new() } else { path };
        self.p(slot).reset();
        self.set_info(slot, |i| *i = unused_info());
        self.order.borrow_mut().push(slot);
        self.sync_order();
        if !self.navigate(slot, path, false) {
            self.navigate(slot, String::new(), false);
        }
        self.move_pane(slot, to);
        self.active.set(slot);
        self.show_active();
        self.ui().invoke_focus_list();
        self.remember_panes();
        // 戻したウィンドウが閉じると手前が別のアプリに移り、パネルが閉じてしまうので、パネルを手前にする
        // （送り主が AllowSetForegroundWindow で許してから送ってくる）
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow(windows::Win32::Foundation::HWND(self.hwnd.get() as *mut _));
        }
    }

    /// ペインを閉じる（最後の 1 つは閉じない）
    fn close_pane(&self, slot: usize) {
        let idx = {
            let mut order = self.order.borrow_mut();
            if order.len() <= 1 {
                return;
            }
            let Some(idx) = order.iter().position(|&s| s == slot) else { return };
            order.remove(idx);
            idx
        };
        crate::watch::watch(slot, "", on_dir_changed);
        self.p(slot).reset();
        self.set_info(slot, |i| *i = unused_info());
        self.sync_order();
        if self.cur() == slot {
            let next = {
                let order = self.order.borrow();
                order[idx.min(order.len() - 1)]
            };
            self.active.set(next);
            self.show_active();
            self.ui().invoke_focus_list();
        }
        self.remember_panes();
    }

    /// ペインを並び順の位置 to へ移す。大きさ（位置ごとの割合）もペインと一緒に移す
    fn move_pane(&self, slot: usize, to: usize) {
        let from = {
            let mut order = self.order.borrow_mut();
            let Some(from) = order.iter().position(|&s| s == slot) else { return };
            if to >= order.len() || to == from {
                return;
            }
            order.remove(from);
            order.insert(to, slot);
            from
        };
        let ui = self.ui();
        let mut f = vec![ui.get_f0(), ui.get_f1(), ui.get_f2(), ui.get_f3()];
        let v = f.remove(from);
        f.insert(to, v);
        ui.set_f0(f[0]);
        ui.set_f1(f[1]);
        ui.set_f2(f[2]);
        ui.set_f3(f[3]);
        self.sync_order();
        self.remember_panes();
    }

    /// 左右に並べるか上下に積むかを切り替えて保存する（設定の SideBySidePanes）
    fn set_side_by_side(&self, on: bool) {
        // 保存できないとき（設定ファイルが読めない）は、画面も変えない
        if !self.refresh_settings() {
            return;
        }
        self.ui().set_side_by_side(on);
        if self.settings.borrow().side_by_side_panes != on {
            self.settings.borrow_mut().side_by_side_panes = on;
            self.save_settings();
        }
    }

    /// ペイン見出しの右クリックメニュー
    /// ペインのフォルダーを標準のエクスプローラーで開く
    fn open_pane_in_explorer(&self, slot: usize) {
        let dir = self.p(slot).path.borrow().clone();
        let target = if dir.is_empty() { PC_PARSING_NAME.to_string() } else { dir };
        if let Err(e) = shell::open_in_explorer(self.hwnd.get(), &target, &[]) {
            self.status(slot, e, true);
        }
    }

    /// 見出しの「開く」ボタン: 切り離して開く／標準エクスプローラーで開く を選ぶ（切り離したウィンドウでは標準エクスプローラーで開く）
    fn open_menu(&self, slot: usize, x: f32, y: f32) {
        if crate::detach::is_detached() {
            self.open_pane_in_explorer(slot);
            return;
        }
        let labels = [("切り離して開く".to_string(), false), ("標準エクスプローラーで開く".to_string(), false)];
        self.menu_then(x, y, &labels, &[], move |a, k| match k {
            0 => a.detach_pane(slot),
            _ => a.open_pane_in_explorer(slot),
        });
    }

    // -------------------------------------------------------- ファイル操作

    /// 操作を別スレッドで実行する。orig は元に戻す／やり直しで取り出した記録（失敗したら元の積み先へ戻す）。
    /// rename_after は、できた項目の名前の変更をすぐ始めるか（新しいフォルダー）。slot は結果を出すペイン
    fn run(&self, op: Op, kind: OpKind, orig: Option<Record>, rename_after: bool, slot: usize) {
        self.enqueue(Job { op, kind, orig, rename_after, clear_clip: None, slot, serial: 0 });
    }

    /// 操作は 1 つずつ順に実行する（元に戻すを続けて押したとき、前の操作が終わる前に次が走らないように）
    fn enqueue(&self, mut job: Job) {
        job.serial = self.p(job.slot).serial.get();
        self.jobs.borrow_mut().push_back(job);
        self.next_job();
    }

    fn next_job(&self) {
        if self.busy.get() {
            return;
        }
        let Some(job) = self.jobs.borrow_mut().pop_front() else {
            panel::set_file_op(false);
            return;
        };
        self.busy.set(true);
        panel::set_file_op(true);
        let Job { op, kind, orig, rename_after, clear_clip, slot, serial } = job;
        fileop::spawn(self.hwnd.get(), op, move |out| {
            with(|a| {
                a.busy.set(false);
                a.op_done(out, kind, orig, rename_after, clear_clip, slot, serial);
                a.next_job();
            });
        });
    }

    /// clear_clip: 切り取って貼り付けた項目。移動できて、クリップボードがまだその内容なら空にする
    fn op_done(
        &self,
        out: fileop::Outcome,
        kind: OpKind,
        orig: Option<Record>,
        rename_after: bool,
        clear_clip: Option<Vec<String>>,
        slot: usize,
        serial: u64,
    ) {
        // 元に戻したときは、取り消した操作の内容を知らせる
        let undone = orig.as_ref().map(Record::describe);
        match (&out.record, orig) {
            (Some(r), _) => match kind {
                OpKind::Do => {
                    self.undo.borrow_mut().push(r.clone());
                    self.redo.borrow_mut().clear();
                }
                OpKind::Undo => self.redo.borrow_mut().push(r.clone()),
                OpKind::Redo => self.undo.borrow_mut().push(r.clone()),
            },
            // 取り消した（確認で「いいえ」等）だけなら、記録を元の積み先へ戻す。失敗した記録は捨てる
            // （外で消された項目など、何度やっても同じ失敗になり、それより前の操作を元に戻せなくなるため）
            (None, Some(o)) if out.error.is_none() => match kind {
                OpKind::Undo => self.undo.borrow_mut().push(o),
                OpKind::Redo => self.redo.borrow_mut().push(o),
                OpKind::Do => {}
            },
            (None, _) => {}
        }
        if let (Some(paths), Some(_)) = (clear_clip, &out.record) {
            if shell::clipboard_files().is_some_and(|(p, cut)| cut && p == paths) {
                shell::clear_clipboard();
            }
        }
        // 操作中にペインが閉じられていたら（同じ枠が新しいペインに使われていても）、アクティブなペインに出す
        let slot = if self.is_used(slot) && self.p(slot).serial.get() == serial { slot } else { self.cur() };
        let pane = self.p(slot);
        // 名前の変更中は一覧を作り直さない（入力欄が別の行に重なるため）。終わってから取り直す
        if pane.renaming.borrow().is_some() {
            pane.reload_pending.set(true);
            if let Some(e) = &out.error {
                self.status(slot, e.clone(), true);
            }
            self.update_commands();
            return;
        }
        self.reload(slot);
        // できた・移った先の項目のうち、表示中のフォルダーにあるものを選ぶ
        if let Some(r) = &out.record {
            let names: std::collections::HashSet<String> = r
                .results()
                .iter()
                .filter(|p| same_path(&fileop::parent(p), &pane.path.borrow()))
                .map(|p| fileop::file_name(p).to_lowercase())
                .collect();
            if !names.is_empty() {
                pane.model.clear_selection();
                let hits: Vec<usize> = pane
                    .model
                    .entries
                    .borrow()
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| names.contains(&e.name.to_lowercase()))
                    .map(|(i, _)| i)
                    .collect();
                for &i in &hits {
                    pane.model.set_selected(i, true);
                }
                if let Some(&first) = hits.first() {
                    pane.anchor.set(Some(first));
                    self.ensure_visible(slot, first);
                    if rename_after && hits.len() == 1 {
                        self.start_rename(slot, first);
                    }
                }
                self.update_selection(slot);
            }
        }
        match (&out.error, kind, &out.record) {
            (Some(e), _, _) => self.status(slot, e.clone(), true),
            (None, OpKind::Undo, Some(_)) => self.status(slot, format!("元に戻しました: {}", undone.unwrap_or_default()), false),
            (None, OpKind::Redo, Some(r)) => self.status(slot, format!("やり直しました: {}", r.describe()), false),
            _ => {}
        }
        self.update_commands();
    }

    /// 行が見える位置までスクロールする
    fn ensure_visible(&self, slot: usize, i: usize) {
        let ui = self.ui();
        let g = ui.invoke_list_geom(slot as i32);
        let h = g.height;
        // アイコン表示は段（列の数ずつ）で数える
        let (rh, line) = if self.p(slot).model.view.get() > 0 { (g.tile_h, i / g.cols.max(1) as usize) } else { (ui.get_row_h(), i) };
        let top = line as f32 * rh;
        let view = -ui.invoke_scroll_of(slot as i32);
        if top < view {
            ui.invoke_set_scroll(slot as i32, -top);
        } else if top + rh > view + h {
            ui.invoke_set_scroll(slot as i32, -(top + rh - h).max(0.0));
        }
    }

    fn undo(&self) {
        let r = self.undo.borrow_mut().pop();
        if let Some(r) = r {
            self.run(r.inverse(), OpKind::Undo, Some(r), false, self.cur());
            self.update_commands();
        }
    }

    fn redo(&self) {
        let r = self.redo.borrow_mut().pop();
        if let Some(r) = r {
            self.run(r.inverse(), OpKind::Redo, Some(r), false, self.cur());
            self.update_commands();
        }
    }

    fn copy_to_clipboard(&self, cut: bool) {
        let pane = self.p(self.cur());
        let paths = pane.model.selected_paths();
        if paths.is_empty() || pane.path.borrow().is_empty() {
            return;
        }
        match shell::set_clipboard(self.hwnd.get(), &paths, cut) {
            Ok(()) => {
                let n = paths.len();
                self.set_status(format!("{n} 個の項目を{}しました", if cut { "切り取り" } else { "コピー" }), false);
            }
            Err(e) => self.set_status(e, true),
        }
        self.update_commands();
    }

    fn paste(&self) {
        let slot = self.cur();
        let dest = self.p(slot).path.borrow().clone();
        if dest.is_empty() {
            return;
        }
        let Some((paths, cut)) = shell::clipboard_files() else { return };
        if cut {
            // 同じフォルダーへの移動は何もしない（エクスプローラーと同じ）
            if paths.iter().all(|p| same_path(&fileop::parent(p), &dest)) {
                return;
            }
            let clear_clip = Some(paths.clone());
            self.enqueue(Job { op: Op::Move { paths, dest }, kind: OpKind::Do, orig: None, rename_after: false, clear_clip, slot, serial: 0 });
        } else {
            self.run(Op::Copy { paths, dest }, OpKind::Do, None, false, slot);
        }
    }

    fn delete(&self, permanent: bool) {
        let slot = self.cur();
        let pane = self.p(slot);
        let paths = pane.model.selected_paths();
        if paths.is_empty() || pane.path.borrow().is_empty() {
            return;
        }
        self.run(Op::Delete { paths, permanent }, OpKind::Do, None, false, slot);
    }

    fn new_folder(&self) {
        let slot = self.cur();
        let dir = self.p(slot).path.borrow().clone();
        if dir.is_empty() {
            return;
        }
        self.run(Op::NewFolder { dir }, OpKind::Do, None, true, slot);
    }

    fn properties(&self) {
        let pane = self.p(self.cur());
        let mut paths = pane.model.selected_paths();
        if paths.is_empty() {
            // 何も選んでいなければ表示中のフォルダー（エクスプローラーと同じ）。PC 自体のプロパティは開けないので何もしない
            let p = pane.path.borrow().clone();
            if p.is_empty() {
                return;
            }
            paths.push(p);
        }
        if let Err(e) = shell::show_properties(self.hwnd.get(), &paths) {
            self.set_status(e, true);
        }
    }

    /// 選択中の 1 項目の名前の変更を始める
    fn rename_selected(&self) {
        let slot = self.cur();
        if let [i] = self.p(slot).model.selected_indices()[..] {
            self.start_rename(slot, i);
        }
    }

    /// 名前の変更を始める（指定の行）
    fn start_rename(&self, slot: usize, i: usize) {
        let pane = self.p(slot);
        if pane.path.borrow().is_empty() {
            return;
        }
        let Some((name, dir)) = pane.model.entries.borrow().get(i).map(|e| (e.name.clone(), e.dir)) else { return };
        // 拡張子の前までを選んだ状態で始める（フォルダーは全体。エクスプローラーと同じ）
        let sel_end = match name.rfind('.') {
            Some(k) if !dir && k > 0 => k,
            _ => name.len(),
        };
        *pane.renaming.borrow_mut() = Some(join(&pane.path.borrow(), &name));
        self.ensure_visible(slot, i);
        self.set_info(slot, |info| {
            info.rename_text = name.into();
            info.rename_sel_end = sel_end as i32;
            info.rename_index = i as i32;
        });
    }

    /// 名前の変更を終える。対象は始めたときに控えたパス（行番号は一覧の作り直しでずれることがある）。
    /// by_key: Enter・Esc で終えたか（ほかの場所を押して終えたときは、押した先のフォーカスを奪わない）
    fn end_rename(&self, slot: usize, text: Option<String>, by_key: bool) {
        let pane = self.p(slot);
        self.set_info(slot, |i| i.rename_index = -1);
        let target = pane.renaming.borrow_mut().take();
        if let (Some(text), Some(path)) = (text, target) {
            let text = text.trim().to_string();
            if !text.is_empty() && text != fileop::file_name(&path) {
                self.run(Op::Rename { path, name: text }, OpKind::Do, None, false, slot);
            }
        }
        if pane.reload_pending.take() {
            self.reload(slot);
        }
        if by_key {
            self.ui().invoke_focus_list();
        }
    }

    /// 一覧を作り直したあと、名前の変更中の項目の行に入力欄を合わせる。見つからなければ名前の変更をやめる
    fn follow_rename(&self, slot: usize) {
        let pane = self.p(slot);
        let Some(path) = pane.renaming.borrow().clone() else { return };
        let dir = pane.path.borrow().clone();
        let at = pane.model.entries.borrow().iter().position(|e| same_path(&join(&dir, &e.name), &path));
        if at.map(|i| i as i32) != Some(self.info(slot).rename_index) {
            // 入力欄を別の行へ移すと入力中の文字が失われるので、移さずにやめる
            pane.renaming.borrow_mut().take();
            self.set_info(slot, |i| i.rename_index = -1);
        }
    }

    /// パンくずをアクティブなペインのフォルダーに合わせる。各階層の名前はシェルの表示名（ローカル ディスク (C:)、ユーザー 等）
    fn update_breadcrumb(&self) {
        let path = self.p(self.cur()).path.borrow().clone();
        let paths = crumb_paths(&path);
        let names: Vec<SharedString> = paths.iter().map(|p| folder_title(p).into()).collect();
        let ui = self.ui();
        *self.crumb_names.borrow_mut() = names.iter().map(|n| n.to_string()).collect();
        ui.set_crumbs(ModelRc::new(VecModel::from(names)));
        let target = if path.is_empty() { PC_PARSING_NAME.to_string() } else { path.clone() };
        let icon = self.icons.get(icon_key(&target, true), &target, Waiter::Root);
        ui.set_root_icon(icon);
        *self.crumb_paths.borrow_mut() = paths;
    }

    fn icon_loaded(&self, key: String, px: Option<shell::IconPixels>) {
        let img = px
            .map(|p| Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&p.rgba, p.width, p.height)))
            .unwrap_or_default();
        self.icons.images.borrow_mut().insert(key.clone(), img);
        let waiters = self.icons.waiting.borrow_mut().remove(&key).unwrap_or_default();
        let (mut favs, mut tree, mut explorers, mut picker_rows) = (false, false, false, false);
        let mut menu = None;
        for w in waiters {
            match w {
                Waiter::Row(s, i, g) => {
                    let m = &self.p(s).model;
                    if g == m.generation.get() && i < m.row_count() {
                        m.notify.row_changed(i);
                    }
                }
                Waiter::Fav => favs = true,
                Waiter::Tree => tree = true,
                Waiter::Explorer => explorers = true,
                Waiter::Menu(g) => menu = Some(g),
                Waiter::Picker => picker_rows = true,
                Waiter::OpenButton => {
                    if *self.open_icon_key.borrow() == key {
                        if let Some(img) = self.icons.images.borrow().get(&key) {
                            self.ui().set_open_icon(img.clone());
                        }
                    }
                }
                Waiter::Root => {
                    let current = self.p(self.cur()).path.borrow().clone();
                    let target = if current.is_empty() { PC_PARSING_NAME.to_string() } else { current };
                    if icon_key(&target, true) == key {
                        if let Some(img) = self.icons.images.borrow().get(&key) {
                            self.ui().set_root_icon(img.clone());
                        }
                    }
                }
            }
        }
        if let Some(g) = menu {
            self.menu_icons_loaded(g);
        }
        if favs {
            self.render_favs();
        }
        if tree {
            self.render_tree();
        }
        if explorers {
            self.render_explorers();
        }
        if picker_rows {
            self.picker_render();
        }
    }

    fn update_buttons(&self) {
        let ui = self.ui();
        let pane = self.p(self.cur());
        ui.set_can_back(!pane.back.borrow().is_empty());
        ui.set_can_fwd(!pane.fwd.borrow().is_empty());
        ui.set_can_up(!pane.path.borrow().is_empty());
    }

    /// フォルダーの中身を、そのペインの今の絞り込みと並べ替えで取る
    fn list(&self, slot: usize, path: &str) -> Result<Vec<Entry>, String> {
        let pane = self.p(slot);
        let (mut entries, _took) = fsops::list_dir(path)?;
        let filter = pane.filter.borrow();
        if !filter.is_empty() {
            entries.retain(|e| e.display.to_lowercase().contains(filter.as_str()));
        }
        sort_entries(&mut entries, pane.sort_key.get(), pane.sort_desc.get(), path);
        Ok(entries)
    }

    /// 列見出しを押したときの並べ替え。同じ列なら向きを逆にする。選択（名前で照合）は保つ
    fn sort_by(&self, slot: usize, key: SortKey) {
        let pane = self.p(slot);
        if pane.sort_key.get() == key {
            pane.sort_desc.set(!pane.sort_desc.get());
        } else {
            pane.sort_key.set(key);
            // 日時とサイズは新しい・大きい順から（エクスプローラーと同じ）
            pane.sort_desc.set(matches!(key, SortKey::Date | SortKey::Size));
        }
        let selected = self.selected_names(slot);
        let mut entries = std::mem::take(&mut *pane.model.entries.borrow_mut());
        let dir = pane.model.dir.borrow().clone();
        sort_entries(&mut entries, pane.sort_key.get(), pane.sort_desc.get(), &dir);
        self.restore(slot, &dir, entries, &selected);
        pane.anchor.set(None);
        self.update_sort_indicator(slot);
    }

    fn update_sort_indicator(&self, slot: usize) {
        let pane = self.p(slot);
        let col = match pane.sort_key.get() {
            SortKey::Name => 0,
            SortKey::Date => 1,
            SortKey::Size => 2,
            SortKey::Kind => 3,
        };
        let desc = pane.sort_desc.get();
        self.set_info(slot, |i| {
            i.sort_col = col;
            i.sort_desc = desc;
        });
    }

    fn selected_names(&self, slot: usize) -> std::collections::HashSet<String> {
        let m = &self.p(slot).model;
        let entries = m.entries.borrow();
        m.selected_indices().into_iter().filter_map(|i| entries.get(i).map(|e| e.name.clone())).collect()
    }

    /// 一覧を入れ替え、名前が一致する項目を選び直す
    fn restore(&self, slot: usize, dir: &str, entries: Vec<Entry>, selected: &std::collections::HashSet<String>) {
        let keep: Vec<usize> =
            entries.iter().enumerate().filter(|(_, e)| selected.contains(&e.name)).map(|(i, _)| i).collect();
        let m = &self.p(slot).model;
        m.set(dir, entries);
        for i in keep {
            m.set_selected(i, true);
        }
        self.follow_rename(slot);
        self.update_selection(slot);
    }

    /// slot のペインで移動する。開けたら true
    fn navigate(&self, slot: usize, path: String, push: bool) -> bool {
        let ui = self.ui();
        let pane = self.p(slot);
        let active = slot == self.cur();
        // 別のフォルダーへ移ったら検索を閉じる
        if !path.eq_ignore_ascii_case(&pane.path.borrow()) {
            pane.filter.borrow_mut().clear();
            pane.search_text.borrow_mut().clear();
            if active {
                ui.set_searching(false);
                ui.set_search_text("".into());
            }
        }
        match self.list(slot, &path) {
            Ok(entries) => {
                // 起動時の復元が済んだあとに移動したら、代わりのフォルダーではなくなる
                if !self.restoring.get() {
                    pane.fallback.set(false);
                }
                if push && path != *pane.path.borrow() {
                    let old = pane.path.replace(path.clone());
                    pane.back.borrow_mut().push(old);
                    pane.fwd.borrow_mut().clear();
                } else {
                    *pane.path.borrow_mut() = path.clone();
                }
                if *pane.watched.borrow() != path {
                    *pane.watched.borrow_mut() = path.clone();
                    crate::watch::watch(slot, &path, on_dir_changed);
                }
                pane.renaming.borrow_mut().take();
                let view = self.view_of(&path);
                pane.model.view.set(view);
                pane.model.set(&path, entries);
                pane.anchor.set(None);
                let title = folder_title(&path);
                if crate::detach::is_detached() {
                    ui.set_window_title(title.clone().into());
                }
                self.set_info(slot, |i| {
                    i.rename_index = -1;
                    i.title = title.into();
                    i.view = view;
                });
                ui.invoke_set_scroll(slot as i32, 0.0);
                self.clear_message(slot);
                self.update_sort_indicator(slot);
                self.update_selection(slot);
                if active {
                    ui.set_path(path.into());
                    self.update_breadcrumb();
                    self.render_favs();
                    self.render_tree();
                    self.update_buttons();
                }
                self.remember_panes();
                true
            }
            Err(e) => {
                self.status(slot, e, true);
                if active {
                    ui.set_path(pane.path.borrow().as_str().into());
                    self.update_buttons();
                }
                false
            }
        }
    }

    /// 次回起動時に開き直せるよう、ペインのフォルダーを並び順に設定へ保存する（変わったときだけ）。
    /// PC（ドライブ一覧）は C# 版と同じくシェルの解析名で保存する。C# 版の項目（ViewMode 等）はペインについて引き継ぐ
    /// 保存できなかった（設定ファイルを読み直せない）ときは false
    fn remember_panes(&self) -> bool {
        if self.restoring.get() {
            return true;
        }
        let panes: Vec<PaneSettings> = self
            .order
            .borrow()
            .iter()
            .map(|&s| {
                let pane = self.p(s);
                let mut ps: PaneSettings = pane.saved.borrow().clone().unwrap_or_default();
                if pane.fallback.get() {
                    // 開けなかったフォルダーは、保存されていたまま残す
                    return ps;
                }
                let p = pane.path.borrow().clone();
                if p.is_empty() {
                    ps.path = PC_PARSING_NAME.to_string();
                    ps.display_name = folder_title("");
                } else {
                    ps.display_name = p.trim_end_matches('\\').rsplit('\\').next().unwrap_or(&p).to_string();
                    ps.path = p;
                }
                ps
            })
            .collect();
        if self.settings.borrow().panes == panes {
            return true;
        }
        if !self.refresh_settings() {
            return false;
        }
        self.settings.borrow_mut().panes = panes;
        self.save_settings();
        true
    }

    fn refresh(&self, slot: usize) {
        let p = self.p(slot).path.borrow().clone();
        self.navigate(slot, p, false);
    }

    /// フォルダの変更を受けて取り直す。スクロール位置と選択（名前で照合）は保つ
    fn reload(&self, slot: usize) {
        let ui = self.ui();
        let scroll = ui.invoke_scroll_of(slot as i32);
        let selected = self.selected_names(slot);
        let path = self.p(slot).path.borrow().clone();
        match self.list(slot, &path) {
            Ok(entries) => {
                self.restore(slot, &path, entries, &selected);
                ui.invoke_set_scroll(slot as i32, scroll);
            }
            Err(e) => self.status(slot, e, true),
        }
    }

    /// パンくずの › : その階層の中のフォルダー（と zip）を選んで移動する。今いる道筋の階層は太字にする
    fn crumb_menu(&self, i: usize, x: f32, y: f32) {
        let Some(base) = self.crumb_paths.borrow().get(i).cloned() else { return };
        let next = self.crumb_paths.borrow().get(i + 1).cloned();
        let entries = match fsops::list_dir(&base) {
            Ok((mut e, _)) => {
                e.retain(|e| e.dir || e.name.to_lowercase().ends_with(".zip"));
                fsops::sort(&mut e, SortKey::Name, false);
                e
            }
            Err(err) => {
                self.set_status(err, true);
                return;
            }
        };
        let items: Vec<(String, bool)> = entries
            .iter()
            .map(|e| (e.display.clone(), next.as_deref().is_some_and(|n| same_path(n, &join(&base, &e.name)))))
            .collect();
        let icons: Vec<String> = entries.iter().map(|e| join(&base, &e.name)).collect();
        if items.is_empty() {
            self.popup(x, y, vec![menu::Entry { label: "（フォルダーはありません）".into(), disabled: true, ..Default::default() }], |_, _| {});
            return;
        }
        self.menu_then(x, y, &items, &icons, move |a, k| {
            let e = &entries[k];
            let target = join(&base, &e.name);
            if e.dir {
                a.navigate(a.cur(), target, true);
            } else if let Err(err) = shell::open_path(a.hwnd.get(), &target) {
                // zip は中を一覧できないので、既定のアプリ（エクスプローラー）で開く
                a.set_status(err, true);
            }
        });
    }

    /// « : 上の階層（近い順）を選んで移動する
    fn overflow_menu(&self, x: f32, y: f32) {
        let paths = self.crumb_paths.borrow().clone();
        let names = self.crumb_names.borrow().clone();
        let n = paths.len().saturating_sub(1);
        let items: Vec<(String, bool)> = (0..n).rev().map(|k| (names.get(k).cloned().unwrap_or_default(), false)).collect();
        // PC の階層はパスが空なので、PC の解析名でアイコンを取る
        let icons: Vec<String> =
            (0..n).rev().map(|k| if paths[k].is_empty() { PC_PARSING_NAME.to_string() } else { paths[k].clone() }).collect();
        self.menu_then(x, y, &items, &icons, move |a, k| {
            a.navigate(a.cur(), paths[n - 1 - k].clone(), true);
        });
    }

    /// 新規作成 ▾: シェルの「新規作成」メニュー。作られた項目を選んで名前の変更を始める（エクスプローラーと同じ）
    fn new_menu(&self, x: f32, y: f32) {
        let slot = self.cur();
        let dir = self.p(slot).path.borrow().clone();
        if dir.is_empty() {
            return;
        }
        let before = dir_names(&dir);
        let scale = self.ui().window().scale_factor();
        panel::set_suppress(true);
        let r = shell::new_menu(self.hwnd.get(), &dir, x, y, scale);
        panel::set_suppress(false);
        self.after_new_menu(slot, &dir, &before, r);
    }

    /// 「新規作成」のメニューを閉じたあと。作られた項目を選んで名前の変更を始める
    pub(super) fn after_new_menu(&self, slot: usize, dir: &str, before: &std::collections::HashSet<String>, r: Result<bool, String>) {
        let dir = dir.to_string();
        match r {
            Ok(true) => {
                let created: Vec<String> = fsops::list_dir(&dir)
                    .map(|(e, _)| e.into_iter().filter(|e| !before.contains(&e.name.to_lowercase())).map(|e| join(&dir, &e.name)).collect())
                    .unwrap_or_default();
                // メニューを出している間に別の要因でできた項目を拾わないよう、1 つだけできたときに限って記録する
                let out = fileop::Outcome { record: (created.len() == 1).then(|| Record::Created(created)), error: None };
                self.op_done(out, OpKind::Do, None, true, None, slot, self.p(slot).serial.get());
            }
            Ok(false) => {}
            Err(e) => self.set_status(e, true),
        }
    }

    /// プログラムから開く ▾: 選択中のファイルの種類のおすすめのアプリ（既定のアプリは太字）と「別のプログラムを選択」
    fn open_with_menu(&self, x: f32, y: f32) {
        let Some((files, handlers, items, icons)) = self.open_with_items() else {
            self.set_status("ファイルを選んでください".into(), false);
            return;
        };
        self.menu_then(x, y, &items, &icons, move |a, k| a.open_with_pick(&files, &handlers, k));
    }

    /// 「プログラムから開く」のメニューの中身: (選んだファイル, アプリ, 項目, アイコン)。ファイルを選んでいなければ None
    pub(super) fn open_with_items(&self) -> Option<(Vec<String>, Vec<shell::OpenWithApp>, Vec<(String, bool)>, Vec<String>)> {
        let files: Vec<String> = {
            let pane = self.p(self.cur());
            let entries = pane.model.entries.borrow();
            let dir = pane.path.borrow();
            pane.model
                .selected_indices()
                .into_iter()
                .filter_map(|i| entries.get(i))
                .filter(|e| !e.dir)
                .map(|e| join(&dir, &e.name))
                .collect()
        };
        let first = files.first().cloned()?;
        let ext = std::path::Path::new(&first).extension().map(|e| format!(".{}", e.to_string_lossy())).unwrap_or_default();
        let handlers = shell::open_with_handlers(&ext);
        let mut items: Vec<(String, bool)> = handlers.iter().map(|a| (a.name.clone(), a.default)).collect();
        let icons: Vec<String> = handlers.iter().map(|a| a.icon.clone()).collect();
        if !items.is_empty() {
            items.push(("-".into(), false));
        }
        items.push(("別のプログラムを選択…".into(), false));
        Some((files, handlers, items, icons))
    }

    /// 「プログラムから開く」のメニューで k 番目を選んだ（アプリの後ろは区切り線と「別のプログラムを選択」）
    pub(super) fn open_with_pick(&self, files: &[String], handlers: &[shell::OpenWithApp], k: usize) {
        let Some(first) = files.first() else { return };
        let r = match handlers.get(k) {
            Some(a) => shell::open_with(self.hwnd.get(), &a.handler, files),
            None => {
                panel::set_suppress(true);
                let r = shell::open_with_dialog(self.hwnd.get(), first);
                panel::set_suppress(false);
                r
            }
        };
        if let Err(e) = r {
            self.set_status(e, true);
        }
    }

    fn single_selected_dir(&self) -> Option<String> {
        let pane = self.p(self.cur());
        let [i] = pane.model.selected_indices()[..] else { return None };
        let entries = pane.model.entries.borrow();
        let e = entries.get(i).filter(|e| e.dir)?;
        Some(join(&pane.path.borrow(), &e.name))
    }

    /// 検索の文字が変わった。アクティブなペインの表示中のフォルダーを名前で絞り込む
    fn search(&self, text: &str) {
        let slot = self.cur();
        let pane = self.p(slot);
        *pane.search_text.borrow_mut() = text.to_string();
        let f = text.trim().to_lowercase();
        if *pane.filter.borrow() == f {
            return;
        }
        *pane.filter.borrow_mut() = f;
        self.reload(slot);
    }

    fn go_back(&self) {
        let slot = self.cur();
        let pane = self.p(slot);
        let prev = pane.back.borrow_mut().pop();
        if let Some(p) = prev {
            pane.fwd.borrow_mut().push(pane.path.borrow().clone());
            self.navigate(slot, p, false);
        }
    }

    fn go_forward(&self) {
        let slot = self.cur();
        let pane = self.p(slot);
        let next = pane.fwd.borrow_mut().pop();
        if let Some(p) = next {
            pane.back.borrow_mut().push(pane.path.borrow().clone());
            self.navigate(slot, p, false);
        }
    }

    fn go_up(&self) {
        let slot = self.cur();
        let p = self.p(slot).path.borrow().clone();
        if p.is_empty() {
            return;
        }
        let trimmed = p.trim_end_matches('\\');
        let parent = if trimmed.len() <= 2 {
            String::new()
        } else {
            match trimmed.rfind('\\') {
                Some(i) if i <= 2 => format!("{}\\", &trimmed[..i]),
                Some(i) => trimmed[..i].to_string(),
                None => String::new(),
            }
        };
        self.navigate(slot, parent, true);
    }

    fn open(&self, slot: usize, i: usize) {
        let (path, dir) = {
            let pane = self.p(slot);
            let entries = pane.model.entries.borrow();
            let Some(e) = entries.get(i) else { return };
            (join(&pane.path.borrow(), &e.name), e.dir)
        };
        if dir {
            self.navigate(slot, path, true);
        } else if let Err(e) = shell::open_path(self.hwnd.get(), &path) {
            self.status(slot, e, true);
        }
    }

    /// 行を中ボタンで押した: フォルダーなら新しいペインで開く（ファイルは何もしない）
    fn open_row_in_new_pane(&self, slot: usize, i: usize) {
        let path = {
            let pane = self.p(slot);
            let entries = pane.model.entries.borrow();
            let Some(e) = entries.get(i).filter(|e| e.dir) else { return };
            join(&pane.path.borrow(), &e.name)
        };
        self.open_in_new_pane(path, Some(slot));
    }

    fn select_only(&self, slot: usize, i: usize) {
        let pane = self.p(slot);
        pane.model.clear_selection();
        pane.model.set_selected(i, true);
        pane.anchor.set(Some(i));
    }

    fn row_down(&self, slot: usize, i: usize, left: bool, ctrl: bool, shift: bool) {
        let pane = self.p(slot);
        if !left {
            if !pane.model.is_selected(i) {
                self.select_only(slot, i);
            }
            return;
        }
        match (shift, ctrl, pane.anchor.get()) {
            (true, _, Some(a)) => {
                if !ctrl {
                    pane.model.clear_selection();
                }
                for k in a.min(i)..=a.max(i) {
                    pane.model.set_selected(k, true);
                }
            }
            (_, true, _) => {
                let v = !pane.model.is_selected(i);
                pane.model.set_selected(i, v);
                pane.anchor.set(Some(i));
            }
            _ => {
                if !pane.model.is_selected(i) {
                    self.select_only(slot, i);
                }
            }
        }
    }

    /// 設定ファイルが外（手編集など）で書き換えられていたら読み直す。アプリは変更のたびにすぐ保存しているので、
    /// メモリ上の設定とファイルが違うのは外で書き換えられたときだけ。読み直さずに保存すると手で書いた内容が消える
    /// 保存してよければ true。外で書き換えられたファイルが読めない（JSON の書き損じ、他のアプリが掴んでいる）ときは
    /// false を返してステータス欄で知らせる。そのまま保存すると、手で書いた内容が知らせなしに消えるため
    fn refresh_settings(&self) -> bool {
        let now = settings_file_mtime();
        if now == [None; 3] || now == self.settings_mtime.get() {
            return true;
        }
        // 読み直しの結果を先に受け取る（settings.json が無いときは、お気に入り・ペインだけを今の設定へ読み直す）
        let read = settings::read_dir(&settings::settings_dir(), &mut self.settings.borrow_mut());
        match read {
            Ok(mut fresh) => {
                // 自動起動は設定ではなく実際のレジストリが正
                fresh.run_at_startup = crate::startup::is_enabled();
                // 設定画面を開いている間は、画面で変えた値（確定前）を残す
                if screen::is_open() {
                    settings::copy_screen_fields(&self.settings.borrow(), &mut fresh);
                }
                *self.settings.borrow_mut() = fresh;
                self.settings_mtime.set(now);
                self.apply_view_settings();
                true
            }
            Err(settings::ReadError::Missing) => {
                self.settings_mtime.set(now);
                true
            }
            Err(settings::ReadError::Unreadable(e) | settings::ReadError::Invalid(e)) => {
                show_error(format!("設定ファイルを読み直せないため、変更を保存しませんでした（書式を確認してください）: {e}"));
                false
            }
        }
    }

    /// フォルダーの表示の段階（覚えた表示が無ければ既定の表示）
    fn view_of(&self, path: &str) -> i32 {
        let s = self.settings.borrow();
        s.folder_views
            .get(&settings::folder_view_key(path))
            .and_then(|m| settings::view_level(m))
            .unwrap_or_else(|| s.default_view_level())
    }

    /// 開いているペインの表示を、今の設定（覚えた表示・既定の表示）に合わせる（設定画面で既定の表示を変えたとき）
    fn apply_views(&self) {
        for s in self.order.borrow().clone() {
            let pane = self.p(s);
            let view = self.view_of(&pane.path.borrow());
            if pane.model.view.get() != view {
                self.show_view(s, view);
            }
        }
    }

    /// ペインの表示を段階 view にする（覚えはしない）。選択中の項目が見える位置へスクロールし直す
    fn show_view(&self, slot: usize, view: i32) {
        let pane = self.p(slot);
        pane.model.view.set(view);
        pane.model.notify.reset();
        self.set_info(slot, |i| i.view = view);
        self.ui().invoke_set_scroll(slot as i32, 0.0);
        if let Some(&first) = pane.model.selected_indices().first() {
            // 一覧が作り直されてから位置を合わせる
            slint::Timer::single_shot(Duration::ZERO, move || with(|a| a.ensure_visible(slot, first)));
        }
    }

    /// 表示を切り替え、そのフォルダーの表示として覚える。view が負ならアイコン表示（今アイコン表示ならそのまま、詳細なら設定の大きさ）
    fn set_view(&self, slot: usize, view: i32) {
        self.activate(slot);
        let pane = self.p(slot);
        let cur = pane.model.view.get();
        let view = match view {
            v if v < 0 && cur > 0 => cur,
            v if v < 0 => self.settings.borrow().icon_level(),
            v => v.clamp(0, 4),
        };
        if cur != view {
            self.show_view(slot, view);
        }
        let key = settings::folder_view_key(&pane.path.borrow());
        let mode = settings::view_name(view);
        // 切り離したウィンドウは、本体に覚えてもらう
        if crate::detach::is_detached() {
            self.settings.borrow_mut().folder_views.insert(key.clone(), mode.to_string());
            crate::detach::remember_view(&key, mode);
            return;
        }
        if self.settings.borrow().folder_views.get(&key).map(String::as_str) == Some(mode) {
            return;
        }
        if !self.refresh_settings() {
            return;
        }
        self.settings.borrow_mut().folder_views.insert(key, mode.to_string());
        self.save_settings();
    }

    /// キー操作（Ctrl+Shift+数字）で、選択中のペインの表示を切り替える（設定画面を開いている間はしない）
    fn key_view(&self, view: i32) {
        if self.ui().get_settings_open() {
            return;
        }
        self.set_view(self.cur(), view);
    }

    /// Ctrl+ホイール: (x, y)（ウィンドウ内の論理座標）にあるペインの表示を 1 段階変える。
    /// up は大きくする。小アイコンより小さくすると詳細表示にする
    fn wheel_view(&self, x: f32, y: f32, up: bool) {
        let ui = self.ui();
        if ui.get_settings_open() {
            return;
        }
        let hit = self.order.borrow().iter().copied().find(|&s| {
            let g = ui.invoke_list_geom(s as i32);
            x >= g.x && x < g.x + g.width && y >= g.y && y < g.y + g.height
        });
        if let Some(slot) = hit {
            let cur = self.p(slot).model.view.get();
            self.set_view(slot, if up { (cur + 1).min(4) } else { (cur - 1).max(0) });
        }
    }

    /// ウィンドウ内の (x, y) にある項目の番号（一覧の中で、項目の上のときだけ）
    fn index_at(&self, slot: usize, x: f32, y: f32) -> Option<usize> {
        let ui = self.ui();
        let g = ui.invoke_list_geom(slot as i32);
        let top = y - g.y - ui.invoke_scroll_of(slot as i32);
        if top < 0.0 {
            return None;
        }
        let i = if self.p(slot).model.view.get() > 0 {
            let col = (x - g.x - ui.get_tile_margin()) / g.tile_w;
            let cols = g.cols.max(1) as usize;
            if col < 0.0 || col as usize >= cols {
                return None;
            }
            (top / g.tile_h) as usize * cols + col as usize
        } else {
            (top / ui.get_row_h()) as usize
        };
        (i < self.p(slot).model.row_count()).then_some(i)
    }

    fn save_settings(&self) {
        // 切り離したウィンドウは設定ファイルに書かない（本体と同時に書くと内容が消える）
        if crate::detach::is_detached() {
            return;
        }
        // 設定画面を開いている間は、画面の項目を開いたときの値にして保存する（確定前の値をファイルに書かない）
        let masked = screen::orig().map(|orig| {
            let mut s = self.settings.borrow().clone();
            settings::copy_screen_fields(&orig, &mut s);
            s
        });
        let result = match &masked {
            Some(s) => settings::save(s),
            None => settings::save(&self.settings.borrow()),
        };
        match result {
            Ok(()) => self.settings_mtime.set(settings_file_mtime()),
            Err(e) => show_error(format!("設定を保存できませんでした: {e}")),
        }
    }

    fn select_all(&self) {
        let slot = self.cur();
        let m = &self.p(slot).model;
        for i in 0..m.row_count() {
            m.set_selected(i, true);
        }
        self.update_selection(slot);
    }

    fn invert_selection(&self) {
        let slot = self.cur();
        let m = &self.p(slot).model;
        for i in 0..m.row_count() {
            let v = !m.is_selected(i);
            m.set_selected(i, v);
        }
        self.update_selection(slot);
    }

    fn clear_selection(&self, slot: usize) {
        self.p(slot).model.clear_selection();
        self.update_selection(slot);
    }

    /// 選択中の項目を既定のアプリで開く。1 つだけならフォルダーは中へ入る。複数ならファイルだけを開く
    fn open_selected(&self) {
        let slot = self.cur();
        let pane = self.p(slot);
        let sel = pane.model.selected_indices();
        if let [i] = sel[..] {
            self.open(slot, i);
            return;
        }
        let files: Vec<String> = {
            let entries = pane.model.entries.borrow();
            let dir = pane.path.borrow();
            sel.iter().filter_map(|&i| entries.get(i)).filter(|e| !e.dir).map(|e| join(&dir, &e.name)).collect()
        };
        for p in files {
            if let Err(e) = shell::open_path(self.hwnd.get(), &p) {
                self.set_status(e, true);
            }
        }
    }

    /// 一覧でのキー操作。押したペインをアクティブにしてから処理する
    fn key(&self, slot: usize, text: &SharedString, alt: bool, ctrl: bool, shift: bool) -> bool {
        self.activate(slot);
        let is = |k: Key| *text == SharedString::from(k);
        if alt && is(Key::LeftArrow) {
            self.go_back();
        } else if alt && is(Key::RightArrow) {
            self.go_forward();
        } else if alt && is(Key::UpArrow) {
            self.go_up();
        } else if is(Key::Backspace) {
            self.go_back();
        } else if is(Key::F5) {
            self.refresh(slot);
        } else if alt && is(Key::Return) {
            self.properties();
        } else if is(Key::F2) {
            self.rename_selected();
        } else if !ctrl && !alt && is(Key::Delete) {
            // Shift+Delete で完全に削除。Ctrl・Alt が付いているときは何もしない（誤って完全に削除しないように）
            self.delete(shift);
        } else if ctrl && shift && text.as_str().eq_ignore_ascii_case("n") {
            self.new_folder();
        } else if ctrl && text.as_str().eq_ignore_ascii_case("c") {
            self.copy_to_clipboard(false);
        } else if ctrl && text.as_str().eq_ignore_ascii_case("x") {
            self.copy_to_clipboard(true);
        } else if ctrl && text.as_str().eq_ignore_ascii_case("v") {
            self.paste();
        } else if ctrl && !alt && text.as_str().eq_ignore_ascii_case("z") {
            // Ctrl+Shift+Z はやり直し（Ctrl+Y と同じ）
            if shift {
                self.redo();
            } else {
                self.undo();
            }
        } else if ctrl && !alt && !shift && text.as_str().eq_ignore_ascii_case("y") {
            self.redo();
        } else if is(Key::Return) {
            if let [i] = self.p(slot).model.selected_indices()[..] {
                self.open(slot, i);
            }
        } else if is(Key::Escape) {
            panel::request_hide();
        } else if ctrl && text.as_str().eq_ignore_ascii_case("a") {
            self.select_all();
        } else {
            return false;
        }
        true
    }
}

/// 画面を組み立てて操作をつなぐ。hwnd はウィンドウ生成後に set_hwnd で渡す
pub fn setup(ui: &Panel, app_settings: AppSettings, load_result: LoadResult) -> Rc<App> {
    let scale = ui.window().scale_factor();
    let icons = Rc::new(IconCache {
        pool: shell::IconPool::new(4),
        size: (16.0 * scale).round() as i32,
        scale,
        images: RefCell::new(HashMap::new()),
        waiting: RefCell::new(HashMap::new()),
    });
    let panes: Vec<Pane> = (0..SLOTS)
        .map(|slot| {
            Pane::new(Rc::new(FileModel {
                slot,
                dir: RefCell::new(String::new()),
                entries: RefCell::new(Vec::new()),
                selected: RefCell::new(Vec::new()),
                generation: Cell::new(0),
                notify: ModelNotify::default(),
                icons: icons.clone(),
                view: Cell::new(0),
            }))
        })
        .collect();
    for (slot, p) in panes.iter().enumerate() {
        let rows = ModelRc::from(p.model.clone());
        match slot {
            0 => ui.set_rows0(rows),
            1 => ui.set_rows1(rows),
            2 => ui.set_rows2(rows),
            _ => ui.set_rows3(rows),
        }
    }
    let infos = Rc::new(VecModel::from(vec![unused_info(); SLOTS]));
    ui.set_panes(ModelRc::from(infos.clone()));
    let side = sidebar::Side::new(ui);
    ui.set_side_by_side(app_settings.side_by_side_panes);

    let a = Rc::new(App {
        ui: ui.as_weak(),
        hwnd: Cell::new(0),
        panes,
        infos,
        order: RefCell::new(Vec::new()),
        active: Cell::new(0),
        restoring: Cell::new(true),
        side,
        settings: RefCell::new(app_settings),
        settings_mtime: Cell::new(settings_file_mtime()),
        pinned: Cell::new(false),
        icons,
        crumb_paths: RefCell::new(Vec::new()),
        crumb_names: RefCell::new(Vec::new()),
        undo: RefCell::new(Vec::new()),
        redo: RefCell::new(Vec::new()),
        jobs: RefCell::new(std::collections::VecDeque::new()),
        busy: Cell::new(false),
        default_app_icons: RefCell::new(HashMap::new()),
        open_icon_key: RefCell::new(String::new()),
    });
    APP.with(|g| *g.borrow_mut() = Some(a.clone()));

    // ---- 操作系・コマンドバー（アクティブなペインに対して働く）
    ui.on_back(|| with(|a| a.go_back()));
    ui.on_forward(|| with(|a| a.go_forward()));
    ui.on_up(|| with(|a| a.go_up()));
    ui.on_refresh(|| with(|a| a.refresh(a.cur())));
    ui.on_navigate(|p| with(|a| { a.navigate(a.cur(), p.trim().to_string(), true); }));
    ui.on_toggle_pin(|| {
        with(|a| {
            a.pinned.set(!a.pinned.get());
            panel::set_pinned(a.pinned.get());
            a.ui().set_pinned(a.pinned.get());
        })
    });
    // サイドバーの開閉。設定の「サイドバーを出す」（ShowFavorites）に保存する
    ui.on_toggle_sidebar(|| {
        with(|a| {
            if !a.refresh_settings() {
                return;
            }
            let on = {
                let mut s = a.settings.borrow_mut();
                s.show_favorites = !s.show_favorites;
                s.show_favorites
            };
            a.ui().set_show_sidebar(on);
            a.save_settings();
        })
    });
    ui.on_clear_selection(|| with(|a| a.clear_selection(a.cur())));
    ui.on_select_all(|| with(|a| a.select_all()));
    ui.on_invert_selection(|| with(|a| a.invert_selection()));
    ui.on_open_selected(|| with(|a| a.open_selected()));
    ui.on_close_panel(panel::request_hide);
    // パネルの内側の境目のドラッグ。離したら大きさの割合を保存する
    ui.on_panel_resize(|phase| {
        let Some(percent) = panel::resize_drag(phase) else { return };
        with(|a| {
            if a.refresh_settings() {
                let mut s = a.settings.borrow_mut();
                if matches!(s.edge, settings::PanelEdge::Left | settings::PanelEdge::Right) {
                    s.panel_width_percent = percent;
                } else {
                    s.panel_height_percent = percent;
                }
                drop(s);
                a.save_settings();
            }
        })
    });
    ui.on_crumb_clicked(|i| {
        with(|a| {
            let p = a.crumb_paths.borrow().get(i as usize).cloned();
            if let Some(p) = p {
                a.navigate(a.cur(), p, true);
            }
        })
    });
    // メニューはクリックの処理を抜けてから出す。処理の途中で出すと、ボタンが押されたままの扱いになり、
    // メニューの外を押して閉じた直後に同じボタンのクリックがもう一度届いて開き直す
    ui.on_crumb_menu(|i, x, y| later(move |a| a.crumb_menu(i as usize, x, y)));
    ui.on_new_menu(|x, y| later(move |a| a.new_menu(x, y)));
    ui.on_open_with_menu(|x, y| later(move |a| a.open_with_menu(x, y)));
    ui.on_more_menu(|x, y| later(move |a| a.more_menu(x, y)));
    ui.on_overflow_menu(|x, y| later(move |a| a.overflow_menu(x, y)));
    ui.on_search_changed(|t| with(|a| a.search(&t)));
    ui.on_new_folder(|| with(|a| a.new_folder()));
    ui.on_cut(|| with(|a| a.copy_to_clipboard(true)));
    ui.on_copy(|| with(|a| a.copy_to_clipboard(false)));
    ui.on_paste(|| with(|a| a.paste()));
    ui.on_delete(|permanent| with(|a| a.delete(permanent)));
    ui.on_undo(|| with(|a| a.undo()));
    ui.on_redo(|| with(|a| a.redo()));
    ui.on_properties(|| with(|a| a.properties()));
    ui.on_rename(|| with(|a| a.rename_selected()));
    ui.on_add_pane(|| with(|a| a.add_pane()));

    // ---- ペインごとの操作（押したペインをアクティブにする）
    let api = ui.global::<PaneApi>();
    api.on_activate(|s| {
        with(|a| {
            a.activate(s as usize);
            a.ui().invoke_focus_list();
        })
    });
    api.on_key(|s, text, alt, ctrl, shift| app().map(|a| a.key(s as usize, &text, alt, ctrl, shift)).unwrap_or(false));
    api.on_clear_selection(|s| {
        with(|a| {
            a.activate(s as usize);
            a.clear_selection(s as usize);
        })
    });
    api.on_sort_by(|s, col| {
        with(|a| {
            a.activate(s as usize);
            a.ui().invoke_focus_list();
            a.sort_by(
                s as usize,
                match col {
                    1 => SortKey::Date,
                    2 => SortKey::Size,
                    3 => SortKey::Kind,
                    _ => SortKey::Name,
                },
            )
        })
    });
    api.on_row_down(|s, i, ev| {
        with(|a| {
            let s = s as usize;
            a.activate(s);
            a.row_down(s, i as usize, ev.button == slint::platform::PointerEventButton::Left, ev.modifiers.control, ev.modifiers.shift);
            a.update_selection(s);
        })
    });
    api.on_row_up(|s, i, ev| {
        with(|a| {
            // 複数選択中の行をドラッグせずに離したら、その行だけを選び直す
            if !ev.modifiers.control && !ev.modifiers.shift {
                a.select_only(s as usize, i as usize);
                a.update_selection(s as usize);
            }
        })
    });
    api.on_row_open(|s, i| with(|a| a.open(s as usize, i as usize)));
    api.on_row_middle(|s, i| later(move |a| a.open_row_in_new_pane(s as usize, i as usize)));
    api.on_duplicate(|s| {
        later(move |a| {
            let path = a.p(s as usize).path.borrow().clone();
            a.open_in_new_pane(path, Some(s as usize));
        })
    });
    api.on_row_context(|s, i| {
        with(|a| {
            let s = s as usize;
            a.activate(s);
            if !a.p(s).model.is_selected(i as usize) {
                a.select_only(s, i as usize);
                a.update_selection(s);
            }
            let paths = a.p(s).model.selected_paths();
            panel::set_suppress(true);
            let r = shell::show_context_menu(a.hwnd.get(), &paths);
            panel::set_suppress(false);
            if let Err(e) = r {
                a.status(s, e, true);
            }
            // 名前の変更・削除などで中身が変わった可能性があるので取り直す
            slint::Timer::single_shot(Duration::from_millis(300), move || {
                with(|a| {
                    if a.is_used(s) {
                        a.refresh(s)
                    }
                })
            });
        })
    });
    api.on_row_drag(|s, i, _right| {
        with(|a| {
            let s = s as usize;
            if !a.p(s).model.is_selected(i as usize) {
                a.select_only(s, i as usize);
                a.update_selection(s);
            }
            let paths = a.p(s).model.selected_paths();
            panel::set_suppress(true);
            let r = shell::start_drag(a.hwnd.get(), &paths);
            panel::set_suppress(false);
            match r {
                Ok(effect) => {
                    a.status(s, format!("ドラッグ終了: {effect}"), false);
                    if effect == "move" && a.is_used(s) {
                        a.refresh(s);
                    }
                }
                Err(e) => a.status(s, e, true),
            }
        })
    });
    api.on_rename_done(|s, _i, text, ok, by_key| with(|a| a.end_rename(s as usize, ok.then(|| text.to_string()), by_key)));
    api.on_open_menu(|s, x, y| later(move |a| a.open_menu(s as usize, x, y)));
    api.on_move_pane(|s, to| with(|a| a.move_pane(s as usize, to as usize)));
    // 見出しをウィンドウの外へドラッグした・離した。パネルでは単独のウィンドウにし、単独のウィンドウではパネルへ戻す
    api.on_drag_outside(|_| {
        if crate::detach::is_detached() {
            crate::detach::drag_moved();
        }
    });
    api.on_drop_outside(|s| {
        if crate::detach::is_detached() {
            let path = app().map(|a| a.p(s as usize).path.borrow().clone()).unwrap_or_default();
            let target = if path.is_empty() { PC_PARSING_NAME.to_string() } else { path };
            if crate::detach::try_return(&target) {
                let _ = slint::quit_event_loop();
            }
        } else {
            later(move |a| a.detach_pane(s as usize));
        }
    });
    // 押したボタンを消すので、クリックの処理を抜けてから閉じる
    api.on_close(|s| later(move |a| a.close_pane(s as usize)));
    api.on_equalize(|| with(|a| a.ui().invoke_equalize()));
    // 見出しのドラッグ中にカーソルの横へ出す説明
    api.on_drag_label(|kind| {
        let text = match kind {
            1 => "切り離す",
            2 => "入れ替える",
            _ => "",
        };
        let dark = app().map(|a| a.ui().get_theme_mode() == 2).unwrap_or(true);
        crate::draglabel::show(text, dark);
    });
    api.on_set_view(|s, view| with(|a| a.set_view(s as usize, view)));
    ui.on_toggle_side_by_side(|| {
        with(|a| {
            let on = a.settings.borrow().side_by_side_panes;
            a.set_side_by_side(!on);
        })
    });
    sidebar::bind(ui);
    screen::bind(ui);
    menu::bind(ui);

    a.apply_view_settings();
    // 前回のペインを開き直す（最大 4 つ）。開けなければ（C# 版の仮想フォルダー "::{GUID}" 等）ユーザーフォルダー、C:\ の順に試す。
    // PC（ドライブ一覧）はシェルの解析名で保存している
    let (restore, panes) = {
        let s = a.settings.borrow();
        (s.restore_panes, s.panes.clone())
    };
    a.open_panes(restore, &panes);
    sidebar::init(&a);
    a.show_active();
    // 復元しない設定のときは、ユーザーが移動するまで保存しない（保存済みのペインを起動しただけで消さない）
    if a.settings.borrow().restore_panes {
        a.remember_panes();
    }
    if load_result == LoadResult::LoadFailed {
        show_error(
            "設定ファイルの一部を読み込めなかったため、その部分は既定の設定で起動しました（書き損じのファイルは .json.broken を付けて退避。開けなかったファイルは、読み直せるまで保存しません）".into(),
        );
    }
    a
}

pub fn set_hwnd(hwnd: isize) {
    if let Some(a) = app() {
        a.hwnd.set(hwnd);
        // ファイルピッカー拡張（有効なら一覧のウィンドウを作って見張る）。パネルのウィンドウができてから作る。
        // 切り離したウィンドウでは動かさない（本体が動かす）
        if !crate::detach::is_detached() {
            picker::sync(&a);
        }
    }
}

/// マウスの戻る・進むボタンを、パネルのどこで押しても効くようにする（C# 版と同じ）。
/// 一覧の行の上だけで受けると、空いている所やお気に入り欄の上では効かない。
/// サイドボタン（WM_XBUTTONUP）に加え、ドライバーによってはブラウザーの戻る・進むコマンド（WM_APPCOMMAND）として届くので両方受ける
pub fn install_mouse_navigation(hwnd: isize) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::Shell::SetWindowSubclass;
    unsafe {
        let _ = SetWindowSubclass(HWND(hwnd as *mut _), Some(mouse_nav_subclass), MOUSE_NAV_SUBCLASS_ID, 0);
    }
}

const MOUSE_NAV_SUBCLASS_ID: usize = 0x4E41;

unsafe extern "system" fn mouse_nav_subclass(
    hwnd: windows::Win32::Foundation::HWND,
    msg: u32,
    wp: windows::Win32::Foundation::WPARAM,
    lp: windows::Win32::Foundation::LPARAM,
    _id: usize,
    _data: usize,
) -> windows::Win32::Foundation::LRESULT {
    use windows::Win32::Foundation::LRESULT;
    const WM_SIZE: u32 = 0x0005;
    const SIZE_MINIMIZED: usize = 1;
    const WM_XBUTTONDOWN: u32 = 0x020B;
    const WM_XBUTTONUP: u32 = 0x020C;
    const WM_APPCOMMAND: u32 = 0x0319;
    const XBUTTON2: u16 = 2;
    const WM_KEYDOWN: u32 = 0x0100;
    const WM_MOUSEWHEEL: u32 = 0x020A;
    const MK_CONTROL: usize = 0x0008;
    const WHEEL_DELTA: i32 = 120;
    thread_local! {
        /// 細かく届くホイール（高精度のホイール・タッチパッド）を 1 段階分ずつにまとめる
        static WHEEL_SUM: Cell<i32> = const { Cell::new(0) };
    }
    const WM_MOVING: u32 = 0x0216;
    const WM_ENTERSIZEMOVE: u32 = 0x0231;
    const WM_EXITSIZEMOVE: u32 = 0x0232;
    thread_local! {
        /// 単独のウィンドウをタイトルバーで動かしている最中か（大きさの変更と分ける）
        static MOVING: Cell<bool> = const { Cell::new(false) };
    }
    const APPCOMMAND_BROWSER_BACKWARD: u16 = 1;
    const APPCOMMAND_BROWSER_FORWARD: u16 = 2;
    // 移動はメッセージ処理を抜けてから行う（一覧のモデルを書き換えるため）。対象はアクティブなペイン
    let go = |forward: bool| {
        slint::Timer::single_shot(Duration::ZERO, move || {
            with(|a| if forward { a.go_forward() } else { a.go_back() })
        })
    };
    match msg {
        // 押したときは何もせず、離したときに 1 回だけ動かす。どちらも自分で処理済みにして先へ渡さない
        // （渡すと既定の処理が WM_APPCOMMAND を作り、二重に動く）
        // それでも最小化されたら閉じた扱いにする（開いたままの扱いだと、画面端のトリガーが出ない）
        WM_SIZE if wp.0 == SIZE_MINIMIZED => {
            slint::Timer::single_shot(Duration::ZERO, panel::minimized);
            windows::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wp, lp)
        }
        // エクスプローラーと同じキー操作: Ctrl+Shift+1〜4＝特大・大・中・小アイコン、5＝詳細（選択中のペイン）。
        // 文字（Shift で記号になる）ではなくキーで見たいので、Slint へ渡す前にここで受ける
        WM_KEYDOWN if (0x31..=0x35).contains(&wp.0) && {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT};
            GetKeyState(VK_CONTROL.0 as i32) < 0 && GetKeyState(VK_SHIFT.0 as i32) < 0 && GetKeyState(VK_MENU.0 as i32) >= 0
        } =>
        {
            let view = 4 - (wp.0 as i32 - 0x31);
            slint::Timer::single_shot(Duration::ZERO, move || with(|a| a.key_view(view)));
            LRESULT(0)
        }
        // Ctrl+ホイール: カーソルの下のペインのアイコンの大きさを変える。パネルのどこでもスクロールはさせない
        WM_MOUSEWHEEL if wp.0 & MK_CONTROL != 0 => {
            let delta = ((wp.0 >> 16) & 0xFFFF) as u16 as i16 as i32;
            let sum = WHEEL_SUM.with(|s| {
                let v = s.get() + delta;
                s.set(v % WHEEL_DELTA);
                v
            });
            if sum.abs() >= WHEEL_DELTA {
                let mut pt = windows::Win32::Foundation::POINT { x: (lp.0 & 0xFFFF) as i16 as i32, y: ((lp.0 >> 16) & 0xFFFF) as i16 as i32 };
                let _ = windows::Win32::Graphics::Gdi::ScreenToClient(hwnd, &mut pt);
                let up = sum > 0;
                slint::Timer::single_shot(Duration::ZERO, move || {
                    with(|a| {
                        let scale = a.ui().window().scale_factor();
                        a.wheel_view(pt.x as f32 / scale, pt.y as f32 / scale, up)
                    })
                });
            }
            LRESULT(0)
        }
        // 単独のウィンドウ自体をドラッグしたとき: 見出しのドラッグと同じく、画面端でパネルを開き、パネルの上で離せばペインに戻す
        WM_ENTERSIZEMOVE if crate::detach::is_detached() => {
            MOVING.with(|m| m.set(false));
            windows::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wp, lp)
        }
        WM_MOVING if crate::detach::is_detached() => {
            MOVING.with(|m| m.set(true));
            crate::detach::drag_moved();
            windows::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wp, lp)
        }
        WM_EXITSIZEMOVE if crate::detach::is_detached() && MOVING.with(|m| m.replace(false)) => {
            slint::Timer::single_shot(Duration::ZERO, || {
                let Some(path) = app().map(|a| a.p(a.cur()).path.borrow().clone()) else { return };
                let target = if path.is_empty() { PC_PARSING_NAME.to_string() } else { path };
                if crate::detach::try_return(&target) {
                    let _ = slint::quit_event_loop();
                }
            });
            windows::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wp, lp)
        }
        WM_XBUTTONDOWN => LRESULT(1),
        WM_XBUTTONUP => {
            go(((wp.0 >> 16) & 0xFFFF) as u16 == XBUTTON2);
            LRESULT(1)
        }
        WM_APPCOMMAND => match (((lp.0 >> 16) & 0xFFFF) as u16) & !0xF000 {
            APPCOMMAND_BROWSER_BACKWARD => {
                go(false);
                LRESULT(1)
            }
            APPCOMMAND_BROWSER_FORWARD => {
                go(true);
                LRESULT(1)
            }
            _ => windows::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wp, lp),
        },
        _ => windows::Win32::UI::Shell::DefSubclassProc(hwnd, msg, wp, lp),
    }
}
/// 固定／解除のホットキー。設定画面を出している間は、固定を設定画面が預かっているので何もしない
pub fn toggle_pin() {
    if let Some(ui) = app().and_then(|a| a.ui.upgrade()) {
        if !ui.get_settings_open() {
            ui.invoke_toggle_pin();
        }
    }
}

/// パネルを開き直したときなど、固定が解除されたことをボタンの表示に反映する
pub fn sync_pinned(pinned: bool) {
    if let Some(a) = app() {
        a.pinned.set(pinned);
        if let Some(ui) = a.ui.upgrade() {
            ui.set_pinned(pinned);
        }
    }
}

/// ペインの操作に関係しないエラー（ホットキーの登録失敗、設定ファイル、サイドバー等）をエラーのダイアログで知らせる。
/// 別のスレッドで出す（メインスレッドでダイアログを出すと、その間 Slint のタイマーが止まり、パネルのスライド等が止まった）。
/// 最前面のパネルの後ろに隠れないよう最前面で出し、出している間はパネルを自動で閉じない
pub fn show_error(message: String) {
    panel::set_suppress(true);
    std::thread::spawn(move || {
        use windows::core::HSTRING;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, MB_ICONERROR, MB_OK, MB_SETFOREGROUND, MB_TOPMOST};
        unsafe {
            MessageBoxW(None, &HSTRING::from(message.as_str()), &HSTRING::from("ExploLauncher"), MB_OK | MB_ICONERROR | MB_TOPMOST | MB_SETFOREGROUND);
        }
        let _ = slint::invoke_from_event_loop(|| panel::set_suppress(false));
    });
}

/// 新しい単独のウィンドウを開く（二重起動・トレイメニュー・ホットキー）。フォルダーは「ペインを追加」と同じ
pub fn open_new_window() {
    with(|a| a.spawn_new_window());
}

/// 新しいペインを開くホットキー。閉じていればパネルを開いてから足す。4 つあれば知らせるだけ
pub fn new_pane_hotkey() {
    if !panel::is_visible() {
        panel::show_at_cursor();
    }
    later(|a| {
        if a.ui().get_settings_open() {
            return;
        }
        if (0..SLOTS).all(|s| a.is_used(s)) {
            a.set_status("ペインは 4 つまでです".into(), false);
        } else {
            a.add_pane();
        }
    });
}

/// アップデートの状態を設定の「バージョン情報」へ出す。version は更新できる版（無ければ空）、busy は確認・ダウンロード中
pub fn set_update_state(status: &str, version: &str, busy: bool) {
    with(|a| {
        let ui = a.ui();
        let api = ui.global::<crate::SettingsApi>();
        api.set_update_status(status.into());
        api.set_update_version(version.into());
        api.set_update_busy(busy);
    });
}

/// トレイメニューの「設定」: パネルを開いて設定画面を出す
pub fn open_settings_from_tray() {
    panel::show_at_cursor();
    later(|a| {
        let ui = a.ui();
        if !ui.get_settings_open() {
            ui.invoke_open_settings();
        }
    });
}

/// 設定フォルダーをエクスプローラーで開く（設定画面のバージョン情報から）
pub fn open_settings_folder() {
    let dir = settings::settings_dir();
    let _ = std::fs::create_dir_all(&dir);
    let hwnd = app().map(|a| a.hwnd.get()).unwrap_or(0);
    if let Err(e) = shell::open_path(hwnd, &dir.to_string_lossy()) {
        show_error(e);
    }
}
/// イベントの処理を抜けてから f を呼ぶ
fn later(f: impl FnOnce(&App) + 'static) {
    slint::Timer::single_shot(Duration::ZERO, move || with(f));
}

fn with(f: impl FnOnce(&App)) {
    if let Some(a) = app() {
        f(&a);
    }
}
