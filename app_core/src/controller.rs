//! 应用控制层，封装与具体 GUI 框架无关的状态和操作。

use crate::bus::{Request, RouterEvent, ServiceHandle, StateSnapshot};
use audio_core::com_service::device::DeviceInfo;
use audio_core::router::{ChannelMode, RouterConfig};
use config::ConfigManager;
use config::config::{General, Output};

use crate::i18n::I18n;
use crate::router_config::{self, RouterConfigError};

/// 状态文本的语义级别，GUI 用它决定配色 / 是否弹 InfoBar。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum StatusLevel {
    /// 空闲 / 就绪，无突出信息。
    #[default]
    Idle,
    /// 正常运行。
    Ok,
    /// 需要提醒但未失败（例如设备变更后正在重启）。
    Warning,
    /// 出错。
    Error,
}

/// Start 按钮当前被禁用的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StartBlock {
    /// 还没有设备（枚举未完成或系统里没有输出设备）。
    NoDevices,
    /// 没有选择源设备。
    NoSource,
    /// 没有勾选任何输出设备。
    NoOutput,
}

/// 应用业务状态和操作入口。
pub struct AppController {
    pub config_manager: ConfigManager,
    /// 进程内服务句柄：把请求丢给服务线程。
    pub service: ServiceHandle,
    pub i18n: I18n,
    pub devices: Vec<DeviceInfo>,
    pub selected_source: Option<String>,
    pub is_running: bool,
    pub status_text: String,
    /// `status_text` 的语义级别，供 GUI 上色。
    pub status_level: StatusLevel,
    /// 全局热键注册失败时的提示（热键在常驻服务进程里注册）。
    pub hotkey_error: Option<String>,
    pub draft_general: General,
    initialized: bool,
    /// 已经处理过的路由事件序号，用来去重。
    last_event_seq: u64,
    /// 发起启动时预校验出来的目标数量。
    ///
    /// 最终态文案（"路由到 N 个设备"）等服务线程确认启动之后才写，
    /// 那时用这个计数；拿不到（例如路由不是从这里发起的）就退回当前勾选数。
    pending_output_count: Option<usize>,
}

impl AppController {
    pub fn new(config_manager: ConfigManager, service: ServiceHandle) -> Self {
        let cfg = config_manager.handle().read().clone();
        let locale = cfg.general.language.clone();

        Self {
            config_manager,
            service,
            i18n: I18n::new(&locale),
            devices: Vec::new(),
            selected_source: if cfg.source_device_id.is_empty() {
                None
            } else {
                Some(cfg.source_device_id.clone())
            },
            is_running: false,
            status_text: String::new(),
            status_level: StatusLevel::Idle,
            hotkey_error: None,
            draft_general: cfg.general.clone(),
            initialized: false,
            last_event_seq: 0,
            pending_output_count: None,
        }
    }

    /// 更新状态文本与级别（所有状态变更都应走这里）。
    ///
    /// 公开出来是为了让 GUI 层的异步任务（例如试听提示音）也能把结果
    /// 回写到同一条状态通道上。
    pub fn set_status(&mut self, level: StatusLevel, text: impl Into<String>) {
        self.status_text = text.into();
        self.status_level = level;
    }

