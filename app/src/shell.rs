//! Windows シェル連携：アイコン取得、右クリックメニュー、ドラッグの持ち出し、関連付けで開く。

use std::cell::RefCell;
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use windows::core::{Interface, HSTRING, PCSTR, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, GetObjectW, BITMAP, BITMAPINFO, BITMAPINFOHEADER,
    BI_RGB, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, IDataObject, COINIT_APARTMENTTHREADED};
use windows::Win32::System::Ole::{DROPEFFECT, DROPEFFECT_COPY, DROPEFFECT_LINK, DROPEFFECT_MOVE};
use windows::Win32::UI::Shell::Common::ITEMIDLIST;
use windows::Win32::UI::Shell::{
    DefSubclassProc, ILFindLastID, IContextMenu, IContextMenu3, IShellFolder, IShellItem, IShellItemImageFactory,
    RemoveWindowSubclass, SHBindToParent, SHCreateItemFromParsingName, SHDoDragDrop, SHParseDisplayName,
    SetWindowSubclass, ShellExecuteW, CMF_EXTENDEDVERBS, CMF_NORMAL, CMIC_MASK_PTINVOKE, CMIC_MASK_SHIFT_DOWN,
    CMIC_MASK_CONTROL_DOWN, CMINVOKECOMMANDINFO, CMINVOKECOMMANDINFOEX, SIIGBF_BIGGERSIZEOK,
    SIIGBF_ICONONLY,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_SHIFT};
use windows::Win32::UI::WindowsAndMessaging::{
    CreatePopupMenu, DestroyMenu, GetCursorPos, SetForegroundWindow, TrackPopupMenuEx, SW_SHOWNORMAL,
    TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_DRAWITEM, WM_INITMENUPOPUP, WM_MEASUREITEM, WM_MENUCHAR,
};

// windows クレートに定義が無いので自前で持つ（ShObjIdl_core.h の値）
const CMIC_MASK_UNICODE: u32 = 0x0000_4000;

fn hwnd_of(raw: isize) -> HWND {
    HWND(raw as *mut _)
}

// ---------------------------------------------------------------- アイコン

/// 取得したアイコン（RGBA、ストレートアルファ）
pub struct IconPixels {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

type IconCallback = Box<dyn FnOnce(Result<IconPixels, String>) + Send>;

/// アイコン取得用のワーカー群。各スレッドで COM（STA）を初期化しておく
pub struct IconPool {
    tx: Mutex<Sender<(String, i32, IconCallback)>>,
}

impl IconPool {
    pub fn new(workers: usize) -> Self {
        let (tx, rx) = channel::<(String, i32, IconCallback)>();
        let rx = Arc::new(Mutex::new(rx));
        for _ in 0..workers {
            let rx = Arc::clone(&rx);
            thread::spawn(move || {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
                }
                loop {
                    let job = rx.lock().unwrap().recv();
                    let Ok((path, size, cb)) = job else { break };
                    // まれに一時的に失敗するフォルダがあるので 1 回だけやり直す
                    let r = icon_rgba(&path, size).or_else(|_| {
                        thread::sleep(std::time::Duration::from_millis(50));
                        icon_rgba(&path, size)
                    });
                    cb(r);
                }
            });
        }
        Self { tx: Mutex::new(tx) }
    }

    pub fn request(&self, path: String, size: i32, cb: impl FnOnce(Result<IconPixels, String>) + Send + 'static) {
        let _ = self.tx.lock().unwrap().send((path, size, Box::new(cb)));
    }
}

/// アイコンではなく画像そのもの（ストアアプリのロゴ）を縮小して使う名前の印
pub const IMAGE_PREFIX: &str = "image:";

/// サムネイル（画像・動画などは中身の縮小画像、ほかはアイコン）を取る名前の印（大アイコン表示）
pub const THUMB_PREFIX: &str = "thumb:";

/// アイコンを取るパスと取り方。"image:" で始まるものは画像そのものを縮小する。"thumb:" はサムネイル（無ければアイコン）
fn image_source(path: &str) -> (&str, windows::Win32::UI::Shell::SIIGBF) {
    use windows::Win32::UI::Shell::{SIIGBF_RESIZETOFIT, SIIGBF_THUMBNAILONLY};
    if let Some(file) = path.strip_prefix(IMAGE_PREFIX) {
        return (file, SIIGBF_THUMBNAILONLY | SIIGBF_RESIZETOFIT);
    }
    match path.strip_prefix(THUMB_PREFIX) {
        Some(file) => (file, SIIGBF_RESIZETOFIT),
        None => (path, SIIGBF_ICONONLY),
    }
}

fn icon_rgba(path: &str, size: i32) -> Result<IconPixels, String> {
    let (path, flags) = image_source(path);
    unsafe {
        let item: IShellItem =
            SHCreateItemFromParsingName(&HSTRING::from(path), None).map_err(|e| e.to_string())?;
        let factory: IShellItemImageFactory = item.cast().map_err(|e| e.to_string())?;
        let hbmp = factory
            .GetImage(SIZE { cx: size, cy: size }, flags | SIIGBF_BIGGERSIZEOK)
            .map_err(|e| e.to_string())?;
        let r = hbitmap_to_rgba(hbmp);
        let _ = DeleteObject(HGDIOBJ(hbmp.0));
        r
    }
}

