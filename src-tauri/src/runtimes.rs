//! 运行时（llama.cpp 构建）登记表：官方构建与各类 fork 统一建模为 Runtime。
//!
//! 身份 = 一个目录 + 一个启动程序，版本号只是展示字段：fork 的 `--version`
//! 可能不存在、格式也可能与官方不同，不能让版本号成为主键。
//!
//! 存储：
//! - `%APPDATA%/OhMyLlama/runtimes.json` 是唯一真源；
//! - 引用的目录（用户自编译 / 第三方发布包）里不写任何文件；
//! - `managed=true` 预留给本应用自行下载解压的目录，只有托管条目才允许删除本地目录。
//!
//! 启动程序识别规则（产品约定）：
//! 1. 目录（及最多 2 层子目录）里有 llama-serve / llama-server / server（含 .exe、大小写不敏感）→ 自动识别；
//! 2. 没有 → 返回空候选，由前端提示用户手动指定；指定结果存进清单，后续不再依赖名字。

use serde::{Deserialize, Serialize};
use std::collections::{HashSet, VecDeque};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant};

/// 探测 `--version` 的硬超时：fork 可能不认这个参数，直接按普通启动流程跑起来。
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// 探测输出每路流（stdout / stderr）最多保留的字节数；超出后继续排空管道但不缓冲。
const PROBE_MAX_OUTPUT_BYTES: usize = 64 * 1024;

/// 识别顺序即优先级：`llama-serve` 是较新的入口名，`server` 是 b3334 之前的老名字。
/// 统一小写比较，并允许省略 .exe。
const SERVER_NAMES: &[&str] = &["llama-serve", "llama-server", "server"];

/// 向下扫描候选可执行文件的最大子目录深度（0 = 根目录本身）。
const SCAN_MAX_DEPTH: usize = 2;

/// 扫描候选目录时跳过的构建/版本控制/缓存目录名（小写）。
const SKIP_SCAN_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    ".vs",
    ".vscode",
    ".cargo",
    "cmakefiles",
    "node_modules",
    "__macosx",
    "target",
];

const SCHEMA: u32 = 1;

/// 串行化所有 `runtimes.json` 读-改-写操作，避免并发请求互相覆盖。
pub(crate) static RUNTIME_STORE_LOCK: Mutex<()> = Mutex::new(());

fn default_kind() -> String {
    "fork".to_string()
}

pub(crate) fn default_update_channel() -> String {
    "stable".to_string()
}

pub(crate) fn normalize_update_channel(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "prerelease" | "preview" => "prerelease".to_string(),
        _ => default_update_channel(),
    }
}

fn default_schema() -> u32 {
    SCHEMA
}

/// 下载来源。手工登记不填，应用下载的条目写入 GitHub 来源信息。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct RuntimeSource {
    /// manual | github | archive
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub tag: String,
    #[serde(default)]
    pub url: String,
}

/// 一条已登记的运行时。字段全部带缺省，保证旧清单能被新版本读取。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeEntry {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub family: String,
    /// official | fork | custom（只影响筛选与展示，不参与行为判断）
    #[serde(default = "default_kind")]
    pub kind: String,
    /// 绝对路径（统一用 / 分隔）
    pub root: String,
    /// 相对 root 的启动程序路径；也可存绝对路径（用户指定的程序不在 root 内时）
    #[serde(default)]
    pub exe: String,
    /// 本应用创建 / 解压的目录才允许删除文件；手工登记恒为 false
    #[serde(default)]
    pub managed: bool,
    #[serde(default)]
    pub build: String,
    #[serde(default)]
    pub version_line: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub backend: String,
    /// stable | prerelease：仅影响该版本的 GitHub 更新检查。
    #[serde(default = "default_update_channel")]
    pub update_channel: String,
    #[serde(default)]
    pub source: Option<RuntimeSource>,
    #[serde(default)]
    pub added_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeStore {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub runtimes: Vec<RuntimeEntry>,
    /// 旧清单的一次性官方归类是否已执行；用户手动改过 kind 后不再自动覆盖。
    #[serde(default)]
    pub classified: bool,
}

impl Default for RuntimeStore {
    fn default() -> Self {
        Self {
            schema: SCHEMA,
            runtimes: Vec::new(),
            classified: false,
        }
    }
}

/// 返回给前端的运行时视图：清单字段 + 现场校验结果。
#[derive(Debug, Clone, Serialize)]
pub struct RuntimeView {
    #[serde(flatten)]
    pub entry: RuntimeEntry,
    pub exe_path: String,
    /// 目录或启动程序已不存在（外置盘未插、目录被挪走等）
    pub missing: bool,
    /// 仍指向该启动程序的命名配置
    pub used_by: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Default)]
pub struct ProbeResult {
    /// 进程正常结束（不代表一定读到了版本号）
    pub ok: bool,
    pub build: String,
    pub commit: String,
    /// 命中的原始版本行；未命中时为输出首行
    pub version_line: String,
    pub error: String,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ParsedVersion {
    pub(crate) build: String,
    pub(crate) commit: String,
    pub(crate) line: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeDetect {
    pub root: String,
    pub candidates: Vec<String>,
    pub auto: Option<String>,
    pub backend: String,
    pub probe: Option<ProbeResult>,
}

pub(crate) fn store_path(app_data: &Path) -> PathBuf {
    app_data.join("OhMyLlama").join("runtimes.json")
}

/// 本应用自己安装运行时的落盘位置。大文件不进 Roaming，优先 LOCALAPPDATA。
pub fn install_root() -> Result<PathBuf, String> {
    let base = std::env::var("LOCALAPPDATA")
        .ok()
        .map(PathBuf::from)
        .or_else(|| crate::resolve_app_data().ok())
        .ok_or_else(|| "无法定位应用数据目录。".to_string())?;
    Ok(base.join("OhMyLlama").join("runtimes"))
}

/// 严格读取清单：文件不存在时返回空清单；若存在但读取或 JSON 解析失败则报错，
/// 防止后续写盘把损坏但仍可人工抢救的清单静默清空。
pub(crate) fn load_store_checked(path: &Path) -> Result<RuntimeStore, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            return Ok(RuntimeStore::default());
        }
        Err(err) => {
            return Err(format!("读取运行时清单失败（请检查文件权限或备份）：{err}"));
        }
    };
    if text.trim().is_empty() {
        return Err("运行时清单文件为空，已拒绝覆盖以防数据丢失。".to_string());
    }
    let mut store: RuntimeStore = serde_json::from_str(&text)
        .map_err(|err| format!("解析运行时清单失败（文件可能已损坏，已拒绝覆盖）：{err}"))?;
    if store.schema == 0 {
        store.schema = SCHEMA;
    }
    Ok(store)
}

