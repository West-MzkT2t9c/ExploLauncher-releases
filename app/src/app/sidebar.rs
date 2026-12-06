//! サイドバー（お気に入りとフォルダーツリー）と、エクスプローラーの取り込み。
//! お気に入りは設定の階層（FavoriteNode）を、開いているグループの中身だけ並べた行で出す。行ごとに階層の位置
//! （先頭からの番号の並び）を控えておき、操作はその位置で設定を書き換える。
//! フォルダーツリーの根は「ホーム」（既知のフォルダー）と「PC」（ドライブ）。子は開いたときに読む

use super::*;
use crate::{ExplorerItem, FavRow, SideApi, TreeRow};
use slint::Color;

/// 「ホーム」のシェル上の名前（ツリーの根。開いた状態の保存にも使う）
const HOME_PARSING_NAME: &str = "::{F874310E-B6B7-47DC-BC84-B9E6B38F5903}";

/// 色を付けるときの色（色の名前、色、既定のラベル）。ラベルは設定画面で変えられる（色だけに頼らない）
const PALETTE: [(&str, &str, &str); 6] = settings::TAG_COLORS;

/// 設定の追加項目（C# 版に無い）: フォルダーツリーの見出しを開いているか
const SHOW_TREE_KEY: &str = settings::KEY_SHOW_TREE;

/// "#RRGGBB"（"#AARRGGBB" も可）を色にする
fn parse_color(s: &str) -> Option<Color> {
    let h = s.trim().strip_prefix('#')?;
    let v = u32::from_str_radix(h, 16).ok()?;
    match h.len() {
        6 => Some(Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8)),
        8 => Some(Color::from_argb_u8((v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8)),
        _ => None,
    }
}

/// お気に入りの表示名（名前が空ならフォルダー名）
pub(super) fn fav_label(n: &FavoriteNode) -> String {
    match (&n.path, n.name.is_empty()) {
        (Some(p), true) => p.trim_end_matches('\\').rsplit('\\').next().filter(|s| !s.is_empty()).unwrap_or(p).to_string(),
        _ => n.name.clone(),
    }
}

/// お気に入りがファイルか（ファイルは押すと既定のアプリで開く）
fn is_file(path: &str) -> bool {
    std::path::Path::new(path).is_file()
}

fn parent_dir(path: &str) -> String {
    std::path::Path::new(path).parent().map(|d| d.to_string_lossy().into_owned()).unwrap_or_default()
}

/// お気に入りのパスを、ペインで開くフォルダーにする（PC はシェルの解析名で持つ）
fn fav_target(path: &str) -> String {
    if path.eq_ignore_ascii_case(PC_PARSING_NAME) {
        String::new()
    } else {
        path.to_string()
    }
}

fn node_at<'a>(nodes: &'a [FavoriteNode], at: &[usize]) -> Option<&'a FavoriteNode> {
    let (first, rest) = at.split_first()?;
    let n = nodes.get(*first)?;
    if rest.is_empty() {
        Some(n)
    } else {
        node_at(&n.children, rest)
    }
}

fn node_at_mut<'a>(nodes: &'a mut [FavoriteNode], at: &[usize]) -> Option<&'a mut FavoriteNode> {
    let (first, rest) = at.split_first()?;
    let n = nodes.get_mut(*first)?;
    if rest.is_empty() {
        Some(n)
    } else {
        node_at_mut(&mut n.children, rest)
    }
}

/// at の親の子の並び（at が根の直下なら根の並び）
fn siblings_mut<'a>(nodes: &'a mut Vec<FavoriteNode>, at: &[usize]) -> Option<&'a mut Vec<FavoriteNode>> {
    match at.split_last() {
        Some((_, [])) => Some(nodes),
        Some((_, parent)) => node_at_mut(nodes, parent).map(|n| &mut n.children),
        None => None,
    }
}

fn take_node(nodes: &mut Vec<FavoriteNode>, at: &[usize]) -> Option<FavoriteNode> {
    let list = siblings_mut(nodes, at)?;
    let i = *at.last()?;
    (i < list.len()).then(|| list.remove(i))
}

/// from を取り除いたあとの、at の位置を直す（同じ並びの後ろにあれば 1 つ前へずれる）
fn shift_after_remove(at: &mut [usize], from: &[usize]) {
    let d = from.len() - 1;
    if at.len() > d && at[..d] == from[..d] && at[d] > from[d] {
        at[d] -= 1;
    }
}

