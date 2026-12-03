export interface ServerConfig {
  llama_server_path: string;
  model: string;
  model_dir: string;
  host: string;
  port: number;
  ctx_size: number;
  n_predict: number;
  n_gpu_layers: number;
  threads: number;
  batch_size: number;
  temp: number;
  flash_attn: string;
  mmap: boolean;
  mlock: boolean;
  enabled_advanced_params: string[];
  // 临时禁用的高级参数键：卡片仍显示、值保留，但本次启动不写入命令行。
  disabled_advanced_params: string[];
  // 一键传参写入的自定义参数：原样追加到启动命令行末尾（含未知 flag）。
  extra_args: string[];
  // 临时禁用的自定义参数（双列表方案）：文本保留但不写入启动命令行。
  disabled_extra_args: string[];
  // ── 结构化高级参数（数据驱动，声明真源见 src-tauri/src/params.rs）──────
  // 已启用（卡片显示）的参数键，顺序 = 用户添加顺序 = 命令行顺序。
  enabled_structured_params: string[];
  // 临时禁用：卡片仍显示、值保留，但本次启动不写入命令行。
  disabled_structured_params: string[];
  // 值统一以字符串存储，类型/默认值/候选项由注册表声明，渲染与序列化时按声明还原。
  structured_params: Record<string, string>;
}

// 结构化高级参数的类型标签，与 Rust params::ParamType 一一对应。
export type ParamType = 'int' | 'float' | 'bool' | 'str' | 'enum';

// 单个官方参数的声明。后端 get_param_registry 返回该数组，前端据此通用渲染控件，
// 避免为每个参数硬编码一段 UI（约 160 个参数）。
export interface ParamSpec {
  key: string;
  flag: string;
  type: ParamType;
  default: string;
  min?: number;
  max?: number;
  choices?: string[];
  // 可选控件形态提示（与 Rust ParamSpec.widget 同步）：'file-model-dir' = 文本输入旁附
  // 「浏览」按钮，文件选择器优先从模型目录打开并按 GGUF 过滤（仅 mmproj——投影文件即
  // GGUF，与模型文件同目录）；'file-server-dir' = 优先从 llama-server 路径父目录打开、
  // 无过滤器（仅聊天模板文件——常与 llama-server 发行包放在一起）；'file' = 通用文件
  // 选择器，不指定起始目录与过滤器（基线形态，当前无使用者）；缺省 = 纯文本输入。
  // 只影响渲染，不改参数序列化语义。
  widget?: 'file' | 'file-model-dir' | 'file-server-dir';
  enabled_by_default: boolean;
}

export interface ServerStatus {
  running: boolean;
  // 是否由本应用拉起：仅受管的服务允许本应用停止（外部服务不归本应用管）。
  managed: boolean;
  pid: number | null;
  port: number;
  host: string;
  url: string;
  // 本应用当前拉起的启动程序路径（未运行/外部服务为空串），用于对比运行中版本与当前配置。
  exe_path: string;
}

// 多配置管理：默认配置（只读模板）+ 命名配置库 + 当前选中名。
// active 为 "default" 时表示处于默认配置。
export interface ConfigsState {
  default: ServerConfig;
  configs: Record<string, ServerConfig>;
  active: string;
}

export interface ServerLogLine {
  ts: string;
  level: string;
  text: string;
}

// llama-server 推理性能快照（perf://update 载荷 / get_perf_stats 返回值）。
// 由后端解析 llama-server 日志中的 timings 行而来，无需 --metrics 等额外参数：
// last_* = 最近一次样本（tps 已扣每批固定开销）；*_tps_est = 会话速度估计
// （下限包络拟合的斜率倒数，对并发挤占/卡顿等「只变慢」的噪声稳健；拟合未就绪为 null）。
// last_prompt_wait_ms / last_prompt_cache_hit_pct 仅 KVMem fork 有值：本轮预处理墙钟
// 与缓存命中率（面板小字）；官方 llama.cpp 无对应日志，恒为 null。
// last_draft_* = 最近一次「带草稿」请求（官方 llama.cpp 投机解码，含 MTP draft-mtp）的
// 接受统计：accepted/total 为接受数与验证总数、accept_rate 为接受率（0–1）、mean_len
// 为平均每验证步接受长度（旧版日志无此字段为 null）；KVMem fork 与无投机解码时全为 null。
// 服务进程启动/退出时后端清零并推送空快照，前端将无数据快照归一为 null 以隐藏区块。
export interface PerfSnapshot {
  last_prompt_tokens: number | null;
  last_prompt_ms: number | null;
  last_prompt_tps: number | null;
  prompt_tps_est: number | null;
  last_gen_tokens: number | null;
  last_gen_ms: number | null;
  last_gen_tps: number | null;
  gen_tps_est: number | null;
  requests: number;
  last_prompt_wait_ms: number | null;
  last_prompt_cache_hit_pct: number | null;
  last_draft_accepted: number | null;
  last_draft_total: number | null;
  last_draft_accept_rate: number | null;
  last_draft_mean_len: number | null;
}