/// 同目录写临时文件 + sync + 原子替换，避免写入中途断电或并发导致清单半截损坏。
pub(crate) fn save_store(path: &Path, store: &RuntimeStore) -> Result<(), String> {
    let parent = path
        .parent()
        .ok_or_else(|| "运行时清单路径无效。".to_string())?;
    std::fs::create_dir_all(parent).map_err(|err| format!("创建运行时目录失败: {err}"))?;
    let text = serde_json::to_string_pretty(store)
        .map_err(|err| format!("序列化运行时清单失败: {err}"))?;
    let file_name = path
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_else(|| "runtimes.json".to_string());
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
        return Err(format!("写入运行时清单临时文件失败: {err}"));
    }
    if let Err(err) = std::fs::rename(&tmp, path) {
        let _ = std::fs::remove_file(&tmp);
        return Err(format!("替换运行时清单失败: {err}"));
    }
    Ok(())
}

/// 路径统一为 / 分隔，清单里只存这一种形态（Windows 的 \\ 与 / 混用会攒出重复条目）。
pub(crate) fn display_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// 启动程序名 → 优先级。只认文件名，不读内容；不猜 fork 家族。
pub(crate) fn server_rank(file_name: &str) -> Option<usize> {
    let lower = file_name.trim().to_ascii_lowercase();
    let stem = lower.strip_suffix(".exe").unwrap_or(lower.as_str());
    SERVER_NAMES.iter().position(|name| *name == stem)
}

fn should_skip_scan_dir(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    lower.is_empty() || lower.starts_with('.') || SKIP_SCAN_DIRS.contains(&lower.as_str())
}

/// 扫描目录及最多 2 层子目录中的启动程序候选，按 (深度, 入口名优先级, 路径) 排序。
pub(crate) fn scan_candidates(dir: &Path) -> Vec<PathBuf> {
    let mut hits: Vec<(usize, usize, PathBuf)> = Vec::new();
    let mut queue: VecDeque<(usize, PathBuf)> = VecDeque::new();
    queue.push_back((0, dir.to_path_buf()));

    while let Some((depth, current)) = queue.pop_front() {
        let Ok(entries) = std::fs::read_dir(&current) else {
            continue;
        };
        let mut subdirs: Vec<PathBuf> = Vec::new();
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            let path = entry.path();
            if ft.is_file() {
                let name = entry.file_name().to_string_lossy().to_string();
                if let Some(rank) = server_rank(&name) {
                    hits.push((depth, rank, path));
                }
            } else if ft.is_dir() && depth < SCAN_MAX_DEPTH {
                let name = entry.file_name().to_string_lossy().to_string();
                if !should_skip_scan_dir(&name) {
                    subdirs.push(path);
                }
            }
        }
        subdirs.sort();
        for sub in subdirs {
            queue.push_back((depth + 1, sub));
        }
    }

    hits.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.cmp(&b.1))
            .then_with(|| a.2.cmp(&b.2))
    });
    hits.into_iter().map(|(_, _, path)| path).collect()
}

fn collect_dir_filenames(dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().map(|ft| ft.is_file()).unwrap_or(false) {
            out.push(entry.file_name().to_string_lossy().to_ascii_lowercase());
        }
    }
}

fn path_tokens(path: &Path) -> Vec<String> {
    display_path(path)
        .to_ascii_lowercase()
        .split(['/', '-', '_', '.', ' '])
        .filter(|seg| !seg.is_empty())
        .map(str::to_string)
        .collect()
}

fn cuda_version_from_path(path: &Path) -> Option<String> {
    let text = display_path(path).to_ascii_lowercase();
    let idx = text.find("cuda-")?;
    let rest = &text[idx + 5..];
    let version: String = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
        .collect();
    if version.is_empty() {
        None
    } else {
        Some(version.trim_end_matches('.').to_string())
    }
}

/// 从目录里的 CUDA 运行时 DLL 文件名探测 CUDA 主版本：cudart64_13.dll / cublas64_12.dll
/// 的文件名后缀就是主版本号，比路径关键词可靠（手动登记的目录路径往往不含版本信息）。
/// 传入文件路径时扫其所在目录（exe 与 DLL 同级）。多个 DLL 主版本不一致时返回 None，不猜。
pub(crate) fn cuda_major_from_dlls(path: &Path) -> Option<u32> {
    let dir = if path.is_file() { path.parent()? } else { path };
    let mut files = Vec::new();
    collect_dir_filenames(dir, &mut files);
    let mut majors: Vec<u32> = Vec::new();
    for name in &files {
        for prefix in ["cudart64_", "cublas64_", "cublaslt64_"] {
            if let Some(rest) = name.strip_prefix(prefix) {
                let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
                if let Ok(major) = digits.parse::<u32>() {
                    if !majors.contains(&major) {
                        majors.push(major);
                    }
                }
            }
        }
    }
    if majors.len() == 1 {
        Some(majors[0])
    } else {
        None
    }
}