unsafe fn hbitmap_to_rgba(hbmp: HBITMAP) -> Result<IconPixels, String> {
    let mut bm = BITMAP::default();
    if GetObjectW(HGDIOBJ(hbmp.0), std::mem::size_of::<BITMAP>() as i32, Some(&mut bm as *mut _ as *mut _)) == 0 {
        return Err("GetObject failed".into());
    }
    let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
    let mut bi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h, // 上から下へ
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let dc = CreateCompatibleDC(None);
    let lines = GetDIBits(dc, hbmp, 0, h as u32, Some(buf.as_mut_ptr() as *mut _), &mut bi, DIB_RGB_COLORS);
    let _ = DeleteDC(dc);
    if lines == 0 {
        return Err("GetDIBits failed".into());
    }
    // BGRA（乗算済みアルファ）→ RGBA（ストレートアルファ）
    let has_alpha = buf.chunks_exact(4).any(|p| p[3] != 0);
    for p in buf.chunks_exact_mut(4) {
        p.swap(0, 2);
        if !has_alpha {
            p[3] = 255;
        } else if p[3] != 0 && p[3] != 255 {
            let a = p[3] as u32;
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Ok(IconPixels { width: w as u32, height: h as u32, rgba: buf })
}


// ---------------------------------------------------------------- 複数項目の PIDL

/// 同じフォルダにある複数項目を、親フォルダの IShellFolder と子 PIDL の組にしたもの
struct ShellSelection {
    parent: IShellFolder,
    abs: Vec<*mut ITEMIDLIST>,
}

impl ShellSelection {
    unsafe fn new(paths: &[String]) -> Result<Self, String> {
        if paths.is_empty() {
            return Err("no items".into());
        }
        let mut abs = Vec::new();
        for p in paths {
            let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
            if let Err(e) = SHParseDisplayName(&HSTRING::from(p.as_str()), None, &mut pidl, 0, None) {
                for a in abs {
                    CoTaskMemFree(Some(a as *const _));
                }
                return Err(format!("{p}: {e}"));
            }
            abs.push(pidl);
        }
        let parent: IShellFolder = match SHBindToParent(abs[0], None) {
            Ok(f) => f,
            Err(e) => {
                for a in &abs {
                    CoTaskMemFree(Some(*a as *const _));
                }
                return Err(e.to_string());
            }
        };
        Ok(Self { parent, abs })
    }

    unsafe fn children(&self) -> Vec<*const ITEMIDLIST> {
        self.abs.iter().map(|p| ILFindLastID(*p) as *const _).collect()
    }

    unsafe fn ui_object<T: Interface>(&self, hwnd: HWND) -> Result<T, String> {
        let children = self.children();
        self.parent.GetUIObjectOf::<T>(hwnd, &children, None).map_err(|e| e.to_string())
    }
}

impl Drop for ShellSelection {
    fn drop(&mut self) {
        for a in &self.abs {
            unsafe { CoTaskMemFree(Some(*a as *const _)) };
        }
    }
}

// ---------------------------------------------------------------- 右クリックメニュー

thread_local! {
    // 「送る」「新規作成」などのサブメニューは IContextMenu3 にメッセージを転送しないと中身が出ない
    static ACTIVE_MENU: RefCell<Option<IContextMenu3>> = const { RefCell::new(None) };
}

unsafe extern "system" fn menu_subclass(
    hwnd: HWND,
    msg: u32,
    wp: WPARAM,
    lp: LPARAM,
    _id: usize,
    _data: usize,
) -> LRESULT {
    if matches!(msg, WM_INITMENUPOPUP | WM_DRAWITEM | WM_MEASUREITEM | WM_MENUCHAR) {
        let handled = ACTIVE_MENU.with(|m| {
            m.borrow().as_ref().and_then(|cm| {
                let mut r = LRESULT(0);
                cm.HandleMenuMsg2(msg, wp, lp, Some(&mut r)).ok().map(|_| r)
            })
        });
        if let Some(r) = handled {
            return r;
        }
    }
    DefSubclassProc(hwnd, msg, wp, lp)
}

pub fn show_context_menu(hwnd_raw: isize, paths: &[String]) -> Result<(), String> {
    let hwnd = hwnd_of(hwnd_raw);
    unsafe {
        let sel = ShellSelection::new(paths)?;
        let cm: IContextMenu = sel.ui_object(hwnd)?;
        let hmenu = CreatePopupMenu().map_err(|e| e.to_string())?;
        let shift = GetKeyState(VK_SHIFT.0 as i32) < 0;
        let mut flags = CMF_NORMAL;
        if shift {
            flags |= CMF_EXTENDEDVERBS;
        }
        cm.QueryContextMenu(hmenu, 0, 1, 0x7FFF, flags).ok().map_err(|e| e.to_string())?;

        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let _ = SetForegroundWindow(hwnd);

        ACTIVE_MENU.with(|m| *m.borrow_mut() = cm.cast::<IContextMenu3>().ok());
        let _ = SetWindowSubclass(hwnd, Some(menu_subclass), 1, 0);
        let cmd = TrackPopupMenuEx(hmenu, (TPM_RETURNCMD | TPM_RIGHTBUTTON).0, pt.x, pt.y, hwnd, None);
        let _ = RemoveWindowSubclass(hwnd, Some(menu_subclass), 1);
        ACTIVE_MENU.with(|m| *m.borrow_mut() = None);

        let id = cmd.0;
        let result = if id > 0 {
            let verb = (id - 1) as usize;
            let mut mask = CMIC_MASK_UNICODE | CMIC_MASK_PTINVOKE;
            if GetKeyState(VK_CONTROL.0 as i32) < 0 {
                mask |= CMIC_MASK_CONTROL_DOWN;
            }
            if shift {
                mask |= CMIC_MASK_SHIFT_DOWN;
            }
            let info = CMINVOKECOMMANDINFOEX {
                cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                fMask: mask,
                hwnd,
                lpVerb: PCSTR(verb as *const u8),
                lpVerbW: PCWSTR(verb as *const u16),
                nShow: SW_SHOWNORMAL.0,
                ptInvoke: pt,
                ..Default::default()
            };
            cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO).map_err(|e| e.to_string())
        } else {
            Ok(())
        };
        let _ = DestroyMenu(hmenu);
        result
    }
}

// ---------------------------------------------------------------- ドラッグの持ち出し

pub fn start_drag(hwnd_raw: isize, paths: &[String]) -> Result<String, String> {
    let hwnd = hwnd_of(hwnd_raw);
    unsafe {
        let sel = ShellSelection::new(paths)?;
        // シェルが作るデータオブジェクトを使えば、エクスプローラーと同じ形式（CF_HDROP、シェル ID リスト等）で渡せる
        let data: IDataObject = sel.ui_object(hwnd)?;
        let effect: DROPEFFECT = SHDoDragDrop(Some(hwnd), &data, None, DROPEFFECT_COPY | DROPEFFECT_MOVE | DROPEFFECT_LINK)
            .map_err(|e| e.to_string())?;
        Ok(match effect {
            e if e == DROPEFFECT_MOVE => "move",
            e if e == DROPEFFECT_COPY => "copy",
            e if e == DROPEFFECT_LINK => "link",
            _ => "none",
        }
        .to_string())
    }
}

// ---------------------------------------------------------------- ドロップの操作の種類

/// ドロップで行う操作
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Transfer {
    Copy,
    Move,
    Link,
}

// ---------------------------------------------------------------- クリップボード（エクスプローラーと同じ形式）

const CFSTR_PREFERRED_DROP_EFFECT: &str = "Preferred DropEffect";

/// データに含まれるファイルのパス（CF_HDROP）
pub fn file_paths(data: &IDataObject) -> Vec<String> {
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::Ole::{ReleaseStgMedium, CF_HDROP};
    use windows::Win32::UI::Shell::{DragQueryFileW, HDROP};
    let mut out = Vec::new();
    unsafe {
        let fmt = FORMATETC {
            cfFormat: CF_HDROP.0,
            ptd: std::ptr::null_mut(),
            dwAspect: DVASPECT_CONTENT.0,
            lindex: -1,
            tymed: TYMED_HGLOBAL.0 as u32,
        };
        if let Ok(mut medium) = data.GetData(&fmt) {
            let hdrop = HDROP(medium.u.hGlobal.0 as _);
            let n = DragQueryFileW(hdrop, u32::MAX, None);
            for i in 0..n {
                let len = DragQueryFileW(hdrop, i, None) as usize;
                let mut buf = vec![0u16; len + 1];
                DragQueryFileW(hdrop, i, Some(&mut buf));
                out.push(String::from_utf16_lossy(&buf[..len]));
            }
            ReleaseStgMedium(&mut medium);
        }
    }
    out
}

fn drop_effect_format() -> windows::Win32::System::Com::FORMATETC {
    use windows::Win32::System::Com::{DVASPECT_CONTENT, FORMATETC, TYMED_HGLOBAL};
    use windows::Win32::System::DataExchange::RegisterClipboardFormatW;
    FORMATETC {
        cfFormat: unsafe { RegisterClipboardFormatW(&HSTRING::from(CFSTR_PREFERRED_DROP_EFFECT)) } as u16,
        ptd: std::ptr::null_mut(),
        dwAspect: DVASPECT_CONTENT.0,
        lindex: -1,
        tymed: TYMED_HGLOBAL.0 as u32,
    }
}

/// ファイルをクリップボードに置く。cut なら貼り付け先で移動になる（"Preferred DropEffect" で伝える。エクスプローラーと同じ）
pub fn set_clipboard(hwnd_raw: isize, paths: &[String], cut: bool) -> Result<(), String> {
    use windows::Win32::System::Com::{STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    use windows::Win32::System::Ole::{OleFlushClipboard, OleSetClipboard};
    unsafe {
        let sel = ShellSelection::new(paths)?;
        let data: IDataObject = sel.ui_object(hwnd_of(hwnd_raw))?;
        let effect: u32 = if cut { DROPEFFECT_MOVE.0 } else { DROPEFFECT_COPY.0 | DROPEFFECT_LINK.0 };
        let h = GlobalAlloc(GMEM_MOVEABLE, 4).map_err(|e| e.to_string())?;
        let p = GlobalLock(h) as *mut u32;
        if p.is_null() {
            let _ = windows::Win32::Foundation::GlobalFree(Some(h));
        } else {
            p.write(effect);
            let _ = GlobalUnlock(h);
            let medium = STGMEDIUM {
                tymed: TYMED_HGLOBAL.0 as u32,
                u: STGMEDIUM_0 { hGlobal: h },
                pUnkForRelease: std::mem::ManuallyDrop::new(None),
            };
            // 成功すればデータ側がメモリを引き取る
            if let Err(e) = data.SetData(&drop_effect_format(), &medium, true) {
                let _ = windows::Win32::Foundation::GlobalFree(Some(h));
                return Err(e.to_string());
            }
        }
        OleSetClipboard(&data).map_err(|e| e.to_string())?;
        // アプリを終了しても内容が残るよう、すぐに確定させる
        OleFlushClipboard().map_err(|e| e.to_string())
    }
}

/// クリップボードのファイルと、移動（切り取り）かどうか
pub fn clipboard_files() -> Option<(Vec<String>, bool)> {
    use windows::Win32::System::Ole::{OleGetClipboard, ReleaseStgMedium};
    unsafe {
        let data = OleGetClipboard().ok()?;
        let paths = file_paths(&data);
        if paths.is_empty() {
            return None;
        }
        let mut effect = DROPEFFECT_COPY.0;
        if let Ok(mut medium) = data.GetData(&drop_effect_format()) {
            let p = windows::Win32::System::Memory::GlobalLock(medium.u.hGlobal) as *const u32;
            if !p.is_null() {
                effect = p.read_unaligned();
                let _ = windows::Win32::System::Memory::GlobalUnlock(medium.u.hGlobal);
            }
            ReleaseStgMedium(&mut medium);
        }
        Some((paths, effect & DROPEFFECT_MOVE.0 != 0 && effect & DROPEFFECT_COPY.0 == 0))
    }
}

/// クリップボードにファイルがあるか（貼り付けボタンの有効・無効）
pub fn clipboard_has_files() -> bool {
    use windows::Win32::System::DataExchange::IsClipboardFormatAvailable;
    use windows::Win32::System::Ole::CF_HDROP;
    unsafe { IsClipboardFormatAvailable(CF_HDROP.0 as u32).is_ok() }
}

/// クリップボードを空にする（切り取りを貼り付けたあと。エクスプローラーと同じ）
pub fn clear_clipboard() {
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard};
    unsafe {
        if OpenClipboard(None).is_ok() {
            let _ = EmptyClipboard();
            let _ = CloseClipboard();
        }
    }
}

// ---------------------------------------------------------------- プロパティ

/// エクスプローラーと同じプロパティ画面を出す（複数選択ならまとめたもの）
pub fn show_properties(hwnd_raw: isize, paths: &[String]) -> Result<(), String> {
    use windows::Win32::UI::Shell::SHMultiFileProperties;
    unsafe {
        let sel = ShellSelection::new(paths)?;
        let data: IDataObject = sel.ui_object(hwnd_of(hwnd_raw))?;
        SHMultiFileProperties(&data, 0).map_err(|e| e.to_string())?;
    }
    // プロパティ画面は別スレッドで少し遅れて作られる。持ち主が非表示の補助ウィンドウなので、そのままでは最前面のパネルの
    // 後ろに隠れ、閉じると別のアプリが前面になってパネルも閉じる。出てきたら持ち主をパネルに付け替えて前に出し、
    // 開いている間はパネルを閉じないようにして、閉じたらパネルを前面に戻す
    adopt_property_sheets(hwnd_raw, 30);
    Ok(())
}

/// 自分のプロセスのダイアログのうち、持ち主が見えないもの（プロパティ画面）の持ち主をパネルにする。
/// 持ち主の上に出て、閉じるとパネルが前面に戻る。出てくるまで 100ms ごとに tries 回見る
fn adopt_property_sheets(panel: isize, tries: u32) {
    use windows::core::BOOL;
    use windows::Win32::Foundation::LPARAM as LP;
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetClassNameW, GetWindow, GetWindowThreadProcessId, IsWindowVisible, SetForegroundWindow as SetFg,
        SetWindowLongPtrW, SetWindowPos, GWLP_HWNDPARENT, GW_OWNER, HWND_TOPMOST, SWP_NOMOVE, SWP_NOSIZE,
    };
    struct Ctx {
        panel: HWND,
        found: Vec<isize>,
    }
    unsafe extern "system" fn each(h: HWND, lp: LP) -> BOOL {
        let ctx = &mut *(lp.0 as *mut Ctx);
        let mut pid = 0u32;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid != std::process::id() || !IsWindowVisible(h).as_bool() || h == ctx.panel {
            return true.into();
        }
        let mut class = [0u16; 16];
        let n = GetClassNameW(h, &mut class) as usize;
        let owner = GetWindow(h, GW_OWNER).unwrap_or_default();
        let hidden_owner = owner.0.is_null() || !IsWindowVisible(owner).as_bool();
        if String::from_utf16_lossy(&class[..n]) == "#32770" && owner != ctx.panel && hidden_owner {
            SetWindowLongPtrW(h, GWLP_HWNDPARENT, ctx.panel.0 as isize);
            // 付け替えただけでは重なり順が変わらないので、パネルと同じ最前面にする
            let _ = SetWindowPos(h, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE);
            let _ = SetFg(h);
            ctx.found.push(h.0 as isize);
        }
        true.into()
    }
    let mut ctx = Ctx { panel: hwnd_of(panel), found: Vec::new() };
    unsafe {
        let _ = EnumWindows(Some(each), LP(&mut ctx as *mut Ctx as isize));
    }
    if let Some(&sheet) = ctx.found.first() {
        crate::panel::set_suppress(true);
        wait_closed(sheet, panel);
    } else if tries > 0 {
        slint::Timer::single_shot(std::time::Duration::from_millis(100), move || adopt_property_sheets(panel, tries - 1));
    }
}

