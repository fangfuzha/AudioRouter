# 非显然约束（Invariants）

> 这里是 AGENTS.md 里那份长清单的**全文与分组版**。每条都记录了「为什么」，
> 多数还附了踩坑现场，避免下一个人再踩一遍。
> 相关背景见 [architecture.md](architecture.md) / [packaging.md](packaging.md) /
> [ui-winui.md](ui-winui.md) / [audio.md](audio.md)。

## 一、构建与打包

- **安装包的运行时文件绝不从 `target/` 拿。** `target/<profile>/` 里的
  WinAppSDK DLL 是 build script 的副作用，sccache 命中时根本不存在 ——
  打包脚本必须从 nupkg/MSIX 按 `installer/runtime-files.txt` 重新抽取，
  并逐条校验。
- **ISPP 的 `#if` 里 `==` 只能比较字符串**，拿宏和数字比会报
  "Operator not applicable to this operand type"。部署模式改用
  "staging 里有没有 bootstrapper" 这种文件存在性判断。
- **build script 里读 feature 要用 `CARGO_FEATURE_*` 环境变量**：
  `#[cfg(feature = "...")]` 在 `build.rs` 里不生效（build script 是独立的
  crate，拿不到本包的 feature）。
- **自包含包与框架依赖包共用同一个 AppId**：两者互斥覆盖，不会并存。
  发布时两个都上传，用户自己选装哪个。
- **只有一个 exe**（`AudioRouter.exe`），不再有「同目录找另一个 exe」的
  逻辑。打包脚本只检查这一个文件，`installer/AudioRouter.iss` 的
  `[InstallDelete]` 会清掉旧版本遗留的 `winui3_gui.exe` /
  `audiorouter_service.exe`。
- **CLI builds must be on Windows** — `windows-sys` and `windows`
  are pulled unconditionally; cross-compilation is not configured.

## 二、Rust / `windows` crate API

- **`#[implement]` macro wrapper name** (windows 0.101): the macro
  generates a `<OriginalName>_Impl` newtype. Manual `impl <Trait>_Impl`
  blocks must target the wrapper, **not** the original name. See
  `audio_core/src/device_watcher.rs` `NotificationClient_Impl`.
- **`PROPVARIANT` internals are not visible** in `windows 0.101`;
  use `PropVariantToStringAlloc` from
  `windows::Win32::System::Com::StructuredStorage` rather than
  dereferencing the transparent newtype.
- **`CoInitializeEx` returns `HRESULT`**, not `Result<(), Error>`, in
  `windows 0.101` — see `ComApartment::mta()` in
  `audio_core/src/utils.rs`（定义处；`router/worker.rs` 只是调用方）。
- **`ureq 3` API**:
  - `Agent::config_builder()` not `AgentBuilder::new()`.
  - `.header()` not `.set()`.
  - `Error::StatusCode(u16)` not `Error::Status(u16, Response)`.
  - `body_mut().read_json()` / `into_body().into_reader()` for bodies.
  - Headers via `http::Response::headers()`.
- **ureq 3 的默认 TLS provider 是 rustls，不是 native-tls。**
  `native-tls` 特性只是「另外可选」，`TlsProvider::default()` 恒为
  `TlsProvider::Rustls`。少了 `rustls` 特性，访问 https 会在 ureq 内部
  panic（`provider is Rustls but feature is not enabled`）。以前是靠
  `app_core` 里那份带默认特性的 ureq 顺带打开的；app_core 不再依赖
  ureq 之后，必须在真正用到它的 crate 上显式开 `rustls`。
- **`parking_lot::Mutex::lock()` returns a `MutexGuard` directly**,
  no `Result` — every `.lock().unwrap()` in old code became
  `.lock()`. Search-replace was already run; do not reintroduce
  `.lock().unwrap()` on `parking_lot::Mutex`.
- **`windows-reactor` builder 接受 `.into()` 转换后的值**（0.101：builder 方法收
  `View`/`Element`，例如 `TextBlock` 可直接 `.into()` 进 `Vec<View>`）。clippy 的
  `useless_conversion` / `too_many_arguments` 在 reactor 组件上是预期内的——局部 `#[allow]`，不要 crate 级禁用。

