//! ペインの見出しをドラッグしている間、カーソルの横に出す小さな説明（「切り離す」「入れ替える」）。
//! パネルの外にも出すので、Slint ではなく自前の小さなウィンドウ（最前面・押せない・フォーカスを取らない）で描く。
//! メインスレッドで作るので、メッセージは Slint のイベントループで配られる。

use std::cell::RefCell;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW, EndPaint, FillRect, GetDC,
    GetTextExtentPoint32W, InvalidateRect, ReleaseDC, SelectObject, SetBkMode, SetTextColor, SetWindowRgn, DT_CENTER, DT_SINGLELINE,
    DT_VCENTER, HFONT, HGDIOBJ, PAINTSTRUCT, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::HiDpi::GetDpiForWindow;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, GetCursorPos, RegisterClassExW, SetLayeredWindowAttributes, SetWindowPos,
    ShowWindow, HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE, SWP_SHOWWINDOW, SW_HIDE, WM_ERASEBKGND, WM_PAINT, WNDCLASSEXW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

const CLASS_NAME: PCWSTR = w!("ExploLauncherDragLabel");

#[derive(Default)]
struct State {
    hwnd: Option<HWND>,
    text: String,
    /// 背景と文字の色（COLORREF）
    colors: (u32, u32),
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

fn ensure() -> Option<HWND> {
    if let Some(h) = STATE.with(|s| s.borrow().hwnd) {
        return Some(h);
    }
    unsafe {
        let hinstance = GetModuleHandleW(None).ok()?;
        let wc = WNDCLASSEXW {
            cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
            lpfnWndProc: Some(wndproc),
            hInstance: hinstance.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        };
        RegisterClassExW(&wc);
        let hwnd = CreateWindowExW(
            WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
            CLASS_NAME,
            w!("ExploLauncher Drag Label"),
            WS_POPUP,
            0,
            0,
            0,
            0,
            None,
            None,
            Some(hinstance.into()),
            None,
        )
        .ok()?;
        let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 240, LWA_ALPHA);
        STATE.with(|s| s.borrow_mut().hwnd = Some(hwnd));
        Some(hwnd)
    }
}

/// 文字の大きさに合わせたフォント（9pt 相当を画面の拡大率に合わせる）
fn font(dpi: u32) -> HFONT {
    let h = -(12 * dpi as i32 / 96);
    unsafe { CreateFontW(h, 0, 0, 0, 600, 0, 0, 0, Default::default(), Default::default(), Default::default(), Default::default(), 0, w!("Segoe UI")) }
}

/// カーソルの右下に text を出す（空なら隠す）。dark はダークのテーマか
pub fn show(text: &str, dark: bool) {
    if text.is_empty() {
        hide();
        return;
    }
    let Some(hwnd) = ensure() else { return };
    let colors = if dark { (0x0030_3030, 0x00FF_FFFF) } else { (0x00FF_FFFF, 0x0020_2020) };
    let changed = STATE.with(|s| {
        let mut s = s.borrow_mut();
        let changed = s.text != text || s.colors != colors;
        s.text = text.to_string();
        s.colors = colors;
        changed
    });
    unsafe {
        let mut pt = POINT::default();
        let _ = GetCursorPos(&mut pt);
        let dpi = GetDpiForWindow(hwnd).max(96);
        let pad = (10 * dpi / 96) as i32;
        let wide: Vec<u16> = text.encode_utf16().collect();
        let mut size = SIZE::default();
        let dc = GetDC(Some(hwnd));
        let f = font(dpi);
        let old = SelectObject(dc, HGDIOBJ(f.0));
        let _ = GetTextExtentPoint32W(dc, &wide, &mut size);
        SelectObject(dc, old);
        let _ = DeleteObject(HGDIOBJ(f.0));
        ReleaseDC(Some(hwnd), dc);
        let (w, h) = (size.cx + pad * 2, size.cy + pad);
        let off = (16 * dpi / 96) as i32;
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), pt.x + off, pt.y + off, w, h, SWP_NOACTIVATE | SWP_SHOWWINDOW);
        if changed {
            let r = (6 * dpi / 96) as i32;
            let rgn = CreateRoundRectRgn(0, 0, w + 1, h + 1, r * 2, r * 2);
            SetWindowRgn(hwnd, Some(rgn), true);
            let _ = InvalidateRect(Some(hwnd), None, true);
        }
    }
}

pub fn hide() {
    if let Some(hwnd) = STATE.with(|s| s.borrow().hwnd) {
        unsafe {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
    STATE.with(|s| s.borrow_mut().text.clear());
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let (text, (bg, fg)) = STATE.with(|s| {
                let s = s.borrow();
                (s.text.clone(), s.colors)
            });
            let mut ps = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut ps);
            let mut rc = RECT::default();
            let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut rc);
            let brush = CreateSolidBrush(COLORREF(bg));
            FillRect(dc, &rc, brush);
            let _ = DeleteObject(HGDIOBJ(brush.0));
            let f = font(GetDpiForWindow(hwnd).max(96));
            let old = SelectObject(dc, HGDIOBJ(f.0));
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(fg));
            let mut wide: Vec<u16> = text.encode_utf16().collect();
            DrawTextW(dc, &mut wide, &mut rc, DT_CENTER | DT_VCENTER | DT_SINGLELINE);
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(f.0));
            let _ = EndPaint(hwnd, &ps);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