/// プロパティ画面が閉じるのを待ち、閉じたらパネルを前面に戻して、閉じる見張りを再開する
fn wait_closed(sheet: isize, panel: isize) {
    use windows::Win32::UI::WindowsAndMessaging::IsWindow;
    if unsafe { IsWindow(Some(hwnd_of(sheet))) }.as_bool() {
        slint::Timer::single_shot(std::time::Duration::from_millis(200), move || wait_closed(sheet, panel));
        return;
    }
    unsafe {
        let _ = SetForegroundWindow(hwnd_of(panel));
    }
    crate::panel::set_suppress(false);
}

// ---------------------------------------------------------------- 選択肢のメニュー

/// メニューを閉じた直後に、今のマウスの位置をウィンドウへ知らせる。メニューを出している間はマウスの移動が
/// ウィンドウに届かないので、メニューの外を押して閉じたクリックが、メニューを出したボタンの上で押されたものとして
/// 扱われ、メニューが開き直してしまう
fn sync_pointer(hwnd: HWND) {
    use windows::Win32::Graphics::Gdi::ScreenToClient;
    use windows::Win32::UI::WindowsAndMessaging::{SendMessageW, WM_MOUSEMOVE};
    unsafe {
        let mut pt = POINT::default();
        if GetCursorPos(&mut pt).is_ok() && ScreenToClient(hwnd, &mut pt).as_bool() {
            let lp = ((pt.y as u32 & 0xFFFF) << 16) | (pt.x as u32 & 0xFFFF);
            SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(0)), Some(LPARAM(lp as isize)));
        }
    }
}

