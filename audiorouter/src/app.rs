//! 控制面板界面（windows-reactor 0.101 声明式模型）。
//!
//! windows-reactor 0.101 是 Elm 式架构：组件没有 `use_state`，状态是组件的
//! 普通字段，只能在 `update()` 收到消息后修改；`view()` 负责把当前状态渲染成
//! 声明树。因此本文件把旧版的「渲染函数 + SetState 回调」改写成
//! 「消息枚举 + update() 分派 + view() 构建」。
//!
//! 业务逻辑（控制器读写、配置草稿、后台检查）保持不变：
//! - 控件回调不再直接改状态，而是投递消息；
//! - `update()` 里做状态与控制器改动，随后框架自动重新渲染；
//! - 后台线程（服务推送、试听、更新检查）通过 `RenderSignal` 请求重绘。

use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

use parking_lot::Mutex;
use windows_reactor::*;

use app_core::controller::{AppController, StatusLevel};
use audio_core::router::ChannelMode;

use crate::events::RenderSignal;
use crate::window_utils;

/// 生成一个能正常弹出的悬浮提示（tooltip）。
///
/// `Tooltip::rich(...)` 走 reactor 的富文本分支：它会创建一个真正的
/// `ToolTip` 控件，并把 `TextBlock` 作为内容挂上去，WinUI 才能正常渲染。
pub(crate) fn hover_hint(text: &str) -> Tooltip {
    Tooltip::rich(TextBlock::new().text(text))
}

/// 更新状态机，用于设置页面的 UI 展示
#[derive(Clone, Default)]
pub enum UpdateState {
    #[default]
    Idle,
    Checking,
    UpToDate,
    Available {
        version: String,
        download_url: String,
        release_notes: String,
        file_size: u64,
    },
    Downloading {
        downloaded: u64,
        total: u64,
    },
    Ready(std::path::PathBuf),
    Failed(String),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum ThemeChoice {
    FollowSystem,
    Light,
    Dark,
}

/// 设置页里的布尔草稿项。
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum DraftFlag {
    StartWithWindows,
    Minimized,
    AutoRoute,
    CloseToTray,
    AutoUpdateCheck,
}

/// 组件的输入：创建组件时需要的外部依赖。
///
/// 0.101 的 `App::run_component` 接收 `Input`，组件在 `create()` 里拿到它。
/// `Input` 要求 `Clone + PartialEq`，而控制器持有互斥量不可比较，所以这里
/// 手动实现 `PartialEq`（按指针身份比较，等价于「同一个控制器」）。
pub struct RootInput {
    pub controller: Arc<Mutex<AppController>>,
    pub render: RenderSignal,
}

impl Clone for RootInput {
    fn clone(&self) -> Self {
        Self {
            controller: Arc::clone(&self.controller),
            render: self.render.clone(),
        }
    }
}

impl PartialEq for RootInput {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.controller, &other.controller)
    }
}

/// 组件消息：所有会改变组件状态的事件。
///
/// 控件回调只负责投递消息，状态的修改统一在 `update()` 里做 —— 这是
/// 0.101 的基本约定：状态只能在消息处理里变，渲染只读状态。
///
/// 消息处理完之后框架会重新调用 `view()`，因此界面自然跟着状态走；
/// 这替代了旧版的 `make_setter`（SetState 刷新句柄）。
#[derive(Clone)]
pub enum RootMessage {
    /// 导航项被选中（tag 为空表示框架内置的设置项）。
    NavSelected(Option<String>),
    /// 导航面板展开/收起。
    NavPaneOpenChanged(bool),
    /// 框架回报窗口的实际位置（含首次恢复出来的位置）。
    WindowPlacementChanged(WindowPlacement),

    /// 设置页的内联错误提示。
    SetSettingsError(Option<String>),
    /// 主题选择变化。
    SetThemeChoice(ThemeChoice),
    /// 首页：选择源设备。
    SelectSourceDevice(String),
    /// 首页：勾选/取消某个输出设备。
    SetOutputEnabled { device_id: String, enabled: bool },
    /// 首页：修改某个输出设备的声道模式。
    SetOutputChannelMode {
        device_id: String,
        mode: ChannelMode,
    },
    /// 首页：全选/清空输出设备。
    SetAllOutputsEnabled(bool),
    /// 首页：启停路由。
    ToggleRouting,
    /// 首页：在某个设备上试听提示音。
    TestSound {
        device_id: String,
        device_name: String,
    },
    /// 设置页：修改布尔草稿项。
    SetDraftFlag { flag: DraftFlag, value: bool },
    /// 设置页：清除全局热键。
    ClearDraftHotkey,
    /// 设置页：切换快捷键录制状态。
    ToggleHotkeyCapture,
    /// 设置页：修改语言。
    SetDraftLanguage(usize),
    /// 设置页：修改 backdrop。
    SetDraftBackdrop(usize),

