//! アクセント色（スイッチ・チェックボックス・選択中の線など）。
//! Slint はアクセント色を変える公開の関数を持たないので、内部の i-slint-core の関数を使う（Cargo.toml で Slint の版を固定）。
//! Fluent の配色は、指定した色の色相と鮮やかさだけを使い、明るさはライト／ダークごとの既定のまま（文字が読める明るさを保つ）

use slint::Color;
use std::cell::Cell;

thread_local! {
    /// 指定のアクセント色（None なら OS に合わせる）
    static CUSTOM: Cell<Option<Color>> = const { Cell::new(None) };
}

/// OS のアクセント色（Slint が Windows で使うのと同じ DwmGetColorizationColor）
fn system_color() -> Color {
    use windows::Win32::Graphics::Dwm::DwmGetColorizationColor;
    let mut argb = 0u32;
    let mut opaque = windows::core::BOOL::default();
    if unsafe { DwmGetColorizationColor(&mut argb, &mut opaque) }.is_ok() {
        return Color::from_argb_u8((argb >> 24) as u8, (argb >> 16) as u8, (argb >> 8) as u8, argb as u8);
    }
    // 取れなければ選択の色（Slint と同じ）
    use windows::Win32::Graphics::Gdi::{GetSysColor, COLOR_HIGHLIGHT};
    let c = unsafe { GetSysColor(COLOR_HIGHLIGHT) };
    Color::from_rgb_u8(c as u8, (c >> 8) as u8, (c >> 16) as u8)
}

/// "#RRGGBB"（C# 版の "#AARRGGBB" も）を色にする
pub fn parse(s: &str) -> Option<Color> {
    let h = s.trim().strip_prefix('#')?;
    let v = u32::from_str_radix(h, 16).ok()?;
    match h.len() {
        6 => Some(Color::from_rgb_u8((v >> 16) as u8, (v >> 8) as u8, v as u8)),
        8 => Some(Color::from_argb_u8((v >> 24) as u8, (v >> 16) as u8, (v >> 8) as u8, v as u8)),
        _ => None,
    }
}

/// 今のアクセント色（指定が無ければ OS の色）
pub fn current() -> Color {
    CUSTOM.with(|c| c.get()).unwrap_or_else(system_color)
}

/// アクセント色を決める（None なら OS に合わせる）。window はパネルのウィンドウ
pub fn set(window: &slint::Window, custom: Option<Color>) {
    CUSTOM.with(|c| c.set(custom));
    apply(window);
}

/// 今の指定をもう一度入れる（OS の配色が変わると Slint が OS の色に戻すため、そのあとに呼ぶ）
pub fn apply(window: &slint::Window) {
    let color = current();
    if color != Color::default() {
        i_slint_core::window::WindowInner::from_pub(window).context().set_accent_color(color);
    }
}