// 应用级设置（与服务器启动配置 ServerConfig 解耦）。
// update_proxy 留空 = 更新与版本下载直连；填写 = 两者都走该代理地址。
// auto_check_updates = 启动时是否自动检查更新（不打扰：仅提示+徽标，绝不静默安装）。
// recent_servers = 本机用过的 llama-server 可执行文件路径（索引 0 最近用过），供路径输入框给候选。
// recent_model_dirs = 本机用过的模型目录（与 recent_servers 同款 MRU 机制），供模型目录输入框给候选。
// minimize_to_tray = 窗口关闭行为：null = 未选择过（关闭时弹窗询问）；
// true = 最小化到系统托盘；false = 直接退出。
// show_log_times = 日志是否显示时间戳：null = 未设置（默认显示，兼容旧 settings.json）；
// true = 显示，false = 隐藏（隐藏时时间列宽度让给日志正文）。
// ui_theme = 界面风格：null = 未设置（按羊皮纸 parchment 渲染）；
// 'default' | 'parchment' = 用户在设置里选择过。
// start_hidden_to_tray = 启动时隐藏到托盘：false（默认）= 应用启动时正常显示主窗口；
// true = 启动阶段后端把主窗隐藏到托盘（不显示、仅留托盘图标，改动下次启动生效）。
export interface AppSettings {
  update_proxy: string;
  auto_check_updates: boolean;
  recent_servers: string[];
  recent_model_dirs: string[];
  minimize_to_tray: boolean | null;
  show_log_times: boolean | null;
  ui_theme: string | null;
  start_hidden_to_tray: boolean;
  // 任务栏常驻性能小窗（仅 Windows）：开关 + 勾选参数（taskbar_widget::ITEM_KEYS 子集）
  // + 样式（default | transparent）、排列（single | double）与详细数据（内存/显存显示已用/总量 GB）。
  taskbar_metrics_enabled: boolean;
  taskbar_metrics_items: string[];
  taskbar_metrics_style: string;
  taskbar_metrics_layout: string;
  taskbar_metrics_detailed: boolean;
  // 阻止系统休眠：keep_awake_manual 由托盘右键复选项控制（不在设置面板显示）；
  // keep_awake_with_server / keep_awake_display 由设置面板「电源与休眠」分组控制，
  // display 默认 false（默认允许息屏，仅阻止系统睡眠）。
  keep_awake_manual: boolean;
  keep_awake_with_server: boolean;
  keep_awake_display: boolean;
  // 手动开关的时长：0 = 永久，正数 = 分钟数；keep_awake_until 是定时的绝对到期 Unix 秒。
  keep_awake_duration_minutes: number;
  keep_awake_until: number | null;
  // GitHub API 认证模式：none | gh_cli | token；github_token 仅用于 token 模式。
  github_auth_mode: string;
  github_auto_authorize_gh: boolean;
  github_token: string;
}

export type GithubAuthMode = 'none' | 'gh_cli' | 'token';

export interface GithubAuthStatus {
  mode: GithubAuthMode | string;
  has_token: boolean;
  token_preview: string;
  auto_authorize_gh: boolean;
}

export interface GithubRateLimit {
  limit: number;
  remaining: number;
  reset: number;
}

export interface GithubAuthCheckResult {
  status: GithubAuthStatus;
  rate_limit: GithubRateLimit | null;
  warning: string;
}

export type UiTheme = 'default' | 'parchment';

// 路径输入框的候选项，llama-server 路径与模型目录共用
// （list_recent_servers / remove_recent_server / list_recent_model_dirs / remove_recent_model_dir 的载荷）。
// 后端把「最近用过」和「各命名配置里用过的路径」合并成一份候选；
// used_by_config = 该路径仍被某条命名配置引用 —— 从历史里忘掉它不会有可见效果，故不给 ×。
export interface PathCandidate {
  path: string;
  used_by_config: boolean;
}

// ── 运行时（llama.cpp 构建）登记表 ─────────────────────────────────────
// 官方构建与各类 fork 统一建模：身份 = root + exe，build / version_line 只是展示字段
// （fork 的 --version 可能不存在或格式不同，不能作为主键）。
export interface RuntimeSource {
  // manual | github | archive（B 阶段的自定义下载源复用这组字段）
  kind: string;
  repo: string;
  tag: string;
  url: string;
}

