//! 通过 GitHub API 检测新版本并执行自动更新。
//!
//! - 检测：GET https://api.github.com/repos/{owner}/{repo}/releases/latest
//! - 对比：semver 比较当前版本与最新版 tag（去掉前缀 v）
//! - 下载：从 release assets 中匹配**当前部署模式**的安装包
//!   （自包含 `AudioRouter-Setup-<ver>-x64.exe`，
//!   框架依赖 `AudioRouter-Setup-<ver>-x64-fd.exe`）
//! - 安装：下载到临时目录后启动安装包并退出当前进程

use std::path::PathBuf;
use std::sync::{OnceLock, RwLock};

use semver::Version;

const GITHUB_OWNER: &str = "fangfuzha";
const GITHUB_REPO: &str = "AudioRouter";
const USER_AGENT: &str = "AudioRouter-Updater";
/// 安装包文件名前缀（两个部署模式共用）。
const INSTALLER_PATTERN: &str = "AudioRouter-Setup-";
/// 自包含安装包的文件名后缀。
const SELF_CONTAINED_SUFFIX: &str = "-x64.exe";
/// 框架依赖安装包的文件名后缀。
const FRAMEWORK_DEPENDENT_SUFFIX: &str = "-x64-fd.exe";

/// 部署模式：自包含 与 框架依赖。
///
/// 这两条线是**互相独立的更新路径**：每个变体更新时只认自己那条线的
/// 安装包，不会把自包含的机器换成框架依赖（或反过来），也不会因为
/// 另一个变体缺资产而检查失败。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeploymentMode {
    /// 自包含：WindowsAppRuntime 运行时 DLL 随安装包发布（默认发布形态）。
    SelfContained,
    /// 框架依赖：运行时用系统上已安装的 WindowsAppRuntime 包。
    FrameworkDependent,
}

impl DeploymentMode {
    /// 该模式对应的安装包文件名后缀。
    pub fn installer_suffix(self) -> &'static str {
        match self {
            DeploymentMode::SelfContained => SELF_CONTAINED_SUFFIX,
            DeploymentMode::FrameworkDependent => FRAMEWORK_DEPENDENT_SUFFIX,
        }
    }
}

/// 当前运行的实例属于哪种部署模式。
///
/// 由编译期的 cargo feature `audiorouter/framework-dependent` 决定：
/// 带这个 feature 编出来的是框架依赖变体，否则是自包含变体。
pub fn deployment_mode() -> DeploymentMode {
    if cfg!(feature = "framework-dependent") {
        DeploymentMode::FrameworkDependent
    } else {
        DeploymentMode::SelfContained
    }
}

/// GitHub 镜像前缀（按顺序尝试）。
///
/// 空字符串表示官方直连；其余是常见的前缀式 GitHub 代理。国内网络下
/// api.github.com 经常连不上，逐个回退能显著提高更新检查成功率。
const MIRROR_PREFIXES: &[&str] = &[
    "",
    "https://ghfast.top/",
    "https://gh-proxy.com/",
    "https://ghproxy.net/",
];

/// 自定义镜像前缀的环境变量名。
///
/// 设置后（例如 https://my-proxy.example.com/ ）该前缀会被排在候选列表
/// 最前面，用于企业内网代理或自建反代。
const MIRROR_ENV: &str = "AUDIO_ROUTER_GITHUB_MIRROR";

/// 连接超时：镜像不可达时快速失败并切换到下一个候选。
const CONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);
/// 更新检查（API 请求）的整体超时。
const API_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(20);

/// 全局代理状态缓存。
///
/// 启动时由 `init_proxy_watcher()` 初始化，后台线程监听注册表变化
/// 并自动更新此值。`build_agent()` 从这里读取，避免每次网络请求
/// 都读取注册表，同时支持运行时代理变更热加载。
static PROXY_CACHE: OnceLock<RwLock<Option<String>>> = OnceLock::new();

/// 初始化代理监听：读取当前代理并启动后台监听线程。
///
/// 应在应用启动时调用一次。重复调用安全（第二次起返回缓存的锁）。
pub fn init_proxy_watcher() {
    PROXY_CACHE.get_or_init(|| {
        let proxy = read_system_proxy();
        log::info!("Initial system proxy: {proxy:?}");

        // 启动后台线程监听注册表变化
        std::thread::spawn(watch_proxy_registry);

        RwLock::new(proxy)
    });
}

