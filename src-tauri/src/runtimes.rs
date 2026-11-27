//! 运行时（llama.cpp 构建）登记表：官方构建与各类 fork 统一建模为 Runtime。
//!
//! 身份 = 一个目录 + 一个启动程序，版本号只是展示字段：fork 的 `--version`
//! 可能不存在、格式也可能与官方不同，不能让版本号成为主键。
//!
//! 存储：
//! - `%APPDATA%/OhMyLlama/runtimes.json` 是唯一真源；
//! - 引用的目录（用户自编译 / 第三方发布包）里不写任何文件；
//! - `managed=true` 预留给本应用自行下载解压的目录（B 阶段），A 阶段只登记不落盘。
//!
//! 启动程序识别规则（产品约定）：
//! 1. 目录里有 llama-serve / llama-server / server（含 .exe、大小写不敏感）→ 自动识别；
//! 2. 没有 → 返回空候选，由前端提示用户手动指定；指定结果存进清单，后续不再依赖名字。

use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// 探测 `--version` 的硬超时：fork 可能不认这个参数，直接按普通启动流程跑起来。
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// 识别顺序即优先级：`llama-serve` 是较新的入口名，`server` 是 b3334 之前的老名字。
/// 统一小写比较，并允许省略 .exe。
const SERVER_NAMES: &[&str] = &["llama-serve", "llama-server", "server"];

const SCHEMA: u32 = 1;

fn default_kind() -> String {
    "fork".to_string()
}

fn default_schema() -> u32 {
    SCHEMA
}

/// 下载来源。A 阶段只写入空值 / 手工来源，B 阶段的自定义源直接复用这组字段。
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
    /// 本应用创建 / 解压的目录才允许删除文件；A 阶段恒为 false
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

pub(crate) fn load_store(path: &Path) -> RuntimeStore {
    if let Ok(text) = std::fs::read_to_string(path) {
        if let Ok(mut store) = serde_json::from_str::<RuntimeStore>(&text) {
            if store.schema == 0 {
                store.schema = SCHEMA;
            }
            return store;
        }
    }
    RuntimeStore::default()
}

pub(crate) fn save_store(path: &Path, store: &RuntimeStore) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|err| format!("创建运行时目录失败: {err}"))?;
    }
    let text = serde_json::to_string_pretty(store)
        .map_err(|err| format!("序列化运行时清单失败: {err}"))?;
    std::fs::write(path, text).map_err(|err| format!("写入运行时清单失败: {err}"))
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

pub(crate) fn scan_candidates(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut hits: Vec<(usize, PathBuf)> = entries
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_type()
                .map(|kind| kind.is_file())
                .unwrap_or(false)
        })
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().to_string();
            server_rank(&name).map(|rank| (rank, entry.path()))
        })
        .collect();
    hits.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
    hits.into_iter().map(|(_, path)| path).collect()
}

/// 解析 `--version` 输出里的版本行。官方是 `build: 90 (908a9e5) with ...`，
/// 更老 / 部分 fork 是 `version: 0 (unknown)`，两者都只取「冒号后的首个 token」。
pub(crate) fn parse_version_line(text: &str) -> Option<ParsedVersion> {
    let line = text.lines().map(str::trim).find(|line| {
        let lower = line.to_ascii_lowercase();
        lower.contains("build:") || lower.contains("version:")
    })?;
    let lower = line.to_ascii_lowercase();
    let idx = [lower.find("build:"), lower.find("version:")]
        .into_iter()
        .flatten()
        .min()?;
    let key_len = if lower[idx..].starts_with("build:") {
        6
    } else {
        8
    };
    let rest = line[idx + key_len..].trim();
    let build = rest
        .split_whitespace()
        .next()
        .unwrap_or("")
        .trim_end_matches(',')
        .to_string();
    if build.is_empty() {
        return None;
    }
    let commit = rest
        .find('(')
        .and_then(|start| {
            rest[start + 1..]
                .find(')')
                .map(|end| rest[start + 1..start + 1 + end].to_string())
        })
        .unwrap_or_default();
    Some(ParsedVersion {
        build,
        commit,
        line: line.to_string(),
    })
}

/// 同步探测：最多等 5 秒，超时立即杀进程，避免 fork 把 `--version` 当普通启动参数。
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
    let deadline = Instant::now() + PROBE_TIMEOUT;
    let mut timed_out = false;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                if Instant::now() >= deadline {
                    timed_out = true;
                    let _ = child.kill();
                    let _ = child.wait();
                    break;
                }
                std::thread::sleep(Duration::from_millis(40));
            }
            Err(_) => break,
        }
    }
    let mut text = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = std::io::Read::read_to_string(&mut out, &mut text);
    }
    if let Some(mut err) = child.stderr.take() {
        let mut extra = String::new();
        let _ = std::io::Read::read_to_string(&mut err, &mut extra);
        if !extra.trim().is_empty() {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(&extra);
        }
    }
    if timed_out {
        return ProbeResult {
            error: format!("探测超时（{} 秒），已结束进程", PROBE_TIMEOUT.as_secs()),
            version_line: text.lines().next().unwrap_or("").trim().to_string(),
            ..Default::default()
        };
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
            version_line: text.lines().next().unwrap_or("").trim().to_string(),
            ..Default::default()
        },
    }
}