    /// 设置页：开始检查更新。
    StartUpdateCheck,
    /// 设置页：开始下载更新。
    StartUpdateDownload {
        download_url: String,
        file_size: u64,
    },
    /// 只请求一次重绘（后台线程改了共享状态后用）。
    Refresh,
    /// GitHub 项点开后把侧栏选中项弹回原处。
    GitHubRevert,
    /// 窗口过程里的键盘快捷键（Ctrl+, / Esc）触发的导航动作。
    NavShortcut(window_utils::NavShortcut),
}

pub const NAV_TAG_HOME: &str = "home";
pub const NAV_TAG_SETTINGS: &str = "settings";
/// `NavigationViewItem.tag` 选中的内置 SettingsItem（框架固定字符串 "settings"）。
/// 我们在选择回调中通过排除法区分：
/// - tag == NAV_TAG_HOME        → 切到首页
/// - tag == NAV_TAG_GITHUB      → 打开仓库 URL（不导航）
/// - 其它（"settings" 或空串）  → 切到设置页
pub const NAV_TAG_GITHUB: &str = "github";
const GITHUB_REPO_URL: &str = "https://github.com/fangfuzha/AudioRouter";

/// 根组件：整个控制面板的根。
pub struct RootComponent {
    pub(crate) controller: Arc<Mutex<AppController>>,
    /// 跨线程重绘句柄：常驻服务推送状态后用它请求一次重绘。
    pub(crate) render: RenderSignal,
    /// 更新检查状态（后台线程写入，UI 线程读取）。
    pub(crate) update_state: Arc<Mutex<UpdateState>>,
    /// 更新操作的代数：每开始一次检查 / 下载就递增。
    ///
    /// 三个后台线程（启动静默检查、手动检查、下载）共享同一份
    /// `update_state`，没有代数保护时，先发起但后完成的线程会覆盖掉
    /// 更新的状态（例如安装包已就绪却又被旧的检查结果改回「可下载」）。
    update_generation: Arc<AtomicU64>,
    /// 上一次渲染时是不是处于「错误」状态，用来在错误刚发生时提示一次。
    error_notified: Arc<AtomicBool>,
    /// 侧栏的展开状态，与配置保持一致。
    ///
    /// windows-reactor 0.101 的 NavigationView 不会在加载模板时把
    /// `IsPaneOpen` 改回默认值，所以这里不需要「期望值 / 声明值」两套状态：
    /// 声明给框架的值直接就是它自己的状态，框架回调什么就采纳什么。
    pub(crate) nav_expanded: bool,
    /// 当前选中的导航项 tag。
    pub(crate) nav_selected: String,
    /// 进入设置页之前所在的页面：Esc 返回时用它。
    nav_before_settings: String,
    /// 设置页的内联错误提示（保存失败 / 热键被占用等）。
    pub(crate) settings_error: Option<String>,
    /// 快捷键录制提示（例如「至少要包含一个修饰键」）。
    pub(crate) hotkey_status: Option<String>,
    /// 主题选择。
    pub(crate) theme_choice: ThemeChoice,
    /// 正在把侧栏选中项从 GitHub 弹回原处。
    ///
    /// GitHub 项只是个链接：点开后框架会把它选中，与旧版「弹回之前那一项」
    /// 的表现不一致。这里用两段式声明（先声明选中 GitHub，再声明弹回）让
    /// 框架自己完成这次切换，避免直接操作框架内部状态。
    nav_revert: bool,
    /// 实际作用到窗口的主题。
    ///
    /// 「跟随系统」在 WinUI 里只能靠 `ElementTheme::Default` 表达，
    /// 而 Default 会继承框架默认主题（系统暗色下窗口背景会异常偏暗）。
    /// 旧版因此显式检测系统主题并设置 Light/Dark，这里沿用同一做法。
    pub(crate) effective_theme: WindowTheme,
    /// 当前作用到窗口的 backdrop。
    pub(crate) backdrop: SystemBackdrop,
    /// 启动时要恢复的窗口位置（窗口打开之前就准备好）。
    ///
    /// 交给框架的 `WindowVisuals::initial_placement`，框架会在窗口第一次
    /// 显示之前就把它摆到记忆的位置，窗口不会先停在默认位置再跳过去。
    pub(crate) initial_placement: Option<WindowPlacement>,
    /// 是否已经记录过一次「位置已恢复」，避免每次框架回报都打日志。
    placement_logged: bool,
    /// 标题栏材质是否已同步成功。
    ///
    /// view() 拿的是 &self，字段得走内部可变性（与 error_notified 同样的
    /// Arc<AtomicBool> 写法）。窗口（及其 HWND）在首帧之后才就绪，同步
    /// 失败时由 view() 每帧重试，成功后置位，避免逐帧刷 dwmapi。
    titlebar_applied: Arc<AtomicBool>,
    /// 快捷键捕获刚写入草稿：update 末尾统一实时落盘
    ///（apply_capture_result 在 match 之前执行，那时还没有可用 sender）。
    capture_dirty: bool,
}