/// 后台线程：使用 `RegNotifyChangeKeyValue` 监听代理注册表项变化。
///
/// 当用户在系统设置中开启/关闭代理或修改代理地址时，自动重新读取
/// 并更新 `PROXY_CACHE`，实现热加载。使用阻塞式通知，CPU 占用极低。
fn watch_proxy_registry() {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegNotifyChangeKeyValue, RegOpenKeyExW, HKEY, HKEY_CURRENT_USER, KEY_NOTIFY,
        REG_NOTIFY_CHANGE_LAST_SET,
    };
    use windows_core::HSTRING;

    let subkey = HSTRING::from("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");

    let mut hkey = HKEY::default();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey, None, KEY_NOTIFY, &mut hkey) };
    if !status.is_ok() {
        log::warn!("Failed to open registry key for proxy notification: {status:?}");
        return;
    }

    log::info!("Proxy registry watcher started");

    loop {
        // 阻塞等待注册表值变化（fasynchronous = false，同步阻塞）
        let status = unsafe {
            RegNotifyChangeKeyValue(hkey, false, REG_NOTIFY_CHANGE_LAST_SET, None, false)
        };

        if !status.is_ok() {
            log::warn!("RegNotifyChangeKeyValue failed: {status:?}, stopping watcher");
            break;
        }

        // 注册表发生变化，重新读取代理
        let new_proxy = read_system_proxy();

        // 更新全局缓存并记录变化
        if let Some(cache) = PROXY_CACHE.get() {
            let mut current = cache.write().unwrap();
            if *current != new_proxy {
                log::info!("System proxy changed: {:?}", new_proxy);
                *current = new_proxy;
            }
        }
    }

    let _ = unsafe { RegCloseKey(hkey) };
}

/// 构造用于 API 请求的 agent（带连接超时与整体超时）。
///
/// `http_status_as_error(false)`：4xx/5xx 也作为普通响应返回，这样调用方
/// 能读到配额头与响应体，把失败原因完整写进日志（只记一个状态码
/// 对排查没帮助：403 可能是配额用尽，也可能是代理拦截）。
fn build_agent() -> ureq::Agent {
    let config_builder = ureq::Agent::config_builder()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(API_TIMEOUT))
        .http_status_as_error(false);

    let config_builder = apply_system_proxy(config_builder);
    config_builder.build().into()
}

/// 构造用于下载安装包的 agent。
///
/// 下载可能持续数分钟，因此只设连接超时，不设整体超时。
fn build_download_agent() -> ureq::Agent {
    let config_builder = ureq::Agent::config_builder()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        // 同 build_agent：让失败响应可读，便于日志记录原因。
        .http_status_as_error(false);

    let config_builder = apply_system_proxy(config_builder);
    config_builder.build().into()
}

/// 当前生效的系统代理（没有则为 `None`）。
///
/// 优先读全局缓存（由 `init_proxy_watcher()` 维护、支持热更新）；
/// 未初始化时（如单测）直接读注册表。
fn current_system_proxy() -> Option<String> {
    PROXY_CACHE
        .get()
        .and_then(|cache| cache.read().unwrap().clone())
        .or_else(read_system_proxy)
}

/// 构造一个**完全绕过代理**的 agent。
///
/// 只用于「系统代理下更新检查全部失败」的兜底重试；它只影响这一次请求，
/// 不会改动系统代理设置。
fn build_direct_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .timeout_global(Some(API_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into()
}

/// 构造一个**完全绕过代理**的下载 agent（不设整体超时，理由同 `build_download_agent`）。
fn build_direct_download_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_connect(Some(CONNECT_TIMEOUT))
        .http_status_as_error(false)
        .build()
        .into()
}

/// 把系统代理设置写入 ureq 配置。
fn apply_system_proxy(
    mut config_builder: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>,
) -> ureq::config::ConfigBuilder<ureq::typestate::AgentScope> {
    // ureq 3.x:native-tls feature 自动接管 TLS connector,不再需要手动构造。

    // 从全局缓存读取代理设置。
    // 缓存由 init_proxy_watcher() 初始化，后台线程自动监听变化并更新。
    // 如果未初始化（如单元测试），则直接读取注册表作为回退。
    let proxy_url = current_system_proxy();

    if let Some(proxy_url) = proxy_url {
        match ureq::Proxy::new(&proxy_url) {
            Ok(proxy) => {
                log::info!("Using system proxy: {proxy_url}");
                config_builder = config_builder.proxy(Some(proxy));
            }
            Err(e) => {
                log::warn!("Invalid proxy URL '{proxy_url}': {e}");
            }
        }
    }

    config_builder
}

