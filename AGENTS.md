# AGENTS.md

> AudioRouter 工作区的规范入口。
> Last refreshed: 2026-12-11（新增卸载数据删除不变量；全文中文化；Source-of-Truth 精简）。
>
> **文档结构规范**：本文件只保留**入口信息、核心不变量速查、验证纪律与文档索引**；
> 历史记录、平台坑、流程细节一律按主题拆到 `docs/` 下的分文件。新增内容先判断
> 「这是不变量还是流程」——不变量进下方速查并在 `docs/invariants.md` 写全文，
> 其余进对应主题文档；不要在本文件堆段落。

## 项目目标

轻量 Windows 桌面工具：把**一个 Windows 输出设备的音频同时路由到多个
其他输出设备**（"multi-room from a single source"）。原生 Rust + WinUI 3 ——
无 WebView、无 Node.js。

主程序：`audiorouter`（`cargo run -p audiorouter`）。

## Architecture Map

Workspace members (`Cargo.toml`):

| crate         | role                                                            | depends on                                          |
|---------------|-----------------------------------------------------------------|-----------------------------------------------------|
| `audio_core`  | WASAPI loopback capture + multi-render, device enum, hot-plug   | `config`, `windows 0.101`, `windows-core 0.101`       |
| `config`      | Atomic `settings.toml` read/write + schema validation           | `serde`, `toml 1`                                   |
| `app_core`    | `AppController`, 路由配置构造, i18n, autostart, 进程内命令总线, window placement | `audio_core`, `config`, `windows 0.101`             |
| `audiorouter` | 唯一入口：托盘 + 路由 + WinUI 3 控制面板（单 exe、多线程）      | `app_core`, `audio_core`, `config`, `windows-reactor 0.101.0`（crates.io，上游 git rev 已迁 crates.io）  |

Dependency direction is one-way: `audiorouter → app_core → audio_core → config`.
Reverse edges are not allowed. 只有一个可执行文件（`AudioRouter.exe`），
模块之间靠 `app_core::bus` 的进程内命令总线通信，不再有跨进程的命名管道。

Hot path: `router::worker::event_loop` reads from the loopback capture
client and writes to N render clients on a 3ms timer; see
`audio_core/src/router/worker.rs`.

线程模型、窗口生命周期、托盘语义、单实例唤醒见
[docs/architecture.md](docs/architecture.md)。

## 关键源码入口

- 路由引擎：`audio_core/src/router/{mod,worker,config,state}.rs`
- 设备枚举：`audio_core/src/com_service/{device,watcher}.rs`
- 控制器状态机：`app_core/src/controller.rs`；命令总线：`app_core/src/bus.rs`
- 路由配置的唯一构造点：`app_core/src/router_config.rs`
- 配置 schema：`config/src/config.rs`；路径解析：`app_core/src/paths.rs`
- 进程入口：`audiorouter/src/main.rs`；托盘与热键：`audiorouter/src/desktop.rs`
- 服务线程：`audiorouter/src/runtime.rs`；UI 宿主：`audiorouter/src/ui_host.rs`
- WinUI 3 界面：`audiorouter/src/app.rs`；事件重绘：`audiorouter/src/events.rs`
- 更新与代理：`audiorouter/src/update.rs`；窗口工具：`audiorouter/src/window_utils.rs`
- 安装脚本：`scripts/build-installer.ps1`；Inno Setup：`installer/AudioRouter.iss`
- 运行时白名单：`installer/runtime-files.txt`；运行时版本：`installer/runtime-version.txt`

