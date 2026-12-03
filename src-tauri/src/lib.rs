use portable_pty::{native_pty_system, CommandBuilder, PtySize};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::env;
use std::io::{Read, Write};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream, UdpSocket};
#[cfg(windows)]
use std::os::windows::process::CommandExt;
use std::str::FromStr;
use std::sync::{LazyLock, Mutex};
use std::time::Duration;
use sysinfo::System;
use tauri::menu::{CheckMenuItem, IsMenuItem, Menu, MenuItem, Submenu};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Emitter, Manager, Wry};
use tauri_plugin_opener::OpenerExt;
#[cfg(windows)]
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
#[cfg(windows)]
use windows_sys::Win32::System::Console::{GenerateConsoleCtrlEvent, CTRL_C_EVENT};
#[cfg(windows)]
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

mod metrics;
use metrics::get_system_metrics;
// 开机自启：Windows 的 HKCU\...\Run 注册表项读写（非 Windows 一律视为不支持）
mod autostart;

// 假死诊断探针：低开销埋点 + 看门狗，假死时把「最后进入未离开」的标记落盘（见 diag.rs）
mod diag;

mod params;
use params::{find_spec, get_param_registry};

mod perf;
use perf::{get_perf_stats, record_log_line, reset_perf};

// 运行时（llama.cpp 构建）登记表：官方构建与各类 fork 统一建模。
// 命令在 run() 的 generate_handler! 里按 runtimes:: 前缀注册。
pub mod runtimes;

// 运行时来源目录与下载安装（B 阶段）：内置官方 + 社区分支，只读 GitHub Releases。
// 命令同样在 run() 的 generate_handler! 里按 sources:: 前缀注册。
pub mod sources;

// 各 DPI 档位下 shell 实际请求的图标尺寸（原始 RGBA），由 scripts/gen_app_icons.py 生成
mod icon_assets;

// 任务栏常驻性能小窗（TrafficMonitor 风格；仅 Windows 提供，其余平台设置卡片不渲染）。
// 内容是 Rust 侧自绘（taskbar_render），不再为它起 webview 实例。
// taskbar_render 直接 use windows_sys（Windows 专用依赖），故整模块仅 Windows 编译；
// 非 Windows 平台不编译它，taskbar_widget 内对它的引用也都在 cfg(windows) 块内。
#[cfg(windows)]
mod taskbar_render;
mod taskbar_widget;
use taskbar_widget::{get_taskbar_widget_support, set_taskbar_metrics, set_taskbar_metrics_labels};

// 阻止系统休眠：三平台统一经 keepawake 原生 API，guard 的创建/销毁独占一条常驻线程
// （Windows 的 ES_CONTINUOUS 线程绑定 + Linux Drop 可能 panic，见模块内注释）。
mod keep_awake;

#[derive(Debug, Clone, Deserialize, Serialize, PartialEq)]
pub struct ServerConfig {
    pub llama_server_path: String,
    pub model: String,
    #[serde(default)]
    pub model_dir: String,
    pub host: String,
    pub port: u16,
    pub ctx_size: i64,
    pub n_predict: i64,
    pub n_gpu_layers: i64,
    pub threads: i64,
    pub batch_size: i64,
    pub temp: f64,
    pub flash_attn: String,
    pub mmap: bool,
    pub mlock: bool,
    pub enabled_advanced_params: Vec<String>,
    // 临时禁用的高级参数键：卡片仍显示、值保留，但本次启动不写入命令行。
    // 与 enabled_advanced_params 同构；缺省时按空列表解析（向后兼容旧配置）。
    #[serde(default)]
    pub disabled_advanced_params: Vec<String>,
    // 一键传参写入的自定义参数：原样追加到启动命令行末尾，
    // 确保用户粘贴的（未知）llama-server 参数与真正启动时完全一致。
    #[serde(default)]
    pub extra_args: Vec<String>,
    // 临时禁用的自定义参数（双列表方案）：文本保留但不写入启动命令行。
    #[serde(default)]
    pub disabled_extra_args: Vec<String>,
    // ── 结构化高级参数（数据驱动，声明见 params::PARAM_REGISTRY）──────────
    // 已启用（卡片显示）的结构化参数键，保持用户添加顺序 → 命令行顺序稳定、可单测。
    #[serde(default)]
    pub enabled_structured_params: Vec<String>,
    // 临时禁用：卡片仍显示、值保留，但本次启动不写入命令行（与高级参数同构）。
    #[serde(default)]
    pub disabled_structured_params: Vec<String>,
    // 值统一以字符串存储：注册表已声明类型/默认值/候选项，序列化时按声明还原，
    // 避免为每个官方参数在 ServerConfig 上硬编码一个字段（约 160 个）。
    // 必须放在结构体最后一个字段：TOML 要求「表」序列化于所有标量/数组之后。
    #[serde(default)]
    pub structured_params: HashMap<String, String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            llama_server_path: String::new(),
            model: String::new(),
            model_dir: String::new(),
            host: "127.0.0.1".into(),
            port: 8080,
            ctx_size: 4096,
            n_predict: -1,
            n_gpu_layers: 0,
            threads: 0,
            batch_size: 512,
            temp: 0.7,
            flash_attn: "auto".into(),
            mmap: true,
            mlock: false,
            enabled_advanced_params: vec!["ctx_size".into()],
            disabled_advanced_params: Vec::new(),
            extra_args: Vec::new(),
            disabled_extra_args: Vec::new(),
            enabled_structured_params: Vec::new(),
            disabled_structured_params: Vec::new(),
            structured_params: HashMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerStatus {
    pub running: bool,
    // 是否由本应用拉起：仅受管的服务允许本应用停止（外部服务不归本应用管）。
    pub managed: bool,
    pub pid: Option<u32>,
    pub port: u16,
    pub host: String,
    pub url: String,
    /// 当前受管进程启动时使用的 `llama-server` 路径；未运行/非受管时为空串。
    pub exe_path: String,
    // ── 运行记账（后端内部状态，serde skip，不进 IPC 契约，src/types.ts 无需变动）──
    // 本应用拉起的服务地址（spawn 时写、服务收场时随 default() 清空）：受管进程在世时
    // 运行判定只看这个地址，与「当前编辑中的配置地址」解耦——运行期间改端口/换配置
    // 不得影响运行中服务的状态，更不得拿配置地址的探测结果误报「已停止」。
    #[serde(skip)]
    started_host: String,
    #[serde(skip)]
    started_port: u16,
    // 「运行中」结论所指的地址（翻转 true 时锁定，running=true 时必非空）：只有该地址
    // 不再应答（或本应用的服务进程已死）才算服务停止；观察目标因改配置而漂移时旧结论
    // 只能作废，绝不写「已停止」——那条日志只属于真正结束的服务。
    #[serde(skip)]
    run_host: String,
    #[serde(skip)]
    run_port: u16,
}

impl Default for ServerStatus {
    fn default() -> Self {
        Self {
            running: false,
            managed: false,
            pid: None,
            port: 8080,
            host: String::new(),
            url: String::new(),
            exe_path: String::new(),
            started_host: String::new(),
            started_port: 0,
            run_host: String::new(),
            run_port: 0,
        }
    }
}

impl ServerStatus {
    fn normalize_host(&self) -> String {
        self.host.trim().to_string()
    }

    fn display_host(&self) -> String {
        let host = self.normalize_host().to_lowercase();
        match host.as_str() {
            "" | "127.0.0.1" | "localhost" => "127.0.0.1".into(),
            "0.0.0.0" => local_ip_address()
                .map(|ip| ip.to_string())
                .unwrap_or_else(|_| "127.0.0.1".into()),
            _ => host,
        }
    }

    fn url(&self) -> String {
        format!("http://{}:{}", self.display_host(), self.port)
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ServerLogLine {
    pub ts: String,
    pub level: String,
    pub text: String,
}

// ── 应用级设置（与服务器启动配置 ServerConfig 解耦）────────────────────
// 包含以下各项：
//  - update_proxy：留空 = 更新直连（不读任何代理环境变量）；填写 = 仅走用户显式指定的代理地址。
//  - auto_check_updates：启动时是否自动检查更新（不打扰：仅弹右上提示+版本旁 NEW 徽标，
//    绝不静默下载/安装；安装仍需用户在弹窗里显式确认）。
//  - recent_servers：本机用过的 llama-server 可执行文件路径（最近使用优先），供前端输入框给候选。
//  - recent_model_dirs：本机用过的模型目录（同款最近使用机制），供模型目录输入框给候选。
//  - minimize_to_tray：窗口关闭行为。None = 用户尚未选择过（点关闭按钮时弹窗询问）；
//    Some(true) = 最小化到系统托盘（服务保持运行）；Some(false) = 直接退出。
//    仅在用户主动选择（弹窗勾选记住 / 设置界面改选）时才落为 Some，询问弹窗关闭不算。
//  - show_log_times：日志是否显示每行时间戳。None = 旧 settings.json 缺字段，按"显示"渲染
//    （前端 ?? true 兜底，保持原观感）；Some(true/false) = 用户在日志工具栏主动切换过。
//  - ui_theme：界面风格。None = 未设置（前端按羊皮纸 parchment 渲染，保持当前默认观感）；
//    Some("default"|"parchment") = 用户在设置界面选择过，前端据此写 html[data-theme]。
//  - start_hidden_to_tray：应用每次启动时主窗口是否隐藏到系统托盘（不显示、仅留托盘
//    图标，与关闭行为 minimize_to_tray 的隐藏分支同款动作）。默认 false = 正常显示；
//    true = run() 的 setup 阶段 hide() 主窗并广播 window://visible=false（适合配合
//    开机自启，不让随系统拉起的实例露面）。真源就在本字段（与开机自启不同——那个的
//    注册表才是真源），改动下次启动生效。
//  - taskbar_metrics_enabled / taskbar_metrics_items / taskbar_metrics_style /
//    taskbar_metrics_layout / taskbar_metrics_detailed：任务栏常驻性能小窗（仅 Windows）。
//    默认关闭；items 是 taskbar_widget::ITEM_KEYS 的子集，缺省 = 全选四项；
//    style = "default"|"transparent"、layout = "single"|"double"（常量真源在
//    taskbar_widget）；detailed = 内存/显存是否额外显示已用/总量（GB），默认关。
// 仅持久化到 APPDATA/OhMyLlama/settings.json，不污染 configs.toml，
// 也不干预用户代理客户端的全局/规则模式。
// 注意：本结构是「整体读-改-写」落盘的，任何写 settings.json 的命令都必须先 load_settings
// 再改动自己的字段（见 save_settings_json）——直接新建 AppSettings 字面量会把其它字段清空。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppSettings {
    #[serde(default)]
    pub update_proxy: String,
    #[serde(default)]
    pub auto_check_updates: bool,
    #[serde(default)]
    pub recent_servers: Vec<String>,
    #[serde(default)]
    pub recent_model_dirs: Vec<String>,
    #[serde(default)]
    pub minimize_to_tray: Option<bool>,
    #[serde(default)]
    pub show_log_times: Option<bool>,
    #[serde(default)]
    pub ui_theme: Option<String>,
    #[serde(default)]
    pub start_hidden_to_tray: bool,
    #[serde(default)]
    pub taskbar_metrics_enabled: bool,
    #[serde(default = "default_taskbar_metrics_items")]
    pub taskbar_metrics_items: Vec<String>,
    #[serde(default = "default_taskbar_metrics_style")]
    pub taskbar_metrics_style: String,
    #[serde(default = "default_taskbar_metrics_layout")]
    pub taskbar_metrics_layout: String,
    #[serde(default)]
    pub taskbar_metrics_detailed: bool,
    #[serde(default)]
    pub keep_awake_manual: bool,
    #[serde(default)]
    pub keep_awake_with_server: bool,
    #[serde(default)]
    pub keep_awake_display: bool,
    // 手动开关的时长：0 = 永久；正数 = 分钟数。自定义上限见 keep_awake::MAX_MINUTES。
    #[serde(default)]
    pub keep_awake_duration_minutes: i64,
    // 定时的绝对到期时间（Unix 秒），None = 永久 / 未开启。重启据此判断剩余时间。
    #[serde(default)]
    pub keep_awake_until: Option<i64>,
    // GitHub API 认证模式：none（匿名）| gh_cli（授权读取本机 gh auth token，仅内存缓存）| token（手动 PAT）。
    #[serde(default = "default_github_auth_mode")]
    pub github_auth_mode: String,
    // 永久授权：开启后进入版本页面时自动读取本机 gh auth；Token 仍只缓存在内存中。
    #[serde(default)]
    pub github_auto_authorize_gh: bool,
    // 手动配置的 GitHub Personal Access Token（仅 mode == "token" 时使用；gh_cli 模式绝不落盘 token）。
    #[serde(default)]
    pub github_token: String,
}

/// 勾选项缺省 = 全选四项（与设置卡片里四项默认勾选一致）。
pub(crate) fn default_taskbar_metrics_items() -> Vec<String> {
    taskbar_widget::ITEM_KEYS
        .iter()
        .map(|key| (*key).to_string())
        .collect()
}

/// 小窗样式缺省 = 默认（近黑圆角底）；与 taskbar_widget::normalize_style 的兜底同源。
fn default_taskbar_metrics_style() -> String {
    taskbar_widget::STYLE_DEFAULT.to_string()
}

/// 小窗排列缺省 = 单行；与 taskbar_widget::normalize_layout 的兜底同源。
fn default_taskbar_metrics_layout() -> String {
    taskbar_widget::LAYOUT_SINGLE.to_string()
}

/// GitHub API 认证模式缺省 = none（匿名访问；需用户显式授权后才读取 gh auth 或使用 Token）。
pub(crate) fn default_github_auth_mode() -> String {
    sources::GITHUB_AUTH_NONE.to_string()
}

// 手写 Default 而非 derive：derive 会把 items 默成空数组，与 serde 的「缺省=全选」
// 不一致——没有 settings.json 的新装（load_settings 返回 AppSettings::default()）
// 会得到空勾选，设置卡片四项全不勾。两处缺省必须同源。
impl Default for AppSettings {
    fn default() -> Self {
        Self {
            update_proxy: String::new(),
            auto_check_updates: false,
            recent_servers: Vec::new(),
            recent_model_dirs: Vec::new(),
            minimize_to_tray: None,
            show_log_times: None,
            ui_theme: None,
            start_hidden_to_tray: false,
            taskbar_metrics_enabled: false,
            taskbar_metrics_items: default_taskbar_metrics_items(),
            taskbar_metrics_style: default_taskbar_metrics_style(),
            taskbar_metrics_layout: default_taskbar_metrics_layout(),
            taskbar_metrics_detailed: false,
            keep_awake_manual: false,
            keep_awake_with_server: false,
            keep_awake_display: false,
            keep_awake_duration_minutes: 0,
            keep_awake_until: None,
            github_auth_mode: default_github_auth_mode(),
            github_auto_authorize_gh: false,
            github_token: String::new(),
        }
    }
}

fn settings_path(app_data: &std::path::Path) -> std::path::PathBuf {
    app_data.join("OhMyLlama").join("settings.json")
}

pub(crate) fn load_settings(app_data: &std::path::Path) -> AppSettings {
    let path = settings_path(app_data);
    if path.exists() {
        if let Ok(text) = std::fs::read_to_string(&path) {
            if let Ok(s) = serde_json::from_str::<AppSettings>(&text) {
                return s;
            }
        }
    }
    AppSettings::default()
}

// 整体落盘 settings.json：调用方一律先 load_settings 取出当前全量、只改自己负责的字段，
// 再交给这里写回——避免任何单一功能的保存动作把其它字段（含 llama-server 注册表）清空。
pub(crate) fn save_settings_json(
    app_data: &std::path::Path,
    settings: &AppSettings,
) -> Result<(), String> {
    let path = settings_path(app_data);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("创建设置目录失败: {err}"))?;
    }
    let text =
        serde_json::to_string_pretty(settings).map_err(|err| format!("序列化设置失败: {err}"))?;
    std::fs::write(&path, text).map_err(|err| format!("写入设置失败: {err}"))?;
    Ok(())
}

// 将「更新代理」映射到进程的环境变量：更新器底层用 reqwest 的 ClientBuilder::new()，
// 默认会读取 HTTPS_PROXY/HTTP_PROXY。因此——
// 留空 → 移除这些变量，更新器直连（避免被未运行的本地代理坑住）；
// 填写 → 写入该地址，更新器才走此代理。整个过程不读取/不干预用户代理的全局或规则模式。
fn apply_update_proxy_env(proxy: &str) {
    let proxy = proxy.trim();
    let vars = ["HTTPS_PROXY", "HTTP_PROXY", "https_proxy", "http_proxy"];
    if proxy.is_empty() {
        for var in vars {
            std::env::remove_var(var);
        }
    } else {
        for var in vars {
            std::env::set_var(var, proxy);
        }
    }
}

#[tauri::command]
async fn read_settings(_app: AppHandle) -> Result<AppSettings, String> {
    let app_data = resolve_app_data()?;
    Ok(load_settings(&app_data))
}

#[tauri::command]
async fn save_settings(
    _app: AppHandle,
    update_proxy: String,
    auto_check_updates: bool,
) -> Result<AppSettings, String> {
    let raw = update_proxy.trim().to_string();
    // 裸地址（如 127.0.0.1:7897 / localhost / 127）默认按 http:// 处理；
    // 仅当显式写了其它协议（含 :// 且非 http/https）时才报错。
    let proxy = if raw.is_empty() || raw.starts_with("http://") || raw.starts_with("https://") {
        raw
    } else if raw.contains("://") {
        return Err("代理地址仅支持 http:// 或 https:// 协议。".into());
    } else {
        format!("http://{raw}")
    };
    let app_data = resolve_app_data()?;
    // 读-改-写：只动本命令负责的两个字段，路径历史（recent_servers）原样保留。
    let mut settings = load_settings(&app_data);
    settings.update_proxy = proxy.clone();
    settings.auto_check_updates = auto_check_updates;
    save_settings_json(&app_data, &settings)?;
    // 立即生效：本次会话内下一次「检查更新」即按新代理策略（无需重启）。
    apply_update_proxy_env(&proxy);
    Ok(settings)
}

// ── 阻止系统休眠 ──────────────────────────────────────────────────────
// 设置面板「跟随服务 / 保持屏幕常亮」两个开关：整体读-改-写，只动自己两个字段。
// 生效、落盘与失败回滚统一由 keep_awake::set_prefs 收口（与托盘 set_manual 同语义），
// 返回落盘后的完整设置供乐观回填校准。命令层只转发，不各自实现半套回滚。
#[tauri::command]
async fn set_keep_awake_prefs(with_server: bool, display: bool) -> Result<AppSettings, String> {
    keep_awake::set_prefs(with_server, display)
}

// 托盘时长项 / 自定义输入共用：设置手动开关与时长。minutes < 0 = 沿用落盘时长
// （是否开启由 enabled 决定，托盘「关闭」项即 enabled=false, minutes=-1），
// 0 = 永久，正数 = 分钟数；生效、计时与落盘由 keep_awake::set_manual 统一收口。
#[tauri::command]
async fn set_keep_awake_manual(enabled: bool, minutes: i64) -> Result<AppSettings, String> {
    keep_awake::set_manual(enabled, minutes)
}

// ── 开机自启（登录时运行）─────────────────────────────────────────────
// 系统侧真源是注册表 HKCU\...\Run 下 autostart::VALUE_NAME 那个值，**不**在 settings.json
// 里再存一份镜像：两份状态会各自漂移（用户手工删掉条目后镜像仍是 true，界面就会骗人）。
// 故 get 每次实查注册表，set 直接改注册表——不存在「读-改-写」的一致性问题。
//
// 返回类型用 Option：None = 当前平台不支持，前端据此隐藏卡片，而不是给一个点了必然报错的开关。
#[tauri::command]
async fn get_autostart() -> Result<Option<bool>, String> {
    autostart::is_enabled()
}

// 勾选/取消开机自启。返回生效后的真实状态（读回注册表），前端用它校准乐观回填。
// 写入总是按当前可执行文件路径，顺带修好「便携版被挪过目录、条目仍指旧路径」。
#[tauri::command]
async fn set_autostart(enabled: bool) -> Result<bool, String> {
    let exe = std::env::current_exe().map_err(|err| format!("无法定位应用路径: {err}"))?;
    autostart::set_enabled(enabled, &exe)?;
    Ok(autostart::is_enabled()?.unwrap_or(enabled))
}

// ── 启动时隐藏到托盘 ───────────────────────────────────────────────────
// settings.json 里的普通持久化偏好（默认 false = 正常显示），本命令只负责落盘；
// 真正的「隐藏」动作在 run() 的 setup 阶段执行——启动时读一次，为真则把主窗 hide()
// （不显示、仅留托盘图标，与关闭行为 minimize_to_tray 的隐藏分支同款）。故本命令
// 无「立即生效」语义，改动下次启动生效。
// 返回落盘后的完整设置，前端用它校准乐观回填（与 set_log_show_times 同款读-改-写）。
#[tauri::command]
async fn set_start_hidden_to_tray(enabled: bool) -> Result<AppSettings, String> {
    let app_data = resolve_app_data()?;
    let mut settings = load_settings(&app_data);
    settings.start_hidden_to_tray = enabled;
    save_settings_json(&app_data, &settings)?;
    Ok(settings)
}

// ── 窗口关闭行为（最小化到托盘）────────────────────────────────────────
// 设置界面落盘三态偏好：None = 每次询问，Some(true) = 最小化到托盘，Some(false) = 直接退出。
// 返回落盘后的完整设置，前端用它回填（与 save_settings 风格一致）。
#[tauri::command]
async fn set_close_pref(pref: Option<bool>) -> Result<AppSettings, String> {
    let app_data = resolve_app_data()?;
    let mut settings = load_settings(&app_data);
    settings.minimize_to_tray = pref;
    save_settings_json(&app_data, &settings)?;
    Ok(settings)
}

// ── 日志是否显示时间戳 ────────────────────────────────────────────────
// 日志工具条上的时钟图标开关调用：写 Some(show)（区别于"未设置"），None 仅来自缺字段的
// 旧 settings.json（前端 ?? true 兜底显示）。返回落盘后的完整设置，与 set_close_pref 同款。
#[tauri::command]
async fn set_log_show_times(show: bool) -> Result<AppSettings, String> {
    let app_data = resolve_app_data()?;
    let mut settings = load_settings(&app_data);
    settings.show_log_times = Some(show);
    save_settings_json(&app_data, &settings)?;
    Ok(settings)
}

// ── 界面风格（default / parchment）──────────────────────────────────
// 设置界面单选调用：校验取值后整体读-改-写落盘。返回完整设置，前端用它回填并立即
// 写 html[data-theme]。None（旧 settings.json 缺字段）由前端兜底为羊皮纸。
#[tauri::command]
async fn set_ui_theme(theme: String) -> Result<AppSettings, String> {
    if theme != "default" && theme != "parchment" {
        return Err(format!("未知界面风格: {theme}"));
    }
    let app_data = resolve_app_data()?;
    let mut settings = load_settings(&app_data);
    settings.ui_theme = Some(theme);
    save_settings_json(&app_data, &settings)?;
    Ok(settings)
}

// 关闭询问弹窗的用户决策：remember 时把选择固化为偏好（此后不再询问），
// 然后按本次决策执行——最小化 = 隐藏窗口（服务继续跑），退出 = 先停服再退出进程。
// 本命令为 async（跑在 tokio worker 线程上）：停服必须直接 .await，禁止经
// graceful_exit 的 block_on——那会在 runtime 线程上嵌套起 runtime，触发
// tokio panic「Cannot start a runtime from within a runtime」，退出无响应。
// 退出路径上 app.exit 会在 Ok 之前终止进程，前端对该 invoke 的响应丢失属预期。
#[tauri::command]
async fn resolve_close_choice(
    app: AppHandle,
    minimize: bool,
    remember: bool,
    force: Option<bool>,
) -> Result<(), String> {
    if remember {
        let app_data = resolve_app_data()?;
        let mut settings = load_settings(&app_data);
        settings.minimize_to_tray = Some(minimize);
        save_settings_json(&app_data, &settings)?;
    }
    if minimize {
        if let Some(win) = app.get_webview_window("main") {
            let _ = win.hide();
            emit_window_visible(&app, false);
        }
    } else {
        if !force.unwrap_or(false) && sources::runtime_task_active() {
            show_main_window(&app);
            let _ = app.emit("runtime-task-exit-prompt", ());
            return Ok(());
        }
        sources::stop_runtime_install_for_exit().await;
        let _ = stop_server_inner(&app).await;
        app.exit(0);
    }
    Ok(())
}

// 托盘菜单文案下发：i18n 真源在前端 messages.ts，语言切换/启动时由前端调用。
// 除四段顶层文案外，另下发「阻止休眠」子菜单的九个时长项文案（顺序与
// KEEP_AWAKE_PRESETS 一一对应）。按 ID 重建菜单，事件 handler 挂在托盘上、与菜单实例
// 无关；未就绪时静默跳过。勾选态在 build_tray_menu 内读持久化真源。
//
// 整段「建菜单 → 挂上托盘 → 提交复选项句柄」必须在同一把锁内完成：前端 StrictMode
// 双挂载会连发两次 set_tray_labels，两次 IPC 落在不同线程。若允许交叉，最后一次
// set_menu 的菜单与静态里留存的句柄可能不是同一份，之后所有勾选态对齐都打在一份
// 看不见的孤儿菜单上 —— 可见菜单便停留在 muda 自动翻转后的状态（关闭 + 时长双勾）。
static TRAY_MENU_REBUILD: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

#[tauri::command]
async fn set_tray_labels(
    app: AppHandle,
    show: String,
    quit: String,
    metrics: String,
    keep_awake: String,
    keep_awake_items: Vec<String>,
) -> Result<(), String> {
    // 数量不符说明前后端有一侧改了档位却没同步：此时整单失败、菜单保持上一次的
    // 正确版本，比让子菜单静默错标时长（或用英文兜底混进中文菜单）更容易被发现。
    if let Err(err) = validate_keep_awake_labels_len(keep_awake_items.len()) {
        eprintln!("[tray] {err}");
        return Err(err);
    }
    let Some(tray) = app.tray_by_id(TRAY_ID) else {
        return Ok(());
    };
    let _rebuild_guard = TRAY_MENU_REBUILD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let (menu, handles) =
        build_tray_menu(&app, &show, &quit, &metrics, &keep_awake, &keep_awake_items)?;
    // 先挂上再提交句柄：set_menu 失败时静态仍是上一份可见菜单的句柄，不会指向孤儿菜单。
    tray.set_menu(Some(menu)).map_err(|err| err.to_string())?;
    commit_tray_handles(handles);
    // 构造与挂上之间真源可能已变（定时到期 / 设置面板改开关），再刷一次保证单选。
    sync_tray_keep_awake_check();
    Ok(())
}

/// 前端下发的子菜单文案数量必须与 KEEP_AWAKE_PRESETS 一一对应。少一项会让末项退回
/// 英文兜底、多一项会被截断，二者都会让「文案 ↔ 时长」错位；抽成纯函数便于单测。
fn validate_keep_awake_labels_len(len: usize) -> Result<(), String> {
    let expected = KEEP_AWAKE_PRESETS.len();
    if len == expected {
        Ok(())
    } else {
        Err(format!(
            "阻止休眠子菜单文案数量不符：期望 {expected} 项，收到 {len} 项。"
        ))
    }
}

/// 一份菜单对应的复选项句柄：必须等这份菜单真正挂上托盘后才写进静态。
struct TrayMenuHandles {
    keep_awake: KeepAwakeItems,
    metrics: Option<CheckMenuItem<Wry>>,
}

/// 提交句柄。调用方持 TRAY_MENU_REBUILD 锁，保证不与另一次菜单重建交叉。
fn commit_tray_handles(handles: TrayMenuHandles) {
    *TRAY_METRICS_ITEM.lock().unwrap() = handles.metrics;
    *TRAY_KEEP_AWAKE_ITEMS.lock().unwrap() = handles.keep_awake;
}

/// 建托盘菜单：显示主窗口 / 阻止休眠（子菜单）/ 性能监控 / 退出。
/// 「阻止休眠」子菜单列出关闭 + 7 档时长 + 自定义，三平台都建；「性能监控」仅
/// Windows 建。九个复选项是互斥单选组，构造时读 settings.json 真源只勾一项；
/// 句柄随菜单一起返回，由调用方挂上托盘后提交（见 set_tray_labels 注释）。
fn build_tray_menu<M: Manager<Wry>>(
    app: &M,
    show: &str,
    quit: &str,
    metrics: &str,
    keep_awake_label: &str,
    keep_awake_items: &[String],
) -> Result<(Menu<Wry>, TrayMenuHandles), String> {
    let show_item = MenuItem::with_id(app, TRAY_ID_SHOW, show, true, None::<&str>)
        .map_err(|e| e.to_string())?;
    let quit_item = MenuItem::with_id(app, TRAY_ID_QUIT, quit, true, None::<&str>)
        .map_err(|e| e.to_string())?;

    let (manual, minutes) = keep_awake::manual_selection();
    let active = keep_awake_active_key(manual, minutes);
    // 文案不足时退回英文，避免前端旧版本 / 异常载荷让菜单项缺字。
    let label = |index: usize| -> &str {
        keep_awake_items
            .get(index)
            .map(String::as_str)
            .unwrap_or(DEFAULT_KEEP_AWAKE_LABELS[index])
    };
    // built 单独持有 CheckMenuItem 值：sub_items 只借用它们，循环期间不能移动元素。
    let mut built: Vec<CheckMenuItem<Wry>> = Vec::new();
    for (index, key) in KEEP_AWAKE_PRESETS.iter().enumerate() {
        let id = keep_awake_item_id(*key);
        built.push(
            CheckMenuItem::with_id(app, id, label(index), true, active == *key, None::<&str>)
                .map_err(|e| e.to_string())?,
        );
    }
    let mut check_items: KeepAwakeItems = Vec::new();
    let mut sub_items: Vec<&dyn IsMenuItem<Wry>> = Vec::new();
    for (index, item) in built.iter().enumerate() {
        check_items.push((KEEP_AWAKE_PRESETS[index], item.clone()));
        sub_items.push(item);
    }
    let keep_awake_submenu =
        Submenu::with_items(app, keep_awake_label, true, &sub_items).map_err(|e| e.to_string())?;

    let mut items: Vec<&dyn IsMenuItem<Wry>> = vec![&show_item, &keep_awake_submenu, &quit_item];
    let metrics_item;
    let mut metrics_handle = None;
    if cfg!(windows) {
        metrics_item = CheckMenuItem::with_id(
            app,
            TRAY_ID_METRICS,
            metrics,
            true,
            taskbar_metrics_enabled(),
            None::<&str>,
        )
        .map_err(|e| e.to_string())?;
        items.insert(2, &metrics_item);
        metrics_handle = Some(metrics_item.clone());
    }
    let menu = Menu::with_items(app, &items).map_err(|e| e.to_string())?;
    Ok((
        menu,
        TrayMenuHandles {
            keep_awake: check_items,
            metrics: metrics_handle,
        },
    ))
}

/// 当前该勾哪个时长项：未开启 = 关闭；预设值 = 对应档；其它（自定义分钟数）= 自定义。
fn keep_awake_active_key(manual: bool, minutes: i64) -> i64 {
    if !manual {
        KEEP_AWAKE_OFF_KEY
    } else if [0, 30, 60, 120, 180, 360, 720].contains(&minutes) {
        minutes
    } else {
        KEEP_AWAKE_CUSTOM_KEY
    }
}

/// 任务栏小窗开关的持久化真源（读 settings.json；读失败按关）。托盘菜单勾选态与
/// 设置卡片开关最终都以它为准。
fn taskbar_metrics_enabled() -> bool {
    resolve_app_data()
        .map(|dir| load_settings(&dir).taskbar_metrics_enabled)
        .unwrap_or(false)
}

/// 把托盘菜单「性能监控」的勾选态对齐到 settings.json：设置面板改开关、托盘点击
/// 切换（落盘后）都经此同步。菜单尚未建立（前端未推送文案 / 非 Windows）时句柄为
/// None，无事可做。
pub(crate) fn sync_tray_metrics_check() {
    if let Some(item) = TRAY_METRICS_ITEM.lock().unwrap().as_ref() {
        if let Err(err) = item.set_checked(taskbar_metrics_enabled()) {
            eprintln!("[tray] 性能监控勾选态对齐失败: {err}");
        }
    }
}

/// 把「阻止休眠」子菜单九个复选项的勾选态整体对齐到 settings.json 真源：设置时长、
/// 定时到期、失败回滚都经此。菜单尚未建立时句柄为空，无事可做。
///
/// muda 在派发点击事件前会自行翻转被点项的原生勾选，所以九项必须逐项显式写回；
/// 只要漏掉一项或某次 set_checked 失败，单选组就会残留两个勾。失败必须可见——
/// Tauri 的 set_checked 要经主线程往返，静默吞错会把状态漂移伪装成正常。
pub(crate) fn sync_tray_keep_awake_check() {
    let (manual, minutes) = keep_awake::manual_selection();
    let active = keep_awake_active_key(manual, minutes);
    for (key, item) in TRAY_KEEP_AWAKE_ITEMS.lock().unwrap().iter() {
        if let Err(err) = item.set_checked(*key == active) {
            eprintln!("[tray] 阻止休眠勾选态对齐失败（key={key}）: {err}");
        }
    }
}

/// 子菜单项 ID 的唯一生成入口：时长项带分钟数（-1 = 关闭），自定义项独立 ID。
/// 与下面的解析函数成对，避免手写字符串与格式化模板漂移。
fn keep_awake_item_id(key: i64) -> String {
    if key == KEEP_AWAKE_CUSTOM_KEY {
        TRAY_ID_KEEP_AWAKE_CUSTOM.to_string()
    } else {
        format!("{TRAY_ID_KEEP_AWAKE_MIN_PREFIX}{key}")
    }
}

/// 托盘时长项 ID → 分钟数。非时长项（含自定义）返回 None，调用方据此决定不生效。
fn keep_awake_minutes_from_id(id: &str) -> Option<i64> {
    id.strip_prefix(TRAY_ID_KEEP_AWAKE_MIN_PREFIX)?
        .parse::<i64>()
        .ok()
}

/// 是否属于「阻止休眠」单选组：这些项点击后都要从真源重刷一遍勾选态。
fn is_keep_awake_group_id(id: &str) -> bool {
    id == TRAY_ID_KEEP_AWAKE_CUSTOM || id.starts_with(TRAY_ID_KEEP_AWAKE_MIN_PREFIX)
}

/// 托盘「性能监控」点击：翻转任务栏小窗开关（与设置面板同名开关同一真源、同一
/// 生效路径，勾选 / 样式 / 排列 / 详细数据沿用现值）。muda 在派发事件前已翻转
/// 原生勾选，故落盘或建窗失败时要翻回去，不让菜单显示与真实状态不符。
fn toggle_taskbar_metrics_tray(app: &AppHandle) {
    if let Err(err) = taskbar_widget::toggle(app) {
        eprintln!("[taskbar-widget] 托盘切换性能监控失败: {err}");
        sync_tray_metrics_check();
    }
}

// 托盘时长项直接由 run() 的 on_menu_event 分发到 keep_awake::set_manual。

// ── 路径历史（最近使用）───────────────────────────────────────────────
// 同一套机制服务两种路径：llama-server 可执行文件（recent_servers）与模型目录
// （recent_model_dirs）。只做一件事：记住本机用过的路径，供前端路径输入框给出候选。
// 与 ServerConfig 解耦：配置字段仍是「本次启动用哪个」的唯一真源，这里只是「用过哪些」
// 的历史。存 settings.json 而非 configs.toml，故清理历史不影响任何命名配置。
// Vec 顺序即新鲜度：索引 0 为最近一次使用，因此无需再给每条路径附 last_used_at 字段。
const RECENT_PATHS_MAX: usize = 10;

// 路径归一化去重键：Windows 下路径大小写不敏感、且 / 与 \、冗余斜杠、`.` 段与 `\\?\`
// 扩展路径前缀都可能同时出现，不归一会攒出重复条目或漏判 `used_by`。
pub(crate) fn path_key(path: &str) -> String {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let mut s = trimmed.replace('\\', "/");
    if let Some(after) = s.strip_prefix("//?/") {
        if after.len() >= 4 && after[..4].eq_ignore_ascii_case("unc/") {
            s = format!("//{}", &after[4..]);
        } else {
            s = after.to_string();
        }
    }
    let (prefix, rest) = if let Some(r) = s.strip_prefix("//") {
        ("//", r.trim_start_matches('/'))
    } else if let Some(r) = s.strip_prefix('/') {
        ("/", r.trim_start_matches('/'))
    } else {
        ("", s.as_str())
    };
    let mut parts: Vec<&str> = Vec::new();
    for part in rest.split('/') {
        if part.is_empty() || part == "." {
            continue;
        }
        parts.push(part);
    }
    if parts.is_empty() {
        return if prefix.is_empty() {
            ".".to_string()
        } else {
            prefix.to_string()
        };
    }
    let joined = parts.join("/");
    let mut out = format!("{prefix}{joined}");
    if prefix.is_empty() && parts.len() == 1 && parts[0].ends_with(':') && rest.contains('/') {
        out.push('/');
    }
    out.to_ascii_lowercase()
}

/// 把 path 记为「最近用过」：命中已有条目时先摘掉再插到队首，最后截断到上限。
/// 纯函数（不经手 settings.json），因此 MRU 顺序、大小写/分隔符去重与上限语义可直接单测。
fn remember_recent_path(list: &mut Vec<String>, path: &str) {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return;
    }
    let key = path_key(trimmed);
    list.retain(|item| path_key(item) != key);
    list.insert(0, trimmed.to_string());
    list.truncate(RECENT_PATHS_MAX);
}