/// 读取 Windows 系统代理设置（通过注册表）。
///
/// Windows 系统代理配置存储在：
/// `HKCU\Software\Microsoft\Windows\CurrentVersion\Internet Settings`
/// - `ProxyEnable` (DWORD): 1 = 启用代理
/// - `ProxyServer` (String): 代理地址，格式可能是：
///   - `127.0.0.1:7890`（全局代理）
///   - `http=127.0.0.1:7890;https=127.0.0.1:7890`（按协议分别设置）
///
/// 返回 `http://host:port` 格式的代理 URL，如果没有配置代理则返回 None。
fn read_system_proxy() -> Option<String> {
    use windows::Win32::System::Registry::{
        RegCloseKey, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_CURRENT_USER, KEY_READ,
    };
    use windows_core::HSTRING;

    let subkey = HSTRING::from("Software\\Microsoft\\Windows\\CurrentVersion\\Internet Settings");
    let proxy_enable_name = HSTRING::from("ProxyEnable");
    let proxy_server_name = HSTRING::from("ProxyServer");

    let mut hkey = HKEY::default();
    let status = unsafe { RegOpenKeyExW(HKEY_CURRENT_USER, &subkey, None, KEY_READ, &mut hkey) };
    if !status.is_ok() {
        return None;
    }

    // 读取 ProxyEnable 判断是否启用代理
    let mut proxy_enable: u32 = 0;
    let mut len: u32 = std::mem::size_of::<u32>() as u32;
    unsafe {
        let _ = RegQueryValueExW(
            hkey,
            &proxy_enable_name,
            None,
            None,
            Some(&mut proxy_enable as *mut u32 as *mut u8),
            Some(&mut len as *mut u32),
        );
    }

    if proxy_enable == 0 {
        let _ = unsafe { RegCloseKey(hkey) };
        return None;
    }

    // 读取 ProxyServer 获取代理地址
    let mut buf = [0u16; 512];
    let mut len = (buf.len() * 2) as u32;
    let status = unsafe {
        RegQueryValueExW(
            hkey,
            &proxy_server_name,
            None,
            None,
            Some(buf.as_mut_ptr() as *mut u8),
            Some(&mut len as *mut u32),
        )
    };
    let _ = unsafe { RegCloseKey(hkey) };

    if !status.is_ok() {
        return None;
    }

    let proxy_str = String::from_utf16_lossy(&buf[..(len / 2) as usize]);
    let proxy_str = proxy_str.trim_end_matches('\0');

    if proxy_str.is_empty() {
        return None;
    }

    // 解析代理地址：
    // - "127.0.0.1:7890" → 直接使用
    // - "http=127.0.0.1:7890;https=127.0.0.1:7890" → 优先提取 https，回退 http
    let proxy_addr = if proxy_str.contains('=') {
        proxy_str.split(';').find_map(|s| {
            let s = s.trim();
            s.strip_prefix("https=").or_else(|| s.strip_prefix("http="))
        })
    } else {
        Some(proxy_str)
    };

    let addr = proxy_addr?;

    // ureq 需要完整的 URL 格式（包含 http:// 协议前缀）
    if addr.starts_with("http://") || addr.starts_with("https://") {
        Some(addr.to_string())
    } else {
        Some(format!("http://{addr}"))
    }
}

/// GitHub release API 返回的简化结构
#[derive(Debug, serde::Deserialize)]
struct GithubRelease {
    tag_name: String,
    body: Option<String>,
    assets: Vec<GithubAsset>,
    draft: bool,
    prerelease: bool,
}

#[derive(Debug, serde::Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    size: u64,
}

/// 检查更新的结果
#[derive(Debug, Clone)]
pub enum UpdateCheckResult {
    /// 已是最新版本
    UpToDate,
    /// 发现新版本
    NewVersion {
        version: String,
        download_url: String,
        release_notes: String,
        file_size: u64,
    },
    /// 检查失败
    Failed(String),
}

/// 获取当前应用版本（从 Cargo 编译期环境变量）
pub fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// 生成候选 URL 列表：自定义前缀优先，然后是内置镜像列表。
///
/// 前缀为空表示直连原始地址；其余把原始地址整体拼在代理前缀之后。
fn candidate_urls(path: &str) -> Vec<String> {
    let mut prefixes: Vec<String> = Vec::new();

    if let Ok(custom) = std::env::var(MIRROR_ENV) {
        let custom = custom.trim();
        if !custom.is_empty() {
            let mut prefix = custom.to_string();
            if !prefix.ends_with('/') {
                prefix.push('/');
            }
            prefixes.push(prefix);
        }
    }

    prefixes.extend(MIRROR_PREFIXES.iter().map(|p| p.to_string()));
    prefixes.into_iter().map(|p| format!("{p}{path}")).collect()
}