面向终端用户的说明见 [README.md](README.md)；开发者文档索引见
[开发索引](#开发索引)；短期待办见 [TODO.md](TODO.md)。

## 核心不变量（速查）

改动前先扫一眼这几条。完整清单（每条都带「为什么」和踩坑现场）见
[docs/invariants.md](docs/invariants.md)。

- **只有一个 exe**（`AudioRouter.exe`），进程内靠 `app_core::bus` 通信，没有跨进程管道。
- **跨线程命令只有一条通道**：UI / 托盘 / 热键 / 设备变化全部汇进 `bus::Command`，
  服务线程是唯一消费者。
- **配置只有一份**：UI 线程与服务线程共享同一个 `ConfigManager`（`Arc<RwLock<Config>>`）。
- **路由配置只有一个构造点**：从配置造 `RouterConfig` 只走 `app_core::router_config::build_router_config`；控制器与服务线程都调它，别再各写一份（否则语义漂移，一个拔掉的设备会让整个路由起不来）。
- **配置写入是原子的**：`ConfigManager::update()` 走「克隆候选 → 校验 → 落盘 → 提交内存」并整段持写锁；先改内存再落盘会让失败时内存与磁盘分叉。
- **UI 线程是 STA**：设备枚举必须在 watcher 线程，不能在 UI 线程（否则 RPC_E_CHANGED_MODE）。
- **路由启停不要放主线程**：主线程只跑托盘与热键。
- **UI 线程按需创建**：托盘模式（`--minimized`）下不要无条件起窗口。
- **关窗口 = 隐藏到托盘（默认）**：`WM_CLOSE` 被拦截成 `SW_HIDE`，不销毁窗口。
- **显隐必须回到窗口所属的线程**：托盘线程只 `PostMessage`。
- **最小化的窗口要用 `SW_RESTORE`**，`SW_SHOW` 对最小化窗口无效。
- **列表子项必须带稳定 key**（`keyed(key, view)` 包成 `KeyedView`），否则 reactor 按位置 diff 会错位。
- **安装包的运行时文件绝不从 `target/` 拿**，必须按白名单从 nupkg/MSIX 抽取。
- **不许提交大文件（> 1MB）**：`scripts/check-large-files.ps1` + CI `size-guard` job 双重阻断，例外登记在 `scripts/large-files-allowlist.txt`。
- **WindowsAppRuntime 版本要四件套一起升**（见 [docs/packaging.md](docs/packaging.md)）。
- **应用标识统一用 `app_core::paths::APP_ID`**（`io.github.fangfuzha.AudioRouter`，GitHub 仓库地址的反向域名写法）：数据目录、注册表键、自启项、临时目录、安装目录都用它，避免和同名软件碰撞；改它等于换身份，必须同步改 `installer/AudioRouter.iss`。
- **卸载「删除所有用户数据」必须覆盖全部落点**：`%LOCALAPPDATA%\io.github.fangfuzha.AudioRouter`（含 settings.toml、logs、cache）、`%APPDATA%\<APP_ID>` 回退、HKCU Run 自启值、HKCU\SOFTWARE\<APP_ID> 窗口位置键、`%TEMP%\<APP_ID>-Updates`；默认不勾选，删除在 `usPostUninstall` 阶段执行。**新增数据落点时同步更新 `installer/AudioRouter.iss` 的 `[Code]` 段**，全文见 [docs/invariants.md](docs/invariants.md)。

## 验证纪律（UI 自动化）

- **不要自动重复做 UI 自动化测试**（UIA 树 dump、鼠标点击、选中态探测等）。
  UI 交互的验收由用户手动完成；agent 侧只负责把代码改对、把编译与
  单元测试跑绿，然后把「怎么手动验证」讲清楚交给用户。
- 同一处 UI 行为**最多做一次** UIA 探测就收口：要么拿到结论，要么如实
  说明「无法自动验证，需用户手动确认」，不要反复重跑同一套脚本。
- 探针脚本只写在临时目录，用完清理，**不得留在工作区**。
- 需要「点了会不会真的触发」这类结论时，优先用应用自身日志
  （`%LOCALAPPDATA%\io.github.fangfuzha.AudioRouter\logs\AudioRouter.log`）取证，
  而不是堆叠 UIA 脚本重试。
- 自动化探测失败时先怀疑探测手段本身（点击坐标、窗口聚焦、实例唯一性），
  不要把「探针没打中」当成「功能有 bug」下结论。

## 验证命令

在 D:\my_project\AudioRouter 下执行：

```bash
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo build -p audiorouter                 # debug：单 exe（托盘 + 路由 + 控制面板）
cargo build --release -p audiorouter       # release
```

CI 在 `windows-latest` 上跑 `lint`（`fmt` + `cargo clippy`）与 `test` 两个并行 job，见
`.github/workflows/ci.yml`。fmt 步骤先跑 `cargo fmt --all`（会修改工作区）再 `--check` 验证；test job 跑 `cargo test --locked --workspace`。CI **没有构建 exe 的 job**——`clippy --all-targets` 只覆盖类型检查。
CI 不再单独跑 `cargo check`：`cargo clippy --all-targets` 已经覆盖同样的
类型检查范围，而 `check` 只产出 metadata、`test` 需要全量 codegen，
两者产物不共享，等于白编一轮依赖。

打包安装包见 [docs/packaging.md](docs/packaging.md)；发版流程与 CI 细节见
[docs/release.md](docs/release.md)。

## 编码约定

- 在 `audiorouter` 或 `app_core` 新增共享状态时用 `parking_lot`，不用 `std::sync::Mutex`。
- COM 接口跨线程传递：仅当类型本身不是 `Send`+`Sync` 时才包 `ComSend<T>`；优先裸接口、
  依赖 `windows` crate 自带包装。COM 调用保持在 `ComApartment` 作用域内。
- `Config` schema 变更要同步更新 `Config::validate`，新字段加 `#[serde(default)]`，
  保证旧 `settings.toml` 仍可加载。
- 需要传播到 GUI 的新错误：`app_core` 方法返回 `anyhow::Error`，控制器映射进 `status_text`。
- `clippy::too_many_arguments` 与 `clippy::useless_conversion` 在 `windows-reactor`
  组件上是预期内的——用 `#[allow(...)]` 局部标注，不要在 crate 级禁用。

## 开发索引

面向终端用户的内容在 [README.md](README.md)（功能、安装、使用、FAQ）——
**改动 README 前先确认那段是不是用户关心的**；构建、架构、打包、CI 这类
开发者内容一律留在 `docs/` 下。

| 文件 | 内容 |
|---|---|
| [docs/development.md](docs/development.md) | **开发者入口**：环境要求、快速开始、项目结构、开发工作流、调试技巧、平台差异、贡献指南 |
| [docs/architecture.md](docs/architecture.md) | 全局视图与 crate 分工、单进程多线程架构、进程内命令总线、窗口生命周期（按需创建 / 关闭到托盘 / 单实例唤醒）、事件驱动重绘、命名管道历史教训 |
| [docs/invariants.md](docs/invariants.md) | 全部「非显然约束」：构建与打包、卸载数据删除落点、`windows` crate API、WinUI/reactor、线程与窗口、音频、脚本与 CI |
| [docs/packaging.md](docs/packaging.md) | 坏包根因与修法、自包含 / 框架依赖两种部署模式与两条独立的更新路径、WindowsAppRuntime 版本钉死、打包脚本用法 |
| [docs/ui-winui.md](docs/ui-winui.md) | WinUI 3 界面的设计现状与改动记录：侧边栏、主页、设置页、托盘、首次启动语言、子类化崩溃 |
| [docs/audio.md](docs/audio.md) | WASAPI 缓冲单位与直通路径、热路径分配、内存占用基线 |
| [docs/release.md](docs/release.md) | 发版流程、CI 工作流与编译缓存、更新检查的镜像回退 |
| [docs/roadmap.md](docs/roadmap.md) | 长期待办与已知缺口（`TODO.md` 之外的项目） |
| [docs/history.md](docs/history.md) | 历史重构记录（2026-08-21 那一轮重构的细节，多数已被后续版本覆盖） |
