//! アップデート（#25）。配布用の公開リポジトリ（ExploLauncher-releases）の最新のリリースを調べ、
//! 新しい版があれば知らせる。「更新」を押したときだけ、インストーラーをダウンロードして SHA-256 を照合し、
//! 画面を出さずに実行する（インストーラーが常駐中のこのアプリを `--quit` で終了させ、上書きしたあと起動し直す）。
//!
//! - 通信は WinHTTP（OS のプロキシ設定に従う）。調べるのと落とすのは別のスレッドで行い、結果はメインスレッドへ返す
//! - リリースには `ExploLauncher-<版>-setup.exe` と `ExploLauncher-<版>-setup.exe.sha256` を載せる（`tools/release.ps1`）
//! - インストーラーで入れたものでなければ（exe の隣に unins000.exe が無い）、更新はリリースのページを開くだけにする
//! - 試験用に、環境変数 `EXPLOLAUNCHER_UPDATE_URL` で調べる先（`releases/latest` と同じ形の JSON）を差し替えられる

use std::cell::{Cell, RefCell};

const LATEST_URL: &str = "https://api.github.com/repos/West-MzkT2t9c/ExploLauncher-releases/releases/latest";
const CURRENT: &str = env!("CARGO_PKG_VERSION");

#[derive(Clone, Debug)]
pub struct Release {
    pub version: String,
    /// リリースのページ
    page: String,
    installer_name: String,
    installer_url: String,
    sha_url: String,
}

thread_local! {
    static LATEST: RefCell<Option<Release>> = const { RefCell::new(None) };
    static BUSY: Cell<bool> = const { Cell::new(false) };
}

/// 前回の更新で落としたインストーラーを消す（起動時。インストーラーがまだ動いていて消せなければ次の起動で）
pub fn cleanup() {
    let _ = std::fs::remove_dir_all(download_dir());
}

fn download_dir() -> std::path::PathBuf {
    std::env::temp_dir().join("ExploLauncher-update")
}

/// 新しい版があるか調べる。manual は「更新を確認」のボタンから（失敗も画面に出す）。起動時は失敗を黙っておく
pub fn check(manual: bool) {
    if BUSY.with(|b| b.replace(true)) {
        return;
    }
    if manual {
        crate::app::set_update_state("確認しています…", "", true);
    }
    std::thread::spawn(move || {
        let result = fetch_latest();
        let _ = slint::invoke_from_event_loop(move || checked(result, manual));
    });
}

fn checked(result: Result<Release, String>, manual: bool) {
    BUSY.with(|b| b.set(false));
    match result {
        Ok(rel) if is_newer(&rel.version, CURRENT) => {
            let v = rel.version.clone();
            LATEST.with(|l| *l.borrow_mut() = Some(rel));
            crate::app::set_update_state(&format!("新しい版 {v} があります"), &v, false);
            if !manual {
                crate::toast::update_available(&v);
            }
        }
        Ok(_) => {
            LATEST.with(|l| *l.borrow_mut() = None);
            crate::app::set_update_state(if manual { "最新の版です" } else { "" }, "", false);
        }
        Err(e) => crate::app::set_update_state(if manual { &e } else { "" }, "", false),
    }
}

/// 「更新」: ダウンロードして照合し、インストーラーを実行する（インストール版でなければリリースのページを開く）
pub fn apply() {
    let Some(rel) = LATEST.with(|l| l.borrow().clone()) else { return };
    if !installed() {
        let _ = crate::shell::open_path(0, &rel.page);
        crate::app::set_update_state("インストーラーで入れたものではないため、リリースのページを開きました", &rel.version, false);
        return;
    }
    if BUSY.with(|b| b.replace(true)) {
        return;
    }
    crate::app::set_update_state("ダウンロードしています…", &rel.version, true);
    std::thread::spawn(move || {
        let result = download(&rel);
        let _ = slint::invoke_from_event_loop(move || downloaded(result, rel));
    });
}

fn downloaded(result: Result<std::path::PathBuf, String>, rel: Release) {
    BUSY.with(|b| b.set(false));
    let path = match result {
        Ok(p) => p,
        Err(e) => {
            crate::app::set_update_state(&format!("更新できませんでした: {e}"), &rel.version, false);
            return;
        }
    };
    // /UPDATE=1 で、インストーラーは画面を出さずに入れたあとアプリを起動し直す（ExploLauncher.iss の IsUpdate）
    match std::process::Command::new(&path).args(["/SILENT", "/SUPPRESSMSGBOXES", "/NORESTART", "/UPDATE=1"]).spawn() {
        Ok(_) => crate::app::set_update_state("インストーラーを起動しました。終わるとアプリが起動し直します", &rel.version, true),
        Err(e) => crate::app::set_update_state(&format!("インストーラーを起動できませんでした: {e}"), &rel.version, false),
    }
}

