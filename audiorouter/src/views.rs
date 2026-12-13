//! 控制面板的视图构建（windows-reactor 0.101 声明式 API）。
//!
//! 每个函数只负责把当前状态变成一棵声明树，不修改任何状态：控件回调只投递
//! RootMessage，状态与控制器改动由 RootComponent::update() 处理，处理完之后
//! 框架自动重新渲染。
//!
//! 布局与文案与旧版保持一致：
//! - 首页：标题、源设备下拉、输出设备列表（全选/清空、逐行勾选、声道模式、试听）、
//!   启停按钮、状态提示条；
//! - 设置页：常规选项卡片、全局热键录制、语言/主题/backdrop、更新区域、诊断区域。

use std::rc::Rc;
use std::sync::Arc;

use parking_lot::Mutex;
use windows_reactor::*;

use app_core::controller::{StartBlock, StatusLevel};
use audio_core::router::ChannelMode;

use crate::app::{
    detect_system_is_dark, hover_hint, DraftFlag, RootComponent, RootMessage, ThemeChoice,
    UpdateState, NAV_TAG_GITHUB, NAV_TAG_HOME, NAV_TAG_SETTINGS,
};
use crate::text_metrics;
use crate::window_utils;

// 主窗口尺寸：客户区 980×720，最小 640×480。
// 启动期窗口策略（ui_host.rs 的 WindowPolicy）与每帧声明的 WindowVisuals
// 共用这一处，禁止两处各写一份。
pub(crate) const WINDOW_CLIENT_WIDTH: f64 = 980.0;
pub(crate) const WINDOW_CLIENT_HEIGHT: f64 = 720.0;
pub(crate) const WINDOW_MIN_CLIENT_WIDTH: f64 = 640.0;
pub(crate) const WINDOW_MIN_CLIENT_HEIGHT: f64 = 480.0;

// 侧栏展开宽度（open_pane_length）的计算依据：
// NavigationView 没有「按内容自适应 pane 宽度」的 API，OpenPaneLength 只收
// 固定值，所以展开宽度按「最宽导航项文字 + 固定占用」算出来。
// 固定占用按 WinUI 上游模板链推导（microsoft/microsoft-ui-xaml main，
// 与本应用钉的 WindowsAppRuntime 2.6 同源；文字宽度由 DirectWrite 量出，
// 与渲染同一引擎，量多少就是渲染多少，不需要安全余量）：
// - NavigationViewItemButtonMargin = 4,2：项左右各 4
// - 图标列 = SmallerIconWidth = CompactPaneLength(48) - 8 = 40
//   （NavigationViewItemPresenter.cpp：SmallerIconWidth = max(0, len - 8)）
// - ContentGrid 右边距 14；ContentPresenter 边距 4,-1,8,-1
// - NavigationViewPaneContentGridMargin = -1,3：左右各 -1，
//   内容探出边线、不占宽度
// 合计 80 DIP。估小会让最长的一条被截断（「GitHub 仓库」的「库」曾被切
// 一半：72 版漏了项 Padding，实测仍切；补上 Padding 后 80 才够）。
const NAV_ITEM_LEFT_DIP: f64 = 4.0 + 40.0 + 4.0 + 4.0 - 1.0;
const NAV_ITEM_RIGHT_DIP: f64 = 8.0 + 4.0 + 14.0 + 4.0 - 1.0;
// 夹取区间：文字特别短时别让侧栏过窄，特别长时别超出窗口比例。
const MIN_OPEN_PANE_LENGTH: f64 = 120.0;
const MAX_OPEN_PANE_LENGTH: f64 = 320.0;

/// 声道模式下拉框的一项：模式 + 显示名 / 说明的 i18n key。
///
/// 显示文案不进这张表（文案归 i18n 所有），表里只放 key 与枚举值，
/// 这样「UI 顺序 ↔ ChannelMode」的映射可以脱离 i18n 单元测试。
pub(crate) struct ChannelModeEntry {
    pub mode: ChannelMode,
    pub label_key: &'static str,
    pub desc_key: &'static str,
}

/// 声道模式下拉框的驱动表，顺序与 `ChannelMode::ALL` 一致。
///
/// 原来 items 与 descriptions 是两个平行数组，序号必须手工保持一致；
/// 现在一张表驱动，新增枚举变体时只在这里加一行，UI 序号映射自动跟上。
pub(crate) fn channel_mode_table() -> &'static [ChannelModeEntry] {
    static TABLE: &[ChannelModeEntry] = &[
        ChannelModeEntry {
            mode: ChannelMode::Stereo,
            label_key: "channelModes.Stereo",
            desc_key: "channelModeDesc.Stereo",
        },
        ChannelModeEntry {
            mode: ChannelMode::LeftMono,
            label_key: "channelModes.LeftMono",
            desc_key: "channelModeDesc.LeftMono",
        },
        ChannelModeEntry {
            mode: ChannelMode::RightMono,
            label_key: "channelModes.RightMono",
            desc_key: "channelModeDesc.RightMono",
        },
        ChannelModeEntry {
            mode: ChannelMode::Mono,
            label_key: "channelModes.Mono",
            desc_key: "channelModeDesc.Mono",
        },
        ChannelModeEntry {
            mode: ChannelMode::Swap,
            label_key: "channelModes.Swap",
            desc_key: "channelModeDesc.Swap",
        },
        ChannelModeEntry {
            mode: ChannelMode::LeftOnly,
            label_key: "channelModes.LeftOnly",
            desc_key: "channelModeDesc.LeftOnly",
        },
        ChannelModeEntry {
            mode: ChannelMode::RightOnly,
            label_key: "channelModes.RightOnly",
            desc_key: "channelModeDesc.RightOnly",
        },
    ];
    TABLE
}