// ---------------------------------------------------------------- 新規作成（シェルの「新規作成」メニュー）

/// エクスプローラーと同じ「新規作成」メニュー（フォルダー、ショートカット、テキスト ドキュメント等）を出す。
/// 何か選んだら true（作られた項目は呼び出し側で一覧の差分から見つける）
pub fn new_menu(hwnd_raw: isize, dir: &str, x: f32, y: f32, scale: f32) -> Result<bool, String> {
    use windows::Win32::Graphics::Gdi::ClientToScreen;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{IShellExtInit, CLSID_NewMenu};
    use windows::Win32::UI::WindowsAndMessaging::GetSubMenu;
    let hwnd = hwnd_of(hwnd_raw);
    unsafe {
        let cm: IContextMenu = CoCreateInstance(&CLSID_NewMenu, None, CLSCTX_INPROC_SERVER).map_err(|e| e.to_string())?;
        let mut pidl: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(dir), None, &mut pidl, 0, None).map_err(|e| format!("{dir}: {e}"))?;
        let result = (|| {
            let init: IShellExtInit = cm.cast().map_err(|e| e.to_string())?;
            init.Initialize(Some(pidl), None::<&IDataObject>, None).map_err(|e| e.to_string())?;
            let menu = CreatePopupMenu().map_err(|e| e.to_string())?;
            cm.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL).ok().map_err(|e| e.to_string())?;
            // 「新規作成」の中身（サブメニュー）だけを出す。中身は開くときに作られるので、メッセージを転送する
            let sub = GetSubMenu(menu, 0);
            let target = if sub.is_invalid() { menu } else { sub };
            let mut pt = POINT { x: (x * scale).round() as i32, y: (y * scale).round() as i32 };
            let _ = ClientToScreen(hwnd, &mut pt);
            let _ = SetForegroundWindow(hwnd);
            let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            ACTIVE_MENU.with(|m| *m.borrow_mut() = cm.cast::<IContextMenu3>().ok());
            let _ = SetWindowSubclass(hwnd, Some(menu_subclass), 1, 0);
            let cmd = TrackPopupMenuEx(target, TPM_RETURNCMD.0, pt.x, pt.y, hwnd, None);
            sync_pointer(hwnd);
            let _ = RemoveWindowSubclass(hwnd, Some(menu_subclass), 1);
            ACTIVE_MENU.with(|m| *m.borrow_mut() = None);
            let r = if cmd.0 > 0 {
                let verb = (cmd.0 - 1) as usize;
                let info = CMINVOKECOMMANDINFOEX {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFOEX>() as u32,
                    fMask: CMIC_MASK_UNICODE,
                    hwnd,
                    lpVerb: PCSTR(verb as *const u8),
                    lpVerbW: PCWSTR(verb as *const u16),
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                };
                cm.InvokeCommand(&info as *const _ as *const CMINVOKECOMMANDINFO).map(|_| true).map_err(|e| e.to_string())
            } else {
                Ok(false)
            };
            let _ = DestroyMenu(menu);
            r
        })();
        CoTaskMemFree(Some(pidl as *const _));
        result
    }
}

