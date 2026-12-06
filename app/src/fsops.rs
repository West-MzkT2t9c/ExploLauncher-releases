use std::cmp::Ordering;
use std::os::windows::fs::MetadataExt;
use std::time::{Duration, Instant};
use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows::Win32::UI::Shell::StrCmpLogicalW;

pub struct Entry {
    /// 実際のファイル名（パスの組み立てに使う）
    pub name: String,
    /// 画面に出す名前。エクスプローラーと同じ表示名（desktop.ini で日本語名が付いたフォルダー、ドライブ名）
    pub display: String,
    pub dir: bool,
    pub size: u64,
    /// 更新日時（FILETIME、UTC）
    pub mtime: u64,
    pub hidden: bool,
}

const FILE_ATTRIBUTE_READONLY: u32 = 0x1;
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;

/// 並べ替えの列
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SortKey {
    Name,
    Date,
    Size,
    /// 種類（ファイルの種類の名前。sort_by_kind で並べ替える）
    Kind,
}

/// エクスプローラーの「隠しファイルを表示する」「保護されたオペレーティング システム ファイルを表示する」の設定
#[derive(Clone, Copy)]
struct HiddenView {
    show_hidden: bool,
    show_super_hidden: bool,
}

fn explorer_dword(name: &str) -> Option<u32> {
    let mut v = 0u32;
    let mut len = 4u32;
    let r = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &HSTRING::from(r"Software\Microsoft\Windows\CurrentVersion\Explorer\Advanced"),
            &HSTRING::from(name),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut v as *mut u32 as *mut _),
            Some(&mut len),
        )
    };
    r.is_ok().then_some(v)
}

impl HiddenView {
    /// 毎回読む（エクスプローラーで切り替えたら次の表示から合わせる）。値が無ければ Windows の既定（どちらも表示しない）
    fn current() -> Self {
        Self {
            show_hidden: explorer_dword("Hidden") == Some(1),
            show_super_hidden: explorer_dword("ShowSuperHidden") == Some(1),
        }
    }

    /// 隠し＋システムの両方が付いたもの（保護された OS ファイル）は、隠しファイルの表示とは別の設定で決まる
    fn shows(&self, attrs: u32) -> bool {
        let hidden = attrs & FILE_ATTRIBUTE_HIDDEN != 0;
        let system = attrs & FILE_ATTRIBUTE_SYSTEM != 0;
        if hidden && system {
            self.show_super_hidden
        } else if hidden {
            self.show_hidden
        } else {
            true
        }
    }
}

/// フォルダの中身を返す（並べ替えはしない）。空文字は「PC」（ドライブ一覧）
pub fn list_dir(path: &str) -> Result<(Vec<Entry>, Duration), String> {
    let start = Instant::now();
    if path.is_empty() {
        return Ok((drives(), start.elapsed()));
    }
    let view = HiddenView::current();
    let mut entries = Vec::new();
    for item in std::fs::read_dir(path).map_err(|e| format!("{path}: {e}"))? {
        let Ok(item) = item else { continue };
        // Windows の DirEntry::metadata は列挙時の情報を使うため追加のシステムコールが出ない
        let Ok(md) = item.metadata() else { continue };
        let attrs = md.file_attributes();
        if !view.shows(attrs) {
            continue;
        }
        let name = item.file_name().to_string_lossy().into_owned();
        let dir = md.is_dir();
        // 日本語名などの表示名を持つのは、読み取り専用かシステム属性が付き desktop.ini のあるフォルダーだけ
        // （エクスプローラーも同じ条件で desktop.ini を読む）。それ以外はシェルに問い合わせない（速さのため）
        let display = if dir
            && attrs & (FILE_ATTRIBUTE_READONLY | FILE_ATTRIBUTE_SYSTEM) != 0
            && item.path().join("desktop.ini").exists()
        {
            crate::shell::display_name(&item.path().to_string_lossy()).unwrap_or_else(|| name.clone())
        } else {
            name.clone()
        };
        entries.push(Entry {
            name,
            display,
            dir,
            size: md.len(),
            mtime: md.last_write_time(),
            hidden: attrs & FILE_ATTRIBUTE_HIDDEN != 0,
        });
    }
    Ok((entries, start.elapsed()))
}

/// 名前の比較。エクスプローラーと同じ自然順（"2" が "10" より前）
fn cmp_name(a: &str, b: &str) -> Ordering {
    let a = HSTRING::from(a);
    let b = HSTRING::from(b);
    unsafe { StrCmpLogicalW(PCWSTR(a.as_ptr()), PCWSTR(b.as_ptr())) }.cmp(&0)
}