/// UI 下拉框序号 → `ChannelMode`，查表实现。
///
/// UI 表 `channel_mode_table()` 的顺序必须与 `ChannelMode::ALL` 一致
/// （由单测 `channel_mode_table_matches_all_order` 守住），
/// 因此这里查表与 `ChannelMode::from_index` 等价。
/// 越界回落 0 号位 Stereo。
pub(crate) fn channel_mode_from_index(index: usize) -> ChannelMode {
    channel_mode_table()
        .get(index)
        .map(|entry| entry.mode)
        .unwrap_or(ChannelMode::Stereo)
}

/// 根视图：导航栏 + 当前页面。
pub fn main_app(root: &RootComponent, context: &mut ViewContext<RootComponent>) -> View {
    let controller = Arc::clone(&root.controller);
    let i18n = {
        let c = controller.lock();
        c.i18n.clone()
    };

    // 窗口外观：尺寸、最小尺寸、图标、backdrop、主题。
    // backdrop 与主题在每次渲染时重新声明：框架比对新旧值，只在变化时下发，
    // 所以设置页里改 backdrop / 主题能实时生效。
    let visuals = WindowVisuals::new()
        .client_size(WINDOW_CLIENT_WIDTH, WINDOW_CLIENT_HEIGHT)
        .constraints(WindowConstraints {
            min_width: Some(WINDOW_MIN_CLIENT_WIDTH),
            min_height: Some(WINDOW_MIN_CLIENT_HEIGHT),
            ..Default::default()
        })
        .backdrop(root.backdrop)
        .theme(root.effective_theme);
    // 启动位置：框架只在**首次**声明时读它，那一次正好发生在窗口显示之前，
    // 所以窗口一出现就在记忆的位置，不会先停在默认位置再跳过去。
    let visuals = match root.initial_placement {
        Some(placement) => visuals.initial_placement(placement),
        None => visuals,
    };
    let icon_path = crate::resolve_asset_path("assets/icon.ico");
    let visuals = if icon_path.is_file() {
        visuals.icon(icon_path.to_string_lossy().to_string())
    } else {
        log::warn!("Window icon not found: {}", icon_path.display());
        visuals
    };
    context.window_visuals(visuals);

    // 订阅窗口位置变化：框架会在窗口就绪时回报一次实际位置，
    // 那是装窗口过程钩子（关闭到托盘 / Ctrl+W / 位置记忆）的最早时机，
    // 不用再等下一次重绘。必须每帧都声明，否则框架会认为观察者被移除。
    let on_placement = context
        .callback(|placement: WindowPlacement| RootMessage::WindowPlacementChanged(placement));
    context.on_window_placement(on_placement);

    // GitHub 图标随主题切换深浅两版 SVG，保证在任意主题背景下都看得见。
    let is_dark = match root.theme_choice {
        ThemeChoice::Dark => true,
        ThemeChoice::Light | ThemeChoice::FollowSystem => detect_system_is_dark(),
    };
    let svg_name = if is_dark {
        "assets/github-dark.svg"
    } else {
        "assets/github-light.svg"
    };
    let github_icon_uri = {
        let path = crate::resolve_asset_path(svg_name);
        format!("file:///{}", path.to_string_lossy().replace('\\', "/"))
    };
    let github_icon = match Icon::image_uri(github_icon_uri) {
        Ok(icon) => icon,
        Err(error) => {
            log::warn!("Failed to load GitHub icon: {error}");
            Icon::symbol(Symbol::Home)
        }
    };

    // 导航项：主页 / GitHub 仓库。
    // 设置入口用框架内置的 SettingsItem（显示在侧栏底部）。
    let menu_items = vec![
        NavigationViewItem::new()
            .tag(NAV_TAG_HOME)
            // 提示挂在两处：项本身（折叠成图标时生效）与项内文字
            // （展开态直接悬停在文字上时生效）。
            .content(
                TextBlock::new()
                    .text(i18n.t("Home"))
                    .tooltip(i18n.t("Home")),
            )
            .icon(Icon::symbol(Symbol::Home))
            .is_selected(root.nav_selected == NAV_TAG_HOME)
            .tooltip(i18n.t("Home")),
        NavigationViewItem::new()
            .tag(NAV_TAG_GITHUB)
            .content(
                TextBlock::new()
                    .text(i18n.t("GitHub"))
                    .tooltip(i18n.t("GitHub")),
            )
            .icon(github_icon)
            // 它只是个链接：点了要能被框架选中（否则框架不会派发选中事件，
            // 我们就收不到这个 tag，链接打不开）。选中后由 app.rs 打开地址，
            // 再由框架把我们声明的选中项写回去，视觉上弹回原来那一项。
            .is_selected(false)
            .tooltip(i18n.t("GitHub")),
    ];

    // 侧栏展开宽度：按侧栏里最长的一条导航项文字算，让侧栏刚好放下文字。
    // 内置 SettingsItem 的文字由系统语言决定（"设置" / "Settings"），读不到
    // 实际文本，就把中英两个词条都量一遍、取较宽的：无论系统语言是什么都放得下。
    // 临时 I18n 必须先绑成局部变量：t() 返回的 &str 借自它，
    // 直接内联调用会让临时值在本语句末尾就释放。
    let settings_i18n_zh = app_core::i18n::I18n::new(app_core::i18n::LOCALE_ZH);
    let settings_i18n_en = app_core::i18n::I18n::new(app_core::i18n::LOCALE_EN);
    let settings_candidates = [
        settings_i18n_zh.t("Settings"),
        settings_i18n_en.t("Settings"),
    ];
    let widest_text = [
        i18n.t("Home"),
        i18n.t("GitHub"),
        settings_candidates[0],
        settings_candidates[1],
    ]
    .into_iter()
    .map(text_metrics::nav_item_text_width)
    .fold(0.0_f64, f64::max);
    // 最宽文字 + 固定占用（左右共 80 DIP，按上游模板链推导），夹到 [120, 320]。
    // 文字宽度走 DirectWrite 量出（WinUI 渲染同一引擎），就是实际渲染宽度。
    // 官方 WinUI NavigationView 无自适应 pane 宽度 API，此常量为推算值，勿再尝试改为自适应。
    let open_pane_length = (widest_text + NAV_ITEM_LEFT_DIP + NAV_ITEM_RIGHT_DIP)
        .clamp(MIN_OPEN_PANE_LENGTH, MAX_OPEN_PANE_LENGTH);

    let body: View = if root.nav_selected == NAV_TAG_SETTINGS {
        settings_page(root, context)
    } else {
        home_page(root, context)
    };

    let nav: View =
        NavigationView::new()
            .menu_items(menu_items)
            // 设置入口：框架内置的 SettingsItem（标题与图标由框架按系统语言给出）。
            // 旧版用的就是它，这里保持一致。
            .is_settings_visible(true)
            .pane_display_mode(NavigationViewPaneDisplayMode::Left)
            .open_pane_length(open_pane_length)
            .is_pane_open(root.nav_expanded)
            .is_back_button_visible(NavigationViewBackButtonVisible::Collapsed)
            .on_selected_tag_changed(context.callback(|tag: Option<Rc<str>>| {
                RootMessage::NavSelected(tag.map(|t| t.to_string()))
            }))
            .on_is_pane_open_changed(
                context.callback(|open: bool| RootMessage::NavPaneOpenChanged(open)),
            )
            .content(body)
            .into();

    nav
}