impl RootComponent {
    /// 处理窗口过程捕获到的快捷键结果。
    ///
    /// 捕获发生在 UI 线程的窗口过程里，结果放在全局槽位；
    /// 捕获完成后会请求一次重绘，这里把结果取走并写进设置草稿。
    fn apply_capture_result(&mut self) {
        let Some(result) = window_utils::take_capture_result() else {
            return;
        };
        match result {
            window_utils::CaptureResult::Captured(hotkey) => {
                {
                    let mut c = self.controller.lock();
                    c.draft_general.global_hotkey = hotkey;
                }
                self.hotkey_status = None;
                self.capture_dirty = true;
            }
            window_utils::CaptureResult::NeedsModifier => {
                let text = {
                    let c = self.controller.lock();
                    c.i18n.t("HotkeyNeedsModifier").to_string()
                };
                self.hotkey_status = Some(text);
            }
        }
    }

    /// 试听：在指定设备上播放一段提示音。
    ///
    /// 播放是阻塞操作，放到后台线程执行；状态变化通过重绘句柄反馈到界面。
    fn test_sound(&self, device_id: String, device_name: String) {
        let controller = Arc::clone(&self.controller);
        let render = self.render.clone();
        std::thread::spawn(move || {
            {
                let mut c = controller.lock();
                let text = c
                    .i18n
                    .t("TestSoundPlaying")
                    .replace("{device}", &device_name);
                c.set_status(StatusLevel::Idle, text);
            }
            render.request();

            let result = audio_core::test_tone::play(&device_id);
            {
                let mut c = controller.lock();
                match result {
                    Ok(()) => {
                        let text = c.i18n.t("TestSoundDone").to_string();
                        c.set_status(StatusLevel::Ok, text);
                    }
                    Err(e) => {
                        let text = c
                            .i18n
                            .t("TestSoundFailed")
                            .replace("{error}", &e.to_string());
                        c.set_status(StatusLevel::Error, text);
                    }
                }
            }
            render.request();
        });
    }

    /// 后台检查更新：延迟 2 秒再查，避免影响启动速度。
    fn check_for_updates_in_background(&self) {
        let generation = self.begin_update_op();
        let state = Arc::clone(&self.update_state);
        let generation_shared = Arc::clone(&self.update_generation);
        let render = self.render.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(2));
            let new_state = match crate::update::check_for_updates() {
                crate::update::UpdateCheckResult::UpToDate => {
                    log::info!(
                        "Update check: already up to date (v{})",
                        crate::update::current_version()
                    );
                    UpdateState::UpToDate
                }
                crate::update::UpdateCheckResult::NewVersion {
                    version,
                    download_url,
                    release_notes,
                    file_size,
                } => {
                    log::info!("Update check: new version {version} available");
                    UpdateState::Available {
                        version,
                        download_url,
                        release_notes,
                        file_size,
                    }
                }
                crate::update::UpdateCheckResult::Failed(e) => {
                    log::warn!("Update check failed: {e}");
                    UpdateState::Failed(e)
                }
            };
            // 这 2 秒等待期间用户可能已经手动检查或开始下载：别覆盖新状态。
            if update_op_is_current(&generation_shared, generation) {
                *state.lock() = new_state;
            }
            render.request();
        });
    }
}

/// 这次更新操作是否仍是最新的一次（见 `RootComponent::begin_update_op`）。
fn update_op_is_current(generation_shared: &AtomicU64, generation: u64) -> bool {
    generation_shared.load(Ordering::SeqCst) == generation
}

/// Esc 的返回目标：只有当前在设置页时才返回「设置页之前的那一页」。
///
/// 在别的页面按 Esc 不产生导航，否则会莫名其妙地跳页。
fn settings_back_target<'a>(current: &str, before_settings: &'a str) -> Option<&'a str> {
    (current == NAV_TAG_SETTINGS).then_some(before_settings)
}

impl Component for RootComponent {
    type Input = RootInput;
    type Message = RootMessage;

