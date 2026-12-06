fn main() {
    slint_build::compile("ui/app.slint").expect("slint compile");

    // exe のアイコンとバージョン情報（エクスプローラー・ショートカット・通知の送り主の名前に使われる）。
    // 説明（FileDescription）は通知の送り主の名前になるので、Cargo.toml の長い説明ではなくアプリ名にする
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        println!("cargo:rerun-if-changed=assets/icon.ico");
        let mut res = winresource::WindowsResource::new();
        res.set_icon("assets/icon.ico");
        res.set("FileDescription", "ExploLauncher");
        res.set("ProductName", "ExploLauncher");
        res.set("OriginalFilename", "ExploLauncher.exe");
        res.set("InternalName", "ExploLauncher");
        res.compile().expect("windows resource");
    }
}
