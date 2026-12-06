//! ファイル操作（コピー・移動・削除・名前の変更・新しいフォルダー・ショートカット作成）と、元に戻す／やり直しの記録。
//! 操作は IFileOperation で行う（進捗・上書き確認・権限の確認は OS 標準のもの）。画面を止めないよう別スレッドで動かし、
//! 結果はメインスレッドへ返す。
//!
//! 元に戻すはアプリで持つ（エクスプローラーの元に戻すとは別）。操作の結果から「起きたこと」（Record）を作り、
//! 元に戻すときはその逆の操作を実行する。逆の操作の結果もまた Record になり、それがやり直しの記録になる
//! （コピーの取り消し＝できた項目をごみ箱へ → やり直し＝ごみ箱から元に戻す、のように対称に扱う）

use crate::shell;
use std::cell::RefCell;
use windows::core::{Interface, HRESULT, HSTRING, PCWSTR};
use windows::Win32::Foundation::ERROR_CANCELLED;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CoTaskMemFree, IPersistFile, CLSCTX_ALL, COINIT_APARTMENTTHREADED};
use windows::Win32::UI::Shell::{
    FileOperation, IFileOperation, IFileOperationProgressSink, IFileOperationProgressSink_Impl, IShellItem,
    IShellLinkW, SHCreateItemFromParsingName, ShellLink, FILEOPERATION_FLAGS, FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO,
    FOF_NOCONFIRMMKDIR, FOF_RENAMEONCOLLISION, SIGDN, SIGDN_DESKTOPABSOLUTEPARSING, SIGDN_FILESYSPATH,
};
use windows_core::{implement, ComObject, Ref};

const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;

/// 実行する操作
#[derive(Clone, Debug)]
pub enum Op {
    Copy { paths: Vec<String>, dest: String },
    Move { paths: Vec<String>, dest: String },
    Link { paths: Vec<String>, dest: String },
    /// permanent が false ならごみ箱へ
    Delete { paths: Vec<String>, permanent: bool },
    Rename { path: String, name: String },
    NewFolder { dir: String },
    /// (今の場所, 戻す先のフルパス) の組で移動する（移動の取り消し）
    MoveTo { pairs: Vec<(String, String)> },
    /// ごみ箱の項目（シェルの解析名）を元の場所へ戻す。(ごみ箱の項目, 元のフルパス)
    Restore { items: Vec<(String, String)> },
}

/// 操作で起きたこと（元に戻す／やり直しの単位）
#[derive(Clone, Debug, PartialEq)]
pub enum Record {
    /// 項目ができた（コピー・新しいフォルダー・ショートカット・ごみ箱からの復元）
    Created(Vec<String>),
    /// (元のパス, 新しいパス)
    Moved(Vec<(String, String)>),
    Renamed { from: String, to: String },
    /// (元のパス, ごみ箱の項目の解析名)
    Deleted(Vec<(String, String)>),
}

impl Record {
    /// この記録を取り消す操作
    pub fn inverse(&self) -> Op {
        match self {
            Record::Created(paths) => Op::Delete { paths: paths.clone(), permanent: false },
            Record::Moved(pairs) => Op::MoveTo { pairs: pairs.iter().map(|(from, to)| (to.clone(), from.clone())).collect() },
            Record::Renamed { from, to } => Op::Rename { path: to.clone(), name: file_name(from) },
            Record::Deleted(items) => Op::Restore { items: items.iter().map(|(orig, bin)| (bin.clone(), orig.clone())).collect() },
        }
    }

    /// 操作の後に選び直す項目（この記録でできた・移った先の項目）
    pub fn results(&self) -> Vec<String> {
        match self {
            Record::Created(p) => p.clone(),
            Record::Moved(pairs) => pairs.iter().map(|(_, to)| to.clone()).collect(),
            Record::Renamed { to, .. } => vec![to.clone()],
            Record::Deleted(_) => Vec::new(),
        }
    }

    /// 元に戻すの説明（ステータス欄に出す）
    pub fn describe(&self) -> String {
        match self {
            Record::Created(p) => format!("{} 個の項目の作成", p.len()),
            Record::Moved(p) => format!("{} 個の項目の移動", p.len()),
            Record::Renamed { from, to } => format!("名前の変更（{} → {}）", file_name(from), file_name(to)),
            Record::Deleted(p) => format!("{} 個の項目の削除", p.len()),
        }
    }
}