    fn create(input: &Self::Input, context: &ComponentContext<Self>) -> Self {
        let initial_expanded = {
            let c = input.controller.lock();
            c.nav_pane_expanded()
        };
        let initial_backdrop = {
            let c = input.controller.lock();
            c.backdrop()
        };
        let auto_update_enabled = {
            let c = input.controller.lock();
            let handle = c.config_manager.handle();
            let enabled = handle.read().general.auto_update_check;
            enabled
        };
        let theme_choice = ThemeChoice::FollowSystem;
        let effective_theme = theme_for(theme_choice);

        // 快捷键捕获发生在窗口过程里（UI 线程），捕获完成后要重画一次，
        // 才能把新录到的组合键显示出来。这里注册一次全局回调。
        let render = input.render.clone();
        window_utils::set_capture_listener(Arc::new(move || {
            render.request();
        }));

        // 系统深浅色主题在运行中切换时，窗口过程收到 WM_SETTINGCHANGE 后
        // 通过这个回调请求一次重绘；Refresh 里再按当前选择重算主题。
        let render = input.render.clone();
        window_utils::set_theme_listener(Arc::new(move || {
            render.request();
        }));

        // Ctrl+, / Esc 在窗口过程（UI 线程）里到达，这里把动作转成组件消息，
        // 让导航状态仍然只由 update() 修改。
        let sender = context.sender();
        window_utils::set_nav_listener(Rc::new(move |action| {
            let _ = sender.send(RootMessage::NavShortcut(action));
        }));

        let component = Self {
            controller: Arc::clone(&input.controller),
            render: input.render.clone(),
            update_state: Arc::new(Mutex::new(UpdateState::Idle)),
            update_generation: Arc::new(AtomicU64::new(0)),
            error_notified: Arc::new(AtomicBool::new(false)),

            nav_expanded: initial_expanded,
            nav_selected: NAV_TAG_HOME.to_string(),
            nav_before_settings: NAV_TAG_HOME.to_string(),
            settings_error: None,
            hotkey_status: None,
            theme_choice,
            nav_revert: false,
            effective_theme,
            backdrop: system_backdrop(initial_backdrop),
            // 窗口位置必须在打开之前读出来：框架的 initial_placement 只认
            // 首次声明，之后再读就已经晚了。
            initial_placement: window_utils::initial_window_placement(),
            placement_logged: false,
            titlebar_applied: Arc::new(AtomicBool::new(false)),
            capture_dirty: false,
        };

        // 标题栏材质：WinUI 的 backdrop 只覆盖内容区，标题栏由 DWM 绘制且停在
        // 窗口创建时的默认值（Mica）。启动时按配置里的初始 backdrop 显式同步一次；
        // 窗口还没创建好时 find_hwnd() 拿不到句柄，函数内部安静跳过，由 view()
        // 的重试在窗口就绪后补齐。
        window_utils::apply_titlebar_backdrop(initial_backdrop);

        // 启动时后台静默检查更新（受配置控制）。
        if auto_update_enabled {
            component.check_for_updates_in_background();
        }

        component
    }

