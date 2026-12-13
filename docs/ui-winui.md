# WinUI 3 界面：设计与改动记录

> 侧边栏、主页、设置页、托盘、首次启动语言，以及一次把进程打挂的崩溃。
> 原则性的约束见 [invariants.md](invariants.md)。

## 2026-12-13：动态跟随系统深浅色主题

- **运行中跟随系统主题**：设置里选「跟随系统」时，系统切换深浅色后窗口
  立即跟着变；启动时的一次性检测不够。主窗口子类化过程处理
  `WM_SETTINGCHANGE`，只有 lParam 区域名为 `ImmersiveColorSet`（大小写
  不敏感）才代表颜色/主题变化，通过 `THEME_LISTENER` 回调请求一次重绘；
  `RootMessage::Refresh` 在「跟随系统」下重算 `effective_theme`，手选
  浅色/深色的用户选择不受系统设置影响。主题映射拆出纯函数
  `theme_for_system(choice, system_is_dark)` 便于单测。

## 2026-12-11：多余实现清理（零行为变更）

- **text_metrics.rs 去掉 GDI 兜底**：DirectWrite 主路径稳定后 GDI
  `GetTextExtentPoint32W` 兜底不可达，整段删除（含 windows-sys 的 GDI
  feature），失败时退回按字符数估算；字体、layout 参数与 metrics 提取
  全部不变，测量数值不变。
- **系统深浅色检测改用 WinRT `UISettings`**：`detect_system_is_dark()`
  不再走 dark-light crate，改读 `GetColorValue(UIColorType::Background)`
  按亮度判断（< 0.5 为深色），dark-light 依赖随之删除。
- **主窗口尺寸合一**：980×720 / 最小 640×480 收进 views.rs 的常量，
  ui_host.rs 的启动策略与每帧 WindowVisuals 共用同一处。

## 2026-12-11：侧栏宽度按最长导航项自适应

- **展开宽度不再是写死的 240**：WinUI 的 `NavigationView` 没有「按内容自适应
  pane 宽度」的 API（`OpenPaneLength` 只收固定值），所以新增
  `audiorouter/src/text_metrics.rs`，量出每条导航项文字在 14 DIP 下的渲染
  宽度，取最宽的一条，加上固定占用——按 WinUI 上游模板链推导（项边距
  4 + 图标列 40（SmallerIconWidth = CompactPaneLength−8）+ ContentGrid
  右 14 + ContentPresenter 8 + 项 Padding 4×2，左右共 80 DIP），作为
  `open_pane_length`，并夹到 [120, 320] DIP。实测中文界面「GitHub 仓库」=
  71.8 DIP → 侧栏约 152 DIP。固定占用不是拍脑袋的数，勘误过两轮：
  68（漏图标列公式）→ 72（漏项 Padding）→ 80 才对；每轮「库」字都被切
  一半，因为文字可用区始终恰好等于量测值、零余量。教训：模板链要
  逐层读全，Padding 与 Margin 是两笔账。
- **设置页没有「保存/取消」按钮，全部实时更改**：勾选、语言切换、
  backdrop 改动一发生就落盘（`live_save_settings` → 控制器写配置、
  写自启注册表、同步热键给常驻服务、刷新托盘菜单）；热键文本框逐字
  只写草稿，在「离开设置页 / 点录制 / 清除 / 捕获完成」四个出口统一
  校验落盘（逐字落盘会把光标弹走，且输入中间态格式非法）；非法热键
  只报错不落盘。草稿机制（`begin_settings_edit` / `settings_dirty` /
  「有未保存的修改」提示）随之删除——代价是没有撤销，误点立即生效。
- **主路径是 DirectWrite，不是 GDI**：WinUI 渲染文字用的就是 DirectWrite，
  走 `IDWriteTextLayout::GetMetrics` 量出来的宽度就是实际渲染宽度，零余量
  也不会切字（曾用 GDI `GetTextExtentPoint32W` 量，与 DirectWrite 差几个
  DIP，「库」字被切一半；换引擎后差异从源头消失，安全余量随之删掉）。
  DirectWrite 不可用时退回 GDI 估算，只作兜底。
- **度量字体按内容选**：含中文用「Microsoft YaHei UI」（中文界面默认字体），
  纯西文用「Segoe UI Variable Text」。用雅黑量西文会把宽度算大，侧栏虚胖。
- **字号换算分母是 96 不是 72**：WinUI 的 `FontSize` 单位是 DIP（1/96 英寸），
  按点数（72）换算会把字号放大 33%。
- **内置 SettingsItem 的文字读不到**：框架用系统语言给出「设置 / Settings」，
  于是把两个词条都量一遍取较宽的，保证任何系统语言下都放得下。

## 2026-12-11：侧栏文字与悬浮提示

- **汉堡按钮旁的标题被移除**：不再声明 `NavigationView::pane_title`，
  侧栏顶部只剩框架自绘的折叠按钮（它自带「关闭导航 / 打开导航」提示）。