/// 操作の結果
#[derive(Debug, Default)]
pub struct Outcome {
    /// 元に戻すの記録（何も起きなかった、または完全に削除したときは None）
    pub record: Option<Record>,
    /// 失敗の内容（取り消し・一部の失敗は含まない）
    pub error: Option<String>,
}

pub fn file_name(path: &str) -> String {
    path.trim_end_matches('\\').rsplit('\\').next().unwrap_or(path).to_string()
}

pub fn parent(path: &str) -> String {
    let t = path.trim_end_matches('\\');
    match t.rfind('\\') {
        Some(i) if i <= 2 && t.as_bytes().get(1) == Some(&b':') => t[..=i].to_string(),
        Some(i) => t[..i].to_string(),
        None => String::new(),
    }
}

fn same_dir(a: &str, b: &str) -> bool {
    a.trim_end_matches('\\').eq_ignore_ascii_case(b.trim_end_matches('\\'))
}

// ---------------------------------------------------------------- 進捗の受け取り（結果を集める）

#[derive(Default)]
struct Collected {
    created: Vec<String>,
    moved: Vec<(String, String)>,
    renamed: Option<(String, String)>,
    deleted: Vec<(String, String)>,
}

#[implement(IFileOperationProgressSink)]
struct Sink {
    got: RefCell<Collected>,
}

fn name_of(item: &IShellItem, kind: SIGDN) -> Option<String> {
    unsafe {
        let p = item.GetDisplayName(kind).ok()?;
        let s = p.to_string().ok();
        CoTaskMemFree(Some(p.0 as *const _));
        s
    }
}

fn path_of(item: &Ref<IShellItem>) -> Option<String> {
    item.as_ref().and_then(|i| name_of(i, SIGDN_FILESYSPATH))
}

impl IFileOperationProgressSink_Impl for Sink_Impl {
    fn StartOperations(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hr: HRESULT) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(&self, _f: u32, _item: Ref<IShellItem>, _name: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _f: u32,
        item: Ref<IShellItem>,
        _name: &PCWSTR,
        hr: HRESULT,
        created: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        if hr.is_ok() {
            if let (Some(from), Some(to)) = (path_of(&item), path_of(&created)) {
                self.got.borrow_mut().renamed = Some((from, to));
            }
        }
        Ok(())
    }
    fn PreMoveItem(&self, _f: u32, _i: Ref<IShellItem>, _d: Ref<IShellItem>, _n: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _f: u32,
        item: Ref<IShellItem>,
        _dest: Ref<IShellItem>,
        _name: &PCWSTR,
        hr: HRESULT,
        created: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        if hr.is_ok() {
            // ごみ箱から戻すときの元はファイルシステムのパスを持たないことがあるので、解析名で控える
            let from = path_of(&item).or_else(|| item.as_ref().and_then(|i| name_of(i, SIGDN_DESKTOPABSOLUTEPARSING)));
            if let (Some(from), Some(to)) = (from, path_of(&created)) {
                self.got.borrow_mut().moved.push((from, to));
            }
        }
        Ok(())
    }
    fn PreCopyItem(&self, _f: u32, _i: Ref<IShellItem>, _d: Ref<IShellItem>, _n: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _f: u32,
        _item: Ref<IShellItem>,
        _dest: Ref<IShellItem>,
        _name: &PCWSTR,
        hr: HRESULT,
        created: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        if hr.is_ok() {
            if let Some(to) = path_of(&created) {
                self.got.borrow_mut().created.push(to);
            }
        }
        Ok(())
    }
    fn PreDeleteItem(&self, _f: u32, _i: Ref<IShellItem>) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _f: u32,
        item: Ref<IShellItem>,
        hr: HRESULT,
        created: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        // created はごみ箱に入った項目（完全に削除したときは無い）
        if hr.is_ok() {
            if let (Some(orig), Some(bin)) =
                (path_of(&item), created.as_ref().and_then(|c| name_of(c, SIGDN_DESKTOPABSOLUTEPARSING)))
            {
                self.got.borrow_mut().deleted.push((orig, bin));
            }
        }
        Ok(())
    }
    fn PreNewItem(&self, _f: u32, _d: Ref<IShellItem>, _n: &PCWSTR) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _f: u32,
        _dest: Ref<IShellItem>,
        _name: &PCWSTR,
        _template: &PCWSTR,
        _attrs: u32,
        hr: HRESULT,
        created: Ref<IShellItem>,
    ) -> windows_core::Result<()> {
        if hr.is_ok() {
            if let Some(p) = path_of(&created) {
                self.got.borrow_mut().created.push(p);
            }
        }
        Ok(())
    }
    fn UpdateProgress(&self, _total: u32, _done: u32) -> windows_core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
}