/// 推断本地运行时加速后端：优先依据 exe 同级 / 根目录内的特征 DLL，
/// 其次匹配路径关键词（按 token 匹配避免误命中）。
pub(crate) fn infer_backend(exe: Option<&Path>, root: &Path) -> String {
    let mut files = Vec::new();
    if let Some(exe_path) = exe {
        if let Some(parent) = exe_path.parent() {
            collect_dir_filenames(parent, &mut files);
        }
    }
    collect_dir_filenames(root, &mut files);

    let has_file = |prefix: &str| files.iter().any(|name| name.starts_with(prefix));

    let mut tokens = path_tokens(root);
    if let Some(exe_path) = exe {
        tokens.extend(path_tokens(exe_path));
    }
    let has_token = |target: &str| tokens.iter().any(|tok| tok == target);

    let cuda_ver = exe
        .and_then(cuda_version_from_path)
        .or_else(|| cuda_version_from_path(root));

    if has_file("ggml-cuda")
        || has_file("libggml-cuda")
        || has_file("cublas64_")
        || has_file("cudart64_")
    {
        return match cuda_ver {
            Some(ver) if !ver.is_empty() => format!("CUDA {ver}"),
            _ => "CUDA".to_string(),
        };
    }
    if has_file("ggml-vulkan") || has_file("libggml-vulkan") {
        return "Vulkan".to_string();
    }
    if has_file("ggml-hip")
        || has_file("libggml-hip")
        || has_file("amdhip64")
        || has_file("hipblas")
    {
        return "ROCm".to_string();
    }
    if has_file("ggml-sycl") || has_file("libggml-sycl") {
        return "SYCL".to_string();
    }
    if has_file("ggml-opencl") || has_file("libggml-opencl") {
        return "OpenCL".to_string();
    }

    if has_token("cuda") {
        return match cuda_ver {
            Some(ver) if !ver.is_empty() => format!("CUDA {ver}"),
            _ => "CUDA".to_string(),
        };
    }
    if has_token("vulkan") {
        return "Vulkan".to_string();
    }
    if has_token("rocm") || tokens.iter().any(|t| t.starts_with("gfx") && t.len() > 3) {
        if let Some(gfx) = tokens
            .iter()
            .find(|t| t.starts_with("gfx") && t[3..].chars().all(|c| c.is_ascii_alphanumeric()))
        {
            return format!("ROCm {gfx}");
        }
        return "ROCm".to_string();
    }
    if has_token("hip") {
        return "HIP".to_string();
    }
    if has_token("sycl") {
        return "SYCL".to_string();
    }
    if has_token("opencl") {
        return "OpenCL".to_string();
    }
    if has_file("ggml-cpu") || has_file("libggml-cpu") || has_token("cpu") {
        return "CPU".to_string();
    }
    String::new()
}

/// 解析 `--version` 输出里的版本行。只认行首为 `build:` 或 `version:` 的行，
/// 避免误抓 `CUDA Driver Version:`、`Runtime Version:` 等驱动/库输出。
/// 新版格式 `version: 1.1.0-dev (build 12939, commit 0df40737c)`：首个 token 是语义化
/// 版本而非构建号，构建号在括号里的 `build NNNN`；此时 build 取构建号（与 GitHub tag
/// bNNNN 对应），语义化版本保留在 line 里展示。旧格式 `version: 5412 (deadbeef)` 不变。
pub(crate) fn parse_version_line(text: &str) -> Option<ParsedVersion> {
    let line = text.lines().map(str::trim).find(|line| {
        let lower = line.to_ascii_lowercase();
        lower.starts_with("build:") || lower.starts_with("version:")
    })?;
    let lower = line.to_ascii_lowercase();
    let key_len = if lower.starts_with("build:") { 6 } else { 8 };
    let rest = line[key_len..].trim();
    let first = rest
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches(',')
        .to_string();
    if first.is_empty() {
        return None;
    }
    let paren = rest.find('(').and_then(|start| {
        rest[start + 1..]
            .find(')')
            .map(|end| rest[start + 1..start + 1 + end].to_string())
    });
    // 括号内形如 `build 12939, commit xxx`：提取构建号作为 build。
    let inner_build = paren.as_deref().and_then(|inner| {
        let lower = inner.to_ascii_lowercase();
        let idx = lower.find("build")?;
        let digits: String = inner[idx + 5..]
            .trim_start_matches([':', ' '])
            .chars()
            .take_while(|ch| ch.is_ascii_digit())
            .collect();
        if digits.is_empty() {
            None
        } else {
            Some(digits)
        }
    });
    let (build, commit) = match inner_build {
        Some(number) => {
            let commit = paren
                .as_deref()
                .and_then(|inner| {
                    let lower = inner.to_ascii_lowercase();
                    let idx = lower.find("commit")?;
                    let token = inner[idx + 6..]
                        .trim_start_matches([':', ' '])
                        .split([',', ' '])
                        .next()
                        .unwrap_or("")
                        .trim();
                    if token.is_empty() {
                        None
                    } else {
                        Some(token.to_string())
                    }
                })
                .unwrap_or_default();
            (number, commit)
        }
        None => (first, paren.unwrap_or_default()),
    };
    Some(ParsedVersion {
        build,
        commit,
        line: line.to_string(),
    })
}

fn read_capped(mut reader: impl Read, max_bytes: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        match reader.read(&mut buf) {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if out.len() < max_bytes {
                    let take = n.min(max_bytes - out.len());
                    out.extend_from_slice(&buf[..take]);
                }
                // 超出截断上限后继续排空管道，避免写满 4KB 缓冲区导致子进程死锁。
            }
        }
    }
    out
}

fn first_non_empty_line(text: &str) -> String {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or("")
        .to_string()
}

fn format_exit_code(status: std::process::ExitStatus) -> String {
    match status.code() {
        Some(code) if !(0..=0xFFFF).contains(&code) => format!("0x{:08X}", code as u32),
        Some(code) => code.to_string(),
        None => "未知".to_string(),
    }
}

