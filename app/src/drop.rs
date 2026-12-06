//! OS からのドロップを受け付ける（Tauri 版の drop.rs を Slint 向けにしたもの）。
//! winit が登録するドロップ受け付けを外して、自前の IDropTarget を登録する。
//! Slint は WebView のような別プロセスの子ウィンドウを持たないので、登録先はパネルのウィンドウ 1 つで済む。
//! - お気に入り欄へのドロップ: 登録する（グループの行の上ならその中）
//! - フォルダーツリーの行へのドロップ: そのフォルダーへコピー／移動（結果はアクティブなペインに出す）
//! - 一覧へのドロップ: カーソルの下のペインの表示中フォルダへコピー／移動／ショートカット作成（IFileOperation）。右ドラッグではメニューを出す

use crate::fileop;
use crate::shell::{self, Transfer};
use crate::{app, panel};
use std::cell::{Cell, RefCell};
use windows::core::HSTRING;
use windows::Win32::Foundation::{HWND, POINT, POINTL};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::System::Com::{
    CoCreateInstance, IDataObject, CLSCTX_INPROC_SERVER, DVASPECT_CONTENT,
    FORMATETC, TYMED_HGLOBAL,
};
use windows::Win32::System::Ole::{
    IDropTarget, IDropTarget_Impl, RegisterDragDrop, RevokeDragDrop, DROPEFFECT,
    DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE, DROPEFFECT_NONE,
};
use windows::Win32::System::SystemServices::MODIFIERKEYS_FLAGS;
use windows::Win32::System::Com::{STGMEDIUM, STGMEDIUM_0};
use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows::Win32::UI::Shell::{
    CLSID_DragDropHelper, IDropTargetHelper, CFSTR_DROPDESCRIPTION, DROPDESCRIPTION, DROPIMAGE_COPY,
    DROPIMAGE_INVALID, DROPIMAGE_LINK, DROPIMAGE_MOVE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, DestroyMenu, SetForegroundWindow, SetMenuDefaultItem, TrackPopupMenuEx,
    MF_SEPARATOR, MF_STRING, TPM_RETURNCMD, TPM_RIGHTBUTTON,
};
use windows_core::{implement, Ref};

const MK_RBUTTON: u32 = 0x2;
const MK_SHIFT: u32 = 0x4;
const MK_CONTROL: u32 = 0x8;
const MK_ALT: u32 = 0x20;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Zone {
    None,
    Favs,
    List,
    Tree,
}

#[implement(IDropTarget)]
struct PanelDropTarget {
    top: HWND,
    helper: Option<IDropTargetHelper>,
    paths: RefCell<Vec<String>>,
    zone: Cell<Zone>,
    right: Cell<bool>,
    /// 一覧へのドロップ先のフォルダー（フォルダーの行の上ならそのフォルダー、ほかは表示中のフォルダー）
    dest: RefCell<String>,
    row: Cell<Option<usize>>,
    /// ドロップ先のペイン（枠の番号）
    slot: Cell<usize>,
    /// ドラッグ中のデータ（「◯◯ へ移動」の文言を書き込む先）と、最後に書いた文言
    data: RefCell<Option<IDataObject>>,
    last_desc: RefCell<Option<(i32, String)>>,
}

fn volume_of(p: &str) -> String {
    let lower = p.to_lowercase();
    if let Some(rest) = lower.strip_prefix(r"\\") {
        let parts: Vec<&str> = rest.splitn(3, '\\').collect();
        return parts.iter().take(2).copied().collect::<Vec<_>>().join("\\");
    }
    lower.chars().take(2).collect()
}

fn parent_of(p: &str) -> String {
    std::path::Path::new(p)
        .parent()
        .map(|d| d.to_string_lossy().trim_end_matches('\\').to_lowercase())
        .unwrap_or_default()
}