/// 首页：源设备选择 + 输出设备列表 + 启停。
fn home_page(root: &RootComponent, context: &mut ViewContext<RootComponent>) -> View {
    let controller = Arc::clone(&root.controller);
    let i18n = {
        let c = controller.lock();
        c.i18n.clone()
    };

    let c = controller.lock();
    // 设备数据只克隆一次。原来这里克隆了两遍整份设备列表（源设备一份、
    // 目标设备一份），每帧都要把每个设备的多个 String 复制一遍。
    let all_devices: Vec<_> = c.devices.clone();
    let is_running = c.is_running;
    let status_text = c.status_text.clone();
    let status_level = c.status_level;
    let selected_source_id = c.selected_source.clone();
    let start_block = c.start_block();
    let enabled_output_count = c.enabled_output_count();
    drop(c);

    // 输出设备行（排除源设备本身）。这里借用 all_devices，不再逐个深拷贝。
    let output_devices: Vec<_> = all_devices
        .iter()
        .filter(|d| Some(d.id.as_str()) != selected_source_id.as_deref())
        .collect();

    // 声道模式下拉框的驱动表：一项同时带模式、显示名 key、说明 key，
    // 消除「items 与 descriptions 两个平行数组长度必须手工一致」的隐患。
    // 顺序与 ChannelMode::ALL（枚举声明顺序）一致，新增变体只在这里加一行。
    let channel_mode_labels: Vec<String> = channel_mode_table()
        .iter()
        .map(|entry| i18n.t(entry.label_key).to_string())
        .collect();
    let channel_mode_descriptions: Vec<String> = channel_mode_table()
        .iter()
        .map(|entry| i18n.t(entry.desc_key).to_string())
        .collect();

    // 源设备下拉列表
    let source_device_names: Vec<String> = all_devices
        .iter()
        .map(|d| d.friendly_name.clone())
        .collect();
    // 下拉框的选择回调是 'static 的，必须自己持有一份数据；
    // 但它只需要设备 id，没必要把整条 DeviceInfo 再克隆一遍。
    let source_device_ids: Vec<String> = all_devices.iter().map(|d| d.id.clone()).collect();
    let selected_source_index = all_devices
        .iter()
        .position(|d| Some(&d.id) == selected_source_id.as_ref());

    let source_combo = {
        let device_ids = source_device_ids;
        ComboBox::new()
            .items_source(source_device_names)
            .selected_index(selected_source_index)
            // 未选择源设备时显示占位提示，而不是一个空白下拉框。
            .placeholder_text(i18n.t("SourcePlaceholder"))
            .on_selection_changed(context.callback(move |index: Option<usize>| {
                let device_id = index
                    .and_then(|i| device_ids.get(i))
                    .cloned()
                    .unwrap_or_default();
                RootMessage::SelectSourceDevice(device_id)
            }))
    };

    // 每行的勾选状态与声道模式都来自配置：整张表读一次就够，
    // 原来每一行都要重新加锁 + 读一遍配置。
    let output_states: Vec<(bool, usize)> = {
        let c = controller.lock();
        let handle = c.config_manager.handle();
        let cfg = handle.read();
        output_devices
            .iter()
            .map(|device| {
                let output = cfg.outputs.iter().find(|o| o.device_id == device.id);
                let enabled = output.map(|o| o.enabled).unwrap_or(false);
                let mode = output
                    .and_then(|o| o.channel_mode)
                    .unwrap_or(ChannelMode::Stereo);
                (enabled, mode.index())
            })
            .collect()
    };

    let output_items: Vec<KeyedView> = output_devices
        .into_iter()
        .zip(output_states)
        .map(|(device, (enabled, selected_mode_index))| {
            let device_id = device.id.clone();

            // 当前选中模式对应的处理逻辑说明,用作 ComboBox 悬浮提示。
            let selected_desc = channel_mode_descriptions
                .get(selected_mode_index)
                .cloned()
                .unwrap_or_default();

            // 试听按钮：在该设备上播放一段提示音，用来确认「哪个是哪个音箱」。
            // 播放是阻塞操作，放到后台线程执行。
            let test_button = {
                let device_id = device_id.clone();
                let device_name = device.friendly_name.clone();
                Button::new()
                    .content(i18n.t("TestSound").to_string())
                    .style(ButtonStyle::Subtle)
                    .on_click(context.callback(move |()| RootMessage::TestSound {
                        device_id: device_id.clone(),
                        device_name: device_name.clone(),
                    }))
            };

            // 设备名这一格：正在输出时在名字后面跟一个标记，
            // 避免「勾了但没声音」时无从判断是哪个设备在工作。
            let mut name_cells: Vec<View> =
                vec![TextBlock::new().text(&device.friendly_name).into()];
            if is_running && enabled {
                name_cells.push(
                    TextBlock::new()
                        .text(i18n.t("Outputting"))
                        .font_size(12.0)
                        .into(),
                );
            }
            let name_cell = StackPanel::new()
                .orientation(Orientation::Horizontal)
                .spacing(8.0)
                .children(name_cells);

            // 每行四列：勾选框 | 设备名 | 声道模式 | 试听。
            // 声道模式列固定宽度，所有设备的下拉框才对得齐；
            // 设备名列吃掉剩余空间，试听按钮始终贴在最右边。
            let check_cell = {
                let device_id = device_id.clone();
                CheckBox::new()
                    .is_checked(enabled)
                    .on_is_checked_changed(context.callback(move |checked: Option<bool>| {
                        RootMessage::SetOutputEnabled {
                            device_id: device_id.clone(),
                            enabled: checked.unwrap_or(false),
                        }
                    }))
            };

            let combo_cell = {
                let device_id = device_id.clone();
                ComboBox::new()
                    .items_source(channel_mode_labels.clone())
                    .selected_index(selected_mode_index)
                    .on_selection_changed(context.callback(move |index: Option<usize>| {
                        // 序号即 channel_mode_table() 的下标，与 ChannelMode::ALL
                        // 一致；新增变体不需要再改这里的序号映射。
                        let mode = channel_mode_from_index(index.unwrap_or(0));
                        RootMessage::SetOutputChannelMode {
                            device_id: device_id.clone(),
                            mode,
                        }
                    }))
                    // 声道模式的说明只以悬浮提示出现，不再常驻占一行。
                    .grid_column(2)
                    .tooltip_with(hover_hint(&selected_desc))
            };

            let row = Grid::new()
                .columns([
                    GridLength::Auto,
                    GridLength::STAR,
                    GridLength::Pixel(150.0),
                    GridLength::Auto,
                ])
                .column_spacing(12.0)
                .children((
                    check_cell.grid_column(0),
                    name_cell.grid_column(1),
                    combo_cell,
                    test_button.grid_column(3),
                ));

            // 设备列表会随热插拔增减，给每一行一个稳定的 key：
            // 框架对无 key 的兄弟节点按位置复用控件，列表一变长就会
            // 把不同设备的行错配到别的设备上。
            // 行与行之间用一条细分隔线区分，比单纯拉大间距更整齐。
            keyed(
                format!("home.output.{device_id}"),
                Border::new()
                    .border_brush(Brush::Theme(ThemeBrush::CardStroke))
                    .border_thickness(Thickness {
                        left: 0.0,
                        top: 0.0,
                        right: 0.0,
                        bottom: 1.0,
                    })
                    .padding(Thickness {
                        left: 4.0,
                        top: 8.0,
                        right: 4.0,
                        bottom: 8.0,
                    })
                    .content(row),
            )
        })
        .collect();

    let toggle_btn = if is_running {
        Button::new()
            .content(i18n.t("Stop").to_string())
            .style(ButtonStyle::Accent)
            .on_click(context.callback(|()| RootMessage::ToggleRouting))
    } else {
        Button::new()
            .content(i18n.t("Start").to_string())
            .style(ButtonStyle::Accent)
            .is_enabled(start_block.is_none())
            .on_click(context.callback(|()| RootMessage::ToggleRouting))
    };

    let batch_buttons = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children((
            Button::new()
                .content(i18n.t("SelectAll").to_string())
                .on_click(context.callback(|()| RootMessage::SetAllOutputsEnabled(true))),
            Button::new()
                .content(i18n.t("ClearAll").to_string())
                .on_click(context.callback(|()| RootMessage::SetAllOutputsEnabled(false))),
        ));

    let start_hint = start_block.map(|block| {
        let key = match block {
            StartBlock::NoDevices => "StartHintNoDevices",
            StartBlock::NoSource => "StartHintNoSource",
            StartBlock::NoOutput => "StartHintNoOutput",
        };
        i18n.t(key).to_string()
    });

    // 状态提示条：按语义级别显示成 InfoBar，比一行灰色小字更容易被注意到。
    // Idle 级别（就绪、设备列表已更新等）不打扰用户，用一行小字即可。
    let status_bar: Option<View> = match status_level {
        StatusLevel::Idle => None,
        StatusLevel::Ok => Some(
            InfoBar::new()
                .title(i18n.t("StatusTitleOk"))
                .message(&status_text)
                .severity(InfoBarSeverity::Success)
                .is_closable(false)
                .into(),
        ),
        StatusLevel::Warning => Some(
            InfoBar::new()
                .title(i18n.t("StatusTitleWarning"))
                .message(&status_text)
                .severity(InfoBarSeverity::Warning)
                .is_closable(false)
                .into(),
        ),
        StatusLevel::Error => Some(
            InfoBar::new()
                .title(i18n.t("StatusTitleError"))
                .message(&status_text)
                .severity(InfoBarSeverity::Error)
                .is_closable(false)
                .into(),
        ),
    };

    // 首页的子节点数量会随「启动前置条件提示」「状态提示条」变化。
    // 框架默认按位置复用控件，位置一变后面所有控件都会错位，
    // 所以这里给每个兄弟节点一个稳定的 key，改走 keyed 差分。
    let mut page: Vec<KeyedView> = Vec::new();
    page.push(keyed(
        "home.title",
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(12.0)
            .children((
                TextBlock::new()
                    .text(i18n.t("Home"))
                    // 28px Semibold：与旧版 title() 排版层级一致。
                    .font_size(28.0)
                    .font_weight(FontWeight::SEMI_BOLD),
                TextBlock::new()
                    .text(if is_running {
                        i18n.t("Running")
                    } else {
                        i18n.t("StatusReady")
                    })
                    .font_size(13.0),
            )),
    ));
    page.push(keyed(
        "home.source",
        TextBlock::new()
            .text(i18n.t("SourceDevice"))
            .font_weight(FontWeight::BOLD),
    ));
    page.push(keyed("home.source_combo", source_combo));
    page.push(keyed(
        "home.outputs_header",
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .spacing(12.0)
            .children((
                TextBlock::new()
                    .text(i18n.t("OutputDevices"))
                    .font_weight(FontWeight::BOLD),
                TextBlock::new()
                    .text(
                        i18n.t("SelectedOutputs")
                            .replace("{count}", &enabled_output_count.to_string()),
                    )
                    .font_size(12.0)
                    .opacity(0.7),
                batch_buttons,
            )),
    ));
    page.push(keyed(
        "home.outputs",
        // 行之间已经有分隔线，列表本身不再额外加间距。
        ScrollViewer::new()
            .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
            .content(
                StackPanel::new()
                    .orientation(Orientation::Vertical)
                    .spacing(0.0)
                    .keyed_children(output_items),
            ),
    ));
    if let Some(hint) = start_hint {
        page.push(keyed(
            "home.start_hint",
            TextBlock::new().text(hint).font_size(13.0),
        ));
    }
    if let Some(bar) = status_bar {
        page.push(keyed("home.status", bar));
    } else if !status_text.is_empty() {
        page.push(keyed(
            "home.status",
            TextBlock::new()
                .text(&status_text)
                .font_size(12.0)
                .opacity(0.7),
        ));
    }
    page.push(keyed(
        "home.actions",
        StackPanel::new()
            .orientation(Orientation::Horizontal)
            .horizontal_alignment(HorizontalAlignment::Right)
            .children((toggle_btn,)),
    ));

    // StackPanel 没有 padding，用一层透明 Border 承载内边距，
    // 视觉上与旧版 vstack(...).padding(...) 一致。
    Border::new()
        .padding(Thickness {
            left: 16.0,
            top: 12.0,
            right: 16.0,
            bottom: 16.0,
        })
        .content(
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(8.0)
                .keyed_children(page),
        )
        .into()
}

