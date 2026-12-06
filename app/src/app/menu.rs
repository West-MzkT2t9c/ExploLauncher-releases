//! アプリが自分で作るメニュー（「…」、パンくずの ›・«、プログラムから開く、ペインの見出し・お気に入りの右クリック）。
//! OS のメニューではなく、パネルの中に Slint で描く（ui/menu.slint。テーマの色・フォントに合わせるため）。
//! シェルのメニュー（一覧の右クリック、新規作成、送る）は OS のまま。
//!
//! OS のメニュー（TrackPopupMenuEx）と違って、出している間も処理は止まらない。選んだあとの処理は
//! 出すときに渡し、選ばれたら（メニューを閉じてから）呼ぶ。

use super::{later, with, App, Waiter};
use crate::{MenuApi, MenuRow};
use slint::{ComponentHandle, Image, Model, ModelRc, VecModel};
use std::cell::{Cell, RefCell};
use std::rc::Rc;

/// アイコンを付ける行の数の上限（フォルダーが非常に多い階層で、アイコンの読み込みが溢れないように）
const ICON_LIMIT: usize = 300;
const ROW_H: f32 = 30.0;
const SEP_H: f32 = 9.0;

/// メニューの 1 項目
#[derive(Clone, Default)]
pub(super) struct Entry {
    /// "-" なら区切り線
    pub label: String,
    /// 太字（既定・今の設定）
    pub bold: bool,
    /// アイコンを取るパス（空ならアイコンなし）
    pub icon: String,
    /// アイコンの代わりに出す記号（Segoe Fluent Icons）
    pub glyph: String,
    pub disabled: bool,
    /// サブメニューの中身
    pub sub: Vec<Entry>,
    /// 「›」を出す（押すと、呼び出し側で別のメニューを出す）
    pub arrow: bool,
}

impl Entry {
    pub fn new(label: impl Into<String>) -> Self {
        Self { label: label.into(), ..Default::default() }
    }
}

/// 選んだもの
pub(super) enum Pick {
    /// 行の番号と、その行の右上の位置（パネルの中の論理座標。続けて別のメニューを出すとき用）
    Item(usize, f32, f32),
    /// サブメニューを持つ行の番号と、その中の番号
    Sub(usize, usize),
}

type Then = Box<dyn FnOnce(&App, Pick)>;

#[derive(Default)]
struct State {
    entries: Vec<Entry>,
    then: Option<Then>,
    /// 出した回数（前に出したメニューのアイコンの読み込みが、後のメニューに混ざらないように）
    generation: u64,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
    static ROWS: Rc<VecModel<MenuRow>> = Rc::new(VecModel::default());
    static SUB_ROWS: Rc<VecModel<MenuRow>> = Rc::new(VecModel::default());
    static SUB_OF: Cell<i32> = const { Cell::new(-1) };
}

fn is_sep(e: &Entry) -> bool {
    e.label == "-"
}

impl App {
    /// メニューを出す。(x, y) はパネルの中の論理座標。選ばれたら then を呼ぶ（閉じただけなら呼ばない）
    pub(super) fn popup(&self, x: f32, y: f32, mut entries: Vec<Entry>, then: impl FnOnce(&App, Pick) + 'static) {
        if entries.is_empty() {
            entries.push(Entry { label: "（項目はありません）".into(), disabled: true, ..Default::default() });
        }
        let generation = STATE.with(|s| {
            let mut s = s.borrow_mut();
            s.generation += 1;
            s.entries = entries.clone();
            s.then = Some(Box::new(then));
            s.generation
        });
        let (rows, height) = self.menu_rows(&entries, generation);
        let ui = self.ui();
        let api = ui.global::<MenuApi>();
        ROWS.with(|m| m.set_vec(rows));
        SUB_ROWS.with(|m| m.set_vec(Vec::new()));
        SUB_OF.with(|s| s.set(-1));
        api.set_icons(entries.iter().any(|e| !e.icon.is_empty() || !e.glyph.is_empty()));
        api.set_content_h(height);
        api.set_sub_of(-1);
        api.set_sub_h(0.0);
        api.set_cur(-1);
        api.set_sub_cur(-1);
        api.set_in_sub(false);
        api.set_ax(x);
        api.set_ay(y);
        // 出したまま中身を入れ替えるとき（続けて別のメニューを出す）は、出した回数の変化でフォーカス等を戻す
        api.set_serial(generation as i32);
        api.set_shown(true);
    }

    /// 文字だけのメニュー（太字の指定付き）。icons[i] は items[i] のアイコンを取るパス。選ばれたら番号で then を呼ぶ
    pub(super) fn menu_then(&self, x: f32, y: f32, items: &[(String, bool)], icons: &[String], then: impl FnOnce(&App, usize) + 'static) {
        let entries = items
            .iter()
            .enumerate()
            .map(|(i, (label, bold))| Entry {
                label: label.clone(),
                bold: *bold,
                icon: icons.get(i).cloned().unwrap_or_default(),
                ..Default::default()
            })
            .collect();
        self.popup(x, y, entries, move |a, pick| {
            if let Pick::Item(k, _, _) = pick {
                then(a, k);
            }
        });
    }

    /// 出しているメニューを閉じる（パネルを閉じたとき等）
    pub(super) fn close_menu(&self) {
        STATE.with(|s| s.borrow_mut().then = None);
        self.ui().global::<MenuApi>().set_shown(false);
    }