// ---------------------------------------------------------------- プログラムから開く

/// 「プログラムから開く」のアプリ 1 つ
pub struct OpenWithApp {
    pub name: String,
    /// 既定のアプリか
    pub default: bool,
    /// アイコンを取るシェルの名前（デスクトップアプリは exe のパス、ストアアプリは shell:AppsFolder\…）。取れなければ空
    pub icon: String,
    pub handler: windows::Win32::UI::Shell::IAssocHandler,
}

/// アプリのアイコンを取る名前。GetName はデスクトップアプリなら exe のパスを返す。
/// ストアアプリは GetIconLocation が "@{パッケージ?ms-resource://…png}" を返すので、SHLoadIndirectString で
/// 実際の画像ファイルにして、その画像を縮小して使う（"image:" を付けて区別する）
fn handler_icon(h: &windows::Win32::UI::Shell::IAssocHandler) -> String {
    use windows::Win32::UI::Shell::SHLoadIndirectString;
    let location = unsafe {
        let mut p = windows::core::PWSTR::null();
        let mut idx = 0i32;
        match h.GetIconLocation(&mut p, &mut idx) {
            Ok(()) => {
                let s = p.to_string().unwrap_or_default();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            }
            Err(_) => String::new(),
        }
    };
    if location.starts_with('@') {
        let mut buf = [0u16; 1024];
        if unsafe { SHLoadIndirectString(&HSTRING::from(location.as_str()), &mut buf, None) }.is_ok() {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            let file = String::from_utf16_lossy(&buf[..len]);
            if std::path::Path::new(&file).is_file() {
                return format!("{IMAGE_PREFIX}{file}");
            }
        }
    }
    let name = unsafe {
        let Ok(p) = h.GetName() else { return String::new() };
        let s = p.to_string().unwrap_or_default();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    };
    if name.is_empty() {
        String::new()
    } else if std::path::Path::new(&name).is_file() {
        name
    } else {
        format!("shell:AppsFolder\\{name}")
    }
}

/// 拡張子（".txt" 等）に対して、エクスプローラーの「プログラムから開く」に出るおすすめのアプリ（既定のアプリが先頭）
pub fn open_with_handlers(ext: &str) -> Vec<OpenWithApp> {
    use windows::Win32::UI::Shell::{AssocQueryStringW, SHAssocEnumHandlers, ASSOCF_NONE, ASSOCSTR_FRIENDLYAPPNAME, ASSOC_FILTER_RECOMMENDED};
    let mut out = Vec::new();
    if ext.is_empty() {
        return out;
    }
    unsafe {
        // 既定のアプリの表示名（太字にする）
        let mut buf = [0u16; 260];
        let mut len = buf.len() as u32;
        let default = AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_FRIENDLYAPPNAME,
            &HSTRING::from(ext),
            &HSTRING::from("open"),
            Some(windows::core::PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
        .is_ok()
        .then(|| String::from_utf16_lossy(&buf[..(len as usize).saturating_sub(1)]));
        let Ok(list) = SHAssocEnumHandlers(&HSTRING::from(ext), ASSOC_FILTER_RECOMMENDED) else { return out };
        loop {
            let mut got = [None];
            let mut n = 0u32;
            if list.Next(&mut got, Some(&mut n)).is_err() || n == 0 {
                break;
            }
            let Some(h) = got[0].take() else { break };
            let Ok(p) = h.GetUIName() else { continue };
            let name = p.to_string().unwrap_or_default();
            CoTaskMemFree(Some(p.0 as *const _));
            let is_default = default.as_deref() == Some(name.as_str());
            let icon = handler_icon(&h);
            out.push(OpenWithApp { name, default: is_default, icon, handler: h });
        }
    }
    // 既定のアプリを先頭に
    out.sort_by_key(|a| !a.default);
    out
}

/// 選んだアプリで開く
pub fn open_with(hwnd_raw: isize, handler: &windows::Win32::UI::Shell::IAssocHandler, paths: &[String]) -> Result<(), String> {
    unsafe {
        let sel = ShellSelection::new(paths)?;
        let data: IDataObject = sel.ui_object(hwnd_of(hwnd_raw))?;
        handler.Invoke(&data).map_err(|e| e.to_string())
    }
}

/// 「別のプログラムを選択」の画面（OS 標準）
pub fn open_with_dialog(hwnd_raw: isize, path: &str) -> Result<(), String> {
    use windows::Win32::UI::Shell::{SHOpenWithDialog, OAIF_ALLOW_REGISTRATION, OAIF_EXEC, OAIF_REGISTER_EXT, OPENASINFO};
    let file = HSTRING::from(path);
    let info = OPENASINFO {
        pcszFile: PCWSTR(file.as_ptr()),
        pcszClass: PCWSTR::null(),
        oaifInFlags: OAIF_ALLOW_REGISTRATION | OAIF_REGISTER_EXT | OAIF_EXEC,
    };
    unsafe { SHOpenWithDialog(Some(hwnd_of(hwnd_raw)), &info) }.map_err(|e| e.to_string())
}

// ---------------------------------------------------------------- その他の操作

/// 文字をクリップボードに置く（パスのコピー）
pub fn set_clipboard_text(hwnd_raw: isize, text: &str) -> Result<(), String> {
    use windows::Win32::Foundation::{GlobalFree, HANDLE};
    use windows::Win32::System::DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData};
    use windows::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain([0]).collect();
    unsafe {
        let h = GlobalAlloc(GMEM_MOVEABLE, wide.len() * 2).map_err(|e| e.to_string())?;
        let p = GlobalLock(h) as *mut u16;
        if p.is_null() {
            let _ = GlobalFree(Some(h));
            return Err("GlobalLock failed".into());
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), p, wide.len());
        let _ = GlobalUnlock(h);
        if let Err(e) = OpenClipboard(Some(hwnd_of(hwnd_raw))) {
            let _ = GlobalFree(Some(h));
            return Err(e.to_string());
        }
        let _ = EmptyClipboard();
        // 成功すればクリップボードがメモリを引き取る
        let r = SetClipboardData(CF_UNICODETEXT, Some(HANDLE(h.0))).map(|_| ()).map_err(|e| e.to_string());
        if r.is_err() {
            let _ = GlobalFree(Some(h));
        }
        let _ = CloseClipboard();
        r
    }
}