/// 向 GitHub API 请求最新 release 信息并比较版本。
///
/// 阻塞调用，应在后台线程中执行。
///
/// 会依次尝试官方地址与各镜像代理：任意一个成功即采用其结果，
/// 全部失败时返回最后一次错误。
pub fn check_for_updates() -> UpdateCheckResult {
    let api_path =
        format!("https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest");

    let agent = build_agent();
    let mut last_error = "no update source available".to_string();

    log::info!(
        "Update check: current build is {:?}, checking latest release",
        deployment_mode()
    );

    if let Some(result) = try_check_with(&agent, &api_path, &mut last_error) {
        return result;
    }

    // 系统代理下全部失败：绕过代理再试一轮。
    //
    // 代理出口可能被 GitHub 限流（匿名 API 按出口 IP 计 60 次/小时），
    // 也可能被拦截；直连往往还能用。这只影响本次请求，不改系统代理设置。
    if current_system_proxy().is_some() {
        log::warn!("更新检查在系统代理下全部失败，改为直连重试一轮");
        let direct_agent = build_direct_agent();
        if let Some(result) = try_check_with(&direct_agent, &api_path, &mut last_error) {
            return result;
        }
    }

    UpdateCheckResult::Failed(last_error)
}

/// 用给定 agent 依次尝试官方地址与各镜像；任意一个成功就返回结果。
///
/// 全部失败时返回 `None`，并把最后一次错误写进 `last_error`。
fn try_check_with(
    agent: &ureq::Agent,
    api_path: &str,
    last_error: &mut String,
) -> Option<UpdateCheckResult> {
    for url in candidate_urls(api_path) {
        match fetch_release(agent, &url) {
            Ok(release) => return Some(compare_release(release)),
            Err(e) => {
                log::warn!("Update check via {url} failed: {e}");
                *last_error = e;
            }
        }
    }
    None
}

/// 请求单个地址并解析 release JSON。
fn fetch_release(agent: &ureq::Agent, url: &str) -> Result<GithubRelease, String> {
    let mut resp = agent
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", "application/vnd.github.v3+json")
        .call()
        .map_err(|e| format!("network error: {e}"))?;

    if !resp.status().is_success() {
        return Err(http_failure(resp));
    }

    resp.body_mut()
        .read_json()
        .map_err(|e| format!("parse response: {e}"))
}

/// 把一次失败响应整理成可诊断的错误文本。
///
/// 只记状态码对排查没帮助，所以尽量带出：
/// - GitHub 的配额头（`x-ratelimit-remaining` / `x-ratelimit-reset` / `retry-after`）；
/// - 响应体里 GitHub 给的原因（例如 `API rate limit exceeded for <IP>`）。
fn http_failure(mut resp: ureq::http::Response<ureq::Body>) -> String {
    let status = resp.status().as_u16();
    // 先拷出需要的头，再读 body（读 body 要可变借用整个响应）。
    let header = |name: &str| {
        resp.headers()
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string)
    };
    let remaining = header("x-ratelimit-remaining");
    let reset = header("x-ratelimit-reset");
    let retry_after = header("retry-after");

    // 响应体最多读 4KB，足够拿到 GitHub 的 message 字段。
    let body = resp
        .body_mut()
        .with_config()
        .limit(4096)
        .read_to_string()
        .unwrap_or_default();

    format_http_failure(
        status,
        remaining.as_deref(),
        reset.as_deref(),
        retry_after.as_deref(),
        &body,
    )
}

/// 纯函数版本：便于单测，不依赖真实网络。
fn format_http_failure(
    status: u16,
    remaining: Option<&str>,
    reset: Option<&str>,
    retry_after: Option<&str>,
    body: &str,
) -> String {
    let mut msg = format!("HTTP {status}");

    if remaining == Some("0") {
        msg.push_str("（GitHub API 配额已用尽：匿名请求每小时 60 次，按出口 IP 计）");
    }
    if let Some(retry_after) = retry_after {
        msg.push_str(&format!("，建议 {retry_after} 秒后重试"));
    }
    if let Some(reset) = reset {
        msg.push_str(&format!("，配额重置时间戳 {reset}"));
    }

    let body = body.trim();
    if !body.is_empty() {
        // 截断时按字符边界，避免切坏 UTF-8。
        let excerpt: String = body.chars().take(300).collect();
        let ellipsis = if excerpt.len() < body.len() {
            "…"
        } else {
            ""
        };
        msg.push_str(&format!("；响应：{excerpt}{ellipsis}"));
    }

    msg
}