export interface RuntimeEntry {
  id: string;
  name: string;
  // 构建家族，自由文本（llama.cpp / ik_llama.cpp / ...），不维护枚举表
  family: string;
  // official | fork | custom，仅用于筛选与徽章
  kind: string;
  // 绝对路径（/ 分隔）
  root: string;
  // 相对 root 的启动程序路径（也允许绝对路径）
  exe: string;
  // 本应用下载解压的目录才允许删除文件；手工登记的引用型目录恒为 false
  managed: boolean;
  build: string;
  version_line: string;
  commit: string;
  backend: string;
  update_channel: RuntimeUpdateChannel;
  source: RuntimeSource | null;
  added_at: number;
}

// 列表项：清单字段 + 现场校验结果。
export interface RuntimeView extends RuntimeEntry {
  exe_path: string;
  missing: boolean;
  // 仍指向该启动程序的命名配置
  used_by: string[];
}

// `--version` 探测结果。ok = 进程正常结束，不代表一定读到了版本号。
export interface RuntimeProbe {
  ok: boolean;
  build: string;
  commit: string;
  version_line: string;
  error: string;
}

// 选中目录后的扫描结果：auto 为空表示按约定名字没找到启动程序，需用户手动指定。
export interface RuntimeDetect {
  root: string;
  candidates: string[];
  auto: string | null;
  probe: RuntimeProbe | null;
  backend: string;
}

// 内置下载来源（官方 + 社区分支）。id 与后端 sources.rs 的 SOURCES 对齐。
export interface RuntimeSourceInfo {
  id: string;
  name: string;
  repo: string;
  family: string;
  kind: string;
}

export interface RuntimeSourcesView {
  sources: RuntimeSourceInfo[];
  // 默认安装父目录：%LOCALAPPDATA%/OhMyLlama/runtimes
  install_root: string;
  recommended_backends: string[];
  gpu_summary: string;
}

// 某个 release 下按当前平台过滤后的安装包。
export interface SourceAsset {
  name: string;
  // 面向用户的后端标签（CPU / CUDA 12.4 / Vulkan / ROCm gfx110X；通用包为空串）
  label: string;
  size: number;
  extra_size: number;
  url: string;
  backend: string;
  recommended: boolean;
  // 与当前已装版本的后端版本一致（更新选包弹窗用）；下载场景恒为 false。
  current?: boolean;
}

export interface SourceRelease {
  tag: string;
  name: string;
  published_at: string;
  prerelease: boolean;
  assets: SourceAsset[];
}

// 下载/解压进度事件（runtime-install://progress）。
export interface RuntimeInstallProgress {
  source_id: string;
  asset: string;
  // download | extract | done | commit
  phase: string;
  received: number;
  total: number;
  step: number;
  steps: number;
}

export interface InstallRuntimeResult {
  runtime: RuntimeView;
  warning: string;
  self_check_passed: boolean;
}

export interface UpdateRuntimeResult {
  runtime: RuntimeView;
  warning: string;
}

// list_runtime_update_assets：更新到目标 tag 的可选安装包。
// auto_name 非空表示身份线索能唯一确定、无需用户选择。
export interface RuntimeUpdateAssets {
  tag: string;
  auto_name: string;
  assets: SourceAsset[];
}

export type RuntimeTaskStatus = 'queued' | 'running' | 'succeeded' | 'failed' | 'cancelled';

export interface RuntimeTask {
  id: string;
  kind: 'update' | 'download';
  key: string;
  title: string;
  subtitle: string;
  status: RuntimeTaskStatus;
  progress: RuntimeInstallProgress | null;
  error?: string;
  cancelError?: string;
  cancelRequested?: boolean;
  runtimeId?: string;
  runtimeExePath?: string;
  tag: string;
  sourceId?: string | null;
  repo?: string | null;
  assetName?: string;
  parentDir?: string;
}

export type RuntimeUpdateChannel = 'stable' | 'prerelease';

export interface RuntimeUpdateCheck {
  runtime_id: string;
  repo: string;
  channel: RuntimeUpdateChannel;
  current_tag: string;
  current_build: string;
  latest_tag: string;
  latest_name: string;
  published_at: string;
  prerelease: boolean;
  release_url: string;
  status:
    'up_to_date' | 'update_available' | 'older_than_current' | 'unknown_current' | 'no_releases';
  matched_by_build: boolean;
  has_compatible_assets: boolean;
}
