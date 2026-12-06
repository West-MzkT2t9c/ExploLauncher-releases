//! ホットキーの文字列（"Ctrl+Alt+E" の形式。C# 版の設定と同じ）を、RegisterHotKey 用の値に変換する。
//! キー名は C# の System.Windows.Forms.Keys の名前（D1、F5、OemQuestion など）に合わせる。

pub const MOD_ALT: u32 = 0x0001;
pub const MOD_CONTROL: u32 = 0x0002;
pub const MOD_SHIFT: u32 = 0x0004;
pub const MOD_WIN: u32 = 0x0008;
pub const MOD_NOREPEAT: u32 = 0x4000;

/// (修飾キー, 仮想キーコード)。修飾キーが 1 つも無いもの（通常の入力を奪う）は受け付けない
pub fn parse(text: &str) -> Option<(u32, u32)> {
    let mut mods = 0;
    let mut key = None;
    for part in text.split('+').map(str::trim).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "windows" => mods |= MOD_WIN,
            name => key = Some(vk_of(name)?),
        }
    }
    (mods != 0).then_some(())?;
    key.map(|k| (mods, k))
}

fn vk_of(name: &str) -> Option<u32> {
    let b = name.as_bytes();
    // 英字 1 文字
    if b.len() == 1 && b[0].is_ascii_alphabetic() {
        return Some(b[0].to_ascii_uppercase() as u32);
    }
    // 数字（C# の名前は D0〜D9。数字 1 文字も受け付ける）
    if b.len() == 1 && b[0].is_ascii_digit() {
        return Some(b[0] as u32);
    }
    if b.len() == 2 && b[0] == b'd' && b[1].is_ascii_digit() {
        return Some(b[1] as u32);
    }
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then_some(0x70 + n - 1);
    }
    if let Some(n) = name.strip_prefix("numpad").and_then(|n| n.parse::<u32>().ok()) {
        return (n <= 9).then_some(0x60 + n);
    }
    Some(match name {
        "space" => 0x20,
        "enter" | "return" => 0x0D,
        "tab" => 0x09,
        "escape" | "esc" => 0x1B,
        "back" | "backspace" => 0x08,
        "insert" => 0x2D,
        "delete" => 0x2E,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "prior" => 0x21,
        "pagedown" | "next" => 0x22,
        "left" => 0x25,
        "up" => 0x26,
        "right" => 0x27,
        "down" => 0x28,
        "pause" => 0x13,
        "printscreen" | "snapshot" => 0x2C,
        "multiply" => 0x6A,
        "add" => 0x6B,
        "subtract" => 0x6D,
        "decimal" => 0x6E,
        "divide" => 0x6F,
        "oemsemicolon" | "oem1" => 0xBA,
        "oemplus" => 0xBB,
        "oemcomma" => 0xBC,
        "oemminus" => 0xBD,
        "oemperiod" => 0xBE,
        "oemquestion" | "oem2" => 0xBF,
        "oemtilde" | "oem3" => 0xC0,
        "oemopenbrackets" | "oem4" => 0xDB,
        "oempipe" | "oem5" => 0xDC,
        "oemclosebrackets" | "oem6" => 0xDD,
        "oemquotes" | "oem7" => 0xDE,
        "oembackslash" | "oem102" => 0xE2,
        "oem8" => 0xDF,
        "oemclear" => 0xFE,
        "apps" => 0x5D,
        "scroll" => 0x91,
        "numlock" => 0x90,
        "capital" | "capslock" => 0x14,
        "separator" => 0x6C,
        "clear" => 0x0C,
        "help" => 0x2F,
        "select" => 0x29,
        "print" => 0x2A,
        "execute" => 0x2B,
        "sleep" => 0x5F,
        "browserback" => 0xA6,
        "browserforward" => 0xA7,
        "browserrefresh" => 0xA8,
        "browserstop" => 0xA9,
        "browsersearch" => 0xAA,
        "browserfavorites" => 0xAB,
        "browserhome" => 0xAC,
        "volumemute" => 0xAD,
        "volumedown" => 0xAE,
        "volumeup" => 0xAF,
        "medianexttrack" => 0xB0,
        "mediaprevioustrack" => 0xB1,
        "mediastop" => 0xB2,
        "mediaplaypause" => 0xB3,
        "launchmail" => 0xB4,
        "selectmedia" => 0xB5,
        "launchapplication1" => 0xB6,
        "launchapplication2" => 0xB7,
        _ => return None,
    })
}