/// お気に入りを動かす。target: 先の行の位置（None は末尾）、mode: 0=前・1=後・2=グループの中。
/// 動かしたら true。自分自身や自分の中へは動かさない
pub(super) fn move_node(nodes: &mut Vec<FavoriteNode>, from: &[usize], target: Option<&[usize]>, mode: i32) -> bool {
    if let Some(t) = target {
        if t.starts_with(from) {
            return false;
        }
    }
    let Some(target) = target else {
        let Some(n) = take_node(nodes, from) else { return false };
        nodes.push(n);
        return true;
    };
    let Some(t_node) = node_at(nodes, target) else { return false };
    let t_group = t_node.path.is_none();
    // 開いているグループの「後」は、見た目どおり中の先頭へ入れる
    let (into, at_start) = match mode {
        2 if t_group => (true, false),
        1 if t_group && t_node.expanded && !t_node.children.is_empty() => (true, true),
        _ => (false, false),
    };
    let Some(n) = take_node(nodes, from) else { return false };
    let mut t = target.to_vec();
    shift_after_remove(&mut t, from);
    if into {
        let Some(g) = node_at_mut(nodes, &t) else { return false };
        g.expanded = true;
        if at_start {
            g.children.insert(0, n);
        } else {
            g.children.push(n);
        }
    } else {
        let Some(list) = siblings_mut(nodes, &t) else { return false };
        let i = *t.last().unwrap() + if mode == 1 { 1 } else { 0 };
        list.insert(i.min(list.len()), n);
    }
    true
}

/// フォルダーツリーの 1 行
#[derive(Clone)]
struct TreeNode {
    /// パス（ホームと PC はシェルの解析名）
    id: String,
    label: String,
    depth: usize,
}

pub(super) struct Side {
    /// 出しているお気に入りの行ごとの、階層での位置
    fav_rows: RefCell<Vec<Vec<usize>>>,
    favs_model: Rc<VecModel<FavRow>>,
    /// 名前を変更中のお気に入りの位置
    renaming: RefCell<Option<Vec<usize>>>,
    tree_rows: RefCell<Vec<TreeNode>>,
    tree_model: Rc<VecModel<TreeRow>>,
    /// 読んだフォルダーの子（キーは小文字の id）。開くたびに読み直す
    tree_children: RefCell<HashMap<String, Vec<(String, String)>>>,
    /// ドロップ先として強調しているツリーの行
    tree_drop: Cell<Option<usize>>,
    explorers: RefCell<Vec<shell::ExplorerWindow>>,
    explorers_model: Rc<VecModel<ExplorerItem>>,
    /// 「ホーム」の表示名（シェルに毎回問い合わせない）
    home_label: String,
}

impl Side {
    pub(super) fn new(ui: &Panel) -> Self {
        let s = Side {
            fav_rows: RefCell::new(Vec::new()),
            favs_model: Rc::new(VecModel::default()),
            renaming: RefCell::new(None),
            tree_rows: RefCell::new(Vec::new()),
            tree_model: Rc::new(VecModel::default()),
            tree_children: RefCell::new(HashMap::new()),
            tree_drop: Cell::new(None),
            explorers: RefCell::new(Vec::new()),
            explorers_model: Rc::new(VecModel::default()),
            home_label: shell::display_name(HOME_PARSING_NAME).unwrap_or_else(|| "ホーム".into()),
        };
        ui.set_favs(ModelRc::from(s.favs_model.clone()));
        ui.set_tree(ModelRc::from(s.tree_model.clone()));
        ui.set_explorers(ModelRc::from(s.explorers_model.clone()));
        s
    }
}

/// サイドバーでのドロップ先
pub enum SideTarget {
    /// お気に入り（行。None は行の無い所）
    Fav(Option<usize>),
    /// ツリーの行と、そのフォルダー
    Tree(usize, String),
}

/// ウィンドウ内の (x, y) のサイドバーでのドロップ先。サイドバーの外か、ツリーの行の無い所なら None
pub fn side_target(x: f32, y: f32) -> Option<SideTarget> {
    let a = app()?;
    let ui = a.ui.upgrade()?;
    let r = ZoneRect { x: ui.get_favs_x(), y: ui.get_favs_y(), w: ui.get_favs_width(), h: ui.get_favs_height() };
    if !r.contains(x, y) {
        return None;
    }
    let h = ui.get_side_row_h();
    let tree_y = ui.get_tree_list_y();
    let fav_h = ui.get_fav_row_h();
    // フォルダーの見出しから下はツリーの範囲（見出しの上や行の無い所には置けない）
    if y >= ui.get_tree_head_y() {
        if !ui.get_tree_open() || y < tree_y {
            return None;
        }
        let i = ((y - tree_y) / h) as usize;
        let id = a.side.tree_rows.borrow().get(i).map(|n| n.id.clone())?;
        // ホームと PC にはドロップできない
        return (!id.starts_with("::")).then_some(SideTarget::Tree(i, id));
    }
    let fy = ui.get_fav_list_y();
    if ui.get_favs_open() && y >= fy {
        let i = ((y - fy) / fav_h) as usize;
        if i < a.side.fav_rows.borrow().len() {
            return Some(SideTarget::Fav(Some(i)));
        }
    }
    Some(SideTarget::Fav(None))
}

/// ドロップ先の強調（お気に入りの行、ツリーの行）
/// お気に入りはグループの行だけを強調する（フォルダーの行の上は、その並びの末尾に入るので全体を強調する）
pub(super) fn set_side_drop(a: &App, fav_row: Option<usize>, tree_row: Option<usize>) {
    let group_row = fav_row.filter(|&r| a.fav_at(r).is_some_and(|(_, n)| n.path.is_none()));
    a.ui().set_drop_fav_row(group_row.map(|r| r as i32).unwrap_or(-1));
    let old = a.side.tree_drop.replace(tree_row);
    if old != tree_row {
        for r in [old, tree_row].into_iter().flatten() {
            if let Some(mut row) = a.side.tree_model.row_data(r) {
                row.drop = Some(r) == tree_row;
                a.side.tree_model.set_row_data(r, row);
            }
        }
    }
}

