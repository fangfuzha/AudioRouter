# 打包与部署

> 安装包制作、部署模式、WindowsAppRuntime 版本钉死。
> 原则性的约束见 [invariants.md](invariants.md)。

## v0.3.12~v0.3.16 坏包的根因与修法

v0.3.12 之后的安装包只有 exe（3.86 MB），缺 28 个 WinAppSDK DLL / `.pri` /
语言目录，干净机器全新安装是坏的：自包含模式的 `app.manifest` 要求这些
DLL 就地在 exe 旁边，`.pri` 缺失则**窗口创建失败后静默退出**。

根因是 `windows_reactor_setup::as_self_contained()` 的**文件系统副作用**：
它把运行时拷到 `target/<profile>/`，而 sccache 命中时 build script 根本不
执行，副作用就消失了；`cache-targets: false` 又让 `target/` 不被还原。
上游的下载/拷贝失败还全是静默的（只 `println!`），于是 CI 一路绿灯地产出
坏包。

修法（`scripts/build-installer.ps1`）：

- **打包脚本自己准备运行时**，不再依赖 build script 副作用：按
  `installer/runtime-files.txt` 的白名单，从
  `Microsoft.WindowsAppSDK.Runtime` 的 nupkg → MSIX 里抽取条目。
- **清单逐条校验**：`required` 段的条目少一个就 `exit 1`，
  `optional` 段（语言资源）缺失只给提示；另外 14 个关键文件
  （DLL + `.pri`）再单独点名检查。
- **缺依赖一律打包失败**，不会再产出"只装了一个 exe"的包。
- nupkg 优先复用 `%LOCALAPPDATA%\windows-reactor-setup\temp`（上游下载到
  同一个目录、文件名规则一致），CI 里再加一层 actions/cache。

## 两种部署模式

| 模式 | 开关 | 安装包内容 | 运行时来源 |
|---|---|---|---|
| 自包含（默认发布形态） | 默认 | exe + 运行时 DLL/`.pri` + 语言目录 + `Microsoft.UI.Xaml/`（清单 118 个条目，staging 约 62 MB，装包 16.6 MB） | 随包发布 |
| 框架依赖 | `cargo build --features framework-dependent` | 只有 exe（装包约 4 MB） | 系统上已安装的 WindowsAppRuntime 包；缺失时 reactor 自己弹提示框引导用户去下载安装 |

**两个包都作为 Release 资源发布**（`AudioRouter-Setup-<ver>-x64.exe` 自包含、
`AudioRouter-Setup-<ver>-x64-fd.exe` 框架依赖），用户自己选。二者 **AppId 相同、
互斥覆盖**：装了一个再装另一个会替换掉前者，不会并存。

- 模式由 cargo feature `audiorouter/framework-dependent` 决定：
  `audiorouter/build.rs` 读 `CARGO_FEATURE_FRAMEWORK_DEPENDENT`，只有自包含
  模式才调 `windows_reactor_setup::as_self_contained()`（它同时把运行时拷进
  `target/<profile>/` 并把 `app.manifest` 嵌进 exe）。框架依赖模式不调任何
  setup 函数 —— reactor 运行时自己判断要不要挂框架包。
- **打包脚本会校验模式与 exe 实际形态一致**：自包含的 exe 内嵌了
  `app.manifest`（含 `asmv3:file`），框架依赖的没有；不一致直接 `exit 1`。
- 框架依赖模式的安装包只有几 MB，但**要求系统已装（或愿意装）Windows
  App Runtime**，适合企业统一分发运行时的场景。

### 两条独立的更新路径

自动更新按**当前构建的部署模式**选包，两个变体各走各的：

| 当前实例 | 检查更新时认的资产 | 结果 |
|---|---|---|
| 自包含（默认） | `AudioRouter-Setup-<ver>-x64.exe` | 升级后仍是自包含 |
| 框架依赖（`--features audiorouter/framework-dependent`） | `AudioRouter-Setup-<ver>-x64-fd.exe` | 升级后仍是框架依赖 |

- 模式在编译期由 cargo feature 决定（`audiorouter/src/update.rs` 的
  `deployment_mode()`），运行期不需要额外配置。
- 匹配先按「前缀 + 版本号 + 模式后缀」精确命中，命中不了再按后缀兜底；
  **别的模式的资产一律不认** —— 框架依赖的机器不会因为 release 里只有
  自包含包就装错形态，缺自己那条线的包时报错而不是静默换包。