- **主页入口改名**：侧栏「主页」菜单项与首页大标题都用新的 `Home` 词条
  （中文「主页」/ 英文「Home」），不再复用 `AppTitle`；`AppTitle`
  继续用于托盘与窗口标题。
- **侧栏项补上悬浮提示**：主页与 GitHub 两项加了 `tooltip`，
  侧栏折叠成图标时能看出是哪一项。框架自带的设置项与折叠按钮保持原生提示。

## 2026-11-18：Four UI complaints fixed in one pass

- **Sidebar keeps the 0.3.12 native look and now persists its state.** The
  pane is the framework `NavigationView`; its built-in `PaneToggleButton`
  (AutomationId `TogglePaneButton`) draws the hamburger at the **top of the
  pane, above 主页**, and the framework swaps the glyph itself. The expand
  state is read back through `NavigationView::on_is_pane_open_changed`
  (windows-reactor PR #4782), stored in `general.nav_pane_expanded`
  (`settings.toml`) and restored on the next start. The `windows-reactor`
  git pin moved from `3415ce9` (2026-08-02) to `a48e42e` (2026-08-05, the
  merge that added the pane callback), since moved to crates.io 0.101.0 where
  the callback is spelled `on_is_pane_open_changed`.
- **Channel-mode explanation is tooltip-only.** The always-on line under each
  output row is gone; the ComboBox carries it as `ToolTipService` content
  (`.tooltip_with(hover_hint(&selected_desc))`), so it appears on hover only.
- **Output device list re-laid out.** Rows are a 4-column Grid
  `[Auto, STAR, Pixel(150), Auto]` (checkbox / name+state / mode combo /
  试听), vertically centered, with a `DividerStroke` bottom border and 8px
  inner padding; the list `spacing` is 0 so the rows read as one table.
- **「全局热键」→「打开窗口快捷键」** in both locales, and the shortcut can
  now be **captured from the keyboard** with a 录制 button. `windows-reactor`
  exposes no `KeyDown` event, so capture runs on a **low-level keyboard hook**
  (`WH_KEYBOARD_LL`) installed on the UI thread while recording; the window
  procedure stays as a fallback.

## 2026-11-17：Main window, settings page and tray usability pass (v0.3.13)

- **Main window**: the status line became a semantic `InfoBar` (Ok / Warning /
  Error), the source device combo shows a placeholder until a device is picked,
  every output row has a **试听** button (plays a test tone on that device from
  a background thread), the selected channel mode is spelled out under the row
  (since 2026-11-18 it is a hover tooltip instead), active outputs are marked "● 输出中", and the
  header shows how many outputs are checked.
- **Settings page**: the page scrolls, saving a bad global hotkey now shows an
  inline `InfoBar` instead of failing silently, unsaved edits are flagged, and a
  **诊断** section opens the config / log folders and shows the version.
- **Tray**: a status line plus enabled/disabled start/stop entries and a
  tooltip mirror the router state; the menu is only rewritten when the state
  actually changes.
- **Navigation**: the framework's own pane-toggle button has no event
  callback, so the whole pane is now drawn by hand (see 2026-11-18); the
  expanded state is persisted in `settings.toml`.
- **Background failures**: no balloon API in the tray, so a failed route
  flashes the window (`FLASHW_ALL`) when the window is hidden.

## 2026-11-16：Tray hide → show no longer kills the app

**Tray hide → show no longer kills the app.** The keyboard-focus window
subclassing used two fixed slots (`MAIN_WNDPROC` / `KEYBOARD_WNDPROC`),
and the focus window could be subclassed **twice**. Hiding the window and
showing it again makes WinUI 3 rebuild the keyboard-focus window; when the
focus switched back to the original window, the second `SetWindowLongPtrW`
returned our own `subclass_wndproc`, which was then saved as if it were
the original window procedure. Every message to that window recursed forever,
the stack overflowed, and the process died with
`STATUS_FATAL_USER_CALLBACK_EXCEPTION` (0xc000041d) — visible in the
Windows event log as APPCRASH in `ntdll.dll` / `USER32.dll`. The
original window procedure is now tracked per window, a window is never
subclassed twice, and the previous focus window is restored when the focus
moves.

实现细节见 `SubclassRegistry`（`audiorouter/src/window_utils.rs`），
不变量见 [invariants.md](invariants.md#四线程窗口与托盘)。

### First-launch language now follows the system UI language

- `app_core::i18n::detect_system_locale()` reads the user's UI language via
  `GetUserDefaultUILanguage` — the same source Inno Setup uses with its default
  `LanguageDetectionMethod=uilanguage` — and maps it to `zh` / `en`.
- `ConfigManager::load_with_default_language()` applies that language **only**
  when `settings.toml` does not exist yet. An existing config is never
  rewritten, so a language picked in the settings UI survives restarts and
  upgrades.
