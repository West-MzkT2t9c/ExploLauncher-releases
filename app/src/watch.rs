//! 表示中フォルダの変更監視。変更があれば、少し待ってからメインスレッドで一覧を取り直させる。
//! ペイン（枠の番号）ごとに 1 つ監視する。監視先を変えるときは世代番号を進め、古い監視スレッドは自分で終わる。

use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use windows::core::HSTRING;
use windows::Win32::Foundation::WAIT_OBJECT_0;
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification, FILE_NOTIFY_CHANGE_DIR_NAME,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE, FILE_NOTIFY_CHANGE_SIZE,
};
use windows::Win32::System::Threading::WaitForSingleObject;

/// 監視できる枠の数（ペインの最大数）
pub const SLOTS: usize = 4;

static GENERATION: [AtomicU64; SLOTS] = [const { AtomicU64::new(0) }; SLOTS];

/// 枠 slot で dir の監視を始める（その枠の前の監視は止まる。dir が空なら止めるだけ）。
/// 変更があれば on_change(slot, dir) をメインスレッドで呼ぶ
pub fn watch(slot: usize, dir: &str, on_change: fn(usize, String)) {
    let Some(g) = GENERATION.get(slot) else { return };
    let gen = g.fetch_add(1, Ordering::SeqCst) + 1;
    if dir.is_empty() {
        return;
    }
    let dir = dir.to_string();
    std::thread::spawn(move || unsafe {
        let Ok(h) = FindFirstChangeNotificationW(
            &HSTRING::from(dir.as_str()),
            false,
            FILE_NOTIFY_CHANGE_FILE_NAME
                | FILE_NOTIFY_CHANGE_DIR_NAME
                | FILE_NOTIFY_CHANGE_SIZE
                | FILE_NOTIFY_CHANGE_LAST_WRITE,
        ) else {
            return;
        };
        while g.load(Ordering::SeqCst) == gen {
            if WaitForSingleObject(h, 300) != WAIT_OBJECT_0 {
                continue;
            }
            // コピー中などは通知が続くので、落ち着くまで待ってからまとめて 1 回取り直す
            loop {
                let _ = FindNextChangeNotification(h);
                if WaitForSingleObject(h, 250) != WAIT_OBJECT_0 {
                    break;
                }
            }
            if g.load(Ordering::SeqCst) != gen {
                break;
            }
            let d = dir.clone();
            let _ = slint::invoke_from_event_loop(move || on_change(slot, d));
            std::thread::sleep(Duration::from_millis(50));
        }
        let _ = FindCloseChangeNotification(h);
    });
}
