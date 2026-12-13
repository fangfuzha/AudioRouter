//! Router configuration.

pub use ::config::config::ChannelMode;
use serde::{Deserialize, Serialize};

// PartialEq 是为了能直接断言「两个调用点构造出的 RouterConfig 完全一致」，
// 这正是路由配置单一构造点要守住的不变量。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterConfig {
    pub source_device_id: Option<String>,
    pub targets: Vec<RouterTarget>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RouterTarget {
    pub device_id: String,
    pub channel_mode: ChannelMode,
}