/// 仮想キーコードの名前（C# の Keys の名前。parse で読み戻せるもの）
fn name_of(vk: u32) -> Option<String> {
    let s = match vk {
        0x41..=0x5A => return Some(char::from_u32(vk)?.to_string()),
        0x30..=0x39 => return Some(format!("D{}", vk - 0x30)),
        0x70..=0x87 => return Some(format!("F{}", vk - 0x70 + 1)),
        0x60..=0x69 => return Some(format!("NumPad{}", vk - 0x60)),
        0x20 => "Space",
        0x0D => "Enter",
        0x09 => "Tab",
        0x08 => "Back",
        0x2D => "Insert",
        0x2E => "Delete",
        0x24 => "Home",
        0x23 => "End",
        0x21 => "PageUp",
        0x22 => "PageDown",
        0x25 => "Left",
        0x26 => "Up",
        0x27 => "Right",
        0x28 => "Down",
        0x13 => "Pause",
        0x2C => "PrintScreen",
        0x6A => "Multiply",
        0x6B => "Add",
        0x6D => "Subtract",
        0x6E => "Decimal",
        0x6F => "Divide",
        0xBA => "OemSemicolon",
        0xBB => "Oemplus",
        0xBC => "Oemcomma",
        0xBD => "OemMinus",
        0xBE => "OemPeriod",
        0xBF => "OemQuestion",
        0xC0 => "Oemtilde",
        0xDB => "OemOpenBrackets",
        0xDC => "OemPipe",
        0xDD => "OemCloseBrackets",
        0xDE => "OemQuotes",
        0xE2 => "OemBackslash",
        0x5D => "Apps",
        _ => return None,
    };
    Some(s.to_string())
}

/// 修飾キーとキーを "Ctrl+Alt+E" の形にする（C# 版と同じ書き方）
pub fn format(mods: u32, vk: u32) -> Option<String> {
    let key = name_of(vk)?;
    let mut parts = Vec::new();
    for (m, n) in [(MOD_CONTROL, "Ctrl"), (MOD_ALT, "Alt"), (MOD_SHIFT, "Shift"), (MOD_WIN, "Win")] {
        if mods & m != 0 {
            parts.push(n);
        }
    }
    if parts.is_empty() {
        return None;
    }
    Some(format!("{}+{key}", parts.join("+")))
}

/// 今押されているキーの組み合わせ（ホットキーの欄でキーを押したときに呼ぶ）。
/// 文字ではなく実際のキーを調べる（キーボードの配列や Shift で文字が変わっても、同じキーとして扱うため）。
/// 修飾キーだけ・名前の無いキーなら None
pub fn pressed() -> Option<String> {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;
    let down = |vk: u32| unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 };
    let mut mods = 0;
    if down(0x11) {
        mods |= MOD_CONTROL;
    }
    if down(0x12) {
        mods |= MOD_ALT;
    }
    if down(0x10) {
        mods |= MOD_SHIFT;
    }
    if down(0x5B) || down(0x5C) {
        mods |= MOD_WIN;
    }
    // 修飾キー（Shift・Ctrl・Alt の左右、Win）とマウスのボタンは除く
    let vk = (0x08..=0xFE).find(|&vk| !matches!(vk, 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5) && name_of(vk).is_some() && down(vk))?;
    format(mods, vk)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_and_parses_back() {
        assert_eq!(format(MOD_CONTROL | MOD_ALT, 0x45).as_deref(), Some("Ctrl+Alt+E"));
        assert_eq!(format(MOD_SHIFT | MOD_WIN, 0x31).as_deref(), Some("Shift+Win+D1"));
        assert_eq!(format(0, 0x45), None);
        for vk in (0x08..=0xFE).filter(|&v| name_of(v).is_some()) {
            let text = format(MOD_CONTROL, vk).unwrap();
            assert_eq!(parse(&text), Some((MOD_CONTROL, vk)), "{text}");
        }
    }

    #[test]
    fn parses_csharp_style() {
        assert_eq!(parse("Ctrl+Alt+E"), Some((MOD_CONTROL | MOD_ALT, 0x45)));
        assert_eq!(parse("ctrl + shift + d1"), Some((MOD_CONTROL | MOD_SHIFT, 0x31)));
        assert_eq!(parse("Win+F12"), Some((MOD_WIN, 0x7B)));
        assert_eq!(parse("Alt+OemQuestion"), Some((MOD_ALT, 0xBF)));
        assert_eq!(parse("Ctrl+Space"), Some((MOD_CONTROL, 0x20)));
        assert_eq!(parse("Ctrl+Alt+Apps"), Some((MOD_CONTROL | MOD_ALT, 0x5D)));
        assert_eq!(parse("Shift+MediaPlayPause"), Some((MOD_SHIFT, 0xB3)));
    }

    #[test]
    fn rejects_invalid() {
        assert_eq!(parse(""), None);
        assert_eq!(parse("E"), None); // 修飾キーなし
        assert_eq!(parse("Ctrl+Alt"), None); // キーなし
        assert_eq!(parse("Ctrl+NoSuchKey"), None);
        assert_eq!(parse("Ctrl+F25"), None);
    }
}