/// 比较版本号并匹配安装包 asset。
fn compare_release(release: GithubRelease) -> UpdateCheckResult {
    if release.draft || release.prerelease {
        return UpdateCheckResult::UpToDate;
    }

    // 从 tag 中提取版本号（去掉前缀 v/V）
    let tag = release
        .tag_name
        .trim_start_matches('v')
        .trim_start_matches('V');
    let latest = match Version::parse(tag) {
        Ok(v) => v,
        Err(e) => return UpdateCheckResult::Failed(format!("invalid version tag '{tag}': {e}")),
    };

    let current = match Version::parse(current_version()) {
        Ok(v) => v,
        Err(_) => {
            return UpdateCheckResult::Failed(format!(
                "current version '{}' is not valid semver",
                current_version()
            ))
        }
    };

    if latest <= current {
        return UpdateCheckResult::UpToDate;
    }

    // 只认当前部署模式那一条线的安装包：自包含实例绝不下载框架依赖包，
    // 反之亦然。这样两条更新路径完全独立。
    let mode = deployment_mode();
    let installer = find_installer_asset(&release.assets, &mode_tag_version(&release), mode);

    let installer = match installer {
        Some(a) => a,
        None => {
            return UpdateCheckResult::Failed(format!(
                "no installer asset for {:?} build in latest release (expected '{}*{}')",
                mode,
                INSTALLER_PATTERN,
                mode.installer_suffix()
            ))
        }
    };

    UpdateCheckResult::NewVersion {
        version: release.tag_name.clone(),
        download_url: installer.browser_download_url.clone(),
        release_notes: release.body.unwrap_or_default(),
        file_size: installer.size,
    }
}

/// 在 release 的资产列表里挑出属于指定部署模式的安装包。
///
/// 先按「前缀 + 版本号 + 模式后缀」精确匹配；匹配不到再退化成
/// 「前缀 + 模式后缀」，容忍资产名里的版本写法与 tag 不一致。
fn find_installer_asset<'a>(
    assets: &'a [GithubAsset],
    version: &str,
    mode: DeploymentMode,
) -> Option<&'a GithubAsset> {
    let suffix = mode.installer_suffix();

    let exact = format!("{INSTALLER_PATTERN}{version}{suffix}");
    if let Some(a) = assets.iter().find(|a| a.name == exact) {
        return Some(a);
    }

    assets
        .iter()
        .find(|a| a.name.starts_with(INSTALLER_PATTERN) && a.name.ends_with(suffix))
}

/// 从 release tag 取出用于匹配资产名的版本号（去掉 v/V 前缀）。
fn mode_tag_version(release: &GithubRelease) -> String {
    let tag = release
        .tag_name
        .trim_start_matches('v')
        .trim_start_matches('V');
    match Version::parse(tag) {
        Ok(v) => v.to_string(),
        Err(_) => tag.to_string(),
    }
}

/// 下载安装包到临时目录，返回本地文件路径。
///
/// 阻塞调用，应在后台线程中执行。
///
/// 与更新检查一样依次尝试各镜像代理；若系统代理下全部失败，
/// 再绕过代理重试一轮（与 `check_for_updates` 的兜底一致，不改系统代理设置）。
pub fn download_installer(
    download_url: &str,
    progress: impl Fn(u64, u64),
) -> anyhow::Result<PathBuf> {
    let agent = build_download_agent();
    let mut last_error = anyhow::anyhow!("download failed");

    if let Some(path) = try_download_with(&agent, download_url, &progress, &mut last_error) {
        return Ok(path);
    }

    // 系统代理下全部失败：绕过代理再试一轮。
    // 代理出口被限流 / 拦截时直连往往还能用；这只影响本次下载。
    if current_system_proxy().is_some() {
        log::warn!("下载在系统代理下全部失败，改为直连重试一轮");
        let direct_agent = build_direct_download_agent();
        if let Some(path) =
            try_download_with(&direct_agent, download_url, &progress, &mut last_error)
        {
            return Ok(path);
        }
    }

    Err(last_error)
}

