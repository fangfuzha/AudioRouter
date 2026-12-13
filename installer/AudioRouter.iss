; AudioRouter Inno Setup 安装脚本
; 使用方法: ISCC.exe AudioRouter.iss /DMyAppVersion=0.1.0

#define MyAppName "AudioRouter"
#define MyAppPublisher "AudioRouter"
#define MyAppExeName "AudioRouter.exe"
; 应用标识（GitHub 仓库地址的反向域名写法）：安装目录、数据目录、
; 注册表键与开机自启项都用它，避免和同名软件碰撞。
; 必须与 app_core/src/paths.rs 的 APP_ID 保持一致。
#define MyAppIdentity "io.github.fangfuzha.AudioRouter"
#define MyAppId "{{A1B2C3D4-E5F6-7890-ABCD-EF1234567890}"

#ifndef MyAppVersion
  #define MyAppVersion "0.1.0"
#endif

; 单 exe 架构：托盘、路由、控制面板全在 {#MyAppExeName} 里。

; 安装包文件名后缀：框架依赖变体用 -fd 区分，避免和自包含包重名互相覆盖。
#ifndef MyPackageSuffix
  #define MyPackageSuffix ""
#endif

; 编译期检查：staging 目录里必须有常驻服务 exe。
; 缺了就直接报错，避免装出一个「面板找不到服务」的残缺安装包。
; staging 目录由 scripts\build-installer.ps1 生成。
; ISPP 的 FileExists 用相对路径时以脚本所在目录为基准。
; 注意：这里写死文件名而不是用 {#MyAppExeName} —— ISPP 在 #if 条件表达式里
; 不一定会展开字符串宏，写死最稳。改 exe 名字时这里要同步改。
#if FileExists("..\target\installer-staging\AudioRouter.exe")
  ; 主 exe 已就位
#else
  #error 缺少 AudioRouter.exe：请先运行 scripts\build-installer.ps1 生成 staging 目录
#endif

; 编译期检查：部署模式对应的运行时文件必须齐。
;
; 部署模式不靠宏传递，而是看 staging 里的文件形态（两种形态互斥）：
; - 自包含：带整套 WindowsAppRuntime 运行时（Microsoft.UI.Xaml.Controls.dll 等）
; - 框架依赖：只有 exe，运行时由系统上已装的 WindowsAppRuntime 包提供
;   （windows-reactor 0.101 起不再随包发布 bootstrapper：框架依赖由 reactor
;    运行时自行挂载，缺运行时时它自己弹提示让用户去下载）
; ISPP 的 == 只能比较字符串，宏比较不可靠，用文件存在性判断更稳。
;
; 自包含模式缺任何一个运行时文件都会导致「窗口创建失败后静默退出」——
; 这正是 v0.3.12~v0.3.16 坏包的成因，所以宁可编译失败也不能出坏包。
#if FileExists("..\target\installer-staging\Microsoft.UI.Xaml.Controls.dll")
  ; 自包含模式
  #if FileExists("..\target\installer-staging\Microsoft.ui.xaml.dll")
  #else
    #error 缺少 Microsoft.ui.xaml.dll：请先运行 scripts\build-installer.ps1 生成 staging 目录
  #endif
  #if FileExists("..\target\installer-staging\Microsoft.WindowsAppRuntime.dll")
  #else
    #error 缺少 Microsoft.WindowsAppRuntime.dll：请先运行 scripts\build-installer.ps1 生成 staging 目录
  #endif
  #if FileExists("..\target\installer-staging\resources.pri")
  #else
    #error 缺少 resources.pri：请先运行 scripts\build-installer.ps1 生成 staging 目录
  #endif
#endif

[Setup]
AppId={#MyAppId}
AppName={#MyAppName}
AppVersion={#MyAppVersion}
AppPublisher={#MyAppPublisher}
DefaultDirName={autopf}\{#MyAppIdentity}
DefaultGroupName={#MyAppName}
AllowNoIcons=yes
OutputDir=Output
OutputBaseFilename=AudioRouter-Setup-{#MyAppVersion}-x64{#MyPackageSuffix}
Compression=lzma2/ultra
SolidCompression=yes
WizardStyle=modern
ArchitecturesAllowed=x64
ArchitecturesInstallIn64BitMode=x64
DisableProgramGroupPage=yes
UninstallDisplayIcon={app}\{#MyAppExeName}
AppCopyright=Copyright (C) 2026
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog

[Languages]
; 中文是 Inno Setup 官方语言包,但 Chocolatey 安装的 Inno Setup 6
; 不包含 Languages\ 子目录下的语言文件,因此把 ChineseSimplified.isl
; 随项目一起打包,用相对路径引用。英文用编译器自带的 Default.isl。
Name: "chinesesimplified"; MessagesFile: "Languages\ChineseSimplified.isl"
Name: "english"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
; 从 staging 目录复制所有运行时文件。
; staging 目录由 build-installer.ps1 预先准备，内容随部署模式变化：
; - 自包含：WindowsAppRuntime 的 dll/pri（XAML 资源索引，WinUI 3 必需）
;   + xx-XX\*.mui（语言资源）+ Microsoft.UI.Xaml\Assets\*（框架资源）
; - 框架依赖：只有 Microsoft.WindowsAppRuntime.Bootstrap.dll + resources.pri，
;   运行时由系统上已安装的 WindowsAppRuntime 包提供
;
; 注意：.pri 文件是 WinUI 3 必需的 XAML 资源索引，缺少会导致窗口创建
; 失败后静默退出。.mui 文件是框架多语言资源，按系统语言加载。
;
; 整个 staging 目录一次性装进去：主 exe + WindowsAppRuntime 运行时文件。
Source: "..\target\installer-staging\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

; 应用资源文件（图标等）
Source: "..\assets\*"; DestDir: "{app}\assets"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
; 快捷方式显式指定 IconFilename，避免某些情况下 Windows 缓存 exe 默认图标。
; IconFilename 指向安装目录里随包发布的 assets/icon.ico。
Name: "{group}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\assets\icon.ico"
Name: "{autodesktop}\{#MyAppName}"; Filename: "{app}\{#MyAppExeName}"; IconFilename: "{app}\assets\icon.ico"; Tasks: desktopicon
Name: "{group}\{cm:UninstallProgram,{#MyAppName}}"; Filename: "{uninstallexe}"

[UninstallRun]
; 卸载前先结束进程：正在运行的 exe 无法被删除。
; 旧版本（拆分进程时代）的两个 exe 也要结束，否则它们会留在后台，
; 继续占着托盘图标和音频设备。
Filename: "taskkill"; Parameters: "/F /IM {#MyAppExeName}"; Flags: runhidden; RunOnceId: "StopAudioRouter"
Filename: "taskkill"; Parameters: "/F /IM audiorouter_service.exe"; Flags: runhidden; RunOnceId: "StopLegacyService"
Filename: "taskkill"; Parameters: "/F /IM winui3_gui.exe"; Flags: runhidden; RunOnceId: "StopLegacyPanel"

[InstallDelete]
; 升级时清掉旧版本遗留的两个 exe（拆分进程时代的产物）。
Type: files; Name: "{app}\audiorouter_service.exe"
Type: files; Name: "{app}\winui3_gui.exe"

[Run]
; 注意：不能使用 skipifsilent，否则 /VERYSILENT 静默安装（自动更新场景）
; 不会在安装完成后启动应用，用户会以为"安装重启"只是关闭了软件。
Filename: "{app}\{#MyAppExeName}"; Description: "{cm:LaunchProgram,{#StringChange(MyAppName, '&', '&&')}}"; Flags: nowait postinstall

[Code]
var
  { /DELETEAPPDATA 开关的解析结果，也是「是否删除用户数据」的唯一决策来源。
    InitializeUninstall 里赋值，usPostUninstall 只读它。 }
  DeleteUserDataRequested: Boolean;

  { 界面文案语言：卸载器的 [Code] 段没有消息本地化机制，控件 caption 只能自己
    按活动语言决定。ActiveLanguage 返回当前语言的名字，本项目 [Languages] 只有
    chinesesimplified 与 english；用子串匹配而不是全等，语言名大小写或后缀变化
    （例如变成 Chinese (Simplified)）时也不会失效。 }
function IsChineseUi(): Boolean;
begin
  Result := Pos('chinese', Lowercase(ActiveLanguage())) > 0;
end;

  { 文案二选一：除中文外一律英文。英文是兜底，未知语言至少显示可读文本，
    不会出现乱码或空串。 }
function UiText(Zh, En: String): String;
begin
  if IsChineseUi() then
    Result := Zh
  else
    Result := En;
end;

  { 自定义卸载对话框：内置确认框既不能替换也不能挂控件，所以用 TSetupForm 自己画。
    用户需要的是「删除数据」复选框（默认不勾选），而不是 是/否/取消 三选一的 MsgBox。
    返回 False 表示用户取消（中止卸载）；返回 True 时 DeleteUserDataRequested
    已按复选框状态赋值。 }
function ConfirmUninstallDataDeletion(): Boolean;
var
  Form: TSetupForm;
  InfoText: TNewStaticText;
  DeleteCheckBox: TNewCheckBox;
  UninstallButton, CancelButton: TNewButton;
  ButtonWidth: Integer;
begin
  Result := False;
  { 宽高传未缩放的值：CreateCustomForm 会按 DPI 自动缩放，官方文档明确要求
    这里不能再包 ScaleX / ScaleY。KeepSizeY 为 True：高度固定，
    不随 WizardSizePercent 变化（我们没有任何可纵向伸缩的控件）。 }
  Form := CreateCustomForm(420, 240, False, True);
  try
    Form.Caption := UiText('AudioRouter 卸载', 'AudioRouter Uninstall');
    { 不在向导页里，没有 WizardForm 可参照，直接居中到屏幕。 }
    Form.Position := poScreenCenter;

    InfoText := TNewStaticText.Create(Form);
    InfoText.Parent := Form;
    InfoText.Left := ScaleX(12);
    InfoText.Top := ScaleY(12);
    InfoText.Width := Form.ClientWidth - ScaleX(24);
    InfoText.AutoSize := False;
    InfoText.WordWrap := True;
    { 说明文本按界面语言二选一：不再拼接两种语言，避免中英混排。 }
    InfoText.Caption := UiText(
      '卸载 AudioRouter。' + #13#10 +
      '勾选下面的复选框会同时删除所有用户数据：设置、日志、缓存、窗口位置与开机自启项；不勾选则保留，方便以后重新安装。',
      'Uninstall AudioRouter.' + #13#10 +
      'Check the box below to also delete all user data (settings, logs, cache, window placement, autostart). Leave it unchecked to keep them for a future reinstall.');
    { 先定宽度再量高度：AdjustHeight 按当前宽度计算换行后的真实高度。 }
    InfoText.AdjustHeight;

    DeleteCheckBox := TNewCheckBox.Create(Form);
    DeleteCheckBox.Parent := Form;
    DeleteCheckBox.Left := ScaleX(12);
    DeleteCheckBox.Top := InfoText.Top + InfoText.Height + ScaleY(16);
    DeleteCheckBox.Width := Form.ClientWidth - ScaleX(24);
    DeleteCheckBox.Height := ScaleY(17);
    DeleteCheckBox.Caption := UiText('删除所有用户数据', 'Delete all user data');
    { 默认不勾选：删数据不可逆，必须是用户主动选择。 }
    DeleteCheckBox.Checked := False;

    UninstallButton := TNewButton.Create(Form);
    UninstallButton.Parent := Form;
    UninstallButton.Caption := UiText('卸载', 'Uninstall');
    UninstallButton.Height := ScaleY(23);
    UninstallButton.Top := Form.ClientHeight - ScaleY(23 + 12);
    UninstallButton.ModalResult := mrOk;
    UninstallButton.Default := True;

    CancelButton := TNewButton.Create(Form);
    CancelButton.Parent := Form;
    CancelButton.Caption := UiText('取消', 'Cancel');
    CancelButton.Height := ScaleY(23);
    CancelButton.Top := UninstallButton.Top;
    CancelButton.ModalResult := mrCancel;
    CancelButton.Cancel := True;

    { 两个按钮等宽，右对齐排在底部。 }
    ButtonWidth := Form.CalculateButtonWidth([UninstallButton.Caption, CancelButton.Caption]);
    UninstallButton.Width := ButtonWidth;
    CancelButton.Width := ButtonWidth;
    CancelButton.Left := Form.ClientWidth - ScaleX(12) - CancelButton.Width;
    UninstallButton.Left := CancelButton.Left - ScaleX(8) - UninstallButton.Width;

    Form.ActiveControl := UninstallButton;

    { 只有 mrOk 才继续卸载；点取消、按 Esc 或直接关窗口都视为中止。 }
    if Form.ShowModal() = mrOk then
    begin
      DeleteUserDataRequested := DeleteCheckBox.Checked;
      Result := True;
    end;
  finally
    Form.Free();
  end;
end;

function InitializeUninstall(): Boolean;
var
  ParamValue: String;
begin
  { 取值约定（大小写不敏感）：/DELETEAPPDATA 单独出现时值为空串，
    /DELETEAPPDATA=1 与 =true 同样视为要求删除。
    缺省值写 '0' 而不是空串：param 常量在参数不存在时返回缺省值，若缺省为空串
    就无法区分「没传」与「传了但不带值」，会让每次卸载都变成删数据。 }
  ParamValue := Lowercase(ExpandConstant('{param:DELETEAPPDATA|0}'));
  DeleteUserDataRequested := (ParamValue = '') or (ParamValue = '1') or (ParamValue = 'true');

  { 交互式卸载：在这里（内置确认框之前）弹自定义对话框问是否删数据。
    为什么不放进度页复选框：卸载器可自定义的界面只有进度页，而进度页在用户
    已经确认卸载之后才出现，选项出现得太晚；内置确认框既不能替换也不能挂控件。
    InitializeUninstall 是唯一能在确认之前执行脚本的钩子，返回 False 还能中止卸载。
    静默卸载没有交互能力，不弹窗（否则 /VERYSILENT 会被对话框卡住），
    只由 /DELETEAPPDATA 参数决定。 }
  if (not DeleteUserDataRequested) and (not UninstallSilent) then
  begin
    if not ConfirmUninstallDataDeletion() then
    begin
      Result := False;
      Exit;
    end;
  end;

  Result := True;
end;

procedure CurUninstallStepChanged(CurUninstallStep: TUninstallStep);
begin
  if CurUninstallStep = usPostUninstall then
  begin
    { 必须用 usPostUninstall 而不是 usUninstall：它在 [UninstallRun]
      （taskkill 结束进程）和文件删除全部完成之后才触发，此时删数据目录
      不会被占用文件阻塞。usUninstall 阶段不再弹任何对话框：询问已经在
      InitializeUninstall（确认之前）做过了。 }
    if DeleteUserDataRequested then
    begin
      { 数据目录：settings.toml、logs、cache 都在这里（app_core/src/paths.rs 的
        app_config_dir() 优先 LOCALAPPDATA、退回 APPDATA）。
        旧版目录 %LOCALAPPDATA%\AudioRouter 不在这里删除：新版已不再使用它，
        而删除有误伤同名软件数据的风险。 }
      DelTree(ExpandConstant('{localappdata}\{#MyAppIdentity}'), True, True, True);
      { APPDATA 回退路径，目录不存在时 DelTree 是无害 no-op。 }
      DelTree(ExpandConstant('{userappdata}\{#MyAppIdentity}'), True, True, True);
      { 开机自启注册表值由应用运行时自建，Inno Setup 不会自动清；
        值不存在时 RegDeleteValue 返回 False，无害。 }
      RegDeleteValue(HKEY_CURRENT_USER, 'SOFTWARE\Microsoft\Windows\CurrentVersion\Run', '{#MyAppIdentity}');
      { 窗口位置记忆键：HKCU\SOFTWARE\io.github.fangfuzha.AudioRouter
        （app_core/src/window_placement.rs 的 SUB_KEY）。RegDeleteKeyIncludingSubkeys
        删整个键（含子键），键不存在时返回 False，无害。 }
      RegDeleteKeyIncludingSubkeys(HKEY_CURRENT_USER, 'SOFTWARE\{#MyAppIdentity}');
      { 更新下载残留：%TEMP%\io.github.fangfuzha.AudioRouter-Updates\（应用启动时
        也会自清，这里连临时目录一并删干净）。DelTree 对不存在的目录是无害 no-op。 }
      DelTree(ExpandConstant('{%TEMP}\{#MyAppIdentity}-Updates'), True, True, True);
    end;
  end;
end;