/// エクスプローラーと同じ規則で既定の操作を決める
fn default_transfer(keys: u32, paths: &[String], dest: &str) -> Transfer {
    let ctrl = keys & MK_CONTROL != 0;
    let shift = keys & MK_SHIFT != 0;
    if keys & MK_ALT != 0 || (ctrl && shift) {
        Transfer::Link
    } else if ctrl {
        Transfer::Copy
    } else if shift {
        Transfer::Move
    } else if paths.first().is_some_and(|p| volume_of(p) == volume_of(dest)) {
        Transfer::Move
    } else {
        Transfer::Copy
    }
}

fn effect_of(t: Transfer) -> DROPEFFECT {
    match t {
        Transfer::Copy => DROPEFFECT_COPY,
        Transfer::Move => DROPEFFECT_MOVE,
        Transfer::Link => DROPEFFECT_LINK,
    }
}

fn allowed_transfer(want: Transfer, allowed: DROPEFFECT) -> Option<Transfer> {
    [want, Transfer::Copy, Transfer::Move, Transfer::Link]
        .into_iter()
        .find(|t| allowed.0 & effect_of(*t).0 != 0)
}

impl PanelDropTarget {
    fn zone_at(&self, pt: &POINTL) -> Zone {
        if self.paths.borrow().is_empty() {
            return Zone::None;
        }
        let Some(z) = app::zones() else { return Zone::None };
        let mut p = POINT { x: pt.x, y: pt.y };
        unsafe {
            let _ = ScreenToClient(self.top, &mut p);
        }
        let (x, y) = (p.x as f32 / z.scale, p.y as f32 / z.scale);
        if z.favs.contains(x, y) {
            match app::side_target(x, y) {
                Some(app::SideTarget::Fav(row)) => {
                    self.row.set(row);
                    Zone::Favs
                }
                Some(app::SideTarget::Tree(row, dest)) => {
                    *self.dest.borrow_mut() = dest;
                    self.row.set(Some(row));
                    self.slot.set(app::active_slot());
                    Zone::Tree
                }
                None => {
                    self.row.set(None);
                    Zone::None
                }
            }
        } else if let Some((slot, dest, row)) = app::drop_target(x, y) {
            *self.dest.borrow_mut() = dest;
            self.row.set(row);
            self.slot.set(slot);
            Zone::List
        } else {
            Zone::None
        }
    }

    fn track(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) {
        let allowed = unsafe { *effect };
        if keys.0 & MK_RBUTTON != 0 {
            self.right.set(true);
        }
        let (prev_row, prev_slot) = (self.row.get(), self.slot.get());
        let zone = self.zone_at(pt);
        if zone != self.zone.get() || self.row.get() != prev_row || self.slot.get() != prev_slot {
            self.zone.set(zone);
            app::set_drop_zone(zone, self.slot.get(), self.row.get());
        }
        let result = match zone {
            Zone::None => DROPEFFECT_NONE,
            // お気に入りへの登録は元を動かさないので、リンクかコピーだけを返す（移動を返すと、移動だけを許す
            // ドラッグ元が元のファイルを消すおそれがある。#39）
            Zone::Favs => [Transfer::Link, Transfer::Copy]
                .into_iter()
                .find(|t| allowed.0 & effect_of(*t).0 != 0)
                .map(effect_of)
                .unwrap_or(DROPEFFECT_NONE),
            Zone::List | Zone::Tree => {
                let paths = self.paths.borrow();
                let dir = self.dest.borrow().clone();
                let want = default_transfer(keys.0, &paths, &dir);
                let dir_l = dir.trim_end_matches('\\').to_lowercase();
                // フォルダーをそれ自身やその中へは入れられない
                let into_self = paths.iter().any(|p| {
                    let p = p.trim_end_matches('\\').to_lowercase();
                    dir_l == p || dir_l.starts_with(&format!("{p}\\"))
                });
                if into_self || want == Transfer::Move && paths.iter().all(|p| parent_of(p) == dir_l) {
                    DROPEFFECT_NONE
                } else {
                    allowed_transfer(want, allowed).map(effect_of).unwrap_or(DROPEFFECT_NONE)
                }
            }
        };
        unsafe { *effect = result };
        self.describe(zone, result);
    }