## 三、WinUI 3 / reactor

- **COM apartment on the UI thread**: WinUI initializes its UI thread as
  STA. Any `CoInitializeEx(COINIT_MULTITHREADED)` there returns
  RPC_E_CHANGED_MODE (0x80010106). Device enumeration therefore runs on the
  device-watcher thread, never on the UI thread.
- **Cross-thread repaint**: `RenderCx::use_state` returns an Rc-backed
  `SetState` and must stay on the UI thread. Use
  `RenderCx::use_async_state` when a background thread needs to trigger a
  repaint; its `AsyncSetState::call` marshals onto the UI thread. It is a
  no-op when the written value is unchanged, so always write a fresh
  counter value.
- **`windows-reactor` 按位置 diff 无 key 的子节点。** 兄弟节点没有稳定 key 时
  按索引逐个复用控件，在*中间*插删一个节点会让后面所有兄弟错位——UI 出现
  重复 / 缺失的区块。任何子节点会来会去的列表（条件错误条、设备行、空态
  提示）都必须给每个节点一个稳定 key。0.101 的写法：`keyed(key, view)` 包成
  `KeyedView` 收进 `Vec<KeyedView>` 再作为 `children(...)` 传入（见
  `views.rs` 的设备行与首页 / 设置页 `page` 列表）。旧文档里的 `with_key()`
  API 在 0.101 已不存在；`Element::Empty` / `Element::Group` 的说法也
  未在当前代码出现，别再引用。