/// 设置页：常规选项 + 更新 + 诊断。
fn settings_page(root: &RootComponent, context: &mut ViewContext<RootComponent>) -> View {
    let controller = Arc::clone(&root.controller);
    let i18n = {
        let c = controller.lock();
        c.i18n.clone()
    };

    let (
        start_with_windows,
        start_minimized,
        auto_route,
        close_to_tray,
        auto_update_check,
        global_hotkey,
        hotkey_error,
        lang_index,
        theme_index,
        backdrop_index,
    ) = {
        let c = controller.lock();
        let draft = &c.draft_general;
        let lang_idx = match draft.language.as_str() {
            "zh" => 1,
            _ => 0,
        };
        let theme_idx = match root.theme_choice {
            ThemeChoice::FollowSystem => 0,
            ThemeChoice::Light => 1,
            ThemeChoice::Dark => 2,
        };
        let backdrop_idx = draft.backdrop.index();
        (
            draft.start_with_windows,
            draft.minimized,
            draft.auto_route,
            draft.close_to_tray,
            draft.auto_update_check,
            draft.global_hotkey.clone(),
            c.hotkey_error.clone(),
            lang_idx,
            theme_idx,
            backdrop_idx,
        )
    };

    let lang_items = vec!["English".to_string(), "简体中文".to_string()];
    let theme_items = vec![
        i18n.t("ThemeFollowSystem").to_string(),
        i18n.t("ThemeLight").to_string(),
        i18n.t("ThemeDark").to_string(),
    ];
    // 由 Backdrop::ALL 生成，顺序与「序号 → 枚举」的映射天然一致。
    let backdrop_items: Vec<String> = config::config::Backdrop::ALL
        .iter()
        .map(|backdrop| {
            let key = match backdrop {
                config::config::Backdrop::Mica => "BackdropMica",
                config::config::Backdrop::MicaAlt => "BackdropMicaAlt",
                config::config::Backdrop::Acrylic => "BackdropAcrylic",
            };
            i18n.t(key).to_string()
        })
        .collect();

    // 快捷键录制：点「录制」进入捕获状态，之后直接按下组合键即可。
    let capturing = window_utils::hotkey_capture_active();
    let record_button = {
        let mut btn = Button::new().content(if capturing {
            i18n.t("HotkeyRecording").to_string()
        } else {
            i18n.t("HotkeyRecord").to_string()
        });
        if capturing {
            btn = btn.style(ButtonStyle::Accent);
        }
        btn.on_click(context.callback(|()| RootMessage::ToggleHotkeyCapture))
    };
    let clear_button = Button::new()
        .content(i18n.t("HotkeyClear").to_string())
        // 走消息：清除后需要一次重绘把文本框里的内容清掉（旧版同样会整页刷新）。
        .on_click(context.callback(|()| RootMessage::ClearDraftHotkey));

    // 快捷键下方的提示：错误优先（刚捕获失败时最需要看到），
    // 其次是录制中的引导，最后是常规说明。
    let hotkey_hint = if let Some(status) = root.hotkey_status.as_ref() {
        status.clone()
    } else if capturing {
        i18n.t("HotkeyRecordHint").to_string()
    } else {
        i18n.t("HotkeyHint").to_string()
    };

    // 设置页给每个兄弟节点一个稳定的 key：错误提示是按条件插入的，
    // 没有 key 时框架会按位置复用控件，导致后面的选项卡片错位。
    let mut page: Vec<KeyedView> = Vec::new();
    page.push(keyed(
        "settings.title",
        TextBlock::new()
            .text(i18n.t("SettingsTitle"))
            // 28px Semibold：与旧版 title() 排版层级一致。
            .font_size(28.0)
            .font_weight(FontWeight::SEMI_BOLD),
    ));

    // 保存失败 / 热键被占用的内联错误提示，不再静默失败。
    if let Some(error) = root.settings_error.as_ref() {
        page.push(keyed(
            "settings.error",
            InfoBar::new()
                .title(i18n.t("StatusTitleError"))
                .message(error)
                .severity(InfoBarSeverity::Error)
                .is_closable(false),
        ));
    }

    // 热键在服务进程里注册，被别的程序占用时错误由服务推回来，
    // 在这里就地显示出来。
    if let Some(error) = hotkey_error.as_ref() {
        page.push(keyed(
            "settings.hotkey_error",
            InfoBar::new()
                .title(i18n.t("StatusTitleError"))
                .message(error)
                .severity(InfoBarSeverity::Error)
                .is_closable(false),
        ));
    }

    let general_card = {
        let controller = Arc::clone(&controller);
        // 「打开窗口快捷键」：可以直接输入，也可以点「录制」
        // 后直接按下组合键（窗口过程会把按键翻译成 Ctrl+Alt+M）。
        let hotkey_textbox = {
            let controller = Arc::clone(&controller);
            TextBox::new()
                .text(&global_hotkey)
                .placeholder_text(i18n.t("HotkeyPlaceholder"))
                .on_text_changed(move |value: Rc<str>| {
                    // 逐字输入不触发整页重绘（重绘会把光标弹到末尾），
                    // 只写草稿；失焦时统一校验并落盘。
                    controller.lock().draft_general.global_hotkey = value.to_string();
                })
        };

        Border::new()
            .padding(Thickness::uniform(16.0))
            .background(Brush::Theme(ThemeBrush::CardBackground))
            .corner_radius(8.0)
            .content(
                StackPanel::new()
                    .orientation(Orientation::Vertical)
                    .spacing(14.0)
                    .children({
                        // 用 Vec 而不是固定元组：亚克力色调的两项是按条件插入的，
                        // 元组做不到「不显示时不留下空节点与多余间距」。
                        let children: Vec<View> = vec![
                            option_check_box(
                                context,
                                DraftFlag::StartWithWindows,
                                start_with_windows,
                                i18n.t("StartWithWindows"),
                            ),
                            option_check_box(
                                context,
                                DraftFlag::Minimized,
                                start_minimized,
                                i18n.t("StartMinimized"),
                            ),
                            option_check_box(
                                context,
                                DraftFlag::AutoRoute,
                                auto_route,
                                i18n.t("AutoRoute"),
                            ),
                            option_check_box(
                                context,
                                DraftFlag::CloseToTray,
                                close_to_tray,
                                i18n.t("CloseToTray"),
                            ),
                            option_check_box(
                                context,
                                DraftFlag::AutoUpdateCheck,
                                auto_update_check,
                                i18n.t("AutoUpdateCheck"),
                            ),
                            StackPanel::new()
                                .orientation(Orientation::Vertical)
                                .spacing(4.0)
                                .children((
                                    TextBlock::new()
                                        .text(i18n.t("GlobalHotkey"))
                                        .font_weight(FontWeight::BOLD),
                                    Grid::new()
                                        .columns([
                                            GridLength::STAR,
                                            GridLength::Auto,
                                            GridLength::Auto,
                                        ])
                                        .column_spacing(8.0)
                                        .children((
                                            hotkey_textbox.grid_column(0),
                                            record_button.grid_column(1),
                                            clear_button.grid_column(2),
                                        )),
                                    TextBlock::new()
                                        .text(&hotkey_hint)
                                        .font_size(12.0)
                                        .opacity(0.7),
                                ))
                                .into(),
                            labeled_combo(
                                context,
                                i18n.t("Language"),
                                lang_items,
                                lang_index,
                                RootMessage::SetDraftLanguage,
                            ),
                            labeled_combo(
                                context,
                                i18n.t("Theme"),
                                theme_items,
                                theme_index,
                                |index| match index {
                                    1 => RootMessage::SetThemeChoice(ThemeChoice::Light),
                                    2 => RootMessage::SetThemeChoice(ThemeChoice::Dark),
                                    _ => RootMessage::SetThemeChoice(ThemeChoice::FollowSystem),
                                },
                            ),
                            labeled_combo(
                                context,
                                i18n.t("Backdrop"),
                                backdrop_items,
                                backdrop_index,
                                RootMessage::SetDraftBackdrop,
                            ),
                        ];
                        children
                    }),
            )
    };
    page.push(keyed("settings.general", general_card));

    page.push(keyed(
        "settings.update",
        build_update_section(context, Arc::clone(&root.update_state), i18n.clone()),
    ));

    page.push(keyed(
        "settings.diagnostics",
        build_diagnostics_section(&i18n),
    ));

    page.push(keyed("settings.about", build_about_section(&i18n)));

    // 设置页内容较长（选项 + 更新 + 诊断），整体放进滚动容器，
    // 窗口不够高时也能滚到下面的内容。
    ScrollViewer::new()
        .vertical_scroll_bar_visibility(ScrollBarVisibility::Auto)
        .content(
            Border::new()
                .padding(Thickness {
                    left: 16.0,
                    top: 12.0,
                    right: 16.0,
                    bottom: 16.0,
                })
                .content(
                    StackPanel::new()
                        .orientation(Orientation::Vertical)
                        .spacing(12.0)
                        .keyed_children(page),
                ),
        )
        .into()
}

