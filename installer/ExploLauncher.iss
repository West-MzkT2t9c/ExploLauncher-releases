; ExploLauncher のインストーラー（Inno Setup 6）
; ユーザーごとに %LOCALAPPDATA%\Programs\ExploLauncher へ入れる（管理者権限は要らない）。
; 設定は exe の隣の Settings\ のまま。アンインストールのとき、設定も消すか尋ねる。
;
; 作り方（app で cargo build --release を済ませてから）:
;   & "$env:LOCALAPPDATA\Programs\Inno Setup 6\ISCC.exe" installer\ExploLauncher.iss
; できるもの: installer\Output\ExploLauncher-<版>-setup.exe

#define AppName "ExploLauncher"
#define AppExe "ExploLauncher.exe"
; 試験では /DAppSource=<exe のパス> で別にビルドした exe を入れられる
#ifndef AppSource
  #define AppSource "..\app\target\release\" + AppExe
#endif
; 版は exe のバージョン情報（Cargo.toml の version）から取る
#define AppVersion GetStringFileInfo(AppSource, "ProductVersion")
; 試験では /DAppIdValue=... で別の製品として入れる（本物のインストールの登録を書き換えないため）
#ifndef AppIdValue
  #define AppIdValue "{{6F3B2C1E-8A4D-4E7B-9C2F-1D5A7E3B9C40}"
#endif

[Setup]
AppId={#AppIdValue}
AppName={#AppName}
AppVersion={#AppVersion}
AppVerName={#AppName} {#AppVersion}
AppPublisherURL=https://github.com/West-MzkT2t9c/ExploLauncherR
VersionInfoVersion={#AppVersion}
PrivilegesRequired=lowest
DefaultDirName={autopf}\{#AppName}
DisableDirPage=yes
DisableProgramGroupPage=yes
DisableReadyPage=yes
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
SetupIconFile=..\app\assets\icon.ico
UninstallDisplayIcon={app}\{#AppExe}
UninstallDisplayName={#AppName}
OutputDir=Output
OutputBaseFilename={#AppName}-{#AppVersion}-setup
Compression=lzma2
SolidCompression=yes
WizardStyle=modern
; 起動中のアプリは [Code] で終了させる。残っていれば（切り離したウィンドウ等）Restart Manager で閉じる
CloseApplications=yes
RestartApplications=no

[Languages]
Name: "japanese"; MessagesFile: "compiler:Languages\Japanese.isl"

[Tasks]
Name: "desktopicon"; Description: "デスクトップにショートカットを作る"; Flags: unchecked

[Files]
Source: "{#AppSource}"; DestDir: "{app}"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\{#AppName}"; Filename: "{app}\{#AppExe}"
Name: "{autodesktop}\{#AppName}"; Filename: "{app}\{#AppExe}"; Tasks: desktopicon

[Run]
Filename: "{app}\{#AppExe}"; Description: "ExploLauncher を起動する"; Flags: nowait postinstall skipifsilent
; アプリの更新（/UPDATE=1、画面を出さずに入れる）のときは、終わったら起動し直す
Filename: "{app}\{#AppExe}"; Flags: nowait; Check: IsUpdate

[Code]
const
  RunKey = 'Software\Microsoft\Windows\CurrentVersion\Run';
  RunValue = 'ExploLauncher';

{ アプリの更新から実行された（/UPDATE=1） }
function IsUpdate(): Boolean;
begin
  Result := ExpandConstant('{param:UPDATE|0}') = '1';
end;

{ 常駐しているアプリ（インストール済みの exe）に終了を頼み、終わるまで待つ }
procedure QuitRunningApp();
var
  Exe: String;
  Code: Integer;
begin
  Exe := ExpandConstant('{app}\{#AppExe}');
  if FileExists(Exe) then
    Exec(Exe, '--quit', '', SW_HIDE, ewWaitUntilTerminated, Code);
end;

function PrepareToInstall(var NeedsRestart: Boolean): String;
begin
  QuitRunningApp();
  Result := '';
end;

function InitializeUninstall(): Boolean;
begin
  QuitRunningApp();
  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
var
  Value, Settings: String;
begin
  if CurUninstallStep = usUninstall then
  begin
    { 自動起動の登録は、この exe を指しているときだけ消す（同じ名前の C# 版の登録は残す） }
    if RegQueryStringValue(HKCU, RunKey, RunValue, Value) then
      if CompareText(RemoveQuotes(Trim(Value)), ExpandConstant('{app}\{#AppExe}')) = 0 then
        RegDeleteValue(HKCU, RunKey, RunValue);
  end;
  if CurUninstallStep = usPostUninstall then
  begin
    { 設定（お気に入り・ペインを含む）も消すか尋ねる。サイレントのときは残す }
    Settings := ExpandConstant('{app}\Settings');
    if DirExists(Settings) and not UninstallSilent() then
      if MsgBox('設定（お気に入り・ペインの状態を含む）も削除しますか？' + #13#10 + #13#10 +
                '「いいえ」を選ぶと残します。もう一度インストールすると元の設定で使えます。' + #13#10 + Settings,
                mbConfirmation, MB_YESNO or MB_DEFBUTTON2) = IDYES then
        DelTree(Settings, True, True, True);
    RemoveDir(ExpandConstant('{app}'));
  end;
end;
