//! 路由配置的唯一构造点。
//!
//! 过去 UI 侧（`AppController`）和服务线程各写了一份 `build_router_config`，
//! 两份逻辑会独立漂移：
//!
//! - 控制器按「在线设备 ∩ 已勾选输出」统计目标（它只用来做预校验和计数）；
//! - 服务线程却只按「已勾选输出」构造目标，设备被拔出后仍然拿着失效的
//!   device_id 去启动路由 —— 结果是**整个路由起不来**，哪怕其它输出设备
//!   都还在线。
//!
//! 现在「配置 + 当前在线设备 → `RouterConfig`」只有这一个函数负责，
//! 两个调用点共用它，语义不会再各自漂移。

use std::collections::HashSet;

use audio_core::com_service::device::DeviceInfo;
use audio_core::router::{RouterConfig, RouterTarget};
use config::config::Config;

/// 构造路由配置失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RouterConfigError {
    /// 还没有选择源设备。
    NoSource,
    /// 没有可用的输出设备：要么一个都没勾选，要么勾选的设备当前不在线。
    NoTargets,
}

/// 把设备列表转成 id 集合，供「在线过滤」使用。
pub fn live_device_ids(devices: &[DeviceInfo]) -> HashSet<String> {
    devices.iter().map(|d| d.id.clone()).collect()
}

/// 由配置与设备列表构造路由配置（在线设备 = 列表里的设备）。
///
/// 这是控制器的预校验与服务线程启动路由**共用**的入口：
/// 两个调用点都调它，语义不会各自漂移。
pub fn resolve_router_config(
    cfg: &Config,
    devices: &[DeviceInfo],
) -> Result<RouterConfig, RouterConfigError> {
    let live = live_device_ids(devices);
    build_router_config(cfg, &live)
}

/// 由配置与当前在线输出设备构造路由配置。
///
/// 目标设备 = 配置里 `enabled` **且** 当前在线 **且** 不是源设备。
///
/// - **在线过滤**：设备被拔出后不再参与本次路由，但配置本身不会被改写，
///   插回来后会自动重新参与路由。这与旧行为的差别在于：旧行为会因为
///   一个失效设备让整个路由启动失败。
/// - **顺序**：保持 `cfg.outputs` 的原有顺序，保证结果确定、可复现。
/// - **源设备**：以配置里持久化的 `source_device_id` 为准（用户选源设备时
///   会立刻落盘，UI 选中态与配置始终一致）。
pub fn build_router_config(
    cfg: &Config,
    live_device_ids: &HashSet<String>,
) -> Result<RouterConfig, RouterConfigError> {
    let source = cfg.source_device_id.as_str();
    if source.trim().is_empty() {
        return Err(RouterConfigError::NoSource);
    }

    let targets: Vec<RouterTarget> = cfg
        .outputs
        .iter()
        .filter(|o| o.enabled)
        .filter(|o| o.device_id != source)
        .filter(|o| live_device_ids.contains(&o.device_id))
        .map(|o| RouterTarget {
            device_id: o.device_id.clone(),
            // `None` 表示用户没设过声道模式，等价于立体声。
            channel_mode: o.channel_mode.unwrap_or_default(),
        })
        .collect();

    if targets.is_empty() {
        return Err(RouterConfigError::NoTargets);
    }

    Ok(RouterConfig {
        source_device_id: Some(source.to_string()),
        targets,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use config::config::{ChannelMode, General, Output};

    fn general() -> General {
        General {
            language: "en".to_string(),
            minimized: false,
            start_with_windows: false,
            auto_route: false,
            nav_pane_expanded: true,
            backdrop: Default::default(),
            close_to_tray: true,
            auto_update_check: true,
            global_hotkey: String::new(),
        }
    }

    fn config_with(source: &str, outputs: Vec<Output>) -> Config {
        Config {
            config_version: 1,
            general: general(),
            source_device_id: source.to_string(),
            outputs,
        }
    }

    fn output(device_id: &str, enabled: bool) -> Output {
        Output {
            device_id: device_id.to_string(),
            enabled,
            channel_mode: None,
        }
    }

    fn ids(devices: &[&str]) -> HashSet<String> {
        devices.iter().map(|d| d.to_string()).collect()
    }

    #[test]
    fn target_requires_enabled_live_and_not_source() {
        let cfg = config_with(
            "src",
            vec![
                output("live", true), // 在线 + 已勾选 → 保留
                output("off", false), // 未勾选 → 排除
                output("src", true),  // 就是源设备 → 排除
                output("gone", true), // 已拔出（不在在线集合）→ 排除
            ],
        );

        let result =
            build_router_config(&cfg, &ids(&["live", "off", "src"])).expect("构造路由配置");

        assert_eq!(result.source_device_id.as_deref(), Some("src"));
        assert_eq!(result.targets.len(), 1);
        assert_eq!(result.targets[0].device_id, "live");
    }

    #[test]
    fn offline_output_is_excluded_without_touching_the_config() {
        let cfg = config_with("src", vec![output("gone", true)]);

        let result = build_router_config(&cfg, &ids(&["src"]));
        assert_eq!(result, Err(RouterConfigError::NoTargets));

        // 在线的过滤只是「本次路由不参与」，不能把用户的勾选状态改掉：
        // 设备插回来后应当自动恢复路由。
        assert_eq!(cfg.outputs.len(), 1);
        assert!(cfg.outputs[0].enabled, "拔线不得改写配置里的 enabled");
        assert_eq!(cfg.outputs[0].device_id, "gone");
    }

    #[test]
    fn missing_source_is_reported() {
        let cfg = config_with("", vec![output("live", true)]);

        assert_eq!(
            build_router_config(&cfg, &ids(&["live"])),
            Err(RouterConfigError::NoSource)
        );
    }

    #[test]
    fn no_targets_is_reported() {
        let cfg = config_with("src", vec![output("live", false)]);

        assert_eq!(
            build_router_config(&cfg, &ids(&["live"])),
            Err(RouterConfigError::NoTargets)
        );
    }

    #[test]
    fn target_order_follows_config_order() {
        let cfg = config_with(
            "src",
            vec![output("a", true), output("b", true), output("c", true)],
        );

        let result = build_router_config(&cfg, &ids(&["a", "b", "c"])).expect("构造路由配置");

        let order: Vec<&str> = result
            .targets
            .iter()
            .map(|t| t.device_id.as_str())
            .collect();
        assert_eq!(order, vec!["a", "b", "c"], "目标顺序必须跟随配置顺序");
    }

    #[test]
    fn channel_mode_defaults_to_stereo_and_otherwise_is_carried_over() {
        let mut with_mode = output("a", true);
        with_mode.channel_mode = Some(ChannelMode::Swap);
        let cfg = config_with("src", vec![output("b", true), with_mode]);

        let result = build_router_config(&cfg, &ids(&["a", "b"])).expect("构造路由配置");

        let b = result
            .targets
            .iter()
            .find(|t| t.device_id == "b")
            .expect("目标 b");
        assert_eq!(b.channel_mode, ChannelMode::Stereo, "未设置时等价于立体声");

        let a = result
            .targets
            .iter()
            .find(|t| t.device_id == "a")
            .expect("目标 a");
        assert_eq!(a.channel_mode, ChannelMode::Swap);
    }
}