/// インストーラーで入れたものか（exe の隣にアンインストーラーがある）
fn installed() -> bool {
    std::env::current_exe().ok().and_then(|p| p.parent().map(|d| d.join("unins000.exe").is_file())).unwrap_or(false)
}

// ------------------------------------------------------------ 版の比べ方・リリースの読み取り

/// "1.2.3" の形の版を比べる（先頭の v は無視。数でない部分は 0）
fn is_newer(latest: &str, current: &str) -> bool {
    let parse = |s: &str| -> Vec<u64> { s.trim().trim_start_matches(['v', 'V']).split('.').map(|p| p.trim().parse().unwrap_or(0)).collect() };
    let (a, b) = (parse(latest), parse(current));
    for i in 0..a.len().max(b.len()) {
        let (x, y) = (a.get(i).copied().unwrap_or(0), b.get(i).copied().unwrap_or(0));
        if x != y {
            return x > y;
        }
    }
    false
}

/// GitHub の `releases/latest` の JSON から、版・インストーラー・ハッシュの場所を取り出す
fn parse_release(json: &[u8]) -> Result<Release, String> {
    let v: serde_json::Value = serde_json::from_slice(json).map_err(|e| format!("リリースの情報を読めませんでした（{e}）"))?;
    let tag = v["tag_name"].as_str().ok_or("リリースの情報に版がありません")?;
    let version = tag.trim_start_matches(['v', 'V']).to_string();
    let assets = v["assets"].as_array().cloned().unwrap_or_default();
    let find = |suffix: &str| -> Option<(String, String)> {
        assets.iter().find_map(|a| {
            let name = a["name"].as_str()?;
            let url = a["browser_download_url"].as_str()?;
            name.to_ascii_lowercase().ends_with(suffix).then(|| (name.to_string(), url.to_string()))
        })
    };
    let (installer_name, installer_url) = find("-setup.exe").ok_or("リリースにインストーラーがありません")?;
    let (_, sha_url) = find("-setup.exe.sha256").ok_or("リリースにハッシュ（.sha256）がありません")?;
    Ok(Release { version, page: v["html_url"].as_str().unwrap_or_default().to_string(), installer_name, installer_url, sha_url })
}

fn fetch_latest() -> Result<Release, String> {
    let url = std::env::var("EXPLOLAUNCHER_UPDATE_URL").unwrap_or_else(|_| LATEST_URL.to_string());
    let body = http_get(&url).map_err(|e| format!("更新を確認できませんでした: {e}"))?;
    parse_release(&body)
}

/// ハッシュのファイルの先頭の 64 桁の 16 進（`sha256sum` の形にも合う）
fn parse_sha(text: &str) -> Option<String> {
    let h = text.split_whitespace().next()?.to_ascii_lowercase();
    (h.len() == 64 && h.chars().all(|c| c.is_ascii_hexdigit())).then_some(h)
}

/// インストーラーを %TEMP%\ExploLauncher-update に落とし、SHA-256 を照合する
fn download(rel: &Release) -> Result<std::path::PathBuf, String> {
    use sha2::{Digest, Sha256};
    let sha_text = http_get(&rel.sha_url).map_err(|e| format!("ハッシュを取得できませんでした: {e}"))?;
    let expected = parse_sha(&String::from_utf8_lossy(&sha_text)).ok_or("ハッシュの形が正しくありません")?;
    let data = http_get(&rel.installer_url).map_err(|e| format!("インストーラーを取得できませんでした: {e}"))?;
    let actual: String = Sha256::digest(&data).iter().map(|b| format!("{b:02x}")).collect();
    if actual != expected {
        return Err("ダウンロードしたインストーラーのハッシュが一致しません".into());
    }
    let dir = download_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    // 名前はリリースのもの（パスの区切りは入れない）
    let name: String = rel.installer_name.chars().filter(|c| !matches!(c, '\\' | '/' | ':')).collect();
    let path = dir.join(name);
    std::fs::write(&path, &data).map_err(|e| format!("インストーラーを保存できませんでした: {e}"))?;
    Ok(path)
}

// ------------------------------------------------------------ WinHTTP