    pub fn init(&mut self) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        // 设备列表、运行状态都由常驻服务推送过来，这里先要一份最新状态。
        let _ = self.service.send(&Request::State);
    }

    /// 应用常驻服务推送的状态快照。
    ///
    /// 设备枚举、路由启停都在服务进程里完成，界面只负责呈现。
    pub fn apply_service_state(&mut self, snapshot: StateSnapshot) {
        let previous = std::mem::take(&mut self.devices);
        let devices_changed = previous != snapshot.devices;
        self.devices = snapshot.devices;
        self.is_running = snapshot.running;

        if devices_changed {
            if self.devices.is_empty() {
                let text = self.i18n.t("NoDevices").to_string();
                self.set_status(StatusLevel::Warning, text);
            } else if !previous.is_empty() {
                // 设备热插拔导致的刷新：给用户一个明确反馈，
                // 否则「界面悄悄变了一下」很容易被忽略。
                let text = self.i18n.t("DevicesUpdated").to_string();
                self.set_status(StatusLevel::Idle, text);
            } else if !self.is_running {
                let text = self.i18n.t("StatusReady").to_string();
                self.set_status(StatusLevel::Idle, text);
            }
            self.prune_invalid_selection();
        }

        // 路由事件带序号：同一个事件只在序号变化时处理一次，
        // 避免把上一次的失败提示反复显示出来。
        if snapshot.event_seq != self.last_event_seq {
            self.last_event_seq = snapshot.event_seq;
            match snapshot.router_event {
                Some(RouterEvent::Started) => {
                    // 路由真的跑起来了，才写最终态文案。
                    // 计数优先用发起启动时的预校验结果（它与服务线程用的是
                    // 同一套构造逻辑），拿不到就退回当前勾选数。
                    let count = match self.pending_output_count.take() {
                        Some(count) => count,
                        None => self.enabled_output_count(),
                    };
                    let text = self
                        .i18n
                        .t("RunningOn")
                        .replace("{count}", &count.to_string());
                    self.set_status(StatusLevel::Ok, text);
                }
                Some(RouterEvent::Restarting) => {
                    let text = self.i18n.t("Restarting").to_string();
                    self.set_status(StatusLevel::Warning, text.clone());
                    log::info!("Router: {text}");
                }
                Some(RouterEvent::Restarted) => {
                    let text = self.i18n.t("Restarted").to_string();
                    self.set_status(StatusLevel::Ok, text.clone());
                    log::info!("Router: {text}");
                }
                Some(RouterEvent::Failed) => {
                    // 启动失败后这次的目标计数就作废了，交给下次启动重新预校验。
                    self.pending_output_count = None;
                    let msg = snapshot.message.clone().unwrap_or_default();
                    let text = self.i18n.t("RoutingFailed").replace("{error}", &msg);
                    self.set_status(StatusLevel::Error, text);
                    log::error!("Router failed: {msg}");
                }
                None => {}
            }
        }

        // 全局热键在服务进程里注册：被别的程序占用时把原因显示出来。
        if let Some(err) = snapshot.hotkey_error.as_ref() {
            log::warn!("全局热键注册失败: {err}");
            let text = self.i18n.t("HotkeyInUse").to_string();
            self.hotkey_error = Some(text.clone());
            self.set_status(StatusLevel::Error, text);
        } else {
            self.hotkey_error = None;
        }
    }

    pub fn select_source_device(&mut self, device_id: String) {
        self.selected_source = Some(device_id);
        self.save_routing_config();
        self.apply_running_config();
    }

    /// 当前 Start 按钮应被禁用的原因；返回 `None` 表示可以启动。
    ///
    /// GUI 用它提前禁用按钮并给出具体提示，而不是让用户点了才发现失败。
    pub fn start_block(&self) -> Option<StartBlock> {
        if self.devices.is_empty() {
            return Some(StartBlock::NoDevices);
        }
        match self.selected_source.as_deref() {
            Some(id) if !id.is_empty() => {}
            _ => return Some(StartBlock::NoSource),
        }
        if self.enabled_output_count() == 0 {
            return Some(StartBlock::NoOutput);
        }
        None
    }

    /// 已勾选（且仍然存在、不是源设备）的输出设备数量。
    ///
    /// 渲染路径只需要「有几个」，不需要 id 列表。这里不做任何堆分配，
    /// 也不深拷贝整份配置——界面每帧都会调用。
    pub fn enabled_output_count(&self) -> usize {
        let handle = self.config_manager.handle();
        let cfg = handle.read();
        let source_id = self.selected_source.as_deref().unwrap_or_default();
        self.devices
            .iter()
            .filter(|d| d.id != source_id)
            .filter(|d| cfg.outputs.iter().any(|o| o.device_id == d.id && o.enabled))
            .count()
    }

    /// 一次性勾选/取消勾选所有输出设备。
    pub fn set_all_outputs_enabled(&mut self, enabled: bool) {
        let target_ids: Vec<String> = self
            .filtered_target_devices()
            .into_iter()
            .map(|d| d.id.clone())
            .collect();
        if target_ids.is_empty() {
            return;
        }
        if let Err(e) = self.config_manager.update(|cfg| {
            for id in &target_ids {
                match cfg.outputs.iter_mut().find(|o| &o.device_id == id) {
                    Some(output) => output.enabled = enabled,
                    None => cfg.outputs.push(Output {
                        device_id: id.clone(),
                        enabled,
                        channel_mode: Some(ChannelMode::Stereo),
                    }),
                }
            }
        }) {
            log::error!("Save output enabled state failed: {e}");
            return;
        }
        self.apply_running_config();
    }

    pub fn set_output_enabled(&mut self, device_id: &str, enabled: bool) {
        let device_id = device_id.to_string();
        if let Err(e) = self.config_manager.update(|cfg| {
            if let Some(output) = cfg.outputs.iter_mut().find(|o| o.device_id == device_id) {
                output.enabled = enabled;
            } else {
                cfg.outputs.push(Output {
                    device_id,
                    enabled,
                    channel_mode: Some(ChannelMode::Stereo),
                });
            }
        }) {
            log::error!("Save output enabled state failed: {e}");
            return;
        }
        self.apply_running_config();
    }

    pub fn set_output_channel_mode(&mut self, device_id: &str, channel_mode: ChannelMode) {
        let device_id = device_id.to_string();
        if let Err(e) = self.config_manager.update(|cfg| {
            if let Some(output) = cfg.outputs.iter_mut().find(|o| o.device_id == device_id) {
                output.channel_mode = Some(channel_mode);
            } else {
                cfg.outputs.push(Output {
                    device_id,
                    enabled: false,
                    channel_mode: Some(channel_mode),
                });
            }
        }) {
            log::error!("Save output channel mode failed: {e}");
            return;
        }
        self.apply_running_config();
    }

    pub fn start_routing(&mut self) {
        // 先在本地校验配置，给出即时的错误反馈；真正的启动由服务执行，
        // 它会按 settings.toml 里的配置重新读取一遍。
        let router_cfg = match self.preview_router_config() {
            Some(cfg) => cfg,
            None => return,
        };
        let running_count = router_cfg.targets.len();

        // 这里只写临时的"正在启动"：最终态文案由服务线程确认启动后再写，
        // 否则界面会先显示一个其实还没跑起来的"路由到 N 个设备"。
        self.pending_output_count = Some(running_count);

        let starting = self.i18n.t("Starting").to_string();
        self.set_status(StatusLevel::Idle, starting);
        match self.service.send(&Request::Start) {
            Ok(()) => {}
            Err(e) => {
                self.is_running = false;
                self.pending_output_count = None;
                let text = self
                    .i18n
                    .t("ErrorStartRouting")
                    .replace("{error}", &e.to_string());
                self.set_status(StatusLevel::Error, text);
                log::error!("Start routing failed: {e}");
            }
        }
    }

    pub fn stop_routing(&mut self) {
        self.pending_output_count = None;
        let stopping = self.i18n.t("Stopping").to_string();
        self.set_status(StatusLevel::Idle, stopping);
        match self.service.send(&Request::Stop) {
            Ok(()) => {
                self.is_running = false;
                let text = self.i18n.t("StatusReady").to_string();
                self.set_status(StatusLevel::Idle, text);
            }
            Err(e) => {
                let text = self
                    .i18n
                    .t("ErrorStopRouting")
                    .replace("{error}", &e.to_string());
                self.set_status(StatusLevel::Error, text);
                log::error!("Stop routing failed: {e}");
            }
        }
    }

    /// 设置页「保存」：把草稿写入配置并返回语言是否发生变化。
    ///
    /// 返回 `Err` 表示输入不合法（目前只有全局热键），此时配置不会被修改，
    /// 调用方应把错误显示在设置页而不是离开页面。
    pub fn save_general_config(&mut self) -> Result<Option<String>, String> {
        if let Err(e) = crate::hotkey::parse(&self.draft_general.global_hotkey)
            && !self.draft_general.global_hotkey.trim().is_empty()
        {
            return Err(e.to_string());
        }

        let new_language = self.draft_general.language.clone();

        if let Err(e) = self.config_manager.update(|cfg| {
            cfg.general = self.draft_general.clone();
        }) {
            log::error!("Save general config failed: {e}");
            return Err(e.to_string());
        }

        if let Err(e) = crate::autostart::set_autostart(self.draft_general.start_with_windows) {
            let text = self
                .i18n
                .t("ErrorSetAutostart")
                .replace("{error}", &e.to_string());
            self.set_status(StatusLevel::Error, text);
            log::error!("Set autostart failed: {e}");
            return Err(e.to_string());
        }

        // 热键的注册与注销由常驻服务负责：设置落盘后立刻通知它，
        // 让新组合键立即生效（被占用时服务会把错误推回来）。
        let hotkey = self.draft_general.global_hotkey.clone();
        if let Err(e) = self.service.send(&Request::SetHotkey { value: hotkey }) {
            log::error!("通知服务更新全局热键失败: {e}");
        }
        // 语言变了要刷新托盘菜单（托盘在服务进程里）。
        if let Err(e) = self.service.send(&Request::RefreshTray) {
            log::error!("通知服务刷新托盘失败: {e}");
        }

        if new_language != self.i18n.locale() {
            self.i18n.set_locale(&new_language);
            return Ok(Some(new_language));
        }

        Ok(None)
    }

    pub fn nav_pane_expanded(&self) -> bool {
        self.config_manager
            .handle()
            .read()
            .general
            .nav_pane_expanded
    }

    pub fn set_nav_pane_expanded(&mut self, expanded: bool) {
        if let Err(e) = self.config_manager.update(|cfg| {
            cfg.general.nav_pane_expanded = expanded;
        }) {
            log::error!("Save nav pane expanded failed: {e}");
        }
    }

    pub fn backdrop(&self) -> config::config::Backdrop {
        self.config_manager.handle().read().general.backdrop
    }

    pub fn close_to_tray(&self) -> bool {
        self.config_manager.handle().read().general.close_to_tray
    }

    /// 配置中保存的全局热键字符串（可能为空 = 不注册）。
    pub fn global_hotkey(&self) -> String {
        self.config_manager
            .handle()
            .read()
            .general
            .global_hotkey
            .clone()
    }

    pub fn start_minimized(&self) -> bool {
        self.config_manager.handle().read().general.minimized
    }

    pub fn save_routing_config(&mut self) {
        let source_id = self.selected_source.clone().unwrap_or_default();
        // 配置只读一次：原来在 map 闭包里每个设备都克隆一份整份配置。
        let handle = self.config_manager.handle();
        let cfg = handle.read();
        let outputs: Vec<Output> = self
            .devices
            .iter()
            .filter(|d| d.id != source_id)
            .map(|d| {
                let existing = cfg.outputs.iter().find(|o| o.device_id == d.id);
                Output {
                    device_id: d.id.clone(),
                    enabled: existing.map(|o| o.enabled).unwrap_or(false),
                    channel_mode: existing.and_then(|o| o.channel_mode),
                }
            })
            .collect();
        drop(cfg);

        if let Err(e) = self.config_manager.update(|cfg| {
            cfg.source_device_id = source_id;
            cfg.outputs = outputs;
        }) {
            log::error!("Save routing config failed: {e}");
        }
    }

    pub fn filtered_target_devices(&self) -> Vec<&DeviceInfo> {
        let source_id = self.selected_source.as_deref();
        self.devices
            .iter()
            .filter(|d| Some(d.id.as_str()) != source_id)
            .collect()
    }

    /// 本地预校验：给用户即时的错误反馈。
    ///
    /// 真正的启动由服务线程执行，它调用的是同一个
    /// `crate::router_config::build_router_config`，所以这里算出来的
    /// 目标数量与实际启动的目标永远一致。
    fn preview_router_config(&mut self) -> Option<RouterConfig> {
        let handle = self.config_manager.handle();
        let cfg = handle.read();
        match router_config::resolve_router_config(&cfg, &self.devices) {
            Ok(router_cfg) => Some(router_cfg),
            Err(RouterConfigError::NoSource) => {
                let text = self.i18n.t("SelectSourceDevice").to_string();
                self.set_status(StatusLevel::Warning, text);
                None
            }
            Err(RouterConfigError::NoTargets) => {
                let text = self.i18n.t("SelectDevice").to_string();
                self.set_status(StatusLevel::Warning, text);
                None
            }
        }
    }

    fn apply_running_config(&mut self) {
        if !self.is_running {
            return;
        }
        // 配置已经落盘，服务会按新配置把路由重启一遍（先停再起）。
        if let Err(e) = self.service.send(&Request::Start) {
            log::error!("Apply running config failed: {e}");
            let text = self
                .i18n
                .t("ErrorStopPrevious")
                .replace("{error}", &e.to_string());
            self.set_status(StatusLevel::Error, text);
        }
    }

    fn prune_invalid_selection(&mut self) {
        let Some(selected) = self.selected_source.as_deref() else {
            return;
        };
        if !self.devices.iter().any(|device| device.id == selected) {
            self.selected_source = self.devices.first().map(|device| device.id.clone());
            self.save_routing_config();
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use audio_core::com_service::device::DeviceState;
    use config::config::{ChannelMode, Config};

    fn device(id: &str) -> DeviceInfo {
        DeviceInfo {
            id: id.to_string(),
            friendly_name: id.to_string(),
            state: DeviceState::Active,
            channels: Some(2),
            channel_mask: None,
            is_default: false,
        }
    }

    /// 控制器的本地预校验必须与共享构造逻辑产出完全一致的 RouterConfig。
    #[test]
    fn controller_preview_matches_shared_builder() {
        let (mut controller, _rx, _dir) = controller_with_config(|cfg| {
            cfg.source_device_id = "src".to_string();
            cfg.outputs = vec![
                config::config::Output {
                    device_id: "live".to_string(),
                    enabled: true,
                    channel_mode: Some(ChannelMode::LeftOnly),
                },
                config::config::Output {
                    device_id: "gone".to_string(),
                    enabled: true,
                    channel_mode: None,
                },
            ];
        });
        controller.devices = vec![device("src"), device("live"), device("gone")];

        let preview = controller.preview_router_config().expect("预校验应当成功");

        let cfg = controller.config_manager.handle().read().clone();
        let shared = router_config::resolve_router_config(&cfg, &controller.devices)
            .expect("共享构造应当成功");

        assert_eq!(
            preview, shared,
            "控制器侧必须与共享构造逻辑产出完全一致的 RouterConfig"
        );
        assert_eq!(preview.targets.len(), 2, "live 与 gone 都在线，都参与");
    }

    /// 预校验失败要给出对应的 i18n 提示，而不是静默返回。
    #[test]
    fn controller_preview_reports_missing_source() {
        let (mut controller, _rx, _dir) = controller_with_config(|cfg| {
            cfg.source_device_id = String::new();
            cfg.outputs = vec![config::config::Output {
                device_id: "live".to_string(),
                enabled: true,
                channel_mode: None,
            }];
        });
        controller.devices = vec![device("src"), device("live")];

        assert!(controller.preview_router_config().is_none());
        assert_eq!(
            controller.status_text,
            controller.i18n.t("SelectSourceDevice")
        );
        assert_eq!(controller.status_level, StatusLevel::Warning);
    }

    #[test]
    fn controller_preview_reports_no_targets() {
        let (mut controller, _rx, _dir) = controller_with_config(|cfg| {
            cfg.source_device_id = "src".to_string();
            cfg.outputs = vec![config::config::Output {
                device_id: "live".to_string(),
                enabled: true,
                channel_mode: None,
            }];
        });
        // 勾选的设备当前不在线 → 没有可用目标
        controller.devices = vec![device("src")];

        assert!(controller.preview_router_config().is_none());
        assert_eq!(controller.status_text, controller.i18n.t("SelectDevice"));
        assert_eq!(controller.status_level, StatusLevel::Warning);
    }

    /// 界面用的「已勾选输出数量」与路由目标的过滤规则必须一致
    /// （都是「已勾选 ∧ 在线 ∧ 不是源设备」）。
    ///
    /// 这两处逻辑分布在渲染热路径（每帧调用）与路由构造里，
    /// 合并成一次调用会让渲染路径分配内存，所以用测试守住它们的一致性。
    #[test]
    fn enabled_output_count_matches_router_config_targets() {
        let (mut controller, _rx, _dir) = controller_with_config(|cfg| {
            cfg.source_device_id = "src".to_string();
            cfg.outputs = vec![
                Output {
                    device_id: "live".to_string(),
                    enabled: true,
                    channel_mode: None,
                },
                Output {
                    device_id: "off".to_string(),
                    enabled: false,
                    channel_mode: None,
                },
                Output {
                    device_id: "gone".to_string(),
                    enabled: true,
                    channel_mode: None,
                },
            ];
        });
        controller.devices = vec![device("src"), device("live"), device("off")];
        controller.selected_source = Some("src".to_string());

        let count = controller.enabled_output_count();

        let cfg = controller.config_manager.handle().read().clone();
        let targets = router_config::resolve_router_config(&cfg, &controller.devices)
            .expect("共享构造应当成功");

        assert_eq!(
            count,
            targets.targets.len(),
            "界面计数与路由目标的过滤规则必须一致"
        );
    }

    /// 造一个控制器：配置写在临时目录里，服务通道留一个接收端用来观察
    /// 控制器到底发了哪些命令。
    fn controller_with_config(
        configure: impl FnOnce(&mut Config),
    ) -> (
        AppController,
        std::sync::mpsc::Receiver<crate::bus::Command>,
        tempfile::TempDir,
    ) {
        let dir = tempfile::tempdir().expect("临时目录");
        let manager = ConfigManager::load(Some(dir.path().to_path_buf())).expect("加载配置");
        configure(&mut manager.handle().write());
        let (tx, rx) = std::sync::mpsc::channel();
        let controller = AppController::new(manager, ServiceHandle::new(tx));
        (controller, rx, dir)
    }

    fn snapshot(router_event: Option<RouterEvent>, event_seq: u64) -> StateSnapshot {
        StateSnapshot {
            running: matches!(router_event, Some(RouterEvent::Started)),
            devices: Vec::new(),
            router_event,
            event_seq,
            message: None,
            hotkey_error: None,
        }
    }

    /// C8：最终态文案由服务确认启动后才写，发起启动时只写临时的"正在启动"。
    #[test]
    fn start_routing_waits_for_service_confirmation_before_final_text() {
        let (mut controller, rx, _dir) = controller_with_config(|cfg| {
            cfg.source_device_id = "src".to_string();
            cfg.outputs = vec![config::config::Output {
                device_id: "out1".to_string(),
                enabled: true,
                channel_mode: None,
            }];
        });
        controller.devices = vec![device("src"), device("out1")];
        controller.selected_source = Some("src".to_string());

        controller.start_routing();

        // 发起启动：只有临时文案，没有"路由到 N 个设备"。
        assert_eq!(controller.status_text, controller.i18n.t("Starting"));
        assert!(
            !controller.status_text.contains("1"),
            "发起启动时不应出现最终态文案：{}",
            controller.status_text
        );
        // 请求确实发出去了。
        assert!(
            matches!(rx.try_recv(), Ok(crate::bus::Command::Ui(Request::Start))),
            "应当向服务线程发出一次启动请求"
        );

        // 服务确认启动后才写最终态文案。
        controller.apply_service_state(snapshot(Some(RouterEvent::Started), 1));
        let expected = controller.i18n.t("RunningOn").replace("{count}", "1");
        assert_eq!(controller.status_text, expected);
        assert_eq!(controller.status_level, StatusLevel::Ok);
    }

    /// C8：启动失败后，之前预校验出来的目标数作废。
    #[test]
    fn failed_start_clears_pending_output_count() {
        let (mut controller, _rx, _dir) = controller_with_config(|cfg| {
            cfg.source_device_id = "src".to_string();
            cfg.outputs = vec![config::config::Output {
                device_id: "out1".to_string(),
                enabled: true,
                channel_mode: None,
            }];
        });
        controller.devices = vec![device("src"), device("out1")];
        controller.selected_source = Some("src".to_string());

        controller.start_routing();
        controller.apply_service_state(snapshot(Some(RouterEvent::Failed), 1));
        assert_eq!(controller.pending_output_count, None);

        // 失败之后再来一次成功事件，计数应退回"当前勾选数"而不是用旧的。
        controller.apply_service_state(snapshot(Some(RouterEvent::Started), 2));
        assert_eq!(controller.pending_output_count, None);
    }

    /// C7：控制器不再重复触发「开机自动路由」——那件事只由服务线程做一次。
    #[test]
    fn applying_service_state_does_not_trigger_auto_route() {
        let (mut controller, rx, _dir) = controller_with_config(|cfg| {
            cfg.general.auto_route = true;
            cfg.source_device_id = "src".to_string();
            cfg.outputs = vec![config::config::Output {
                device_id: "out1".to_string(),
                enabled: true,
                channel_mode: None,
            }];
        });

        controller.apply_service_state(snapshot(None, 1));

        assert!(
            rx.try_recv().is_err(),
            "控制器不应再发启动请求（与服务线程的 auto_route 重复）"
        );
    }
}