/// 路径输入框候选项（llama-server 路径与模型目录共用）。`used_by_config` 表示这条路径
/// 仍被某个命名配置引用：从历史里忘掉它对它没有可见效果（下次扫配置还会出来），
/// 故前端不给这类条目挂 ×。
#[derive(Debug, Clone, Serialize)]
struct PathCandidate {
    path: String,
    used_by_config: bool,
}

/// 候选 = 已记账的最近使用 + 各命名配置里用过的路径。
/// 后者是零操作兜底：装好新版还没启动过服务，也能直接从既有配置里挑。
/// config_paths 由调用方按路径种类提取（llama_server_path / model_dir），
/// 合并、去重、排序与上限语义全在这里共享。纯函数（不经手磁盘），可直接单测。
fn path_candidates<'a>(
    used: &[String],
    config_paths: impl IntoIterator<Item = &'a str>,
) -> Vec<PathCandidate> {
    let mut from_configs: Vec<&str> = config_paths.into_iter().collect();
    let config_keys: HashSet<String> = from_configs
        .iter()
        .map(|path| path_key(path))
        .filter(|key| !key.is_empty())
        .collect();
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<PathCandidate> = Vec::new();
    let mut push = |path: &str, used_by_config: bool| {
        let trimmed = path.trim();
        if trimmed.is_empty() || !seen.insert(path_key(trimmed)) {
            return;
        }
        out.push(PathCandidate {
            path: trimmed.to_string(),
            used_by_config,
        });
    };
    for path in used {
        push(path, config_keys.contains(&path_key(path)));
    }
    // 调用方来源（HashMap）迭代顺序不稳定，配置来源先按归一化键排序再追加，避免候选顺序每次跳动。
    from_configs.sort_unstable_by_key(|path| path_key(path));
    for path in from_configs {
        push(path, true);
    }
    out.truncate(RECENT_PATHS_MAX);
    out
}

#[tauri::command]
async fn list_recent_servers() -> Result<Vec<PathCandidate>, String> {
    let app_data = resolve_app_data()?;
    let used = load_settings(&app_data).recent_servers;
    let store = load_store(&configs_path(&app_data));
    Ok(path_candidates(
        &used,
        store
            .configs
            .values()
            .map(|cfg| cfg.llama_server_path.as_str()),
    ))
}

/// 从历史里忘掉某条路径（前端候选项上的 × 按钮）。
/// 直接回传重算后的候选列表，省掉前端再一次 invoke 刷新。
#[tauri::command]
async fn remove_recent_server(path: String) -> Result<Vec<PathCandidate>, String> {
    let app_data = resolve_app_data()?;
    let mut settings = load_settings(&app_data);
    let key = path_key(&path);
    settings.recent_servers.retain(|item| path_key(item) != key);
    save_settings_json(&app_data, &settings)?;
    let store = load_store(&configs_path(&app_data));
    Ok(path_candidates(
        &settings.recent_servers,
        store
            .configs
            .values()
            .map(|cfg| cfg.llama_server_path.as_str()),
    ))
}

/// 服务成功拉起后记账：把这条路径提到历史队首。
/// 不探测版本、不校验文件 —— 只是「用过就记住」。
/// 失败静默：记账只是锦上添花，绝不能反过来影响已启动的服务。
fn touch_server_used(path: &str) {
    let Ok(app_data) = resolve_app_data() else {
        return;
    };
    let mut settings = load_settings(&app_data);
    remember_recent_path(&mut settings.recent_servers, path);
    let _ = save_settings_json(&app_data, &settings);
}

// ── 模型目录历史：与 llama-server 路径历史同款机制，仅字段与候选提取不同 ──

#[tauri::command]
async fn list_recent_model_dirs() -> Result<Vec<PathCandidate>, String> {
    let app_data = resolve_app_data()?;
    let used = load_settings(&app_data).recent_model_dirs;
    let store = load_store(&configs_path(&app_data));
    Ok(path_candidates(
        &used,
        store.configs.values().map(|cfg| cfg.model_dir.as_str()),
    ))
}

/// 从模型目录历史里忘掉一条（前端候选项上的 × 按钮），语义与 remove_recent_server 相同。
#[tauri::command]
async fn remove_recent_model_dir(path: String) -> Result<Vec<PathCandidate>, String> {
    let app_data = resolve_app_data()?;
    let mut settings = load_settings(&app_data);
    let key = path_key(&path);
    settings
        .recent_model_dirs
        .retain(|item| path_key(item) != key);
    save_settings_json(&app_data, &settings)?;
    let store = load_store(&configs_path(&app_data));
    Ok(path_candidates(
        &settings.recent_model_dirs,
        store.configs.values().map(|cfg| cfg.model_dir.as_str()),
    ))
}

/// 服务成功拉起后把模型目录记进历史：与 touch_server_used 同款语义（用过就记住、失败静默）。
fn touch_model_dir_used(path: &str) {
    let Ok(app_data) = resolve_app_data() else {
        return;
    };
    let mut settings = load_settings(&app_data);
    remember_recent_path(&mut settings.recent_model_dirs, path);
    let _ = save_settings_json(&app_data, &settings);
}

pub fn run() {
    // 启动即按持久化的「更新代理」决定更新器是否走代理（详见 apply_update_proxy_env）。
    if let Ok(app_data) = resolve_app_data() {
        let settings = load_settings(&app_data);
        apply_update_proxy_env(&settings.update_proxy);
    }
    let builder = tauri::Builder::default();
    // 单实例守卫仅 release 启用：插件互斥名取自 identifier，dev 与安装版共用同一
    // identifier，若 dev 也参与会与正式版互抢。第二次启动由插件转发后退出，
    // 回调唤起已运行实例的主窗（含「启动时隐藏到托盘」的情况）。
    #[cfg(not(debug_assertions))]
    let builder = builder.plugin(tauri_plugin_single_instance::init(|app, _argv, _cwd| {
        show_main_window(app);
    }));
    builder
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(tauri::async_runtime::Mutex::new(ServerStatus::default()))
        .manage(std::sync::Mutex::new(Vec::<ServerLogLine>::new()))
        .manage(std::sync::Mutex::new(perf::PerfAccumulator::default()))
        .manage(std::sync::Mutex::new(Option::<std::fs::File>::None))
        .invoke_handler(tauri::generate_handler![
            get_configs_state,
            save_named_config,
            delete_named_config,
            set_active,
            rename_named_config,
            get_default_config,
            get_status,
            start_server,
            stop_server,
            open_preview,
            open_path,
            open_logs_dir,
            read_logs,
            clear_logs,
            file_exists,
            file_size,
            list_models,
            list_recent_servers,
            remove_recent_server,
            list_recent_model_dirs,
            remove_recent_model_dir,
            read_settings,
            save_settings,
            set_keep_awake_prefs,
            set_keep_awake_manual,
            set_close_pref,
            set_log_show_times,
            set_ui_theme,
            get_autostart,
            set_autostart,
            set_start_hidden_to_tray,
            resolve_close_choice,
            set_tray_labels,
            get_main_window_visible,
            get_system_metrics,
            set_taskbar_metrics,
            set_taskbar_metrics_labels,
            get_taskbar_widget_support,
            get_perf_stats,
            get_param_registry,
            runtimes::list_runtimes,
            runtimes::detect_runtime_dir,
            runtimes::add_runtime,
            runtimes::update_runtime,
            runtimes::get_runtime_disk_usage,
            runtimes::remove_runtime,
            runtimes::probe_runtime,
            runtimes::probe_runtime_exe,
            runtimes::set_runtime_kind,
            migrate_runtime_configs,
            sources::list_runtime_sources,
            sources::list_source_releases,
            sources::check_runtime_update,
            sources::list_runtime_update_assets,
            sources::install_runtime,
            sources::update_runtime_version,
            sources::cancel_runtime_install,
            sources::set_runtime_queue_active,
            sources::get_github_auth_status,
            sources::set_github_auto_authorize,
            sources::ensure_github_auto_auth,
            sources::authorize_gh_cli,
            sources::save_github_token,
            sources::clear_github_auth,
            sources::check_github_auth
        ])
        .setup(|app| {
            sources::recover_interrupted_install();
            // ── 系统托盘 ────────────────────────────────────────────────
            // 左键单击 = 显示主窗口；右键 = 菜单（显示主窗口 / 阻止休眠子菜单 /
            // 性能监控 / 退出）。菜单文案的 i18n 真源在前端，启动后由 set_tray_labels
            // 按 t() 下发，此处英文仅为前端尚未就绪时的兜底。
            let default_awake_labels: Vec<String> = DEFAULT_KEEP_AWAKE_LABELS
                .iter()
                .map(|s| (*s).to_string())
                .collect();
            // 与 set_tray_labels 共用同一把锁：启动阶段前端可能已下发文案，两次菜单
            // 重建不能交叉，否则静态句柄会指向没挂上托盘的孤儿菜单。
            let rebuild_guard = TRAY_MENU_REBUILD
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let (tray_menu, tray_handles) = build_tray_menu(
                app,
                "Show",
                "Quit",
                "Metrics",
                "Prevent Sleep",
                &default_awake_labels,
            )?;
            TrayIconBuilder::with_id(TRAY_ID)
                .icon(
                    app.default_window_icon()
                        .expect("bundle icon missing")
                        .clone(),
                )
                .tooltip("Oh My Llama")
                .menu(&tray_menu)
                // 左键不弹菜单：左键单击直接恢复主窗口，菜单留给右键（Windows 惯例）。
                .show_menu_on_left_click(false)
                .on_menu_event(|app, event| {
                    let menu_id = event.id.as_ref();
                    match menu_id {
                        id if id == TRAY_ID_SHOW => show_main_window(app),
                        id if id == TRAY_ID_METRICS => toggle_taskbar_metrics_tray(app),
                        id if id == TRAY_ID_KEEP_AWAKE_CUSTOM => {
                            show_main_window(app);
                            // 弹窗可能被取消；真确认后由 set_manual 生效并落盘。
                            let _ = app.emit("keep-awake://custom", ());
                        }
                        id if id.starts_with(TRAY_ID_KEEP_AWAKE_MIN_PREFIX) => {
                            if let Some(minutes) = keep_awake_minutes_from_id(id) {
                                if let Err(err) =
                                    keep_awake::set_manual(minutes != KEEP_AWAKE_OFF_KEY, minutes)
                                {
                                    eprintln!("[keep-awake] 托盘设置时长失败: {err}");
                                }
                            } else {
                                eprintln!("[keep-awake] 无法解析托盘时长项 ID: {id}");
                            }
                        }
                        id if id == TRAY_ID_QUIT => request_app_exit(app),
                        _ => {}
                    }
                    // muda 在派发事件前已自行翻转被点项的原生勾选。无论 set_manual 成功、
                    // 失败还是 ID 解析失败，九项都在这里统一回读真源，保证单选组恒有且
                    // 仅有一个勾 —— 任何一条分支漏掉对齐都会留下「关闭 + 时长」双勾。
                    if is_keep_awake_group_id(menu_id) {
                        sync_tray_keep_awake_check();
                    }
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main_window(tray.app_handle());
                    }
                })
                .build(app)?;
            commit_tray_handles(tray_handles);
            drop(rebuild_guard);

            // 托盘建好后恢复「阻止休眠」：按落盘的手动 / 跟随服务偏好建立 guard
            // （失败仅记日志、不拦启动）。
            keep_awake::init_on_startup();

            // 覆盖 icon.ico 首帧那份兜底图：按当前 DPI 换成精确尺寸，避免 shell 双线性缩放
            apply_dpi_icons(app.handle());

            // 假死诊断看门狗：先于小窗启动恢复注册，确保启动阶段卡死也能被探到。
            if let (Some(hwnd), Ok(app_data)) = (main_window_hwnd(app.handle()), resolve_app_data())
            {
                diag::register_main_window(hwnd);
                diag::spawn_watchdog(app_data);
            }

            // 任务栏性能小窗：设置里开着就随启动恢复（失败仅打日志，不拦启动）。
            taskbar_widget::init_on_startup(app.handle());

            // 启动时隐藏到托盘：读一次 settings.json（默认关闭），为真则把主窗直接
            // hide()——不显示、仅留托盘图标，适合配合开机自启，不让随系统拉起的实例露面。
            // 托盘「显示主窗口」可还原；默认关闭时不动任何窗口状态。hide() 后的广播照发
            // （见 emit_window_visible 的硬性约定）：启动阶段虽早于前端监听必然收不到，
            // 前端挂载后有 get_main_window_visible 实况对齐兜底。
            let start_hidden = resolve_app_data()
                .map(|dir| load_settings(&dir).start_hidden_to_tray)
                .unwrap_or(false);
            if start_hidden {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.hide();
                    emit_window_visible(app.handle(), false);
                }
            }

            // 开机自启条目自愈：已开启自启、但条目指向的不是当前这个可执行文件
            // （便携版挪了目录 / 换了安装位置）时静默改指——否则开机会去拉起一个不存在的
            // 路径，自启静默失效而界面仍显示「已开启」。未开启自启时不做任何写入。
            // 失败不拦启动：自启是外围功能，不该拖累主流程。
            let _ = autostart::heal_stale_entry();
            Ok(())
        })
        .on_window_event(|window, event| {
            // ── 窗口关闭分流（唯一关闭入口）─────────────────────────────
            // 此前关窗停服靠 tauri://close-requested 事件，但该事件在 prevent_close
            // （托盘隐藏）时同样会发出，会把仍在运行的服务误停。故改为在此统一分流：
            // 只有真正退出（Some(false) / 弹窗选退出 / 托盘退出）才走 graceful_exit 停服；
            // 托盘隐藏时服务保持运行；未选择过时 prevent 后交前端弹窗询问。
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let app = window.app_handle();
                // 读盘一次拿当前偏好：关闭是低频操作，小 JSON 的同步读可接受，
                // 换取「设置落盘后下一次关窗立即生效」而无需内存态同步。
                let pref = resolve_app_data()
                    .ok()
                    .map(|dir| load_settings(&dir).minimize_to_tray)
                    .unwrap_or(None);
                match pref {
                    Some(true) => {
                        let _ = window.hide();
                        emit_window_visible(app, false);
                    }
                    Some(false) => request_app_exit(app),
                    None => {
                        let _ = app.emit("window-close-prompt", ());
                    }
                }
            }
            // 改缩放 / 把窗口拖到另一块 DPI 不同的显示器后，任务栏与托盘要的像素尺寸
            // 都变了 —— 重新取对应档位的精确尺寸图，否则又会退化成双线性缩放。
            if let tauri::WindowEvent::ScaleFactorChanged { .. } = event {
                apply_dpi_icons(window.app_handle());
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running oh my llama");
}

// ── 托盘与退出路径 ─────────────────────────────────────────────────────
const TRAY_ID: &str = "main-tray";
const TRAY_ID_SHOW: &str = "tray-show";
const TRAY_ID_METRICS: &str = "tray-metrics";
const TRAY_ID_QUIT: &str = "tray-quit";

// 「阻止休眠」子菜单：时长项 ID = 前缀 + 分钟数（-1 = 关闭）。自定义项是独立 ID，
// 点击后唤起主窗让前端弹输入框。KEEP_AWAKE_PRESETS 的顺序即文案数组顺序，
// 与前端 App.tsx 的 keepAwakeItems 一一对应，改动必须两边同步。
const TRAY_ID_KEEP_AWAKE_MIN_PREFIX: &str = "tray-keep-awake-min-";
const TRAY_ID_KEEP_AWAKE_CUSTOM: &str = "tray-keep-awake-custom";
const KEEP_AWAKE_OFF_KEY: i64 = -1;
const KEEP_AWAKE_CUSTOM_KEY: i64 = -2;
const KEEP_AWAKE_PRESETS: [i64; 9] = [-1, 0, 30, 60, 120, 180, 360, 720, -2];
const DEFAULT_KEEP_AWAKE_LABELS: [&str; 9] = [
    "Off",
    "Indefinitely",
    "30 minutes",
    "1 hour",
    "2 hours",
    "3 hours",
    "6 hours",
    "12 hours",
    "Custom...",
];

// 「性能监控」复选项句柄：build_tray_menu 每次建菜单时换新（菜单按 ID 重建，旧句柄
// 随之释放），设置面板 / 托盘点击改开关后由 sync_tray_metrics_check 对齐勾选态。
// 非 Windows 不建这一项，句柄恒为 None。
static TRAY_METRICS_ITEM: LazyLock<Mutex<Option<CheckMenuItem<Wry>>>> =
    LazyLock::new(|| Mutex::new(None));

// 「阻止休眠」子菜单九个复选项的句柄，按 (时长键, 项) 存：菜单每次按 ID 重建时
// 整体换新，设置时长 / 定时到期后由 sync_tray_keep_awake_check 对齐勾选态。
type KeepAwakeItems = Vec<(i64, CheckMenuItem<Wry>)>;
static TRAY_KEEP_AWAKE_ITEMS: LazyLock<Mutex<KeepAwakeItems>> =
    LazyLock::new(|| Mutex::new(Vec::new()));

// ── 任务栏 / 缩略图预览 / 托盘图标：按 DPI 喂「精确尺寸」的图 ──────────────
//
// shell 拿到的是一张**位图**，当它要的尺寸与位图尺寸不等时就会做一次**双线性**缩放，
// 而像素风字形只要不是 1:1 就被抹灰（实测 32px 源 → 36px 任务栏：笔画掉到 ~57% 灰，
// 与真实任务栏截图平均通道差 0.78，即完全复现「发虚」）。所以运行时按当前 DPI 挑一张
// 尺寸**正好等于 shell 所求**的图，1:1 落色。
//
// 关键：这些消费者读的**不是同一个图标槽**（本机 150% DPI 实测，见下）——
//   - 任务栏按钮（36px）优先读 `ICON_BIG`，缺了才回落 `ICON_SMALL`：
//     把 `ICON_SMALL` 清零、只留 `ICON_BIG` = 36px，按钮依旧锐利。
//   - 任务栏缩略图预览（hover 弹出）头部那张（24px = `SM_CXSMICON`）读 `ICON_SMALL`：
//     把 `ICON_SMALL` 换成 24px 纯色，预览头部就变成那块纯色。
// 所以两个槽必须**分别**喂：`ICON_BIG` ← 24 × scale（任务栏按钮），
// `ICON_SMALL` ← 16 × scale（预览头部与窗口标题栏，即 `SM_CXSMICON`）。
// 只喂一个槽时另一个消费者必然被缩放 —— 这正是「按钮锐了、预览头部发虚」的成因。
//
// tao 只把 `default_window_icon()` 设成 `ICON_SMALL`、从不设 `ICON_BIG`（Tauri 也没接
// tao 的 `set_taskbar_icon`），所以 BIG 那一半走 Win32 直调。
// 尺寸表与 RGBA 均由 scripts/gen_app_icons.py 生成（见 icon_assets.rs）。
#[cfg(windows)]
const TASKBAR_ICON_BASE: f64 = 24.0; // 任务栏按钮逻辑尺寸 → ICON_BIG（仅 Windows 的 icon_big 槽使用）
const SMALL_ICON_BASE: f64 = 16.0; // = SM_CXSMICON：缩略图预览头部 / 标题栏 → ICON_SMALL
const TRAY_ICON_BASE: f64 = 16.0; // 托盘图标逻辑尺寸（同为 SM_CXSMICON）

/// 取 `base × scale` 对应的精确尺寸图标；未收录时退回最接近的一张（会多一次缩放）。
fn dpi_icon(scale: f64, base: f64) -> tauri::image::Image<'static> {
    let (bytes, size) = dpi_rgba(scale, base);
    tauri::image::Image::new(bytes, size, size)
}

/// 同 `dpi_icon`，但返回原始 RGBA 与边长（Win32 侧造 HICON 要用）。
fn dpi_rgba(scale: f64, base: f64) -> (&'static [u8], u32) {
    let want = (base * scale).round().max(1.0) as u32;
    let (bytes, size) = icon_assets::nearest(want);
    if !icon_assets::is_exact(want) {
        eprintln!("[icon] 未收录 {want}px 图标，退回 {size}px（shell 会再缩放一次）");
    }
    (bytes, size)
}

// ICON_BIG 那一半：Tauri/tao 都没有入口，只能自己造 HICON + WM_SETICON。
#[cfg(windows)]
mod icon_big {
    use windows_sys::Win32::Foundation::{HWND, TRUE};
    use windows_sys::Win32::Graphics::Gdi::{
        CreateBitmap, CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, BITMAPINFO,
        BITMAPINFOHEADER, DIB_RGB_COLORS, HBITMAP,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        CreateIconIndirect, DestroyIcon, SendMessageW, ICONINFO, ICON_BIG, WM_SETICON,
    };

    /// 用一张 RGBA 位图造 HICON。
    ///
    /// 做法：32bpp **顶朝下** DIB（与 icon_assets 的行序一致，免去翻转）+ 全零 AND 掩码。
    /// 32bpp 图标只要 alpha 通道非全零就按 alpha 决定透明度，掩码形同占位。
    /// 失败返回 0，调用方应知悉任务栏按钮会回落 `ICON_SMALL`。
    pub fn hicon_from_rgba(rgba: &[u8], size: u32) -> isize {
        let n = size as usize;
        if size == 0 || rgba.len() != n * n * 4 {
            return 0;
        }
        let mut bi: BITMAPINFO = unsafe { std::mem::zeroed() };
        bi.bmiHeader = BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            biHeight: -(size as i32), // 负高度 = 顶朝下
            biPlanes: 1,
            biBitCount: 32,
            biCompression: 0, // BI_RGB
            biSizeImage: size * size * 4,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        };
        unsafe {
            let dc = CreateCompatibleDC(std::ptr::null_mut());
            if dc.is_null() {
                return 0;
            }
            let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
            let hbm: HBITMAP =
                CreateDIBSection(dc, &bi, DIB_RGB_COLORS, &mut bits, std::ptr::null_mut(), 0);
            if hbm.is_null() || bits.is_null() {
                DeleteDC(dc);
                return 0;
            }
            std::ptr::copy_nonoverlapping(rgba.as_ptr(), bits as *mut u8, rgba.len());
            // 1bpp 掩码的步长按 WORD 对齐；全零 = 不透明，实际透明度交给 alpha。
            let mask_stride = n.div_ceil(16) * 2;
            let mask_bits = vec![0u8; mask_stride * n];
            let mask = CreateBitmap(
                size as i32,
                size as i32,
                1,
                1,
                mask_bits.as_ptr() as *const core::ffi::c_void,
            );
            let info = ICONINFO {
                fIcon: TRUE,
                xHotspot: 0,
                yHotspot: 0,
                hbmMask: mask,
                hbmColor: hbm,
            };
            let hicon = CreateIconIndirect(&info);
            // DIB 与掩码的内容已复制进 HICON，这两个位图可以立刻释放。
            DeleteObject(mask as _);
            DeleteObject(hbm as _);
            DeleteDC(dc);
            hicon as isize
        }
    }

    /// 把窗口的 `ICON_BIG` 换成 `hicon`，返回被替换掉的旧句柄（0 表示原本未设）。
    pub fn set_icon_big(hwnd: isize, hicon: isize) -> isize {
        unsafe { SendMessageW(hwnd as HWND, WM_SETICON, ICON_BIG as usize, hicon) }
    }

    /// 释放自己造出来的 HICON（窗口已不再引用它之后才可调用）。
    pub fn destroy(hicon: isize) {
        if hicon != 0 {
            unsafe { DestroyIcon(hicon as _) };
        }
    }
}

/// 把窗口图标与托盘图标换成当前 DPI 对应的精确尺寸版本。
/// 托盘尚未建立时只处理窗口那一半（`tray_by_id` 返回 `None`）。
fn apply_dpi_icons(app: &AppHandle) {
    let Some(win) = app.get_webview_window("main") else {
        return;
    };
    let scale = win.scale_factor().unwrap_or(1.0);
    // ICON_SMALL = SM_CXSMICON：缩略图预览头部（hover 弹出）与标题栏读的就是它。
    let _ = win.set_icon(dpi_icon(scale, SMALL_ICON_BASE));
    // ICON_BIG：任务栏按钮优先读它。替换后销毁上一张自己造的，避免 DPI 切换时泄漏。
    #[cfg(windows)]
    match win.hwnd() {
        Ok(hwnd) => {
            let (rgba, size) = dpi_rgba(scale, TASKBAR_ICON_BASE);
            let hicon = icon_big::hicon_from_rgba(rgba, size);
            if hicon != 0 {
                let old = icon_big::set_icon_big(hwnd.0 as isize, hicon);
                icon_big::destroy(old);
            } else {
                eprintln!("[icon] 造 HICON 失败，任务栏按钮将回落 ICON_SMALL（会被缩放一次）");
            }
        }
        Err(e) => eprintln!("[icon] 取窗口句柄失败，任务栏按钮将回落 ICON_SMALL：{e}"),
    }
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_icon(Some(dpi_icon(scale, TRAY_ICON_BASE)));
    }
}

/// 窗口可见性广播（唯一定义处）：前端据此停表/恢复轮询与指标刷新。
///
/// 为什么必须由后端广播：WebView2 在 `window.hide()`（wry 走 `controller.SetIsVisible(false)`）
/// 之后**不会**把页面置为 `document.visibilityState === "hidden"`——2026-09-17 在已安装的
/// v0.2.4 上实测，托盘常驻时前端仍按 1.5s 满频刷新系统指标（前端两处「隐藏降频」分支
/// 因拿不到 hidden 而从未生效，空闲仍占 ~7% 单核）。故「窗口是否真的看不见」只能由
/// 后端作为真源广播；**所有 hide/show 调用点都要调用本函数**，否则前端会停在停表状态。
fn emit_window_visible(app: &AppHandle, visible: bool) {
    let _ = app.emit("window://visible", visible);
}

fn show_main_window(app: &AppHandle) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.unminimize();
        let _ = win.show();
        let _ = win.set_focus();
        emit_window_visible(app, true);
    }
}

// 主窗口当前是否可见（hide/show 的实况）：前端挂载时用它对齐初始状态——启动即「隐藏
// 到托盘」时，window://visible 广播早于前端监听建立、必然收不到。取不到窗口或查询
// 失败一律按「可见」返回：前端据此维持正常刷新，比误判停表安全。
#[tauri::command]
async fn get_main_window_visible(app: AppHandle) -> Result<bool, String> {
    Ok(app
        .get_webview_window("main")
        .map(|win| win.is_visible().unwrap_or(true))
        .unwrap_or(true))
}

/// 主窗口原生句柄（诊断看门狗的探测目标）；取不到返回 None。
#[cfg(windows)]
fn main_window_hwnd(app: &AppHandle) -> Option<isize> {
    app.get_webview_window("main")
        .and_then(|win| win.hwnd().ok())
        .map(|hwnd| hwnd.0 as isize)
}

/// 非 Windows 无从取原生句柄：句柄为 None 时看门狗整体不启动（该平台探测原语本就不存在）。
#[cfg(not(windows))]
fn main_window_hwnd(_app: &AppHandle) -> Option<isize> {
    None
}

// 退出请求先检查后台运行时任务；有任务时唤起主窗并交前端二次确认。
// 仅限主线程/事件循环上下文调用（托盘菜单、窗口关闭事件）。
fn request_app_exit(app: &AppHandle) {
    if sources::runtime_task_active() {
        show_main_window(app);
        let _ = app.emit("runtime-task-exit-prompt", ());
    } else {
        graceful_exit(app);
    }
}

// 唯一退出路径：先停受管服务再退出（与旧 tauri://close-requested 行为一致）。
// 停服失败不阻断退出：进程都要结束了，状态刷不回前端无意义。
// 仅限主线程/事件循环上下文调用（托盘菜单、窗口关闭事件）。async 命令跑在
// tokio worker 上，禁止调用本函数——须直接 `stop_server_inner(&app).await`
// 后再 app.exit，否则 block_on 嵌套 runtime 触发 tokio panic（2026-09-03 实测）。
fn graceful_exit(app: &AppHandle) {
    tauri::async_runtime::block_on(sources::stop_runtime_install_for_exit());
    let _ = tauri::async_runtime::block_on(stop_server_inner(app));
    app.exit(0);
}

// ── 多配置管理：命名配置库 + 默认配置（工厂默认值，只读模板）────────────
// 存储格式（APPDATA/OhMyLlama/configs.toml）：
//   active = "配置名"            // 当前选中的配置；"default" 表示默认配置
//   [configs.配置名]            // 一条命名配置，结构与 ServerConfig 一致
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ConfigStore {
    #[serde(default)]
    active: String,
    #[serde(default)]
    configs: HashMap<String, ServerConfig>,
}

#[derive(Debug, Clone, Serialize)]
struct ConfigsState {
    default: ServerConfig,
    configs: HashMap<String, ServerConfig>,
    active: String,
}

pub(crate) fn resolve_app_data() -> Result<std::path::PathBuf, String> {
    let dir = env::var("APPDATA")
        .or_else(|_| env::var("LOCALAPPDATA"))
        .map_err(|_| "无法定位应用数据目录。".to_string())?;
    Ok(std::path::PathBuf::from(dir))
}

fn configs_path(app_data: &std::path::Path) -> std::path::PathBuf {
    app_data.join("OhMyLlama").join("configs.toml")
}

/// 所有 configs.toml 读-改-写命令共用此锁，避免并发保存互相覆盖。
pub(crate) static CONFIG_STORE_LOCK: Mutex<()> = Mutex::new(());

fn load_store(path: &std::path::Path) -> ConfigStore {
    if path.exists() {
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(store) = toml::from_str::<ConfigStore>(&text) {
                return store;
            }
        }
    }
    ConfigStore::default()
}

/// 供运行时登记表计算「被哪些配置使用」：只取名称与启动程序路径，
/// 不把 ConfigStore 的内部结构暴露给子模块。排序保证提示文案顺序稳定。
pub(crate) fn named_config_server_paths() -> Vec<(String, String)> {
    let Ok(app_data) = resolve_app_data() else {
        return Vec::new();
    };
    let store = load_store(&configs_path(&app_data));
    let mut paths: Vec<(String, String)> = store
        .configs
        .into_iter()
        .map(|(name, config)| (name, config.llama_server_path))
        .collect();
    paths.sort_by(|a, b| a.0.cmp(&b.0));
    paths
}

fn save_store(path: &std::path::Path, store: &ConfigStore) -> Result<(), String> {
    let parent = path.parent().ok_or_else(|| "配置路径无效。".to_string())?;
    std::fs::create_dir_all(parent).map_err(|err| format!("创建配置目录失败: {err}"))?;
    let text = toml::to_string(store).map_err(|err| format!("序列化配置失败: {err}"))?;
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "configs.toml".to_string());
    let tmp = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    let write_res = (|| -> Result<(), std::io::Error> {
        let mut file = std::fs::File::create(&tmp)?;
        use std::io::Write;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        Ok(())
    })();
    if let Err(err) = write_res {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("写入配置临时文件失败: {err}"));
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("替换配置文件失败: {err}"));
    }
    Ok(())
}

// 旧版单配置文件（config.toml / config/llama-config.toml / APPDATA 下的旧路径）。
// 仅用于首次升级时把用户既有配置迁移为一条命名配置，避免配置丢失。
fn read_legacy_config() -> Option<ServerConfig> {
    let exe_dir = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|p| p.to_path_buf()))
        .filter(|p| p.exists());
    let candidates = [
        exe_dir.as_ref().map(|d| d.join("config.toml")),
        exe_dir.as_ref().map(|d| d.join("config/llama-config.toml")),
    ];
    for path in candidates.into_iter().flatten() {
        if path.exists() {
            if let Ok(text) = std::fs::read_to_string(&path) {
                if let Ok(cfg) = parse_config_value(&text) {
                    return Some(cfg);
                }
            }
        }
    }
    if let Ok(app_path) = resolve_config_path() {
        if app_path.exists() {
            if let Ok(text) = std::fs::read_to_string(&app_path) {
                if let Ok(cfg) = parse_config_value(&text) {
                    return Some(cfg);
                }
            }
        }
    }
    None
}

#[tauri::command]
async fn get_default_config(_app: AppHandle) -> Result<ServerConfig, String> {
    Ok(ServerConfig::default())
}

#[tauri::command]
async fn get_configs_state(_app: AppHandle) -> Result<ConfigsState, String> {
    let app_data = resolve_app_data()?;
    let path = configs_path(&app_data);
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let legacy_missing = !path.exists();
    let mut store = load_store(&path);
    // 首次升级：命名配置库尚不存在，但旧版单配置文件里有用户既有配置 →
    // 迁移为「导入的配置」并设为当前，避免用户配置丢失（默认配置保持为只读模板）。
    if legacy_missing {
        if let Some(legacy) = read_legacy_config() {
            if legacy != ServerConfig::default() {
                store.configs.insert("导入的配置".into(), legacy);
                store.active = "导入的配置".into();
                save_store(&path, &store)?;
            }
        }
    }
    let active = if store.active.is_empty()
        || (store.active != "default" && !store.configs.contains_key(&store.active))
    {
        "default".into()
    } else {
        store.active.clone()
    };
    Ok(ConfigsState {
        default: ServerConfig::default(),
        configs: store.configs,
        active,
    })
}

#[tauri::command]
async fn save_named_config(
    _app: AppHandle,
    name: String,
    config: ServerConfig,
) -> Result<(), String> {
    if name.trim().is_empty() || name == "default" {
        return Err("配置名无效（不能使用默认配置名）。".into());
    }
    let app_data = resolve_app_data()?;
    let path = configs_path(&app_data);
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut store = load_store(&path);
    store.configs.insert(name, config);
    save_store(&path, &store)
}

#[tauri::command]
async fn delete_named_config(_app: AppHandle, name: String) -> Result<(), String> {
    if name == "default" {
        return Err("默认配置不可删除。".into());
    }
    let app_data = resolve_app_data()?;
    let path = configs_path(&app_data);
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut store = load_store(&path);
    store.configs.remove(&name);
    if store.active == name {
        store.active = "default".into();
    }
    save_store(&path, &store)
}

#[tauri::command]
async fn set_active(_app: AppHandle, name: String) -> Result<(), String> {
    let app_data = resolve_app_data()?;
    let path = configs_path(&app_data);
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut store = load_store(&path);
    if name != "default" && !store.configs.contains_key(&name) {
        return Err(format!("未知配置：{name}"));
    }
    store.active = name;
    save_store(&path, &store)
}

#[tauri::command]
async fn rename_named_config(
    _app: AppHandle,
    old_name: String,
    new_name: String,
) -> Result<(), String> {
    let app_data = resolve_app_data()?;
    let path = configs_path(&app_data);
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut store = load_store(&path);
    rename_named_config_in_store(&mut store, &old_name, &new_name)?;
    save_store(&path, &store)
}

// 重命名纯逻辑（与命令分离，便于单测）：把 old_name 改名 new_name，
// 同时若它正是当前 active 则一并更新；默认配置不可改、空名/同名冲突/已存在均报错。
fn rename_named_config_in_store(
    store: &mut ConfigStore,
    old_name: &str,
    new_name: &str,
) -> Result<(), String> {
    if old_name == "default" {
        return Err("默认配置不可重命名。".into());
    }
    let new_name = new_name.trim().to_string();
    if new_name.is_empty() || new_name == "default" {
        return Err("配置名无效（不能为空或使用默认配置名）。".into());
    }
    if !store.configs.contains_key(old_name) {
        return Err(format!("未知配置：{old_name}"));
    }
    if old_name == new_name {
        // 同名：无需改动
        return Ok(());
    }
    if store.configs.contains_key(&new_name) {
        return Err(format!("配置名已存在：{new_name}"));
    }
    let value = store.configs.remove(old_name).unwrap();
    store.configs.insert(new_name.clone(), value);
    if store.active == old_name {
        store.active = new_name;
    }
    Ok(())
}

fn load_configs_store_checked(path: &std::path::Path) -> Result<ConfigStore, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(ConfigStore::default());
        }
        Err(err) => return Err(format!("读取配置文件失败: {err}")),
    };
    if text.trim().is_empty() {
        return Err("配置文件为空，已拒绝覆盖。".into());
    }
    toml::from_str::<ConfigStore>(&text).map_err(|err| format!("解析配置文件失败: {err}"))
}

/// 批量把命名配置里引用旧版本路径的条目迁移到新路径，返回更新的配置名（排序后）。
fn migrate_configs_in_store(
    store: &mut ConfigStore,
    from_exe_path: &str,
    to_exe_path: &str,
) -> Vec<String> {
    let from_key = path_key(from_exe_path);
    let to = to_exe_path.trim();
    if from_key.is_empty() || to.is_empty() {
        return Vec::new();
    }
    let mut updated = Vec::new();
    for (name, config) in &mut store.configs {
        if path_key(&config.llama_server_path) == from_key {
            config.llama_server_path = to.to_string();
            updated.push(name.clone());
        }
    }
    updated.sort();
    updated
}

#[tauri::command]
async fn migrate_runtime_configs(
    from_exe_path: String,
    to_exe_path: String,
) -> Result<Vec<String>, String> {
    let from_key = path_key(&from_exe_path);
    let to_trimmed = to_exe_path.trim();
    if from_key.is_empty() || to_trimmed.is_empty() {
        return Err("源路径或目标路径不能为空。".into());
    }
    if !std::path::Path::new(to_trimmed).is_file() {
        return Err(format!("找不到目标启动程序：{to_trimmed}"));
    }
    if from_key == path_key(to_trimmed) {
        return Ok(Vec::new());
    }
    let app_data = resolve_app_data()?;
    let path = configs_path(&app_data);
    let _guard = CONFIG_STORE_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut store = load_configs_store_checked(&path)?;
    let updated = migrate_configs_in_store(&mut store, &from_exe_path, to_trimmed);
    if !updated.is_empty() {
        save_store(&path, &store)?;
    }
    Ok(updated)
}