    fn update(&mut self, message: Self::Message, context: &ComponentContext<Self>) {
        // 捕获结果可能在任何一次重绘时到达（窗口过程写全局槽位），
        // 所以每条消息都先把它取走写进草稿。
        self.apply_capture_result();

        match message {
            RootMessage::Refresh => {
                // 系统主题变化也走 Refresh：只有「跟随系统」才需要重算，
                // 用户手动选定的浅色/深色不能被系统设置覆盖。
                if self.theme_choice == ThemeChoice::FollowSystem {
                    self.effective_theme = theme_for(self.theme_choice);
                }
            }
            RootMessage::NavSelected(tag) => {
                // 框架内置的 SettingsItem 没有我们声明的 Tag，回调收到的是 None
                // （或框架自己的字符串）；我们自己声明的项才有明确的 Tag。
                // 因此用排除法：只有主页和 GitHub 是「我们自己」的，
                // 其余（含 None 与空串）都当成点了设置项。
                let tag = tag.unwrap_or_default();
                log::info!("NavigationView selection changed, tag={tag:?}");
                if tag == NAV_TAG_GITHUB {
                    // GitHub 项只是个链接：打开仓库地址，并把侧栏选中项弹回原处。
                    open_url_in_browser(GITHUB_REPO_URL);
                    self.nav_revert = true;
                    let _ = context.sender().send(RootMessage::GitHubRevert);
                    return;
                }
                let target = if tag == NAV_TAG_HOME {
                    NAV_TAG_HOME
                } else {
                    NAV_TAG_SETTINGS
                };
                if target == self.nav_selected && !tag.is_empty() {
                    // 框架把我们自己声明的选中项回报了一遍：不是用户的新操作，
                    // 不改状态。（空 tag 是内置设置项，它只能由用户点击产生，
                    //   所以走下面的正常流程。）
                    return;
                }
                // 记录进入设置页之前所在的页面：Esc 返回时回到这里。
                // 只在「真正从别的页面切进来」时更新，设置页内部的重新选中
                // 不会把返回目标覆盖成设置页自己。
                if target == NAV_TAG_SETTINGS && self.nav_selected != NAV_TAG_SETTINGS {
                    self.nav_before_settings = self.nav_selected.clone();
                }
                // 离开设置页时结束快捷键录制，避免继续吞掉键盘输入；
                // 同时把热键草稿提交一次（输入过程中不逐字落盘，
                // 在离开页面这个出口统一校验保存）。
                window_utils::cancel_hotkey_capture();
                if target != NAV_TAG_SETTINGS {
                    self.live_save_settings(context);
                }
                self.nav_selected = target.to_string();
            }
            RootMessage::GitHubRevert => self.nav_revert = false,
            RootMessage::NavShortcut(action) => match action {
                window_utils::NavShortcut::OpenSettings => {
                    // 与点击设置项走同一条路径，复用其副作用（结束录制、保存）。
                    // 已经在设置页时由 NavSelected 的早退判断自然变成 no-op。
                    let _ = context
                        .sender()
                        .send(RootMessage::NavSelected(Some(NAV_TAG_SETTINGS.to_string())));
                }
                window_utils::NavShortcut::Back => {
                    if let Some(target) =
                        settings_back_target(&self.nav_selected, &self.nav_before_settings)
                    {
                        let _ = context
                            .sender()
                            .send(RootMessage::NavSelected(Some(target.to_string())));
                    }
                }
            },
            RootMessage::NavPaneOpenChanged(open) => {
                // windows-reactor 0.101 的 NavigationView 不会在加载模板时把
                // IsPaneOpen 改回默认值（0.100 会，旧版为此做过「让位再收敛」的
                // workaround）。这里直接把框架回调的值当作用户的操作采纳：
                // 既更新期望状态，也更新声明值（两者一致时 diff 不会重复下发
                // setter，框架的原生值已经是这个值）。
                self.nav_expanded = open;
                let mut c = self.controller.lock();
                c.set_nav_pane_expanded(open);
            }
            RootMessage::SetSettingsError(value) => self.settings_error = value,
            RootMessage::WindowPlacementChanged(placement) => {
                // 框架回报窗口的实际位置：这是窗口真正就绪的时刻。
                // 趁现在把窗口过程钩子装上（关闭到托盘 / Ctrl+W /
                // 位置记忆），不用再等下一次重绘。
                window_utils::install_window_hooks();
                if !self.placement_logged {
                    self.placement_logged = true;
                    log::info!(
                        "Restored window placement: {},{} {}x{}",
                        placement.x,
                        placement.y,
                        placement.width,
                        placement.height
                    );
                    if placement.maximized {
                        log::info!("Window opened maximized");
                    }
                }
            }
            RootMessage::SetThemeChoice(choice) => {
                self.theme_choice = choice;
                self.effective_theme = theme_for(choice);
            }
            RootMessage::SelectSourceDevice(device_id) => {
                let mut c = self.controller.lock();
                c.select_source_device(device_id);
            }
            RootMessage::SetOutputEnabled { device_id, enabled } => {
                let mut c = self.controller.lock();
                c.set_output_enabled(&device_id, enabled);
            }
            RootMessage::SetOutputChannelMode { device_id, mode } => {
                let mut c = self.controller.lock();
                c.set_output_channel_mode(&device_id, mode);
            }
            RootMessage::SetAllOutputsEnabled(enabled) => {
                let mut c = self.controller.lock();
                c.set_all_outputs_enabled(enabled);
            }
            RootMessage::ToggleRouting => {
                let mut c = self.controller.lock();
                if c.is_running {
                    c.stop_routing();
                } else {
                    c.start_routing();
                }
            }
            RootMessage::TestSound {
                device_id,
                device_name,
            } => self.test_sound(device_id, device_name),
            RootMessage::SetDraftFlag { flag, value } => {
                {
                    let mut c = self.controller.lock();
                    match flag {
                        DraftFlag::StartWithWindows => c.draft_general.start_with_windows = value,
                        DraftFlag::Minimized => c.draft_general.minimized = value,
                        DraftFlag::AutoRoute => c.draft_general.auto_route = value,
                        DraftFlag::CloseToTray => c.draft_general.close_to_tray = value,
                        DraftFlag::AutoUpdateCheck => c.draft_general.auto_update_check = value,
                    }
                }
                // 实时落盘：勾选即生效（自启注册表、托盘菜单随之更新）。
                self.live_save_settings(context);
            }
            RootMessage::ClearDraftHotkey => {
                {
                    let mut c = self.controller.lock();
                    c.draft_general.global_hotkey = String::new();
                }
                self.live_save_settings(context);
            }
            RootMessage::ToggleHotkeyCapture => {
                if window_utils::hotkey_capture_active() {
                    window_utils::cancel_hotkey_capture();
                } else {
                    // 开始录制前先提交一次草稿：用户可能刚改完文本框
                    // 没失焦，直接点「录制」——把未落盘的热键先存上。
                    self.live_save_settings(context);
                    window_utils::arm_hotkey_capture();
                }
            }
            RootMessage::SetDraftLanguage(index) => {
                let language = if index == 1 {
                    "zh".to_string()
                } else {
                    "en".to_string()
                };
                {
                    let mut c = self.controller.lock();
                    c.draft_general.language = language;
                }
                // 实时落盘：语言切换立即生效（控制器内切换 i18n locale，
                // 重绘后界面即用新语言；托盘菜单由 save 路径刷新）。
                self.live_save_settings(context);
            }
            RootMessage::SetDraftBackdrop(index) => {
                // 越界序号回落默认材质（与下拉列表同源，见 Backdrop::ALL）。
                let backdrop = config::config::Backdrop::from_index(index).unwrap_or_default();
                {
                    let mut c = self.controller.lock();
                    c.draft_general.backdrop = backdrop;
                }
                // 实时预览 + 实时落盘：改动立即可见，也立即写进配置。
                self.backdrop = system_backdrop(backdrop);
                // 标题栏材质同步：内容区 backdrop 变了，DWM 绘制的标题栏
                // 不会自己跟着变，这里显式下发一次。
                window_utils::apply_titlebar_backdrop(backdrop);
                self.live_save_settings(context);
            }
            RootMessage::StartUpdateCheck => self.start_update_check(),
            RootMessage::StartUpdateDownload {
                download_url,
                file_size,
            } => self.start_update_download(download_url, file_size),
        }

        // 快捷键捕获刚写入草稿：在这里统一实时落盘（热键立即生效）。
        if self.capture_dirty {
            self.capture_dirty = false;
            self.live_save_settings(context);
        }
    }