/// 外からのドロップでお気に入りに登録する。グループの行ならその中、フォルダーの行ならその並びの末尾、ほかは末尾
pub fn add_favorites_at(paths: Vec<String>, row: Option<usize>) {
    let Some(a) = app() else { return };
    let parent: Vec<usize> = match row.and_then(|r| a.side.fav_rows.borrow().get(r).cloned()) {
        Some(at) => {
            let s = a.settings.borrow();
            match node_at(&s.favorites, &at) {
                Some(n) if n.path.is_none() => at,
                _ => at[..at.len() - 1].to_vec(),
            }
        }
        None => Vec::new(),
    };
    a.add_favorites_into(paths, &parent, None);
}

impl App {
    // ------------------------------------------------------------ お気に入り

    pub(super) fn render_favs(&self) {
        let current = self.p(self.cur()).path.borrow().clone();
        let s = self.settings.borrow();
        let group_color = parse_color(&s.favorites_group_color).unwrap_or(Color::from_rgb_u8(0x37, 0x47, 0x4F));
        let mut rows = Vec::new();
        let mut at = Vec::new();
        fn walk(
            a: &App,
            nodes: &[FavoriteNode],
            at: &mut Vec<usize>,
            current: &str,
            group_color: Color,
            rows: &mut Vec<(Vec<usize>, FavRow)>,
        ) {
            for (i, n) in nodes.iter().enumerate() {
                at.push(i);
                let color = n.color.as_deref().and_then(parse_color);
                let row = match &n.path {
                    None => FavRow {
                        indent: (at.len() - 1) as i32,
                        group: true,
                        expanded: n.expanded,
                        label: n.name.as_str().into(),
                        has_tint: true,
                        tint: color.unwrap_or(group_color),
                        ..Default::default()
                    },
                    Some(p) => {
                        let target = p.clone();
                        let is_dir = target.starts_with("::") || std::path::Path::new(&target).is_dir();
                        FavRow {
                            indent: (at.len() - 1) as i32,
                            label: fav_label(n).into(),
                            path: p.as_str().into(),
                            icon: a.icons.get(icon_key(&target, is_dir), &target, Waiter::Fav),
                            has_tint: color.is_some(),
                            tint: color.unwrap_or_default(),
                            tag: n.color.as_deref().map(|c| a.settings.borrow().tag_label(c)).unwrap_or_default().into(),
                            // アクティブなペインで開いているフォルダーを現在地として強調する
                            selected: same_path(&fav_target(p), current) || (current.is_empty() && p.eq_ignore_ascii_case(PC_PARSING_NAME)),
                            ..Default::default()
                        }
                    }
                };
                let open = n.path.is_none() && n.expanded || n.path.is_some();
                rows.push((at.clone(), row));
                if open {
                    walk(a, &n.children, at, current, group_color, rows);
                }
                at.pop();
            }
        }
        walk(self, &s.favorites, &mut at, &current, group_color, &mut rows);
        drop(s);
        let renaming = self.side.renaming.borrow().clone();
        let rename_index = renaming.and_then(|r| rows.iter().position(|(at, _)| *at == r));
        if rename_index.is_none() {
            self.side.renaming.borrow_mut().take();
        }
        let (paths, items): (Vec<_>, Vec<_>) = rows.into_iter().unzip();
        // 並びが同じなら行ごとに差し替える（作り直すと、名前の変更の入力欄が入力中の文字ごと作り直されるため）
        if *self.side.fav_rows.borrow() == paths {
            for (i, item) in items.into_iter().enumerate() {
                if self.side.favs_model.row_data(i).as_ref() != Some(&item) {
                    self.side.favs_model.set_row_data(i, item);
                }
            }
        } else {
            *self.side.fav_rows.borrow_mut() = paths;
            self.side.favs_model.set_vec(items);
        }
        self.ui().set_fav_rename_index(rename_index.map(|i| i as i32).unwrap_or(-1));
    }

    fn fav_at(&self, row: usize) -> Option<(Vec<usize>, FavoriteNode)> {
        let at = self.side.fav_rows.borrow().get(row).cloned()?;
        let n = node_at(&self.settings.borrow().favorites, &at)?.clone();
        Some((at, n))
    }

    /// 設定を読み直してから f で書き換え、保存して出し直す。読み直せなければ書き換えない。
    /// strict: 画面の行（階層での位置）を元にした操作。外で書き換えられていたら位置がずれているので、書き換えずに出し直す
    pub(super) fn edit_favs(&self, strict: bool, f: impl FnOnce(&mut Vec<FavoriteNode>) -> bool) -> bool {
        let before = self.settings_mtime.get();
        if !self.refresh_settings() {
            return false;
        }
        // お気に入りのファイル（2 つ目）が外で変わったときだけ（ペイン等のファイルの変化では断らない）
        if strict && self.settings_mtime.get()[1] != before[1] {
            self.render_favs();
            super::show_error("お気に入りが外で変更されていたため、表示し直しました。もう一度操作してください".into());
            return false;
        }
        // 名前の変更中に並びが変わると、入力欄が別の項目に付くので、名前の変更はやめる
        if self.side.renaming.borrow_mut().take().is_some() {
            self.ui().set_fav_rename_index(-1);
        }
        let changed = f(&mut self.settings.borrow_mut().favorites);
        if changed {
            self.save_settings();
        }
        self.render_favs();
        changed
    }