/// GET して本文を返す（リダイレクトは WinHTTP が追う。200 以外は失敗）
fn http_get(url: &str) -> Result<Vec<u8>, String> {
    use windows::core::{w, PCWSTR, PWSTR};
    use windows::Win32::Networking::WinHttp::*;

    struct Handle(*mut core::ffi::c_void);
    impl Drop for Handle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    let _ = WinHttpCloseHandle(self.0);
                }
            }
        }
    }
    let wide: Vec<u16> = url.encode_utf16().collect();
    let mut host = vec![0u16; 256];
    let mut path = vec![0u16; 4096];
    let mut uc = URL_COMPONENTS {
        dwStructSize: std::mem::size_of::<URL_COMPONENTS>() as u32,
        lpszHostName: PWSTR(host.as_mut_ptr()),
        dwHostNameLength: host.len() as u32,
        lpszUrlPath: PWSTR(path.as_mut_ptr()),
        dwUrlPathLength: path.len() as u32,
        dwSchemeLength: 1,
        dwExtraInfoLength: 1,
        ..Default::default()
    };
    unsafe {
        WinHttpCrackUrl(&wide, 0, &mut uc).map_err(|e| format!("URL が正しくありません（{e}）"))?;
        // 経路の後ろの ?… も付ける
        let mut object: Vec<u16> = path[..uc.dwUrlPathLength as usize].to_vec();
        if !uc.lpszExtraInfo.is_null() && uc.dwExtraInfoLength > 0 {
            object.extend_from_slice(std::slice::from_raw_parts(uc.lpszExtraInfo.0, uc.dwExtraInfoLength as usize));
        }
        object.push(0);
        host.truncate(uc.dwHostNameLength as usize);
        host.push(0);
        let secure = uc.nScheme == WINHTTP_INTERNET_SCHEME_HTTPS;

        let session = Handle(WinHttpOpen(w!("ExploLauncher-Updater"), WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0));
        if session.0.is_null() {
            return Err(windows::core::Error::from_thread().message());
        }
        let _ = WinHttpSetTimeouts(session.0, 15_000, 15_000, 30_000, 60_000);
        let connect = Handle(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), uc.nPort, 0));
        if connect.0.is_null() {
            return Err(windows::core::Error::from_thread().message());
        }
        let flags = if secure { WINHTTP_FLAG_SECURE } else { WINHTTP_OPEN_REQUEST_FLAGS(0) };
        let request = Handle(WinHttpOpenRequest(connect.0, w!("GET"), PCWSTR(object.as_ptr()), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), flags));
        if request.0.is_null() {
            return Err(windows::core::Error::from_thread().message());
        }
        let headers: Vec<u16> = "Accept: application/vnd.github+json, application/octet-stream, */*\r\n".encode_utf16().collect();
        let _ = WinHttpAddRequestHeaders(request.0, &headers, WINHTTP_ADDREQ_FLAG_ADD);
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|e| e.message())?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|e| e.message())?;
        let mut status = 0u32;
        let mut len = std::mem::size_of::<u32>() as u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            PCWSTR::null(),
            Some(&mut status as *mut u32 as *mut _),
            &mut len,
            std::ptr::null_mut(),
        )
        .map_err(|e| e.message())?;
        if status != 200 {
            return Err(if status == 404 { "リリースが見つかりません（HTTP 404）".into() } else { format!("HTTP {status}") });
        }
        let mut body = Vec::new();
        loop {
            let mut avail = 0u32;
            WinHttpQueryDataAvailable(request.0, &mut avail).map_err(|e| e.message())?;
            if avail == 0 {
                break;
            }
            let start = body.len();
            body.resize(start + avail as usize, 0);
            let mut read = 0u32;
            WinHttpReadData(request.0, body[start..].as_mut_ptr() as *mut _, avail, &mut read).map_err(|e| e.message())?;
            body.truncate(start + read as usize);
            // 配布物はせいぜい数十 MB。それを大きく超えるものは受け取らない
            if body.len() > 200 * 1024 * 1024 {
                return Err("受け取るデータが大きすぎます".into());
            }
        }
        Ok(body)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compares_versions() {
        assert!(is_newer("1.0.1", "1.0.0"));
        assert!(is_newer("v1.1.0", "1.0.9"));
        assert!(is_newer("2.0", "1.9.9"));
        assert!(!is_newer("1.0.0", "1.0.0"));
        assert!(!is_newer("v1.0.0", "1.0.1"));
        assert!(!is_newer("1.0", "1.0.0"));
    }

    #[test]
    fn reads_release_json() {
        let json = br#"{
            "tag_name": "v1.0.2",
            "html_url": "https://github.com/o/r/releases/tag/v1.0.2",
            "assets": [
                { "name": "ExploLauncher-1.0.2-setup.exe.sha256", "browser_download_url": "https://x/sha" },
                { "name": "ExploLauncher-1.0.2-setup.exe", "browser_download_url": "https://x/exe" }
            ]
        }"#;
        let r = parse_release(json).unwrap();
        assert_eq!(r.version, "1.0.2");
        assert_eq!(r.installer_url, "https://x/exe");
        assert_eq!(r.sha_url, "https://x/sha");
        assert_eq!(r.installer_name, "ExploLauncher-1.0.2-setup.exe");
        assert!(parse_release(br#"{ "tag_name": "v1", "assets": [] }"#).is_err());
    }

    #[test]
    fn reads_sha_file() {
        let h = "a".repeat(64);
        assert_eq!(parse_sha(&format!("{h}  ExploLauncher-1.0.2-setup.exe\n")), Some(h.clone()));
        assert_eq!(parse_sha(&h.to_uppercase()), Some(h));
        assert_eq!(parse_sha("xyz"), None);
    }
}