fn shell_execute(hwnd_raw: isize, file: &str, params: &str, dir: Option<&str>) -> bool {
    unsafe {
        let d = dir.map(HSTRING::from);
        let r = ShellExecuteW(
            Some(hwnd_of(hwnd_raw)),
            &HSTRING::from("open"),
            &HSTRING::from(file),
            &HSTRING::from(params),
            d.as_ref().map(|d| PCWSTR(d.as_ptr())).unwrap_or(PCWSTR::null()),
            SW_SHOWNORMAL,
        );
        r.0 as isize > 32
    }
}

/// フォルダーでターミナルを開く（Windows ターミナルが無ければ PowerShell）
pub fn open_terminal(hwnd_raw: isize, dir: &str) -> Result<(), String> {
    // 引数の末尾の \ は閉じの " を打ち消してしまうので、ドライブ直下は "C:\." と書く。
    // ; は wt.exe ではコマンドの区切りになるので \; と書く
    let arg = if dir.ends_with('\\') { format!("{dir}.") } else { dir.to_string() }.replace(';', "\\;");
    if shell_execute(hwnd_raw, "wt.exe", &format!("-d \"{arg}\""), None) || shell_execute(hwnd_raw, "powershell.exe", "", Some(dir)) {
        Ok(())
    } else {
        Err("ターミナルを開けませんでした".into())
    }
}

/// 標準のエクスプローラーで開く。選択があればその項目を選んだ状態で開く
pub fn open_in_explorer(hwnd_raw: isize, dir: &str, selected: &[String]) -> Result<(), String> {
    use windows::Win32::UI::Shell::SHOpenFolderAndSelectItems;
    if selected.is_empty() {
        return if shell_execute(hwnd_raw, "explorer.exe", &format!("\"{dir}\""), None) {
            Ok(())
        } else {
            Err("エクスプローラーを開けませんでした".into())
        };
    }
    unsafe {
        let sel = ShellSelection::new(selected)?;
        let mut folder: *mut ITEMIDLIST = std::ptr::null_mut();
        SHParseDisplayName(&HSTRING::from(dir), None, &mut folder, 0, None).map_err(|e| format!("{dir}: {e}"))?;
        let children = sel.children();
        let r = SHOpenFolderAndSelectItems(folder, Some(&children), 0).map_err(|e| e.to_string());
        CoTaskMemFree(Some(folder as *const _));
        r
    }
}

// ---------------------------------------------------------------- 関連付けで開く

pub fn open_path(hwnd_raw: isize, path: &str) -> Result<(), String> {
    unsafe {
        let r = ShellExecuteW(
            Some(hwnd_of(hwnd_raw)),
            &HSTRING::from("open"),
            &HSTRING::from(path),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        );
        if r.0 as isize > 32 {
            Ok(())
        } else {
            Err(format!("ShellExecute failed ({})", r.0 as isize))
        }
    }
}


// ---------------------------------------------------------------- 変更通知・ダークモード

/// フォルダの中身が変わったことをシェルに伝える（開いているエクスプローラーが表示を更新する）
pub fn notify_dirs_changed(dirs: &[String]) {
    use windows::Win32::UI::Shell::{SHChangeNotify, SHCNE_UPDATEDIR, SHCNF_FLUSH, SHCNF_PATHW};
    let mut seen = std::collections::HashSet::new();
    for d in dirs {
        if seen.insert(d.to_lowercase()) {
            let h = HSTRING::from(d.as_str());
            unsafe { SHChangeNotify(SHCNE_UPDATEDIR, SHCNF_PATHW | SHCNF_FLUSH, Some(h.as_ptr() as *const _), None) };
        }
    }
}

/// OS 標準の右クリックメニュー等のテーマを設定に合わせる（0=OS に合わせる、1=ライト、2=ダーク）。
/// uxtheme.dll の非公開 API（序数 135 SetPreferredAppMode、133 AllowDarkModeForWindow、136 FlushMenuThemes）を使う。
/// 非公開なので、見つからなければ何もしない
pub fn allow_dark_mode(hwnd_raw: isize, theme_mode: i32) {
    use windows::core::w;
    use windows::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryW};
    unsafe {
        let Ok(m) = LoadLibraryW(w!("uxtheme.dll")) else { return };
        if let Some(f) = GetProcAddress(m, PCSTR(135 as *const u8)) {
            let set_preferred_app_mode: extern "system" fn(i32) -> i32 = std::mem::transmute(f);
            // PreferredAppMode: 1=AllowDark（OS に合わせる）、2=ForceDark、3=ForceLight
            set_preferred_app_mode(match theme_mode { 1 => 3, 2 => 2, _ => 1 });
        }
        if let Some(f) = GetProcAddress(m, PCSTR(133 as *const u8)) {
            let allow_for_window: extern "system" fn(HWND, i32) -> i32 = std::mem::transmute(f);
            allow_for_window(hwnd_of(hwnd_raw), 1);
        }
        if let Some(f) = GetProcAddress(m, PCSTR(136 as *const u8)) {
            let flush_menu_themes: extern "system" fn() = std::mem::transmute(f);
            flush_menu_themes();
        }
    }
}

// ---------------------------------------------------------------- 表示名・サイズの書式