    /// paths を parent（空は根）の中の index（None は末尾）へ登録する。登録済みのフォルダーは足さない
    pub(super) fn add_favorites_into(&self, paths: Vec<String>, parent: &[usize], index: Option<usize>) {
        let mut added = 0;
        let strict = !parent.is_empty() || index.is_some();
        let mut ok = false;
        self.edit_favs(strict, |favs| {
            ok = true;
            let mut new = Vec::new();
            for p in paths {
                if contains_folder(favs, &p) || new.iter().any(|n: &FavoriteNode| n.path.as_deref() == Some(p.as_str())) {
                    continue;
                }
                // エクスプローラーと同じ表示名（ダウンロード 等）で登録する
                let name = shell::display_name(&p).unwrap_or_else(|| {
                    p.trim_end_matches('\\').rsplit('\\').next().filter(|x| !x.is_empty()).unwrap_or(&p).to_string()
                });
                new.push(FavoriteNode::folder(&name, &p));
            }
            added = new.len();
            let list = if parent.is_empty() {
                Some(favs)
            } else {
                node_at_mut(favs, parent).map(|g| {
                    if added > 0 {
                        g.expanded = true;
                    }
                    &mut g.children
                })
            };
            let Some(list) = list else { return false };
            let at = index.unwrap_or(list.len()).min(list.len());
            for (k, n) in new.into_iter().enumerate() {
                list.insert(at + k, n);
            }
            added > 0
        });
        // 書き換えなかったとき（設定を読み直せない等）は、その知らせを残す
        if ok {
            self.set_status(format!("お気に入りに追加: {added} 件"), false);
        }
    }

    /// アクティブなペインのフォルダー（PC は解析名）
    fn current_folder_for_fav(&self) -> String {
        let p = self.p(self.cur()).path.borrow().clone();
        if p.is_empty() {
            PC_PARSING_NAME.to_string()
        } else {
            p
        }
    }

    fn fav_click(&self, row: usize) {
        let Some((at, n)) = self.fav_at(row) else { return };
        match &n.path {
            None => {
                self.edit_favs(true, |favs| match node_at_mut(favs, &at) {
                    Some(g) => {
                        g.expanded = !g.expanded;
                        true
                    }
                    None => false,
                });
            }
            // ファイルはダブルクリックで開く（fav_double_click）
            Some(p) if is_file(p) => {}
            Some(p) => {
                self.navigate(self.cur(), fav_target(p), true);
                self.ui().invoke_focus_list();
            }
        }
    }

    /// 中ボタン: フォルダーのお気に入りを新しいペインで開く（グループとファイルは何もしない）
    fn fav_middle_click(&self, row: usize) {
        let Some((_, n)) = self.fav_at(row) else { return };
        let Some(p) = n.path.as_deref().filter(|p| !is_file(p)) else { return };
        self.open_in_new_pane(fav_target(p), None);
    }

    /// ファイルのお気に入りを既定のアプリで開く（実行する）。フォルダーとグループは 1 回押しで済んでいるので何もしない
    fn fav_double_click(&self, row: usize) {
        let Some((_, n)) = self.fav_at(row) else { return };
        let Some(p) = n.path.as_deref().filter(|p| is_file(p)) else { return };
        if let Err(e) = shell::open_path(self.hwnd.get(), p) {
            super::show_error(e);
        }
    }

    fn fav_move(&self, from: usize, target: i32, mode: i32) {
        let rows = self.side.fav_rows.borrow().clone();
        let Some(from) = rows.get(from).cloned() else { return };
        let target = if target < 0 { None } else { rows.get(target as usize).cloned() };
        if target.is_none() && from.len() == 1 && from[0] + 1 == self.settings.borrow().favorites.len() {
            return;
        }
        self.edit_favs(true, |favs| move_node(favs, &from, target.as_deref(), mode));
    }

    /// お気に入りの行をペインの上で離した: そのペインで開く
    fn fav_drop_out(&self, row: usize, x: f32, y: f32) {
        let Some((_, n)) = self.fav_at(row) else { return };
        let Some(p) = n.path else { return };
        // ファイルは、それがあるフォルダーを開く
        let target = if is_file(&p) { parent_dir(&p) } else { fav_target(&p) };
        if let Some(slot) = self.pane_at(x, y) {
            self.activate(slot);
            self.navigate(slot, target, true);
            self.ui().invoke_focus_list();
        }
    }

    /// ウィンドウ内の座標にあるペイン（一覧の範囲）
    fn pane_at(&self, x: f32, y: f32) -> Option<usize> {
        let ui = self.ui();
        self.order.borrow().iter().copied().find(|&s| {
            let g = ui.invoke_list_geom(s as i32);
            ZoneRect { x: g.x, y: g.y, w: g.width, h: g.height }.contains(x, y)
        })
    }