- **The sidebar uses the framework `NavigationView` (0.3.12 behaviour).**
  Its built-in `PaneToggleButton` sits at the top of the pane, above 主页, and
  the framework manages `IsPaneOpen` and the glyph — do not hide it
  (`.pane_toggle_button_visible(false)`) and do not move a replacement button
  into `pane_footer`, or the hamburger ends up at the bottom of the pane.
  The expand state is read back through `NavigationView::on_is_pane_open_changed`
  (windows-reactor PR #4782) and stored in `general.nav_pane_expanded`.
- **reactor 0.101 不再在 NavigationView 模板加载时强制 `IsPaneOpen`。** 0.100 会：
  mount 时设的值被框架改回默认（展开）并抛 `NavigationPaneOpenChanged`；旧版为此
  维护「期望值 / 声明值」两套状态（`nav_expanded` 镜像 config、`pane_declared`
  交给框架），恢复折叠态要靠「声明值先让位到原生值、再收敛回期望值」。0.101
  起框架回调什么就采纳什么：`NavPaneOpenChanged` 直接写回 `nav_expanded` 与
  config（`app.rs` 的 `RootMessage::NavPaneOpenChanged` 分支），不再需要双状态
  与让位 workaround。**升级 reactor 版本时注意这条行为变了**，别把旧的
  「让位再收敛」逻辑带回来——0.101 下它会把用户的操作误判成框架事件。
  （`views.rs` 用 `.is_pane_open(root.nav_expanded)` + `.on_is_pane_open_changed(...)`。）
- **reactor 依赖走 crates.io（`windows-reactor = "0.101.0"`），不再是 git rev。**
  上游 git rev 已迁 crates.io（0.101.0 即含 PR #4782 之后的 API）。旧版
  0.100.0 是另一快照（`src/core/...` 布局），**没有** `on_is_pane_open_changed`；
  升级 reactor 时注意 API 已改名（`on_pane_open_changed` →
  `on_is_pane_open_changed`），先核对调用点再改。
- **reactor 0.101 的图标 API：** `Icon::bitmap(uri)` 已移除；
  图片图标用 `Icon::image_uri(uri)`（`views.rs` 的 GitHub 图标），
  字形图标用 `Icon::symbol(Symbol::...)`；不要再按旧文档写 `Icon::image` / `Icon::bitmap_icon`。
- **An SVG `ImageIcon` fills the space it is given.** Inside a `Button` that
  has no explicit size, the icon stretches and the button grows to the whole
  row/column. Icon buttons therefore carry an explicit `.height(...)` and
  `.padding(...)`; do not remove them thinking they are cosmetic.
- **A `{ThemeResource}`-based Style does not retry.** If the referenced brush
  is not registered before the first render, loading the Style fails and the
  element stays unstyled forever. The sidebar background therefore uses a
  literal light/dark `Color` instead of `AudioRouterSidebarBackground`.
- **`ElementExt::tooltip(text)` never shows anything in WinUI 3.** The
  reactor hands `ToolTipService.SetToolTip` a *boxed* string
  (`IReference<HSTRING>`), but WinUI 3's `ToolTipService::ConvertToToolTip`
  only recognises an `IToolTip` instance or another renderable object — a
  boxed string is dropped into `ToolTip.Content` untouched, so the tooltip
  stays empty and is never shown (no error, no popup window). Use the rich
  path instead: `tooltip_with(Tooltip::rich(text_block(...)))` (see
  `hover_hint()` in `audiorouter/src/app.rs`) creates a real `ToolTip` control
  whose content is a `TextBlock`; that renders correctly in light and dark
  themes.
- **Writing state during a render does not schedule another render.** A
  `SetState::call` inside the render body updates the value but the UI keeps
  showing the previous frame, so a "clear this message" write can leave stale
  text on screen. Derive the text for *this* frame from the data at hand (e.g.
  the hotkey capture result) instead of relying on a follow-up render.

## 四、线程、窗口与托盘

- **跨线程命令只有一条通道。** UI 请求、托盘菜单、全局热键、设备变化、
  路由事件全部汇进 `app_core::bus::Command` 这条 mpsc 通道，服务线程是
  唯一的消费者。这样所有状态变更都发生在同一个线程上，不必为「谁在改
  状态」操心；服务线程回推状态走 `StatePublisher` 回调。
- **配置只有一份，UI 线程与服务线程共享同一个 `ConfigManager`**
  （内部是 `Arc<RwLock<Config>>`）。UI 落盘后服务线程立刻读到最新值，
  不再有「谁先写盘」的竞态，也不用各自去读 `settings.toml`。
  `ConfigManager` 因此必须保持 `Clone`（克隆共享同一份内存状态）。
- **路由启停不要放主线程。** `Router::start()` 最多要等 5 秒才等到音频 worker
  就绪，放在主线程会把托盘卡死。服务线程就是为这件事存在的。
- **UI 线程是按需创建的。** 「启动时最小化」（含开机自启的 `--minimized`）
  时不创建窗口，WindowsAppSDK 与 D3D 合成器也就不会被加载进来，
  ~120 MB 常驻内存不会白吃。托盘「显示」时才 `ui_host::ensure_ui_thread()`
  把 UI 线程与窗口建起来。**别在托盘模式下无条件启动 UI 线程**，否则
  「低内存常驻」就没了。
- **关窗口 = 隐藏到托盘（默认）。** `window_utils` 拦截 `WM_CLOSE` 并
  `ShowWindow(SW_HIDE)`，而不是销毁窗口——`Application::Start` 一个进程
  只能调一次，窗口一旦销毁就再也叫不回来了。`close_to_tray = false` 时
  才让框架走正常关闭流程，UI 线程退出 → 整个进程退出。
- **显隐必须回到窗口所属的线程。** 托盘线程只 `PostMessage`
  `WM_APP_SHOW` / `WM_APP_HIDE`，真正的 `ShowWindow` 在 UI 线程的窗口
  过程里执行；跨线程直接 `ShowWindow` 不可靠。
- **最小化的窗口要用 `SW_RESTORE`，`SW_SHOW` 对它无效。** `SW_SHOW` 的语义
  是「按当前大小和位置显示并激活」，而最小化窗口的「当前状态」就是最小化，
  调用后 `IsIconic` 依然为真——窗口根本不会回到屏幕。这正是「窗口最小化后
  点托盘图标没反应」的根因。托盘「显示」、热键开窗、窗口就绪时的首帧显隐
  统一走 `window_utils::show_window_handle()`：先看 `IsIconic`，最小化时用
  `SW_RESTORE`（还原到最小化**之前**的状态，普通或最大化都保得住），否则用
  `SW_SHOW`。本机实测：最小化的窗口 `ShowWindow(SW_SHOW)` 之后 `IsIconic`
  仍为 `true`，`ShowWindow(SW_RESTORE)` 之后才变成 `false`。
- **A subclassed window may be subclassed only once, and every subclassed
  window needs its own original-wndproc slot.** `SubclassRegistry` (in
  `audiorouter/src/window_utils.rs`) keeps one original window procedure per
  subclassed window; the production code uses the global `REGISTRY`
  instance, tests must use their own instance (Rust runs tests in parallel, and
  the registry is not safe to share across threads). Subclassing the same window
  twice makes `SetWindowLongPtrW` return *our own* `subclass_wndproc`;
  saving that as the "original" makes the window procedure call itself forever
  → stack overflow → `STATUS_FATAL_USER_CALLBACK_EXCEPTION` (0xc000041d)
  kills the process. Hiding and re-showing the window makes WinUI 3 rebuild the
  keyboard-focus window, and the focus switching back to the previous window is
  exactly what triggered the double subclassing. `subclass_window()`
  therefore skips windows already in the table, `restore_subclass()` only
  restores a window whose current wndproc is still ours (guarding against
  HWND reuse), and `subclass_wndproc` falls back to `DefWindowProcW`
  when a window has no recorded original.
- **The main window handle is found by enumerating top-level windows, but only
  ones owned by this process.** `find_hwnd()` caches the handle and
  validates it with `IsWindow`, not `IsWindowVisible`: a hidden
  window is still a valid handle, so the cache survives hide/show and there is
  no full `EnumWindows` on every call while the window is hidden.
  `enum_callback` filters by process id — another process may well have a
  window titled "AudioRouter", and subclassing someone else's window would be
  very bad. Getting the handle from the framework instead
  (`IWindowNative::WindowHandle`) is tracked in microsoft/windows-rs#5388;
  `main.rs`'s single-instance activation deliberately looks across
  processes and therefore must **not** use the PID filter.
- **`FindWindowW` 找不到 WinUI 3 的主窗口，必须用 `EnumWindows` +
  `GetWindowTextW`。** 实测：WinUI 3 窗口的类名是
  `WinUIDesktopWin32WindowClass`，标题确实是 `AudioRouter`，但
  `FindWindowW(NULL, "AudioRouter")` 一律返回 0；同一时刻
  `EnumWindows` 遍历 + `GetWindowTextW` 却能正常找到它。
  拆分进程时代的托盘「显示面板」正是栽在这里：`launcher::activate_existing()`
  找不到窗口 → 又去拉起第二个进程 → 第二个进程同样找不到 → 激活不了就
  退出 → 用户点了托盘图标**什么都不会发生**。
  现在窗口查找统一走 `window_utils::find_hwnd()`（`EnumWindows`）；
  第二实例唤醒改用**托盘窗口的类名**
  （`FindWindowW("AudioRouterServiceWindow", NULL)`）——那是普通 Win32
  窗口，`FindWindowW` 对它是准的。
- **Hotkey capture must use a low-level keyboard hook (`WH_KEYBOARD_LL`),** not a
  window procedure. WinUI 3 delivers keyboard messages to the *focus* window
  (a hidden helper window), and the first Alt press puts the system into
  "menu activation" mode, where the next key press is eaten by the system menu
  — so `Ctrl+Alt+M` never reaches the app the first time. The LL hook runs
  before message dispatch, sees every key, and tracks the modifier state itself
  (`app_core::hotkey::modifier_bit`) instead of relying on `GetKeyState`.
  See `keyboard_hook()` / `install_capture_hook()` in
  `audiorouter/src/window_utils.rs`. The window-procedure path is kept only as a
  fallback.
- **The registered hotkey opens the window, it does not toggle it.** The
  handler calls `window_utils::show_window()`; the tray menu keeps the
  show/hide toggle (`toggle_window_visibility()`). `app_core::hotkey::describe`
  renders a captured combination (`Ctrl+Alt+M`) and `is_modifier_key` rejects
  modifier-only input.

## 五、配置与路由状态

- **路由配置只有一个构造点。** 从 `Config` 造出 `RouterConfig` 的地方只有
  `app_core::router_config::build_router_config` 一个函数；控制器的本地预校验
  （`AppController::preview_router_config`）与服务线程真正启动路由
  （`Runtime::build_router_config`）都调它。
  **为什么**：这两处曾经各写一份，语义会独立漂移——控制器按「在线设备 ∩ 已勾选」
  统计目标，服务线程却只按「已勾选」构造，于是设备被拔出后仍拿着失效的
  device_id 去启动路由，**一个失效设备会让整个路由起不来**。
  **踩坑现场**：统一后的语义是「已勾选 ∧ 当前在线 ∧ 不是源设备」；在线过滤只影响
  本次路由，**不得因此改写配置里的 `enabled`**（用户拔线再插回来应当自动恢复）。
  另外别再在别处新增 `RouterConfig { ... }` 字面量——全仓只允许一处构造。
- **配置写入是原子的：候选 → 校验 → 落盘 → 提交内存。**
  `ConfigManager::update()` 必须在写锁内克隆候选、对候选执行闭包、对候选
  `validate()`、把候选落盘，全部成功后才把候选提交回内存。
  **为什么**：先改内存再落盘的话，写盘失败时 `update` 返回 `Err` 但内存已经变了，
  磁盘还是旧值；调用方只记一条日志就继续用新内存状态，下次任意一次成功保存会把
  这批「失败」的变更一起落盘。
  **踩坑现场**：落盘若发生在写锁**之外**，两个并发 update 还可能交错成
  「A 落盘、B 落盘、B 提交内存、A 提交内存」，内存与磁盘分叉。这个窗口实测很窄
  （320 次并发更新也复现不出），但持锁写法从构造上杜绝了它。
- **临时文件名必须唯一。** 写盘用同目录下 `settings.<pid>.<计数>.tmp` 之类的
  唯一名，失败时清理临时文件。
  **为什么**：固定名 `settings.toml.tmp` 会让两个写方互相截断，A 随后 rename 出
  半截 TOML。**踩坑现场**：拼名时别对带扩展名的中间结果再调 `with_extension`——
  它会把计数段当扩展名吃掉，所有写方又撞回同一个固定名（实测复现：B 截断 A 的
  文件 → B rename 报 os error 2）。
- **配置 schema 变更必须保持旧 `settings.toml` 能加载。** 新字段加
  `#[serde(default)]`；`Config` / `General` 用容器级 `#[serde(default)]`，缺字段
  才会回落到默认值而不是让 `toml::from_str` 直接失败、应用起不来。
  `General` 的 `Default` 要手写：`nav_pane_expanded` / `close_to_tray` /
  `auto_update_check` 语义默认是 `true`，而 `bool` 的 `Default` 是 `false`。
  `channel_mode` 这类自由字符串改成强类型枚举时，要自己写 serde：
  **旧别名要继续接受**、**未知值回落默认值并记 warn**（用户手改的配置不该让
  应用起不来，但也不能静默吞掉）。

## 六、音频

- **WASAPI 的 `hnsBufferDuration` 单位是 100ns，不是毫秒。** 1 秒 =
  10,000_000。采集端和渲染端都写 `500_000`（= 50ms）。写成
  `50_000_000` 会让引擎按 **5 秒** 分配代理缓冲：每个音频客户端白白占
  约 1.9 MB 私有内存，路由延迟也跟着涨好几秒。引擎回报的
  `GetBufferSize()`（帧数）可以直接验证——50ms × 48kHz = 2400 帧，
  写错时是 240000 帧。
- **共享模式下别无脑开 `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`。** 开着会让
  引擎为每个渲染客户端建立采样率/位深转换器（额外 CPU 与延迟）。
  Windows 的共享模式混音格式在同一台机器上通常是统一的
  （48kHz / 32bit / 2ch EXTENSIBLE），此时只传格式、不传转换标志即可走
  直通路径。比对逻辑在 `audio_core::com_service::router::formats_equivalent`；
  直通被设备拒绝时会自动回退到带转换的写法（invalidated 不回退）。

## 七、脚本与 CI

- **PowerShell 里 `$env:VAR` 后面紧跟 `:` 会被吞进变量名。**
  双引号中的 `"$env:RELEASE_TAG:refs/tags/..."` 被解析成变量
  `RELEASE_TAG:refs`（冒号并入了名字），展开为空串，refspec 变成
  `+refs/tags//tags/v0.3.15`，git 报 `invalid refspec`。凡是要在
  `$env:VAR` 后面紧跟冒号，必须写成 `$($env:VAR)`；`release-windows.yml`
  的 `git fetch` refspec 就是这么写的。
- **`sccache-action` 必须能连上 Cache Service v2。** v0.0.8 不会导出
  `ACTIONS_CACHE_SERVICE_V2=on`，sccache 于是去用已被 GitHub 下线的
  Cache API v1：每次写入都失败、命中率永远是 0。v0.0.11 起会导出该变量，
  workflow 里也显式写了 `ACTIONS_CACHE_SERVICE_V2: "on"`，防止 action
  版本回退。详见 [release.md](release.md)。
- **`swatinem/rust-cache` 必须设 `cache-targets: false`。** 否则每次
  restore/save 都要搬运 GB 级 target 目录（CI 里合计 97s/188s）。
- **工具链版本要三处同步**：`rust-toolchain.toml` + 两个 workflow 里的
  `toolchain:` 输入。缓存键包含 rustc 版本，只在一处改会让所有缓存失效。
- **不许提交大文件（> 1MB）。** `scripts/check-large-files.ps1` 会检查
  Git 关心的全部文件（已跟踪 + 未跟踪未忽略），超限即报错退出 1：
  - `ci.yml` 的 `size-guard` job 在每次 push / PR 上阻断；
  - `release-windows.yml` 在 checkout 之后同样挡一次 —— tag 推送不触发
    CI，发版路径不能有漏网之鱼。
  - 确需入库的大资源登记在 `scripts/large-files-allowlist.txt`（每行一个
    路径），登记前先想清楚能不能压缩 / 外链 / 改成构建期生成。
  - 阈值目前 1MB；仓库现存最大文件是 `assets/icon.png`（约 127KB）。

## 八、卸载与用户数据

- **应用标识统一用 `app_core::paths::APP_ID`**（`io.github.fangfuzha.AudioRouter`，
  GitHub 仓库地址的反向域名写法）。数据目录、注册表键、自启项、临时目录、安装目录
  都用它，避免和同名软件（另一个 AudioRouter）互相踩踏。改它等于换身份：
  必须同步修改 `installer/AudioRouter.iss` 里的目录与 `[Code]` 删除清单。
- **卸载「删除所有用户数据」必须覆盖软件运行时的全部写入落点。** 软件产生的数据
  一共五处，漏一处就是「删不干净」（下列 `<APP_ID>` = `io.github.fangfuzha.AudioRouter`）：
  1. `%LOCALAPPDATA%\<APP_ID>` —— settings.toml、logs、cache（`app_core/src/paths.rs`
     的 `app_config_dir()` 优先 LOCALAPPDATA、退回 APPDATA）；
  2. `%APPDATA%\<APP_ID>` —— 回退路径，目录不存在时 `DelTree` 是无害 no-op；
  3. `HKCU\SOFTWARE\Microsoft\Windows\CurrentVersion\Run` 值 `<APP_ID>` —— 开机自启，
     应用运行时自建，Inno Setup 不会自动清（`app_core/src/autostart.rs`）；
  4. `HKCU\SOFTWARE\<APP_ID>` 键 —— 窗口位置记忆（`app_core/src/window_placement.rs`
     的 `SUB_KEY`，值 `WindowPlacement`）；
  5. `%TEMP%\<APP_ID>-Updates` —— 更新下载的安装包残留（`audiorouter/src/update.rs`
     的 `updates_tmp_dir()`，应用启动时也会自清）。
  **新增任何数据落点时（新文件、新注册表值），必须同步更新
  `installer/AudioRouter.iss` `[Code]` 段的删除清单与 AGENTS.md 速查**，
  否则卸载选项名不副实。
- **旧版落点（`%LOCALAPPDATA%\AudioRouter`、`HKCU\SOFTWARE\AudioRouter`、
  Run 值 `AudioRouter`）不再被新版使用，也不会自动迁移或删除。** 2026-12 改用
  `<APP_ID>` 时选择了「全新开始」：旧设置不迁移。卸载器不删这些旧路径，
  是为了避免误删同名软件的数据；需要清理时手动删除即可。
- **安装目录也使用 `<APP_ID>`**（`{autopf}\<APP_ID>`）。Inno Setup 升级时默认沿用
  上次的安装目录（`UsePreviousAppDir`），所以要彻底换到新目录，需要先卸载旧版本。
  安装包的 AppId（GUID）保持不变，卸载/升级记录才能连续。
- **删除用户数据只有一个决策来源 `DeleteUserDataRequested`，最终只在
  `usPostUninstall` 执行一次。**
  1. 交互式卸载在 `InitializeUninstall`（内置确认框**之前**）弹自定义 `TSetupForm` 对话框：
     说明文本 + 「删除所有用户数据」复选框（默认不勾选）+「卸载」（默认）/「取消」按钮。
     勾选并确认 = 删除，不勾选 = 保留，取消 / 关闭窗口 = 中止卸载（返回 False）。
     **为什么不在进度页放复选框**：卸载器可自定义的界面只有进度页，而进度页在
     用户确认卸载之后才出现，选项出现得太晚；内置确认框既不能替换也不能挂控件，
     `InitializeUninstall` 是唯一能在确认之前执行脚本的钩子。
  2. `/DELETEAPPDATA`、`/DELETEAPPDATA=1`、`/DELETEAPPDATA=true`（大小写不敏感）：
     在 `InitializeUninstall` 里用 `{param:DELETEAPPDATA|0}` 解析，已要求删除时
     不再询问。这是**静默卸载**（`/VERYSILENT`，自动更新场景）唯一能删数据的途径。
     缺省值必须是 `0` 而不是空串：`{param}` 在参数不存在时返回缺省值，空串缺省
     会让每次卸载都被当成「要求删除」。
  3. 静默卸载（`UninstallSilent`）不弹窗，只由参数决定；默认保留可避免静默流程
     误删用户数据。
- **卸载脚本里取用户临时目录必须用 `{%TEMP}`，不能用 `{tmp}`。** Inno 的
  `{tmp}` 是卸载器启动时在临时目录下新建的子目录（形如
  `C:\Windows\Temp\IS-xxxxx.tmp`，退出即删），并不是用户的 TEMP 本身；应用的
  更新残留落在 `%TEMP%\<APP_ID>-Updates`，用 `{tmp}` 会静默删不到。更早的
  写法 `{temp}` 是根本不存在的常量，卸载时会抛
  `Runtime error: 内部错误: Unknown constant "temp"`。
- **卸载脚本里只能用 `UninstallSilent`，不能用 `WizardSilent`。**
  `WizardSilent` 属于安装器；在卸载器里调用会运行时崩溃：
  `Runtime error: 内部错误: Cannot call "WizardSilent" function during Uninstall.`
- **删除在 `usPostUninstall` 阶段执行**，不是 `usUninstall`：前者等 `[UninstallRun]`
  （taskkill 结束进程）与文件删除全部完成后才触发，此时删数据目录不会被占用文件阻塞。
- **Pascal Script 没有裸的 `RegDeleteKey`。** ISCmplr.dll 只提供
  `RegDeleteKeyIncludingSubkeys` / `RegDeleteKeyIfEmpty` / `RegDeleteValue` /
  `RegKeyExists`；删整个键用 `RegDeleteKeyIncludingSubkeys`（键不存在返回 False，无害）。
  写脚本时先用编译器试一遍，别凭 Inno Setup 文档记忆函数名。
- **卸载对话框的文案按活动语言显示单语，英文兜底。** `[Code]` 段没有消息本地化
  机制（`{cm:...}` 只在向导里生效），控件 caption 由 `IsChineseUi()` 决定：
  `Pos('chinese', Lowercase(ActiveLanguage())) > 0`。中文语言包显示中文，
  其它语言（含 english 与未知语言）显示英文。**不要用 `GetUILanguage()`**：
  它返回 Windows 的 LANGID，不是安装器的活动语言。也不要退回中英双语拼接：
  两种语言混排既难看，又把说明文本撑得过高。
- 不涉及 HKLM 写入；`update.rs` 只**读取**系统 Internet Settings（代理），
  那是系统配置不是本软件数据，卸载不碰。