    /// ドラッグ画像の横に出る「◯◯ へ移動」などの文言を、ドラッグ中のデータに書き込む
    fn describe(&self, zone: Zone, effect: DROPEFFECT) {
        let (kind, msg, insert) = match (zone, effect) {
            (Zone::None, _) | (_, DROPEFFECT_NONE) => (DROPIMAGE_INVALID, String::new(), String::new()),
            (Zone::Favs, _) => (DROPIMAGE_LINK, "お気に入りに追加".to_string(), String::new()),
            (Zone::List | Zone::Tree, e) => {
                let dir = self.dest.borrow().clone();
                let name = dir.trim_end_matches('\\').rsplit('\\').next().unwrap_or(&dir).to_string();
                let (kind, msg) = if e == DROPEFFECT_MOVE {
                    (DROPIMAGE_MOVE, "%1 へ移動")
                } else if e == DROPEFFECT_LINK {
                    (DROPIMAGE_LINK, "%1 にショートカットを作成")
                } else {
                    (DROPIMAGE_COPY, "%1 へコピー")
                };
                (kind, msg.to_string(), name)
            }
        };
        let key = (kind.0, msg.clone() + "|" + &insert);
        if self.last_desc.borrow().as_ref() == Some(&key) {
            return;
        }
        *self.last_desc.borrow_mut() = Some(key);
        let Some(data) = self.data.borrow().clone() else { return };
        unsafe {
            // DROPDESCRIPTION は 1 バイト境界の構造体なので、フィールドへの参照は作らず配列ごと代入する
            let wide = |s: &str| {
                let mut a = [0u16; 260];
                for (i, c) in s.encode_utf16().take(259).enumerate() {
                    a[i] = c;
                }
                a
            };
            let d = DROPDESCRIPTION { r#type: kind, szMessage: wide(&msg), szInsert: wide(&insert) };
            let Ok(h) = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of::<DROPDESCRIPTION>()) else { return };
            let p = GlobalLock(h) as *mut DROPDESCRIPTION;
            if p.is_null() {
                return;
            }
            p.write(d);
            let _ = GlobalUnlock(h);
            let fmt = FORMATETC {
                cfFormat: RegisterClipboardFormatW(CFSTR_DROPDESCRIPTION) as u16,
                ptd: std::ptr::null_mut(),
                dwAspect: DVASPECT_CONTENT.0,
                lindex: -1,
                tymed: TYMED_HGLOBAL.0 as u32,
            };
            let medium = STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: h },
                pUnkForRelease: std::mem::ManuallyDrop::new(None),
            };
            // 成功すればデータ側がメモリを引き取る
            let _ = data.SetData(&fmt, &medium, true);
        }
    }

    fn reset(&self) {
        self.describe(Zone::None, DROPEFFECT_NONE);
        self.data.borrow_mut().take();
        *self.last_desc.borrow_mut() = None;
        self.paths.borrow_mut().clear();
        self.zone.set(Zone::None);
        self.row.set(None);
        self.right.set(false);
        app::set_drop_zone(Zone::None, 0, None);
    }

    fn ask_transfer(&self, default: Option<Transfer>, allowed: DROPEFFECT, pt: &POINTL) -> Option<Transfer> {
        unsafe {
            let menu = CreatePopupMenu().ok()?;
            let items = [
                (1usize, Transfer::Copy, "ここにコピー(&C)"),
                (2, Transfer::Move, "ここに移動(&M)"),
                (3, Transfer::Link, "ショートカットをここに作成(&S)"),
            ];
            for (id, t, label) in items {
                if allowed.0 & effect_of(t).0 != 0 {
                    let _ = AppendMenuW(menu, MF_STRING, id, &HSTRING::from(label));
                }
            }
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, None);
            let _ = AppendMenuW(menu, MF_STRING, 9, &HSTRING::from("キャンセル"));
            if let Some(d) = default {
                if let Some((id, ..)) = items.iter().find(|(_, t, _)| *t == d) {
                    let _ = SetMenuDefaultItem(menu, *id as u32, 0);
                }
            }
            let _ = SetForegroundWindow(self.top);
            let cmd = TrackPopupMenuEx(menu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, self.top, None);
            let _ = DestroyMenu(menu);
            items.iter().find(|(id, ..)| *id as i32 == cmd.0).map(|(_, t, _)| *t)
        }
    }
}