    fn fav_drag_over(&self, x: f32, y: f32) {
        let over = self.pane_at(x, y);
        for s in 0..SLOTS {
            let on = over == Some(s);
            if self.info(s).drop_list != on {
                self.set_info(s, |i| i.drop_list = on);
            }
        }
    }

    fn fav_drag_end(&self) {
        for s in 0..SLOTS {
            if self.info(s).drop_list {
                self.set_info(s, |i| i.drop_list = false);
            }
        }
    }

    fn start_fav_rename(&self, at: Vec<usize>) {
        let Some(n) = node_at(&self.settings.borrow().favorites, &at).cloned() else { return };
        let name = fav_label(&n);
        *self.side.renaming.borrow_mut() = Some(at);
        let ui = self.ui();
        ui.set_fav_rename_sel_end(name.len() as i32);
        ui.set_fav_rename_text(name.into());
        self.render_favs();
    }

    fn end_fav_rename(&self, text: String, ok: bool) {
        let Some(at) = self.side.renaming.borrow_mut().take() else { return };
        self.ui().set_fav_rename_index(-1);
        let text = text.trim().to_string();
        if !ok || text.is_empty() {
            self.render_favs();
            return;
        }
        self.edit_favs(true, |favs| match node_at_mut(favs, &at) {
            Some(n) if n.name != text => {
                n.name = text;
                true
            }
            _ => false,
        });
    }

    /// お気に入りの右クリックメニュー。row が None なら行の無い所
    fn fav_context(&self, row: Option<usize>, x: f32, y: f32) {
        let target = row.and_then(|r| self.fav_at(r));
        #[derive(Clone, Copy)]
        enum Act {
            NewPane,
            AddCurrent,
            NewGroup,
            Rename,
            Color,
            Delete,
        }
        let mut acts: Vec<(Act, &str)> = Vec::new();
        match &target {
            Some((_, n)) if n.path.as_deref().is_some_and(is_file) => {
                acts.push((Act::AddCurrent, "現在のフォルダーを追加"));
                acts.push((Act::NewGroup, "グループを作成"));
            }
            Some((_, n)) if n.path.is_some() => {
                acts.push((Act::NewPane, "新しいペインで開く"));
                acts.push((Act::AddCurrent, "現在のフォルダーを追加"));
                acts.push((Act::NewGroup, "グループを作成"));
            }
            Some(_) => {
                acts.push((Act::AddCurrent, "現在のフォルダーをこのグループに追加"));
                acts.push((Act::NewGroup, "グループを作成"));
            }
            None => {
                acts.push((Act::AddCurrent, "現在のフォルダーを追加"));
                acts.push((Act::NewGroup, "グループを作成"));
            }
        }
        if target.is_some() {
            acts.push((Act::Rename, "名前の変更"));
            acts.push((Act::Color, "色を付ける"));
            acts.push((Act::Delete, "削除"));
        }
        // 区切り線: 開く／追加・作成／その行の操作
        let mut items: Vec<(String, bool)> = Vec::new();
        let mut map: Vec<Option<Act>> = Vec::new();
        for (k, (act, label)) in acts.iter().enumerate() {
            let sep = k > 0 && matches!((acts[k - 1].0, act), (Act::NewPane, _) | (Act::NewGroup, Act::Rename));
            if sep {
                items.push(("-".into(), false));
                map.push(None);
            }
            items.push((label.to_string(), false));
            map.push(Some(*act));
        }
        self.menu_then(x, y, &items, &[], move |a, k| {
            let Some(act) = map.get(k).copied().flatten() else { return };
            match act {
                Act::NewPane => {
                    let Some((_, n)) = &target else { return };
                    if a.order.borrow().len() >= SLOTS {
                        a.set_status("ペインは 4 つまでです".into(), false);
                        return;
                    }
                    a.add_pane();
                    if let Some(p) = &n.path {
                        a.navigate(a.cur(), fav_target(p), true);
                    }
                }
                Act::AddCurrent => {
                    let cur = a.current_folder_for_fav();
                    match &target {
                        Some((at, n)) if n.path.is_none() => a.add_favorites_into(vec![cur], at, None),
                        Some((at, _)) => {
                            let (last, parent) = at.split_last().unwrap();
                            a.add_favorites_into(vec![cur], parent, Some(last + 1));
                        }
                        None => a.add_favorites_into(vec![cur], &[], None),
                    }
                }
                Act::NewGroup => {
                    // 押した行の後ろ（行の無い所なら末尾）に作って、名前の変更を始める
                    let mut new_at = Vec::new();
                    let ok = a.edit_favs(true, |favs| {
                        let g = FavoriteNode { name: "新しいグループ".into(), ..Default::default() };
                        match &target {
                            Some((at, _)) => {
                                let Some(list) = siblings_mut(favs, at) else { return false };
                                let i = (at.last().unwrap() + 1).min(list.len());
                                list.insert(i, g);
                                new_at = at[..at.len() - 1].to_vec();
                                new_at.push(i);
                            }
                            None => {
                                favs.push(g);
                                new_at = vec![favs.len() - 1];
                            }
                        }
                        true
                    });
                    if ok {
                        a.start_fav_rename(new_at);
                    }
                }
                Act::Rename => {
                    if let Some((at, _)) = target {
                        a.start_fav_rename(at);
                    }
                }
                Act::Color => {
                    let Some((at, n)) = target else { return };
                    let group = n.path.is_none();
                    let labels = a.settings.borrow().tag_labels();
                    let mut items: Vec<(String, bool)> = PALETTE
                        .iter()
                        .zip(labels)
                        .map(|((name, c, _), label)| {
                            let label = if group { name.to_string() } else { format!("{name}（{label}）") };
                            (label, n.color.as_deref().is_some_and(|x| x.eq_ignore_ascii_case(c)))
                        })
                        .collect();
                    items.push(("-".into(), false));
                    items.push((if group { "既定の色に戻す" } else { "色を外す" }.into(), false));
                    let last = items.len() - 1;
                    a.menu_then(x, y, &items, &[], move |a, k| {
                        let color = PALETTE.get(k).map(|(_, c, _)| c.to_string());
                        if k < PALETTE.len() || k == last {
                            a.edit_favs(true, |favs| match node_at_mut(favs, &at) {
                                Some(n) if n.color != color => {
                                    n.color = color;
                                    true
                                }
                                _ => false,
                            });
                        }
                    });
                }
                Act::Delete => {
                    let Some((at, n)) = target else { return };
                    if n.path.is_none() && !n.children.is_empty() {
                        let msg = format!("グループ「{}」と、その中の {} 件を削除しますか？", n.name, count_nodes(&n.children));
                        if !a.confirm(&msg) {
                            return;
                        }
                    }
                    a.edit_favs(true, |favs| take_node(favs, &at).is_some());
                }
            }
        });
    }