/// 一个「标签 + 下拉框」的设置行。
///
/// 选中项变化时投递 on_change 映射出的消息。
fn labeled_combo(
    context: &mut ViewContext<RootComponent>,
    label: &str,
    items: Vec<String>,
    selected: usize,
    on_change: impl Fn(usize) -> RootMessage + 'static,
) -> View {
    let on_change = context.callback(move |index: Option<usize>| on_change(index.unwrap_or(0)));
    StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children((
            TextBlock::new().text(label),
            ComboBox::new()
                .items_source(items)
                .selected_index(selected)
                .on_selection_changed(on_change),
        ))
        .into()
}

/// 一个布尔设置项（复选框）。
fn option_check_box(
    context: &mut ViewContext<RootComponent>,
    flag: DraftFlag,
    checked: bool,
    label: &str,
) -> View {
    CheckBox::new()
        .is_checked(checked)
        .content(label.to_string())
        .on_is_checked_changed(context.callback(move |value: Option<bool>| {
            RootMessage::SetDraftFlag {
                flag,
                value: value.unwrap_or(false),
            }
        }))
        .into()
}

/// 构建设置页面中的更新区域，根据 UpdateState 展示不同 UI。
///
/// 后台线程只修改共享的 UpdateState，完成后请求重绘。
fn build_update_section(
    context: &mut ViewContext<RootComponent>,
    update_state: Arc<Mutex<UpdateState>>,
    i18n: app_core::i18n::I18n,
) -> View {
    let state = update_state.lock().clone();
    let current_ver = crate::update::current_version();

    let header = StackPanel::new()
        .orientation(Orientation::Horizontal)
        .spacing(8.0)
        .children((
            TextBlock::new()
                .text(i18n.t("CheckForUpdates"))
                .font_weight(FontWeight::BOLD),
            TextBlock::new()
                .text(format!("v{current_ver}"))
                .font_size(12.0),
        ));

    // 不同状态下的子节点数量与类型都不同（1 个按钮 / 进度条 / 4 个元素 …）。
    // 框架对无 key 的兄弟节点按位置复用控件：从 Available 切到 Ready 时，
    // 旧的「下载更新」按钮可能被留在原位，与新按钮同时出现。
    // 所以按状态给 body 一个稳定的 key，状态一变整棵子树就换掉。
    let (body_tag, body): (&'static str, View) = match state {
        UpdateState::Idle => (
            "idle",
            Button::new()
                .content(i18n.t("CheckForUpdates").to_string())
                .on_click(context.callback(|()| RootMessage::StartUpdateCheck))
                .into(),
        ),
        UpdateState::Checking => (
            "checking",
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(8.0)
                .children((
                    ProgressBar::new().is_indeterminate(true),
                    TextBlock::new()
                        .text(i18n.t("CheckingForUpdates"))
                        .font_size(12.0),
                ))
                .into(),
        ),
        UpdateState::UpToDate => (
            "up_to_date",
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(8.0)
                .children((
                    TextBlock::new().text(i18n.t("UpToDate")),
                    Button::new()
                        .content(i18n.t("CheckForUpdates").to_string())
                        .on_click(context.callback(|()| RootMessage::StartUpdateCheck)),
                ))
                .into(),
        ),
        UpdateState::Available {
            version,
            download_url,
            release_notes,
            file_size,
        } => {
            let size_str = crate::update::format_size(file_size);
            let notes_el: View = if release_notes.is_empty() {
                TextBlock::new().text("").into()
            } else {
                let notes = release_notes
                    .lines()
                    .take(10)
                    .collect::<Vec<_>>()
                    .join("\n");
                TextBlock::new()
                    .text(notes)
                    .font_size(12.0)
                    .opacity(0.7)
                    .into()
            };

            (
                "available",
                StackPanel::new()
                    .orientation(Orientation::Vertical)
                    .spacing(8.0)
                    .children((
                        TextBlock::new().text(format!("{}: {}", i18n.t("LatestVersion"), version)),
                        TextBlock::new()
                            .text(format!("{}: {size_str}", i18n.t("UpdateAvailable")))
                            .font_size(12.0),
                        notes_el,
                        Button::new()
                            .content(i18n.t("DownloadUpdate").to_string())
                            .style(ButtonStyle::Accent)
                            .on_click(context.callback(move |()| {
                                RootMessage::StartUpdateDownload {
                                    download_url: download_url.clone(),
                                    file_size,
                                }
                            })),
                    ))
                    .into(),
            )
        }
        UpdateState::Downloading { downloaded, total } => {
            let progress = if total > 0 {
                (downloaded as f64 / total as f64) * 100.0
            } else {
                0.0
            };
            let downloaded_str = crate::update::format_size(downloaded);
            let total_str = crate::update::format_size(total);
            let progress_text = i18n
                .t("DownloadProgress")
                .replace("{downloaded}", &downloaded_str)
                .replace("{total}", &total_str);

            (
                "downloading",
                StackPanel::new()
                    .orientation(Orientation::Vertical)
                    .spacing(8.0)
                    .children((
                        ProgressBar::new()
                            .minimum(0.0)
                            .maximum(100.0)
                            .value(progress),
                        TextBlock::new().text(progress_text).font_size(12.0),
                    ))
                    .into(),
            )
        }
        UpdateState::Ready(path) => {
            let install_btn = Button::new()
                .content(i18n.t("InstallAndRestart").to_string())
                .style(ButtonStyle::Accent)
                .on_click(move || {
                    crate::update::launch_installer_and_quit(&path);
                });
            (
                "ready",
                StackPanel::new()
                    .orientation(Orientation::Vertical)
                    .spacing(8.0)
                    .children((TextBlock::new().text(i18n.t("UpdateReady")), install_btn))
                    .into(),
            )
        }
        UpdateState::Failed(err) => {
            let err_text = i18n.t("UpdateFailed").replace("{error}", &err);
            (
                "failed",
                StackPanel::new()
                    .orientation(Orientation::Vertical)
                    .spacing(8.0)
                    .children((
                        TextBlock::new().text(err_text).font_size(12.0),
                        Button::new()
                            .content(i18n.t("CheckForUpdates").to_string())
                            .on_click(context.callback(|()| RootMessage::StartUpdateCheck)),
                    ))
                    .into(),
            )
        }
    };

    Border::new()
        .padding(Thickness::uniform(16.0))
        .background(Brush::Theme(ThemeBrush::CardBackground))
        .corner_radius(8.0)
        .content(
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(12.0)
                .keyed_children(vec![
                    keyed("update.header", header),
                    keyed(format!("update.body.{body_tag}"), body),
                ]),
        )
        .into()
}