// ---------------------------------------------------------------- 実行

fn item(path: &str) -> Result<IShellItem, String> {
    unsafe { SHCreateItemFromParsingName(&HSTRING::from(path), None).map_err(|e| format!("{path}: {}", e.message())) }
}

/// ごみ箱フォルダーの中から、中身のファイルのパス（$R…）が一致する項目を探す
fn bin_items<'a>(paths: impl Iterator<Item = &'a str>) -> std::collections::HashMap<String, IShellItem> {
    use windows::Win32::UI::Shell::{BHID_EnumItems, FOLDERID_RecycleBinFolder, IEnumShellItems, SHGetKnownFolderItem, KF_FLAG_DEFAULT};
    let want: std::collections::HashSet<String> = paths.map(str::to_lowercase).collect();
    let mut out = std::collections::HashMap::new();
    unsafe {
        let Ok(bin) = SHGetKnownFolderItem::<IShellItem>(&FOLDERID_RecycleBinFolder, KF_FLAG_DEFAULT, None) else { return out };
        let Ok(items) = bin.BindToHandler::<_, IEnumShellItems>(None, &BHID_EnumItems) else { return out };
        loop {
            let mut got = [None];
            if items.Next(&mut got, None).is_err() {
                break;
            }
            let Some(i) = got[0].take() else { break };
            if let Some(p) = name_of(&i, SIGDN_FILESYSPATH) {
                if want.contains(&p.to_lowercase()) {
                    out.insert(p.to_lowercase(), i);
                    if out.len() == want.len() {
                        break;
                    }
                }
            }
        }
    }
    out
}

/// ごみ箱から元の場所へ戻す。ごみ箱の右クリックメニューの「元に戻す」（undelete）を使う
/// （中身のファイル $R… を移動するだけだと、ごみ箱の管理情報 $I… が残って一覧に壊れた項目が出る。実測）
fn restore(owner: isize, items: &[(String, String)]) -> Outcome {
    use windows::Win32::UI::Shell::{BHID_SFUIObject, IContextMenu, CMF_NORMAL, CMINVOKECOMMANDINFO};
    use windows::Win32::UI::WindowsAndMessaging::{CreatePopupMenu, DestroyMenu, SW_SHOWNORMAL};
    let found = bin_items(items.iter().map(|(bin, _)| bin.as_str()));
    let mut restored = Vec::new();
    let mut error = None;
    for (bin, orig) in items {
        // 元の場所に同じ名前の項目があると、戻したかどうかを見分けられない（「スキップ」でも既存の項目を戻したと
        // 記録してしまう）。戻さずに知らせる
        if std::path::Path::new(orig).exists() {
            error = Some(format!("{orig}: 元の場所に同じ名前の項目があるため戻せません"));
            continue;
        }
        let Some(src) = found.get(&bin.to_lowercase()) else {
            error = Some(format!("{orig}: ごみ箱に見つかりません"));
            continue;
        };
        let r: windows_core::Result<()> = unsafe {
            (|| {
                let cm: IContextMenu = src.BindToHandler(None, &BHID_SFUIObject)?;
                let menu = CreatePopupMenu()?;
                let q = cm.QueryContextMenu(menu, 0, 1, 0x7FFF, CMF_NORMAL).ok();
                let info = CMINVOKECOMMANDINFO {
                    cbSize: std::mem::size_of::<CMINVOKECOMMANDINFO>() as u32,
                    hwnd: windows::Win32::Foundation::HWND(owner as *mut _),
                    lpVerb: windows::core::s!("undelete"),
                    nShow: SW_SHOWNORMAL.0,
                    ..Default::default()
                };
                let r = q.and_then(|_| cm.InvokeCommand(&info));
                let _ = DestroyMenu(menu);
                r
            })()
        };
        match r {
            Ok(()) if std::path::Path::new(orig).exists() => restored.push(orig.clone()),
            Ok(()) => error = Some(format!("{orig}: 元に戻せませんでした")),
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => {}
            Err(e) => error = Some(format!("{orig}: {}", e.message())),
        }
    }
    Outcome { record: (!restored.is_empty()).then_some(Record::Created(restored)), error }
}

