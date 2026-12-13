use anyhow::{Context, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// 临时文件名的进程内自增计数器：同一目录下并发保存时文件名唯一，
/// 避免两个写方踩踏同一个 `settings.toml.tmp`（A 写一半被 B 截断，
/// A 再 rename 出半截 TOML）。
static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// 容器级 `#[serde(default)]`：旧版 settings.toml 缺字段（config_version /
/// general / source_device_id）时整体回落到 `Config::default()`，
/// 而不是让 `toml::from_str` 报错、应用起不来。
/// 只影响「读」，序列化输出与改动前逐字节一致。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub config_version: i32,
    pub general: General,
    pub source_device_id: String,
    #[serde(default)]
    pub outputs: Vec<Output>,
}

/// 容器级 `#[serde(default)]`：`[general]` 表缺 language / minimized /
/// start_with_windows / auto_route 时回落到 `General::default()`。
/// 三个语义为 true 的 bool（nav_pane_expanded / close_to_tray /
/// auto_update_check）保留字段级 default_true，缺字段时同样取 true。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct General {
    pub language: String,
    pub minimized: bool,          // Whether to start minimized to tray
    pub start_with_windows: bool, // Whether to launch app at system startup
    pub auto_route: bool,         // Whether to auto-start routing on app launch
    #[serde(default = "default_true")]
    pub nav_pane_expanded: bool, // Whether the navigation pane is expanded
    #[serde(default)]
    pub backdrop: Backdrop, // Window backdrop material
    #[serde(default = "default_true")]
    pub close_to_tray: bool, // Whether closing the window minimizes to tray
    #[serde(default = "default_true")]
    pub auto_update_check: bool, // Whether to automatically check for updates on startup
    /// 全局热键，用于显示/隐藏窗口；空字符串表示不注册。
    ///
    /// 格式如 `Ctrl+Alt+M`，由 `app_core::hotkey` 解析。
    #[serde(default)]
    pub global_hotkey: String,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Backdrop {
    // alias："None" 是曾经存在、后来被移除的选项。旧 settings.toml 里可能还留着
    // 这个值，直接映射到默认材质，避免反序列化失败导致整个配置加载出错。
    #[default]
    #[serde(alias = "None")]
    Mica,
    MicaAlt,
    Acrylic,
}

impl Backdrop {
    /// 全部背景材质，顺序 = UI 下拉框顺序。
    ///
    /// 下拉项文案与「序号 → 枚举」的映射都以这张表为准：新增变体只在这里
    /// 加一行，界面和消息处理自动跟上（曾经因为两份列表各写一遍而漏掉过一项）。
    pub const ALL: [Backdrop; 3] = [Backdrop::Mica, Backdrop::MicaAlt, Backdrop::Acrylic];

    /// 在 `ALL` 中的位置（即下拉框序号）。
    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|b| *b == self)
            .expect("ALL 必须覆盖全部变体")
    }

    /// `index()` 的逆运算；越界返回 `None`。
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Output {
    pub device_id: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// 声道模式；`None` 表示默认（Stereo）。
    ///
    /// 强类型后反序列化见 `ChannelMode` 的 `Deserialize`：
    /// 规范串 + 旧别名都能读，未知值回落 Stereo 而不是让整个配置加载失败。
    #[serde(default)]
    pub channel_mode: Option<ChannelMode>,
}

/// 声道模式。序列化只输出规范串（见 `as_config_str`），
/// 反序列化额外接受旧别名 "Left"/"Right"，未知值回落 Stereo。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChannelMode {
    #[default]
    Stereo,
    LeftMono,
    RightMono,
    Mono,
    Swap,
    LeftOnly,
    RightOnly,
}

impl ChannelMode {
    /// 全部声道模式，顺序 = 枚举声明顺序 = UI 下拉框顺序。
    ///
    /// `index()` / `from_index()` 与 UI 查表都以这张表为准：
    /// 新增变体时只在这里加一行，调用方的序号映射自动跟上。
    pub const ALL: [ChannelMode; 7] = [
        ChannelMode::Stereo,
        ChannelMode::LeftMono,
        ChannelMode::RightMono,
        ChannelMode::Mono,
        ChannelMode::Swap,
        ChannelMode::LeftOnly,
        ChannelMode::RightOnly,
    ];

    /// 在 `ALL` 中的位置（即 UI 下拉框序号）。
    pub fn index(self) -> usize {
        Self::ALL
            .iter()
            .position(|mode| *mode == self)
            .expect("ALL 必须覆盖全部变体")
    }