/// 状态轮询的观察目标（纯函数）：本应用拉起的进程还在，就只看它启动时的地址——运行期间
/// 改端口/换配置都改变不了运行中服务的位置，绝不能拿配置地址的探测结果去判它的死活。
/// 没有在管进程时才看配置地址（检测该地址上的外部服务 / 下次启动的目标端口）。
fn watch_target(
    owned_alive: bool,
    started: Option<(&str, u16)>,
    config: (&str, u16),
) -> (String, u16) {
    match (owned_alive, started) {
        (true, Some((host, port))) => (host.to_string(), port),
        _ => (config.0.to_string(), config.1),
    }
}

/// get_status 本轮应写的一条结论日志。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StatusLog {
    /// 不写日志。
    None,
    /// 「llama-server 已停止。」——只属于真正结束的服务。
    Stopped,
    /// 「llama-server 已就绪」——本应用拉起的服务在端口上应答了。
    Ready,
    /// 「检测到外部服务在该地址监听」。
    External,
}

/// 未运行时的落位：进程还活着（模型仍在加载）就保持受管、保留 pid 与启动地址，使 Stop
/// 始终可用、端口就绪后下一轮询即翻转为运行中；否则整体收场。
fn settle_idle(status: &mut ServerStatus, owned_alive: bool) {
    status.running = false;
    status.run_host.clear();
    status.run_port = 0;
    if owned_alive {
        status.managed = true;
    } else {
        status.managed = false;
        status.pid = None;
        status.exe_path.clear();
        status.started_host.clear();
        status.started_port = 0;
    }
}

/// get_status 的状态迁移（纯逻辑，探测已在锁外完成），返回本轮该写的一条结论日志。
///
/// 记账约定：`started_*` 是本应用服务的地址，`run_*` 是「运行中」结论所指的地址，
/// `watch` 是本轮观察目标（见 watch_target，受管进程在世时恒为 started 地址）。
///
/// 「已停止」只在「运行结论所指的那份服务确实没了」时写：观察目标与结论同址且不再应答，
/// 或结论出自本应用的服务而它的进程已死（此时观察目标必然已漂走）。观察目标因改端口/
/// 换配置漂移时，旧结论（尤其外部服务的）静默作废——服务没停，只是我们不再看那个地址。
fn advance_status(
    status: &mut ServerStatus,
    owned_alive: bool,
    watch: (&str, u16),
    listening: bool,
    grace: bool,
) -> StatusLog {
    let run_addr = (status.run_host.as_str(), status.run_port);
    let started_addr = (status.started_host.as_str(), status.started_port);

    if status.running {
        if run_addr != watch {
            // 观察目标漂移（运行期间改了端口/换了配置）。结论地址 = 启动地址 → 是本应用
            // 的服务：受管进程在世时 watch 恒为启动地址，漂了只可能是进程已死，服务确已
            // 结束，如实记「已停止」；外部结论则只是换了个地址看，它并没有停。
            let ours = !status.started_host.is_empty() && run_addr == started_addr;
            settle_idle(status, owned_alive);
            return if ours {
                StatusLog::Stopped
            } else {
                StatusLog::None
            };
        }
        if listening {
            if grace {
                // 停止宽限期：不翻转、不写日志（见 STOP_GRACE 注释），维持现状。
                return StatusLog::None;
            }
            // 持续运行：归属随进程存活校正（进程被外部杀掉后 managed 归零，按外部展示）。
            status.managed = owned_alive;
            if !owned_alive {
                status.pid = None;
                status.exe_path.clear();
                // 进程已不在：started_* 不再描述任何本应用还掌控的服务。不清的话，之后
                // 改端口/换配置的漂移分支会把这份外部结论误当成自己的服务，误写「已停止」。
                status.started_host.clear();
                status.started_port = 0;
            }
            return StatusLog::None;
        }
        // 结论地址不再应答：这份服务确实停了。
        settle_idle(status, owned_alive);
        return StatusLog::Stopped;
    }

    // 未在运行：看本轮观察目标。
    if listening {
        if grace {
            // 停止宽限期里端口还有应答：是自己那条尚未咽气的连接，保持沉默、不翻 running
            // （否则 managed=false + running=true 会渲染出「外部服务」徽章）。
            return StatusLog::None;
        }
        let log = if owned_alive {
            StatusLog::Ready
        } else {
            StatusLog::External
        };
        status.running = true;
        status.run_host = watch.0.to_string();
        status.run_port = watch.1;
        status.managed = owned_alive;
        if !owned_alive {
            status.pid = None;
            status.exe_path.clear();
            // 同上：非本应用在管（进程不在）就整体清掉启动记账，只留外部结论地址。
            status.started_host.clear();
            status.started_port = 0;
        }
        return log;
    }
    settle_idle(status, owned_alive);
    StatusLog::None
}

/// host/port/url 指向「正在跟踪的服务地址」（运行结论的地址，或在管进程的启动地址），
/// 否则指向当前配置地址——即便未运行，预览地址也显示正确目标。
fn align_display(status: &mut ServerStatus, config: &ServerConfig) {
    if status.running && !status.run_host.is_empty() {
        status.host = status.run_host.clone();
        status.port = status.run_port;
    } else if status.managed && !status.started_host.is_empty() {
        status.host = status.started_host.clone();
        status.port = status.started_port;
    } else {
        status.host = config.host.clone();
        status.port = config.port;
    }
    status.url = format!("http://{}:{}", status.host, status.port);
}

/// 停止宽限期的记账地址（纯函数）：服务的启动地址——编辑配置不再改写它；没记账时退回
/// 当前显示地址。宽限窗口必须罩住「真正被停止的那个监听器」，否则停止后旧端口若仍被
/// 自己尚未咽气的连接应答，会被误判成外部服务。
fn stop_grace_addr(status: &ServerStatus) -> (&str, u16) {
    if status.started_host.is_empty() {
        (status.host.as_str(), status.port)
    } else {
        (status.started_host.as_str(), status.started_port)
    }
}

fn running_managed_server_exe_from_status(status: &ServerStatus) -> Option<String> {
    if status.managed && is_process_running(status.pid) && !status.exe_path.trim().is_empty() {
        Some(status.exe_path.clone())
    } else {
        None
    }
}

/// 供 `runtimes::remove_runtime` 查询当前受管服务进程的启动程序路径；未在管或进程已死时返回 None。
pub(crate) async fn running_managed_server_exe(app: &AppHandle) -> Option<String> {
    let state = app.state::<tauri::async_runtime::Mutex<ServerStatus>>();
    let status = state.lock().await;
    running_managed_server_exe_from_status(&status)
}

/// `spawn_blocking` 内不能 await；提交切换前用阻塞锁重新读取运行状态。
pub(crate) fn running_managed_server_exe_blocking(app: &AppHandle) -> Option<String> {
    let state = app.state::<tauri::async_runtime::Mutex<ServerStatus>>();
    let status = state.blocking_lock();
    running_managed_server_exe_from_status(&status)
}

#[tauri::command]
async fn get_status(app: AppHandle, config: ServerConfig) -> Result<ServerStatus, String> {
    let _g = diag::cmd("cmd_get_status");
    let state = app.state::<tauri::async_runtime::Mutex<ServerStatus>>();

    // 观察目标选定 + 探测都放锁外做：probe_health 同步阻塞最长约 2.3s（连接超时 800ms +
    // 读超时 1500ms，端口被「TCP 可连但不回 HTTP」的服务占用时），持锁探测会令 stop/start/
    // open_preview 排队等锁；回环端口未开的常规路径 connect 立即 refused，无感。
    let watch = {
        let status = state.lock().await;
        let owned = status.managed && is_process_running(status.pid);
        let started = (!status.started_host.is_empty())
            .then(|| (status.started_host.as_str(), status.started_port));
        watch_target(owned, started, (&config.host, config.port))
    };
    let listening = matches!(probe_health(&watch.0, watch.1), HealthProbe::Ready);

    let mut status = state.lock().await;

    // 两个独立事实，解耦判断：
    //  - listening：观察目标上是否真有服务在监听（用户关心的「服务在跑吗」）。
    //  - owned_alive：本应用拉起的进程是否仍存活（决定 managed / Stop 是否可用）。
    // 探测与拿锁之间状态可能被 start/stop 修改：按拿锁后的最新值重算；观察目标若已不是
    // 刚才探测的那个，本轮探测结果作废（不迁移状态），下一轮自会用新目标重测。
    let owned_alive = status.managed && is_process_running(status.pid);
    let started = (!status.started_host.is_empty())
        .then(|| (status.started_host.as_str(), status.started_port));
    let watch_now = watch_target(owned_alive, started, (&config.host, config.port));
    if watch_now != watch {
        align_display(&mut status, &config);
        // 探测作废也要同步运行态：start/stop 可能刚改过 status。
        // 先释放 ServerStatus 锁再同步——同步内部会等常驻线程 ack，不能在持锁时阻塞。
        let running = status.running && status.managed;
        let snapshot = status.clone();
        drop(status);
        keep_awake::set_server_running(running);
        return Ok(snapshot);
    }
    // 停止宽限期：本应用刚刚才停止该地址上的服务，进程/OS 还没把端口让出去。此刻
    // owned_alive 必然为 false（受管态已被 stop_server_inner 复位），但不能据此断言是
    // 外部服务——那正是自己那条尚未咽气的连接。
    let in_grace = in_stop_grace(&watch.0, watch.1);
    let grace = !owned_alive && in_grace;
    // 端口确认让出：宽限窗口到此为止（只对本次真正观察到释放的那个地址生效）。
    if !listening && in_grace {
        clear_stop_grace();
    }

    let log = advance_status(
        &mut status,
        owned_alive,
        (watch.0.as_str(), watch.1),
        listening,
        grace,
    );
    match log {
        StatusLog::None => {}
        StatusLog::Stopped => append_log_inner(
            &app,
            ServerLogLine {
                ts: now(),
                level: "warn".into(),
                text: "llama-server 已停止。".into(),
            },
        ),
        StatusLog::Ready => append_log_inner(
            &app,
            ServerLogLine {
                ts: now(),
                level: "info".into(),
                text: format!("llama-server 已就绪 ({}:{})", watch.0, watch.1),
            },
        ),
        StatusLog::External => append_log_inner(
            &app,
            ServerLogLine {
                ts: now(),
                level: "info".into(),
                text: format!("检测到外部服务在该地址监听 ({}:{})", watch.0, watch.1),
            },
        ),
    }
    align_display(&mut status, &config);
    // 只有「本应用拉起的受管服务」才算服务在跑；外部占用端口的不触发跟随服务。
    // 同样先释放 ServerStatus 锁：同步内部可能等常驻线程 ack，持锁阻塞会拖住
    // 其它 get_status / start / stop。
    let running = status.running && status.managed;
    let snapshot = status.clone();
    drop(status);
    keep_awake::set_server_running(running);

    Ok(snapshot)
}

// 构造传给 llama-server 的命令行参数（不含可执行文件名本身）。
// 抽成纯函数：① 前后端共用、单一真源；② 便于单测断言实际命令形态。
// 注意：这些 -m/--host 等是 llama-server 这一外部二进制自身的 CLI 契约，
// 并非本应用的业务配置项，故按该外部工具协议硬编码（与已有权限/默认值分层不冲突）。
fn build_server_args(config: &ServerConfig) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-m".into(),
        config.model.clone(),
        "--host".into(),
        config.host.clone(),
        "--port".into(),
        config.port.to_string(),
        "-c".into(),
        config.ctx_size.to_string(),
    ];

    // 仅当「已启用且未临时禁用」时才写入对应高级参数。
    // enabled = 卡片显示；disabled = 卡片仍显示但本次启动不传。
    let enabled = &config.enabled_advanced_params;
    let disabled: HashSet<&str> = config
        .disabled_advanced_params
        .iter()
        .map(|s| s.as_str())
        .collect();
    let active = |key: &str| enabled.iter().any(|k| k.as_str() == key) && !disabled.contains(key);

    if active("n_predict") {
        args.push("-n".into());
        args.push(config.n_predict.to_string());
    }
    if active("n_gpu_layers") {
        args.push("-ngl".into());
        args.push(config.n_gpu_layers.to_string());
    }
    if active("threads") {
        args.push("-t".into());
        args.push(config.threads.to_string());
    }
    if active("batch_size") {
        args.push("-b".into());
        args.push(config.batch_size.to_string());
    }
    if active("temp") {
        args.push("--temp".into());
        args.push(config.temp.to_string());
    }
    if active("flash_attn") {
        args.push("--flash-attn".into());
        args.push(flash_value(&config.flash_attn).to_string());
    }
    if active("mmap") {
        if config.mmap {
            args.push("--mmap".into());
        } else {
            args.push("--no-mmap".into());
        }
    }
    if active("mlock") && config.mlock {
        args.push("--mlock".into());
    }
    // 结构化高级参数：按注册表声明通用序列化，顺序 = 用户启用顺序（可预测、可单测）。
    // 未在注册表中的键（旧配置残留 / 已废弃参数）静默跳过，不影响启动。
    let structured_disabled: HashSet<&str> = config
        .disabled_structured_params
        .iter()
        .map(|s| s.as_str())
        .collect();
    for key in &config.enabled_structured_params {
        if structured_disabled.contains(key.as_str()) {
            continue;
        }
        let Some(spec) = find_spec(key) else { continue };
        let value = config
            .structured_params
            .get(key)
            .map(|s| s.as_str())
            .unwrap_or(spec.default);
        args.extend(spec.to_args(value));
    }
    // 一键传参写入的自定义参数：仅追加「启用」列表（disabled_extra_args 不传），
    // 确保用户传入的参数与真正启动时一致（含未知 flag 也会进入 llama-server）。
    args.extend(config.extra_args.iter().filter(|a| !a.is_empty()).cloned());
    args
}

#[tauri::command]
async fn start_server(app: AppHandle, config: ServerConfig) -> Result<ServerStatus, String> {
    let server_start_guard = sources::try_begin_server_start()?;
    // 先取锁做前置校验，校验后即释放——避免后续耗时的就绪轮询长期占用状态锁，
    // 否则会阻塞 get_status 的 1.5s 轮询、导致 UI 卡顿。
    // 守卫条件是「受管且进程仍存活」而非「running && managed」：模型加载期间 running
    // 尚为 false、端口也未 bind（端口占用检查拦不住），仅凭 running 会漏掉「加载中
    // 重复点启动」→ spawn 出第二个 llama-server 进程。
    let already_owned_alive = {
        let state = app.state::<tauri::async_runtime::Mutex<ServerStatus>>();
        let status = state.lock().await;
        status.managed && is_process_running(status.pid)
    };
    if already_owned_alive {
        let state = app.state::<tauri::async_runtime::Mutex<ServerStatus>>();
        let status = state.lock().await;
        return Ok(status.clone());
    }

    if config.llama_server_path.trim().is_empty() {
        return Err("请先填写 llama-server.exe 路径。".into());
    }
    if config.model.trim().is_empty() {
        return Err("请先选择模型文件。".into());
    }

    let path = std::path::Path::new(&config.llama_server_path);
    if !path.exists() {
        return Err(format!("找不到 llama-server: {}", config.llama_server_path));
    }
    if !std::path::Path::new(&config.model).exists() {
        return Err(format!("找不到模型文件: {}", config.model));
    }

    let bind_socket = SocketAddr::new(
        IpAddr::from_str(&config.host)
            .unwrap_or_else(|_| IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 1))),
        config.port,
    );
    if is_port_in_use_socket(bind_socket) {
        return Err(format!("端口 {} 已被占用，无法启动服务。", config.port));
    }
    // 仅探测 wildcard 绑定会漏掉「更具体」的占用者：Windows 上允许 0.0.0.0:port 与
    // 127.0.0.1:port 同时 bind 成功（如 Steam 等客户端只占回环地址），此时 llama-server
    // 即便绑定成功，发往 127.0.0.1 的流量也会被具体监听者抢走，服务实际不可达。
    // 故对回环地址补一次探测：被占即拒绝启动，让用户换端口而非静默错绑。
    let loopback_probe = SocketAddr::new(
        IpAddr::V4(std::net::Ipv4Addr::new(127, 0, 0, 1)),
        config.port,
    );
    if loopback_probe != bind_socket && is_port_in_use_socket(loopback_probe) {
        return Err(format!(
            "端口 {} 已被本机其他程序占用（127.0.0.1），无法启动服务。",
            config.port
        ));
    }

    let exe = path.to_owned();
    let args = build_server_args(&config);

    // 用伪终端（PTY）而非管道启动 llama-server：管道下子进程 stdout 会被 CRT 全缓冲
    // （非 TTY 时 glibc/MSVC 默认块缓冲），导致加载阶段的日志/进度攒到进程退出才一次性涌出，
    // 表现为“原生日志不实时”。PTY 让子进程以为自己在写终端 → CRT 改为行缓冲，每遇 \n/\r 立即 flush。
    // 代价：stdout/stderr 在伪终端里合并为单一 master 流（本应用两路都记 level=raw，无语义损失）。
    let pty_system = native_pty_system();
    // 列宽故意拉大（portable-pty 默认 80）：ConPTY 会按此宽度把长行硬折断，且折断点落在
    // 数字内部时续行首字符会重复（实测 "333.33" 被拆成 "333." + ".33"，拼回成 "333..33"），
    // 日志与推理性能解析双双失真。1024 列足以容纳 llama.cpp 的全部日志行；前端 .term-line
    // 为 pre-wrap，超宽行自动软换行，不影响阅读。
    const PTY_COLS: u16 = 1024;
    let pair = pty_system
        .openpty(PtySize {
            rows: 24,
            cols: PTY_COLS,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|err| format!("创建伪终端失败: {err}"))?;
    let mut cmd = CommandBuilder::new(&exe);
    cmd.args(&args);
    // 注：CommandBuilder 无 creation_flags / process_group 方法。
    // - Windows：ConPTY 本身无头，子进程不会弹出控制台窗口，故无需 CREATE_NO_WINDOW。
    // - 非 Windows：portable-pty 在 spawn 时已对子进程 setsid，使其成为进程组 leader，
    //   优雅停止信号 kill(-pid, SIGINT) 仍能覆盖整个组（见 request_graceful_stop）。

    let child = pair
        .slave
        .spawn_command(cmd)
        .map_err(|err| format!("启动 llama-server 失败: {err}"))?;
    // portable-pty 的 Child trait 不暴露 id()，用 process_id() 取子进程 pid。
    let pid = child
        .process_id()
        .ok_or_else(|| "无法获取子进程 pid。".to_string())?;
    // 进程拉起即归本应用管（下方随即建立进程守护与 wait_process 监管），立即记受管态：
    // 模型加载可长达数十秒，若等到 wait_until_ready 之后的收尾块才写 managed，加载期间
    // get_status 报 managed=false → 前端停止按钮置灰、stop_server_inner 拒绝停止，用户
    // 无法中途停止。running 保持 false（端口尚未就绪），就绪后由下方收尾块与 get_status
    // 轮询自然翻转。
    {
        let state = app.state::<tauri::async_runtime::Mutex<ServerStatus>>();
        let mut status = state.lock().await;
        status.running = false;
        status.managed = true;
        status.pid = Some(pid);
        status.exe_path = config.llama_server_path.clone();
        // 记下服务的启动地址：此后运行判定只看它，与编辑中的配置地址解耦。
        status.started_host = config.host.clone();
        status.started_port = config.port;
    }
    drop(server_start_guard);
    // 新进程 = 新的测量窗口：清零推理性能累计（perf.rs）。
    reset_perf(&app);
    // 新进程 = 新的运行日志文件：此后所有日志行（含子进程原样输出）逐行同步落盘，
    // 供开发排障拿到未被面板缓冲裁剪的完整原始输出（LOG_FILES_KEEP 滚动保留）。
    match open_run_log_file() {
        Ok(file) => {
            *app.state::<LogFileState>()
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(file);
        }
        Err(err) => append_log_inner(
            &app,
            ServerLogLine {
                ts: now(),
                level: "warn".into(),
                text: format!("运行日志文件创建失败（不影响服务）：{err}"),
            },
        ),
    }
    // 克隆 master 读端：子进程 stdout+stderr 已合并于此，逐字节实时切行后推给前端。
    let master_reader = pair
        .master
        .try_clone_reader()
        .map_err(|err| format!("克隆伪终端读端失败: {err}"))?;
    // 建立平台级子进程守护：
    // - Windows：Job Object + KILL_ON_JOB_CLOSE，launcher 以任何方式死亡（含崩溃/被强杀/被 OOM）时
    //   内核会据此终结 llama-server 子进程并回收 GPU 显存；这里直接用子进程句柄挂入作业
    //   （见 create_process_guard），进程退出即被内核回收 → KILL_ON_JOB_CLOSE 触发。
    // - 非 Windows：进程组在 spawn 时由 portable-pty 建立（setsid），无崩溃回收语义，
    //   仅供停止时组内发信号。
    let guard = create_process_guard(child.as_ref());
    if !guard.is_active() {
        append_log_inner(
            &app,
            ServerLogLine {
                ts: now(),
                level: "warn".into(),
                text: "未能建立进程守护（环境限制）：launcher 意外崩溃时子进程可能无法自动回收。"
                    .into(),
            },
        );
    }
    // 我们发送给 llama-server 的完整命令行：单独用 level="cmd" 记一条，
    // 供前端"原生"模式把它置顶固定显示（区别于下方透传的 raw 输出）。
    let command_line = format!("{} {}", config.llama_server_path, args.join(" "));
    append_log_inner(
        &app,
        ServerLogLine {
            ts: now(),
            level: "cmd".into(),
            text: format!("$ {}", command_line),
        },
    );

    append_log_inner(
        &app,
        ServerLogLine {
            ts: now(),
            level: "info".into(),
            text: format!(
                "已启动 llama-server，pid={pid}，监听地址={}:{}",
                config.host, config.port
            ),
        },
    );

    // 顺手记进路径历史（失败静默）：用户零操作也能攒出候选，下次换版本直接在输入框里选。
    // 只记路径，不探测版本 —— 见 touch_server_used / touch_model_dir_used。
    touch_server_used(&config.llama_server_path);
    touch_model_dir_used(&config.model_dir);

    // 立即把子进程交给 wait_process 监管：实时消费 stdout/stderr（原生日志透传）、
    // 进程退出时复位状态、回收 GPU。必须在阻塞等待端口就绪之前启动——否则模型加载
    // 期间的输出会堵在 OS 管道、前端“原生”模式看不到实时日志；管道写满时还会反压
    // llama-server 致其加载卡死。wait_process 仅消费输出，直到子进程真正退出才改状态，
    // 故与本段随后的健康探测可安全并发。
    let app_handle = app.clone();
    // 关键：master PTY 的宿主句柄必须随 wait_process 持有到子进程退出为止。
    // start_server 本身会在就绪判定后返回（就绪/加载超时/失败多条路径都可能提前返回），
    // 若把 pair.master 留在本函数栈上，返回即触发 Drop → ClosePseudoConsole → 伪控制台
    // 被销毁，附着其上的 llama-server 会被 Windows 以 STATUS_CONTROL_C_EXIT(0xC000013A)
    // 连带终止——表现为「启动后秒退」。把 master 移入 wait_process 后，其生命周期与
    // 子进程监管严格同域，任何提前返回都不再影响子进程。
    let master_pty = pair.master;
    drop(pair.slave);
    tauri::async_runtime::spawn(async move {
        let _ = wait_process(app_handle, master_pty, master_reader, child, guard).await;
    });

    // 等待服务端口真正就绪（模型加载可能耗时），不持状态锁。
    // 就绪前不应断言 running，否则 UI 会过早显示"运行中"、预览却连不上。
    let ready = wait_until_ready(&config.host, config.port, pid, START_READINESS_TIMEOUT);

    let alive = is_process_running(Some(pid));
    if !ready && !alive {
        // 一次性消费标记（swap 置 0），避免陈旧记录与后续无关的启动误配。
        if LAST_USER_STOP_PID.swap(0, std::sync::atomic::Ordering::SeqCst) == pid {
            // 用户在启动过程中手动停止：状态已由 stop_server_inner/wait_process 复位，
            // 此处不得再走收尾块写 host/port/url 残留；静默成功返回（前端 handleStart
            // 的 Ok 路径无弹窗）。
            append_log_inner(
                &app,
                ServerLogLine {
                    ts: now(),
                    level: "info".into(),
                    text: "启动过程被手动停止，llama-server 已终止。".into(),
                },
            );
            return Ok(ServerStatus::default());
        }
        // 非用户停止 = 进程自行退出（崩溃/参数错误），走下方原有失败路径。
    }
    let final_status = {
        let state = app.state::<tauri::async_runtime::Mutex<ServerStatus>>();
        let mut status = state.lock().await;
        if ready {
            status.running = true;
            status.managed = true;
            status.pid = Some(pid);
            // 「运行中」结论锁定在服务自己的地址上（此后改配置也不得改写它）。
            status.run_host = config.host.clone();
            status.run_port = config.port;
        } else if alive {
            // 超时但进程仍存活（仍在加载大模型）：先记受管态，running 由 get_status 据端口后续修正。
            status.running = false;
            status.managed = true;
            status.pid = Some(pid);
        } else {
            // 进程已退出：交由 wait_process 复位，这里仅确保运行态为 false。
            status.running = false;
        }
        // 与 get_status 同一套显示地址对齐（运行结论地址 → 启动地址 → 配置地址），单点收口。
        align_display(&mut status, &config);
        status.clone()
    };

    // 与 get_status 同一判据：只有「受管且已就绪」才算服务在跑。慢加载分支里
    // running 仍为 false，若这里直接传 true，下一轮轮询会立刻改回 false，
    // 造成 guard 被反复创建/销毁。
    keep_awake::set_server_running(final_status.running && final_status.managed);

    if ready {
        Ok(final_status)
    } else if alive {
        // 慢加载不是失败：状态已记受管（running=false、managed=true、pid），此处静默返回
        // Ok 后由 get_status 的 1.5s 轮询接管监控——端口就绪自动翻转为运行中，期间停止
        // 按钮可用。等待上限只是结束阻塞、把监控交回轮询，不代表启动失败。
        append_log_inner(
            &app,
            ServerLogLine {
                ts: now(),
                level: "info".into(),
                text: "模型加载耗时较长（超过 90 秒），已转入后台监控，就绪后状态自动更新。".into(),
            },
        );
        Ok(final_status)
    } else {
        Err("启动失败：llama-server 进程已退出，请检查模型路径与启动参数（详见日志）。".into())
    }
}

#[tauri::command]
async fn stop_server(app: AppHandle) -> Result<(), String> {
    stop_server_inner(&app).await
}

#[tauri::command]
async fn open_preview(app: AppHandle) -> Result<(), String> {
    let state = app.state::<tauri::async_runtime::Mutex<ServerStatus>>();
    let status = state.lock().await.clone();

    if !status.running {
        return Err("服务未运行，请先启动 llama-server。".into());
    }

    let target = status.url();
    app.opener()
        .open_url(target, None::<&str>)
        .map_err(|err| format!("打开预览失败: {err}"))?;
    Ok(())
}

// 用系统文件管理器打开指定路径（供「模型目录」字段的「打开」按钮调用）。
// 空路径或不存在时返回错误；前端按钮在路径为空时已禁用，此处为兜底校验。
// 复用已注册的 tauri-plugin-opener（与 open_preview 同源），不引入新依赖。
#[tauri::command]
async fn open_path(app: AppHandle, path: String) -> Result<(), String> {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return Err("路径为空，无法打开。".into());
    }
    if !std::path::Path::new(trimmed).exists() {
        return Err("路径不存在，无法打开。".into());
    }
    app.opener()
        .open_path(trimmed, None::<&str>)
        .map_err(|err| format!("打开路径失败: {err}"))?;
    Ok(())
}

// 用系统文件管理器打开运行日志目录（落盘说明见 append_log_inner 上方）。
// 目录不存在 = 从未成功启动过服务，明确报错而不是打开一个空目录。
#[tauri::command]
async fn open_logs_dir(app: AppHandle) -> Result<(), String> {
    let dir = resolve_app_data()?.join("logs");
    if !dir.exists() {
        return Err("还没有运行日志：成功启动一次服务后，这里才会有日志文件。".into());
    }
    app.opener()
        .open_path(dir.to_string_lossy().as_ref(), None::<&str>)
        .map_err(|err| format!("打开日志目录失败: {err}"))?;
    Ok(())
}

#[tauri::command]
async fn read_logs(app: AppHandle) -> Result<Vec<ServerLogLine>, String> {
    let _g = diag::cmd("cmd_read_logs");
    let state = app.state::<std::sync::Mutex<Vec<ServerLogLine>>>();
    let logs = state.lock().unwrap_or_else(|e| e.into_inner()).clone();
    Ok(logs)
}

#[tauri::command]
async fn clear_logs(app: AppHandle) -> Result<(), String> {
    {
        let state = app.state::<std::sync::Mutex<Vec<ServerLogLine>>>();
        state.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }
    // 通知前端清空（含置顶命令行），保持前后端一致。
    let _ = app.emit("log://clear", ());
    Ok(())
}

// 供前端实时判断"模型路径指向的文件是否还存在"（用户曾选过、后来被移走/删除），
// 返回 false 表示文件不存在。空路径直接判缺省文件，不信赖其存在性。
// 同步命令：仅做一次 stat，不涉及 I/O 阻塞或子进程，由 Tauri 在 worker 线程执行。
#[tauri::command]
fn file_exists(path: String) -> bool {
    !path.trim().is_empty() && std::path::Path::new(&path).exists()
}

// 同步命令：返回文件字节大小；路径为空或文件不存在时返回 None。
// 前端用于在当前模型行后展示模型大小（GB）。
#[tauri::command]
fn file_size(path: String) -> Option<u64> {
    if path.trim().is_empty() {
        return None;
    }
    std::fs::metadata(&path).ok().map(|m| m.len())
}

// 列出指定目录下的所有 .gguf 模型（仅返回文件名，不返回绝对路径，
// 前端下拉框只展示模型名）。目录为空或不存在时返回空列表。
// 读取目录属于后端职责（前端严守分层，不直接读文件系统）。
#[tauri::command]
fn list_models(dir: String) -> Result<Vec<String>, String> {
    let path = std::path::Path::new(&dir);
    if dir.trim().is_empty() || !path.is_dir() {
        return Ok(Vec::new());
    }
    let entries = std::fs::read_dir(path).map_err(|err| format!("读取模型目录失败: {err}"))?;
    let mut models: Vec<String> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let is_gguf = p
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| e.eq_ignore_ascii_case("gguf"))
            .unwrap_or(false);
        if is_gguf {
            if let Some(name) = p.file_name().and_then(|n| n.to_str()) {
                models.push(name.to_string());
            }
        }
    }
    models.sort();
    Ok(models)
}

async fn stop_server_inner(app: &AppHandle) -> Result<(), String> {
    let state = app.state::<tauri::async_runtime::Mutex<ServerStatus>>();
    let mut status = state.lock().await;
    if !status.managed {
        return Err(
            "当前运行的服务不是由本应用启动的（外部服务），无法在此停止，请手动停止。".into(),
        );
    }
    let pid = status.pid;
    // 先记账再清状态：窗口依据的是停止目标地址（见 stop_grace_addr），而下一行的复位
    // 会把这些一并清空。
    let (grace_host, grace_port) = stop_grace_addr(&status);
    begin_stop_grace(grace_host, grace_port);
    *status = ServerStatus::default();
    drop(status);
    keep_awake::set_server_running(false);

    if let Some(pid) = pid {
        // 记下「这次停止是用户手动发起」：若此刻正处于某次 start_server 的启动等待期，
        // 该标记让它把随后的进程退出判为用户停止（静默收场）而非启动失败（报错）。
        LAST_USER_STOP_PID.store(pid, std::sync::atomic::Ordering::SeqCst);
        // 先礼貌请求 llama-server 走自带的干净卸载路径：它注册了信号处理器（Windows 控制台处理器
        // / POSIX SIGINT），收到后会在退出前卸载 GPU 模型（与你手动关终端时行为一致）。
        // 平台守护仍是兜底——若它不响应，下面的强制终止（Windows 还有 launcher 崩溃时的
        // KILL_ON_JOB_CLOSE）会保证进程必死、GPU 必回收。
        request_graceful_stop(pid);
        // 给子进程一点时间自行退出；超时仍未退出再强制终止，避免 stop 卡住。
        std::thread::sleep(std::time::Duration::from_millis(1500));
        if is_process_running(Some(pid)) {
            terminate_process(pid);
        }
        append_log_inner(
            app,
            ServerLogLine {
                ts: now(),
                level: "info".into(),
                text: format!("已请求停止 llama-server，pid={pid}。"),
            },
        );
    }
    Ok(())
}

// 把子进程某一输出流（stdout/stderr）实时切成一行行发到 channel。
// 关键点（为什么不能用 lines()/read_line）：
//   1. lines()/read_line 只在 \n 处返回，会一直阻塞攒着——llama-server 加载模型时
//      用 \r 原地刷新进度条/百分比（一整段都没有 \n），于是这段输出会被攒到进程结束
//      才一次性吐出，表现为"原生日志不实时"。
//   2. lines() 还会丢弃行尾 \r。
// 因此这里逐字节读，遇到 \r 或 \n 都立即切一行 flush（进度每刷新一次就成一行、实时透传）；
// \r\n 视为一次换行（不产生多余空行）；行内容不做任何 trim，空行也保留，实现真正"透传"。
fn pump_reader(reader: impl std::io::Read, tx: std::sync::mpsc::Sender<String>) {
    let mut reader = std::io::BufReader::new(reader);
    let mut buf: Vec<u8> = Vec::new();
    let mut one = [0u8; 1];
    let mut last_cr = false;
    loop {
        match reader.read(&mut one) {
            Ok(0) | Err(_) => {
                // EOF：flush 末尾未以换行结尾的残余内容。
                if !buf.is_empty() {
                    let _ = tx.send(strip_ansi(&String::from_utf8_lossy(&buf)));
                }
                break;
            }
            Ok(_) => match one[0] {
                b'\r' => {
                    let line = strip_ansi(&String::from_utf8_lossy(&buf));
                    buf.clear();
                    last_cr = true;
                    if tx.send(line).is_err() {
                        break;
                    }
                }
                b'\n' => {
                    // \r\n：\r 处已 flush，跳过随后的 \n，避免多出一条空行。
                    if last_cr {
                        last_cr = false;
                    } else {
                        let line = strip_ansi(&String::from_utf8_lossy(&buf));
                        buf.clear();
                        if tx.send(line).is_err() {
                            break;
                        }
                    }
                }
                b => {
                    last_cr = false;
                    buf.push(b);
                }
            },
        }
    }
}