    /// 行の表示内容と、全体の高さ
    fn menu_rows(&self, entries: &[Entry], generation: u64) -> (Vec<MenuRow>, f32) {
        let mut y = 0.0;
        let rows = entries
            .iter()
            .enumerate()
            .map(|(i, e)| {
                let sep = is_sep(e);
                let row = MenuRow {
                    label: e.label.as_str().into(),
                    bold: e.bold,
                    icon: if i < ICON_LIMIT { self.menu_icon(&e.icon, generation) } else { Image::default() },
                    glyph: e.glyph.as_str().into(),
                    sep,
                    sub: !e.sub.is_empty(),
                    arrow: e.arrow,
                    disabled: e.disabled,
                    y,
                };
                y += if sep { SEP_H } else { ROW_H };
                row
            })
            .collect();
        (rows, y)
    }

    fn menu_icon(&self, path: &str, generation: u64) -> Image {
        if path.is_empty() {
            return Image::default();
        }
        self.icons.get(format!("menu|{}", path.to_lowercase()), path, Waiter::Menu(generation))
    }

    /// アイコンが読めたとき。出しているメニューのものなら、行のアイコンを入れ直す
    pub(super) fn menu_icons_loaded(&self, generation: u64) {
        let entries = STATE.with(|s| {
            let s = s.borrow();
            (s.generation == generation).then(|| s.entries.clone())
        });
        let Some(entries) = entries else { return };
        let fill = |model: &VecModel<MenuRow>, list: &[Entry]| {
            for (i, e) in list.iter().enumerate().take(ICON_LIMIT) {
                if e.icon.is_empty() {
                    continue;
                }
                if let (Some(mut row), Some(img)) = (model.row_data(i), self.icons.images.borrow().get(&format!("menu|{}", e.icon.to_lowercase())).cloned()) {
                    row.icon = img;
                    model.set_row_data(i, row);
                }
            }
        };
        ROWS.with(|m| fill(m, &entries));
        let sub = SUB_OF.with(|s| s.get());
        if let Some(e) = usize::try_from(sub).ok().and_then(|i| entries.get(i)) {
            SUB_ROWS.with(|m| fill(m, &e.sub));
        }
    }

    fn open_sub(&self, i: i32) {
        let (sub, generation) = STATE.with(|s| {
            let s = s.borrow();
            (usize::try_from(i).ok().and_then(|i| s.entries.get(i)).map(|e| e.sub.clone()).unwrap_or_default(), s.generation)
        });
        let ui = self.ui();
        let api = ui.global::<MenuApi>();
        if sub.is_empty() {
            SUB_ROWS.with(|m| m.set_vec(Vec::new()));
            SUB_OF.with(|s| s.set(-1));
            api.set_sub_of(-1);
            return;
        }
        let (rows, height) = self.menu_rows(&sub, generation);
        SUB_ROWS.with(|m| m.set_vec(rows));
        SUB_OF.with(|s| s.set(i));
        api.set_sub_icons(sub.iter().any(|e| !e.icon.is_empty() || !e.glyph.is_empty()));
        api.set_sub_h(height);
        api.set_sub_cur(-1);
        api.set_sub_of(i);
    }

    fn menu_picked(&self, row: i32, sub: i32, x: f32, y: f32) {
        let then = STATE.with(|s| s.borrow_mut().then.take());
        let ui = self.ui();
        ui.global::<MenuApi>().set_shown(false);
        ui.invoke_focus_list();
        let (Some(then), Ok(row)) = (then, usize::try_from(row)) else { return };
        let pick = match usize::try_from(sub) {
            Ok(j) => Pick::Sub(row, j),
            Err(_) => Pick::Item(row, x, y),
        };
        // メニューの行の処理が終わってから実行する（続けて OS のメニューや確認の画面を出すことがあるため）
        later(move |a| then(a, pick));
    }
}

/// from から delta の向きに、選べる次の行。無ければ from
fn step(sub: bool, from: i32, delta: i32) -> i32 {
    STATE.with(|s| {
        let s = s.borrow();
        let list: &[Entry] = if sub {
            match usize::try_from(SUB_OF.with(|x| x.get())).ok().and_then(|i| s.entries.get(i)) {
                Some(e) => &e.sub,
                None => return from,
            }
        } else {
            &s.entries
        };
        let n = list.len() as i32;
        if n == 0 {
            return from;
        }
        let mut i = from;
        for _ in 0..n {
            i += delta;
            // 端まで行ったら反対の端へ回る（OS のメニューと同じ）
            if i < 0 {
                i = n - 1;
            } else if i >= n {
                i = 0;
            }
            let e = &list[i as usize];
            if !is_sep(e) && !e.disabled {
                return i;
            }
        }
        from
    })
}

pub(super) fn bind(ui: &crate::Panel) {
    let api = ui.global::<MenuApi>();
    ROWS.with(|m| api.set_rows(ModelRc::from(m.clone())));
    SUB_ROWS.with(|m| api.set_sub_rows(ModelRc::from(m.clone())));
    api.on_pick(|row, sub, x, y| with(|a| a.menu_picked(row, sub, x, y)));
    api.on_open_sub(|i| with(|a| a.open_sub(i)));
    api.on_dismiss(|| {
        with(|a| {
            a.close_menu();
            a.ui().invoke_focus_list();
        })
    });
    api.on_step(step);
}