    /// `index()` 的逆运算；越界返回 `None`。
    pub fn from_index(index: usize) -> Option<Self> {
        Self::ALL.get(index).copied()
    }

    /// 唯一的规范串来源；序列化即输出它，保证 settings.toml 语义不变。
    pub fn as_config_str(self) -> &'static str {
        match self {
            Self::Stereo => "Stereo",
            Self::LeftMono => "LeftMono",
            Self::RightMono => "RightMono",
            Self::Mono => "Mono",
            Self::Swap => "Swap",
            Self::LeftOnly => "LeftOnly",
            Self::RightOnly => "RightOnly",
        }
    }

    /// 字符串 → 枚举：规范串、以及迁移期必须继续接受的旧别名
    /// "Left"→LeftMono / "Right"→RightMono。
    ///
    /// 未知值不返回错误而是回落 Stereo：settings.toml 是用户手改的文件，
    /// 一个拼错的值不应该让应用起不来；但也不能静默吞掉，
    /// 记一条 warn 让「配置被忽略了」可观测。
    fn parse(value: &str) -> Self {
        match value {
            "Stereo" => Self::Stereo,
            "LeftMono" | "Left" => Self::LeftMono,
            "RightMono" | "Right" => Self::RightMono,
            "Mono" => Self::Mono,
            "Swap" => Self::Swap,
            "LeftOnly" => Self::LeftOnly,
            "RightOnly" => Self::RightOnly,
            other => {
                log::warn!("未知的声道模式 {other:?}，按 Stereo 处理");
                Self::Stereo
            }
        }
    }
}

impl Serialize for ChannelMode {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        // 输出与旧版完全相同的规范串，settings.toml 语义不变。
        serializer.serialize_str(self.as_config_str())
    }
}

impl<'de> Deserialize<'de> for ChannelMode {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        struct ChannelModeVisitor;

        impl<'de> serde::de::Visitor<'de> for ChannelModeVisitor {
            type Value = ChannelMode;

            fn expecting(&self, formatter: &mut std::fmt::Formatter) -> std::fmt::Result {
                formatter.write_str("a channel mode string")
            }

            fn visit_str<E>(self, value: &str) -> Result<Self::Value, E>
            where
                E: serde::de::Error,
            {
                // 未知值在这里已经回落 Stereo，不会冒泡成解析错误。
                Ok(ChannelMode::parse(value))
            }
        }

        deserializer.deserialize_str(ChannelModeVisitor)
    }
}

fn default_true() -> bool {
    true
}

impl Default for Config {
    fn default() -> Self {
        Self::default_with_language("en")
    }
}

/// 手写 Default 而不是 derive：`bool` 的默认值是 `false`，
/// 但 nav_pane_expanded / close_to_tray / auto_update_check 语义上是 `true`。
/// 取值必须与 `Config::default_with_language` 里的 General 字段完全一致，
/// 否则「旧配置缺字段」与「全新默认配置」会走两条不同的默认值路径。
impl Default for General {
    fn default() -> Self {
        Self {
            language: "en".to_string(),
            minimized: false,
            start_with_windows: false,
            auto_route: false,
            nav_pane_expanded: true,
            backdrop: Backdrop::default(),
            close_to_tray: true,
            auto_update_check: true,
            global_hotkey: String::new(),
        }
    }
}

impl Config {
    /// 生成一份默认配置，界面语言由调用方指定。
    ///
    /// 首次启动时调用方用系统 UI 语言填充（见
    /// `app_core::i18n::detect_system_locale`）；`Config::default()`
    /// 仍然用英文，保持既有语义。
    pub fn default_with_language(language: &str) -> Self {
        Self {
            config_version: 1,
            general: General {
                language: language.to_string(),
                auto_route: false,
                minimized: false,
                start_with_windows: false,
                nav_pane_expanded: true,
                backdrop: Backdrop::default(),
                close_to_tray: true,
                auto_update_check: true,
                global_hotkey: String::new(),
            },
            source_device_id: String::new(),
            outputs: Vec::new(),
        }
    }

    /// 校验 config 加载后是否处于可接受的 schema 范围内。
    ///
    /// 1. `config_version` 必须匹配当前支持的主版本(目前 1),
    ///    不匹配时记 warn 但不阻断,方便未来追加 v2 schema 时降级读取。
    /// 2. `outputs` 中 `device_id` 必须唯一,防止用户手改配置文件
    ///    填入重复条目导致 controller 逻辑误判。
    pub fn validate(&self) -> Result<()> {
        if self.config_version != 1 {
            log::warn!(
                "Config config_version={} differs from supported version 1; \
                 some fields may be ignored",
                self.config_version
            );
        }

        let mut seen = std::collections::HashSet::new();
        for out in &self.outputs {
            if !seen.insert(&out.device_id) {
                anyhow::bail!("Duplicate output device_id in config: {}", out.device_id);
            }
        }

        Ok(())
    }
}

