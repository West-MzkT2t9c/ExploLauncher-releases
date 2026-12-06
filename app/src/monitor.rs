//! モニターの一覧と位置関係

use windows::core::BOOL;
use windows::Win32::Foundation::{LPARAM, POINT, RECT};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, MonitorFromPoint, HDC, HMONITOR, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::WindowsAndMessaging::GetCursorPos;

use crate::settings::PanelEdge;

const MONITORINFOF_PRIMARY: u32 = 1;

#[derive(Clone, Copy, Debug)]
pub struct Monitor {
    pub handle: HMONITOR,
    /// モニター全体（物理 px）
    pub bounds: RECT,
    /// タスクバーを除いた作業領域（物理 px）
    pub work: RECT,
    pub primary: bool,
}

pub fn info(handle: HMONITOR) -> Option<Monitor> {
    let mut mi = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(handle, &mut mi) }
        .as_bool()
        .then_some(Monitor { handle, bounds: mi.rcMonitor, work: mi.rcWork, primary: mi.dwFlags & MONITORINFOF_PRIMARY != 0 })
}

pub fn all() -> Vec<Monitor> {
    unsafe extern "system" fn collect(h: HMONITOR, _: HDC, _: *mut RECT, l: LPARAM) -> BOOL {
        let list = &mut *(l.0 as *mut Vec<HMONITOR>);
        list.push(h);
        true.into()
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(collect), LPARAM(&mut handles as *mut _ as isize));
    }
    handles.into_iter().filter_map(info).collect()
}

/// カーソルのあるモニター（ホットキーやトレイから開くとき用）
pub fn at_cursor() -> Option<Monitor> {
    let mut pt = POINT::default();
    unsafe {
        let _ = GetCursorPos(&mut pt);
        info(MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST))
    }
}

/// その辺の先に別のモニターがつながっていないか。つながっている辺にトリガーを置くと、
/// モニター間のマウス移動で誤って開いてしまう（C# 版と同じ判定）
pub fn edge_is_free(m: &Monitor, edge: PanelEdge, all: &[Monitor]) -> bool {
    !all.iter().any(|o| {
        if o.handle == m.handle {
            return false;
        }
        let (a, b) = (m.bounds, o.bounds);
        match edge {
            PanelEdge::Right => b.left == a.right && b.top < a.bottom && b.bottom > a.top,
            PanelEdge::Left => b.right == a.left && b.top < a.bottom && b.bottom > a.top,
            PanelEdge::Top => b.bottom == a.top && b.left < a.right && b.right > a.left,
            PanelEdge::Bottom => b.top == a.bottom && b.left < a.right && b.right > a.left,
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mon(id: isize, l: i32, t: i32, r: i32, b: i32) -> Monitor {
        let rc = RECT { left: l, top: t, right: r, bottom: b };
        Monitor { handle: HMONITOR(id as *mut _), bounds: rc, work: rc, primary: id == 1 }
    }

    #[test]
    fn edge_next_to_another_monitor_is_not_free() {
        let left = mon(1, 0, 0, 1920, 1080);
        let right = mon(2, 1920, 0, 3840, 1080);
        let all = [left, right];
        assert!(!edge_is_free(&left, PanelEdge::Right, &all));
        assert!(edge_is_free(&left, PanelEdge::Left, &all));
        assert!(edge_is_free(&right, PanelEdge::Right, &all));
        assert!(!edge_is_free(&right, PanelEdge::Left, &all));
        assert!(edge_is_free(&left, PanelEdge::Top, &all));
    }

    #[test]
    fn offset_monitor_only_blocks_overlapping_span() {
        // 右のモニターが上にずれていて、縦方向に重ならないなら塞がない
        let left = mon(1, 0, 0, 1920, 1080);
        let above_right = mon(2, 1920, -1080, 3840, 0);
        assert!(edge_is_free(&left, PanelEdge::Right, &[left, above_right]));
    }
}