/// 构建设置页里的诊断区域：打开配置目录 / 日志目录，并显示当前版本号。
///
/// 出问题时用户不用自己去翻应用数据目录。
fn build_diagnostics_section(i18n: &app_core::i18n::I18n) -> View {
    let config_dir = app_core::paths::app_config_dir();
    let log_dir = config_dir.join("logs");
    let version = crate::update::current_version();

    let open_config = Button::new()
        .content(i18n.t("OpenConfigFolder").to_string())
        .on_click({
            let path = config_dir.clone();
            move || open_folder_in_explorer(&path)
        });
    let open_logs = Button::new()
        .content(i18n.t("OpenLogFolder").to_string())
        .on_click({
            let path = log_dir.clone();
            move || open_folder_in_explorer(&path)
        });

    Border::new()
        .padding(Thickness::uniform(16.0))
        .background(Brush::Theme(ThemeBrush::CardBackground))
        .corner_radius(8.0)
        .content(
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(8.0)
                .children((
                    TextBlock::new()
                        .text(i18n.t("DiagnosticsSection"))
                        .font_weight(FontWeight::BOLD),
                    StackPanel::new()
                        .orientation(Orientation::Horizontal)
                        .spacing(8.0)
                        .children((
                            open_config,
                            open_logs,
                            TextBlock::new()
                                .text(format!("{}: v{version}", i18n.t("VersionLabel")))
                                .font_size(12.0)
                                .opacity(0.7),
                        )),
                )),
        )
        .into()
}

