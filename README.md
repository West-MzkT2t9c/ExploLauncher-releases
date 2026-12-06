# ExploLauncher

画面の端から引き出して使う、Windows 用のペイン型ファイラーです。Rust と [Slint](https://slint.dev/) で作っています。

- 画面の端にマウスを当てる、ホットキーを押す、タスクトレイのアイコンを押す、のどれかでパネルが出てきます。パネルの外をクリックすると引っ込みます
- 1 つのパネルに最大 4 つのペイン（フォルダーの一覧）を並べられます。ペインは単独のウィンドウとして切り離せます
- お気に入り（グループと色の印）、フォルダーツリー、開いているエクスプローラーの取り込み
- 詳細表示とアイコン表示（サムネイル）、コピー・移動・削除・名前の変更・元に戻す、OS 標準の右クリックメニュー、ドラッグ＆ドロップ
- 開く／保存のダイアログの横に、移動先のフォルダーの一覧を出す機能（設定で有効にします）
- テーマ（ビルトインとカスタム）、コマンドバーのカスタマイズ、ホットキー

## 動作環境

- Windows 11（x64）
- ランタイムのインストールは不要です
- 画面の文字は日本語だけです

## インストール

[リリース](../../releases/latest)から `ExploLauncher-<版>-setup.exe` をダウンロードして実行してください。

- ユーザーごとに `%LOCALAPPDATA%\Programs\ExploLauncher` へ入ります（管理者権限は不要です）
- 設定は exe と同じフォルダーの `Settings\` に保存します
- インストーラーには署名がありません。Windows の SmartScreen が警告を出したときは、「詳細情報」から実行してください

## 更新

起動時に新しい版があるか確かめ、あれば通知で知らせます（設定の「全般」で止められます）。設定の「バージョン情報」で「更新を確認」「◯◯ に更新」を押すと、インストーラーをダウンロードし、SHA-256 を照合してから入れ直し、アプリを起動し直します。設定は残ります。

## アンインストール

Windows の「設定」→「アプリ」→「インストールされているアプリ」から ExploLauncher をアンインストールしてください。設定も削除するかを確認します。

## ビルド

必要なもの: Rust（stable、MSVC）、Visual Studio 2022 Build Tools（C++ ワークロード）

```powershell
cd app
cargo build --release
cargo test --release
```

exe は `app\target\release\ExploLauncher.exe` にできます。インストーラーは [Inno Setup 6](https://jrsoftware.org/isinfo.php) で作ります。

```powershell
& "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" installer\ExploLauncher.iss
```

## ライセンス

[MIT](LICENSE)