/// 操作に関わるフォルダー（終わったらシェルへ変更を知らせる）
fn touched_dirs(op: &Op) -> Vec<String> {
    let mut dirs: Vec<String> = match op {
        Op::Copy { paths, dest } | Op::Move { paths, dest } | Op::Link { paths, dest } => {
            paths.iter().map(|p| parent(p)).chain([dest.clone()]).collect()
        }
        Op::Delete { paths, .. } => paths.iter().map(|p| parent(p)).collect(),
        Op::Rename { path, .. } => vec![parent(path)],
        Op::NewFolder { dir } => vec![dir.clone()],
        Op::MoveTo { pairs } => pairs.iter().flat_map(|(a, b)| [parent(a), parent(b)]).collect(),
        Op::Restore { items } => items.iter().map(|(_, orig)| parent(orig)).collect(),
    };
    dirs.retain(|d| !d.is_empty());
    dirs
}

/// ショートカット（.lnk）を作る。IFileOperation ではなく IShellLink で作る
fn make_links(paths: &[String], dest: &str) -> Outcome {
    let mut created = Vec::new();
    let mut error = None;
    for p in paths {
        let path = std::path::Path::new(p);
        let base = path
            .file_stem()
            .or_else(|| path.file_name())
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| p.trim_end_matches(['\\', ':']).to_string());
        let mut lnk = std::path::Path::new(dest).join(format!("{base} - ショートカット.lnk"));
        let mut n = 2;
        while lnk.exists() {
            lnk = std::path::Path::new(dest).join(format!("{base} - ショートカット ({n}).lnk"));
            n += 1;
        }
        let r: windows_core::Result<()> = unsafe {
            (|| {
                let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_ALL)?;
                link.SetPath(&HSTRING::from(p.as_str()))?;
                let file: IPersistFile = link.cast()?;
                file.Save(&HSTRING::from(lnk.as_os_str()), true)
            })()
        };
        match r {
            Ok(()) => created.push(lnk.to_string_lossy().into_owned()),
            Err(e) => {
                error = Some(format!("{p}: {}", e.message()));
                break;
            }
        }
    }
    Outcome { record: (!created.is_empty()).then_some(Record::Created(created)), error }
}