- 注意：两个变体目前共用同一条 release tag（版本号相同），独立的是
  **安装包**。若将来要让两条线有各自的版本号，需要给框架依赖包单独的
  tag 前缀（例如 `fd-v1.2.3`）并相应改 `check_for_updates` 的取版本逻辑。

## WindowsAppRuntime 版本

- 版本号在 `installer/runtime-version.txt`，当前是 **2.6.4** —— 与上游
  `windows-reactor-setup` 0.101.0 的 `RUNTIME_VER` 一致，**不要单独抬版本**。
- **为什么必须保持一致**：四样东西按同一个版本生成，缺一不可：
  1. exe 内嵌的 `app.manifest`（上游 0.101.0 的 WinAppSDK 2.6.4 package fragment）；
  2. Rust 侧 WinRT 绑定（`windows-reactor` 0.101.0 生成的元数据）；
  3. `build.rs` 里 `as_self_contained()` 拷进 `target/<profile>/` 的运行时
     （上游硬编码 `RUNTIME_VER = "2.6.4"`）；
  4. 打包脚本抽取的运行时（`installer/runtime-version.txt`）。

  只抬第 4 个，会让 `cargo run` 用的运行时和发给用户的运行时变成两套；
  而且新版本独有的 WinRT 类既不在 manifest 里、也不在 Rust 绑定里，
  调用会**静默失败** —— 要等哪天真用上新 API 才炸。
- **升级的正确姿势（整套一起升）**：先升 `windows-reactor` /
  `windows-reactor-setup` 的 crates.io 版本（绑定与 app.manifest 一起重新
  生成）→ 再改 `installer/runtime-version.txt` → 跑打包脚本验证。
- 打包脚本有版本一致性护栏：从上游 crate 源码里读 `RUNTIME_VER`，与
  `installer/runtime-version.txt` 不一致就打印警告（只警告不阻断）。
- 查最新版本：flat container API
  `https://api.nuget.org/v3-flatcontainer/microsoft.windowsappsdk.runtime/index.json`。
- **换版本流程**：改 `installer/runtime-version.txt` → 跑打包脚本 →
  脚本逐条校验清单。清单分两段：
  - `required` 段（运行时 DLL / `.pri` / `Microsoft.UI.Xaml/`）**缺一个就
    打包失败**；
  - `optional` 段（语言资源目录）缺失只给提示，不同版本收录的语言不一样。
- 已知事实：打包脚本在 0.101 迁移后按 **2.6.4** 跑通 —— 清单 118 个条目
  全部命中（staging 32 个文件 + 87 个目录），自包含安装包 16.6 MB、
  框架依赖安装包 3.9 MB，两个变体的 exe 都实测能启动并完整渲染首页与
  设置页。
- **框架依赖模式不用管版本**：reactor 运行时把 `Microsoft.WindowsAppRuntime.2`
  包挂到当前进程上，之后系统上的该包由 Windows Update / Store 自动更新到
  最新的 2.x（本机实测是 2.6.5.0）。

## 前置条件

- 安装 [Inno Setup 6](https://jrsoftware.org/isdl.php)（推荐），或设置环境变量
  `ISCC_PATH` 指向 `ISCC.exe` 的完整路径。
- 打包时会自动下载 Windows App Runtime 的 nupkg（约 160 MB）并校验，
  **无需手动准备运行时**。

## 安装包特性

- 自包含部署：目标电脑无需安装 Windows App SDK 运行时
- 开始菜单快捷方式
- 可选桌面快捷方式
- 一键卸载（控制面板 / 设置中），卸载时可选择删除本程序产生的用户数据（设置、日志、缓存、窗口位置、开机自启注册表项）
- 支持中文 / 英文双语安装向导

## 打包命令

```powershell
# 自包含（默认发布形态）：脚本自己下载并校验 WindowsAppRuntime 运行时
.\scripts\build-installer.ps1 -Version 0.4.0

# 框架依赖变体：exe 必须用 framework-dependent 特性编译
$env:CARGO_TARGET_DIR = "target\fd"
cargo build --release -p audiorouter --features audiorouter/framework-dependent
.\scripts\build-installer.ps1 -NoBuild -Version 0.4.0 -DeploymentMode framework-dependent -CargoTargetDir "target\fd"
```

打包脚本会校验"指定的部署模式"与"exe 实际形态"一致，不一致直接失败；
再校验运行时清单逐条命中、14 个关键文件在位。任何一项不过都 `exit 1`，
不会产出坏包。