/// 並べ替える。フォルダーは常にファイルより前（エクスプローラーと同じ）。同じ値どうしは名前順
pub fn sort(entries: &mut [Entry], key: SortKey, desc: bool) {
    entries.sort_by(|a, b| {
        let by = match key {
            SortKey::Name => cmp_name(&a.display, &b.display),
            SortKey::Date => a.mtime.cmp(&b.mtime).then_with(|| cmp_name(&a.display, &b.display)),
            SortKey::Size => a.size.cmp(&b.size).then_with(|| cmp_name(&a.display, &b.display)),
            SortKey::Kind => cmp_name(&a.display, &b.display),
        };
        b.dir.cmp(&a.dir).then(if desc { by.reverse() } else { by })
    });
}

/// 種類で並べ替える（kind は項目の種類の名前）。フォルダーは常にファイルより前、同じ種類どうしは名前順
pub fn sort_by_kind(entries: &mut [Entry], desc: bool, kind: impl Fn(&Entry) -> String) {
    entries.sort_by(|a, b| {
        let by = cmp_name(&kind(a), &kind(b)).then_with(|| cmp_name(&a.display, &b.display));
        b.dir.cmp(&a.dir).then(if desc { by.reverse() } else { by })
    });
}

fn drives() -> Vec<Entry> {
    let mask = unsafe { windows::Win32::Storage::FileSystem::GetLogicalDrives() };
    (0..26u8)
        .filter(|i| mask & (1 << i) != 0)
        .map(|i| {
            let name = format!("{}:\\", (b'A' + i) as char);
            // 「ローカル ディスク (C:)」等。取れなければドライブ文字のまま
            let display = crate::shell::display_name(&name).unwrap_or_else(|| name.clone());
            Entry { name, display, dir: true, size: 0, mtime: 0, hidden: false }
        })
        .collect()
}

/// "2026/12/02 21:54" 形式（ローカル時刻）
pub fn format_time(ft: u64) -> String {
    if ft == 0 {
        return String::new();
    }
    unsafe {
        let f = FILETIME { dwLowDateTime: ft as u32, dwHighDateTime: (ft >> 32) as u32 };
        let mut utc = SYSTEMTIME::default();
        let mut local = SYSTEMTIME::default();
        if FileTimeToSystemTime(&f, &mut utc).is_err() || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
        {
            return String::new();
        }
        format!("{:04}/{:02}/{:02} {:02}:{:02}", local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute)
    }
}

/// エクスプローラーと同じく KB 単位（切り上げ、3 桁区切り）
pub fn format_size(e: &Entry) -> String {
    if e.dir {
        return String::new();
    }
    let kb = e.size.div_ceil(1024).to_string();
    let mut out = String::new();
    for (i, c) in kb.chars().enumerate() {
        if i > 0 && (kb.len() - i) % 3 == 0 {
            out.push(',');
        }
        out.push(c);
    }
    out + " KB"
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(name: &str, dir: bool, size: u64, mtime: u64) -> Entry {
        Entry { name: name.into(), display: name.into(), dir, size, mtime, hidden: false }
    }

    fn names(v: &[Entry]) -> Vec<&str> {
        v.iter().map(|x| x.name.as_str()).collect()
    }

    #[test]
    fn natural_order_with_folders_first() {
        let mut v = vec![e("a10.txt", false, 1, 1), e("a2.txt", false, 1, 1), e("z", true, 0, 0), e("B", true, 0, 0)];
        sort(&mut v, SortKey::Name, false);
        assert_eq!(names(&v), ["B", "z", "a2.txt", "a10.txt"]);
        sort(&mut v, SortKey::Name, true);
        assert_eq!(names(&v), ["z", "B", "a10.txt", "a2.txt"]);
    }

    #[test]
    fn size_and_date_keep_folders_first() {
        let mut v = vec![e("big", false, 900, 1), e("small", false, 10, 3), e("d", true, 0, 2)];
        sort(&mut v, SortKey::Size, true);
        assert_eq!(names(&v), ["d", "big", "small"]);
        sort(&mut v, SortKey::Date, false);
        assert_eq!(names(&v), ["d", "big", "small"]);
    }

    #[test]
    fn hidden_view_rules() {
        let v = HiddenView { show_hidden: true, show_super_hidden: false };
        assert!(v.shows(0));
        assert!(v.shows(FILE_ATTRIBUTE_HIDDEN));
        assert!(!v.shows(FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM));
        assert!(v.shows(FILE_ATTRIBUTE_SYSTEM));
        let v = HiddenView { show_hidden: false, show_super_hidden: false };
        assert!(!v.shows(FILE_ATTRIBUTE_HIDDEN));
    }
}