/// 用给定 agent 依次尝试官方地址与各镜像；任意一个成功就返回本地路径。
///
/// 全部失败时返回 `None`，并把最后一次错误写进 `last_error`。
fn try_download_with(
    agent: &ureq::Agent,
    download_url: &str,
    progress: &impl Fn(u64, u64),
    last_error: &mut anyhow::Error,
) -> Option<PathBuf> {
    for url in candidate_urls(download_url) {
        match download_from(agent, &url, progress) {
            Ok(path) => return Some(path),
            Err(e) => {
                log::warn!("Download via {url} failed: {e}");
                *last_error = e;
            }
        }
    }
    None
}

/// 从单个地址下载安装包到临时目录。
fn download_from(
    agent: &ureq::Agent,
    download_url: &str,
    progress: &impl Fn(u64, u64),
) -> anyhow::Result<PathBuf> {
    let resp = agent
        .get(download_url)
        .header("User-Agent", USER_AGENT)
        .call()
        .map_err(|e| anyhow::anyhow!("download failed: {e}"))?;

    // agent 配置了 http_status_as_error(false)：非 2xx 也是 Ok，必须自己拦。
    // 否则会把 403/404 的错误页当成安装包写进临时文件。
    if !resp.status().is_success() {
        anyhow::bail!("{}", http_failure(resp));
    }

    // headers() 在 into_body() 之前调用,避免 move 后丢失元数据
    let total_size: u64 = resp
        .headers()
        .get("Content-Length")
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);

    let mut reader = resp.into_body().into_reader();
    let tmp_dir = updates_tmp_dir();
    std::fs::create_dir_all(&tmp_dir)?;

    // 文件名取 URL 最后一段（去掉查询串），镜像前缀不影响结果。
    let file_name = download_url
        .split('?')
        .next()
        .unwrap_or(download_url)
        .rsplit('/')
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("AudioRouter-Setup.exe");
    let dest_path = tmp_dir.join(file_name);

    let mut file = std::fs::File::create(&dest_path)?;
    let mut downloaded: u64 = 0;
    let mut buf = [0u8; 8192];

    use std::io::Read;
    use std::io::Write;

    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        file.write_all(&buf[..n])?;
        downloaded += n as u64;
        progress(downloaded, total_size);
    }

    file.flush()?;
    Ok(dest_path)
}

/// 启动安装包并退出当前进程。
///
/// 安装包会自动覆盖旧版本，无需手动卸载。
/// 启动后当前进程立即退出，因此这个函数不会返回。
pub fn launch_installer_and_quit(installer_path: &std::path::Path) -> ! {
    // 使用 /VERYSILENT /SUPPRESSMSGBOXES /NORESTART 让 Inno Setup 静默安装
    // 安装完成后自动启动应用（由 Inno Setup 的 postinstall Run 条目处理，
    // 注意 [Run] 段不能有 skipifsilent，否则静默安装不会执行 postinstall）。
    let path_str = installer_path.to_string_lossy().to_string();

    match std::process::Command::new(&path_str)
        .arg("/VERYSILENT")
        .arg("/SUPPRESSMSGBOXES")
        .arg("/NORESTART")
        .spawn()
    {
        Ok(child) => {
            log::info!("Installer launched: {path_str} (pid={})", child.id());
            // 等待短暂时间确保安装程序已启动并开始初始化，
            // 同时让当前进程的文件句柄有时间释放（安装程序需要覆盖 exe）。
            std::thread::sleep(std::time::Duration::from_millis(500));
        }
        Err(e) => {
            log::error!("Failed to launch installer: {e}");
            // 即使启动失败也退出，避免进程挂起
        }
    }

    std::process::exit(0);
}

/// 格式化文件大小（字节 → 人类可读）
pub fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    if bytes >= MB {
        format!("{:.2} MB", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1} KB", bytes as f64 / KB as f64)
    } else {
        format!("{bytes} B")
    }
}

/// 更新安装包的临时下载目录。
///
/// 位于系统临时目录下：`%TEMP%\AudioRouter-Updates\`
fn updates_tmp_dir() -> std::path::PathBuf {
    // 带应用标识，避免和同名软件的临时目录互相清理。
    std::env::temp_dir().join(format!("{}-Updates", app_core::paths::APP_ID))
}