/// 同步探测：最多等 5 秒，超时立即杀进程，并发排空 stdout/stderr 并校验退出码。
pub(crate) fn probe_version(exe: &Path) -> ProbeResult {
    if !exe.is_file() {
        return ProbeResult {
            error: "启动程序不存在。".into(),
            ..Default::default()
        };
    }
    let mut cmd = std::process::Command::new(exe);
    cmd.arg("--version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    if let Some(dir) = exe.parent() {
        cmd.current_dir(dir);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW：探测不该闪黑框。
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(err) => {
            return ProbeResult {
                error: format!("无法执行启动程序：{err}"),
                ..Default::default()
            }
        }
    };

    let out_handle = child
        .stdout
        .take()
        .map(|out| std::thread::spawn(move || read_capped(out, PROBE_MAX_OUTPUT_BYTES)));
    let err_handle = child
        .stderr
        .take()
        .map(|err| std::thread::spawn(move || read_capped(err, PROBE_MAX_OUTPUT_BYTES)));

    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut timed_out = false;
    let mut exit_status = None;
    let mut wait_err = None;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                exit_status = Some(status);
                break;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(err) => {
                wait_err = Some(err);
                break;
            }
        }
    }

    let out_bytes = out_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();
    let err_bytes = err_handle
        .and_then(|handle| handle.join().ok())
        .unwrap_or_default();

    let mut text = String::from_utf8_lossy(&out_bytes).into_owned();
    let err_text = String::from_utf8_lossy(&err_bytes);
    if !err_text.trim().is_empty() {
        if !text.is_empty() {
            text.push('\n');
        }
        text.push_str(&err_text);
    }

    if timed_out {
        return ProbeResult {
            error: format!("探测超时（{} 秒），已结束进程", PROBE_TIMEOUT.as_secs()),
            version_line: first_non_empty_line(&text),
            ..Default::default()
        };
    }
    if let Some(err) = wait_err {
        return ProbeResult {
            error: format!("等待探测进程失败：{err}"),
            version_line: first_non_empty_line(&text),
            ..Default::default()
        };
    }
    if let Some(status) = exit_status {
        if !status.success() {
            let code = format_exit_code(status);
            let summary = first_non_empty_line(&text);
            let error = if summary.is_empty() {
                format!("进程异常退出（退出码 {code}）")
            } else {
                format!("进程异常退出（退出码 {code}）：{summary}")
            };
            return ProbeResult {
                ok: false,
                version_line: summary,
                error,
                ..Default::default()
            };
        }
    }
    match parse_version_line(&text) {
        Some(parsed) => ProbeResult {
            ok: true,
            build: parsed.build,
            commit: parsed.commit,
            version_line: parsed.line,
            error: String::new(),
        },
        None => ProbeResult {
            ok: true,
            version_line: first_non_empty_line(&text),
            ..Default::default()
        },
    }
}

pub(crate) fn resolve_exe(entry: &RuntimeEntry) -> String {
    let exe = entry.exe.trim();
    if exe.is_empty() {
        return String::new();
    }
    let path = Path::new(exe);
    if path.is_absolute() {
        return display_path(path);
    }
    display_path(&Path::new(&entry.root).join(exe))
}

/// 记录启动程序时优先存相对路径：运行时目录整体搬家后条目仍能跟着走。
pub(crate) fn relative_to_root(root: &Path, exe: &Path) -> String {
    let root_s = display_path(root);
    let exe_s = display_path(exe);
    let prefix = format!("{}/", root_s.trim_end_matches('/'));
    if exe_s
        .to_ascii_lowercase()
        .starts_with(&prefix.to_ascii_lowercase())
    {
        exe_s[prefix.len()..].to_string()
    } else {
        exe_s
    }
}

fn slugify(name: &str) -> String {
    let mut out = String::new();
    for ch in name.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-');
    if trimmed.is_empty() {
        "runtime".to_string()
    } else {
        trimmed.to_string()
    }
}

pub(crate) fn unique_id(name: &str, existing: &[RuntimeEntry]) -> String {
    let base = slugify(name);
    let used: HashSet<&str> = existing.iter().map(|entry| entry.id.as_str()).collect();
    if !used.contains(base.as_str()) {
        return base;
    }
    let mut n = 2u32;
    loop {
        let candidate = format!("{base}-{n}");
        if !used.contains(candidate.as_str()) {
            return candidate;
        }
        n += 1;
    }
}

fn normalize_kind(kind: &str) -> String {
    match kind.trim().to_ascii_lowercase().as_str() {
        "official" => "official".to_string(),
        "custom" => "custom".to_string(),
        _ => "fork".to_string(),
    }
}

/// 目录名是否像官方工程：只认完整的 `llama` / `llama.cpp` 段，
/// 避免 `llama-turbo`、`llama-adaptive-kv-streaming` 这类 fork 目录被误判。
fn has_official_folder(path: &str) -> bool {
    Path::new(path).components().any(|component| {
        let name = component.as_os_str().to_string_lossy().to_ascii_lowercase();
        name == "llama" || name == "llama.cpp"
    })
}

/// 旧清单（A 阶段采纳的条目）一次性归类：只动未托管且仍是 custom 的条目；
/// 用户自己标成 official / fork 的不会被覆盖。
pub(crate) fn classify_existing(store: &mut RuntimeStore) {
    for entry in &mut store.runtimes {
        if entry.kind != "custom" || entry.managed {
            continue;
        }
        if has_official_folder(&resolve_exe(entry)) {
            entry.kind = "official".to_string();
            if entry.family.trim().is_empty() {
                entry.family = "llama.cpp".to_string();
            }
        }
    }
}

fn view_of(entry: &RuntimeEntry, configs: &[(String, String)]) -> RuntimeView {
    let exe_path = resolve_exe(entry);
    let root_ok = !entry.root.trim().is_empty() && Path::new(&entry.root).is_dir();
    let exe_ok = !exe_path.is_empty() && Path::new(&exe_path).is_file();
    let key = crate::path_key(&exe_path);
    let mut used_by: Vec<String> = if key.is_empty() {
        Vec::new()
    } else {
        configs
            .iter()
            .filter(|(_, path)| crate::path_key(path) == key)
            .map(|(name, _)| name.clone())
            .collect()
    };
    used_by.sort();
    RuntimeView {
        entry: entry.clone(),
        exe_path,
        missing: !(root_ok && exe_ok),
        used_by,
    }
}

fn is_generic_dir_name(name: &str) -> bool {
    matches!(
        name.trim().to_ascii_lowercase().as_str(),
        "bin"
            | "release"
            | "debug"
            | "relwithdebinfo"
            | "minsizerel"
            | "x64"
            | "x86"
            | "win64"
            | "win32"
    )
}