    /// はい／いいえを尋ねる
    pub(super) fn confirm(&self, msg: &str) -> bool {
        use windows::core::HSTRING;
        use windows::Win32::Foundation::HWND;
        use windows::Win32::UI::WindowsAndMessaging::{MessageBoxW, IDYES, MB_ICONWARNING, MB_YESNO};
        panel::set_suppress(true);
        let r = unsafe {
            MessageBoxW(Some(HWND(self.hwnd.get() as *mut _)), &HSTRING::from(msg), &HSTRING::from("ExploLauncher"), MB_YESNO | MB_ICONWARNING)
        };
        panel::set_suppress(false);
        r == IDYES
    }

    // ------------------------------------------------------------ フォルダーツリー

    fn is_tree_expanded(&self, id: &str) -> bool {
        self.settings.borrow().expanded_tree_items.iter().any(|x| x.eq_ignore_ascii_case(id))
    }

    /// 子のフォルダー（表示名, パス）。fresh なら読み直す
    fn tree_children_of(&self, id: &str, fresh: bool) -> Vec<(String, String)> {
        let key = id.to_lowercase();
        if !fresh {
            if let Some(c) = self.side.tree_children.borrow().get(&key) {
                return c.clone();
            }
        }
        let list: Vec<(String, String)> = if id == HOME_PARSING_NAME {
            use settings::KnownFolder::*;
            [Desktop, Downloads, Documents, Pictures, Music, Videos]
                .into_iter()
                .filter_map(settings::known_folder)
                .map(|p| (folder_title(&p), p))
                .collect()
        } else {
            let dir = if id == PC_PARSING_NAME { "" } else { id };
            match fsops::list_dir(dir) {
                Ok((mut entries, _)) => {
                    entries.retain(|e| e.dir);
                    fsops::sort(&mut entries, SortKey::Name, false);
                    entries.into_iter().map(|e| (e.display.clone(), join(dir, &e.name))).collect()
                }
                Err(_) => Vec::new(),
            }
        };
        self.side.tree_children.borrow_mut().insert(key, list.clone());
        list
    }