impl IDropTarget_Impl for PanelDropTarget_Impl {
    fn DragEnter(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows_core::Result<()> {
        let Some(data) = data.as_ref() else { return Ok(()) };
        *self.data.borrow_mut() = Some(data.clone());
        *self.last_desc.borrow_mut() = None;
        *self.paths.borrow_mut() = shell::file_paths(data);
        self.zone.set(Zone::None);
        self.right.set(false);
        self.track(keys, pt, effect);
        if let Some(h) = &self.helper {
            unsafe {
                let _ = h.DragEnter(self.top, data, &POINT { x: pt.x, y: pt.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragOver(&self, keys: MODIFIERKEYS_FLAGS, pt: &POINTL, effect: *mut DROPEFFECT) -> windows_core::Result<()> {
        self.track(keys, pt, effect);
        if let Some(h) = &self.helper {
            unsafe {
                let _ = h.DragOver(&POINT { x: pt.x, y: pt.y }, *effect);
            }
        }
        Ok(())
    }

    fn DragLeave(&self) -> windows_core::Result<()> {
        if let Some(h) = &self.helper {
            unsafe {
                let _ = h.DragLeave();
            }
        }
        self.reset();
        Ok(())
    }

    fn Drop(
        &self,
        data: Ref<IDataObject>,
        keys: MODIFIERKEYS_FLAGS,
        pt: &POINTL,
        effect: *mut DROPEFFECT,
    ) -> windows_core::Result<()> {
        let allowed = unsafe { *effect };
        self.track(keys, pt, effect);
        if let (Some(h), Some(d)) = (&self.helper, data.as_ref()) {
            unsafe {
                let _ = h.Drop(d, &POINT { x: pt.x, y: pt.y }, *effect);
            }
        }
        let paths = self.paths.borrow().clone();
        match self.zone.get() {
            Zone::Favs => {
                if unsafe { *effect } != DROPEFFECT_NONE {
                    app::add_favorites_at(paths, self.row.get());
                }
            }
            Zone::List | Zone::Tree => {
                let dir = self.dest.borrow().clone();
                let default = allowed_transfer(default_transfer(keys.0, &paths, &dir), allowed);
                let chosen = if self.right.get() {
                    panel::set_suppress(true);
                    let c = self.ask_transfer(default, allowed, pt);
                    panel::set_suppress(false);
                    c
                } else if unsafe { *effect } == DROPEFFECT_NONE {
                    None
                } else {
                    default
                };
                match chosen {
                    Some(op) => {
                        unsafe { *effect = effect_of(op) };
                        let op = match op {
                            Transfer::Copy => fileop::Op::Copy { paths, dest: dir },
                            Transfer::Move => fileop::Op::Move { paths, dest: dir },
                            Transfer::Link => fileop::Op::Link { paths, dest: dir },
                        };
                        app::run_op(op, self.slot.get());
                    }
                    None => unsafe { *effect = DROPEFFECT_NONE },
                }
            }
            Zone::None => unsafe { *effect = DROPEFFECT_NONE },
        }
        self.reset();
        Ok(())
    }
}

/// winit の受け付け処理を外して自前のものを登録する（メインスレッドで呼ぶ）
pub fn register(top_raw: isize) {
    let top = HWND(top_raw as *mut _);
    let helper: Option<IDropTargetHelper> =
        unsafe { CoCreateInstance(&CLSID_DragDropHelper, None, CLSCTX_INPROC_SERVER).ok() };
    let target: IDropTarget = PanelDropTarget {
        top,
        helper,
        paths: RefCell::new(Vec::new()),
        zone: Cell::new(Zone::None),
        right: Cell::new(false),
        dest: RefCell::new(String::new()),
        row: Cell::new(None),
        slot: Cell::new(0),
        data: RefCell::new(None),
        last_desc: RefCell::new(None),
    }
    .into();
    unsafe {
        let _ = RevokeDragDrop(top);
        let _ = RegisterDragDrop(top, &target);
    }
}