/// Manager providing thread-safe access and persistence.
///
/// 可克隆：内部只有路径与一个 `Arc<RwLock<Config>>`，克隆出来的实例共享
/// 同一份内存状态。UI 线程与路由线程各自持有一份，改动立刻互相可见。
#[derive(Clone)]
pub struct ConfigManager {
    path: PathBuf,
    inner: Arc<RwLock<Config>>,
}

impl ConfigManager {
    /// Load config from given base path (parent directory), or from default directory if None.
    /// If file does not exist, a default config is created and written.
    pub fn load(basepath: Option<PathBuf>) -> Result<Self> {
        Self::load_with_default_language(basepath, "en")
    }

    /// Same as [`ConfigManager::load`], but the language of the freshly
    /// created default config is taken from `language`.
    ///
    /// An already existing config file wins: the language the user picked in
    /// the settings UI is never overwritten by the system language.
    pub fn load_with_default_language(basepath: Option<PathBuf>, language: &str) -> Result<Self> {
        let config_dir = basepath.unwrap_or_else(default_config_dir);
        let config_path = config_dir.join("settings.toml");

        if config_path.exists() {
            let s = fs::read_to_string(&config_path)
                .with_context(|| format!("reading config file: {}", config_path.display()))?;
            let cfg: Config = toml::from_str(&s).context("parsing TOML config")?;
            cfg.validate()?;
            Ok(Self {
                path: config_path,
                inner: Arc::new(RwLock::new(cfg)),
            })
        } else {
            // create parent dir if needed
            fs::create_dir_all(&config_dir)
                .with_context(|| format!("creating config dir: {}", config_dir.display()))?;

            let cfg = Config::default_with_language(language);
            let toml_str = toml::to_string_pretty(&cfg).context("serializing default config")?;
            let mut f = fs::File::create(&config_path)
                .with_context(|| format!("creating config file: {}", config_path.display()))?;
            f.write_all(toml_str.as_bytes())?;
            Ok(Self {
                path: config_path,
                inner: Arc::new(RwLock::new(cfg)),
            })
        }
    }

    /// 把一份配置原子替换到磁盘：先写同目录下唯一命名的临时文件，
    /// 再 `sync_all()` 落盘，最后 `rename` 覆盖目标
    /// （Windows 上 `std::fs::rename` 会替换已存在的目标文件）。
    ///
    /// update() 的落盘走这里，避免写盘逻辑出现两份。
    /// 任何一步失败都会清理临时文件，不留垃圾 `.tmp`。
    fn write_to_disk(path: &Path, cfg: &Config) -> Result<()> {
        // 唯一临时文件名：stem + pid + 进程内自增计数，直接拼出
        // settings.<pid>.<n>.tmp。不能对带扩展名的中间结果再调
        // with_extension——那会把计数段当扩展名吃掉，所有写方又撞回
        // 同一个固定名。`.tmp` 结尾保证 `*.tmp` glob 能一眼认出残留。
        let unique = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let stem = path
            .file_stem()
            .and_then(|n| n.to_str())
            .unwrap_or("settings");
        let tmp = path.with_file_name(format!("{stem}.{}.{}.tmp", std::process::id(), unique));

        let s = toml::to_string_pretty(cfg).context("serializing config")?;
        let mut f = match fs::File::create(&tmp) {
            Ok(f) => f,
            Err(e) => {
                let _ = fs::remove_file(&tmp);
                return Err(e)
                    .with_context(|| format!("creating tmp config file: {}", tmp.display()));
            }
        };
        if let Err(e) = f.write_all(s.as_bytes()) {
            let _ = fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("writing tmp config file: {}", tmp.display()));
        }
        if let Err(e) = f.sync_all() {
            let _ = fs::remove_file(&tmp);
            return Err(e).with_context(|| format!("syncing tmp config file: {}", tmp.display()));
        }
        if let Err(e) = fs::rename(&tmp, path) {
            let _ = fs::remove_file(&tmp);
            return Err(e).with_context(|| {
                format!(
                    "renaming tmp config {} -> {}",
                    tmp.display(),
                    path.display()
                )
            })?;
        }
        Ok(())
    }

    /// Returns a cloneable handle to the inner Arc<RwLock<Config>> to allow reads/writes.
    pub fn handle(&self) -> Arc<RwLock<Config>> {
        self.inner.clone()
    }

    /// Atomically update config using closure and persist to disk.
    ///
    /// 流程（任何一步失败，内存与磁盘都不动）：
    /// 1. 取写锁，克隆当前配置为候选；
    /// 2. 对候选执行闭包 f；
    /// 3. 对候选 validate()（失败直接返回 Err，内存与磁盘都不变）；
    /// 4. 候选落盘（临时文件 + rename）；
    /// 5. 全部成功后才把候选提交回内存。
    ///
    /// 写盘期间持有写锁：写盘是罕见操作，这样并发 update 不会交错。
    /// 注意副作用：update 期间（磁盘 IO 完成前）读锁被阻塞，
    /// 调用方不要持读锁再调 update。
    pub fn update<F>(&self, f: F) -> Result<()>
    where
        F: FnOnce(&mut Config),
    {
        // 整个流程持写锁：候选 → 校验 → 落盘 → 提交内存。
        //
        // 写盘期间**不释放**写锁：否则两个并发 update 可能交错成
        // 「A 落盘、B 落盘、B 提交内存、A 提交内存」，内存与磁盘就会分叉。
        // 实测这个窗口很窄（320 次并发更新也复现不出分叉），但持锁写法
        // 从构造上杜绝了它；写盘是稀疏操作，短暂阻塞读锁可以接受。
        let mut cfg = self.inner.write();
        let mut candidate = cfg.clone();
        f(&mut candidate);
        candidate.validate()?;
        Self::write_to_disk(&self.path, &candidate)?;
        // 提交回内存：到这里磁盘已经是候选内容，内存替换不会造成分叉。
        *cfg = candidate;
        Ok(())
    }

    /// Access path used for persistence (useful for tests)
    pub fn path(&self) -> &Path {
        &self.path
    }
}