/// 采纳条目名：优先用有意义的构建目录名（跳过 `bin` / `Release` / `Debug` / `x64` 等泛化段），
/// `build` 段仅在还有上一级非泛化目录名时跳过；都取不到时退回可执行文件名。
pub(crate) fn adopted_name(root: &Path, exe: &Path) -> String {
    let segments: Vec<String> = root
        .ancestors()
        .filter_map(|ancestor| ancestor.file_name())
        .map(|name| name.to_string_lossy().trim().to_string())
        .filter(|name| !name.is_empty() && name != ".")
        .collect();

    for (idx, seg) in segments.iter().enumerate() {
        if is_generic_dir_name(seg) {
            continue;
        }
        if seg.eq_ignore_ascii_case("build")
            && segments[idx + 1..]
                .iter()
                .any(|parent| !is_generic_dir_name(parent) && !parent.eq_ignore_ascii_case("build"))
        {
            continue;
        }
        return seg.clone();
    }

    exe.file_stem()
        .map(|name| name.to_string_lossy().trim().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "llama.cpp".to_string())
}

/// 采纳现有安装：把命名配置与「最近使用」里指向真实文件的启动程序并入登记表。
/// 不做版本探测（首次进入要快），build 留空，由用户按需点「检测版本」。
fn adopt_existing(app_data: &Path, store: &mut RuntimeStore) {
    let mut seen: HashSet<String> = store
        .runtimes
        .iter()
        .map(|entry| crate::path_key(&resolve_exe(entry)))
        .collect();
    let mut candidates: Vec<String> = crate::named_config_server_paths()
        .into_iter()
        .map(|(_, path)| path)
        .collect();
    candidates.extend(crate::load_settings(app_data).recent_servers);
    for raw in candidates {
        let exe = PathBuf::from(raw.trim());
        if !exe.is_file() {
            continue;
        }
        let key = crate::path_key(&display_path(&exe));
        if key.is_empty() || !seen.insert(key) {
            continue;
        }
        let Some(root) = exe.parent() else {
            continue;
        };
        let name = adopted_name(root, &exe);
        let id = unique_id(&name, &store.runtimes);
        let backend = infer_backend(Some(&exe), root);
        store.runtimes.push(RuntimeEntry {
            id,
            name,
            family: String::new(),
            // 手工路径不知道是官方还是 fork：先记中性的 custom，随后 classify_existing 按目录名归类。
            kind: "custom".to_string(),
            root: display_path(root),
            exe: relative_to_root(root, &exe),
            managed: false,
            build: String::new(),
            version_line: String::new(),
            commit: String::new(),
            backend,
            update_channel: default_update_channel(),
            source: None,
            added_at: chrono::Utc::now().timestamp(),
        });
    }
}

#[tauri::command]
pub async fn list_runtimes() -> Result<Vec<RuntimeView>, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let app_data = crate::resolve_app_data()?;
        let path = store_path(&app_data);
        let _guard = RUNTIME_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let missing_file = !path.exists();
        let mut store = load_store_checked(&path)?;
        let mut dirty = false;
        if missing_file {
            adopt_existing(&app_data, &mut store);
            dirty = true;
        }
        if !store.classified {
            classify_existing(&mut store);
            store.classified = true;
            dirty = true;
        }
        if dirty {
            // 首次迁移写盘失败不阻断读取，但损坏的已存在文件已被 load_store_checked 拦截。
            let _ = save_store(&path, &store);
        }
        drop(_guard);
        let configs = crate::named_config_server_paths();
        Ok(store
            .runtimes
            .iter()
            .map(|entry| view_of(entry, &configs))
            .collect())
    })
    .await
    .map_err(|err| format!("读取运行时列表失败：{err}"))?
}

/// 扫描用户选中的目录：识别启动程序、推断后端并顺手探一次版本。
#[tauri::command]
pub async fn detect_runtime_dir(path: String) -> Result<RuntimeDetect, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let root = PathBuf::from(path.trim());
        if !root.is_dir() {
            return Err("目录不存在。".into());
        }
        let candidates = scan_candidates(&root);
        let auto = candidates.first().cloned();
        let backend = infer_backend(auto.as_deref(), &root);
        let probe = auto.as_deref().map(probe_version);
        Ok(RuntimeDetect {
            root: display_path(&root),
            candidates: candidates.iter().map(|path| display_path(path)).collect(),
            auto: auto.map(|path| display_path(&path)),
            backend,
            probe,
        })
    })
    .await
    .map_err(|err| format!("扫描目录失败：{err}"))?
}

/// 用户手动指定启动程序后单独探测（目录里没有约定名字时的兜底路径）。
#[tauri::command]
pub async fn probe_runtime_exe(path: String) -> Result<ProbeResult, String> {
    let exe = PathBuf::from(path.trim());
    if !exe.is_file() {
        return Err("启动程序不存在。".into());
    }
    tauri::async_runtime::spawn_blocking(move || probe_version(&exe))
        .await
        .map_err(|err| format!("探测任务失败：{err}"))
}

/// 登记请求：字段与前端 camelCase 对齐，避免九个位置参数。
#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeSourceInput {
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub tag: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ProbeSnapshot {
    pub ok: bool,
    #[serde(default)]
    pub build: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub version_line: String,
}

/// 解析并规范化 GitHub 仓库输入（支持 `owner/repo` 或 `https://github.com/owner/repo` 等）。
pub(crate) fn normalize_github_repo(raw: &str) -> Result<String, String> {
    let mut trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入 GitHub 仓库（如 owner/repo）。".to_string());
    }
    if let Some(idx) = trimmed.find("://") {
        let scheme = &trimmed[..idx];
        if !scheme.eq_ignore_ascii_case("https") && !scheme.eq_ignore_ascii_case("http") {
            return Err("仅支持 GitHub HTTPS 仓库地址或 owner/repo。".to_string());
        }
        trimmed = &trimmed[idx + 3..];
        let rest_lower = trimmed.to_ascii_lowercase();
        if let Some(after_host) = rest_lower.strip_prefix("github.com/") {
            let offset = trimmed.len() - after_host.len();
            trimmed = &trimmed[offset..];
        } else if let Some(after_host) = rest_lower.strip_prefix("www.github.com/") {
            let offset = trimmed.len() - after_host.len();
            trimmed = &trimmed[offset..];
        } else {
            return Err("仅支持 github.com 仓库地址。".to_string());
        }
    } else {
        let lower = trimmed.to_ascii_lowercase();
        if let Some(after_host) = lower.strip_prefix("github.com/") {
            let offset = trimmed.len() - after_host.len();
            trimmed = &trimmed[offset..];
        } else if let Some(after_host) = lower.strip_prefix("www.github.com/") {
            let offset = trimmed.len() - after_host.len();
            trimmed = &trimmed[offset..];
        }
    }
    let clean = trimmed
        .split(['?', '#'])
        .next()
        .unwrap_or("")
        .trim_matches('/');
    let parts: Vec<&str> = clean.split('/').filter(|s| !s.is_empty()).collect();
    if parts.len() < 2 {
        return Err("GitHub 仓库格式应为 owner/repo。".to_string());
    }
    if parts.len() > 2 && !matches!(parts[2], "releases" | "tags" | "tree" | "actions") {
        return Err("GitHub 仓库格式应为 owner/repo。".to_string());
    }
    let owner = parts[0];
    let repo_raw = parts[1].strip_suffix(".git").unwrap_or(parts[1]);
    let valid_slug = |s: &str| {
        !s.is_empty()
            && s != "."
            && s != ".."
            && s.chars()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '-' | '_' | '.'))
    };
    if !valid_slug(owner) || !valid_slug(repo_raw) {
        return Err("GitHub 仓库名称包含非法字符。".to_string());
    }
    Ok(format!("{owner}/{repo_raw}"))
}