/// 清理临时下载目录中残留的旧安装包。
///
/// 在应用启动时调用，删除 `%TEMP%\AudioRouter-Updates\` 下所有
/// `AudioRouter-Setup-*.exe` 文件。上次更新安装完成后安装包仍残留
/// 在临时目录，新版本启动时负责清理，避免文件累积占用磁盘。
///
/// 清理在后台 detached 线程中执行（重试最多多等几秒，不能阻塞主线程的
/// 托盘 / UI 启动）；清理失败只记录日志不中断任何东西，下次启动还会再试。
///
/// 为什么要重试：更新时安装程序（Inno Setup，/VERYSILENT）以
/// `nowait postinstall` 拉起新应用，Setup.exe 在新应用启动后仍短暂存活
/// ——它就是下载的安装包本体，文件被锁住。第一次启动清理必然失败，要等
/// Setup.exe 退出后的下次启动才删得掉；这里在同一启动内先重试几次，尽量
/// 当场删掉。
pub fn cleanup_old_installers() {
    std::thread::spawn(|| {
        const MAX_ATTEMPTS: u32 = 5;
        const RETRY_DELAY_MS: u64 = 1500;

        let dir = updates_tmp_dir();
        if !dir.exists() {
            return;
        }

        let mut cleaned = 0;
        let mut failed = 0;
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                let path = entry.path();
                if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                    if name.starts_with(INSTALLER_PATTERN) && name.ends_with(".exe") {
                        // 文件可能被仍在运行的安装程序锁住，最多重试 5 次。
                        for attempt in 1..=MAX_ATTEMPTS {
                            match std::fs::remove_file(&path) {
                                Ok(()) => {
                                    log::info!("Removed old installer: {}", path.display());
                                    cleaned += 1;
                                    break;
                                }
                                Err(e) if attempt < MAX_ATTEMPTS => {
                                    log::debug!(
                                        "Attempt {}/{}: failed to remove {}: {e}, retrying...",
                                        attempt,
                                        MAX_ATTEMPTS,
                                        path.display()
                                    );
                                    std::thread::sleep(std::time::Duration::from_millis(
                                        RETRY_DELAY_MS,
                                    ));
                                }
                                Err(e) => {
                                    log::warn!("Failed to remove {}: {e}", path.display());
                                    failed += 1;
                                }
                            }
                        }
                    }
                }
            }
        }

        if cleaned > 0 || failed > 0 {
            log::info!(
                "Installer cleanup: {cleaned} removed, {failed} failed in {}",
                dir.display()
            );
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 两个部署模式的安装包必须各选各的，互不串台。
    #[test]
    fn picks_installer_per_deployment_mode() {
        let assets = vec![
            GithubAsset {
                name: "AudioRouter-Setup-0.4.0-x64.exe".to_string(),
                browser_download_url: "https://example.com/sc.exe".to_string(),
                size: 10,
            },
            GithubAsset {
                name: "AudioRouter-Setup-0.4.0-x64-fd.exe".to_string(),
                browser_download_url: "https://example.com/fd.exe".to_string(),
                size: 20,
            },
        ];

        let sc = find_installer_asset(&assets, "0.4.0", DeploymentMode::SelfContained).unwrap();
        assert_eq!(sc.browser_download_url, "https://example.com/sc.exe");

        let fd =
            find_installer_asset(&assets, "0.4.0", DeploymentMode::FrameworkDependent).unwrap();
        assert_eq!(fd.browser_download_url, "https://example.com/fd.exe");
    }

    /// 精确匹配优先：版本号不同的同名后缀资产不能被误选。
    #[test]
    fn prefers_exact_version_match() {
        let assets = vec![
            GithubAsset {
                name: "AudioRouter-Setup-0.3.9-x64-fd.exe".to_string(),
                browser_download_url: "https://example.com/old.exe".to_string(),
                size: 10,
            },
            GithubAsset {
                name: "AudioRouter-Setup-0.4.0-x64-fd.exe".to_string(),
                browser_download_url: "https://example.com/new.exe".to_string(),
                size: 20,
            },
        ];

        let fd =
            find_installer_asset(&assets, "0.4.0", DeploymentMode::FrameworkDependent).unwrap();
        assert_eq!(fd.browser_download_url, "https://example.com/new.exe");
    }

    /// 只发了另一种模式的资产时，应视为「本模式没有更新包」而不是
    /// 静默去下载别人的包。
    #[test]
    fn other_mode_asset_is_not_used() {
        let assets = vec![GithubAsset {
            name: "AudioRouter-Setup-0.4.0-x64.exe".to_string(),
            browser_download_url: "https://example.com/sc.exe".to_string(),
            size: 10,
        }];

        assert!(
            find_installer_asset(&assets, "0.4.0", DeploymentMode::FrameworkDependent).is_none()
        );
    }

    /// 真实下载链路验证：需要联网，默认跳过。
    ///
    /// 跑法：`cargo test -p audiorouter --bin AudioRouter -- --ignored`
    ///
    /// 覆盖「拉取最新 release → 找到安装包 asset → 下载落盘」这条链路，
    /// 用来确认 GitHub API、镜像回退和临时目录写入都还正常。
    #[test]
    #[ignore = "requires network access"]
    fn downloads_latest_installer() {
        let api_path =
            format!("https://api.github.com/repos/{GITHUB_OWNER}/{GITHUB_REPO}/releases/latest");

        // 与产品代码一致：先走系统代理，全部失败再直连。
        let mut latest = None;
        for agent in [build_agent(), build_direct_agent()] {
            for url in candidate_urls(&api_path) {
                match fetch_release(&agent, &url) {
                    Ok(release) => {
                        latest = Some(release);
                        break;
                    }
                    Err(e) => eprintln!("release fetch via {url} failed: {e}"),
                }
            }
            if latest.is_some() {
                break;
            }
        }
        let release = latest.expect("failed to fetch the latest release");

        let mode = deployment_mode();
        let installer = find_installer_asset(&release.assets, &mode_tag_version(&release), mode)
            .expect("latest release carries no installer asset for this build");
        assert!(installer.size > 0, "installer asset reports zero size");

        let path = download_installer(&installer.browser_download_url, |_, _| {})
            .expect("failed to download the installer");
        let downloaded = std::fs::metadata(&path).expect("downloaded file is missing");
        assert_eq!(
            downloaded.len(),
            installer.size,
            "downloaded size does not match the asset size"
        );

        // 清理，避免临时目录里堆积安装包。
        let _ = std::fs::remove_file(&path);
    }

    /// 403 时日志要能看出「配额用尽」，而不是只有一个状态码。
    #[test]
    fn http_failure_explains_rate_limit() {
        let msg = format_http_failure(
            403,
            Some("0"),
            Some("1797150637"),
            None,
            "{\"message\":\"API rate limit exceeded for 54.238.5.255.\"}",
        );

        assert!(msg.starts_with("HTTP 403"), "msg: {msg}");
        assert!(msg.contains("配额已用尽"), "msg: {msg}");
        assert!(msg.contains("1797150637"), "msg: {msg}");
        assert!(msg.contains("54.238.5.255"), "msg: {msg}");
    }

    /// 没有诊断信息时只保留状态码，不要输出多余的空内容。
    #[test]
    fn http_failure_without_details_is_just_the_status() {
        assert_eq!(format_http_failure(404, None, None, None, "  "), "HTTP 404");
    }

    /// Retry-After 有值时要提示多久后重试。
    #[test]
    fn http_failure_includes_retry_after() {
        let msg = format_http_failure(429, None, None, Some("60"), "");
        assert!(msg.contains("建议 60 秒后重试"), "msg: {msg}");
    }

    /// 超长响应体要截断，且不能切坏多字节字符。
    #[test]
    fn http_failure_truncates_long_body_on_char_boundary() {
        let body = "中".repeat(400);
        let msg = format_http_failure(500, None, None, None, &body);

        assert!(msg.ends_with('…'), "msg 末尾: {}", &msg[msg.len() - 10..]);
        // 300 个「中」+ 前缀 + 省略号，远远短于原文。
        assert!(msg.chars().count() < 400, "没有截断");
    }

    /// 配额没耗尽时（remaining > 0）不要误报「配额用尽」。
    #[test]
    fn http_failure_does_not_claim_rate_limit_when_remaining() {
        let msg = format_http_failure(500, Some("42"), None, None, "server error");
        assert!(!msg.contains("配额已用尽"), "msg: {msg}");
        assert!(msg.contains("server error"), "msg: {msg}");
    }

    /// 真实网络下跑一次更新检查：验证「系统代理失败后直连兜底」确实生效。
    ///
    /// 依赖本机网络环境，故默认 ignore。跑法：
    /// `cargo test -p audiorouter --bin AudioRouter -- --ignored update_check_against_real_release`
    #[test]
    #[ignore = "requires network access"]
    fn update_check_against_real_release() {
        match check_for_updates() {
            UpdateCheckResult::Failed(e) => panic!("更新检查失败（含直连兜底）：{e}"),
            other => println!("更新检查成功：{other:?}"),
        }
    }
}