/// 去除 ANSI 转义序列（CSI \e[..m 着色、\e[..H 光标定位、OSC \e].. 等），仅保留可见文本。
/// 伪终端下子进程（llama.cpp）可能输出着色/光标控制码，日志面板无法渲染，去掉更干净；
/// 不改动任何可见字符内容。ANSI 引导符(0x1b)与参数均为 ASCII(<0x80)，不会出现在 UTF-8
/// 多字节序列内部，故按字节扫描安全。
fn strip_ansi(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            if i + 1 < bytes.len() {
                match bytes[i + 1] {
                    b'[' => {
                        // CSI：跳到终字节（0x40–0x7E），连同终字节一起跳过。
                        i += 2;
                        while i < bytes.len() && !(bytes[i] >= 0x40 && bytes[i] <= 0x7e) {
                            i += 1;
                        }
                        if i < bytes.len() {
                            i += 1;
                        }
                        continue;
                    }
                    b']' => {
                        // OSC：跳到 BEL(0x07) 或 ST(\e\\)，连同终止符一起跳过。
                        i += 2;
                        while i < bytes.len() && bytes[i] != 0x07 {
                            if bytes[i] == 0x1b && i + 1 < bytes.len() && bytes[i + 1] == b'\\' {
                                i += 2;
                                break;
                            }
                            i += 1;
                        }
                        if i < bytes.len() {
                            i += 1;
                        }
                        continue;
                    }
                    _ => {
                        // 其它两字符序列（如 \eC）：跳过引导符与下一字符。
                        i += 2;
                        continue;
                    }
                }
            } else {
                i += 1;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

async fn wait_process(
    app: AppHandle,
    // master PTY 宿主句柄：仅用于保活。Drop 它会 ClosePseudoConsole 并连带终止子进程
    // （见 start_server 内注释），故必须与 child 同生死：持有至本函数结束（此时子进程
    // 已 wait() 返回，安全关闭）。
    _master_pty: Box<dyn portable_pty::MasterPty + Send>,
    master: Box<dyn std::io::Read + Send>,
    mut child: Box<dyn portable_pty::Child + Send + Sync>,
    _guard: ProcessGuard,
) {
    // 读取子进程输出：PTY 下 stdout/stderr 已合并为单一 master 流，
    // 避免管道缓冲写满导致服务端阻塞/死锁，同时把 llama-server 的真实输出
    // （含 \r 进度、空行、首尾空格）原样送进日志面板。
    let (tx, rx) = std::sync::mpsc::channel::<String>();

    // 消费线程：一收到一行就立即写盘 + emit（实时透传）。
    // 关键点：用独立的 std 线程（而非 async 任务）承载消费；child.wait()
    // 也放到另一个 std 线程上。这样无论 async 运行时是单线程还是多线程，
    // 消费都不会被 child.wait() 阻塞，真正实时；彻底杜绝“运行中无日志、
    // 停止后涌入一批”的现象。
    let app_rx = app.clone();
    let consumer = std::thread::spawn(move || {
        while let Ok(text) = rx.recv() {
            // 命中 llama-server 的 timings 行则累计推理性能并推送快照（perf.rs）。
            record_log_line(&app_rx, &text);
            // 原生日志：子进程输出逐行原样记一条（level=raw），不做任何级别加工，
            // 前端“原生”模式即完整日志，会原样展示这一行（含可能的着色转义/进度刷新）。
            // 只记一次，避免与结构化级别重复刷屏。
            append_log_inner(
                &app_rx,
                ServerLogLine {
                    ts: now(),
                    level: "raw".into(),
                    text,
                },
            );
        }
    });

    let mut readers = Vec::new();
    // 伪终端下 stdout/stderr 合并为单一 master 流，单 reader 即可。
    {
        let tx = tx.clone();
        readers.push(std::thread::spawn(move || {
            pump_reader(master, tx);
        }));
    }
    // 丢弃主发送端：仅剩 pump 线程持有的 tx；EOF 后自动 drop，
    // 届时 channel 关闭、consumer 的 rx.recv() 返回 Err 自然退出。
    drop(tx);

    // child.wait() 是阻塞调用：放到独立 std 线程，避免占用 async worker、
    // 也避免饿死上面的消费线程。该线程同时负责 join 两个读取线程。
    let waiter = std::thread::spawn(move || {
        let exit = child.wait();
        for handle in readers {
            let _ = handle.join();
        }
        exit
    });
    let exit = waiter
        .join()
        .unwrap_or_else(|_| Err(std::io::Error::other("waiter thread panicked")));

    // 等消费线程把缓冲区里最后几行也写完，保证"已退出"状态行出现在所有输出之后。
    let _ = consumer.join();

    match exit {
        Ok(status) => {
            append_log_inner(
                &app,
                ServerLogLine {
                    ts: now(),
                    level: if status.success() {
                        "info".into()
                    } else {
                        "error".into()
                    },
                    text: format!("llama-server 已退出，status={status}"),
                },
            );
        }
        Err(err) => {
            append_log_inner(
                &app,
                ServerLogLine {
                    ts: now(),
                    level: "error".into(),
                    text: format!("读取 llama-server 退出状态失败: {err}"),
                },
            );
        }
    }
    // 运行日志文件收尾：最后的退出日志已写入，关闭句柄（下次启动换新文件）。
    if let Some(state) = app.try_state::<LogFileState>() {
        *state.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
    // 进程已退出：推理性能累计窗口随进程终结（清零并推空快照，前端隐藏区块）。
    reset_perf(&app);
    let state = app.state::<tauri::async_runtime::Mutex<ServerStatus>>();
    let mut status = state.lock().await;
    *status = ServerStatus::default();
}

// ── 运行日志落盘（排障用）────────────────────────────────────────────
// 每次成功拉起 llama-server 新建一个日志文件（%APPDATA%/OhMyLlama/logs/），此后所有经过
// append_log_inner 的行逐行追加写入并 flush——文件内容即日志面板的完整正文，未被 5000 行
// 缓冲裁剪。文件按服务进程一次一换，滚动保留最近 LOG_FILES_KEEP 份。「清空日志」只清面板
// 缓冲，不动文件。写盘失败静默跳过（不影响服务与面板）。
const LOG_FILES_KEEP: usize = 20;

type LogFileState = std::sync::Mutex<Option<std::fs::File>>;

/// 新建本次运行的日志文件；同时把目录里超量的旧文件清掉（文件名含时间戳，按名排序即按时间）。
fn open_run_log_file() -> Result<std::fs::File, String> {
    let dir = resolve_app_data()?.join("logs");
    std::fs::create_dir_all(&dir).map_err(|err| format!("创建日志目录失败: {err}"))?;
    prune_log_files(&dir, LOG_FILES_KEEP);
    let stamp = chrono::Local::now().format("%Y%m%d_%H%M%S");
    let path = dir.join(format!("llama-server_{stamp}.log"));
    std::fs::File::create(&path).map_err(|err| format!("创建日志文件失败: {err}"))
}

/// 目录内只保留最新 keep 个 .log 文件，其余删除（删除失败忽略，下次启动再清）。
fn prune_log_files(dir: &std::path::Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<std::path::PathBuf> = entries
        .filter_map(|entry| entry.ok().map(|e| e.path()))
        .filter(|path| path.extension().map(|ext| ext == "log").unwrap_or(false))
        .collect();
    if files.len() <= keep {
        return;
    }
    files.sort();
    for path in &files[..files.len() - keep] {
        let _ = std::fs::remove_file(path);
    }
}

/// 把一行日志正文追加写入运行日志文件（无活动文件或写失败时静默跳过）。
fn write_log_file(app: &AppHandle, text: &str) {
    let _g = diag::cmd("log_file_write");
    if let Some(state) = app.try_state::<LogFileState>() {
        let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(file) = guard.as_mut() {
            let _ = file.write_all(text.as_bytes());
            let _ = file.write_all(b"\n");
            let _ = file.flush();
        }
    }
}

fn append_log_inner(app: &AppHandle, line: ServerLogLine) {
    // 先落盘再入内存缓冲：两路内容一致，文件始终是面板正文的完整版。
    write_log_file(app, &line.text);
    {
        let state = app.state::<std::sync::Mutex<Vec<ServerLogLine>>>();
        let mut logs = state.lock().unwrap_or_else(|e| e.into_inner());
        logs.push(line.clone());
        // 缓冲上限调大：原生模式下用户希望看到完整输出。5000 足以覆盖典型模型加载+推理会话。
        // 注意：命令行(level=cmd)前端单独保存并置顶，不依赖此缓冲，故不会因滚动被挤掉。
        if logs.len() > 5000 {
            logs.remove(0);
        }
    }

    // 实时推送：每产生一行立即 emit 给前端，前端 listen 增量追加（取代轮询，做到实时）。
    let _ = app.emit("log://line", line);
}

fn parse_config_value(text: &str) -> Result<ServerConfig, String> {
    let mut config: ServerConfig =
        toml::from_str(text).map_err(|err| format!("转换配置失败: {err}"))?;
    config.llama_server_path = config.llama_server_path.trim().to_string();
    config.model_dir = config.model_dir.trim().to_string();
    // 旧配置可能只存了完整模型路径、没有 model_dir：从 model 的父目录推导，
    // 保证前端下拉框能定位到正确的模型目录。
    if config.model_dir.is_empty() && !config.model.trim().is_empty() {
        if let Some(parent) = std::path::Path::new(&config.model).parent() {
            config.model_dir = parent.to_string_lossy().to_string();
        }
    }
    Ok(config)
}

// 仅测试使用（tests 模块内断言序列化往返），标 cfg(test) 避免 lib 目标编译出死代码。
#[cfg(test)]
fn serialize_config_value(config: &ServerConfig) -> Result<String, String> {
    let mut text = toml::to_string(config).map_err(|err| format!("序列化配置失败: {err}"))?;
    if !text.ends_with('\n') {
        text.push('\n');
    }
    Ok(text)
}

fn resolve_config_path() -> Result<std::path::PathBuf, String> {
    let app_data = env::var("APPDATA")
        .or_else(|_| env::var("LOCALAPPDATA"))
        .map_err(|_| "无法定位应用数据目录。".to_string())?;
    Ok(std::path::Path::new(&app_data)
        .join("OhMyLlama")
        .join("llama-config.toml"))
}

// 日志行时间戳：用本地时区而非 UTC——此前用 Utc::now() 让东八区用户看到的日志时间比
// 墙钟慢 8 小时（15:16 实为 23:16）。chrono 的 clock 特性已启用，Local 直接可用。
fn now() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

fn is_port_in_use_socket(socket: SocketAddr) -> bool {
    TcpListener::bind(socket).is_err()
}

// 服务就绪探测结果：
// - Unreachable：连不上，或连上后未回传任何 HTTP 响应（端口已 bind 但服务尚未真正提供 HTTP）。
// - Loading：返回 503（llama.cpp 模型仍在加载中）。
// - Ready：返回 200（模型已加载、可对外服务）；或返回其它 HTTP 状态（含旧版无 /health 路由的 404，
//   说明 HTTP 服务已起来、只是该路径不存在，同样视为可服务）。
#[derive(Debug)]
enum HealthProbe {
    Unreachable,
    Loading,
    Ready,
}

// 真正探测「服务是否已就绪、能对外提供 HTTP 推理服务」。
// 仅判断 TCP 端口已 bind 不足以说明服务可用：某些 llama.cpp 构建会先 bind 端口、后加载模型，
// 此时 TCP connect 成功但 HTTP 请求会挂起或返回 503「模型加载中」，UI 却已误显示「运行中」。
// llama.cpp 提供始终开启的 GET /health：模型加载中返回 503、加载完成返回 200 {"status":"ok"}。
// 据此判定就绪最可靠，也与生态标准做法（curl /health 做 readiness probe）一致。
// 纯标准库实现（TcpStream + 手写最小 HTTP 请求/响应解析），无需新增 crate；
// 回环/0.0.0.0 统一归一到 127.0.0.1 连接（llama-server 以 0.0.0.0 监听时回环地址同样可达）。
fn probe_health(host: &str, port: u16) -> HealthProbe {
    let host_lc = host.trim().to_lowercase();
    let connect_host = match host_lc.as_str() {
        "" | "127.0.0.1" | "localhost" | "0.0.0.0" => "127.0.0.1",
        other => other,
    };
    let Ok(addr) = format!("{connect_host}:{port}").parse::<SocketAddr>() else {
        return HealthProbe::Unreachable;
    };
    // 连接超时偏短：端口未开时系统通常立即返回 refused（不会真等满）；仅被静默丢弃时才用到上限。
    let mut stream = match TcpStream::connect_timeout(&addr, Duration::from_millis(800)) {
        Ok(s) => s,
        Err(_) => return HealthProbe::Unreachable,
    };
    // 主动发一个最小化 HTTP/1.1 GET /health，逼服务回传状态行（而非仅完成 TCP 握手就误判为就绪）。
    let request = format!(
        "GET /health HTTP/1.1\r\nHost: {connect_host}:{port}\r\nConnection: close\r\nAccept: */*\r\n\r\n"
    );
    if stream.write_all(request.as_bytes()).is_err() {
        return HealthProbe::Unreachable;
    }
    // 读超时：等待服务回传状态行；模型加载中/未就绪时连接会被接受但迟迟不响应 → 超时即视为未就绪。
    if stream
        .set_read_timeout(Some(Duration::from_millis(1500)))
        .is_err()
    {
        return HealthProbe::Unreachable;
    }
    let mut response = Vec::with_capacity(128);
    let mut buf = [0u8; 256];
    loop {
        match stream.read(&mut buf) {
            Ok(0) => break, // 对端关闭且未回传任何内容：bind 了但还没服务
            Ok(n) => {
                response.extend_from_slice(&buf[..n]);
                // 状态行以 CRLF 结束，读到即足够判定，无需读完 body。
                if response.windows(2).any(|w| w == b"\r\n") {
                    break;
                }
                if response.len() >= 1024 {
                    break;
                }
            }
            Err(_) => break, // 读超时 / 异常：连上了但不回 HTTP → 未就绪
        }
    }
    parse_health_status(&response)
}

// 从 HTTP 响应首部解析状态码并映射为就绪语义：
// 200（模型已加载，可服务）或 503 之外的任何 HTTP 状态（含旧版无 /health 路由的 404）= 就绪；
// 503 = 模型仍在加载中；无法解析出 HTTP 状态行（连上但不回 HTTP）= 未就绪。
fn parse_health_status(resp: &[u8]) -> HealthProbe {
    match parse_http_status_code(resp) {
        Some(200) => HealthProbe::Ready,
        Some(503) => HealthProbe::Loading,
        Some(_) => HealthProbe::Ready,
        None => HealthProbe::Unreachable,
    }
}

// 从形如 "HTTP/1.1 200 OK\r\n..." 的响应首部提取三位状态码。
fn parse_http_status_code(resp: &[u8]) -> Option<u16> {
    let s = std::str::from_utf8(resp).ok()?;
    let mut it = s.split_whitespace();
    let _version = it.next()?; // "HTTP/1.1"
    it.next()?.parse::<u16>().ok()
}

// start_server 阻塞等待启动明确结果（就绪 / 进程退出）的上限：模型加载可能耗时数秒到数分钟。
// 超时且进程存活 → 静默转后台监控（get_status 轮询接管，就绪自动翻转 running）；窗口内
// 进程退出仍判启动失败。非持锁等待。
const START_READINESS_TIMEOUT: Duration = Duration::from_secs(90);

// 轮询就绪直到 GET /health 返回 200；期间若进程已退出则立即返回 false，超时同样返回 false，
// 是否判定失败由调用方结合进程存活判定（存活=转后台监控，退出=启动失败或用户手动停止）。
// 阻塞式（std::thread::sleep）：仅在 start_server 这一个一次性命令任务内调用，
// 不持状态锁，不会阻塞 get_status 的 1.5s 轮询；多工作线程运行时也不影响其它命令。
fn wait_until_ready(host: &str, port: u16, pid: u32, timeout: Duration) -> bool {
    let start = std::time::Instant::now();
    loop {
        match probe_health(host, port) {
            HealthProbe::Ready => return true,
            // 503（加载中）或连不上（尚未 bind）：都继续等，直到进程退出或超时。
            HealthProbe::Loading | HealthProbe::Unreachable => {}
        }
        if !is_process_running(Some(pid)) {
            // 进程已退出：启动失败（参数/模型错误等），等待 wait_process 复位状态。
            return false;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}

/// 最近一次「用户手动停止」的 pid（0 = 无）：stop_server_inner 写入、start_server 消费。
/// 用于区分启动等待期内进程退出的两种成因：用户中途手动停止（应静默成功，不弹
/// 「启动失败」）与自行崩溃（照常报错）。pid 比对 + swap(0) 一次性消费，避免陈旧
/// 记录与后续无关的启动误配。
static LAST_USER_STOP_PID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// 一次「用户已请求停止、但服务还没真正让出端口」的宽限窗口。
///
/// 为什么需要它（bug 根因）：stop_server_inner 在发出终止请求的同一时刻就把受管状态抹掉
/// （managed=false / pid=None），而 llama-server 真正消失还要走完「礼貌请求 + 1.5s 等待 +
/// 强制终止 + 内核拆除监听套接字」（Windows 下 CTRL_C_EVENT 对非进程组 leader 无效，几乎必然
/// 走满这段）。这段窗口里任何一次 get_status 都会看到「端口仍在应答 + 我不认识它」，于是把
/// 本应用自己的服务错记成「外部服务」——表现就是点一次停止必多一条那样的日志。
///
/// 故在此记下停止目标地址与时刻：get_status 在窗口期内对该地址的应答保持沉默——不写结论性
/// 日志，也不翻转 running（否则前端会把 managed=false 的运行态渲染成「外部服务」徽章）。
/// 纯后端内部状态，不影响 IPC 契约（ServerStatus / src/types.ts 均不变）。
struct StopGrace {
    host: String,
    port: u16,
    at: std::time::Instant,
}

/// 宽限期时长：覆盖 stop 全链路（1.5s 礼貌等待 + 强制终止 + 套接字回收）并留足余量。
/// 超时后判定回归常态——若那时端口仍在应答，说明确实是外部/残留服务，理应如实提示。
const STOP_GRACE_PERIOD: Duration = Duration::from_secs(10);

static STOP_GRACE: LazyLock<std::sync::Mutex<Option<StopGrace>>> =
    LazyLock::new(|| std::sync::Mutex::new(None));

/// 窗口是否仍有效（抽成纯函数便于单测；不触碰全局静态）：地址相同且未过期。
fn stop_grace_hit(
    window: Option<&StopGrace>,
    host: &str,
    port: u16,
    now: std::time::Instant,
) -> bool {
    match window {
        Some(g) => {
            g.host == host
                && g.port == port
                && now.saturating_duration_since(g.at) <= STOP_GRACE_PERIOD
        }
        None => false,
    }
}

/// 记下一次用户发起的停止（同一时刻只会有一个待停止目标，故直接覆盖旧窗口）。
fn begin_stop_grace(host: &str, port: u16) {
    let mut slot = STOP_GRACE.lock().unwrap_or_else(|e| e.into_inner());
    *slot = Some(StopGrace {
        host: host.to_string(),
        port,
        at: std::time::Instant::now(),
    });
}

/// 该地址是否正处于停止宽限期内。
fn in_stop_grace(host: &str, port: u16) -> bool {
    let slot = STOP_GRACE.lock().unwrap_or_else(|e| e.into_inner());
    stop_grace_hit(slot.as_ref(), host, port, std::time::Instant::now())
}

/// 结束窗口（新进程接手 / 端口已确认释放）：外部服务判定回归常态。
fn clear_stop_grace() {
    let mut slot = STOP_GRACE.lock().unwrap_or_else(|e| e.into_inner());
    *slot = None;
}

/// 跨调用复用的 System 实例（sysinfo 推荐常驻并增量刷新）：探测只做单进程定点刷新，
/// 避免每次调用 new_all() 全量枚举整机进程表（受管期间每 1.5s、启动等待期每 500ms 各一次）。
/// 与 metrics.rs 的 SYSTEM 分离：那边按 CPU/内存语义刷新，互不干扰。
static PROCESS_PROBE_SYS: LazyLock<std::sync::Mutex<System>> =
    LazyLock::new(|| std::sync::Mutex::new(System::new()));

pub(crate) fn is_process_running(pid: Option<u32>) -> bool {
    let Some(pid) = pid else {
        return false;
    };
    if pid == 0 {
        return false;
    }
    let pid = sysinfo::Pid::from(pid as usize);
    // 持锁路径无 panic 风险，中毒分支仅为防御：取出内部值继续用。
    let mut sys = PROCESS_PROBE_SYS.lock().unwrap_or_else(|e| e.into_inner());
    // refresh_process 返回该 pid 是否存在：进程已退出则为 false，与原语义一致。
    sys.refresh_process(pid)
}

fn terminate_process(pid: u32) {
    if pid == 0 {
        return;
    }
    let sys = System::new_all();
    if let Some(process) = sys.process(sysinfo::Pid::from(pid as usize)) {
        let _ = process.kill();
        return;
    }
    #[cfg(windows)]
    {
        if let Ok(child) = std::process::Command::new("taskkill")
            .args(["/f", "/pid", &pid.to_string()])
            .creation_flags(0x08000000)
            .status()
        {
            if !child.success() {
                let _ = std::process::Command::new("powershell")
                    .args([
                        "-NoProfile",
                        "-Command",
                        &format!("Stop-Process -Id {pid} -Force"),
                    ])
                    .creation_flags(0x08000000)
                    .status();
            }
        }
    }
    #[cfg(not(windows))]
    {
        // POSIX 兜底：向进程组发 SIGKILL（组组长即 llama-server，可一并终结其衍生进程）。
        // 若进程组已不存在（如子进程退出后），errno 为 ESRCH，忽略即可。
        unsafe {
            let _ = libc::kill(-(pid as i32), libc::SIGKILL);
        }
    }
}

/// 平台级子进程守护的统一定义（随 child 交给 wait_process 持有，直到子进程退出）：
/// - Windows：持有 Job Object 句柄（见 JobHandle），launcher 崩溃/退出时内核回收子进程；
/// - 非 Windows：进程组已在 spawn 时建立（见 start_server 的 process_group(0)），
///   无需持有额外状态，空结构体仅作类型占位（保持调用侧签名一致）。
#[cfg(windows)]
struct ProcessGuard {
    job: Option<JobHandle>,
}

#[cfg(not(windows))]
struct ProcessGuard;

#[cfg(windows)]
impl ProcessGuard {
    /// Job Object 守护是否挂载成功（为 None 时见 create_kill_on_close_job 的环境限制说明）。
    fn is_active(&self) -> bool {
        self.job.is_some()
    }
}

#[cfg(not(windows))]
impl ProcessGuard {
    /// 进程组在 spawn 时已建立（spawn 成功即 setpgid 生效），恒为 true。
    fn is_active(&self) -> bool {
        true
    }
}

/// 为刚拉起的 llama-server 建立平台级守护：
/// - Windows：Job Object + KILL_ON_JOB_CLOSE，失败时不阻断启动，仅降级为优雅退出信号；
/// - 非 Windows：进程组在 spawn 时已建立，恒为 active。
fn create_process_guard(child: &(dyn portable_pty::Child + Send + Sync)) -> ProcessGuard {
    #[cfg(windows)]
    {
        ProcessGuard {
            job: create_kill_on_close_job(child),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = child;
        ProcessGuard
    }
}

/// 持有 Job Object 句柄；drop 时关闭句柄。（仅 Windows）
/// 与 KILL_ON_JOB_CLOSE 配合：当最后一个句柄关闭（含 launcher 进程崩溃/被强杀导致句柄被内核回收）时，
/// Windows 会终结仍在作业中的 llama-server 子进程，从而回收其占用的 GPU 显存。
/// 用 usize 存裸句柄以保证跨线程/跨 await 的 Send 性（裸指针本身不 Send）。
#[cfg(windows)]
struct JobHandle(usize);

#[cfg(windows)]
impl Drop for JobHandle {
    fn drop(&mut self) {
        if self.0 != 0 {
            unsafe {
                let _ = CloseHandle(self.0 as HANDLE);
            }
        }
    }
}

/// 为刚拉起的 llama-server 子进程建立 Job Object 并设 KILL_ON_JOB_CLOSE 兜底守护。（仅 Windows）
/// 返回 Some 表示已挂上；返回 None 表示当前环境不允许（例如 launcher 自身已被包在另一个
/// 禁止嵌套作业的作业里），此时降级为仅走优雅退出信号，不阻断启动。
#[cfg(windows)]
fn create_kill_on_close_job(child: &(dyn portable_pty::Child + Send + Sync)) -> Option<JobHandle> {
    unsafe {
        let job = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if job.is_null() {
            return None;
        }
        let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let set_ok = SetInformationJobObject(
            job,
            JobObjectExtendedLimitInformation,
            &info as *const _ as *const std::ffi::c_void,
            std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) != 0;
        if !set_ok {
            let _ = CloseHandle(job);
            return None;
        }
        // 直接取子进程句柄挂入 Job Object（portable-pty 的 Child::as_raw_handle，Windows 专属）。
        // 句柄生命周期由仍存活的子进程保证，挂入后 Job Object 已按 pid 持有引用。
        let handle = match child.as_raw_handle() {
            Some(h) => h as HANDLE,
            None => {
                let _ = CloseHandle(job);
                return None;
            }
        };
        let assign_ok = AssignProcessToJobObject(job, handle) != 0;
        if !assign_ok {
            let _ = CloseHandle(job);
            return None;
        }
        Some(JobHandle(job as usize))
    }
}

/// 礼貌请求 llama-server 走自带清理路径（退出前卸载 GPU 模型）：
/// - Windows：向以 pid 为根的控制台进程组发送 CTRL_C_EVENT。launcher 是 GUI 进程、无控制台，
///   但 GenerateConsoleCtrlEvent 在指定非零进程组时仍可从 GUI 进程调用；
/// - 非 Windows：向进程组发 SIGINT（终端 Ctrl-C 的等价信号，组信号覆盖 llama-server 自身）。
fn request_graceful_stop(pid: u32) {
    #[cfg(windows)]
    unsafe {
        let _ = GenerateConsoleCtrlEvent(CTRL_C_EVENT, pid);
    }
    #[cfg(not(windows))]
    unsafe {
        let _ = libc::kill(-(pid as i32), libc::SIGINT);
    }
}

fn flash_value(value: &str) -> &str {
    match value.to_lowercase().as_str() {
        "on" => "on",
        "off" => "off",
        _ => "auto",
    }
}

fn local_ip_address() -> Result<IpAddr, String> {
    let socket =
        UdpSocket::bind("0.0.0.0:0").map_err(|err| format!("绑定 UDP 临时端口失败: {err}"))?;
    socket
        .connect("1.1.1.1:53")
        .map_err(|err| format!("连接 UDP 探测地址失败: {err}"))?;
    let addr = socket
        .local_addr()
        .map_err(|err| format!("读取本地地址失败: {err}"))?;
    Ok(addr.ip())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_preserves_known_config() {
        let config = ServerConfig {
            llama_server_path: "C:/llama/llama-server.exe".into(),
            model: "C:/models/model.gguf".into(),
            model_dir: "C:/models".into(),
            host: "0.0.0.0".into(),
            port: 9090,
            ctx_size: 8192,
            n_predict: 512,
            n_gpu_layers: 32,
            threads: 4,
            batch_size: 1024,
            temp: 0.4,
            flash_attn: "on".into(),
            mmap: false,
            mlock: true,
            enabled_advanced_params: vec![
                "ctx_size".into(),
                "n_predict".into(),
                "n_gpu_layers".into(),
                "threads".into(),
                "batch_size".into(),
                "temp".into(),
                "flash_attn".into(),
                "mmap".into(),
                "mlock".into(),
            ],
            disabled_advanced_params: vec![],
            extra_args: vec![],
            disabled_extra_args: vec![],
            enabled_structured_params: vec!["top_p".into()],
            disabled_structured_params: vec![],
            structured_params: {
                let mut m = HashMap::new();
                m.insert("top_p".to_string(), "0.9".to_string());
                m
            },
        };

        let text = serialize_config_value(&config).expect("serialize");
        let parsed = parse_config_value(&text).expect("parse");

        assert_eq!(parsed.llama_server_path, config.llama_server_path);
        assert_eq!(parsed.model, config.model);
        assert_eq!(parsed.host, config.host);
        assert_eq!(parsed.port, config.port);
        assert_eq!(
            parsed.enabled_advanced_params,
            config.enabled_advanced_params
        );
        // 结构化高级参数需完整往返（含值映射），否则重启后用户设置丢失
        assert_eq!(
            parsed.enabled_structured_params,
            config.enabled_structured_params
        );
        assert_eq!(parsed.structured_params, config.structured_params);
    }

    #[test]
    fn save_config_round_trip_with_defaults() {
        let config = ServerConfig::default();
        let text = serialize_config_value(&config).expect("serialize");
        let reparsed = parse_config_value(&text).expect("parse");

        assert_eq!(reparsed, config);
    }

    #[test]
    fn parse_ignores_unknown_keys() {
        let text = r#"llama_server_path = "a"
model = "b"
host = "127.0.0.1"
port = 8080
ctx_size = 4096
n_predict = 256
n_gpu_layers = 16
threads = 2
batch_size = 512
temp = 0.7
flash_attn = "auto"
mmap = true
mlock = false
enabled_advanced_params = ["ctx_size", "temp"]
unknown_meta = "keep-me-out"
"#;

        let parsed = parse_config_value(text).expect("parse");
        assert_eq!(parsed.n_predict, 256);
        assert_eq!(parsed.enabled_advanced_params, vec!["ctx_size", "temp"]);
    }

    #[test]
    fn malformed_numeric_falls_back_to_default() {
        let text = r#"llama_server_path = "a"
model = "b"
host = "127.0.0.1"
port = "not-a-number"
ctx_size = 4096
n_predict = -1
n_gpu_layers = 0
threads = 0
batch_size = 512
temp = 0.7
flash_attn = "auto"
mmap = true
mlock = false
enabled_advanced_params = ["ctx_size"]
"#;

        let err = parse_config_value(text).expect_err("should fail on malformed port");
        assert!(err.contains("转换配置失败"));
    }

    #[test]
    fn quoted_values_are_preserved() {
        let text = r#"llama_server_path = "C:/path with spaces/llama-server.exe"
model = "C:/models/my model.gguf"
host = "127.0.0.1"
port = 8080
ctx_size = 4096
n_predict = -1
n_gpu_layers = 0
threads = 0
batch_size = 512
temp = 0.7
flash_attn = "auto"
mmap = true
mlock = false
enabled_advanced_params = ["ctx_size"]
"#;

        let parsed = parse_config_value(text).expect("parse");
        assert_eq!(
            parsed.llama_server_path,
            "C:/path with spaces/llama-server.exe"
        );
        assert_eq!(parsed.model, "C:/models/my model.gguf");
    }

    #[test]
    fn list_models_returns_only_gguf_basenames() {
        let base = std::env::temp_dir().join(format!("llama_test_models_{}", std::process::id()));
        let _ = std::fs::create_dir_all(&base);
        let _ = std::fs::write(base.join("a.gguf"), b"");
        let _ = std::fs::write(base.join("b.gguf"), b"");
        let _ = std::fs::write(base.join("ignore.bin"), b"");
        let _ = std::fs::create_dir(base.join("subdir"));

        let mut models = list_models(base.to_string_lossy().to_string()).expect("list");
        models.sort();
        assert_eq!(models, vec!["a.gguf".to_string(), "b.gguf".to_string()]);

        let _ = std::fs::remove_dir_all(&base);

        // 空目录参数或不存在的目录都返回空列表
        assert!(list_models("".into()).unwrap().is_empty());
        assert!(list_models("C:/no/such/dir/here".into())
            .unwrap()
            .is_empty());
    }

    #[test]
    fn file_exists_reports_presence_and_absence() {
        // 空路径：判为不存在（不依赖其存在性）
        assert!(!file_exists("".into()));
        // 明确不存在的文件
        assert!(!file_exists(
            "C:/this/path/should/not/exist/model.gguf".into()
        ));
        // 代码仓库自身应存在（测试在 crate 根目录运行）
        assert!(file_exists("src/lib.rs".into()));
    }

    #[test]
    fn pump_reader_splits_on_cr_and_lf_realtime() {
        // \n 正常分行；\r 也立即分行（进度条实时透传）；\r\n 视为一次换行；
        // 首尾空格保留（不 trim）；空行保留；末尾无换行的残余也 flush。
        let data = b"line1\nprog 10%\rprog 20%\r\n  spaced  \n\nlast";
        let (tx, rx) = std::sync::mpsc::channel::<String>();
        pump_reader(std::io::Cursor::new(&data[..]), tx);
        let got: Vec<String> = rx.iter().collect();
        assert_eq!(
            got,
            vec![
                "line1".to_string(),
                "prog 10%".to_string(),
                "prog 20%".to_string(),
                "  spaced  ".to_string(),
                "".to_string(),
                "last".to_string(),
            ]
        );
    }

    #[test]
    fn build_server_args_reflects_config() {
        let config = ServerConfig {
            llama_server_path: "C:/llama/llama-server.exe".into(),
            model: "C:/models/m.gguf".into(),
            model_dir: "C:/models".into(),
            host: "127.0.0.1".into(),
            port: 8080,
            ctx_size: 4096,
            n_predict: -1,
            n_gpu_layers: 0,
            threads: 0,
            batch_size: 512,
            temp: 0.7,
            flash_attn: "auto".into(),
            mmap: true,
            mlock: false,
            enabled_advanced_params: vec!["ctx_size".into()],
            disabled_advanced_params: Vec::new(),
            extra_args: Vec::new(),
            disabled_extra_args: Vec::new(),
            ..ServerConfig::default()
        };
        let joined = build_server_args(&config).join(" ");
        assert!(joined.contains("-m C:/models/m.gguf"));
        assert!(joined.contains("--host 127.0.0.1"));
        assert!(joined.contains("--port 8080"));
        assert!(joined.contains("-c 4096"));
        // 基础参数不含 --timeout：读写超时是可选的结构化参数，默认不注入
        assert!(!joined.contains("--timeout"));
        // 仅启用 ctx_size 时不应出现其它高级参数
        assert!(!joined.contains("-n "));
        assert!(!joined.contains("--temp"));
        assert!(!joined.contains("--flash-attn"));
    }

    #[test]
    fn build_server_args_appends_extra_args() {
        let mut config = ServerConfig {
            llama_server_path: "C:/llama/llama-server.exe".into(),
            model: "C:/models/m.gguf".into(),
            model_dir: "C:/models".into(),
            host: "127.0.0.1".into(),
            port: 8080,
            ctx_size: 4096,
            n_predict: -1,
            n_gpu_layers: 0,
            threads: 0,
            batch_size: 512,
            temp: 0.7,
            flash_attn: "auto".into(),
            mmap: true,
            mlock: false,
            enabled_advanced_params: vec!["ctx_size".into()],
            disabled_advanced_params: Vec::new(),
            extra_args: vec![
                "--main-gpu".into(),
                "0".into(),
                "--alias".into(),
                "demo".into(),
            ],
            disabled_extra_args: Vec::new(),
            ..ServerConfig::default()
        };
        let joined = build_server_args(&config).join(" ");
        // 未知/自定义参数被原样追加到启动命令，确保与用户传入一致
        assert!(joined.contains("--main-gpu 0"));
        assert!(joined.contains("--alias demo"));

        // 空串不应进入命令行
        config.extra_args.push("".into());
        let joined2 = build_server_args(&config).join(" ");
        assert!(!joined2.ends_with(' '));
    }

    #[test]
    fn build_server_args_skips_disabled() {
        // 已启用但临时禁用的高级参数不应进入启动命令行；值仍保留在配置里。
        let config = ServerConfig {
            llama_server_path: "C:/llama/llama-server.exe".into(),
            model: "C:/models/m.gguf".into(),
            model_dir: "C:/models".into(),
            host: "127.0.0.1".into(),
            port: 8080,
            ctx_size: 4096,
            n_predict: 256,
            n_gpu_layers: 32,
            threads: 4,
            batch_size: 512,
            temp: 0.7,
            flash_attn: "auto".into(),
            mmap: true,
            mlock: false,
            enabled_advanced_params: vec![
                "ctx_size".into(),
                "n_gpu_layers".into(),
                "temp".into(),
                "mmap".into(),
            ],
            disabled_advanced_params: vec!["n_gpu_layers".into(), "mmap".into()],
            extra_args: Vec::new(),
            disabled_extra_args: vec!["--alias".into(), "demo".into()],
            ..ServerConfig::default()
        };
        let joined = build_server_args(&config).join(" ");
        // 未禁用的高级参数照常写入
        assert!(joined.contains("-c 4096"));
        assert!(joined.contains("--temp 0.7"));
        // 临时禁用的高级参数不写入
        assert!(!joined.contains("-ngl"));
        assert!(!joined.contains("--mmap"));
        assert!(!joined.contains("--no-mmap"));
        // 禁用的自定义参数不写入
        assert!(!joined.contains("--alias"));
    }

    #[test]
    fn build_server_args_serializes_structured_params() {
        // 结构化高级参数：按注册表声明序列化——数值型输出 `--flag value`，
        // 布尔型只在真值时输出裸 flag，禁用/未知键一律跳过。
        let mut structured = HashMap::new();
        structured.insert("top_p".to_string(), "0.9".to_string());
        structured.insert("parallel".to_string(), "4".to_string());
        structured.insert("offline".to_string(), "true".to_string());
        structured.insert("no_repack".to_string(), "false".to_string());
        structured.insert("keep".to_string(), "128".to_string());

        let config = ServerConfig {
            enabled_structured_params: vec![
                "top_p".into(),
                "parallel".into(),
                "offline".into(),
                "no_repack".into(),
                "keep".into(),
                "timeout".into(),
                "definitely_not_a_real_param".into(),
            ],
            disabled_structured_params: vec!["keep".into()],
            structured_params: structured,
            ..ServerConfig::default()
        };
        let joined = build_server_args(&config).join(" ");
        assert!(joined.contains("--top-p 0.9"));
        assert!(joined.contains("--parallel 4"));
        // 启用但未显式给值时用注册表默认值（timeout 默认 2400）
        assert!(joined.contains("--timeout 2400"));
        // 布尔真值 → 裸 flag，不带 value
        assert!(joined.contains("--offline"));
        assert!(!joined.contains("--offline true"));
        // 布尔假值 → 完全不出现
        assert!(!joined.contains("--no-repack"));
        // 临时禁用的结构化参数不写入
        assert!(!joined.contains("--keep"));
        // 注册表里不存在的键被静默忽略，不影响其它参数
        assert!(!joined.contains("definitely_not_a_real_param"));
    }

    #[test]
    fn param_registry_keys_and_flags_are_unique() {
        // 注册表是数据驱动的单一真源：键重复会导致查找歧义、flag 重复会重复传参。
        let mut keys = HashSet::new();
        let mut flags = HashSet::new();
        for spec in params::PARAM_REGISTRY {
            assert!(keys.insert(spec.key), "duplicate param key: {}", spec.key);
            assert!(
                flags.insert(spec.flag),
                "duplicate param flag: {}",
                spec.flag
            );
            assert!(
                spec.flag.starts_with('-'),
                "flag must start with -: {}",
                spec.flag
            );
        }
        assert!(
            keys.len() > 100,
            "registry unexpectedly small: {}",
            keys.len()
        );
    }

    #[test]
    fn store_round_trip_preserves_named_configs() {
        let dir = std::env::temp_dir().join(format!("llama_cfg_test_{}", std::process::id()));
        let path = configs_path(&dir);
        let _ = std::fs::create_dir_all(dir.join("OhMyLlama"));
        let store = ConfigStore {
            active: "a".into(),
            configs: {
                let mut m = HashMap::new();
                m.insert("a".into(), ServerConfig::default());
                m.insert(
                    "b".into(),
                    ServerConfig {
                        port: 9999,
                        n_gpu_layers: 20,
                        enabled_advanced_params: vec![
                            String::from("ctx_size"),
                            String::from("n_gpu_layers"),
                        ],
                        ..ServerConfig::default()
                    },
                );
                m
            },
        };
        save_store(&path, &store).expect("save");

        let loaded = load_store(&path);
        assert_eq!(loaded.active, "a");
        assert_eq!(loaded.configs.len(), 2);
        let b_back = loaded.configs.get("b").expect("b present");
        assert_eq!(b_back.port, 9999);
        assert_eq!(b_back.n_gpu_layers, 20);
        assert_eq!(
            b_back.enabled_advanced_params,
            vec![String::from("ctx_size"), String::from("n_gpu_layers")]
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_store_missing_path_is_empty() {
        let dir = std::env::temp_dir().join(format!("llama_cfg_missing_{}", std::process::id()));
        let path = configs_path(&dir);
        let store = load_store(&path);
        assert!(store.configs.is_empty());
        assert_eq!(store.active, "");
    }

    #[test]
    fn configs_state_resolves_valid_active() {
        let dir = std::env::temp_dir().join(format!("llama_cfg_state_{}", std::process::id()));
        let path = configs_path(&dir);
        let _ = std::fs::create_dir_all(dir.join("OhMyLlama"));
        let store = ConfigStore {
            active: "ghost".into(), // 指向不存在的配置
            configs: {
                let mut m = HashMap::new();
                m.insert("real".into(), ServerConfig::default());
                m
            },
        };
        save_store(&path, &store).expect("save");

        // get_configs_state 通过 load_store + 校验完成，这里校验 load_store 后
        // 调用方（命令）会把非法 active 回退为 "default"，逻辑在命令内，这里只验证存储层。
        let loaded = load_store(&path);
        assert_eq!(loaded.active, "ghost");
        assert!(loaded.configs.contains_key("real"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rename_named_config_in_store_works() {
        let mut store = ConfigStore {
            active: "a".into(),
            configs: {
                let mut m = HashMap::new();
                m.insert("a".into(), ServerConfig::default());
                m.insert("b".into(), ServerConfig::default());
                m
            },
        };
        // 改名并同步 active
        assert!(rename_named_config_in_store(&mut store, "a", "renamed").is_ok());
        assert!(store.configs.contains_key("renamed"));
        assert!(!store.configs.contains_key("a"));
        assert_eq!(store.active, "renamed");
        // 同名：无操作成功
        assert!(rename_named_config_in_store(&mut store, "renamed", "renamed").is_ok());
        // 默认配置不可改
        assert!(rename_named_config_in_store(&mut store, "default", "x").is_err());
        // 目标已存在：冲突报错
        assert!(rename_named_config_in_store(&mut store, "renamed", "b").is_err());
        // 空名：报错
        assert!(rename_named_config_in_store(&mut store, "renamed", "  ").is_err());
        // 未知源：报错
        assert!(rename_named_config_in_store(&mut store, "ghost", "z").is_err());
    }

    #[test]
    fn remember_recent_path_keeps_mru_order() {
        let mut list: Vec<String> = Vec::new();
        remember_recent_path(&mut list, "F:/llama/llama-server.exe");
        remember_recent_path(&mut list, "F:/llama-vulkan/llama-server.exe");
        // 再次用过同一个文件（大小写与分隔符都不同、还带多余空格）：不新增条目，
        // 只把它提到队首；入库文本保留用户原本的写法，仅归一化键用于判重。
        remember_recent_path(&mut list, " f:\\llama\\LLAMA-SERVER.EXE ");
        assert_eq!(
            list,
            vec![
                "f:\\llama\\LLAMA-SERVER.EXE".to_string(),
                "F:/llama-vulkan/llama-server.exe".to_string(),
            ]
        );
        // 空白路径不入历史。
        remember_recent_path(&mut list, "   ");
        assert_eq!(list.len(), 2);

        // 超出上限只裁尾巴，队首（最近用过）不动。
        let newest = format!("F:/v{}/llama-server.exe", RECENT_PATHS_MAX + 2);
        for index in 0..(RECENT_PATHS_MAX + 3) {
            remember_recent_path(&mut list, &format!("F:/v{index}/llama-server.exe"));
        }
        assert_eq!(list.len(), RECENT_PATHS_MAX);
        assert_eq!(list[0], newest);
    }

    #[test]
    fn path_key_dedupes_case_and_separator_variants() {
        // 同一文件在 Windows 下可能以不同大小写、不同分隔符出现（手填 \ 、一键传参 / ），必须归一。
        let a = path_key("F:\\llama\\llama-server.exe");
        assert_eq!(a, path_key("f:/llama/llama-server.exe"));
        assert_eq!(a, path_key("  F:/llama/llama-server.exe  "));
        assert_ne!(a, path_key("F:/llama-vulkan/llama-server.exe"));
    }

    #[test]
    fn path_candidates_merge_history_and_configs() {
        let mut configs: HashMap<String, ServerConfig> = HashMap::new();
        configs.insert(
            "cpu".into(),
            ServerConfig {
                llama_server_path: "F:\\llama-cpu\\llama-server.exe".into(),
                ..Default::default()
            },
        );
        configs.insert(
            "gpu".into(),
            ServerConfig {
                // 与历史条目指向同一文件（分隔符、大小写、多余空格都不同）：不能出两行。
                llama_server_path: " f:/llama/LLAMA-SERVER.EXE ".into(),
                ..Default::default()
            },
        );
        configs.insert("blank".into(), ServerConfig::default());
        let server_paths = || {
            configs
                .values()
                .map(|cfg| cfg.llama_server_path.as_str())
                .collect::<Vec<_>>()
        };

        let used = vec!["F:\\llama\\llama-server.exe".to_string()];
        let list = path_candidates(&used, server_paths());
        assert_eq!(
            list.iter()
                .map(|item| item.path.as_str())
                .collect::<Vec<_>>(),
            vec![
                "F:\\llama\\llama-server.exe",
                "F:\\llama-cpu\\llama-server.exe",
            ]
        );
        // 历史保持在最前；两条都被命名配置引用，故都不给 ×（忘掉它们没有可见效果）。
        assert!(list.iter().all(|item| item.used_by_config));

        // 只被历史记住、没有任何配置在用的路径才是「可忘掉」的。
        let mut orphans: HashMap<String, ServerConfig> = HashMap::new();
        orphans.insert(
            "only".into(),
            ServerConfig {
                llama_server_path: "F:/a/llama-server.exe".into(),
                ..Default::default()
            },
        );
        let used = vec![
            "F:/b/llama-server.exe".to_string(),
            "F:/a/llama-server.exe".to_string(),
        ];
        let list = path_candidates(
            &used,
            orphans.values().map(|cfg| cfg.llama_server_path.as_str()),
        );
        assert_eq!(list[0].path, "F:/b/llama-server.exe");
        assert!(!list[0].used_by_config);
        assert!(list[1].used_by_config);

        // 合并后仍受上限约束：历史占满时，配置里的额外路径不会把列表撑破。
        let crowded = (0..RECENT_PATHS_MAX)
            .map(|index| format!("F:/v{index}/llama-server.exe"))
            .collect::<Vec<_>>();
        let list = path_candidates(&crowded, server_paths());
        assert_eq!(list.len(), RECENT_PATHS_MAX);

        // 模型目录走同一套合并逻辑：从 model_dir 字段提取候选，语义与 llama-server 路径一致。
        let mut model_configs: HashMap<String, ServerConfig> = HashMap::new();
        model_configs.insert(
            "qwen".into(),
            ServerConfig {
                model_dir: "F:\\models\\qwen".into(),
                ..Default::default()
            },
        );
        let used_dirs = vec!["F:/models/qwen".to_string(), "F:/models/llama".to_string()];
        let list = path_candidates(
            &used_dirs,
            model_configs.values().map(|cfg| cfg.model_dir.as_str()),
        );
        assert_eq!(
            list.iter()
                .map(|item| item.path.as_str())
                .collect::<Vec<_>>(),
            vec!["F:/models/qwen", "F:/models/llama"]
        );
        assert!(list[0].used_by_config);
        assert!(!list[1].used_by_config);
    }

    #[test]
    fn settings_round_trip_preserves_path_histories() {
        let dir = std::env::temp_dir().join(format!("llama_srv_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("OhMyLlama"));
        let settings = AppSettings {
            update_proxy: "http://127.0.0.1:7897".into(),
            auto_check_updates: true,
            recent_servers: vec![
                "F:/llama-vulkan/llama-server.exe".into(),
                "F:/llama/llama-server.exe".into(),
            ],
            recent_model_dirs: vec!["F:/models/qwen".into(), "F:/models/llama".into()],
            minimize_to_tray: None,
            show_log_times: None,
            ui_theme: None,
            start_hidden_to_tray: false,
            taskbar_metrics_enabled: false,
            taskbar_metrics_items: default_taskbar_metrics_items(),
            taskbar_metrics_style: default_taskbar_metrics_style(),
            taskbar_metrics_layout: default_taskbar_metrics_layout(),
            taskbar_metrics_detailed: false,
            keep_awake_manual: false,
            keep_awake_with_server: false,
            keep_awake_display: false,
            keep_awake_duration_minutes: 0,
            keep_awake_until: None,
            github_auth_mode: default_github_auth_mode(),
            github_auto_authorize_gh: false,
            github_token: String::new(),
        };
        save_settings_json(&dir, &settings).expect("save settings");
        let loaded = load_settings(&dir);
        assert_eq!(loaded.update_proxy, settings.update_proxy);
        assert_eq!(loaded.recent_servers, settings.recent_servers);
        assert_eq!(loaded.recent_model_dirs, settings.recent_model_dirs);

        // 没有任何路径历史字段的旧 settings.json：必须解析成功且历史为空，
        // 不能因为多了一个字段就把用户已有设置整体丢掉。
        std::fs::write(
            settings_path(&dir),
            r#"{"update_proxy":"","auto_check_updates":true}"#,
        )
        .expect("write legacy settings");
        let legacy = load_settings(&dir);
        assert!(legacy.auto_check_updates);
        assert!(legacy.recent_servers.is_empty());
        assert!(legacy.recent_model_dirs.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn minimize_to_tray_pref_round_trip_and_legacy_default() {
        // 缺字段 = 用户从未选择过（None），关闭时弹窗询问——旧 settings.json 必须如此解析。
        let legacy: AppSettings =
            serde_json::from_str(r#"{"update_proxy":"","auto_check_updates":false}"#)
                .expect("parse legacy settings");
        assert_eq!(legacy.minimize_to_tray, None);

        // 三态往返：Some(true)=托盘 / Some(false)=退出 落盘后原样读回。
        let dir = std::env::temp_dir().join(format!("llama_tray_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("OhMyLlama"));
        for pref in [Some(true), Some(false), None] {
            let settings = AppSettings {
                minimize_to_tray: pref,
                ..AppSettings::default()
            };
            save_settings_json(&dir, &settings).expect("save settings");
            assert_eq!(load_settings(&dir).minimize_to_tray, pref);
        }

        // 显式写出的 null（None 的 JSON 表示）也要能读回 None，不得报错。
        std::fs::write(settings_path(&dir), r#"{"minimize_to_tray":null}"#)
            .expect("write null pref");
        assert_eq!(load_settings(&dir).minimize_to_tray, None);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn show_log_times_round_trip_and_legacy_default() {
        // 旧 settings.json 没有 show_log_times 字段：必须解析为 None（前端 ?? true 兜底为显示），
        // 不得因新增字段把已有设置整体丢掉。
        let legacy: AppSettings =
            serde_json::from_str(r#"{"update_proxy":"","auto_check_updates":false}"#)
                .expect("parse legacy settings");
        assert_eq!(legacy.show_log_times, None);

        // 显式 null 也要读回 None。
        let legacy_null: AppSettings =
            serde_json::from_str(r#"{"show_log_times":null}"#).expect("parse null");
        assert_eq!(legacy_null.show_log_times, None);

        // 显式 true/false 落盘后原样读回（前端据此切换时间列显隐）。
        let dir = std::env::temp_dir().join(format!("llama_logtimes_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("OhMyLlama"));
        for show in [Some(true), Some(false)] {
            let settings = AppSettings {
                show_log_times: show,
                ..AppSettings::default()
            };
            save_settings_json(&dir, &settings).expect("save settings");
            assert_eq!(load_settings(&dir).show_log_times, show);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn ui_theme_round_trip_and_legacy_default() {
        // 旧 settings.json 没有 ui_theme 字段：必须解析为 None（前端兜底羊皮纸），
        // 不得因新增字段把已有设置整体丢掉。
        let legacy: AppSettings =
            serde_json::from_str(r#"{"update_proxy":"","auto_check_updates":false}"#)
                .expect("parse legacy settings");
        assert_eq!(legacy.ui_theme, None);

        // 显式 null 也要读回 None。
        let legacy_null: AppSettings =
            serde_json::from_str(r#"{"ui_theme":null}"#).expect("parse null");
        assert_eq!(legacy_null.ui_theme, None);

        // default / parchment 落盘后原样读回。
        let dir = std::env::temp_dir().join(format!("llama_uit_theme_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("OhMyLlama"));
        for theme in ["default", "parchment"] {
            let settings = AppSettings {
                ui_theme: Some(theme.into()),
                ..AppSettings::default()
            };
            save_settings_json(&dir, &settings).expect("save settings");
            assert_eq!(load_settings(&dir).ui_theme.as_deref(), Some(theme));
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn taskbar_metrics_round_trip_and_legacy_default() {
        // 旧 settings.json 没有任务栏小窗字段：解析成功、默认关闭、勾选项缺省 = 全选四项、
        // 样式/排列缺省 = default/single（serde 缺省与 AppSettings::default() 必须同源，
        // 见 Default 手写实现的注释）。
        let legacy: AppSettings =
            serde_json::from_str(r#"{"update_proxy":"","auto_check_updates":false}"#)
                .expect("parse legacy settings");
        assert!(!legacy.taskbar_metrics_enabled);
        assert_eq!(
            legacy.taskbar_metrics_items,
            default_taskbar_metrics_items()
        );
        assert_eq!(legacy.taskbar_metrics_style, "default");
        assert_eq!(legacy.taskbar_metrics_layout, "single");
        assert!(!legacy.taskbar_metrics_detailed);
        assert_eq!(
            AppSettings::default().taskbar_metrics_items,
            default_taskbar_metrics_items()
        );
        assert_eq!(AppSettings::default().taskbar_metrics_style, "default");
        assert_eq!(AppSettings::default().taskbar_metrics_layout, "single");
        assert!(!AppSettings::default().taskbar_metrics_detailed);

        // 用户选择（开着 + 子集勾选 + 透明样式 + 两行 + 详细数据）落盘后原样读回。
        let dir = std::env::temp_dir().join(format!("llama_taskbar_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("OhMyLlama"));
        let settings = AppSettings {
            taskbar_metrics_enabled: true,
            taskbar_metrics_items: vec!["cpu".into(), "gpu".into()],
            taskbar_metrics_style: "transparent".into(),
            taskbar_metrics_layout: "double".into(),
            taskbar_metrics_detailed: true,
            ..AppSettings::default()
        };
        save_settings_json(&dir, &settings).expect("save settings");
        let loaded = load_settings(&dir);
        assert!(loaded.taskbar_metrics_enabled);
        assert_eq!(
            loaded.taskbar_metrics_items,
            vec!["cpu".to_string(), "gpu".to_string()]
        );
        assert_eq!(loaded.taskbar_metrics_style, "transparent");
        assert_eq!(loaded.taskbar_metrics_layout, "double");
        assert!(loaded.taskbar_metrics_detailed);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn start_hidden_to_tray_round_trip_and_legacy_default() {
        // 旧 settings.json 没有 start_hidden_to_tray 字段：必须解析为 false（默认关闭 =
        // 启动时正常显示），不得因新增字段把已有设置整体丢掉。
        let legacy: AppSettings =
            serde_json::from_str(r#"{"update_proxy":"","auto_check_updates":false}"#)
                .expect("parse legacy settings");
        assert!(!legacy.start_hidden_to_tray);
        assert!(!AppSettings::default().start_hidden_to_tray);

        // true/false 落盘后原样读回（run() 的 setup 阶段读它决定启动时是否隐藏主窗）。
        let dir = std::env::temp_dir().join(format!("llama_starthide_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("OhMyLlama"));
        for enabled in [true, false] {
            let settings = AppSettings {
                start_hidden_to_tray: enabled,
                ..AppSettings::default()
            };
            save_settings_json(&dir, &settings).expect("save settings");
            assert_eq!(load_settings(&dir).start_hidden_to_tray, enabled);
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tray_toggle_next_state() {
        // 关 → 开：勾选沿用现值；勾选为空（此前被全部取消过）时回落默认全选，
        // 否则空勾选会被 apply 按「无内容」关回，托盘菜单看着像「点了没反应」。
        let off = AppSettings::default();
        assert!(!off.taskbar_metrics_enabled);
        let (enabled, items) = taskbar_widget::next_toggle_state(&off);
        assert!(enabled);
        assert_eq!(items, default_taskbar_metrics_items());

        let off_empty = AppSettings {
            taskbar_metrics_items: Vec::new(),
            ..AppSettings::default()
        };
        let (enabled, items) = taskbar_widget::next_toggle_state(&off_empty);
        assert!(enabled);
        assert_eq!(items, default_taskbar_metrics_items());

        // 开 → 关：只翻开关，勾选原样带回（用户下次重开时还是原来选的那几项）。
        let on = AppSettings {
            taskbar_metrics_enabled: true,
            taskbar_metrics_items: vec!["cpu".to_string(), "vram".to_string()],
            ..AppSettings::default()
        };
        let (enabled, items) = taskbar_widget::next_toggle_state(&on);
        assert!(!enabled);
        assert_eq!(items, vec!["cpu".to_string(), "vram".to_string()]);
    }

    #[test]
    fn parse_timing_lines_from_llama_server_log() {
        // 旧版：行首即 timings 正文，直接命中。
        let mut acc = perf::PerfAccumulator::default();
        assert!(acc.feed(
            "prompt eval time =    1097.82 ms /   512 tokens (    2.14 ms per token,   466.39 tokens per second)",
        ));
        let snap = acc.snapshot();
        assert_eq!(snap.last_prompt_tokens, Some(512));
        assert!((snap.last_prompt_ms.unwrap() - 1097.82).abs() < 1e-9);
        assert!((snap.last_prompt_tps.unwrap() - 466.39).abs() < 1e-9);

        // 新版：行首带时间戳与 slot 前缀（用户实测格式），行内搜索必须命中。
        let mut acc = perf::PerfAccumulator::default();
        assert!(acc.feed(
            "0.45.539.515 I slot print_timing: id  0 | task 0 |        eval time =    1227.111 ms /   119 tokens (   10.31 ms per token,    96.98 tokens per second)",
        ));
        let snap = acc.snapshot();
        assert_eq!(snap.last_gen_tokens, Some(119));
        assert!((snap.last_gen_tps.unwrap() - 96.98).abs() < 1e-9);
        assert_eq!(snap.requests, 1);
    }

    #[test]
    fn parse_wrapped_timing_lines_rejoined() {
        // 伪终端按 80 列折断：timings 行拆成多条日志，数字从中间断开（用户实测格式）。
        // feed 必须把续行拼回后再解析。
        let mut acc = perf::PerfAccumulator::default();
        assert!(!acc.feed(
            "0.45.539.510 I slot print_timing: id  0 | task 0 | prompt eval time =    6198.03",
        ));
        assert!(acc.feed("3 ms / 22298 tokens (    0.28 ms per token,  3597.60 tokens per second)"));
        let snap = acc.snapshot();
        assert_eq!(snap.last_prompt_tokens, Some(22298));
        assert!((snap.last_prompt_ms.unwrap() - 6198.033).abs() < 1e-9);
        assert!((snap.last_prompt_tps.unwrap() - 3597.60).abs() < 1e-9);

        // 同理：eval 行也可能折断在 ms 数值中间。
        let mut acc = perf::PerfAccumulator::default();
        assert!(!acc.feed(
            "0.45.539.515 I slot print_timing: id  0 | task 0 |        eval time =    1227.11",
        ));
        assert!(acc.feed("1 ms /   119 tokens (   10.31 ms per token,    96.98 tokens per second)"));
        let snap = acc.snapshot();
        assert_eq!(snap.last_gen_tokens, Some(119));
        assert!((snap.last_gen_ms.unwrap() - 1227.111).abs() < 1e-9);

        // 请求处理过程中的进度行同样含 "tokens per second"，但不含 timings 起始，不得命中。
        let mut acc = perf::PerfAccumulator::default();
        assert!(!acc.feed(
            "0.41.331.266 I slot print_timing: id  0 | task 0 | prompt processing, n_tokens =",
        ));
        assert!(!acc.feed("=  12288, progress = 0.55, t =   3.22 s / 3819.78 tokens per second"));
        assert_eq!(acc.snapshot().requests, 0);

        // 非 timings 行 / total 行一律不命中。
        assert!(!acc.feed("total time =   18154.18 ms /   540 tokens"));
        assert!(!acc.feed("system_info: n_threads = 8 | AVX = 1"));
        assert!(!acc.feed(""));

        // 缓存全命中等异常值（0 tokens / inf 速度）必须被过滤，不能污染累计；
        // 且其后的正常 timings 行不得被坏行的挂起状态吞掉。
        assert!(!acc.feed(
            "prompt eval time =       0.00 ms /     0 tokens (    0.00 ms per token,      inf tokens per second)"
        ));
        assert!(acc.feed(
            "eval time =   17398.56 ms /   506 tokens (   34.39 ms per token,    29.08 tokens per second)"
        ));
        let snap = acc.snapshot();
        assert_eq!(snap.last_gen_tokens, Some(506));
        assert_eq!(snap.last_prompt_tps, None);
    }

    #[test]
    fn parse_draft_acceptance_lines() {
        // 新版格式（带时间戳前缀，用户实测格式）：draft acceptance = <rate> ( <a> accepted /
        // <t> generated), mean len = <m>。接受率一律按 a/t 现算，不采信行内 rate 字段。
        let mut acc = perf::PerfAccumulator::default();
        assert!(acc.feed(
            "0.45.539.510 I slot print_timing: id  0 | task 0 | draft acceptance = 0.36667 (   44 accepted /  120 generated), mean len =  1.37",
        ));
        let snap = acc.snapshot();
        assert_eq!(snap.last_draft_accepted, Some(44));
        assert_eq!(snap.last_draft_total, Some(120));
        assert!((snap.last_draft_accept_rate.unwrap() - 44.0 / 120.0).abs() < 1e-9);
        assert!((snap.last_draft_mean_len.unwrap() - 1.37).abs() < 1e-9);
        // 草稿统计不进拟合窗口、不计请求数（请求数仍只按 eval 行计）。
        assert_eq!(snap.requests, 0);
        assert_eq!(snap.gen_tps_est, None);

        // 行内 rate 与 a/t 不一致时仍按 a/t（0..1）——刻意不采信行内该字段。
        assert!(acc.feed(
            "0.45.539.515 I slot print_timing: id  0 | task 0 | draft acceptance = 0.90000 (   44 accepted /  120 generated), mean len =  1.37",
        ));
        let snap = acc.snapshot();
        assert!((snap.last_draft_accept_rate.unwrap() - 44.0 / 120.0).abs() < 1e-9);

        // 旧版格式（子串同为 "draft acceptance"、无 mean len）：mean_len 留空、其余照常。
        // 只保留最近一次（同 last_* 口径）：后一条覆盖前一条。
        assert!(acc.feed("draft acceptance rate = 0.57576 (  171 accepted /  297 generated)"));
        let snap = acc.snapshot();
        assert_eq!(snap.last_draft_accepted, Some(171));
        assert_eq!(snap.last_draft_total, Some(297));
        assert!((snap.last_draft_accept_rate.unwrap() - 171.0 / 297.0).abs() < 1e-9);
        assert_eq!(snap.last_draft_mean_len, None);
    }

    #[test]
    fn parse_wrapped_draft_acceptance_lines_rejoined() {
        // draft acceptance 行同样会被 ConPTY 按 80 列折断（数字从中间断开），
        // 必须与 timings 行一样拼回续行再解析。
        let mut acc = perf::PerfAccumulator::default();
        assert!(!acc.feed(
            "0.45.539.510 I slot print_timing: id  0 | task 0 | draft acceptance = 0.36667 (   44 accepted /  12",
        ));
        assert!(acc.feed("0 generated), mean len =  1.37"));
        let snap = acc.snapshot();
        assert_eq!(snap.last_draft_accepted, Some(44));
        assert_eq!(snap.last_draft_total, Some(120));
        assert!((snap.last_draft_accept_rate.unwrap() - 44.0 / 120.0).abs() < 1e-9);
        assert!((snap.last_draft_mean_len.unwrap() - 1.37).abs() < 1e-9);

        // 断在 mean len 小数中间：半截数值不当完整数认，靠续行拼接后解析。
        let mut acc = perf::PerfAccumulator::default();
        assert!(!acc.feed(
            "0.45.539.510 I slot print_timing: id  0 | task 0 | draft acceptance = 0.36667 (   44 accepted /  120 generated), mean len =  1.",
        ));
        assert!(acc.feed("37"));
        let snap = acc.snapshot();
        assert_eq!(snap.last_draft_accepted, Some(44));
        assert_eq!(snap.last_draft_total, Some(120));
        assert!((snap.last_draft_mean_len.unwrap() - 1.37).abs() < 1e-9);
    }

    #[test]
    fn draft_acceptance_requires_valid_counts_and_clears_on_reset() {
        // 无草稿的请求（普通 timings 行）不产生草稿样本，四字段全空。
        let mut acc = perf::PerfAccumulator::default();
        assert!(acc.feed(
            "eval time =   17398.56 ms /   506 tokens (   34.39 ms per token,    29.08 tokens per second)",
        ));
        let snap = acc.snapshot();
        assert_eq!(snap.last_draft_accepted, None);
        assert_eq!(snap.last_draft_total, None);
        assert_eq!(snap.last_draft_accept_rate, None);
        assert_eq!(snap.last_draft_mean_len, None);

        // 脏值不产生样本：t=0 / 括号残缺 / 数值残缺 / mean len 非有限。
        for line in [
            "draft acceptance = 0.00000 (    0 accepted /    0 generated)",
            "draft acceptance = 0.00000 (   44 accepted /    0 generated)",
            "draft acceptance = 0.36667 (   44 accepted /  120 generated",
            "draft acceptance = 0.36667    44 accepted /  120 generated)",
            "draft acceptance = 0.36667 (   4x accepted /  120 generated)",
            "draft acceptance = 0.36667 (   44 accepted /  120 generated), mean len =  inf",
        ] {
            let mut acc = perf::PerfAccumulator::default();
            assert!(!acc.feed(line), "{line}");
            let snap = acc.snapshot();
            assert_eq!(snap.last_draft_accepted, None, "{line}");
            assert_eq!(snap.last_draft_total, None, "{line}");
            assert_eq!(snap.last_draft_accept_rate, None, "{line}");
            assert_eq!(snap.last_draft_mean_len, None, "{line}");
        }

        // 有过样本后 reset() 清空（服务进程启动/退出同口径）。
        let mut acc = perf::PerfAccumulator::default();
        assert!(acc.feed(
            "draft acceptance = 0.36667 (   44 accepted /  120 generated), mean len =  1.37",
        ));
        acc.reset();
        let snap = acc.snapshot();
        assert_eq!(snap.last_draft_accepted, None);
        assert_eq!(snap.last_draft_total, None);
        assert_eq!(snap.last_draft_accept_rate, None);
        assert_eq!(snap.last_draft_mean_len, None);
    }

    #[test]
    fn parse_kvmem_fork_prefill_and_turn_lines() {
        // KVMem fork（llama-kvmem-server）不打印 timings 行，度量取自 KVMEM_* 行（以下均为
        // 2026-09-18 实测日志原文，llama-server_20260918_225938.log 第 2、3 轮）。预处理取算力
        // 口径：一轮内 Σmultimodal_compute.rows ÷ Σelapsed_ms（replay=1 是复算，照记）；面板
        // 小字另取「本轮等待（CHAT_TURN.prefill_ms）+ 缓存命中率（prefix_hit_rows ÷ n_prompt）」。
        let mut acc = perf::PerfAccumulator::default();
        assert!(!acc.feed(
            "KVMEM_TRACE n_prompt=45168 query=[44624,44627) force_pos=-1 last_user_chars=12"
        ));
        assert!(!acc
            .feed("KVMEM_TRACE multimodal_compute rows=169 elapsed_ms=311.555 image=0 replay=0"));
        assert!(!acc
            .feed("KVMEM_TRACE multimodal_compute rows=169 elapsed_ms=249.104 image=0 replay=1"));
        assert!(!acc.feed(
            "KVMEM_TRACE multimodal_prefill context=0000018773BFB2A0 prefix_hit_rows=44999 lcp=44999 new_text_rows=169 new_image_rows=0 replayed_rows=169 vision_encode_calls=0 encoder_ms=0.00 logical_cursor=45168 model_cursor=45168 mtp_synced_rows=0 cached_tail_rows=0 replay_reason=selection_or_attention_view_changed embedding_cache_bytes=0 checkpoint_bytes=628627056"
        ));
        assert!(acc.feed(
            "KVMEM_CHAT_TURN n_prompt=45168 n_gen=170 prefill_ms=790.94 gen_ms=5959.75 wall_ms=6750.68 gen_toks=28.52"
        ));
        let snap = acc.snapshot();
        // 算力样本 = 本轮两行 compute 之和（338 行 / 560.659 ms）；单个样本拟合未就绪，最近值给原始读数。
        assert_eq!(snap.last_prompt_tokens, Some(338));
        assert!((snap.last_prompt_ms.unwrap() - 560.659).abs() < 1e-9);
        assert!((snap.last_prompt_tps.unwrap() - 338.0 * 1000.0 / 560.659).abs() < 1e-6);
        assert_eq!(snap.prompt_tps_est, None);
        // 小字：等待 790.94 ms，命中 44999/45168 ≈ 99.6%。
        assert!((snap.last_prompt_wait_ms.unwrap() - 790.94).abs() < 1e-9);
        assert!((snap.last_prompt_cache_hit_pct.unwrap() - 44999.0 * 100.0 / 45168.0).abs() < 1e-9);
        // 生成样本与请求计数来自收尾行；收尾不清除预处理最近值。
        assert_eq!(snap.last_gen_tokens, Some(170));
        assert!((snap.last_gen_tps.unwrap() - 170.0 * 1000.0 / 5959.75).abs() < 1e-6);
        assert_eq!(snap.requests, 1);

        // 第 3 轮（45430-token，实际只算 92 行新文本、复算一次）：两个算力样本后拟合就绪。
        assert!(!acc.feed(
            "KVMEM_TRACE n_prompt=45430 query=[44624,44627) force_pos=-1 last_user_chars=12"
        ));
        assert!(
            !acc.feed("KVMEM_TRACE multimodal_compute rows=92 elapsed_ms=181.597 image=0 replay=0")
        );
        assert!(
            !acc.feed("KVMEM_TRACE multimodal_compute rows=92 elapsed_ms=123.316 image=0 replay=1")
        );
        assert!(!acc.feed(
            "KVMEM_TRACE multimodal_prefill context=0000018773BFB2A0 prefix_hit_rows=45338 lcp=45338 new_text_rows=92 new_image_rows=0 replayed_rows=92 vision_encode_calls=0 encoder_ms=0.00 logical_cursor=45430 model_cursor=45430 mtp_synced_rows=0 cached_tail_rows=0 replay_reason=selection_or_attention_view_changed embedding_cache_bytes=0 checkpoint_bytes=628627056"
        ));
        assert!(acc.feed(
            "KVMEM_CHAT_TURN n_prompt=45430 n_gen=118 prefill_ms=497.52 gen_ms=3515.76 wall_ms=4013.28 gen_toks=33.56"
        ));
        let snap = acc.snapshot();
        assert_eq!(snap.last_prompt_tokens, Some(184));
        assert!((snap.last_prompt_ms.unwrap() - 304.913).abs() < 1e-9);
        assert_eq!(snap.requests, 2);
        assert!((snap.last_prompt_wait_ms.unwrap() - 497.52).abs() < 1e-9);
        assert!((snap.last_prompt_cache_hit_pct.unwrap() - 45338.0 * 100.0 / 45430.0).abs() < 1e-9);
        // 两轮样本的每 token 成本几乎相同（1.657 vs 1.659 ms），过这两点的直线固定开销为负
        // （被否决），包络落在固定开销 = 0 的边界上，估计 = 较慢一轮的原始读数。
        let est = snap.prompt_tps_est.expect("算力样本拟合就绪");
        assert!((est - 184.0 * 1000.0 / 304.913).abs() < 1e-6, "est = {est}");

        // 同一个累计器里官方 timings 行照常解析（两套日志互斥，互不干扰）。
        assert!(acc.feed(
            "0.45.539.515 I slot print_timing: id  0 | task 0 |        eval time =    1227.111 ms /   119 tokens (   10.31 ms per token,    96.98 tokens per second)"
        ));
        let snap = acc.snapshot();
        assert_eq!(snap.requests, 3);
        assert_eq!(snap.last_gen_tokens, Some(119));
    }

    #[test]
    fn parse_kvmem_fork_lenient_and_incomplete_turns() {
        let mut acc = perf::PerfAccumulator::default();
        // 其它 KVMEM_* 度量行不参与解析（均为实测原文）：预处理只认 multimodal_compute——
        // KVMEM_CHAT_PREFILL 的 ms/n_prompt 与算力口径重复，采用会重复计数；`cache_commit`
        // 行虽含 KVMEM_TRACE 与 n_prompt，但不是轮次起始，不得重置累计。
        assert!(!acc.feed("KVMEM_CHAT_PREFILL ms=1492.79n_prompt=47348"));
        assert!(!acc.feed("KVMEM_GEN_WALL n=121 ms=6830.15 toks=17.72"));
        assert!(!acc.feed(
            "KVMEM_TRACE cache_commit n_prompt=18613 n_gen=1245 n_cached=19858 stored=19858"
        ));
        assert!(!acc.feed(
            "KVMEM_PREFILL_PERF total_ms=785.552 first_ms=311.555 replay_ms=249.104 retrieval_ms=128.129 checkpoint_select_ms=0.001 checkpoint_save_ms=49.864 checkpoint_restore_ms=14.887 mean_nested_ms=0.035 carry_nested_ms=0.000 saves=1 restores=1 shared=1 restore_skips=1 checkpoint_unique_bytes=628627056"
        ));
        assert!(!acc.feed("CUDA Graph id 648 reused"));
        let snap = acc.snapshot();
        assert_eq!(snap.requests, 0);
        assert_eq!(snap.last_prompt_wait_ms, None);
        assert_eq!(snap.last_prompt_tokens, None);

        // 字段粘连容忍：同批日志里实测出现过 `ms=1492.79n_prompt=47348`（缺空格，即上一行
        // CHAT_PREFILL 的原样）。收尾行按同型粘连回放：取值在首个非数值字符处截断，
        // gen_ms 读到 6830.15 即止、不会连上 wall_ms。
        assert!(acc.feed(
            "KVMEM_CHAT_TURN n_prompt=47348 n_gen=121 prefill_ms=1492.79 gen_ms=6830.15wall_ms=8322.94 gen_toks=17.72"
        ));
        let snap = acc.snapshot();
        assert!((snap.last_gen_ms.unwrap() - 6830.15).abs() < 1e-9);
        assert!((snap.last_gen_tps.unwrap() - 121.0 * 1000.0 / 6830.15).abs() < 1e-6);
        // 该轮没有 compute 行：跳过预处理算力样本；等待照记、命中率留空（小字只显示等待）。
        assert_eq!(snap.last_prompt_tokens, None);
        assert!((snap.last_prompt_wait_ms.unwrap() - 1492.79).abs() < 1e-9);
        assert_eq!(snap.last_prompt_cache_hit_pct, None);
        assert_eq!(snap.requests, 1);

        // 中断轮（有 compute 行、无收尾行）：残留不得算进下一轮——下一轮起始行清零。
        assert!(!acc.feed("KVMEM_TRACE n_prompt=100 query=[1,2) force_pos=-1 last_user_chars=1"));
        assert!(
            !acc.feed("KVMEM_TRACE multimodal_compute rows=999 elapsed_ms=999.0 image=0 replay=0")
        );
        assert!(!acc.feed("KVMEM_TRACE n_prompt=200 query=[3,4) force_pos=-1 last_user_chars=1"));
        assert!(acc.feed("KVMEM_CHAT_TURN n_prompt=200 n_gen=10 prefill_ms=50.00 gen_ms=500.00"));
        let snap = acc.snapshot();
        assert_eq!(snap.last_prompt_tokens, None); // 999 行残留没有被当成本轮样本
        assert_eq!(snap.requests, 2);

        // 0 生成 token 的轮次（首 token 即 EOS）同样计一次请求，跳过生成样本。
        assert!(acc.feed("KVMEM_CHAT_TURN n_prompt=300 n_gen=0 prefill_ms=100.00 gen_ms=0.00"));
        let snap = acc.snapshot();
        assert_eq!(snap.requests, 3);
        assert_eq!(snap.last_gen_tokens, Some(10)); // 仍是上一轮的生成样本
    }

    #[test]
    fn kvmem_fork_estimates_match_real_log_rates() {
        // 真实回放（llama-server_20260918_225938.log 前 3 轮）：大冷轮（44634-token、命中 0）在
        // 日志里拆成 177 条 compute 行，这里用其汇总值（Σrows=44644、Σms=53446.446，含 replay 的
        // 10 行）等价回放，避免内联长篇原文；后两轮为日志原文（几乎全命中缓存，实际只算
        // 169/92 行新文本）。按轮聚合才能让拟合落在真实档位（逐批样本会把边际速度外推虚高）：
        // 算力估计 ≈ 大轮真实读数 835 t/s，生成估计 ≈ 末轮原始读数 33.6 t/s。
        let mut acc = perf::PerfAccumulator::default();
        for (start, computes, hit, turn) in [
            (
                "KVMEM_TRACE n_prompt=44634 query=[44624,44627) force_pos=-1 last_user_chars=12",
                &["KVMEM_TRACE multimodal_compute rows=44644 elapsed_ms=53446.446 image=0 replay=0"]
                    [..],
                None,
                "KVMEM_CHAT_TURN n_prompt=44634 n_gen=365 prefill_ms=54251.90 gen_ms=16153.04 wall_ms=70404.93 gen_toks=22.60",
            ),
            (
                "KVMEM_TRACE n_prompt=45168 query=[44624,44627) force_pos=-1 last_user_chars=12",
                &[
                    "KVMEM_TRACE multimodal_compute rows=169 elapsed_ms=311.555 image=0 replay=0",
                    "KVMEM_TRACE multimodal_compute rows=169 elapsed_ms=249.104 image=0 replay=1",
                ][..],
                Some("KVMEM_TRACE multimodal_prefill context=0000018773BFB2A0 prefix_hit_rows=44999 lcp=44999 new_text_rows=169 new_image_rows=0 replayed_rows=169 vision_encode_calls=0 encoder_ms=0.00 logical_cursor=45168 model_cursor=45168 mtp_synced_rows=0 cached_tail_rows=0 replay_reason=selection_or_attention_view_changed embedding_cache_bytes=0 checkpoint_bytes=628627056"),
                "KVMEM_CHAT_TURN n_prompt=45168 n_gen=170 prefill_ms=790.94 gen_ms=5959.75 wall_ms=6750.68 gen_toks=28.52",
            ),
            (
                "KVMEM_TRACE n_prompt=45430 query=[44624,44627) force_pos=-1 last_user_chars=12",
                &[
                    "KVMEM_TRACE multimodal_compute rows=92 elapsed_ms=181.597 image=0 replay=0",
                    "KVMEM_TRACE multimodal_compute rows=92 elapsed_ms=123.316 image=0 replay=1",
                ][..],
                Some("KVMEM_TRACE multimodal_prefill context=0000018773BFB2A0 prefix_hit_rows=45338 lcp=45338 new_text_rows=92 new_image_rows=0 replayed_rows=92 vision_encode_calls=0 encoder_ms=0.00 logical_cursor=45430 model_cursor=45430 mtp_synced_rows=0 cached_tail_rows=0 replay_reason=selection_or_attention_view_changed embedding_cache_bytes=0 checkpoint_bytes=628627056"),
                "KVMEM_CHAT_TURN n_prompt=45430 n_gen=118 prefill_ms=497.52 gen_ms=3515.76 wall_ms=4013.28 gen_toks=33.56",
            ),
        ] {
            assert!(!acc.feed(start));
            for line in computes {
                assert!(!acc.feed(line));
            }
            if let Some(hit) = hit {
                assert!(!acc.feed(hit));
            }
            assert!(acc.feed(turn));
        }
        let snap = acc.snapshot();
        assert_eq!(snap.requests, 3);
        let prompt_est = snap.prompt_tps_est.expect("预处理算力样本拟合就绪");
        assert!(
            (prompt_est - 836.6).abs() < 1.0,
            "prompt_est = {prompt_est}"
        );
        // 「最近」（末轮 184 行 / 304.913 ms）扣固定开销后与估计同档，原始读数为 603.5。
        assert!((snap.last_prompt_tps.unwrap() - prompt_est).abs() < 1.0);
        // 面板小字 == 末轮：等待 497.52 ms、命中 45338/45430 ≈ 99.8%。
        assert!((snap.last_prompt_wait_ms.unwrap() - 497.52).abs() < 1e-9);
        assert!((snap.last_prompt_cache_hit_pct.unwrap() - 45338.0 * 100.0 / 45430.0).abs() < 1e-9);
        let gen_est = snap.gen_tps_est.expect("生成样本拟合就绪");
        assert!((gen_est - 33.56).abs() < 0.1, "gen_est = {gen_est}");
        assert!((snap.last_gen_tps.unwrap() - 118.0 * 1000.0 / 3515.76).abs() < 1e-6);
    }

    #[test]
    fn perf_accumulator_denoises_real_request_samples() {
        // 用户实测（27B）三组预处理样本：原始读数 1647 / 33 / 48 t/s 相差悬殊——
        // 33 那条与 1647 同批被并发挤占，48 那条是 14-token 缓存命中断（固定开销主导）。
        // 去噪后应回到同一档位（~1728 t/s，对应日志里 1600–1900 的大请求档）。
        let mut acc = perf::PerfAccumulator::default();
        assert!(acc.feed(
            "0.44.917.108 I slot print_timing: id  2 | task 2 | prompt eval time =    6079.60 ms / 10016 tokens (    0.61 ms per token,  1647.48 tokens per second)"
        ));
        // 只有一个样本：没有斜率可拟合 → 估计为空、「最近」回退原始读数（数据不丢）。
        let snap = acc.snapshot();
        assert_eq!(snap.prompt_tps_est, None);
        assert_eq!(snap.last_prompt_tps, Some(1647.48));

        assert!(acc.feed(
            "0.45.159.745 I slot print_timing: id  3 | task 0 | prompt eval time =    4907.43 ms /   163 tokens (   30.11 ms per token,    33.21 tokens per second)"
        ));
        assert!(acc.feed(
            "1.01.160.977 I slot print_timing: id  2 | task 70 | prompt eval time =     291.49 ms /    14 tokens (   20.82 ms per token,    48.03 tokens per second)"
        ));
        let snap = acc.snapshot();
        let est = snap.prompt_tps_est.expect("model fitted");
        assert!((est - 1728.0).abs() < 1.0, "est = {est}");
        // 「最近」（14-token 缓存命中断）扣掉固定开销后与估计同档，而不是原始的 48。
        assert!((snap.last_prompt_tps.unwrap() - est).abs() < 1.0);
        // 请求数只按 eval 行计；此处还没有 eval 行。
        assert_eq!(snap.requests, 0);

        // 生成侧同一批样本：45 / 64 / 241 tokens（前两条被并发摊薄），估计回到单跑档位。
        for line in [
            "eval time =     908.58 ms /    45 tokens (   20.65 ms per token,    48.43 tokens per second)",
            "eval time =    2521.46 ms /    64 tokens (   40.02 ms per token,    24.99 tokens per second)",
            "eval time =    3307.14 ms /   241 tokens (   13.78 ms per token,    72.57 tokens per second)",
        ] {
            assert!(acc.feed(line));
        }
        let snap = acc.snapshot();
        let gen_est = snap.gen_tps_est.expect("model fitted");
        assert!((gen_est - 81.7).abs() < 0.5, "gen_est = {gen_est}");
        assert!((snap.last_gen_tps.unwrap() - gen_est).abs() < 0.5);
        assert_eq!(snap.requests, 3);

        acc.reset();
        let snap = acc.snapshot();
        assert_eq!(snap.last_prompt_tps, None);
        assert_eq!(snap.last_gen_tps, None);
        assert_eq!(snap.prompt_tps_est, None);
        assert_eq!(snap.requests, 0);
    }

    #[test]
    fn perf_envelope_ignores_slow_outliers_and_rejects_tiny_spans() {
        // 「只变慢」的离群样本（并发挤占/卡顿）落在包络上方，加入后估计不变。
        let mut acc = perf::PerfAccumulator::default();
        assert!(acc.feed(
            "prompt eval time =     291.49 ms /    14 tokens (   20.82 ms per token,    48.03 tokens per second)"
        ));
        assert!(acc.feed(
            "prompt eval time =    6079.60 ms / 10016 tokens (    0.61 ms per token,  1647.48 tokens per second)"
        ));
        let baseline = acc.snapshot().prompt_tps_est.expect("model fitted");
        assert!(acc.feed(
            "prompt eval time =   30715.99 ms /  2181 tokens (   14.08 ms per token,    71.01 tokens per second)"
        ));
        assert!((acc.snapshot().prompt_tps_est.unwrap() - baseline).abs() < 1e-9);

        // tokens 跨度不足时不给估计（斜率会由单次抖动决定），但「最近」仍显示原始读数——不丢数据。
        let mut acc = perf::PerfAccumulator::default();
        assert!(acc.feed(
            "prompt eval time =     200.00 ms /   100 tokens (    2.00 ms per token,   500.00 tokens per second)"
        ));
        assert!(acc.feed(
            "prompt eval time =     196.00 ms /   104 tokens (    1.88 ms per token,   530.61 tokens per second)"
        ));
        let snap = acc.snapshot();
        assert_eq!(snap.prompt_tps_est, None);
        assert_eq!(snap.last_prompt_tps, Some(530.61));
    }

    #[test]
    fn perf_envelope_does_not_inflate_slow_devices() {
        // 「不是为高而高」的回归锚：慢设备（真实净速度 2.0 t/s、单请求固定开销 ~280ms）
        // 校正后必须仍是 ~2.0——上修比例恒等于「固定开销 / 该请求总时长」，慢设备上趋近于零。
        let mut acc = perf::PerfAccumulator::default();
        // 三个生成样本：2-token 缓存命中断（原始 1.56）/ 100-token（1.99）/ 被并发挤占的 60-token（1.58）。
        assert!(acc.feed(
            "eval time =    1280.00 ms /     2 tokens (  640.00 ms per token,      1.56 tokens per second)"
        ));
        assert!(acc.feed(
            "eval time =   50280.00 ms /   100 tokens (  502.80 ms per token,      1.99 tokens per second)"
        ));
        assert!(acc.feed(
            "eval time =   38000.00 ms /    60 tokens (  633.33 ms per token,      1.58 tokens per second)"
        ));
        let snap = acc.snapshot();
        // 挤占样本只会让「过快」的候选组合不可行，估计稳定在 2.0，不会被抬高。
        let est = snap.gen_tps_est.expect("model fitted");
        assert!((est - 2.0).abs() < 0.01, "est = {est}");
        // 「最近」照常反映被挤占的这次请求（低于估计），不美化运行状况。
        assert!((snap.last_gen_tps.unwrap() - 1.59).abs() < 0.01);
        assert_eq!(snap.requests, 3);
    }

    #[test]
    fn perf_envelope_zero_overhead_boundary_candidate() {
        // 实测（27B 生成侧，会话日志 llama-server_20260918_160510）：每 token 成本随
        // 长度上升，过任意两点都会得到负固定开销（被否决）——此前该类数据无估计，
        // 卡片只能回退显示最近值。边界候选（固定开销 = 0）应给出「最快净每 token
        // 档位」：15.469 ms/token ≈ 64.6 t/s，而非因无解而留空。
        let mut acc = perf::PerfAccumulator::default();
        for line in [
            "eval time =    1759.73 ms /   112 tokens (   15.71 ms per token,    63.65 tokens per second)",
            "eval time =    1795.03 ms /   115 tokens (   15.61 ms per token,    64.07 tokens per second)",
            "eval time =    2103.83 ms /   136 tokens (   15.47 ms per token,    64.64 tokens per second)",
            "eval time =    3332.36 ms /   213 tokens (   15.64 ms per token,    63.92 tokens per second)",
            "eval time =    4257.93 ms /   238 tokens (   17.90 ms per token,    55.89 tokens per second)",
        ] {
            assert!(acc.feed(line));
        }
        let snap = acc.snapshot();
        let est = snap.gen_tps_est.expect("boundary candidate fitted");
        assert!((est - 64.64).abs() < 0.05, "est = {est}");
        // 边界模型无固定开销可扣：最近 = 原始读数（不美化这次 55.9 的偏慢样本）。
        assert!((snap.last_gen_tps.unwrap() - 55.89).abs() < 0.05);
        assert_eq!(snap.requests, 5);
    }

    #[test]
    fn prune_log_files_keeps_latest_and_ignores_others() {
        let dir = std::env::temp_dir().join(format!("llama_logprune_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        // 5 个日志文件 + 1 个无关文件：保留最新 2 个 .log，无关文件不参与计数也不被删。
        for name in [
            "llama-server_20260905_100000.log",
            "llama-server_20260905_110000.log",
            "llama-server_20260905_120000.log",
            "llama-server_20260905_130000.log",
            "llama-server_20260905_140000.log",
            "notes.txt",
        ] {
            std::fs::write(dir.join(name), b"x").expect("write fixture");
        }

        prune_log_files(&dir, 2);

        let mut remaining: Vec<String> = std::fs::read_dir(&dir)
            .expect("read dir")
            .filter_map(|entry| {
                entry
                    .ok()
                    .map(|e| e.file_name().to_string_lossy().into_owned())
            })
            .collect();
        remaining.sort();
        assert_eq!(
            remaining,
            vec![
                "llama-server_20260905_130000.log".to_string(),
                "llama-server_20260905_140000.log".to_string(),
                "notes.txt".to_string(),
            ]
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    // 停止宽限期：窗口只覆盖「本次停止的那个地址」，过期即失效。
    // 判定抽成纯函数（stop_grace_hit）在此覆盖；全局静态只做一次 begin/in/clear 往返，
    // 以免与并行用例争用同一状态。
    #[test]
    fn stop_grace_only_covers_stopped_address_until_expiry() {
        let now = std::time::Instant::now();
        let window = StopGrace {
            host: "0.0.0.0".into(),
            port: 8080,
            at: now,
        };
        // 同一地址：命中。
        assert!(stop_grace_hit(Some(&window), "0.0.0.0", 8080, now));
        // 换端口 / 换 host：不命中（只认这次真正停止的那个监听器）。
        assert!(!stop_grace_hit(Some(&window), "0.0.0.0", 8081, now));
        assert!(!stop_grace_hit(Some(&window), "127.0.0.1", 8080, now));

        // 窗口未满：仍命中；超过 STOP_GRACE_PERIOD：失效（此后端口若还在应答，应如实按外部服务处理）。
        let elapsed = Duration::from_secs(STOP_GRACE_PERIOD.as_secs() / 2);
        assert!(stop_grace_hit(
            Some(&window),
            "0.0.0.0",
            8080,
            now + elapsed
        ));
        let expired_at = now
            .checked_sub(Duration::from_secs(STOP_GRACE_PERIOD.as_secs() + 1))
            .unwrap_or(now);
        let expired = StopGrace {
            host: "0.0.0.0".into(),
            port: 8080,
            at: expired_at,
        };
        assert!(!stop_grace_hit(Some(&expired), "0.0.0.0", 8080, now));
        // 无窗口：不命中。
        assert!(!stop_grace_hit(None, "0.0.0.0", 8080, now));
    }

    // stop_server 记账 → get_status 查得到 → 端口确认释放/新进程接管后清掉。
    #[test]
    fn stop_grace_window_is_opened_and_cleared() {
        clear_stop_grace();
        begin_stop_grace("0.0.0.0", 8080);
        assert!(in_stop_grace("0.0.0.0", 8080));
        assert!(!in_stop_grace("0.0.0.0", 8081));

        clear_stop_grace();
        assert!(!in_stop_grace("0.0.0.0", 8080));
    }

    // ── get_status 状态迁移：运行判定与「编辑中的配置地址」解耦 ────────────
    // 回归场景：服务运行期间改监听端口 / 换配置，曾拿配置地址的「探不到」误判服务停止，
    // 日志实时刷「llama-server 已停止。」——与真正运行中的服务毫无关系。

    fn running_owned(run: (&str, u16), started: (&str, u16)) -> ServerStatus {
        ServerStatus {
            running: true,
            managed: true,
            pid: Some(4242),
            started_host: started.0.into(),
            started_port: started.1,
            run_host: run.0.into(),
            run_port: run.1,
            ..Default::default()
        }
    }

    #[test]
    fn watch_target_follows_started_addr_while_owned_process_alive() {
        // 进程在世：观察目标恒为服务启动地址，配置改成什么都不影响它的死活判定。
        assert_eq!(
            watch_target(true, Some(("0.0.0.0", 8080)), ("0.0.0.0", 9090)),
            ("0.0.0.0".to_string(), 8080)
        );
        // 无在管进程：看配置地址（外部服务检测 / 下次启动目标）。
        assert_eq!(
            watch_target(false, None, ("0.0.0.0", 9090)),
            ("0.0.0.0".to_string(), 9090)
        );
        // 启动地址记账缺失时兜底配置地址。
        assert_eq!(
            watch_target(true, None, ("0.0.0.0", 9090)),
            ("0.0.0.0".to_string(), 9090)
        );
    }

    #[test]
    fn advance_status_keeps_running_when_config_address_drifts() {
        // 运行中改端口/换配置：受管进程在世 → 观察目标仍是启动地址，服务照常应答 →
        // 不写「已停止」、不翻 running、归属不变。
        let mut st = running_owned(("0.0.0.0", 8080), ("0.0.0.0", 8080));
        let watch = watch_target(true, Some(("0.0.0.0", 8080)), ("0.0.0.0", 9090));
        assert_eq!(
            advance_status(&mut st, true, (watch.0.as_str(), watch.1), true, false),
            StatusLog::None
        );
        assert!(st.running);
        assert!(st.managed);
    }

    #[test]
    fn advance_status_still_reports_stop_of_owned_service_after_drift() {
        // 进程已死且配置已漂走：结论出自本应用的服务（结论地址 = 启动地址）→ 它确已结束，
        // 照实记「已停止」，不得因换过配置而漏报。
        let mut st = running_owned(("0.0.0.0", 8080), ("0.0.0.0", 8080));
        let watch = watch_target(false, Some(("0.0.0.0", 8080)), ("0.0.0.0", 9090));
        assert_eq!(
            advance_status(&mut st, false, (watch.0.as_str(), watch.1), false, false),
            StatusLog::Stopped
        );
        assert!(!st.running);
        assert!(!st.managed);
        assert!(st.started_host.is_empty());
    }

    #[test]
    fn advance_status_drops_external_verdict_silently_on_drift() {
        // 外部服务结论 + 换配置：只是换了个地址看，它并没有停——静默作废，绝不误报「已停止」。
        let mut st = ServerStatus {
            running: true,
            run_host: "0.0.0.0".into(),
            run_port: 8080,
            ..Default::default()
        };
        let watch = watch_target(false, None, ("0.0.0.0", 9090));
        assert_eq!(
            advance_status(&mut st, false, (watch.0.as_str(), watch.1), false, false),
            StatusLog::None
        );
        assert!(!st.running);
    }

    #[test]
    fn advance_status_logs_stop_only_when_watched_service_goes_away() {
        // 观察目标不变、确实不再应答：这份服务停了，记「已停止」（既有行为不回归）。
        let mut st = running_owned(("0.0.0.0", 8080), ("0.0.0.0", 8080));
        assert_eq!(
            advance_status(&mut st, false, ("0.0.0.0", 8080), false, false),
            StatusLog::Stopped
        );
        // 就绪翻入运行：记「已就绪」，结论地址锁定为服务地址。
        let mut st = ServerStatus::default();
        assert_eq!(
            advance_status(&mut st, true, ("0.0.0.0", 8080), true, false),
            StatusLog::Ready
        );
        assert!(st.running && st.managed);
        assert_eq!(st.run_host, "0.0.0.0");
        assert_eq!(st.run_port, 8080);
        // 外部翻入运行：记「检测到外部服务」，且不归本应用管（managed=false、pid 清空）。
        let mut st = ServerStatus::default();
        assert_eq!(
            advance_status(&mut st, false, ("0.0.0.0", 8080), true, false),
            StatusLog::External
        );
        assert!(st.running && !st.managed && st.pid.is_none());
    }

    #[test]
    fn advance_status_loading_and_grace_stay_silent() {
        // 加载中（进程在世、端口未就绪）：保持受管、保留 pid 与启动地址，不写日志。
        let mut st = ServerStatus {
            managed: true,
            pid: Some(4242),
            started_host: "0.0.0.0".into(),
            started_port: 8080,
            ..Default::default()
        };
        assert_eq!(
            advance_status(&mut st, true, ("0.0.0.0", 8080), false, false),
            StatusLog::None
        );
        assert!(!st.running && st.managed && st.pid.is_some());
        assert!(!st.started_host.is_empty());
        // 停止宽限期里端口还有应答：沉默、不翻 running（避免「外部服务」徽章误报）。
        let mut st = ServerStatus::default();
        assert_eq!(
            advance_status(&mut st, false, ("0.0.0.0", 8080), true, true),
            StatusLog::None
        );
        assert!(!st.running);
    }

    #[test]
    fn advance_status_external_takeover_clears_started_bookkeeping() {
        // 进程已死但端口仍应答（外部抢占 / liveness 一次假阴性）：本应用的启动记账必须
        // 整体清空，否则之后改端口/换配置的漂移分支会把这份外部结论误当成自己的服务、
        // 误报「已停止」——与本修复要消灭的假日志同类。
        let mut st = running_owned(("0.0.0.0", 8080), ("0.0.0.0", 8080));
        assert_eq!(
            advance_status(&mut st, false, ("0.0.0.0", 8080), true, false),
            StatusLog::None
        );
        assert!(st.running && !st.managed && st.pid.is_none());
        assert!(st.started_host.is_empty() && st.started_port == 0);
        // 随后改端口/换配置：旧结论静默作废，不写「已停止」。
        assert_eq!(
            advance_status(&mut st, false, ("0.0.0.0", 9090), false, false),
            StatusLog::None
        );
        assert!(!st.running);
    }

    #[test]
    fn align_display_points_at_tracked_service_then_config() {
        let config = ServerConfig {
            host: "0.0.0.0".into(),
            port: 9090,
            ..Default::default()
        };
        // 运行中：指向结论地址（服务真实所在，改配置也不漂）。
        let mut st = running_owned(("0.0.0.0", 8080), ("0.0.0.0", 8080));
        align_display(&mut st, &config);
        assert_eq!((st.host.as_str(), st.port), ("0.0.0.0", 8080));
        assert_eq!(st.url, "http://0.0.0.0:8080");
        // 加载中（受管未就绪）：指向启动地址。
        let mut st = ServerStatus {
            managed: true,
            pid: Some(4242),
            started_host: "0.0.0.0".into(),
            started_port: 8080,
            ..Default::default()
        };
        align_display(&mut st, &config);
        assert_eq!((st.host.as_str(), st.port), ("0.0.0.0", 8080));
        // 无跟踪对象：指向当前配置地址（预览目标正确）。
        let mut st = ServerStatus::default();
        align_display(&mut st, &config);
        assert_eq!((st.host.as_str(), st.port), ("0.0.0.0", 9090));
        assert_eq!(st.url, "http://0.0.0.0:9090");
    }

    #[test]
    fn stop_grace_addr_prefers_started_addr() {
        // 运行中改过端口/换过配置：宽限窗口必须罩住启动地址（真正被停止的监听器），
        // 而不是跟着配置漂走的显示地址。
        let st = running_owned(("0.0.0.0", 8080), ("0.0.0.0", 8080));
        assert_eq!(stop_grace_addr(&st), ("0.0.0.0", 8080));
        // 没有启动记账时退回当前显示地址（防御路径）。
        let st = ServerStatus {
            host: "0.0.0.0".into(),
            port: 9090,
            ..Default::default()
        };
        assert_eq!(stop_grace_addr(&st), ("0.0.0.0", 9090));
    }

    #[test]
    fn keep_awake_should_hold_truth_table() {
        // manual || (with_server && server_running) 的全部 8 种布尔组合。
        assert!(!keep_awake::should_hold(false, false, false));
        assert!(!keep_awake::should_hold(false, false, true));
        assert!(!keep_awake::should_hold(false, true, false));
        assert!(keep_awake::should_hold(false, true, true));
        assert!(keep_awake::should_hold(true, false, false));
        assert!(keep_awake::should_hold(true, false, true));
        assert!(keep_awake::should_hold(true, true, false));
        assert!(keep_awake::should_hold(true, true, true));
    }

    #[test]
    fn keep_awake_settings_fields_serde_default_and_round_trip() {
        // 旧 settings.json 不含新字段：三个都缺省为 false（serde 与手写 Default 同源）。
        let legacy: AppSettings =
            serde_json::from_str(r#"{"update_proxy":"","auto_check_updates":false}"#)
                .expect("parse legacy settings");
        assert!(!legacy.keep_awake_manual);
        assert!(!legacy.keep_awake_with_server);
        assert!(!legacy.keep_awake_display);
        assert!(!AppSettings::default().keep_awake_manual);
        assert!(!AppSettings::default().keep_awake_with_server);
        assert!(!AppSettings::default().keep_awake_display);

        // 三字段 true / false / true 序列化再反序列化，值保持。
        let settings = AppSettings {
            keep_awake_manual: true,
            keep_awake_with_server: false,
            keep_awake_display: true,
            ..AppSettings::default()
        };
        let text = serde_json::to_string(&settings).expect("serialize settings");
        let parsed: AppSettings = serde_json::from_str(&text).expect("parse settings");
        assert!(parsed.keep_awake_manual);
        assert!(!parsed.keep_awake_with_server);
        assert!(parsed.keep_awake_display);

        // 新增的时长字段：旧文件缺省为 0 / None，写入非零值后往返保持。
        assert_eq!(legacy.keep_awake_duration_minutes, 0);
        assert_eq!(legacy.keep_awake_until, None);
        assert_eq!(AppSettings::default().keep_awake_duration_minutes, 0);
        let timed = AppSettings {
            keep_awake_duration_minutes: 45,
            keep_awake_until: Some(1_800_000_000),
            ..AppSettings::default()
        };
        let text = serde_json::to_string(&timed).expect("serialize timed settings");
        let parsed: AppSettings = serde_json::from_str(&text).expect("parse timed settings");
        assert_eq!(parsed.keep_awake_duration_minutes, 45);
        assert_eq!(parsed.keep_awake_until, Some(1_800_000_000));
    }

    #[test]
    fn keep_awake_duration_selection_and_validation() {
        // 未开启一律落在「关闭」；预设值勾对应档；非预设的自定义分钟数勾「自定义」。
        assert_eq!(keep_awake_active_key(false, 30), KEEP_AWAKE_OFF_KEY);
        assert_eq!(keep_awake_active_key(true, 0), 0);
        assert_eq!(keep_awake_active_key(true, 720), 720);
        assert_eq!(keep_awake_active_key(true, 45), KEEP_AWAKE_CUSTOM_KEY);
        assert_eq!(keep_awake_active_key(true, -1), KEEP_AWAKE_CUSTOM_KEY);

        // 自定义输入边界：0（永久哨兵）与负值（关闭哨兵）都不合法，上限 24 小时。
        assert!(!keep_awake::valid_custom_minutes(0));
        assert!(!keep_awake::valid_custom_minutes(-1));
        assert!(keep_awake::valid_custom_minutes(1));
        assert!(keep_awake::valid_custom_minutes(keep_awake::MAX_MINUTES));
        assert!(!keep_awake::valid_custom_minutes(
            keep_awake::MAX_MINUTES + 1
        ));

        // 时长项与文案兜底必须一一对应，漏一个就会让菜单项缺字。
        assert_eq!(KEEP_AWAKE_PRESETS.len(), DEFAULT_KEEP_AWAKE_LABELS.len());
        assert_eq!(KEEP_AWAKE_PRESETS[0], KEEP_AWAKE_OFF_KEY);
        assert_eq!(
            KEEP_AWAKE_PRESETS[KEEP_AWAKE_PRESETS.len() - 1],
            KEEP_AWAKE_CUSTOM_KEY
        );
    }

    #[test]
    fn keep_awake_tray_labels_length_must_match_presets() {
        // 只有恰好九段文案才允许重建菜单：少一项会静默退回英文、多一项会被截断，
        // 二者都会让菜单文案与实际时长错位。
        assert!(validate_keep_awake_labels_len(KEEP_AWAKE_PRESETS.len()).is_ok());
        for wrong in [
            0,
            1,
            KEEP_AWAKE_PRESETS.len() - 1,
            KEEP_AWAKE_PRESETS.len() + 1,
        ] {
            assert!(
                validate_keep_awake_labels_len(wrong).is_err(),
                "文案数量 {wrong} 不该通过"
            );
        }
    }

    #[test]
    fn keep_awake_menu_has_exactly_one_active_item() {
        // 九项是单选组：active 必须命中 presets 中恰好一项。命中 0 项会零勾，
        // 对齐漏项或命中多项就会留下「关闭 + 时长」双勾。
        for manual in [false, true] {
            for minutes in [
                i64::MIN,
                -999,
                -2,
                -1,
                0,
                1,
                29,
                30,
                60,
                120,
                180,
                360,
                720,
                721,
                1440,
                1441,
                i64::MAX,
            ] {
                let active = keep_awake_active_key(manual, minutes);
                let hits = KEEP_AWAKE_PRESETS
                    .iter()
                    .filter(|key| **key == active)
                    .count();
                assert_eq!(
                    hits, 1,
                    "manual={manual} minutes={minutes} 得到 active={active}，命中 {hits} 项"
                );
            }
        }
        // presets 本身不能有重复键，否则同一时长会对应两个菜单项。
        let mut sorted = KEEP_AWAKE_PRESETS.to_vec();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), KEEP_AWAKE_PRESETS.len());
    }

    #[test]
    fn keep_awake_tray_ids_round_trip() {
        // ID 生成与解析必须同源：解析失败时不调用 set_manual，只能靠点击后的统一对齐兜底。
        for key in KEEP_AWAKE_PRESETS {
            let id = keep_awake_item_id(key);
            assert!(is_keep_awake_group_id(&id), "{id} 应属于单选组");
            if key == KEEP_AWAKE_CUSTOM_KEY {
                assert_eq!(id, TRAY_ID_KEEP_AWAKE_CUSTOM);
                assert_eq!(keep_awake_minutes_from_id(&id), None);
            } else {
                assert_eq!(keep_awake_minutes_from_id(&id), Some(key));
            }
        }
        for unrelated in [
            TRAY_ID_SHOW,
            TRAY_ID_QUIT,
            TRAY_ID_METRICS,
            "tray-keep-awake-min-",
            "tray-keep-awake-min-abc",
            "tray-keep-awake-min-999999999999999999999999",
        ] {
            assert_eq!(keep_awake_minutes_from_id(unrelated), None);
        }
        assert!(!is_keep_awake_group_id(TRAY_ID_SHOW));
        assert!(is_keep_awake_group_id(TRAY_ID_KEEP_AWAKE_CUSTOM));
        // 前缀命中但数字非法：仍属单选组，事件结束必须照常对齐勾选态。
        assert!(is_keep_awake_group_id("tray-keep-awake-min-abc"));
    }

    #[test]
    fn runtime_server_names_are_ranked() {
        use crate::runtimes::server_rank;
        assert_eq!(server_rank("llama-serve.exe"), Some(0));
        assert_eq!(server_rank("LLAMA-SERVE.EXE"), Some(0));
        assert_eq!(server_rank("llama-serve"), Some(0));
        assert_eq!(server_rank("llama-server.exe"), Some(1));
        assert_eq!(server_rank("llama-server"), Some(1));
        assert_eq!(server_rank("server.exe"), Some(2));
        assert_eq!(server_rank("llama-cli.exe"), None);
        assert_eq!(server_rank("llama-server-model.gguf"), None);
    }

    #[test]
    fn runtime_version_line_parses_official_and_legacy() {
        use crate::runtimes::parse_version_line;
        let official = parse_version_line(
            "llama_model_loader: loaded meta data\nbuild: 90 (908a9e5) with GNU 11.4.0 for Linux aarch64\n",
        )
        .expect("官方版本行应可解析");
        assert_eq!(official.build, "90");
        assert_eq!(official.commit, "908a9e5");

        let legacy = parse_version_line("version: 0 (unknown)").expect("旧版版本行应可解析");
        assert_eq!(legacy.build, "0");
        assert_eq!(legacy.commit, "unknown");

        let build_only = parse_version_line("build: b5412").expect("只有 build 也要解析");
        assert_eq!(build_only.build, "b5412");
        assert!(build_only.commit.is_empty());

        // 新版格式：语义化版本 + 括号内 build/commit，build 取构建号而非 1.1.0-dev。
        let modern = parse_version_line(
            "version: 1.1.0-dev (build 12939, commit 0df40737c)\nbuilt with Clang 22.1.8 for Windows x86_64\n",
        )
        .expect("新版版本行应可解析");
        assert_eq!(modern.build, "12939");
        assert_eq!(modern.commit, "0df40737c");
        assert_eq!(
            modern.line,
            "version: 1.1.0-dev (build 12939, commit 0df40737c)"
        );

        // build: 键名 + 括号内带冒号的变体同样取构建号。
        let build_key = parse_version_line("build: 1.1.0-dev (build: 12939, commit: abc1234)")
            .expect("build 键新格式应可解析");
        assert_eq!(build_key.build, "12939");
        assert_eq!(build_key.commit, "abc1234");

        // 括号内只有 build 没有 commit：commit 留空。
        let no_commit =
            parse_version_line("version: 1.1.0-dev (build 12939)").expect("无 commit 应可解析");
        assert_eq!(no_commit.build, "12939");
        assert!(no_commit.commit.is_empty());

        assert!(parse_version_line("no build info here").is_none());
    }

    #[test]
    fn runtime_executable_is_stored_relative_to_root() {
        use crate::runtimes::relative_to_root;
        use std::path::Path;
        assert_eq!(
            relative_to_root(
                Path::new("runtimes/b12399-win-vulkan-x64"),
                Path::new("runtimes/b12399-win-vulkan-x64/llama-serve.exe"),
            ),
            "llama-serve.exe"
        );
        // 不在目录内则保留外部路径，不强求把程序搬进 root。
        assert_eq!(
            relative_to_root(Path::new("runtimes/a"), Path::new("opt/llama/llama-server")),
            "opt/llama/llama-server"
        );
    }

    #[test]
    fn runtime_ids_stay_unique_for_duplicate_names() {
        use crate::runtimes::{unique_id, RuntimeEntry};
        let existing: Vec<RuntimeEntry> = serde_json::from_str(
            r#"[{"id":"llama-cpp","name":"llama.cpp","root":"F:/x","exe":"llama-serve.exe"}]"#,
        )
        .expect("最小条目应可解析");
        assert_eq!(unique_id("llama.cpp", &existing), "llama-cpp-2");
        assert_eq!(unique_id("ik llama", &existing), "ik-llama");
        // 纯中文名会退化成固定前缀，仍必须唯一。
        assert_eq!(unique_id("本地构建", &existing), "runtime");
    }

    #[test]
    fn runtime_adopted_name_prefers_top_folder() {
        use crate::runtimes::adopted_name;
        use std::path::Path;
        assert_eq!(
            adopted_name(
                Path::new("runtimes/b12399-win-vulkan-x64"),
                Path::new("runtimes/b12399-win-vulkan-x64/llama-serve.exe"),
            ),
            "b12399-win-vulkan-x64"
        );
        // 根目录取不到名字时退回可执行文件名。
        assert_eq!(
            adopted_name(Path::new("/"), Path::new("/llama-server")),
            "llama-server"
        );
    }

    #[test]
    fn runtime_sources_have_unique_ids_and_repos() {
        let mut ids = std::collections::HashSet::new();
        for source in crate::sources::sources() {
            assert!(ids.insert(source.info.id));
            assert!(source.info.repo.contains('/'));
            assert!(source.info.kind == "official" || source.info.kind == "fork");
        }
    }

    #[test]
    fn runtime_asset_labels_describe_backend() {
        use crate::sources::asset_label;
        assert_eq!(asset_label("llama-b1-bin-win-vulkan-x64.zip"), "Vulkan");
        assert_eq!(
            asset_label("llama-b1-bin-win-cuda-12.4-x64.zip"),
            "CUDA 12.4"
        );
        assert_eq!(
            asset_label("llama-b1370-windows-rocm-gfx110X-x64.zip"),
            "ROCm gfx110X"
        );
        assert_eq!(
            asset_label("ik_llama-main-b1-bin-win-cpu-x64-avx512.zip"),
            "CPU · AVX512"
        );
    }

    #[test]
    fn runtime_asset_platform_filter_skips_helpers_and_wrong_arch() {
        use crate::sources::asset_matches_platform;
        assert!(!asset_matches_platform(
            "cudart-llama-bin-win-cuda-12.4-x64.zip"
        ));
        assert!(!asset_matches_platform("llama-b1-bin-win-cpu-x64.tar.gz"));
        #[cfg(target_os = "windows")]
        {
            assert!(asset_matches_platform("llama-b1-bin-win-cpu-x64.zip"));
            assert!(!asset_matches_platform("llama-b1-bin-ubuntu-x64.zip"));
            assert!(!asset_matches_platform("llama-b1-bin-win-cpu-arm64.zip"));
        }
    }

    #[test]
    fn runtime_cudart_asset_matches_version_and_suffix() {
        use crate::sources::{find_cudart_asset, GhAsset, GhRelease};
        let release = GhRelease {
            tag_name: "b1".into(),
            name: None,
            draft: false,
            prerelease: false,
            published_at: None,
            assets: vec![
                GhAsset {
                    name: "llama-b1-bin-win-cuda-12.4-x64.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
                GhAsset {
                    name: "llama-b1-bin-win-cuda-13.5-x64.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
                GhAsset {
                    name: "cudart-llama-bin-win-cuda-12.4-x64.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
            ],
        };
        assert_eq!(
            find_cudart_asset(&release, &release.assets[0]).map(|asset| asset.name.as_str()),
            Some("cudart-llama-bin-win-cuda-12.4-x64.zip")
        );
        assert!(find_cudart_asset(&release, &release.assets[1]).is_none());
    }

    #[test]
    fn runtime_install_folder_name_is_sanitized() {
        use crate::sources::safe_folder_name;
        assert_eq!(
            safe_folder_name("llama-b1-bin-win-vulkan-x64.zip"),
            "llama-b1-bin-win-vulkan-x64"
        );
        assert_eq!(safe_folder_name("a b:c.zip"), "a-b-c");
    }

    #[test]
    fn runtime_store_defaults_apply_to_legacy_entries() {
        use crate::runtimes::RuntimeStore;
        let store: RuntimeStore = serde_json::from_str(
            r#"{"runtimes":[{"id":"a","name":"A","root":"F:/x","exe":"llama-serve.exe"}]}"#,
        )
        .expect("缺省字段应可解析");
        assert_eq!(store.schema, 1);
        assert!(!store.classified);
        assert_eq!(store.runtimes[0].kind, "fork");
        assert_eq!(store.runtimes[0].update_channel, "stable");
        assert!(!store.runtimes[0].managed);
        assert_eq!(store.runtimes[0].backend, "");
    }

    #[test]
    fn runtime_classification_marks_official_folders_only() {
        use crate::runtimes::{classify_existing, RuntimeEntry, RuntimeStore};
        fn entry(id: &str, exe: &str, kind: &str) -> RuntimeEntry {
            RuntimeEntry {
                id: id.to_string(),
                name: id.to_string(),
                family: String::new(),
                kind: kind.to_string(),
                root: "F:/".to_string(),
                exe: exe.to_string(),
                managed: false,
                build: String::new(),
                version_line: String::new(),
                commit: String::new(),
                backend: String::new(),
                update_channel: "stable".into(),
                source: None,
                added_at: 0,
            }
        }
        let mut store = RuntimeStore::default();
        store
            .runtimes
            .push(entry("llama", "F:/llama/llama-server.exe", "custom"));
        store
            .runtimes
            .push(entry("turbo", "F:/llama-turbo/llama-server.exe", "custom"));
        store.runtimes.push(entry(
            "cpp",
            "D:/src/llama.cpp/build/bin/llama-server.exe",
            "custom",
        ));
        store
            .runtimes
            .push(entry("fork", "F:/llama/llama-server.exe", "fork"));
        classify_existing(&mut store);
        assert_eq!(store.runtimes[0].kind, "official");
        assert_eq!(store.runtimes[0].family, "llama.cpp");
        assert_eq!(store.runtimes[1].kind, "custom");
        assert_eq!(store.runtimes[2].kind, "official");
        assert_eq!(store.runtimes[3].kind, "fork");
    }

    fn test_temp_dir(label: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "oh-my-llama-test-{label}-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir).expect("create temp test dir");
        dir
    }

    /// 构造最小可解压的无压缩（STORE）单文件 ZIP，避免在测试里引入额外 zip 压缩特性。
    fn make_stored_zip(entries: &[(&str, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut central = Vec::new();
        for &(name, data) in entries {
            let name_bytes = name.as_bytes();
            let offset = out.len() as u32;
            let len = data.len() as u32;
            let crc = crc32_ieee(data);

            // Local file header
            out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
            out.extend_from_slice(&20u16.to_le_bytes()); // version needed
            out.extend_from_slice(&0u16.to_le_bytes()); // flags
            out.extend_from_slice(&0u16.to_le_bytes()); // compression = STORE
            out.extend_from_slice(&0u16.to_le_bytes()); // mod time
            out.extend_from_slice(&0u16.to_le_bytes()); // mod date
            out.extend_from_slice(&crc.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            out.extend_from_slice(&0u16.to_le_bytes()); // extra len
            out.extend_from_slice(name_bytes);
            out.extend_from_slice(data);

            // Central directory header
            central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
            central.extend_from_slice(&20u16.to_le_bytes()); // version made by
            central.extend_from_slice(&20u16.to_le_bytes()); // version needed
            central.extend_from_slice(&0u16.to_le_bytes()); // flags
            central.extend_from_slice(&0u16.to_le_bytes()); // compression = STORE
            central.extend_from_slice(&0u16.to_le_bytes()); // mod time
            central.extend_from_slice(&0u16.to_le_bytes()); // mod date
            central.extend_from_slice(&crc.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&len.to_le_bytes());
            central.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes());
            central.extend_from_slice(&0u16.to_le_bytes()); // extra len
            central.extend_from_slice(&0u16.to_le_bytes()); // comment len
            central.extend_from_slice(&0u16.to_le_bytes()); // disk number
            central.extend_from_slice(&0u16.to_le_bytes()); // internal attr
            central.extend_from_slice(&0u32.to_le_bytes()); // external attr
            central.extend_from_slice(&offset.to_le_bytes());
            central.extend_from_slice(name_bytes);
        }
        let cd_offset = out.len() as u32;
        let cd_size = central.len() as u32;
        out.extend_from_slice(&central);

        // End of central directory
        out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        out.extend_from_slice(&cd_size.to_le_bytes());
        out.extend_from_slice(&cd_offset.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out
    }

    fn crc32_ieee(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320u32 & mask);
            }
        }
        !crc
    }

    #[test]
    fn path_key_normalizes_dot_redundant_trailing_and_unc_prefix() {
        let expected = path_key("F:/llama/llama-server.exe");
        assert_eq!(expected, path_key(r"\\?\F:\llama\.\llama-server.exe"));
        assert_eq!(expected, path_key("F:\\llama\\\\.//llama-server.exe"));
        assert_eq!(path_key("F:\\llama\\dir\\"), path_key("f:/llama/./dir"));
        assert_eq!(
            path_key(r"\\?\UNC\server\share\llama\"),
            path_key("//server/share/./llama")
        );
        assert_eq!(path_key("F:\\"), "f:/");
        assert_eq!(path_key("/"), "/");
    }

    #[test]
    fn runtime_store_checked_refuses_corrupted_file_and_saves_atomically() {
        use crate::runtimes::{load_store_checked, save_store, RuntimeEntry, RuntimeStore};
        let dir = test_temp_dir("store");
        let path = dir.join("runtimes.json");

        // 不存在时返回空清单。
        let fresh = load_store_checked(&path).expect("missing file should yield default store");
        assert!(fresh.runtimes.is_empty());

        // 损坏 JSON 或空文件必须报错拒绝覆盖。
        std::fs::write(&path, "{broken json").expect("write corrupted file");
        assert!(load_store_checked(&path).is_err());
        std::fs::write(&path, "   ").expect("write empty file");
        assert!(load_store_checked(&path).is_err());

        // 原子写盘后无临时文件残留，且可往返读取。
        let mut store = RuntimeStore::default();
        store.runtimes.push(RuntimeEntry {
            id: "r1".into(),
            name: "R1".into(),
            family: "llama.cpp".into(),
            kind: "official".into(),
            root: "F:/r1".into(),
            exe: "llama-server.exe".into(),
            managed: true,
            build: "100".into(),
            version_line: "version: 100 (abc)".into(),
            commit: "abc".into(),
            backend: "CUDA".into(),
            update_channel: "prerelease".into(),
            source: None,
            added_at: 1,
        });
        save_store(&path, &store).expect("atomic save should succeed");
        let loaded = load_store_checked(&path).expect("saved store should load");
        assert_eq!(loaded.runtimes, store.runtimes);
        assert_eq!(loaded.runtimes[0].update_channel, "prerelease");
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_version_line_ignores_cuda_driver_version() {
        use crate::runtimes::parse_version_line;
        let sample = "\
ggml_cuda_init: found 1 CUDA devices:\n\
CUDA Driver Version: 12.6 / Runtime Version: 12.4\n\
version: 5412 (deadbeef)\n";
        let parsed = parse_version_line(sample).expect("should parse real version line");
        assert_eq!(parsed.build, "5412");
        assert_eq!(parsed.commit, "deadbeef");

        assert!(parse_version_line("CUDA Driver Version: 12.6").is_none());
        assert!(parse_version_line("Runtime Version: 12.4").is_none());
    }

    #[test]
    fn runtime_probe_version_checks_exit_status() {
        use crate::runtimes::probe_version;
        let dir = test_temp_dir("probe");

        #[cfg(windows)]
        let (fail_script, ok_script) = {
            let fail = dir.join("fail.cmd");
            std::fs::write(
                &fail,
                "@echo off\r\necho missing dll 1>&2\r\nexit /b 42\r\n",
            )
            .expect("write fail script");
            let ok = dir.join("ok.cmd");
            std::fs::write(
                &ok,
                "@echo off\r\necho CUDA Driver Version: 12.6\r\necho version: 5412 (cafebabe)\r\nexit /b 0\r\n",
            )
            .expect("write ok script");
            (fail, ok)
        };

        #[cfg(not(windows))]
        let (fail_script, ok_script) = {
            use std::os::unix::fs::PermissionsExt;
            let fail = dir.join("fail.sh");
            std::fs::write(&fail, "#!/bin/sh\necho missing lib >&2\nexit 42\n")
                .expect("write fail script");
            std::fs::set_permissions(&fail, std::fs::Permissions::from_mode(0o755)).unwrap();
            let ok = dir.join("ok.sh");
            std::fs::write(
                &ok,
                "#!/bin/sh\necho 'CUDA Driver Version: 12.6'\necho 'version: 5412 (cafebabe)'\nexit 0\n",
            )
            .expect("write ok script");
            std::fs::set_permissions(&ok, std::fs::Permissions::from_mode(0o755)).unwrap();
            (fail, ok)
        };

        let fail_res = probe_version(&fail_script);
        assert!(!fail_res.ok, "non-zero exit must report ok = false");
        assert!(fail_res.error.contains("42"));

        let ok_res = probe_version(&ok_script);
        assert!(ok_res.ok);
        assert_eq!(ok_res.build, "5412");
        assert_eq!(ok_res.commit, "cafebabe");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_scan_candidates_nested_and_skips_ignored_dirs() {
        use crate::runtimes::scan_candidates;
        let dir = test_temp_dir("scan");
        let nested = dir.join("bin").join("Release");
        let too_deep = dir.join("a").join("b").join("c");
        let git_dir = dir.join(".git");
        let cmake_dir = dir.join("CMakeFiles");
        std::fs::create_dir_all(&nested).unwrap();
        std::fs::create_dir_all(&too_deep).unwrap();
        std::fs::create_dir_all(&git_dir).unwrap();
        std::fs::create_dir_all(&cmake_dir).unwrap();

        let hit = nested.join("llama-server.exe");
        std::fs::write(&hit, b"").unwrap();
        std::fs::write(too_deep.join("llama-server.exe"), b"").unwrap();
        std::fs::write(git_dir.join("llama-server.exe"), b"").unwrap();
        std::fs::write(cmake_dir.join("llama-server.exe"), b"").unwrap();

        let found = scan_candidates(&dir);
        assert_eq!(found, vec![hit]);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_infer_backend_uses_dlls_and_path_tokens() {
        use crate::runtimes::infer_backend;
        let dir = test_temp_dir("backend");

        let cuda_dir = dir.join("b1-cuda-12.4-x64");
        std::fs::create_dir_all(&cuda_dir).unwrap();
        let cuda_exe = cuda_dir.join("llama-server.exe");
        std::fs::write(&cuda_exe, b"").unwrap();
        std::fs::write(cuda_dir.join("ggml-cuda.dll"), b"").unwrap();
        std::fs::write(cuda_dir.join("ggml-cpu.dll"), b"").unwrap();
        assert_eq!(infer_backend(Some(&cuda_exe), &cuda_dir), "CUDA 12.4");

        let vk_dir = dir.join("custom-vk");
        std::fs::create_dir_all(&vk_dir).unwrap();
        let vk_exe = vk_dir.join("llama-server.exe");
        std::fs::write(&vk_exe, b"").unwrap();
        std::fs::write(vk_dir.join("ggml-vulkan.dll"), b"").unwrap();
        assert_eq!(infer_backend(Some(&vk_exe), &vk_dir), "Vulkan");

        let cpu_dir = dir.join("cpu-only");
        std::fs::create_dir_all(&cpu_dir).unwrap();
        let cpu_exe = cpu_dir.join("llama-server.exe");
        std::fs::write(&cpu_exe, b"").unwrap();
        std::fs::write(cpu_dir.join("ggml-cpu-haswell.dll"), b"").unwrap();
        assert_eq!(infer_backend(Some(&cpu_exe), &cpu_dir), "CPU");

        // 含子串 `hip` 的无关目录名 `shipping` 不得误判为 HIP。
        let ship_dir = dir.join("shipping-build");
        std::fs::create_dir_all(&ship_dir).unwrap();
        assert_eq!(infer_backend(None, &ship_dir), "");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_adopted_name_skips_generic_subfolders() {
        use crate::runtimes::adopted_name;
        use std::path::Path;
        assert_eq!(
            adopted_name(
                Path::new("D:/src/llama.cpp/build/bin/Release"),
                Path::new("D:/src/llama.cpp/build/bin/Release/llama-server.exe"),
            ),
            "llama.cpp"
        );
        assert_eq!(
            adopted_name(
                Path::new("D:/llama-vulkan/x64/Debug"),
                Path::new("D:/llama-vulkan/x64/Debug/llama-server.exe"),
            ),
            "llama-vulkan"
        );
        assert_eq!(
            adopted_name(
                Path::new("F:/build"),
                Path::new("F:/build/llama-server.exe"),
            ),
            "build"
        );
    }

    #[test]
    fn runtime_update_and_remove_enforce_validation_and_safety() {
        use crate::runtimes::{
            remove_runtime_in_store, update_runtime_in_store, validate_deletable_runtime_dir,
            ProbeResult, RuntimeEntry, RuntimeStore, UpdateRuntimeInput,
        };
        use std::path::Path;

        let dir = test_temp_dir("manage");
        let rt1_dir = dir.join("rt1");
        let rt2_dir = dir.join("rt2");
        let rt1_new = dir.join("rt1-new");
        std::fs::create_dir_all(&rt1_dir).unwrap();
        std::fs::create_dir_all(&rt2_dir).unwrap();
        std::fs::create_dir_all(&rt1_new).unwrap();
        let rt1_exe = rt1_dir.join("llama-server.exe");
        let rt2_exe = rt2_dir.join("llama-server.exe");
        let rt1_new_exe = rt1_new.join("llama-serve.exe");
        std::fs::write(&rt1_exe, b"").unwrap();
        std::fs::write(&rt2_exe, b"").unwrap();
        std::fs::write(&rt1_new_exe, b"").unwrap();

        let mut store = RuntimeStore::default();
        store.runtimes.push(RuntimeEntry {
            id: "rt1".into(),
            name: "RT1".into(),
            family: String::new(),
            kind: "custom".into(),
            root: rt1_dir.to_string_lossy().replace('\\', "/"),
            exe: "llama-server.exe".into(),
            managed: true,
            build: "100".into(),
            version_line: "version: 100 (aaa)".into(),
            commit: "aaa".into(),
            backend: String::new(),
            update_channel: "stable".into(),
            source: None,
            added_at: 1,
        });
        store.runtimes.push(RuntimeEntry {
            id: "rt2".into(),
            name: "RT2".into(),
            family: String::new(),
            kind: "fork".into(),
            root: rt2_dir.to_string_lossy().replace('\\', "/"),
            exe: "llama-server.exe".into(),
            managed: false,
            build: String::new(),
            version_line: String::new(),
            commit: String::new(),
            backend: String::new(),
            update_channel: "stable".into(),
            source: None,
            added_at: 2,
        });

        // 冲突路径拒绝更新。
        let dup_err = update_runtime_in_store(
            &mut store,
            &UpdateRuntimeInput {
                id: "rt1".into(),
                name: "RT1".into(),
                family: "llama.cpp".into(),
                kind: "official".into(),
                root: rt2_dir.to_string_lossy().into_owned(),
                exe: "llama-server.exe".into(),
                backend: "Vulkan".into(),
                update_channel: "stable".into(),
                source: None,
                probe: None,
            },
            &rt2_dir,
            &rt2_exe,
            None,
        );
        assert!(dup_err.is_err());

        // 重定位时失败的探测会清空旧版本残留字段。
        let updated = update_runtime_in_store(
            &mut store,
            &UpdateRuntimeInput {
                id: "rt1".into(),
                name: "RT1 Edited".into(),
                family: "llama.cpp".into(),
                kind: "official".into(),
                root: rt1_new.to_string_lossy().into_owned(),
                exe: "llama-serve.exe".into(),
                backend: "CUDA".into(),
                update_channel: "stable".into(),
                source: None,
                probe: None,
            },
            &rt1_new,
            &rt1_new_exe,
            Some(ProbeResult::default()),
        )
        .expect("valid update should succeed");
        assert_eq!(updated.name, "RT1 Edited");
        assert_eq!(updated.build, "");
        assert_eq!(updated.backend, "CUDA");

        // 被配置占用时拒绝移除。
        let configs = vec![(
            "我的配置".into(),
            rt1_new_exe.to_string_lossy().into_owned(),
        )];
        assert!(remove_runtime_in_store(&mut store, "rt1", &configs, None, false).is_err());

        // 正在作为受管进程运行时拒绝移除。
        let running = rt1_new_exe.to_string_lossy().into_owned();
        assert!(remove_runtime_in_store(&mut store, "rt1", &[], Some(&running), true).is_err());

        // 非托管条目即便传 delete_files=true 也绝不删除磁盘目录。
        remove_runtime_in_store(&mut store, "rt2", &[], None, true)
            .expect("unmanaged remove should succeed");
        assert!(
            rt2_dir.exists(),
            "unmanaged runtime dir must remain on disk"
        );

        // 托管条目传 delete_files=true 时删除目录并移出清单。
        remove_runtime_in_store(&mut store, "rt1", &[], None, true)
            .expect("managed remove with delete_files should succeed");
        assert!(!rt1_new.exists(), "managed runtime dir should be deleted");
        assert!(store.runtimes.is_empty());

        // 删除目录边界校验：拒绝空路径、相对路径、盘符根与当前工作目录。
        assert!(validate_deletable_runtime_dir(Path::new("")).is_err());
        assert!(validate_deletable_runtime_dir(Path::new("relative/dir")).is_err());
        #[cfg(windows)]
        assert!(validate_deletable_runtime_dir(Path::new("C:\\")).is_err());
        #[cfg(not(windows))]
        assert!(validate_deletable_runtime_dir(Path::new("/")).is_err());
        if let Ok(cwd) = std::env::current_dir() {
            assert!(validate_deletable_runtime_dir(&cwd).is_err());
        }

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn migrate_configs_in_store_updates_matching_configs_only() {
        let mut store = ConfigStore::default();
        store.configs.insert(
            "cfg-b".into(),
            ServerConfig {
                llama_server_path: r"F:\llama-old\.\llama-server.exe".into(),
                ..Default::default()
            },
        );
        store.configs.insert(
            "cfg-a".into(),
            ServerConfig {
                llama_server_path: "f:/llama-old/LLAMA-SERVER.EXE".into(),
                ..Default::default()
            },
        );
        store.configs.insert(
            "cfg-other".into(),
            ServerConfig {
                llama_server_path: "F:/llama-other/llama-server.exe".into(),
                ..Default::default()
            },
        );

        let updated = migrate_configs_in_store(
            &mut store,
            "F:/llama-old/llama-server.exe",
            "F:/llama-new/llama-serve.exe",
        );
        assert_eq!(updated, vec!["cfg-a".to_string(), "cfg-b".to_string()]);
        assert_eq!(
            store.configs["cfg-a"].llama_server_path,
            "F:/llama-new/llama-serve.exe"
        );
        assert_eq!(
            store.configs["cfg-b"].llama_server_path,
            "F:/llama-new/llama-serve.exe"
        );
        assert_eq!(
            store.configs["cfg-other"].llama_server_path,
            "F:/llama-other/llama-server.exe"
        );
    }

    #[test]
    fn runtime_extract_zip_enforces_size_and_entry_limits() {
        use crate::sources::extract_zip_with_limits;
        use std::sync::atomic::AtomicBool;

        let dir = test_temp_dir("zip");
        let zip_path = dir.join("test.zip");
        let data = make_stored_zip(&[
            ("sub/hello.txt", b"hello world!"),
            ("sub/second.txt", b"1234567890"),
        ]);
        std::fs::write(&zip_path, data).unwrap();
        let cancel = AtomicBool::new(false);

        // 单文件超限拒绝。
        let out_small_entry = dir.join("out1");
        assert!(
            extract_zip_with_limits(&zip_path, &out_small_entry, &cancel, 5, 1024, 10).is_err()
        );

        // 总大小超限拒绝。
        let out_small_total = dir.join("out2");
        assert!(
            extract_zip_with_limits(&zip_path, &out_small_total, &cancel, 1024, 15, 10).is_err()
        );

        // 条目数超限拒绝。
        let out_small_count = dir.join("out3");
        assert!(
            extract_zip_with_limits(&zip_path, &out_small_count, &cancel, 1024, 1024, 1).is_err()
        );

        // 正常范围内成功解压。
        let out_ok = dir.join("out_ok");
        extract_zip_with_limits(&zip_path, &out_ok, &cancel, 1024, 1024, 10)
            .expect("valid zip within limits should extract");
        assert_eq!(
            std::fs::read_to_string(out_ok.join("sub/hello.txt")).unwrap(),
            "hello world!"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_platform_ik_filter_and_recommendations_match_rules() {
        use crate::sources::{
            asset_label, find_cudart_asset, ik_asset_allowed, is_recommended_asset, GhAsset,
            GhRelease,
        };

        // 通用包不再返回硬编码中文「通用」。
        assert_eq!(asset_label("llama-b1-bin-win-x64.zip"), "");
        assert_eq!(asset_label("llama-b1-bin-win-avx2-x64.zip"), "AVX2");

        // ik 宽松白名单：通用匹配任意 CUDA 版本与 AVX2/AVX512。
        assert!(ik_asset_allowed(
            "ik_llama-main-b1-bin-win-cuda-13.3-x64-x86_64_v3-avx2.zip"
        ));
        assert!(ik_asset_allowed(
            "ik_llama-main-b1-bin-win-cuda-12.8-x64-avx2.zip"
        ));
        assert!(ik_asset_allowed(
            "ik_llama-main-b1-bin-win-cpu-x64-avx2.zip"
        ));
        assert!(!ik_asset_allowed(
            "ik_llama-main-b1-bin-win-cpu-x64-sse42.zip"
        ));

        // ik CUDA 主包能匹配不带微架构后缀的 cudart。
        let ik_release = GhRelease {
            tag_name: "b1".into(),
            name: None,
            draft: false,
            prerelease: false,
            published_at: None,
            assets: vec![
                GhAsset {
                    name: "ik_llama-main-b1-bin-win-cuda-13.3-x64-x86_64_v3-avx2.zip".into(),
                    size: 100,
                    browser_download_url: String::new(),
                },
                GhAsset {
                    name: "cudart-llama-bin-win-cuda-13.3-x64.zip".into(),
                    size: 50,
                    browser_download_url: String::new(),
                },
            ],
        };
        assert_eq!(
            find_cudart_asset(&ik_release, &ik_release.assets[0]).map(|a| a.name.as_str()),
            Some("cudart-llama-bin-win-cuda-13.3-x64.zip")
        );

        #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
        {
            use crate::sources::asset_matches_platform;
            assert!(!asset_matches_platform("llama-b1-bin-darwin-arm64.zip"));
            assert!(!asset_matches_platform("llama-b1-bin-darwin-x64.zip"));
            assert!(!asset_matches_platform("llama-b1-bin-win32-x86.zip"));
            assert!(!asset_matches_platform("llama-b1-bin-win-x86.zip"));
            assert!(asset_matches_platform(
                "ik_llama-main-b1-bin-win-cuda-13.3-x64-x86_64_v3-avx2.zip"
            ));
        }

        let cuda_rec = vec!["CUDA".to_string()];
        assert!(is_recommended_asset(
            "llama-b1-bin-win-cuda-12.4-x64.zip",
            &cuda_rec
        ));
        assert!(!is_recommended_asset(
            "llama-b1-bin-win-cpu-x64.zip",
            &cuda_rec
        ));

        let vk_rec = vec!["Vulkan".to_string()];
        assert!(is_recommended_asset(
            "llama-b1-bin-win-vulkan-x64.zip",
            &vk_rec
        ));
        assert!(!is_recommended_asset(
            "llama-b1-bin-win-cpu-x64.zip",
            &vk_rec
        ));
    }

    #[test]
    fn server_status_exe_path_clears_on_settle_idle() {
        let mut st = ServerStatus {
            managed: true,
            pid: Some(1234),
            exe_path: "F:/llama/llama-server.exe".into(),
            started_host: "127.0.0.1".into(),
            started_port: 8080,
            ..Default::default()
        };
        settle_idle(&mut st, true);
        assert_eq!(st.exe_path, "F:/llama/llama-server.exe");
        settle_idle(&mut st, false);
        assert_eq!(st.exe_path, "");
    }

    #[test]
    fn github_auth_settings_round_trip_and_legacy_default() {
        let legacy: AppSettings =
            serde_json::from_str(r#"{"update_proxy":"","auto_check_updates":false}"#)
                .expect("parse legacy settings");
        assert_eq!(legacy.github_auth_mode, "none");
        assert!(!legacy.github_auto_authorize_gh);
        assert!(legacy.github_token.is_empty());
        assert_eq!(AppSettings::default().github_auth_mode, "none");
        assert!(!AppSettings::default().github_auto_authorize_gh);
        assert!(AppSettings::default().github_token.is_empty());

        let dir = std::env::temp_dir().join(format!("llama_gh_auth_test_{}", std::process::id()));
        let _ = std::fs::create_dir_all(dir.join("OhMyLlama"));

        let gh_settings = AppSettings {
            github_auth_mode: "gh_cli".into(),
            github_auto_authorize_gh: true,
            ..AppSettings::default()
        };
        save_settings_json(&dir, &gh_settings).expect("save gh_cli settings");
        let loaded_gh = load_settings(&dir);
        assert_eq!(loaded_gh.github_auth_mode, "gh_cli");
        assert!(loaded_gh.github_auto_authorize_gh);
        assert!(loaded_gh.github_token.is_empty());

        let tok_settings = AppSettings {
            github_auth_mode: "token".into(),
            github_token: "ghp_sampleToken12345678".into(),
            ..AppSettings::default()
        };
        save_settings_json(&dir, &tok_settings).expect("save token settings");
        let loaded_tok = load_settings(&dir);
        assert_eq!(loaded_tok.github_auth_mode, "token");
        assert_eq!(loaded_tok.github_token, "ghp_sampleToken12345678");

        // 模拟 save_settings 的整体读-改-写：只改 update_proxy 时不能抹掉 github_auth 字段。
        let mut updated = load_settings(&dir);
        updated.update_proxy = "http://127.0.0.1:7897".into();
        save_settings_json(&dir, &updated).expect("save updated proxy");
        let after_proxy = load_settings(&dir);
        assert_eq!(after_proxy.update_proxy, "http://127.0.0.1:7897");
        assert_eq!(after_proxy.github_auth_mode, "token");
        assert!(!after_proxy.github_auto_authorize_gh);
        assert_eq!(after_proxy.github_token, "ghp_sampleToken12345678");

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn github_auth_helpers_validate_mask_and_status() {
        use crate::sources::{
            apply_auto_authorize_setting, format_rate_limit_error, mask_token,
            resolve_auth_from_settings, status_from_settings, validate_manual_token,
            GithubAuthMode,
        };

        assert_eq!(GithubAuthMode::parse("gh_cli"), GithubAuthMode::GhCli);
        assert_eq!(GithubAuthMode::parse("token"), GithubAuthMode::Token);
        assert_eq!(GithubAuthMode::parse("none"), GithubAuthMode::None);
        assert_eq!(GithubAuthMode::parse(""), GithubAuthMode::None);
        assert_eq!(GithubAuthMode::parse("bogus"), GithubAuthMode::None);

        assert_eq!(mask_token(""), "");
        assert_eq!(mask_token("short"), "••••");
        assert_eq!(mask_token("ghp_1234567890abcd"), "ghp_••••abcd");
        assert_eq!(
            mask_token("令牌测试一二三四五六七八"),
            "令牌测试••••五六七八"
        );

        assert_eq!(
            validate_manual_token("  ghp_valid123456  ").unwrap(),
            "ghp_valid123456"
        );
        assert!(validate_manual_token("   ").is_err());
        assert!(validate_manual_token("ghp_abc def").is_err());
        assert!(validate_manual_token("ghp_abc\ndef").is_err());

        let missing_tok = AppSettings {
            github_auth_mode: "token".into(),
            github_token: "   ".into(),
            ..AppSettings::default()
        };
        let st_missing = status_from_settings(&missing_tok);
        assert_eq!(st_missing.mode, "none");
        assert!(!st_missing.has_token);
        assert!(!st_missing.auto_authorize_gh);
        assert!(st_missing.token_preview.is_empty());
        assert_eq!(
            resolve_auth_from_settings(&missing_tok).unwrap(),
            (GithubAuthMode::None, None)
        );

        let gh_with_leftover = AppSettings {
            github_auth_mode: "gh_cli".into(),
            github_auto_authorize_gh: true,
            github_token: "ghp_should_not_leak".into(),
            ..AppSettings::default()
        };
        let st_gh = status_from_settings(&gh_with_leftover);
        assert_eq!(st_gh.mode, "gh_cli");
        assert!(!st_gh.has_token);
        assert!(st_gh.auto_authorize_gh);
        assert!(st_gh.token_preview.is_empty());

        let valid_tok = AppSettings {
            github_auth_mode: "token".into(),
            github_token: "github_pat_1234567890xyz".into(),
            ..AppSettings::default()
        };
        let st_valid = status_from_settings(&valid_tok);
        assert_eq!(st_valid.mode, "token");
        assert!(st_valid.has_token);
        assert!(!st_valid.auto_authorize_gh);
        assert_eq!(st_valid.token_preview, "gith••••0xyz");

        let mut auto_from_token = valid_tok.clone();
        apply_auto_authorize_setting(&mut auto_from_token, true);
        assert_eq!(auto_from_token.github_auth_mode, "gh_cli");
        assert!(auto_from_token.github_auto_authorize_gh);
        assert!(auto_from_token.github_token.is_empty());

        let mut manual_token = valid_tok.clone();
        apply_auto_authorize_setting(&mut manual_token, false);
        assert_eq!(manual_token.github_auth_mode, "token");
        assert!(!manual_token.github_auto_authorize_gh);
        assert_eq!(manual_token.github_token, valid_tok.github_token);

        apply_auto_authorize_setting(&mut auto_from_token, false);
        assert_eq!(auto_from_token.github_auth_mode, "none");
        assert!(!auto_from_token.github_auto_authorize_gh);
        assert_eq!(
            resolve_auth_from_settings(&valid_tok).unwrap(),
            (
                GithubAuthMode::Token,
                Some("github_pat_1234567890xyz".to_string())
            )
        );

        assert_eq!(
            resolve_auth_from_settings(&AppSettings::default()).unwrap(),
            (GithubAuthMode::None, None)
        );

        let anon_err =
            format_rate_limit_error(GithubAuthMode::None, reqwest::StatusCode::FORBIDDEN, true);
        assert!(anon_err.contains("gh auth"));
        assert!(anon_err.contains("60"));

        let authed_429 = format_rate_limit_error(
            GithubAuthMode::GhCli,
            reqwest::StatusCode::TOO_MANY_REQUESTS,
            false,
        );
        assert!(authed_429.contains("已触发限流"));

        let authed_403_zero =
            format_rate_limit_error(GithubAuthMode::Token, reqwest::StatusCode::FORBIDDEN, true);
        assert!(authed_403_zero.contains("已触发限流"));

        let authed_403 =
            format_rate_limit_error(GithubAuthMode::Token, reqwest::StatusCode::FORBIDDEN, false);
        assert!(authed_403.contains("HTTP 403"));
    }

    #[test]
    fn custom_github_repo_and_update_helpers_behave_accurately() {
        use crate::runtimes::{
            normalize_github_repo, resolve_source_input, update_runtime_in_store, ProbeSnapshot,
            RuntimeEntry, RuntimeSource, RuntimeSourceInput, RuntimeStore, UpdateRuntimeInput,
        };
        use crate::sources::{
            acquire_update_check, asset_matches_custom_zip, compare_release_status,
            fetch_latest_release_with_loader, normalize_update_channel, release_matches_channel,
            release_view, release_views, resolve_source, select_update_asset,
            update_channel_for_release, GhAsset, GhRelease,
        };

        assert_eq!(
            normalize_github_repo("ggml-org/llama.cpp").unwrap(),
            "ggml-org/llama.cpp"
        );
        assert_eq!(
            normalize_github_repo("https://www.github.com/my-org/llama-fork.git/?tab=1#top")
                .unwrap(),
            "my-org/llama-fork"
        );
        assert_eq!(
            normalize_github_repo("github.com/my-org/llama-fork/tree/main").unwrap(),
            "my-org/llama-fork"
        );
        assert!(normalize_github_repo("").is_err());
        assert!(normalize_github_repo("only-owner").is_err());
        assert!(normalize_github_repo("owner/.git").is_err());
        assert!(normalize_github_repo("https://gitlab.com/a/b").is_err());
        assert!(normalize_github_repo("../evil/repo").is_err());
        assert!(normalize_github_repo("owner/repo/issues/1").is_err());

        let prev = RuntimeSource {
            kind: "github".into(),
            repo: "ggml-org/llama.cpp".into(),
            tag: "b5000".into(),
            url: "https://github.com/ggml-org/llama.cpp/releases/download/b5000/pkg.zip".into(),
        };
        let same = resolve_source_input(
            Some(&RuntimeSourceInput {
                repo: "https://github.com/GGML-ORG/llama.cpp".into(),
                tag: "b5000".into(),
            }),
            Some(&prev),
        )
        .unwrap()
        .unwrap();
        assert_eq!(same.url, prev.url);

        let changed_tag = resolve_source_input(
            Some(&RuntimeSourceInput {
                repo: "ggml-org/llama.cpp".into(),
                tag: "b5100".into(),
            }),
            Some(&prev),
        )
        .unwrap()
        .unwrap();
        assert!(changed_tag.url.is_empty());

        let cleared = resolve_source_input(None, Some(&prev)).unwrap();
        assert!(cleared.is_none());

        let builtin = resolve_source(None, Some("https://github.com/ggml-org/llama.cpp")).unwrap();
        assert!(builtin.is_builtin);
        assert_eq!(builtin.id, "official");

        let custom = resolve_source(Some("custom"), Some("myuser/llama-adaptive-kv")).unwrap();
        assert!(!custom.is_builtin);
        assert_eq!(custom.repo, "myuser/llama-adaptive-kv");
        assert_eq!(custom.name, "llama-adaptive-kv");

        assert_eq!(
            compare_release_status("b5000", "", "B5000"),
            ("up_to_date", false)
        );
        assert_eq!(
            compare_release_status("b5000", "", "b5001"),
            ("update_available", false)
        );
        assert_eq!(
            compare_release_status("", "5120", "b5120"),
            ("up_to_date", true)
        );
        assert_eq!(
            compare_release_status("", "5100", "b5120"),
            ("update_available", false)
        );
        assert_eq!(
            compare_release_status("b12900", "", "v0.2.17"),
            ("unknown_current", false)
        );
        assert_eq!(
            compare_release_status("v0.2.17", "", "b12900"),
            ("unknown_current", false)
        );
        assert_eq!(
            compare_release_status("b999", "", "v1.0.0"),
            ("unknown_current", false)
        );
        assert_eq!(
            compare_release_status("v1.0.0", "", "b999"),
            ("unknown_current", false)
        );
        assert_eq!(
            compare_release_status("b12900", "", "b12800"),
            ("older_than_current", false)
        );
        assert_eq!(
            compare_release_status("v0.2.17", "", "v0.2.18"),
            ("update_available", false)
        );
        assert_eq!(
            compare_release_status("v1.0.0-rc1", "", "v1.0.0"),
            ("update_available", false)
        );
        assert_eq!(
            compare_release_status("v1.0.0", "", "v1.0.0-rc1"),
            ("older_than_current", false)
        );
        assert_eq!(
            compare_release_status("v1.0.0-1", "", "v1.0.0"),
            ("update_available", false)
        );
        assert_eq!(
            compare_release_status("v1.0.0-foo", "", "v1.0.0"),
            ("update_available", false)
        );
        assert_eq!(
            compare_release_status("v1.0.0-1", "", "v1.0.0-2"),
            ("update_available", false)
        );
        assert_eq!(
            compare_release_status("v01.0.0", "", "v1.0.0"),
            ("unknown_current", false)
        );
        assert_eq!(
            compare_release_status("v1.0.0-01", "", "v1.0.0-1"),
            ("unknown_current", false)
        );
        assert_eq!(
            compare_release_status("", "", "v0.1.0"),
            ("unknown_current", false)
        );

        assert!(asset_matches_custom_zip("my-fork-release.zip"));
        assert!(!asset_matches_custom_zip("cudart-win-x64.zip"));
        assert!(!asset_matches_custom_zip("my-fork-win32.zip"));
        #[cfg(target_os = "windows")]
        {
            assert!(!asset_matches_custom_zip("my-fork-linux-x64.zip"));
            assert!(!asset_matches_custom_zip("my-fork-osx-arm64.zip"));
        }
        #[cfg(not(target_arch = "aarch64"))]
        assert!(!asset_matches_custom_zip("my-fork-win-arm64.zip"));

        // 内置源会跳过无兼容资产的 release；自定义源保留以便展示发布页或非标准命名包。
        let no_asset_release = GhRelease {
            tag_name: "v1.0".into(),
            name: Some("v1.0".into()),
            draft: false,
            prerelease: false,
            published_at: None,
            assets: vec![GhAsset {
                name: "source.tar.gz".into(),
                size: 100,
                browser_download_url:
                    "https://github.com/custom/fork/releases/download/v1.0/source.tar.gz".into(),
            }],
        };
        assert_eq!(normalize_update_channel("stable").unwrap(), "stable");
        assert_eq!(
            normalize_update_channel("prerelease").unwrap(),
            "prerelease"
        );
        assert_eq!(normalize_update_channel("preview").unwrap(), "prerelease");
        assert!(normalize_update_channel("unknown").is_err());

        let mut preview_release = no_asset_release.clone();
        preview_release.tag_name = "b12900".into();
        preview_release.prerelease = true;
        assert!(release_matches_channel(&no_asset_release, "stable"));
        assert!(!release_matches_channel(&preview_release, "stable"));
        assert!(release_matches_channel(&preview_release, "prerelease"));
        assert!(!release_matches_channel(&no_asset_release, "prerelease"));
        let mut draft_release = no_asset_release.clone();
        draft_release.draft = true;
        assert!(!release_matches_channel(&draft_release, "stable"));
        let mut draft_preview = preview_release.clone();
        draft_preview.draft = true;
        assert!(!release_matches_channel(&draft_preview, "prerelease"));

        let make_release = |tag: &str, prerelease: bool| GhRelease {
            tag_name: tag.into(),
            name: Some(tag.into()),
            draft: false,
            prerelease,
            published_at: None,
            assets: Vec::new(),
        };
        let stable_page: Vec<GhRelease> = (0..100)
            .map(|index| make_release(&format!("v1.0.{index}"), false))
            .collect();
        let preview = make_release("b12900", true);
        let mut page_calls = 0usize;
        let found = fetch_latest_release_with_loader(
            &builtin,
            "prerelease",
            |_, page, _| {
                page_calls += 1;
                if page == 1 {
                    Ok(stable_page.clone())
                } else {
                    Ok(vec![preview.clone()])
                }
            },
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(page_calls, 2);
        assert_eq!(found.expect("preview release").tag_name, "b12900");

        let no_asset = make_release("v2.0.0", false);
        let found_no_asset = fetch_latest_release_with_loader(
            &builtin,
            "stable",
            |_, _, _| Ok(vec![no_asset.clone()]),
            std::time::Instant::now() + std::time::Duration::from_secs(5),
        )
        .unwrap();
        assert_eq!(found_no_asset.expect("channel release").tag_name, "v2.0.0");

        assert!(fetch_latest_release_with_loader(
            &builtin,
            "prerelease",
            |_, _, _| Ok(vec![preview.clone()]),
            std::time::Instant::now(),
        )
        .is_err());

        let exact_release = release_view(&builtin, no_asset_release.clone(), &[]);
        assert!(exact_release.assets.is_empty());
        assert_eq!(exact_release.tag, "v1.0");
        assert!(release_views(&builtin, vec![no_asset_release.clone()], &[]).is_empty());
        assert_eq!(update_channel_for_release(true), "prerelease");
        assert_eq!(update_channel_for_release(false), "stable");

        let check_guard = acquire_update_check("Review/In-Flight-Test").unwrap();
        assert!(acquire_update_check("review/in-flight-test").is_err());
        drop(check_guard);
        assert!(acquire_update_check("review/in-flight-test").is_ok());
        let custom_views = release_views(&custom, vec![no_asset_release], &[]);
        assert_eq!(custom_views.len(), 1);
        assert!(custom_views[0].assets.is_empty());

        let current = RuntimeEntry {
            id: "current".into(),
            name: "Current".into(),
            family: "llama.cpp".into(),
            kind: "fork".into(),
            root: "/runtimes/current".into(),
            exe: "llama-server".into(),
            managed: true,
            build: "5000".into(),
            version_line: String::new(),
            commit: String::new(),
            backend: "CUDA 12.4".into(),
            update_channel: "stable".into(),
            source: Some(RuntimeSource {
                kind: "github".into(),
                repo: "custom/fork".into(),
                tag: "b5000".into(),
                url: "https://github.com/custom/fork/releases/download/b5000/my-fork-b5000-cuda-12.4.zip"
                    .into(),
            }),
            added_at: 1,
        };
        let update_release = GhRelease {
            tag_name: "b5001".into(),
            name: Some("b5001".into()),
            draft: false,
            prerelease: false,
            published_at: None,
            assets: vec![
                GhAsset {
                    name: "my-fork-b5001-cpu.zip".into(),
                    size: 1,
                    browser_download_url: "https://github.com/custom/fork/releases/download/b5001/my-fork-b5001-cpu.zip".into(),
                },
                GhAsset {
                    name: "my-fork-b5001-cuda-12.4.zip".into(),
                    size: 1,
                    browser_download_url: "https://github.com/custom/fork/releases/download/b5001/my-fork-b5001-cuda-12.4.zip".into(),
                },
            ],
        };
        let exact_name = |selection: crate::sources::UpdateAssetSelection<'_>| match selection {
            crate::sources::UpdateAssetSelection::Exact(asset) => asset.name.clone(),
            crate::sources::UpdateAssetSelection::NeedsChoice(_) => {
                panic!("expected exact selection")
            }
        };
        assert_eq!(
            exact_name(select_update_asset(&current, &custom, &update_release).unwrap()),
            "my-fork-b5001-cuda-12.4.zip"
        );

        // 只有 backend 信息时也必须精确匹配，不能静默落到列表中的其它包。
        let mut backend_only = current.clone();
        backend_only.source = None;
        assert_eq!(
            exact_name(select_update_asset(&backend_only, &custom, &update_release).unwrap()),
            "my-fork-b5001-cuda-12.4.zip"
        );
        let mut missing_backend = update_release.clone();
        missing_backend
            .assets
            .retain(|asset| !asset.name.contains("cuda"));
        assert!(select_update_asset(&backend_only, &custom, &missing_backend).is_err());

        let ambiguous_cpu_release = GhRelease {
            tag_name: "b5001".into(),
            name: Some("b5001".into()),
            draft: false,
            prerelease: false,
            published_at: None,
            assets: vec![
                GhAsset {
                    name: "my-fork-b5001-cpu-avx512.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
                GhAsset {
                    name: "my-fork-b5001-cpu-avx2.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
            ],
        };
        assert!(select_update_asset(&backend_only, &custom, &ambiguous_cpu_release).is_err());

        // label 已包含指令集时不能退回仅匹配 backend，否则 AVX2 会被误升级为 AVX512。
        let mut avx2_current = current.clone();
        avx2_current.source.as_mut().unwrap().url =
            "https://github.com/custom/fork/releases/download/b5000/my-fork-b5000-cuda-12.4-avx2.zip"
                .into();
        let avx512_release = GhRelease {
            tag_name: "b5001".into(),
            name: Some("b5001".into()),
            draft: false,
            prerelease: false,
            published_at: None,
            assets: vec![GhAsset {
                name: "my-fork-b5001-cuda-12.4-avx512.zip".into(),
                size: 1,
                browser_download_url:
                    "https://github.com/custom/fork/releases/download/b5001/my-fork-b5001-cuda-12.4-avx512.zip"
                        .into(),
            }],
        };
        assert!(select_update_asset(&avx2_current, &custom, &avx512_release).is_err());

        // 手动登记只有笼统「CUDA」、没有版本号：多个 CUDA 候选必须交给用户选，
        // 绝不静默落到列表里排前面的 12.4（用户原本是 13 的事故场景）。
        // 资产名不带 OS 令牌，走 custom 兜底匹配，保证三平台都能过滤出候选。
        let mut generic_cuda = current.clone();
        generic_cuda.source = None;
        generic_cuda.backend = "CUDA".into();
        let multi_cuda_release = GhRelease {
            tag_name: "b5001".into(),
            name: Some("b5001".into()),
            draft: false,
            prerelease: false,
            published_at: None,
            assets: vec![
                GhAsset {
                    name: "my-fork-b5001-cuda-12.4.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
                GhAsset {
                    name: "my-fork-b5001-cuda-13.5.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
                GhAsset {
                    name: "my-fork-b5001-vulkan.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
                GhAsset {
                    name: "my-fork-b5001-rocm-gfx110X.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
                GhAsset {
                    name: "my-fork-b5001-cpu.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
            ],
        };
        match select_update_asset(&generic_cuda, &custom, &multi_cuda_release).unwrap() {
            crate::sources::UpdateAssetSelection::NeedsChoice(assets) => {
                let names: Vec<&str> = assets.iter().map(|asset| asset.name.as_str()).collect();
                // 只列同大类（CUDA）候选，不混入 Vulkan / ROCm / CPU。
                assert_eq!(names.len(), 2);
                assert!(names.iter().all(|name| name.contains("cuda")));
            }
            crate::sources::UpdateAssetSelection::Exact(_) => {
                panic!("generic CUDA must not auto-pick among multiple CUDA versions")
            }
        }
        // 同大类只有一个候选时可以自动选。
        let single_cuda_release = GhRelease {
            assets: vec![GhAsset {
                name: "my-fork-b5001-cuda-13.5.zip".into(),
                size: 1,
                browser_download_url: String::new(),
            }],
            ..multi_cuda_release.clone()
        };
        assert_eq!(
            exact_name(select_update_asset(&generic_cuda, &custom, &single_cuda_release).unwrap()),
            "my-fork-b5001-cuda-13.5.zip"
        );
        // 完全没有身份线索且推荐包不唯一：同样交给用户选，而不是拿第一个。
        // 只放两个 CUDA 资产：NVIDIA 机器推荐数为 2、其它硬件为 0，都走 NeedsChoice，
        // 不依赖本机硬件与平台。
        let mut no_identity = current.clone();
        no_identity.source = None;
        no_identity.backend = String::new();
        let two_cuda_release = GhRelease {
            assets: vec![
                GhAsset {
                    name: "my-fork-b5001-cuda-12.4.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
                GhAsset {
                    name: "my-fork-b5001-cuda-13.5.zip".into(),
                    size: 1,
                    browser_download_url: String::new(),
                },
            ],
            ..multi_cuda_release.clone()
        };
        match select_update_asset(&no_identity, &custom, &two_cuda_release).unwrap() {
            crate::sources::UpdateAssetSelection::NeedsChoice(assets) => {
                assert_eq!(assets.len(), 2);
            }
            crate::sources::UpdateAssetSelection::Exact(_) => {
                panic!("no identity must not silently auto-pick")
            }
        }

        // 候选排序：推荐后端优先，其次按后端类别（CUDA 先于 Vulkan/CPU），最后按名称。
        let sort_asset = |name: &str| GhAsset {
            name: name.into(),
            size: 1,
            browser_download_url: String::new(),
        };
        let unsorted = [
            sort_asset("my-fork-b5001-cpu.zip"),
            sort_asset("my-fork-b5001-vulkan.zip"),
            sort_asset("my-fork-b5001-cuda-13.5.zip"),
            sort_asset("my-fork-b5001-cuda-12.4.zip"),
        ];
        let refs: Vec<&GhAsset> = unsorted.iter().collect();
        let sorted = crate::sources::sort_choice_assets(refs, &["Vulkan".to_string()]);
        let names: Vec<&str> = sorted.iter().map(|asset| asset.name.as_str()).collect();
        assert_eq!(
            names,
            vec![
                "my-fork-b5001-vulkan.zip",
                "my-fork-b5001-cuda-12.4.zip",
                "my-fork-b5001-cuda-13.5.zip",
                "my-fork-b5001-cpu.zip",
            ]
        );

        // 验证编辑时同步写入自定义 source 与 probe 快照，以及传入 None 时清空 source。
        let dir = test_temp_dir("custom_source_update");
        std::fs::create_dir_all(&dir).unwrap();
        let exe = dir.join("llama-server.exe");
        std::fs::write(&exe, b"").unwrap();
        let mut store = RuntimeStore::default();
        store.runtimes.push(RuntimeEntry {
            id: "rt".into(),
            name: "RT".into(),
            family: String::new(),
            kind: "fork".into(),
            root: dir.to_string_lossy().replace('\\', "/"),
            exe: "llama-server.exe".into(),
            managed: false,
            build: String::new(),
            version_line: String::new(),
            commit: String::new(),
            backend: String::new(),
            update_channel: "stable".into(),
            source: None,
            added_at: 1,
        });
        let updated = update_runtime_in_store(
            &mut store,
            &UpdateRuntimeInput {
                id: "rt".into(),
                name: "RT".into(),
                family: "fork".into(),
                kind: "fork".into(),
                root: dir.to_string_lossy().into_owned(),
                exe: "llama-server.exe".into(),
                backend: "CUDA".into(),
                update_channel: "prerelease".into(),
                source: Some(RuntimeSourceInput {
                    repo: "https://github.com/custom/fork".into(),
                    tag: "v1.0.0".into(),
                }),
                probe: Some(ProbeSnapshot {
                    ok: true,
                    build: "4200".into(),
                    commit: "deadbeef".into(),
                    version_line: "version: 4200 (deadbeef)".into(),
                }),
            },
            &dir,
            &exe,
            None,
        )
        .unwrap();
        assert_eq!(updated.build, "4200");
        assert_eq!(updated.update_channel, "prerelease");
        assert_eq!(updated.source.as_ref().unwrap().repo, "custom/fork");
        assert_eq!(updated.source.as_ref().unwrap().tag, "v1.0.0");

        let cleared_entry = update_runtime_in_store(
            &mut store,
            &UpdateRuntimeInput {
                id: "rt".into(),
                name: "RT".into(),
                family: "fork".into(),
                kind: "fork".into(),
                root: dir.to_string_lossy().into_owned(),
                exe: "llama-server.exe".into(),
                backend: "CUDA".into(),
                update_channel: "stable".into(),
                source: None,
                probe: None,
            },
            &dir,
            &exe,
            None,
        )
        .unwrap();
        assert!(cleared_entry.source.is_none());
        assert_eq!(cleared_entry.update_channel, "stable");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn runtime_install_cancellation_is_not_lost_before_slot_begin() {
        use crate::sources::InstallState;
        use std::sync::atomic::Ordering;

        let mut state = InstallState::default();
        state.cancel(Some("task-a")).unwrap();
        assert!(state.begin("task-a").is_err());
        assert!(!state.has_active());

        let slot = state.begin("task-b").unwrap();
        state.cancel(Some("task-b")).unwrap();
        assert!(slot.cancel.load(Ordering::Relaxed));
        slot.committing.store(true, Ordering::Relaxed);
        assert!(state.cancel(Some("task-b")).is_err());
        state.finish("task-b");
        assert!(!state.has_active());

        state.begin_exit();
        assert!(state.begin("task-c").is_err());
    }

    #[test]
    fn runtime_update_target_revalidation_checks_identity_fields() {
        use crate::runtimes::{RuntimeEntry, RuntimeSource};
        use crate::sources::runtime_update_target_matches;

        let expected = RuntimeEntry {
            id: "runtime".into(),
            name: "Runtime".into(),
            family: "llama.cpp".into(),
            kind: "fork".into(),
            root: "/runtimes/current".into(),
            exe: "llama-server".into(),
            managed: true,
            build: "5000".into(),
            version_line: String::new(),
            commit: String::new(),
            backend: "CUDA".into(),
            update_channel: "stable".into(),
            source: Some(RuntimeSource {
                kind: "github".into(),
                repo: "custom/fork".into(),
                tag: "b5000".into(),
                url: "https://github.com/custom/fork/releases/download/b5000/pkg.zip".into(),
            }),
            added_at: 1,
        };
        assert!(runtime_update_target_matches(&expected, &expected));

        let mut renamed = expected.clone();
        renamed.name = "Renamed".into();
        assert!(!runtime_update_target_matches(&renamed, &expected));

        let mut changed_kind = expected.clone();
        changed_kind.kind = "official".into();
        assert!(!runtime_update_target_matches(&changed_kind, &expected));

        let mut changed_backend = expected.clone();
        changed_backend.backend = "Vulkan".into();
        assert!(!runtime_update_target_matches(&changed_backend, &expected));

        let mut moved = expected.clone();
        moved.root = "/runtimes/moved".into();
        assert!(!runtime_update_target_matches(&moved, &expected));

        let mut changed_exe = expected.clone();
        changed_exe.exe = "llama-serve".into();
        assert!(!runtime_update_target_matches(&changed_exe, &expected));

        let mut changed_source = expected.clone();
        changed_source.source.as_mut().unwrap().repo = "other/fork".into();
        assert!(!runtime_update_target_matches(&changed_source, &expected));

        let mut changed_channel = expected.clone();
        changed_channel.update_channel = "prerelease".into();
        assert!(!runtime_update_target_matches(&changed_channel, &expected));

        let mut changed_managed = expected.clone();
        changed_managed.managed = false;
        assert!(!runtime_update_target_matches(&changed_managed, &expected));
    }

    #[test]
    fn overlay_files_replaces_same_names_and_keeps_user_files() {
        use crate::sources::overlay_files;

        let dir = test_temp_dir("overlay");
        let root = dir.join("rt");
        let staging = dir.join("staging");
        let backup = dir.join("backup");
        // 版本目录：exe 将被覆盖，user-dll 是用户手动放置的文件，包里没有。
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin/llama-server.exe"), b"old-exe").unwrap();
        std::fs::write(root.join("user-dll.dll"), b"user").unwrap();
        // 新包：覆盖 exe，新增 ggml.dll。
        std::fs::create_dir_all(staging.join("bin")).unwrap();
        std::fs::write(staging.join("bin/llama-server.exe"), b"new-exe").unwrap();
        std::fs::write(staging.join("ggml.dll"), b"new-dll").unwrap();

        overlay_files(&staging, &root, &backup).unwrap();

        let read = |path: &std::path::Path| std::fs::read(path).unwrap();
        // 同名文件被新版本替换。
        assert_eq!(read(&root.join("bin/llama-server.exe")), b"new-exe");
        // 包里没有的文件（用户手动放置）保持不动。
        assert_eq!(read(&root.join("user-dll.dll")), b"user");
        // 包里新增的文件被放入。
        assert_eq!(read(&root.join("ggml.dll")), b"new-dll");
        // 被覆盖的旧文件保存在备份目录，相对路径保持一致。
        assert_eq!(read(&backup.join("bin/llama-server.exe")), b"old-exe");
    }

    #[test]
    fn undo_overlay_restores_previous_files() {
        use crate::sources::overlay_files;
        use crate::sources::undo_overlay;

        let dir = test_temp_dir("undo-overlay");
        let root = dir.join("rt");
        let staging = dir.join("staging");
        let backup = dir.join("backup");
        std::fs::create_dir_all(root.join("bin")).unwrap();
        std::fs::write(root.join("bin/llama-server.exe"), b"old-exe").unwrap();
        std::fs::write(root.join("user-dll.dll"), b"user").unwrap();
        std::fs::create_dir_all(staging.join("bin")).unwrap();
        std::fs::write(staging.join("bin/llama-server.exe"), b"new-exe").unwrap();
        std::fs::write(staging.join("ggml.dll"), b"new-dll").unwrap();
        overlay_files(&staging, &root, &backup).unwrap();

        undo_overlay(&root, &backup).unwrap();

        let read = |path: &std::path::Path| std::fs::read(path).unwrap();
        // 被覆盖的旧文件回到原位。
        assert_eq!(read(&root.join("bin/llama-server.exe")), b"old-exe");
        // 用户手动放置的文件不受影响。
        assert_eq!(read(&root.join("user-dll.dll")), b"user");
        // 包里新增的文件（旧版没有、无备份）留在目录里，与旧版共存不影响运行。
        assert_eq!(read(&root.join("ggml.dll")), b"new-dll");
    }

    #[test]
    fn undo_overlay_is_repeatable_and_never_touches_unbacked_files() {
        use crate::sources::overlay_files;
        use crate::sources::undo_overlay;

        let dir = test_temp_dir("undo-repeat");
        let root = dir.join("rt");
        let staging = dir.join("staging");
        let backup = dir.join("backup");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("llama-server.exe"), b"old-exe").unwrap();
        // 用户手动放置的文件：包里没有、备份里也不会有，重复还原绝不能碰它。
        std::fs::write(root.join("notes.txt"), b"user").unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("llama-server.exe"), b"new-exe").unwrap();
        overlay_files(&staging, &root, &backup).unwrap();

        // 崩溃恢复可能反复执行：第二次调用时备份已被消耗，结果必须与第一次一致。
        undo_overlay(&root, &backup).unwrap();
        undo_overlay(&root, &backup).unwrap();
        assert_eq!(
            std::fs::read(root.join("llama-server.exe")).unwrap(),
            b"old-exe"
        );
        assert_eq!(std::fs::read(root.join("notes.txt")).unwrap(), b"user");

        // 覆盖尚未开始（备份目录不存在）时崩溃：还原是无害空操作。
        let fresh = test_temp_dir("undo-fresh");
        let fresh_root = fresh.join("rt");
        std::fs::create_dir_all(&fresh_root).unwrap();
        std::fs::write(fresh_root.join("llama-server.exe"), b"old-exe").unwrap();
        undo_overlay(&fresh_root, &fresh.join("no-backup")).unwrap();
        assert_eq!(
            std::fs::read(fresh_root.join("llama-server.exe")).unwrap(),
            b"old-exe"
        );
    }

    #[test]
    fn recover_in_place_update_restores_when_not_registered() {
        use crate::sources::{
            overlay_files, recover_in_place_update_journal, InPlaceUpdateJournal,
        };

        let dir = test_temp_dir("recover-unregistered");
        let temp = dir.join(".oh-my-llama-install-1-2");
        let root = dir.join("rt");
        let staging = temp.join("staging");
        let backup = temp.join("overlay-backup");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("llama-server.exe"), b"old-exe").unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("llama-server.exe"), b"new-exe").unwrap();
        overlay_files(&staging, &root, &backup).unwrap();

        let journal = InPlaceUpdateJournal {
            target_root: crate::runtimes::display_path(&root),
            backup_dir: crate::runtimes::display_path(&backup),
            registered: false,
            runtime_id: String::new(),
            target_tag: String::new(),
        };
        recover_in_place_update_journal(&dir, &temp, &journal).unwrap();
        // 登记未保存：旧文件还原，整个临时目录（含备份）被清理。
        assert_eq!(
            std::fs::read(root.join("llama-server.exe")).unwrap(),
            b"old-exe"
        );
        assert!(!temp.exists());
    }

    #[test]
    fn recover_in_place_update_registered_only_cleans_up() {
        use crate::sources::{
            overlay_files, recover_in_place_update_journal, InPlaceUpdateJournal,
        };

        let dir = test_temp_dir("recover-registered");
        let temp = dir.join(".oh-my-llama-install-1-2");
        let root = dir.join("rt");
        let staging = temp.join("staging");
        let backup = temp.join("overlay-backup");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("llama-server.exe"), b"old-exe").unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("llama-server.exe"), b"new-exe").unwrap();
        overlay_files(&staging, &root, &backup).unwrap();

        let journal = InPlaceUpdateJournal {
            target_root: crate::runtimes::display_path(&root),
            backup_dir: crate::runtimes::display_path(&backup),
            registered: true,
            runtime_id: String::new(),
            target_tag: String::new(),
        };
        recover_in_place_update_journal(&dir, &temp, &journal).unwrap();
        // 登记已保存：新版文件保持不动，只清理现场，绝不回退成「文件旧、登记新」。
        assert_eq!(
            std::fs::read(root.join("llama-server.exe")).unwrap(),
            b"new-exe"
        );
        assert!(!temp.exists());
    }

    #[test]
    fn recover_in_place_update_rejects_backup_outside_temp() {
        use crate::sources::{recover_in_place_update_journal, InPlaceUpdateJournal};

        let dir = test_temp_dir("recover-bad-backup");
        let temp = dir.join(".oh-my-llama-install-1-2");
        let root = dir.join("rt");
        std::fs::create_dir_all(&temp).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("llama-server.exe"), b"old-exe").unwrap();
        // 备份目录不在临时目录内：日志被篡改时拒绝按任意路径搬文件，现场保留。
        let outside = dir.join("elsewhere");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("llama-server.exe"), b"planted").unwrap();
        let journal = InPlaceUpdateJournal {
            target_root: crate::runtimes::display_path(&root),
            backup_dir: crate::runtimes::display_path(&outside),
            registered: false,
            runtime_id: String::new(),
            target_tag: String::new(),
        };
        assert!(recover_in_place_update_journal(&dir, &temp, &journal).is_err());
        assert_eq!(
            std::fs::read(root.join("llama-server.exe")).unwrap(),
            b"old-exe"
        );
        assert!(temp.exists());
    }

    /// 构造「覆盖已完成」的现场：root 里是新版文件，backup 里是旧版，返回 (root, temp, backup)。
    fn inplace_overlay_scene(
        label: &str,
    ) -> (std::path::PathBuf, std::path::PathBuf, std::path::PathBuf) {
        use crate::sources::overlay_files;

        let dir = test_temp_dir(label);
        let temp = dir.join(".oh-my-llama-install-1-2");
        let root = dir.join("rt");
        let staging = temp.join("staging");
        let backup = temp.join("overlay-backup");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("llama-server.exe"), b"old-exe").unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("llama-server.exe"), b"new-exe").unwrap();
        overlay_files(&staging, &root, &backup).unwrap();
        (root, temp, backup)
    }

    fn inplace_journal(
        root: &std::path::Path,
        backup: &std::path::Path,
        runtime_id: &str,
        target_tag: &str,
    ) -> crate::sources::InPlaceUpdateJournal {
        crate::sources::InPlaceUpdateJournal {
            target_root: crate::runtimes::display_path(root),
            backup_dir: crate::runtimes::display_path(backup),
            registered: false,
            runtime_id: runtime_id.to_string(),
            target_tag: target_tag.to_string(),
        }
    }

    fn write_runtime_store_with_tag(app_data: &std::path::Path, tag: &str) {
        use crate::runtimes::{save_store, store_path, RuntimeEntry, RuntimeSource, RuntimeStore};

        let mut store = RuntimeStore::default();
        store.runtimes.push(RuntimeEntry {
            id: "rt1".into(),
            name: "test".into(),
            family: "llama.cpp".into(),
            kind: "official".into(),
            root: "C:/unused".into(),
            exe: "llama-server.exe".into(),
            managed: true,
            build: String::new(),
            version_line: String::new(),
            commit: String::new(),
            backend: String::new(),
            update_channel: "stable".into(),
            source: Some(RuntimeSource {
                kind: "github".into(),
                repo: "ggml-org/llama.cpp".into(),
                tag: tag.into(),
                url: String::new(),
            }),
            added_at: 1,
        });
        save_store(&store_path(app_data), &store).unwrap();
    }

    #[test]
    fn recover_in_place_update_store_tag_new_skips_rollback() {
        use crate::sources::recover_in_place_update_journal;

        // save_store 成功后、registered 标记落盘前崩溃：清单已是新 tag，
        // 恢复必须识别「登记已保存」，只清理不回退，否则文件旧登记新且永久卡死更新。
        let (root, temp, backup) = inplace_overlay_scene("recover-tag-new");
        let app_data = temp.parent().unwrap().to_path_buf();
        write_runtime_store_with_tag(&app_data, "b13000");
        let journal = inplace_journal(&root, &backup, "rt1", "b13000");
        recover_in_place_update_journal(&app_data, &temp, &journal).unwrap();
        assert_eq!(
            std::fs::read(root.join("llama-server.exe")).unwrap(),
            b"new-exe"
        );
        assert!(!temp.exists());
    }

    #[test]
    fn recover_in_place_update_store_tag_old_restores_files() {
        use crate::sources::recover_in_place_update_journal;

        // 清单仍是旧 tag：登记未保存，恢复必须还原旧文件。
        let (root, temp, backup) = inplace_overlay_scene("recover-tag-old");
        let app_data = temp.parent().unwrap().to_path_buf();
        write_runtime_store_with_tag(&app_data, "b12921");
        let journal = inplace_journal(&root, &backup, "rt1", "b13000");
        recover_in_place_update_journal(&app_data, &temp, &journal).unwrap();
        assert_eq!(
            std::fs::read(root.join("llama-server.exe")).unwrap(),
            b"old-exe"
        );
        assert!(!temp.exists());
    }

    #[test]
    fn overlay_files_failure_restores_backed_up_files() {
        use crate::sources::overlay_files;

        let dir = test_temp_dir("overlay-fail");
        let root = dir.join("rt");
        let staging = dir.join("staging");
        let backup = dir.join("backup");
        std::fs::create_dir_all(&root).unwrap();
        std::fs::write(root.join("a.txt"), b"old-a").unwrap();
        // b.txt 在目标里是同名目录：覆盖到它时必然失败，触发自动还原。
        std::fs::create_dir_all(root.join("b.txt")).unwrap();
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("a.txt"), b"new-a").unwrap();
        std::fs::write(staging.join("b.txt"), b"new-b").unwrap();

        let failure = overlay_files(&staging, &root, &backup).unwrap_err();
        assert!(failure.restored);
        // 已备份的旧文件被还原；用户目录结构不受影响。
        assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), b"old-a");
        assert!(root.join("b.txt").is_dir());
    }

    #[test]
    fn mark_in_place_registered_roundtrip_and_idempotent() {
        use crate::sources::{mark_in_place_registered, write_in_place_update_journal};

        let dir = test_temp_dir("mark-registered");
        let temp = dir.join(".oh-my-llama-install-1-2");
        let root = dir.join("rt");
        let backup = temp.join("overlay-backup");
        std::fs::create_dir_all(&temp).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        write_in_place_update_journal(&dir, &temp, &root, &backup, "rt1", "b13000").unwrap();

        mark_in_place_registered(&dir).unwrap();
        // 重复标记幂等。
        mark_in_place_registered(&dir).unwrap();

        let journal_path = dir.join("OhMyLlama").join("runtime-install.journal");
        let text = std::fs::read_to_string(&journal_path).unwrap();
        let last: serde_json::Value = text
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str(line).ok())
            .unwrap();
        assert_eq!(last["in_place"]["registered"], true);
        assert_eq!(last["in_place"]["runtime_id"], "rt1");
        assert_eq!(last["in_place"]["target_tag"], "b13000");
        // 前一行（registered=false）仍可解析，恢复侧倒序读取口径自洽。
        let first: serde_json::Value = serde_json::from_str(text.lines().next().unwrap()).unwrap();
        assert_eq!(first["in_place"]["registered"], false);
    }

    #[test]
    fn refresh_runtime_after_inplace_update_keeps_identity_and_updates_version() {
        use crate::runtimes::{
            refresh_runtime_after_inplace_update, InPlaceVersionInfo, RuntimeEntry, RuntimeSource,
        };

        let mut store = crate::runtimes::RuntimeStore::default();
        store.runtimes.push(RuntimeEntry {
            id: "rt1".into(),
            name: "llama.cpp b12921 · CUDA 12.4".into(),
            family: "llama.cpp".into(),
            kind: "official".into(),
            root: "C:/runtimes/llama-b12921-bin-win-cuda-12.4-x64".into(),
            exe: "llama-server.exe".into(),
            managed: true,
            build: "12921".into(),
            version_line: "version: 12921 (aaa)".into(),
            commit: "aaa".into(),
            backend: "CUDA 12.4".into(),
            update_channel: "prerelease".into(),
            source: Some(RuntimeSource {
                kind: "github".into(),
                repo: "ggml-org/llama.cpp".into(),
                tag: "b12921".into(),
                url: "https://github.com/ggml-org/llama.cpp/releases/download/b12921/a.zip".into(),
            }),
            added_at: 1,
        });

        let new_source = RuntimeSource {
            kind: "github".into(),
            repo: "ggml-org/llama.cpp".into(),
            tag: "b13000".into(),
            url: "https://github.com/ggml-org/llama.cpp/releases/download/b13000/a.zip".into(),
        };
        let updated = refresh_runtime_after_inplace_update(
            &mut store,
            "rt1",
            &InPlaceVersionInfo {
                build: "13000".into(),
                commit: "bbb".into(),
                version_line: "version: 13000 (bbb)".into(),
                backend: "CUDA 12.4".into(),
                update_channel: "prerelease".into(),
                source: new_source.clone(),
                name: "llama.cpp b13000 · CUDA 12.4".into(),
            },
        )
        .unwrap();

        // 目录、启动程序、id 不变——配置引用的路径因此无需迁移。
        assert_eq!(
            updated.root,
            "C:/runtimes/llama-b12921-bin-win-cuda-12.4-x64"
        );
        assert_eq!(updated.exe, "llama-server.exe");
        assert_eq!(updated.id, "rt1");
        assert!(updated.managed);
        // 版本信息与来源更新为新版。
        assert_eq!(updated.build, "13000");
        assert_eq!(updated.commit, "bbb");
        assert_eq!(updated.version_line, "version: 13000 (bbb)");
        assert_eq!(updated.source.as_ref().unwrap().tag, "b13000");
        assert_eq!(updated.name, "llama.cpp b13000 · CUDA 12.4");
        // 清单里的条目已同步。
        assert_eq!(store.runtimes[0], updated);
        // 找不到的 id 报错而不是静默新增。
        assert!(refresh_runtime_after_inplace_update(
            &mut store,
            "missing",
            &InPlaceVersionInfo {
                build: String::new(),
                commit: String::new(),
                version_line: String::new(),
                backend: String::new(),
                update_channel: "stable".into(),
                source: RuntimeSource::default(),
                name: String::new(),
            },
        )
        .is_err());
    }

    #[test]
    fn refresh_runtime_after_inplace_update_keeps_manual_name() {
        use crate::runtimes::{
            refresh_runtime_after_inplace_update, InPlaceVersionInfo, RuntimeEntry, RuntimeSource,
        };

        let mut store = crate::runtimes::RuntimeStore::default();
        store.runtimes.push(RuntimeEntry {
            id: "rt-manual".into(),
            name: "我的本地版本".into(),
            family: "llama.cpp".into(),
            kind: "custom".into(),
            root: "D:/tools/llama".into(),
            exe: "llama-server.exe".into(),
            managed: false,
            build: "12921".into(),
            version_line: "version: 12921 (aaa)".into(),
            commit: "aaa".into(),
            backend: "CUDA 12.4".into(),
            update_channel: "stable".into(),
            source: Some(RuntimeSource {
                kind: "github".into(),
                repo: "ggml-org/llama.cpp".into(),
                tag: "b12921".into(),
                url: "https://github.com/ggml-org/llama.cpp/releases/download/b12921/a.zip".into(),
            }),
            added_at: 1,
        });

        let updated = refresh_runtime_after_inplace_update(
            &mut store,
            "rt-manual",
            &InPlaceVersionInfo {
                build: "13000".into(),
                commit: "bbb".into(),
                version_line: "version: 13000 (bbb)".into(),
                backend: "CUDA 12.4".into(),
                update_channel: "stable".into(),
                source: RuntimeSource {
                    kind: "github".into(),
                    repo: "ggml-org/llama.cpp".into(),
                    tag: "b13000".into(),
                    url: "https://github.com/ggml-org/llama.cpp/releases/download/b13000/a.zip"
                        .into(),
                },
                name: "llama.cpp b13000 · CUDA 12.4".into(),
            },
        )
        .unwrap();

        // 手动登记的版本：用户自定义名称不被自动生成的名称覆盖。
        assert_eq!(updated.name, "我的本地版本");
        assert!(!updated.managed);
        assert_eq!(updated.root, "D:/tools/llama");
        assert_eq!(updated.exe, "llama-server.exe");
        // 版本信息与来源照常更新。
        assert_eq!(updated.build, "13000");
        assert_eq!(updated.source.as_ref().unwrap().tag, "b13000");
        assert_eq!(store.runtimes[0], updated);
    }

    #[test]
    fn cuda_major_from_dlls_detects_installed_major_version() {
        use crate::runtimes::cuda_major_from_dlls;

        let dir = test_temp_dir("cuda-major");
        // CUDA 13 的运行时 DLL：文件名后缀就是主版本号。
        std::fs::write(dir.join("cudart64_13.dll"), b"").unwrap();
        std::fs::write(dir.join("cublas64_13.dll"), b"").unwrap();
        std::fs::write(dir.join("cublasLt64_13.dll"), b"").unwrap();
        assert_eq!(cuda_major_from_dlls(&dir), Some(13));

        // 混入 12 的 DLL：主版本不一致，不猜。
        std::fs::write(dir.join("cudart64_12.dll"), b"").unwrap();
        assert_eq!(cuda_major_from_dlls(&dir), None);

        // 没有 CUDA DLL：返回 None。
        let empty = test_temp_dir("cuda-major-empty");
        assert_eq!(cuda_major_from_dlls(&empty), None);

        // 只有 cublasLt64_ 前缀也能识别。
        let lt_dir = test_temp_dir("cuda-major-lt");
        std::fs::write(lt_dir.join("cublasLt64_13.dll"), b"").unwrap();
        assert_eq!(cuda_major_from_dlls(&lt_dir), Some(13));

        // 传入文件路径时扫其所在目录（exe 与 DLL 同级）。
        let exe = lt_dir.join("llama-server.exe");
        std::fs::write(&exe, b"").unwrap();
        assert_eq!(cuda_major_from_dlls(&exe), Some(13));
    }

    #[test]
    fn cuda_major_of_backend_parses_label() {
        use crate::sources::cuda_major_of_backend;

        assert_eq!(cuda_major_of_backend("CUDA 13.5"), Some(13));
        assert_eq!(cuda_major_of_backend("CUDA 12.4"), Some(12));
        assert_eq!(cuda_major_of_backend("CUDA"), None);
        assert_eq!(cuda_major_of_backend("Vulkan"), None);
        assert_eq!(cuda_major_of_backend(""), None);
    }
}