pub(crate) fn resolve_source_input(
    input: Option<&RuntimeSourceInput>,
    prev: Option<&RuntimeSource>,
) -> Result<Option<RuntimeSource>, String> {
    let Some(src) = input else {
        return Ok(None);
    };
    if src.repo.trim().is_empty() {
        return Ok(None);
    }
    let repo = normalize_github_repo(&src.repo)?;
    let tag = src.tag.trim().to_string();
    let preserved_url = prev
        .filter(|old| {
            old.kind == "github" && old.repo.eq_ignore_ascii_case(&repo) && old.tag.trim() == tag
        })
        .map(|old| old.url.clone())
        .unwrap_or_default();
    Ok(Some(RuntimeSource {
        kind: "github".to_string(),
        repo,
        tag,
        url: preserved_url,
    }))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AddRuntimeInput {
    pub name: String,
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub kind: String,
    pub root: String,
    pub exe: String,
    #[serde(default)]
    pub build: String,
    #[serde(default)]
    pub version_line: String,
    #[serde(default)]
    pub commit: String,
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub update_channel: String,
    #[serde(default)]
    pub source: Option<RuntimeSourceInput>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateRuntimeInput {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub family: String,
    #[serde(default)]
    pub kind: String,
    pub root: String,
    pub exe: String,
    #[serde(default)]
    pub backend: String,
    #[serde(default)]
    pub update_channel: String,
    #[serde(default)]
    pub source: Option<RuntimeSourceInput>,
    #[serde(default)]
    pub probe: Option<ProbeSnapshot>,
}

fn resolve_input_exe(root_path: &Path, exe_input: &str) -> PathBuf {
    let candidate = Path::new(exe_input);
    if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root_path.join(candidate)
    }
}

#[tauri::command]
pub async fn add_runtime(input: AddRuntimeInput) -> Result<RuntimeView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let AddRuntimeInput {
            name,
            family,
            kind,
            root,
            exe,
            build,
            version_line,
            commit,
            backend,
            update_channel,
            source,
        } = input;
        let name = name.trim().to_string();
        if name.is_empty() {
            return Err("请填写名称。".into());
        }
        let root_path = PathBuf::from(root.trim());
        if !root_path.is_dir() {
            return Err("所选目录不存在。".into());
        }
        let exe_input = exe.trim();
        if exe_input.is_empty() {
            return Err("请指定启动程序。".into());
        }
        let exe_path = resolve_input_exe(&root_path, exe_input);
        if !exe_path.is_file() {
            return Err(format!("找不到启动程序：{}", display_path(&exe_path)));
        }
        let resolved_source = resolve_source_input(source.as_ref(), None)?;

        let app_data = crate::resolve_app_data()?;
        let path = store_path(&app_data);
        let _guard = RUNTIME_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut store = load_store_checked(&path)?;
        let exe_key = crate::path_key(&display_path(&exe_path));
        if let Some(existing) = store
            .runtimes
            .iter()
            .find(|entry| crate::path_key(&resolve_exe(entry)) == exe_key)
        {
            return Err(format!("该启动程序已登记为「{}」。", existing.name));
        }

        let id = unique_id(&name, &store.runtimes);
        let entry = RuntimeEntry {
            id: id.clone(),
            name,
            family: family.trim().to_string(),
            kind: normalize_kind(&kind),
            root: display_path(&root_path),
            exe: relative_to_root(&root_path, &exe_path),
            managed: false,
            build: build.trim().to_string(),
            version_line: version_line.trim().to_string(),
            commit: commit.trim().to_string(),
            backend: backend.trim().to_string(),
            update_channel: normalize_update_channel(&update_channel),
            source: resolved_source,
            added_at: chrono::Utc::now().timestamp(),
        };
        store.runtimes.push(entry);
        save_store(&path, &store)?;
        drop(_guard);
        let configs = crate::named_config_server_paths();
        let added = store
            .runtimes
            .iter()
            .find(|candidate| candidate.id == id)
            .map(|candidate| view_of(candidate, &configs))
            .ok_or_else(|| "登记后读取失败。".to_string())?;
        Ok(added)
    })
    .await
    .map_err(|err| format!("登记运行时失败：{err}"))?
}

/// 原地更新后要写回登记的新版信息。
pub(crate) struct InPlaceVersionInfo {
    pub build: String,
    pub commit: String,
    pub version_line: String,
    pub backend: String,
    pub update_channel: String,
    pub source: RuntimeSource,
    pub name: String,
}