fn default_config_dir() -> PathBuf {
    // Use the directory where the executable is located
    std::env::current_exe()
        .ok()
        .and_then(|exe_path| exe_path.parent().map(|p| p.to_path_buf()))
        .unwrap_or_else(|| Path::new(".").to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    /// 下拉顺序与「序号 → 枚举」的映射必须同源，否则会出现
    /// 「列表少一项、选中项错位」这类问题。
    #[test]
    fn backdrop_all_is_self_consistent() {
        assert_eq!(Backdrop::ALL.len(), 3);
        for (i, backdrop) in Backdrop::ALL.iter().enumerate() {
            assert_eq!(backdrop.index(), i);
            assert_eq!(Backdrop::from_index(i), Some(*backdrop));
        }
        assert_eq!(Backdrop::from_index(3), None);
        // 默认材质是列表第一项。
        assert_eq!(Backdrop::default(), Backdrop::ALL[0]);
    }

    #[test]
    fn roundtrip_serialize_deserialize() {
        let cfg = Config {
            config_version: 1,
            general: General {
                language: "en".to_string(),
                auto_route: false,
                minimized: false,
                start_with_windows: false,
                nav_pane_expanded: true,
                backdrop: Backdrop::default(),
                close_to_tray: true,
                auto_update_check: true,
                global_hotkey: String::new(),
            },
            source_device_id: "src1".to_string(),
            outputs: vec![Output {
                device_id: "out1".to_string(),
                enabled: true,
                channel_mode: None,
            }],
        };
        let s = toml::to_string_pretty(&cfg).expect("serialize");
        let decoded: Config = toml::from_str(&s).expect("deserialize");
        assert_eq!(decoded.config_version, 1);
        assert_eq!(decoded.outputs.len(), 1);
        assert_eq!(decoded.outputs[0].device_id, "out1");
    }

    #[test]
    fn channel_mode_serde_roundtrip_all_variants() {
        for mode in ChannelMode::ALL {
            let out = Output {
                device_id: "out1".to_string(),
                enabled: true,
                channel_mode: Some(mode),
            };
            let s = toml::to_string(&out).expect("serialize");
            // 序列化出的必须是规范串，而不是枚举的其它表示。
            assert!(
                s.contains(&format!("channel_mode = \"{}\"", mode.as_config_str())),
                "serialized: {s}"
            );
            let decoded: Output = toml::from_str(&s).expect("deserialize");
            assert_eq!(decoded.channel_mode, Some(mode));
        }
    }

    #[test]
    fn channel_mode_accepts_legacy_aliases() {
        // 旧版 settings.toml 里写的是 "Left" / "Right"，升级后必须仍能读出
        // 原来的语义，否则用户的声道设置会悄悄变成 Stereo。
        for (raw, expected) in [
            ("Left", ChannelMode::LeftMono),
            ("Right", ChannelMode::RightMono),
        ] {
            let s = format!("device_id = \"out1\"\nenabled = true\nchannel_mode = \"{raw}\"\n");
            let out: Output = toml::from_str(&s).expect("deserialize");
            assert_eq!(out.channel_mode, Some(expected), "raw: {raw}");
        }
    }

    #[test]
    fn channel_mode_unknown_value_does_not_fail_load() {
        // 手改 settings.toml 拼错值不能阻断启动：解析成功并回落 Stereo。
        let s = "device_id = \"out1\"\nenabled = true\nchannel_mode = \"bogus\"\n";
        let out: Output = toml::from_str(s).expect("unknown value must not fail");
        assert_eq!(out.channel_mode, Some(ChannelMode::Stereo));

        // 整份 Config 走同一条路径也不报错：从一份合法 TOML 出发，
        // 只把 channel_mode 的值换成 bogus，模拟用户手改配置文件。
        let mut cfg = Config::default_with_language("en");
        cfg.outputs.push(Output {
            device_id: "out1".to_string(),
            enabled: true,
            channel_mode: Some(ChannelMode::Stereo),
        });
        let mut s = toml::to_string_pretty(&cfg).expect("serialize");
        s = s.replace("\"Stereo\"", "\"bogus\"");
        let cfg: Config = toml::from_str(&s).expect("unknown value must not fail Config");
        assert_eq!(cfg.outputs[0].channel_mode, Some(ChannelMode::Stereo));
    }

    #[test]
    fn channel_mode_none_means_stereo() {
        // 缺失与显式 null 都解析为 None；消费端（controller / runtime）
        // 用 unwrap_or(Stereo) 等效处理，None 与 Stereo 行为一致。
        let missing: Output =
            toml::from_str("device_id = \"out1\"\nenabled = true\n").expect("deserialize");
        assert_eq!(missing.channel_mode, None);

        assert_eq!(ChannelMode::default(), ChannelMode::Stereo);
        assert_eq!(ChannelMode::from_index(0), Some(ChannelMode::Stereo));
    }

    #[test]
    fn channel_mode_all_table_is_self_consistent() {
        assert_eq!(ChannelMode::ALL.len(), 7);

        // 无重复
        for (i, mode) in ChannelMode::ALL.iter().enumerate() {
            assert_eq!(ChannelMode::ALL.iter().filter(|m| *m == mode).count(), 1);
            assert_eq!(mode.index(), i);
        }

        // index / from_index 互逆
        for (i, mode) in ChannelMode::ALL.iter().enumerate() {
            assert_eq!(ChannelMode::from_index(i), Some(*mode));
            assert_eq!(ChannelMode::from_index(mode.index()), Some(*mode));
        }
        assert_eq!(ChannelMode::from_index(ChannelMode::ALL.len()), None);

        // 顺序与枚举声明顺序一致（UI 下拉框顺序不得漂移）。
        assert_eq!(ChannelMode::ALL[0], ChannelMode::Stereo);
        assert_eq!(ChannelMode::ALL[1], ChannelMode::LeftMono);
        assert_eq!(ChannelMode::ALL[2], ChannelMode::RightMono);
        assert_eq!(ChannelMode::ALL[3], ChannelMode::Mono);
        assert_eq!(ChannelMode::ALL[4], ChannelMode::Swap);
        assert_eq!(ChannelMode::ALL[5], ChannelMode::LeftOnly);
        assert_eq!(ChannelMode::ALL[6], ChannelMode::RightOnly);
    }

    #[test]
    fn config_toml_roundtrip_keeps_channel_mode_string() {
        let cfg = Config {
            config_version: 1,
            general: General {
                language: "en".to_string(),
                auto_route: false,
                minimized: false,
                start_with_windows: false,
                nav_pane_expanded: true,
                backdrop: Backdrop::default(),
                close_to_tray: true,
                auto_update_check: true,
                global_hotkey: String::new(),
            },
            source_device_id: "src1".to_string(),
            outputs: vec![Output {
                device_id: "out1".to_string(),
                enabled: true,
                channel_mode: Some(ChannelMode::Stereo),
            }],
        };
        let s = toml::to_string_pretty(&cfg).expect("serialize");
        assert!(s.contains("channel_mode = \"Stereo\""), "toml: {s}");
        let decoded: Config = toml::from_str(&s).expect("deserialize");
        assert_eq!(decoded.outputs[0].channel_mode, Some(ChannelMode::Stereo));
    }

    #[test]
    fn load_creates_default_file() {
        let td = tempdir().unwrap();
        let config_dir = td.path().to_path_buf();
        let expected_config_path = config_dir.join("settings.toml");
        assert!(!expected_config_path.exists());
        let mgr = ConfigManager::load(Some(config_dir)).expect("load");
        assert!(expected_config_path.exists());
        let cfg = mgr.handle();
        let c = cfg.read();
        assert_eq!(c.config_version, 1);
    }

    #[test]
    fn load_with_default_language_uses_given_language() {
        let td = tempdir().unwrap();
        let config_dir = td.path().to_path_buf();
        let expected_config_path = config_dir.join("settings.toml");

        let mgr = ConfigManager::load_with_default_language(Some(config_dir), "zh").expect("load");
        assert_eq!(mgr.handle().read().general.language, "zh");

        let s = fs::read_to_string(&expected_config_path).expect("read file");
        assert!(s.contains("language = \"zh\""));
    }

    #[test]
    fn existing_config_keeps_user_language() {
        let td = tempdir().unwrap();
        let config_dir = td.path().to_path_buf();
        let expected_config_path = config_dir.join("settings.toml");

        // 模拟"用户已经手动选过语言"的既有配置
        let existing = Config::default_with_language("en");
        fs::write(
            &expected_config_path,
            toml::to_string_pretty(&existing).expect("serialize"),
        )
        .expect("write file");

        // 系统语言是中文，但既有配置优先，不能被覆盖
        let mgr = ConfigManager::load_with_default_language(Some(config_dir), "zh").expect("load");
        assert_eq!(mgr.handle().read().general.language, "en");
    }

    #[test]
    fn update_persists_changes() {
        let td = tempdir().unwrap();
        let config_dir = td.path().to_path_buf();
        let expected_config_path = config_dir.join("settings.toml");
        let mgr = ConfigManager::load(Some(config_dir)).expect("load");
        mgr.update(|c| {
            c.general.language = "zh".to_string();
        })
        .expect("update");
        let s = fs::read_to_string(&expected_config_path).expect("read file");
        assert!(s.contains("language = \"zh\""));
    }

    // ---- C1 / C3 / C4 新增单测 ----

    /// C1：旧版 settings.toml 缺字段时必须能加载，且缺失字段取默认值。
    /// 覆盖：整表缺失（[general] 不存在）、表内字段缺失、config_version 缺失、
    /// outputs 缺失。
    #[test]
    fn legacy_config_missing_fields_loads_with_defaults() {
        // 1) 完全不含 [general] 表，顶层字段也几乎全缺。
        let td = tempdir().unwrap();
        fs::write(
            td.path().join("settings.toml"),
            "source_device_id = \"src\"\n",
        )
        .unwrap();
        let mgr = ConfigManager::load(Some(td.path().to_path_buf())).expect("load");
        let handle = mgr.handle();
        let c = handle.read();
        assert_eq!(c.config_version, 1, "缺 config_version 应回落到 1");
        assert_eq!(
            c.general.language, "en",
            "缺 [general] 表时 language 应为 en"
        );
        assert!(
            c.general.close_to_tray,
            "缺 [general] 表时 close_to_tray 应为 true"
        );
        assert!(
            c.general.auto_update_check,
            "缺 [general] 表时 auto_update_check 应为 true"
        );
        assert!(
            c.general.nav_pane_expanded,
            "缺 [general] 表时 nav_pane_expanded 应为 true"
        );
        assert!(!c.general.minimized);
        assert!(!c.general.start_with_windows);
        assert!(!c.general.auto_route);
        assert_eq!(c.source_device_id, "src", "已存在的字段不能被默认值覆盖");
        assert!(c.outputs.is_empty(), "缺 outputs 应为空数组");

        // 2) [general] 表存在但缺 language / minimized / start_with_windows / auto_route。
        let td = tempdir().unwrap();
        fs::write(
            td.path().join("settings.toml"),
            "config_version = 1\nsource_device_id = \"src\"\n\n[general]\nnav_pane_expanded = false\n",
        )
        .unwrap();
        let mgr = ConfigManager::load(Some(td.path().to_path_buf())).expect("load");
        let handle = mgr.handle();
        let c = handle.read();
        assert_eq!(c.general.language, "en", "缺 language 应为 en");
        assert!(!c.general.minimized, "缺 minimized 应为 false");
        assert!(
            !c.general.start_with_windows,
            "缺 start_with_windows 应为 false"
        );
        assert!(!c.general.auto_route, "缺 auto_route 应为 false");
        assert!(!c.general.nav_pane_expanded, "显式 false 不能被默认值覆盖");
        assert_eq!(
            c.general.backdrop,
            Backdrop::Mica,
            "缺 backdrop 应为默认 Mica"
        );
        assert_eq!(c.general.global_hotkey, "", "缺 global_hotkey 应为空串");

        // 3) validate 仍然生效：加载失败路径不受 default 影响。
        let td = tempdir().unwrap();
        fs::write(
            td.path().join("settings.toml"),
            "config_version = 1\nsource_device_id = \"src\"\n\n[[outputs]]\ndevice_id = \"a\"\n\n[[outputs]]\ndevice_id = \"a\"\n",
        )
        .unwrap();
        assert!(
            ConfigManager::load(Some(td.path().to_path_buf())).is_err(),
            "重复 device_id 必须拒绝"
        );
    }

    /// C4：validate 失败时，update 返回 Err，且内存与磁盘都不变。
    #[test]
    fn update_validate_failure_keeps_memory_and_disk() {
        let td = tempdir().unwrap();
        let dir = td.path().to_path_buf();
        let path = dir.join("settings.toml");
        let mgr = ConfigManager::load(Some(dir.clone())).expect("load");
        let before_disk = fs::read_to_string(&path).expect("read before");

        let err = mgr
            .update(|c| {
                // 制造重复 device_id，validate() 会 bail。
                for _ in 0..2 {
                    c.outputs.push(Output {
                        device_id: "out1".to_string(),
                        enabled: true,
                        channel_mode: None,
                    });
                }
            })
            .expect_err("validate 失败必须返回 Err");
        let _ = err;

        let after_disk = fs::read_to_string(&path).expect("read after");
        assert_eq!(before_disk, after_disk, "磁盘内容必须与调用前一致");
        let handle = mgr.handle();
        let c = handle.read();
        assert!(c.outputs.is_empty(), "内存 outputs 必须仍为空");
    }

    /// C4：写盘失败时，update 返回 Err 且内存不变。
    /// 构造手段：让 settings.toml 位置上存在一个同名目录，File::create 必然失败。
    #[test]
    fn update_disk_failure_keeps_memory() {
        let td = tempdir().unwrap();
        let dir = td.path().to_path_buf();
        let path = dir.join("settings.toml");
        fs::create_dir(&path).expect("mkdir settings.toml");
        // 手工构造 manager：load 会因 read_to_string 失败而走不通。
        let mgr = ConfigManager {
            path: path.clone(),
            inner: Arc::new(RwLock::new(Config::default_with_language("en"))),
        };

        let err = mgr
            .update(|c| {
                c.general.language = "zh".to_string();
            })
            .expect_err("写盘失败必须返回 Err");
        let _ = err;

        assert_eq!(
            mgr.handle().read().general.language,
            "en",
            "内存必须保持调用前的值"
        );
        assert!(path.is_dir(), "目标路径仍是目录，未被半截写入破坏");
    }

    /// C3/C4：并发 update 不损坏文件，也不留 .tmp 残留。
    #[test]
    fn concurrent_updates_do_not_corrupt_file() {
        const THREADS: usize = 4;
        const UPDATES_PER_THREAD: usize = 5;

        let td = tempdir().unwrap();
        let dir = td.path().to_path_buf();
        let mgr = Arc::new(ConfigManager::load(Some(dir.clone())).expect("load"));

        let mut handles = Vec::new();
        for t in 0..THREADS {
            let mgr = mgr.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..UPDATES_PER_THREAD {
                    mgr.update(|c| {
                        c.general.language = format!("t{t}-{i}");
                    })
                    .expect("update");
                }
            }));
        }
        for h in handles {
            h.join().expect("join");
        }

        // 文件必须是完整可解析的 TOML，且内容自洽。
        let s = fs::read_to_string(dir.join("settings.toml")).expect("read settings.toml");
        let cfg: Config = toml::from_str(&s).expect("settings.toml 必须可被解析");
        assert_eq!(cfg.config_version, 1);
        assert!(!cfg.general.language.is_empty());

        // 目录里不能残留 .tmp 垃圾。
        assert_no_tmp_files(&dir);
    }

    /// C3/C5：一次成功的 update 后，临时文件必须已被 rename 掉。
    #[test]
    fn successful_update_leaves_no_tmp_files() {
        let td = tempdir().unwrap();
        let dir = td.path().to_path_buf();
        let mgr = ConfigManager::load(Some(dir.clone())).expect("load");
        mgr.update(|c| {
            c.general.language = "zh".to_string();
        })
        .expect("update");
        assert!(dir.join("settings.toml").is_file());
        assert_no_tmp_files(&dir);
    }

    /// 约束：序列化输出形态不变（#[serde(default)] 只影响读）。
    #[test]
    fn serialization_format_unchanged() {
        let cfg = Config {
            config_version: 1,
            general: General {
                language: "en".to_string(),
                auto_route: false,
                minimized: false,
                start_with_windows: false,
                nav_pane_expanded: true,
                backdrop: Backdrop::default(),
                close_to_tray: true,
                auto_update_check: true,
                global_hotkey: String::new(),
            },
            source_device_id: "src1".to_string(),
            outputs: vec![Output {
                device_id: "out1".to_string(),
                enabled: true,
                channel_mode: Some(ChannelMode::Stereo),
            }],
        };
        let s = toml::to_string_pretty(&cfg).expect("serialize");
        assert!(s.contains("config_version = 1"), "toml: {s}");
        assert!(s.contains("source_device_id = \"src1\""), "toml: {s}");
        assert!(s.contains("language = \"en\""), "toml: {s}");
        assert!(s.contains("nav_pane_expanded = true"), "toml: {s}");
        assert!(s.contains("close_to_tray = true"), "toml: {s}");
        assert!(s.contains("auto_update_check = true"), "toml: {s}");
        assert!(s.contains("device_id = \"out1\""), "toml: {s}");
        assert!(s.contains("channel_mode = \"Stereo\""), "toml: {s}");
        // 默认配置同样要能序列化出关键字段（fields 齐全，不因 default 属性缺失）。
        let d = toml::to_string_pretty(&Config::default_with_language("en")).expect("serialize");
        assert!(d.contains("config_version = 1"), "toml: {d}");
        assert!(d.contains("language = \"en\""), "toml: {d}");
    }

    /// 并发 update 之后，内存里的配置必须与磁盘上的文件完全一致。
    ///
    /// `update()` 在整个「候选 → 校验 → 落盘 → 提交内存」过程中持写锁，
    /// 所以并发写入不会交错成「内存是 A、磁盘是 B」。
    ///
    /// 说明：这条测试是**回归护栏**，不是已知缺陷的复现——实测把落盘挪到
    /// 写锁之外时，这个竞态窗口窄到 320 次并发更新也复现不出分叉，
    /// 但它确实存在。持锁写法从构造上杜绝了它。
    #[test]
    fn concurrent_updates_leave_memory_and_disk_consistent() {
        let dir = tempdir().expect("临时目录");
        let mgr = std::sync::Arc::new(
            ConfigManager::load(Some(dir.path().to_path_buf())).expect("加载配置"),
        );

        let mut handles = Vec::new();
        for worker in 0..4 {
            let mgr = std::sync::Arc::clone(&mgr);
            handles.push(std::thread::spawn(move || {
                for round in 0..15 {
                    let id = format!("out-{worker}-{round}");
                    mgr.update(|cfg| {
                        cfg.outputs.push(Output {
                            device_id: id,
                            enabled: true,
                            channel_mode: None,
                        });
                    })
                    .expect("update 应当成功");
                }
            }));
        }
        for handle in handles {
            handle.join().expect("线程应当正常结束");
        }

        let in_memory = mgr.handle().read().clone();
        let on_disk: Config =
            toml::from_str(&fs::read_to_string(mgr.path()).expect("读取磁盘配置"))
                .expect("磁盘配置应当可解析");

        assert_eq!(
            in_memory.outputs.len(),
            on_disk.outputs.len(),
            "内存与磁盘的 outputs 数量必须一致"
        );
        let memory_ids: Vec<&str> = in_memory
            .outputs
            .iter()
            .map(|o| o.device_id.as_str())
            .collect();
        let disk_ids: Vec<&str> = on_disk
            .outputs
            .iter()
            .map(|o| o.device_id.as_str())
            .collect();
        assert_eq!(memory_ids, disk_ids, "内存与磁盘必须完全一致，不能分叉");
    }

    /// 辅助：断言目录里没有任何 .tmp 残留文件。
    fn assert_no_tmp_files(dir: &Path) {
        let mut leftovers: Vec<String> = fs::read_dir(dir)
            .expect("read_dir")
            .filter_map(|e| e.ok())
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|name| name.ends_with(".tmp"))
            .collect();
        leftovers.sort();
        assert!(leftovers.is_empty(), "残留临时文件: {leftovers:?}");
    }
}