/// 操作を実行する（COM を初期化したスレッドで呼ぶ）
pub fn perform(owner: isize, op: &Op) -> Outcome {
    match op {
        Op::Link { paths, dest } => return make_links(paths, dest),
        Op::Restore { items } => return restore(owner, items),
        _ => {}
    }
    let sink = ComObject::new(Sink { got: RefCell::new(Collected::default()) });
    let result: Result<(), String> = (|| unsafe {
        let fo: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_ALL).map_err(|e| e.message())?;
        let mut flags: FILEOPERATION_FLAGS = FOF_ALLOWUNDO | FOF_NOCONFIRMMKDIR;
        match op {
            // 同じフォルダーへのコピーは「◯◯ - コピー」にする（エクスプローラーと同じ）。新しいフォルダーも番号を付ける
            Op::Copy { paths, dest } if paths.iter().any(|p| same_dir(&parent(p), dest)) => flags |= FOF_RENAMEONCOLLISION,
            Op::NewFolder { .. } => flags |= FOF_RENAMEONCOLLISION,
            Op::Delete { permanent: false, .. } => flags |= FOFX_RECYCLEONDELETE,
            // 完全に削除するときは元に戻せないので、OS の確認を出す（FOF_ALLOWUNDO を付けない）
            Op::Delete { permanent: true, .. } => flags = FOF_NOCONFIRMMKDIR,
            _ => {}
        }
        fo.SetOperationFlags(flags).map_err(|e| e.message())?;
        let _ = fo.SetOwnerWindow(windows::Win32::Foundation::HWND(owner as *mut _));
        let sink_if: IFileOperationProgressSink = sink.to_interface();
        let cookie = fo.Advise(&sink_if).ok();
        match op {
            Op::Copy { paths, dest } | Op::Move { paths, dest } => {
                let d = item(dest)?;
                for p in paths {
                    let i = item(p)?;
                    if matches!(op, Op::Copy { .. }) {
                        fo.CopyItem(&i, &d, PCWSTR::null(), None)
                    } else {
                        fo.MoveItem(&i, &d, PCWSTR::null(), None)
                    }
                    .map_err(|e| format!("{p}: {}", e.message()))?;
                }
            }
            Op::Delete { paths, .. } => {
                for p in paths {
                    fo.DeleteItem(&item(p)?, None).map_err(|e| format!("{p}: {}", e.message()))?;
                }
            }
            Op::Rename { path, name } => {
                fo.RenameItem(&item(path)?, &HSTRING::from(name.as_str()), None).map_err(|e| e.message())?;
            }
            Op::NewFolder { dir } => {
                fo.NewItem(&item(dir)?, FILE_ATTRIBUTE_DIRECTORY, &HSTRING::from("新しいフォルダー"), PCWSTR::null(), None)
                    .map_err(|e| e.message())?;
            }
            Op::MoveTo { pairs } => {
                for (from, to) in pairs {
                    let name = HSTRING::from(file_name(to));
                    fo.MoveItem(&item(from)?, &item(&parent(to))?, &name, None)
                        .map_err(|e| format!("{from}: {}", e.message()))?;
                }
            }
            Op::Restore { .. } | Op::Link { .. } => unreachable!(),
        }
        let r = fo.PerformOperations();
        if let Some(c) = cookie {
            let _ = fo.Unadvise(c);
        }
        match r {
            Ok(()) => Ok(()),
            // 取り消し（進捗画面の「キャンセル」、確認で「いいえ」）は失敗として扱わない
            Err(e) if e.code() == ERROR_CANCELLED.to_hresult() => Ok(()),
            Err(e) => Err(e.message()),
        }
    })();
    let mut got = std::mem::take(&mut *sink.got.borrow_mut());
    // フォルダーごとのコピー・別ドライブへの移動・削除では、中の項目についても通知が来ることがある。
    // 操作した項目そのもの（行き先のフォルダーの直下にできたもの、指定した項目）だけを記録する
    let top = |p: &str| match op {
        Op::Copy { dest, .. } | Op::Move { dest, .. } => same_dir(&parent(p), dest),
        Op::NewFolder { dir } => same_dir(&parent(p), dir),
        Op::MoveTo { pairs } => pairs.iter().any(|(_, to)| same_dir(&parent(p), &parent(to))),
        Op::Delete { paths, .. } => paths.iter().any(|q| same_dir(q, p)),
        _ => true,
    };
    got.created.retain(|p| top(p));
    got.moved.retain(|(_, to)| top(to));
    got.deleted.retain(|(orig, _)| top(orig));
    let record = match op {
        Op::Copy { .. } | Op::NewFolder { .. } => (!got.created.is_empty()).then_some(Record::Created(got.created)),
        Op::Move { .. } | Op::MoveTo { .. } => (!got.moved.is_empty()).then_some(Record::Moved(got.moved)),
        Op::Rename { .. } => got.renamed.map(|(from, to)| Record::Renamed { from, to }),
        Op::Delete { permanent: false, .. } => (!got.deleted.is_empty()).then_some(Record::Deleted(got.deleted)),
        Op::Delete { permanent: true, .. } | Op::Link { .. } | Op::Restore { .. } => None,
    };
    Outcome { record, error: result.err() }
}