/// 原地更新后刷新登记：只改版本信息、来源与名称，id / root / exe / 被哪些配置使用全部不变，
/// 因此配置里的启动程序路径无需迁移。手动登记的版本（managed: false）保留用户自定义名称。
/// 返回更新后的条目副本。
pub(crate) fn refresh_runtime_after_inplace_update(
    store: &mut RuntimeStore,
    id: &str,
    info: &InPlaceVersionInfo,
) -> Result<RuntimeEntry, String> {
    let entry = store
        .runtimes
        .iter_mut()
        .find(|entry| entry.id == id)
        .ok_or_else(|| "未找到该版本。".to_string())?;
    entry.build = info.build.trim().to_string();
    entry.commit = info.commit.trim().to_string();
    entry.version_line = info.version_line.trim().to_string();
    entry.backend = info.backend.trim().to_string();
    entry.update_channel = normalize_update_channel(&info.update_channel);
    entry.source = Some(info.source.clone());
    if entry.managed {
        entry.name = info.name.trim().to_string();
    }
    Ok(entry.clone())
}

pub(crate) fn update_runtime_in_store(
    store: &mut RuntimeStore,
    input: &UpdateRuntimeInput,
    root_path: &Path,
    exe_path: &Path,
    relocated_probe: Option<ProbeResult>,
) -> Result<RuntimeEntry, String> {
    let name = input.name.trim().to_string();
    if name.is_empty() {
        return Err("请填写名称。".into());
    }
    let exe_key = crate::path_key(&display_path(exe_path));
    if let Some(existing) = store
        .runtimes
        .iter()
        .find(|entry| entry.id != input.id && crate::path_key(&resolve_exe(entry)) == exe_key)
    {
        return Err(format!("该启动程序已登记为「{}」。", existing.name));
    }
    let entry = store
        .runtimes
        .iter_mut()
        .find(|entry| entry.id == input.id)
        .ok_or_else(|| "未找到该版本。".to_string())?;
    let next_source = resolve_source_input(input.source.as_ref(), entry.source.as_ref())?;
    entry.name = name;
    entry.family = input.family.trim().to_string();
    entry.kind = normalize_kind(&input.kind);
    entry.root = display_path(root_path);
    entry.exe = relative_to_root(root_path, exe_path);
    entry.backend = input.backend.trim().to_string();
    entry.update_channel = normalize_update_channel(&input.update_channel);
    entry.source = next_source;
    let applied_probe = relocated_probe.or_else(|| {
        input.probe.as_ref().map(|p| ProbeResult {
            ok: p.ok,
            build: p.build.trim().to_string(),
            commit: p.commit.trim().to_string(),
            version_line: p.version_line.trim().to_string(),
            error: String::new(),
        })
    });
    if let Some(probe) = applied_probe {
        if probe.ok {
            entry.build = probe.build;
            entry.commit = probe.commit;
            entry.version_line = probe.version_line;
        } else {
            entry.build.clear();
            entry.commit.clear();
            entry.version_line.clear();
        }
    }
    store.classified = true;
    Ok(entry.clone())
}

#[tauri::command]
pub async fn update_runtime(input: UpdateRuntimeInput) -> Result<RuntimeView, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let name = input.name.trim();
        if name.is_empty() {
            return Err("请填写名称。".into());
        }
        let root_path = PathBuf::from(input.root.trim());
        if input.root.trim().is_empty() || !root_path.is_dir() {
            return Err("所选目录不存在。".into());
        }
        let exe_input = input.exe.trim();
        if exe_input.is_empty() {
            return Err("请指定启动程序。".into());
        }
        let exe_path = resolve_input_exe(&root_path, exe_input);
        if !exe_path.is_file() {
            return Err(format!("找不到启动程序：{}", display_path(&exe_path)));
        }

        let app_data = crate::resolve_app_data()?;
        let path = store_path(&app_data);
        let new_exe_key = crate::path_key(&display_path(&exe_path));

        // 先快速读取一次判断启动程序是否变更；若变更则在锁外探测，避免持锁阻塞其他操作。
        let exe_changed = {
            let _guard = RUNTIME_STORE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let store = load_store_checked(&path)?;
            let existing = store
                .runtimes
                .iter()
                .find(|entry| entry.id == input.id)
                .ok_or_else(|| "未找到该版本。".to_string())?;
            crate::path_key(&resolve_exe(existing)) != new_exe_key
        };

        let relocated_probe = if exe_changed {
            Some(probe_version(&exe_path))
        } else {
            None
        };

        let _guard = RUNTIME_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut store = load_store_checked(&path)?;
        let updated =
            update_runtime_in_store(&mut store, &input, &root_path, &exe_path, relocated_probe)?;
        save_store(&path, &store)?;
        drop(_guard);
        let configs = crate::named_config_server_paths();
        Ok(view_of(&updated, &configs))
    })
    .await
    .map_err(|err| format!("更新运行时信息失败：{err}"))?
}

/// 卡片上的分类下拉：用户显式改 kind，之后不再被旧清单归类覆盖。
#[tauri::command]
pub async fn set_runtime_kind(id: String, kind: String) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let app_data = crate::resolve_app_data()?;
        let path = store_path(&app_data);
        let _guard = RUNTIME_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut store = load_store_checked(&path)?;
        let entry = store
            .runtimes
            .iter_mut()
            .find(|entry| entry.id == id)
            .ok_or_else(|| "未找到该版本。".to_string())?;
        entry.kind = normalize_kind(&kind);
        if entry.kind == "official" && entry.family.trim().is_empty() {
            entry.family = "llama.cpp".to_string();
        }
        store.classified = true;
        save_store(&path, &store)
    })
    .await
    .map_err(|err| format!("更新分类失败：{err}"))?
}

fn dir_disk_usage(root: &Path) -> u64 {
    let Ok(meta) = std::fs::symlink_metadata(root) else {
        return 0;
    };
    if meta.is_file() {
        return meta.len();
    }
    if !meta.is_dir() {
        return 0;
    }
    let mut total = 0u64;
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let Ok(ft) = entry.file_type() else {
                continue;
            };
            if ft.is_symlink() {
                continue;
            }
            let path = entry.path();
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() {
                if let Ok(m) = entry.metadata() {
                    total = total.saturating_add(m.len());
                }
            }
        }
    }
    total
}

#[tauri::command]
pub async fn get_runtime_disk_usage(id: String) -> Result<u64, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let app_data = crate::resolve_app_data()?;
        let path = store_path(&app_data);
        let root = {
            let _guard = RUNTIME_STORE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let store = load_store_checked(&path)?;
            let entry = store
                .runtimes
                .iter()
                .find(|entry| entry.id == id)
                .ok_or_else(|| "未找到该版本。".to_string())?;
            PathBuf::from(entry.root.trim())
        };
        if root.as_os_str().is_empty() || !root.is_dir() {
            return Ok(0);
        }
        Ok(dir_disk_usage(&root))
    })
    .await
    .map_err(|err| format!("计算磁盘占用失败：{err}"))?
}