    fn view(&self, _input: &Self::Input, context: &mut ViewContext<Self>) -> View {
        // 把「投递刷新消息」的能力交给跨线程重绘句柄：后台线程投递刷新消息后，
        // 组件会收到消息并重新渲染。消息在组件线程上构造，
        // 因此 RootMessage 不需要是 Send。
        let completion = context.completion();
        self.render.attach(move |_seq| {
            let _ = completion
                .clone()
                .complete_with(move || RootMessage::Refresh);
        });

        // 路由在服务进程里失败时，状态是服务推过来的。窗口若隐藏着
        //（启动时最小化），界面上的提示根本看不到，闪烁任务栏图标提醒用户。
        // 只在「刚刚变成错误状态」时闪一次，避免一直闪。
        let status_is_error = {
            let c = self.controller.lock();
            c.status_level == StatusLevel::Error
        };
        if status_is_error {
            if !self.error_notified.swap(true, Ordering::SeqCst) {
                window_utils::flash_window_if_hidden();
            }
        } else {
            self.error_notified.store(false, Ordering::SeqCst);
        }

        // 窗口钩子：WinUI 的窗口标题在首帧之后才就绪，这里每帧尝试，
        // 直到成功（成功后内部直接返回，开销可忽略）。
        // 位置恢复不用在这里做：框架的 initial_placement 在窗口显示前
        // 就已经把它摆到记忆的位置了。
        window_utils::install_window_hooks();

        // 标题栏材质：与窗口钩子同理，HWND 在首帧之后才就绪，成功前每帧
        // 重试一次；控制器里的 backdrop 是同步的单一来源（草稿实时落盘）。
        if !self.titlebar_applied.load(Ordering::SeqCst)
            && window_utils::apply_titlebar_backdrop({
                let c = self.controller.lock();
                c.backdrop()
            })
        {
            self.titlebar_applied.store(true, Ordering::SeqCst);
        }

        // 一次性副作用：向 Application.Resources 注入 Pane 背景覆盖资源，
        // 这样 NavigationView 的 Pane 背景才能在亮/暗主题下都正确。
        // 该函数自身幂等（内部用 Once），这里每帧调用无副作用。
        crate::pane_bg_override::install_pane_background_overrides();

        crate::views::main_app(self, context)
    }
}