/// エクスプローラーのパンくずと同じ表示名（「ローカル ディスク (C:)」「ユーザー」「ダウンロード」等）。
/// 通常の表示名（SIGDN_NORMALDISPLAY）がエクスプローラーと一致する（実測。アドレスバー用 SIGDN_PARENTRELATIVEFORADDRESSBAR は
/// 「C:」「Users」と英語になる）。ただしユーザーフォルダーだけは、シェルが「ユーザーのファイル」として扱って
/// アカウントの表示名を返すので、エクスプローラーと同じくフォルダー名を使う。"::{GUID}" 形式（PC 等）も受け付ける
pub fn display_name(path: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING};
    const USERS_FILES: &str = "::{59031A47-3F72-44A7-89C5-5595FE6B30EE}";
    unsafe {
        let item: IShellItem = SHCreateItemFromParsingName(&HSTRING::from(path), None).ok()?;
        let read = |kind| {
            item.GetDisplayName(kind).ok().and_then(|p| {
                let s = p.to_string().ok();
                CoTaskMemFree(Some(p.0 as *const _));
                s
            })
        };
        if read(SIGDN_PARENTRELATIVEPARSING).is_some_and(|p| p.eq_ignore_ascii_case(USERS_FILES)) {
            return path.trim_end_matches('\\').rsplit('\\').next().map(str::to_string);
        }
        read(SIGDN_NORMALDISPLAY).filter(|s| !s.is_empty())
    }
}

/// エクスプローラーのステータス欄と同じサイズの書き方（245 KB、2.10 MB 等）
pub fn format_byte_size(bytes: u64) -> String {
    use windows::Win32::UI::Shell::StrFormatByteSizeW;
    let mut buf = [0u16; 32];
    unsafe {
        let p = StrFormatByteSizeW(bytes as i64, &mut buf);
        p.to_string().unwrap_or_else(|_| format!("{bytes} バイト"))
    }
}


// ------------------------------------------------------------ 開いているエクスプローラー

/// 開いているエクスプローラーの 1 つ（タブごと）
pub struct ExplorerWindow {
    /// 閉じるときに使うトップレベルのウィンドウ
    pub hwnd: isize,
    /// 表示名と、解析名（実在のフォルダーならパス、仮想フォルダーは "::{GUID}"）
    pub name: String,
    pub path: String,
    /// 同じウィンドウにほかのタブ（ShellWindows の項目）があるか。あれば閉じない（ほかのタブごと閉じてしまうため）
    pub shared: bool,
}

/// 開いているエクスプローラー（ShellWindows）の一覧。同じ場所は 1 つにまとめる
pub fn explorer_windows() -> Vec<ExplorerWindow> {
    use windows::Win32::System::Com::{CoCreateInstance, IServiceProvider, CLSCTX_ALL};
    use windows::Win32::System::Variant::VARIANT;
    use windows::Win32::UI::Shell::{
        IFolderView, IPersistFolder2, IShellBrowser, IShellWindows, SHGetNameFromIDList, ShellWindows,
        SID_STopLevelBrowser, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_NORMALDISPLAY,
    };
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GA_ROOT};
    let mut all: Vec<ExplorerWindow> = Vec::new();
    unsafe {
        let Ok(windows) = CoCreateInstance::<_, IShellWindows>(&ShellWindows, None, CLSCTX_ALL) else { return Vec::new() };
        let count = windows.Count().unwrap_or(0);
        for i in 0..count {
            let one = || -> windows::core::Result<ExplorerWindow> {
                let disp = windows.Item(&VARIANT::from(i))?;
                let sp: IServiceProvider = disp.cast()?;
                let browser: IShellBrowser = sp.QueryService(&SID_STopLevelBrowser)?;
                let view: IFolderView = browser.QueryActiveShellView()?.cast()?;
                let folder: IPersistFolder2 = view.GetFolder()?;
                let pidl = folder.GetCurFolder()?;
                let name_of = |kind| {
                    SHGetNameFromIDList(pidl, kind).ok().map(|p| {
                        let s = p.to_string().unwrap_or_default();
                        CoTaskMemFree(Some(p.0 as *const _));
                        s
                    })
                };
                let path = name_of(SIGDN_DESKTOPABSOLUTEPARSING).unwrap_or_default();
                let name = name_of(SIGDN_NORMALDISPLAY).unwrap_or_default();
                CoTaskMemFree(Some(pidl as *const _));
                let hwnd = browser.GetWindow()?;
                Ok(ExplorerWindow { hwnd: GetAncestor(hwnd, GA_ROOT).0 as isize, name, path, shared: false })
            };
            if let Ok(w) = one() {
                all.push(w);
            }
        }
    }
    let mut out: Vec<ExplorerWindow> = Vec::new();
    for (i, w) in all.iter().enumerate() {
        if w.path.is_empty() || out.iter().any(|o| o.path.eq_ignore_ascii_case(&w.path)) {
            continue;
        }
        let shared = all.iter().enumerate().any(|(k, o)| k != i && o.hwnd == w.hwnd);
        out.push(ExplorerWindow { hwnd: w.hwnd, name: w.name.clone(), path: w.path.clone(), shared });
    }
    out
}

/// ウィンドウを閉じる（× ボタンと同じ WM_CLOSE を送る）
pub fn close_window(hwnd_raw: isize) {
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
    unsafe {
        let _ = PostMessageW(Some(hwnd_of(hwnd_raw)), WM_CLOSE, WPARAM(0), LPARAM(0));
    }
}

thread_local! {
    /// 種類の名前（拡張子ごと。フォルダーは "<dir>"、ドライブはパスごと）
    static KIND_NAMES: RefCell<std::collections::HashMap<String, String>> = RefCell::new(std::collections::HashMap::new());
}

/// 種類の名前（エクスプローラーの「種類」の列と同じ。「テキスト ドキュメント」等）。拡張子ごとに覚えて使い回す。
/// drive は PC のドライブ一覧の項目（実際のドライブに問い合わせる）
pub fn kind_name(path: &str, dir: bool, drive: bool) -> String {
    use windows::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_FLAGS_AND_ATTRIBUTES};
    use windows::Win32::UI::Shell::{SHGetFileInfoW, SHFILEINFOW, SHGFI_TYPENAME, SHGFI_USEFILEATTRIBUTES};
    let key = if drive {
        format!("drive|{}", path.to_lowercase())
    } else if dir {
        "<dir>".to_string()
    } else {
        std::path::Path::new(path).extension().map(|e| format!(".{}", e.to_string_lossy().to_lowercase())).unwrap_or_default()
    };
    if let Some(v) = KIND_NAMES.with(|k| k.borrow().get(&key).cloned()) {
        return v;
    }
    let mut info = SHFILEINFOW::default();
    let (query, attrs, flags) = if drive {
        (path.to_string(), FILE_FLAGS_AND_ATTRIBUTES(0), SHGFI_TYPENAME)
    } else if dir {
        ("folder".to_string(), FILE_ATTRIBUTE_DIRECTORY, SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES)
    } else {
        // 実際のファイルには触れず、拡張子だけで問い合わせる
        (format!("file{key}"), FILE_ATTRIBUTE_NORMAL, SHGFI_TYPENAME | SHGFI_USEFILEATTRIBUTES)
    };
    let ok = unsafe {
        SHGetFileInfoW(&HSTRING::from(query), attrs, Some(&mut info), std::mem::size_of::<SHFILEINFOW>() as u32, flags)
    } != 0;
    let name = if ok {
        let len = info.szTypeName.iter().position(|&c| c == 0).unwrap_or(info.szTypeName.len());
        String::from_utf16_lossy(&info.szTypeName[..len])
    } else {
        String::new()
    };
    // 取れなかったドライブ（つながっていないネットワークドライブ等）は覚えず、次に表示するときに問い合わせ直す
    if !(drive && name.is_empty()) {
        KIND_NAMES.with(|k| k.borrow_mut().insert(key, name.clone()));
    }
    name
}