fn resolve_exe(entry: &RuntimeEntry) -> String {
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

/// 采纳条目名：优先用目录名（下载包通常叫 llama-b12399-bin-win-vulkan-x64），
/// 根目录取不到名字时退回可执行文件名。
pub(crate) fn adopted_name(root: &Path, exe: &Path) -> String {
    root.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| !name.trim().is_empty())
        .or_else(|| {
            exe.file_stem()
                .map(|name| name.to_string_lossy().to_string())
                .filter(|name| !name.trim().is_empty())
        })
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
            backend: String::new(),
            source: None,
            added_at: chrono::Utc::now().timestamp(),
        });
    }
}

#[tauri::command]
pub async fn list_runtimes() -> Result<Vec<RuntimeView>, String> {
    let app_data = crate::resolve_app_data()?;
    let path = store_path(&app_data);
    // 首次进入版本页：把用户已经在用的启动程序采纳进来，老用户不必把填过的路径再登记一遍。
    // 只在清单文件不存在时执行一次——用户之后主动移除的条目不会被反复加回来。
    let mut store = load_store(&path);
    let mut dirty = false;
    if !path.exists() {
        adopt_existing(&app_data, &mut store);
        dirty = true;
    }
    if !store.classified {
        classify_existing(&mut store);
        store.classified = true;
        dirty = true;
    }
    if dirty {
        // 落盘失败不影响列表展示，只是下次会再尝试。
        let _ = save_store(&path, &store);
    }
    let configs = crate::named_config_server_paths();
    Ok(store
        .runtimes
        .iter()
        .map(|entry| view_of(entry, &configs))
        .collect())
}

/// 扫描用户选中的目录：识别启动程序并顺手探一次版本。
#[tauri::command]
pub async fn detect_runtime_dir(path: String) -> Result<RuntimeDetect, String> {
    let root = PathBuf::from(path.trim());
    if !root.is_dir() {
        return Err("目录不存在。".into());
    }
    let candidates = scan_candidates(&root);
    let auto = candidates.first().cloned();
    let probe = match auto.clone() {
        Some(exe) => Some(
            tauri::async_runtime::spawn_blocking(move || probe_version(&exe))
                .await
                .map_err(|err| format!("探测任务失败：{err}"))?,
        ),
        None => None,
    };
    Ok(RuntimeDetect {
        root: display_path(&root),
        candidates: candidates.iter().map(|path| display_path(path)).collect(),
        auto: auto.map(|path| display_path(&path)),
        probe,
    })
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
}

#[tauri::command]
pub async fn add_runtime(input: AddRuntimeInput) -> Result<RuntimeView, String> {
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
    let exe_path = {
        let candidate = Path::new(exe_input);
        if candidate.is_absolute() {
            candidate.to_path_buf()
        } else {
            root_path.join(candidate)
        }
    };
    if !exe_path.is_file() {
        return Err(format!("找不到启动程序：{}", display_path(&exe_path)));
    }

    let app_data = crate::resolve_app_data()?;
    let path = store_path(&app_data);
    let mut store = load_store(&path);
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
        source: None,
        added_at: chrono::Utc::now().timestamp(),
    };
    store.runtimes.push(entry);
    save_store(&path, &store)?;
    let configs = crate::named_config_server_paths();
    let added = store
        .runtimes
        .iter()
        .find(|candidate| candidate.id == id)
        .map(|candidate| view_of(candidate, &configs))
        .ok_or_else(|| "登记后读取失败。".to_string())?;
    Ok(added)
}

/// 卡片上的分类下拉：用户显式改 kind，之后不再被旧清单归类覆盖。
#[tauri::command]
pub async fn set_runtime_kind(id: String, kind: String) -> Result<(), String> {
    let app_data = crate::resolve_app_data()?;
    let path = store_path(&app_data);
    let mut store = load_store(&path);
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
}

#[tauri::command]
pub async fn remove_runtime(id: String) -> Result<(), String> {
    let app_data = crate::resolve_app_data()?;
    let path = store_path(&app_data);
    let mut store = load_store(&path);
    let index = store
        .runtimes
        .iter()
        .position(|entry| entry.id == id)
        .ok_or_else(|| "未找到该版本。".to_string())?;
    let configs = crate::named_config_server_paths();
    let view = view_of(&store.runtimes[index], &configs);
    if !view.used_by.is_empty() {
        return Err(format!(
            "以下配置仍在使用该版本：{}。请先在配置里切换后再移除。",
            view.used_by.join("、")
        ));
    }
    store.runtimes.remove(index);
    save_store(&path, &store)
}

#[tauri::command]
pub async fn probe_runtime(id: String) -> Result<ProbeResult, String> {
    let app_data = crate::resolve_app_data()?;
    let path = store_path(&app_data);
    let mut store = load_store(&path);
    let entry = store
        .runtimes
        .iter()
        .find(|entry| entry.id == id)
        .cloned()
        .ok_or_else(|| "未找到该版本。".to_string())?;
    let exe = PathBuf::from(resolve_exe(&entry));
    let probe = tauri::async_runtime::spawn_blocking(move || probe_version(&exe))
        .await
        .map_err(|err| format!("探测任务失败：{err}"))?;
    if probe.ok {
        if let Some(target) = store.runtimes.iter_mut().find(|entry| entry.id == id) {
            if !probe.build.is_empty() {
                target.build = probe.build.clone();
            }
            if !probe.commit.is_empty() {
                target.commit = probe.commit.clone();
            }
            if !probe.version_line.is_empty() {
                target.version_line = probe.version_line.clone();
            }
        }
        save_store(&path, &store)?;
    }
    Ok(probe)
}