/// 別スレッドで実行し、終わったらメインスレッドで done を呼ぶ
pub fn spawn(owner: isize, op: Op, done: impl FnOnce(Outcome) + Send + 'static) {
    std::thread::spawn(move || {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let outcome = perform(owner, &op);
        // 開いているエクスプローラーにも確実に反映させる
        shell::notify_dirs_changed(&touched_dirs(&op));
        unsafe {
            windows::Win32::System::Com::CoUninitialize();
        }
        let _ = slint::invoke_from_event_loop(move || done(outcome));
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parent_and_name() {
        assert_eq!(parent(r"C:\a\b.txt"), r"C:\a");
        assert_eq!(parent(r"C:\a"), r"C:\");
        assert_eq!(parent(r"\\srv\share\x"), r"\\srv\share");
        assert_eq!(file_name(r"C:\a\b.txt"), "b.txt");
        assert_eq!(file_name(r"C:\a\"), "a");
    }

    /// 実際のファイルで操作と元に戻すを通しで確かめる（ごみ箱を使うので手動で実行する）
    /// cargo test --release -- --ignored real_operations
    #[test]
    #[ignore]
    fn real_operations() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        }
        let root = std::env::temp_dir().join(format!("explolauncher-optest-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), "a").unwrap();
        let dir = root.to_string_lossy().into_owned();
        let sub = root.join("sub").to_string_lossy().into_owned();
        let a = root.join("a.txt").to_string_lossy().into_owned();
        let undo = |r: &Record| {
            let out = perform(0, &r.inverse());
            assert!(out.error.is_none(), "{:?}", out.error);
            out.record.expect("inverse record")
        };

        // 同じフォルダーへのコピー →「a - コピー.txt」
        let out = perform(0, &Op::Copy { paths: vec![a.clone()], dest: dir.clone() });
        assert!(out.error.is_none(), "{:?}", out.error);
        let copied = out.record.unwrap();
        let Record::Created(c) = &copied else { panic!("{copied:?}") };
        assert_eq!(c.len(), 1);
        assert!(std::path::Path::new(&c[0]).exists());
        // 取り消し（ごみ箱へ）→ やり直し（ごみ箱から復元）
        let deleted = undo(&copied);
        assert!(matches!(deleted, Record::Deleted(_)), "{deleted:?}");
        assert!(!std::path::Path::new(&c[0]).exists());
        let Record::Deleted(d) = &deleted else { unreachable!() };
        assert_eq!(bin_items(std::iter::once(d[0].1.as_str())).len(), 1);
        let restored = undo(&deleted);
        // ごみ箱の一覧から消えている（管理情報 $I… はファイルとして残ることがあるが、一覧には出ない。実測）
        assert!(bin_items(std::iter::once(d[0].1.as_str())).is_empty());
        assert_eq!(restored, Record::Created(c.clone()));
        assert!(std::path::Path::new(&c[0]).exists());

        // 移動 → 戻す
        let out = perform(0, &Op::Move { paths: vec![a.clone()], dest: sub.clone() });
        let moved = out.record.unwrap();
        assert!(root.join("sub").join("a.txt").exists());
        let back = undo(&moved);
        assert!(matches!(back, Record::Moved(_)));
        assert!(root.join("a.txt").exists());

        // フォルダーのコピー（中の項目は記録しない）→ 戻す（ごみ箱へ）→ やり直し（ごみ箱から復元）
        std::fs::write(root.join("sub").join("in.txt"), "x").unwrap();
        let copied = perform(0, &Op::Copy { paths: vec![sub.clone()], dest: dir.clone() }).record.unwrap();
        assert_eq!(copied.results().len(), 1, "{copied:?}");
        let deleted = undo(&copied);
        let Record::Deleted(d) = &deleted else { panic!("{deleted:?}") };
        assert_eq!(d.len(), 1, "{deleted:?}");
        undo(&deleted);
        assert!(std::path::Path::new(&copied.results()[0]).join("in.txt").exists());

        // 名前の変更 → 戻す
        let out = perform(0, &Op::Rename { path: a.clone(), name: "b.txt".into() });
        let renamed = out.record.unwrap();
        assert!(root.join("b.txt").exists());
        undo(&renamed);
        assert!(root.join("a.txt").exists());

        // 新しいフォルダー（2 つ目は番号付き）
        let n1 = perform(0, &Op::NewFolder { dir: dir.clone() }).record.unwrap();
        let n2 = perform(0, &Op::NewFolder { dir: dir.clone() }).record.unwrap();
        assert_ne!(n1, n2);
        assert!(n1.results().iter().chain(n2.results().iter()).all(|p| std::path::Path::new(p).is_dir()));

        // 後片付け（完全に削除。確認が出ないようファイルシステムで消す）
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn inverse_is_symmetric() {
        let r = Record::Moved(vec![(r"C:\a\x".into(), r"C:\b\x".into())]);
        match r.inverse() {
            Op::MoveTo { pairs } => assert_eq!(pairs, vec![(r"C:\b\x".to_string(), r"C:\a\x".to_string())]),
            o => panic!("{o:?}"),
        }
        let r = Record::Renamed { from: r"C:\a\old.txt".into(), to: r"C:\a\new.txt".into() };
        match r.inverse() {
            Op::Rename { path, name } => {
                assert_eq!(path, r"C:\a\new.txt");
                assert_eq!(name, "old.txt");
            }
            o => panic!("{o:?}"),
        }
        let r = Record::Created(vec![r"C:\a\x".into()]);
        assert!(matches!(r.inverse(), Op::Delete { permanent: false, .. }));
    }
}