/// 在文件管理器中打开一个目录。
fn open_folder_in_explorer(path: &std::path::Path) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("explorer.exe").arg(path).spawn();
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = std::process::Command::new("xdg-open").arg(path).spawn();
    }
}

/// 构建设置页里的「关于此应用」区域。
///
/// 除了版本号，还明确标出当前构建是否依赖外部框架包：安装时是
/// 「自包含 / 框架依赖」二选一，出问题时这一行是最直接的线索。
fn build_about_section(i18n: &app_core::i18n::I18n) -> View {
    let version = crate::update::current_version();
    let runtime_text = match crate::update::deployment_mode() {
        crate::update::DeploymentMode::SelfContained => i18n.t("RuntimeSelfContained"),
        crate::update::DeploymentMode::FrameworkDependent => i18n.t("RuntimeFrameworkDependent"),
    };

    Border::new()
        .padding(Thickness::uniform(16.0))
        .background(Brush::Theme(ThemeBrush::CardBackground))
        .corner_radius(8.0)
        .content(
            StackPanel::new()
                .orientation(Orientation::Vertical)
                .spacing(8.0)
                .children((
                    TextBlock::new()
                        .text(i18n.t("AboutSection"))
                        .font_weight(FontWeight::BOLD),
                    TextBlock::new().text(format!("AudioRouter v{version}")),
                    TextBlock::new()
                        .text(i18n.t("AboutDescription"))
                        .font_size(12.0)
                        .opacity(0.7),
                    TextBlock::new().text(runtime_text).font_size(12.0),
                )),
        )
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn channel_mode_table_matches_all_order() {
        // UI 顺序 → ChannelMode 的映射必须与 ChannelMode::ALL 一致：
        // 下拉框序号、selected_index、选中回调三处共用同一张表，
        // 顺序漂移会让「显示 Stereo、实际 LeftMono」。
        let table = channel_mode_table();
        assert_eq!(table.len(), ChannelMode::ALL.len());
        for (i, entry) in table.iter().enumerate() {
            assert_eq!(entry.mode, ChannelMode::ALL[i], "index {i}");
            assert_eq!(channel_mode_from_index(i), ChannelMode::ALL[i], "index {i}");
        }
    }

    #[test]
    fn channel_mode_from_index_is_inverse_of_all() {
        for mode in ChannelMode::ALL {
            assert_eq!(channel_mode_from_index(mode.index()), mode);
        }
        // 越界回落 0 号位（Stereo），与旧序号 match 的兜底一致。
        assert_eq!(
            channel_mode_from_index(ChannelMode::ALL.len()),
            ChannelMode::Stereo
        );
    }
}