/// 入っているフォントの名前（縦書き用の "@" で始まるものを除き、名前順）
pub fn font_families() -> Vec<String> {
    use windows::Win32::Graphics::Gdi::{EnumFontFamiliesExW, GetDC, ReleaseDC, DEFAULT_CHARSET, LOGFONTW, TEXTMETRICW};
    unsafe extern "system" fn add(lf: *const LOGFONTW, _tm: *const TEXTMETRICW, _kind: u32, lparam: LPARAM) -> i32 {
        let names = &mut *(lparam.0 as *mut std::collections::BTreeSet<String>);
        let face = &(*lf).lfFaceName;
        let len = face.iter().position(|&c| c == 0).unwrap_or(face.len());
        let name = String::from_utf16_lossy(&face[..len]);
        if !name.is_empty() && !name.starts_with('@') {
            names.insert(name);
        }
        1
    }
    let mut names = std::collections::BTreeSet::new();
    unsafe {
        let dc = GetDC(None);
        let lf = LOGFONTW { lfCharSet: DEFAULT_CHARSET, ..Default::default() };
        EnumFontFamiliesExW(dc, &lf, Some(add), LPARAM(&mut names as *mut _ as isize), 0);
        ReleaseDC(None, dc);
    }
    names.into_iter().collect()
}

/// JSON ファイルを選ぶ画面（OS 標準）。save なら保存先を選ぶ（file_name は最初に入れておく名前）。やめたら None
pub fn choose_json_file(hwnd_raw: isize, save: bool, title: &str, file_name: &str) -> Result<Option<String>, String> {
    use windows::core::w;
    use windows::Win32::Foundation::ERROR_CANCELLED;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC;
    use windows::Win32::UI::Shell::{
        FileOpenDialog, FileSaveDialog, IFileDialog, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, SIGDN_FILESYSPATH,
    };
    let err = |e: windows::core::Error| format!("ファイルを選ぶ画面を出せませんでした: {e}");
    unsafe {
        let clsid = if save { &FileSaveDialog } else { &FileOpenDialog };
        let dlg: IFileDialog = CoCreateInstance(clsid, None, CLSCTX_INPROC_SERVER).map_err(err)?;
        let filters = [
            COMDLG_FILTERSPEC { pszName: w!("JSON ファイル (*.json)"), pszSpec: w!("*.json") },
            COMDLG_FILTERSPEC { pszName: w!("すべてのファイル (*.*)"), pszSpec: w!("*.*") },
        ];
        dlg.SetFileTypes(&filters).map_err(err)?;
        dlg.SetDefaultExtension(w!("json")).map_err(err)?;
        dlg.SetTitle(&HSTRING::from(title)).map_err(err)?;
        if save {
            dlg.SetFileName(&HSTRING::from(file_name)).map_err(err)?;
        }
        let extra = if save { FOS_OVERWRITEPROMPT } else { FOS_FILEMUSTEXIST };
        dlg.SetOptions(dlg.GetOptions().map_err(err)? | FOS_FORCEFILESYSTEM | extra).map_err(err)?;
        if let Err(e) = dlg.Show(Some(hwnd_of(hwnd_raw))) {
            return if e.code() == ERROR_CANCELLED.to_hresult() { Ok(None) } else { Err(err(e)) };
        }
        let item = dlg.GetResult().map_err(err)?;
        let p = item.GetDisplayName(SIGDN_FILESYSPATH).map_err(err)?;
        let s = p.to_string().map_err(|e| e.to_string());
        CoTaskMemFree(Some(p.0 as *const _));
        s.map(Some)
    }
}

/// 色を選ぶ画面（OS 標準）。選んだら "#RRGGBB"、やめたら None
pub fn choose_color(hwnd_raw: isize, initial: &str) -> Option<String> {
    use windows::Win32::Foundation::COLORREF;
    use windows::Win32::UI::Controls::Dialogs::{ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW};
    thread_local! {
        /// 「作成した色」の 16 枠（起動中は覚えておく）
        static CUSTOM: RefCell<[COLORREF; 16]> = const { RefCell::new([COLORREF(0x00FF_FFFF); 16]) };
    }
    let rgb = initial
        .trim()
        .strip_prefix('#')
        // "#AARRGGBB"（C# 版）は下 6 桁が色
        .and_then(|h| u32::from_str_radix(h, 16).ok().filter(|_| h.len() == 6 || h.len() == 8))
        .map(|v| v & 0x00FF_FFFF)
        .map(|v| COLORREF(((v & 0xFF) << 16) | (v & 0xFF00) | ((v >> 16) & 0xFF)))
        .unwrap_or(COLORREF(0));
    CUSTOM.with(|c| {
        let mut custom = c.borrow_mut();
        let mut cc = CHOOSECOLORW {
            lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
            hwndOwner: hwnd_of(hwnd_raw),
            rgbResult: rgb,
            lpCustColors: custom.as_mut_ptr(),
            Flags: CC_RGBINIT | CC_FULLOPEN,
            ..Default::default()
        };
        if !unsafe { ChooseColorW(&mut cc) }.as_bool() {
            return None;
        }
        let v = cc.rgbResult.0;
        Some(format!("#{:02X}{:02X}{:02X}", v & 0xFF, (v >> 8) & 0xFF, (v >> 16) & 0xFF))
    })
}