    pub(super) fn render_tree(&self) {
        let ui = self.ui();
        if !ui.get_tree_open() {
            self.side.tree_rows.borrow_mut().clear();
            self.side.tree_model.set_vec(Vec::new());
            return;
        }
        let current = self.p(self.cur()).path.borrow().clone();
        let mut nodes = Vec::new();
        let roots = [
            (HOME_PARSING_NAME.to_string(), self.side.home_label.clone()),
            (PC_PARSING_NAME.to_string(), folder_title("")),
        ];
        fn walk(a: &App, id: String, label: String, depth: usize, out: &mut Vec<TreeNode>) {
            let open = a.is_tree_expanded(&id);
            out.push(TreeNode { id: id.clone(), label, depth });
            if open {
                for (l, p) in a.tree_children_of(&id, false) {
                    walk(a, p, l, depth + 1, out);
                }
            }
        }
        for (id, label) in roots {
            walk(self, id, label, 0, &mut nodes);
        }
        let drop_row = self.side.tree_drop.get();
        let rows: Vec<TreeRow> = nodes
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let expanded = self.is_tree_expanded(&n.id);
                // 開いて中が空と分かったものは開閉の印を出さない（押せば閉じて、次に開くときに読み直す）
                let known_empty = self.side.tree_children.borrow().get(&n.id.to_lowercase()).is_some_and(|c| c.is_empty());
                TreeRow {
                    indent: n.depth as i32,
                    label: n.label.as_str().into(),
                    icon: self.icons.get(icon_key(&n.id, true), &n.id, Waiter::Tree),
                    expandable: !(expanded && known_empty),
                    expanded,
                    selected: if n.id == PC_PARSING_NAME { current.is_empty() } else { same_path(&n.id, &current) },
                    drop: drop_row == Some(i),
                }
            })
            .collect();
        *self.side.tree_rows.borrow_mut() = nodes;
        self.side.tree_model.set_vec(rows);
    }

    fn tree_toggle(&self, row: usize) {
        let Some(n) = self.side.tree_rows.borrow().get(row).cloned() else { return };
        let open = !self.is_tree_expanded(&n.id);
        if open {
            // 開くたびに読み直す（外でフォルダーが増減していることがある）
            self.tree_children_of(&n.id, true);
        } else {
            // 閉じたら覚えた子を捨てる（空だったフォルダーも、次に開くときに読み直す）
            self.side.tree_children.borrow_mut().remove(&n.id.to_lowercase());
        }
        if self.refresh_settings() {
            let mut s = self.settings.borrow_mut();
            s.expanded_tree_items.retain(|x| !x.eq_ignore_ascii_case(&n.id));
            if open {
                s.expanded_tree_items.push(n.id.clone());
            }
            drop(s);
            self.save_settings();
        }
        self.render_tree();
    }

    fn tree_click(&self, row: usize) {
        let Some(n) = self.side.tree_rows.borrow().get(row).cloned() else { return };
        if n.id == HOME_PARSING_NAME {
            self.tree_toggle(row);
            return;
        }
        let target = if n.id == PC_PARSING_NAME { String::new() } else { n.id };
        self.navigate(self.cur(), target, true);
        self.ui().invoke_focus_list();
    }

    fn tree_context(&self, row: usize) {
        let Some(n) = self.side.tree_rows.borrow().get(row).cloned() else { return };
        if n.id == HOME_PARSING_NAME {
            return;
        }
        panel::set_suppress(true);
        let r = shell::show_context_menu(self.hwnd.get(), &[n.id]);
        panel::set_suppress(false);
        if let Err(e) = r {
            super::show_error(e);
        }
    }

    fn tree_shown(&self, open: bool) {
        if self.refresh_settings() {
            let mut s = self.settings.borrow_mut();
            // 初めてツリーを開いたときは「ホーム」を開いておく
            if open && !s.extra.contains_key(SHOW_TREE_KEY) && s.expanded_tree_items.is_empty() {
                s.expanded_tree_items.push(HOME_PARSING_NAME.to_string());
            }
            s.extra.insert(SHOW_TREE_KEY.into(), serde_json::Value::Bool(open));
            drop(s);
            self.save_settings();
        }
        self.render_tree();
    }

    // ------------------------------------------------------------ エクスプローラーの取り込み

    /// 開いているエクスプローラーを取り直す（パネルを開いたときにも呼び、取り込みのボタンの有効・無効を決める）
    pub(super) fn list_explorers(&self) {
        let list = shell::explorer_windows();
        *self.side.explorers.borrow_mut() = list;
        self.render_explorers();
    }

    pub(super) fn render_explorers(&self) {
        let items: Vec<ExplorerItem> = self
            .side
            .explorers
            .borrow()
            .iter()
            .map(|w| ExplorerItem {
                label: w.name.as_str().into(),
                path: w.path.as_str().into(),
                icon: self.icons.get(icon_key(&w.path, true), &w.path, Waiter::Explorer),
                enabled: importable(&w.path),
            })
            .collect();
        self.ui().set_can_import(items.iter().any(|w| w.enabled));
        self.side.explorers_model.set_vec(items);
    }

    /// 取り込む: 選択中のペイン（new_pane なら新しいペイン）で開いて、元のエクスプローラーを閉じる
    fn import_explorer(&self, i: usize, new_pane: bool) {
        let Some((hwnd, path, shared)) = self.side.explorers.borrow().get(i).map(|w| (w.hwnd, w.path.clone(), w.shared)) else { return };
        if !importable(&path) {
            return;
        }
        let target = fav_target(&path);
        if new_pane {
            if self.order.borrow().len() >= SLOTS {
                return;
            }
            self.add_pane();
        }
        if self.navigate(self.cur(), target, true) {
            if shared {
                self.set_status("元のエクスプローラーはほかのタブも開いているため、閉じませんでした".into(), false);
            } else {
                shell::close_window(hwnd);
            }
            self.ui().invoke_focus_list();
        }
    }
}

/// 取り込めるか（実在のフォルダーか PC）。ホーム・ギャラリー等の仮想フォルダーは一覧に出せない
fn importable(path: &str) -> bool {
    path.eq_ignore_ascii_case(PC_PARSING_NAME) || (!path.starts_with("::") && std::path::Path::new(path).is_dir())
}

fn count_nodes(nodes: &[FavoriteNode]) -> usize {
    nodes.iter().map(|n| 1 + count_nodes(&n.children)).sum()
}