impl RootComponent {
    /// 设置页实时保存：任何改动（勾选、语言、背景、热键失焦）都走这里。
    ///
    /// 与旧版「保存」按钮的区别：失败时不离开设置页（设置本来就在
    /// 页面上），只显示错误；成功时清掉错误提示。写盘、写自启注册表、
    /// 热键同步给常驻服务、托盘菜单刷新都在控制器里完成。
    fn live_save_settings(&mut self, context: &ComponentContext<Self>) {
        // 控制器内部会先校验热键格式：非法时不写盘，把错误文本推回来。
        let result = {
            let mut c = self.controller.lock();
            c.save_general_config()
        };
        match result {
            Ok(_) => {
                let _ = context.sender().send(RootMessage::SetSettingsError(None));
            }
            Err(error) => {
                let text = {
                    let c = self.controller.lock();
                    c.i18n.t("SaveFailed").replace("{error}", &error)
                };
                let _ = context
                    .sender()
                    .send(RootMessage::SetSettingsError(Some(text)));
            }
        }
    }

    /// 开始一次更新操作，返回它的代数。
    ///
    /// 代数之后的写状态都要先比对：只有最晚发起的那次操作才允许改
    /// `update_state`，否则慢的旧线程会把新状态覆盖掉。
    fn begin_update_op(&self) -> u64 {
        self.update_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// 设置页「检查更新」。
    fn start_update_check(&self) {
        let generation = self.begin_update_op();
        *self.update_state.lock() = UpdateState::Checking;
        let state = Arc::clone(&self.update_state);
        let generation_shared = Arc::clone(&self.update_generation);
        let render = self.render.clone();
        std::thread::spawn(move || {
            let result = crate::update::check_for_updates();
            let new_state = match result {
                crate::update::UpdateCheckResult::UpToDate => UpdateState::UpToDate,
                crate::update::UpdateCheckResult::NewVersion {
                    version,
                    download_url,
                    release_notes,
                    file_size,
                } => UpdateState::Available {
                    version,
                    download_url,
                    release_notes,
                    file_size,
                },
                crate::update::UpdateCheckResult::Failed(e) => UpdateState::Failed(e),
            };
            // 期间又发起了新的检查 / 下载：这次结果已过时，丢掉。
            if update_op_is_current(&generation_shared, generation) {
                *state.lock() = new_state;
            }
            render.request();
        });
    }

    /// 设置页「下载更新」。
    fn start_update_download(&self, download_url: String, file_size: u64) {
        let generation = self.begin_update_op();
        let state = Arc::clone(&self.update_state);
        let generation_shared = Arc::clone(&self.update_generation);
        let render = self.render.clone();
        *state.lock() = UpdateState::Downloading {
            downloaded: 0,
            total: file_size,
        };

        std::thread::spawn(move || {
            // 进度按百分比变化触发重绘，避免每个数据块都刷新 UI。
            let last_percent = std::cell::Cell::new(u64::MAX);
            let sc = Arc::clone(&state);
            let sg = Arc::clone(&generation_shared);
            let rc = render.clone();
            let result = crate::update::download_installer(&download_url, move |d, t| {
                // 这次下载已被更新的一次操作取代：不再写进度。
                if !update_op_is_current(&sg, generation) {
                    return;
                }
                let percent = d.saturating_mul(100).checked_div(t).unwrap_or(0);
                if percent == last_percent.get() {
                    return;
                }
                last_percent.set(percent);

                let mut s = sc.lock();
                if let UpdateState::Downloading {
                    ref mut downloaded,
                    ref mut total,
                } = *s
                {
                    *downloaded = d;
                    if t > 0 {
                        *total = t;
                    }
                }
                drop(s);
                rc.request();
            });
            let new_state = match result {
                Ok(path) => UpdateState::Ready(path),
                Err(e) => UpdateState::Failed(e.to_string()),
            };
            if update_op_is_current(&generation_shared, generation) {
                *state.lock() = new_state;
            }
            render.request();
        });
    }
}

/// 主题选择对应的窗口主题。
///
/// 「跟随系统」不直接用 `WindowTheme::System`：WinUI 的 Default 主题会继承
/// 框架默认主题，系统暗色下窗口背景会异常偏暗。旧版因此显式检测系统主题，
/// 这里沿用同一做法：跟随系统时按检测结果给出 Light/Dark。
pub fn theme_for(choice: ThemeChoice) -> WindowTheme {
    theme_for_system(choice, detect_system_is_dark())
}

/// 主题选择的纯映射：把「系统当前是不是深色」作为入参，便于单测。
///
/// 只有「跟随系统」才看系统深浅；手动选择始终以用户选择为准。
fn theme_for_system(choice: ThemeChoice, system_is_dark: bool) -> WindowTheme {
    match choice {
        ThemeChoice::FollowSystem => {
            if system_is_dark {
                WindowTheme::Dark
            } else {
                WindowTheme::Light
            }
        }
        ThemeChoice::Light => WindowTheme::Light,
        ThemeChoice::Dark => WindowTheme::Dark,
    }
}

/// 配置里的 backdrop 枚举 → reactor 的窗口 backdrop。
pub fn system_backdrop(backdrop: config::config::Backdrop) -> SystemBackdrop {
    match backdrop {
        config::config::Backdrop::Mica => SystemBackdrop::Mica,
        config::config::Backdrop::MicaAlt => SystemBackdrop::MicaAlt,
        config::config::Backdrop::Acrylic => SystemBackdrop::Acrylic,
    }
}

/// 检测系统当前是不是暗色主题。
///
/// 用 WinRT 的 `UISettings::GetColorValue(UIColorType::Background)` 读系统
/// 背景色，按亮度判断深浅（亮度 < 0.5 视为深色），跟随系统深浅色设置。
pub fn detect_system_is_dark() -> bool {
    use windows::UI::ViewManagement::{UIColorType, UISettings};

    // SAFETY: UISettings::new() 走 WinRT 激活，GetColorValue 是只读查询。
    let Ok(settings) = UISettings::new() else {
        return false;
    };
    let Ok(color) = settings.GetColorValue(UIColorType::Background) else {
        return false;
    };
    // sRGB 加权亮度：背景色亮度低于一半即视为深色主题。
    let luminance =
        (color.R as f64 * 0.299 + color.G as f64 * 0.587 + color.B as f64 * 0.114) / 255.0;
    luminance < 0.5
}

pub fn open_url_in_browser(url: &str) {
    #[cfg(target_os = "windows")]
    {
        // 直接调 ShellExecuteW 让 Shell 用默认浏览器打开。
        // 以前用 `cmd /C start` 会先弹出一个控制台窗口（闪一下才开浏览器），
        // 因为 start 是 cmd 的内建命令，必须借一个控制台进程来执行。
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

        fn wide(s: &str) -> Vec<u16> {
            s.encode_utf16().chain(std::iter::once(0)).collect()
        }

        let operation = wide("open");
        let file = wide(url);
        let result = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if result as isize <= 32 {
            log::warn!("ShellExecuteW failed for {url} (code {})", result as isize);
        }
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(not(target_os = "windows"), not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 主题选择的映射：跟随系统时按系统深浅，手选时始终以选择为准。
    ///
    /// 运行中切换系统主题会触发 Refresh，此映射决定重算结果——手选浅色时
    /// 系统变深不能把窗口带成深色。
    #[test]
    fn theme_for_system_maps_choices() {
        assert!(matches!(
            theme_for_system(ThemeChoice::FollowSystem, true),
            WindowTheme::Dark
        ));
        assert!(matches!(
            theme_for_system(ThemeChoice::FollowSystem, false),
            WindowTheme::Light
        ));
        assert!(matches!(
            theme_for_system(ThemeChoice::Light, true),
            WindowTheme::Light
        ));
        assert!(matches!(
            theme_for_system(ThemeChoice::Dark, false),
            WindowTheme::Dark
        ));
    }

    /// Esc 在设置页生效：返回进入设置页之前的那一页。
    #[test]
    fn settings_back_target_returns_previous_page_from_settings() {
        assert_eq!(
            settings_back_target(NAV_TAG_SETTINGS, NAV_TAG_HOME),
            Some(NAV_TAG_HOME)
        );
    }

    /// 不在设置页时 Esc 不导航。
    #[test]
    fn settings_back_target_is_none_outside_settings() {
        assert_eq!(settings_back_target(NAV_TAG_HOME, NAV_TAG_HOME), None);
    }

    /// 默认返回目标是首页：create() 用 NAV_TAG_HOME 初始化
    /// nav_before_settings，从首页进入设置页后按 Esc 应回到首页。
    #[test]
    fn nav_before_settings_defaults_to_home() {
        assert_eq!(
            settings_back_target(NAV_TAG_SETTINGS, NAV_TAG_HOME),
            Some(NAV_TAG_HOME)
        );
        assert_ne!(NAV_TAG_HOME, NAV_TAG_SETTINGS);
    }
}