fn is_path_within_key(candidate_key: &str, dir_key: &str) -> bool {
    if candidate_key.is_empty() || dir_key.is_empty() {
        return false;
    }
    if candidate_key == dir_key {
        return true;
    }
    let prefix = if dir_key.ends_with('/') {
        dir_key.to_string()
    } else {
        format!("{dir_key}/")
    };
    candidate_key.starts_with(&prefix)
}

/// 校验托管目录删除安全性：拒绝空路径、相对路径、盘符/文件系统根目录、
/// 当前工作目录及应用数据/安装根本身（以及它们的祖先目录）。
pub(crate) fn validate_deletable_runtime_dir(root: &Path) -> Result<(), String> {
    let raw = root.to_string_lossy();
    if raw.trim().is_empty() || !root.is_absolute() {
        return Err("拒绝删除：目录路径必须是有效的绝对路径。".to_string());
    }
    if root.parent().is_none() {
        return Err("拒绝删除：不能删除文件系统或盘符根目录。".to_string());
    }
    let root_key = crate::path_key(&display_path(root));
    if root_key.is_empty() || root_key == "/" || (root_key.len() == 3 && root_key.ends_with(":/")) {
        return Err("拒绝删除：不能删除文件系统或盘符根目录。".to_string());
    }

    let mut protected: Vec<PathBuf> = Vec::new();
    if let Ok(cwd) = std::env::current_dir() {
        protected.push(cwd);
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            protected.push(dir.to_path_buf());
        }
    }
    if let Ok(app_data) = crate::resolve_app_data() {
        protected.push(app_data.clone());
        protected.push(app_data.join("OhMyLlama"));
    }
    if let Ok(rt_root) = install_root() {
        protected.push(rt_root);
    }
    for env_name in ["LOCALAPPDATA", "APPDATA", "USERPROFILE", "HOME"] {
        if let Ok(val) = std::env::var(env_name) {
            if !val.trim().is_empty() {
                protected.push(PathBuf::from(val));
            }
        }
    }

    for p in protected {
        let p_key = crate::path_key(&display_path(&p));
        if p_key.is_empty() {
            continue;
        }
        if is_path_within_key(&p_key, &root_key) {
            return Err("拒绝删除：目标目录属于受保护的系统或应用根目录。".to_string());
        }
    }
    Ok(())
}

pub(crate) fn remove_runtime_in_store(
    store: &mut RuntimeStore,
    id: &str,
    configs: &[(String, String)],
    running_managed_exe: Option<&str>,
    delete_files: bool,
) -> Result<Option<PathBuf>, String> {
    let index = store
        .runtimes
        .iter()
        .position(|entry| entry.id == id)
        .ok_or_else(|| "未找到该版本。".to_string())?;
    let entry = &store.runtimes[index];
    let view = view_of(entry, configs);
    if !view.used_by.is_empty() {
        return Err(format!(
            "以下配置仍在使用该版本：{}。请先在配置里切换后再移除。",
            view.used_by.join("、")
        ));
    }
    if let Some(running_exe) = running_managed_exe {
        let running_key = crate::path_key(running_exe);
        let exe_key = crate::path_key(&view.exe_path);
        let root_key = crate::path_key(&entry.root);
        if !running_key.is_empty()
            && (running_key == exe_key || is_path_within_key(&running_key, &root_key))
        {
            return Err("该版本当前正在运行中，请先停止服务后再移除。".to_string());
        }
    }

    let dir_to_delete = if entry.managed && delete_files {
        let root = PathBuf::from(entry.root.trim());
        validate_deletable_runtime_dir(&root)?;
        Some(root)
    } else {
        None
    };

    if let Some(ref dir) = dir_to_delete {
        if dir.exists() {
            std::fs::remove_dir_all(dir)
                .map_err(|err| format!("删除版本目录失败（已保留清单记录）：{err}"))?;
        }
    }
    store.runtimes.remove(index);
    Ok(dir_to_delete)
}

#[tauri::command]
pub async fn remove_runtime(
    app: tauri::AppHandle,
    id: String,
    delete_files: Option<bool>,
) -> Result<(), String> {
    let running_managed_exe = crate::running_managed_server_exe(&app).await;
    let delete_files = delete_files.unwrap_or(false);
    tauri::async_runtime::spawn_blocking(move || {
        let app_data = crate::resolve_app_data()?;
        let path = store_path(&app_data);
        let configs = crate::named_config_server_paths();
        let _guard = RUNTIME_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut store = load_store_checked(&path)?;
        remove_runtime_in_store(
            &mut store,
            &id,
            &configs,
            running_managed_exe.as_deref(),
            delete_files,
        )?;
        save_store(&path, &store)
    })
    .await
    .map_err(|err| format!("移除运行时失败：{err}"))?
}

#[tauri::command]
pub async fn probe_runtime(id: String) -> Result<ProbeResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let app_data = crate::resolve_app_data()?;
        let path = store_path(&app_data);
        let exe = {
            let _guard = RUNTIME_STORE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let store = load_store_checked(&path)?;
            let entry = store
                .runtimes
                .iter()
                .find(|entry| entry.id == id)
                .ok_or_else(|| "未找到该版本。".to_string())?;
            PathBuf::from(resolve_exe(entry))
        };

        let probe = probe_version(&exe);
        if probe.ok {
            let _guard = RUNTIME_STORE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut store = load_store_checked(&path)?;
            if let Some(target) = store.runtimes.iter_mut().find(|entry| entry.id == id) {
                // 正常退出但未解析出版本号时也覆盖写回，清掉旧二进制残留的 build/commit。
                target.build = probe.build.clone();
                target.commit = probe.commit.clone();
                target.version_line = probe.version_line.clone();
                save_store(&path, &store)?;
            }
        }
        Ok(probe)
    })
    .await
    .map_err(|err| format!("探测任务失败：{err}"))?
}