/// サイドバーの操作を画面に結び付ける
pub(super) fn bind(ui: &Panel) {
    let api = ui.global::<SideApi>();
    api.on_fav_click(|i| later(move |a| a.fav_click(i as usize)));
    api.on_fav_double_click(|i| later(move |a| a.fav_double_click(i as usize)));
    api.on_fav_middle_click(|i| later(move |a| a.fav_middle_click(i as usize)));
    // メニューはクリックの処理を抜けてから出す
    api.on_fav_context(|i, x, y| later(move |a| a.fav_context((i >= 0).then_some(i as usize), x, y)));
    api.on_fav_move(|from, target, mode| later(move |a| a.fav_move(from as usize, target, mode)));
    api.on_fav_drag_over(|x, y| with(|a| a.fav_drag_over(x, y)));
    api.on_fav_drop_out(|i, x, y| {
        with(|a| a.fav_drag_end());
        later(move |a| a.fav_drop_out(i as usize, x, y))
    });
    api.on_fav_drag_end(|| with(|a| a.fav_drag_end()));
    api.on_fav_rename_done(|t, ok| {
        let t = t.to_string();
        later(move |a| a.end_fav_rename(t, ok))
    });
    api.on_fav_add_current(|| {
        with(|a| {
            let cur = a.current_folder_for_fav();
            a.add_favorites_into(vec![cur], &[], None);
        })
    });
    api.on_tree_click(|i| with(|a| a.tree_click(i as usize)));
    api.on_tree_toggle(|i| with(|a| a.tree_toggle(i as usize)));
    api.on_tree_context(|i| later(move |a| a.tree_context(i as usize)));
    api.on_tree_shown(|open| with(|a| a.tree_shown(open)));
    ui.on_explorers_requested(|| with(|a| a.list_explorers()));
    ui.on_import_explorer(|i, new_pane| later(move |a| a.import_explorer(i as usize, new_pane)));
    ui.on_sidebar_resized(|w| {
        with(|a| {
            if a.refresh_settings() {
                a.settings.borrow_mut().favorites_width = w.round() as i32;
                a.save_settings();
            }
        })
    });
}

/// 起動時のサイドバーの状態（幅、ツリーの見出しの開閉）
pub(super) fn init(a: &App) {
    let ui = a.ui();
    let (w, tree_open) = {
        let s = a.settings.borrow();
        (s.favorites_width, s.extra.get(SHOW_TREE_KEY).and_then(|v| v.as_bool()).unwrap_or(false))
    };
    ui.set_sidebar_width((w.max(140)) as f32);
    ui.set_tree_open(tree_open);
    a.render_favs();
    a.render_tree();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tree() -> Vec<FavoriteNode> {
        let g = |name: &str, children: Vec<FavoriteNode>| FavoriteNode { name: name.into(), children, ..Default::default() };
        let f = |name: &str| FavoriteNode::folder(name, &format!("C:\\{name}"));
        vec![f("a"), g("G", vec![f("b"), f("c")]), f("d")]
    }

    fn names(nodes: &[FavoriteNode]) -> String {
        nodes
            .iter()
            .map(|n| if n.children.is_empty() { n.name.clone() } else { format!("{}[{}]", n.name, names(&n.children)) })
            .collect::<Vec<_>>()
            .join(",")
    }

    #[test]
    fn move_before_after_into() {
        let mut t = tree();
        assert!(move_node(&mut t, &[0], Some(&[2]), 1));
        assert_eq!(names(&t), "G[b,c],d,a");
        let mut t = tree();
        assert!(move_node(&mut t, &[2], Some(&[1]), 2));
        assert_eq!(names(&t), "a,G[b,c,d]");
        let mut t = tree();
        // 開いているグループの「後」は中の先頭
        assert!(move_node(&mut t, &[0], Some(&[1]), 1));
        assert_eq!(names(&t), "G[a,b,c],d");
        let mut t = tree();
        // グループから外へ
        assert!(move_node(&mut t, &[1, 1], Some(&[0]), 0));
        assert_eq!(names(&t), "c,a,G[b],d");
        let mut t = tree();
        assert!(move_node(&mut t, &[1, 0], None, 1));
        assert_eq!(names(&t), "a,G[c],d,b");
    }

    #[test]
    fn move_into_self_is_rejected() {
        let mut t = tree();
        assert!(!move_node(&mut t, &[1], Some(&[1, 0]), 0));
        assert!(!move_node(&mut t, &[1], Some(&[1]), 2));
        assert_eq!(names(&t), "a,G[b,c],d");
    }

    #[test]
    fn colors() {
        assert_eq!(parse_color("#E53935"), Some(Color::from_rgb_u8(0xE5, 0x39, 0x35)));
        assert_eq!(parse_color("nope"), None);
        let mut s = AppSettings::default();
        assert_eq!(s.tag_label("#e53935"), "重要");
        assert_eq!(s.tag_label("#123456"), "");
        s.set_tag_labels(&["至急".into(), "".into()]);
        assert_eq!(s.tag_label("#E53935"), "至急");
        assert_eq!(s.tag_label("#FB8C00"), "作業中");
    }
}
