//! 运行时来源目录与 GitHub Release 下载安装（B 阶段）。
//!
//! 设计约束：
//! - 来源清单内置在二进制里，不引入远程清单（离线可用、无额外信任面）；
//! - 只允许下载该 release 的 `assets` 里列出的资产，且 URL 必须落在该仓库的
//!   `/releases/download/` 下：前端传资产名，不传 URL；
//! - 解压到用户选定父目录下的独立子目录，登记为 `managed` 条目；
//! - 解压失败 / 中断时清理临时目录，不留半成品。

use crate::runtimes::{
    display_path, install_root, load_store_checked, probe_version, relative_to_root, save_store,
    scan_candidates, store_path, unique_id, RuntimeEntry, RuntimeSource, RuntimeView,
    RUNTIME_STORE_LOCK,
};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering as VersionOrdering;
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant};
use tauri::Emitter;

const GITHUB_API: &str = "https://api.github.com";
const USER_AGENT: &str = "oh-my-llama";
const PROGRESS_EVENT: &str = "runtime-install://progress";
const MAX_RELEASES: usize = 6;
const FETCH_PER_PAGE: usize = 15;
const UPDATE_FETCH_PER_PAGE: usize = 100;
const UPDATE_CHECK_MAX_PAGES: usize = 10;
const UPDATE_CHECK_DEADLINE: Duration = Duration::from_secs(90);
const API_REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
const GH_CLI_TIMEOUT: Duration = Duration::from_secs(10);
const CACHE_TTL: Duration = Duration::from_secs(600);

pub(crate) const GITHUB_AUTH_NONE: &str = "none";
pub(crate) const GITHUB_AUTH_GH_CLI: &str = "gh_cli";
pub(crate) const GITHUB_AUTH_TOKEN: &str = "token";

/// 解压安全边界（防 Zip Bomb）：单文件上限 4 GiB、总解压上限 8 GiB、最多 8192 个条目。
const MAX_ZIP_ENTRY_BYTES: u64 = 4 * 1024 * 1024 * 1024;
const MAX_ZIP_TOTAL_BYTES: u64 = 8 * 1024 * 1024 * 1024;
const MAX_ZIP_ENTRIES: usize = 8192;

type ReleaseCache = HashMap<String, (Instant, Vec<GhRelease>)>;

/// 同一会话内按来源缓存 release 列表：反复开关弹窗不重复请求 GitHub，
/// 也避开未登录 60 次/小时的限流。只活在内存里，不做磁盘缓存。
static RELEASE_CACHE: Mutex<Option<ReleaseCache>> = Mutex::new(None);

/// 授权读取本机 `gh auth token` 后只在当前进程内存中缓存，绝不写入 settings.json。
static GH_CLI_TOKEN_CACHE: Mutex<Option<String>> = Mutex::new(None);
/// 每次清除/切换认证时递增，防止并发中的 `gh auth token` 在清除后把旧 token 写回缓存。
static GH_CACHE_EPOCH: AtomicU64 = AtomicU64::new(0);
/// 防止快速反复切换版本页时并发触发多次自动读取。
static GH_AUTO_AUTH_IN_FLIGHT: AtomicBool = AtomicBool::new(false);

/// 同一仓库同时只允许一个更新检查，避免前端超时重试累积后台分页任务。
static UPDATE_CHECK_IN_FLIGHT: LazyLock<Mutex<HashMap<String, ()>>> =
    LazyLock::new(|| Mutex::new(HashMap::new()));

/// 当前安装的取消旗标。同一时间只允许一个安装，并发请求会被明确拒绝。
static INSTALL_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

/// 本机 GPU 推荐后端与摘要（进程期内硬件不变，探测一次即可）。
static HARDWARE_INFO: LazyLock<(Vec<String>, String)> = LazyLock::new(detect_gpu_hardware);

pub(crate) struct UpdateCheckGuard(String);

impl Drop for UpdateCheckGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = UPDATE_CHECK_IN_FLIGHT.lock() {
            guard.remove(&self.0);
        }
    }
}

pub(crate) fn acquire_update_check(repo: &str) -> Result<UpdateCheckGuard, String> {
    let key = cache_key(repo);
    let mut guard = UPDATE_CHECK_IN_FLIGHT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.contains_key(&key) {
        return Err("该仓库正在检查更新，请稍后重试。".to_string());
    }
    guard.insert(key.clone(), ());
    Ok(UpdateCheckGuard(key))
}

struct InstallSlotGuard;

impl Drop for InstallSlotGuard {
    fn drop(&mut self) {
        if let Ok(mut guard) = INSTALL_CANCEL.lock() {
            *guard = None;
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct SourceInfo {
    pub id: &'static str,
    pub name: &'static str,
    pub repo: &'static str,
    pub family: &'static str,
    pub kind: &'static str,
}

pub(crate) struct SourceDef {
    pub(crate) info: SourceInfo,
    /// `ik` 等发布含上百个按 CPU 指令集切分的包；为空表示全收（仅按平台过滤），
    /// 非空时走模式白名单过滤。
    pub(crate) filter_ik: bool,
}

const SOURCES: &[SourceDef] = &[
    SourceDef {
        info: SourceInfo {
            id: "official",
            name: "llama.cpp",
            repo: "ggml-org/llama.cpp",
            family: "llama.cpp",
            kind: "official",
        },
        filter_ik: false,
    },
    SourceDef {
        info: SourceInfo {
            id: "beellama",
            name: "BeeLlama",
            repo: "Anbeeld/beellama.cpp",
            family: "BeeLlama",
            kind: "fork",
        },
        filter_ik: false,
    },
    SourceDef {
        info: SourceInfo {
            id: "rocm",
            name: "llama.cpp ROCm",
            repo: "lemonade-sdk/llamacpp-rocm",
            family: "llama.cpp ROCm",
            kind: "fork",
        },
        filter_ik: false,
    },
    SourceDef {
        info: SourceInfo {
            id: "ik",
            name: "ik_llama.cpp",
            repo: "Thireus/ik_llama.cpp",
            family: "ik_llama.cpp",
            kind: "fork",
        },
        filter_ik: true,
    },
];

pub(crate) fn sources() -> &'static [SourceDef] {
    SOURCES
}

#[derive(Debug, Clone)]
pub(crate) struct ResolvedSource {
    pub(crate) id: String,
    pub(crate) name: String,
    pub(crate) repo: String,
    pub(crate) family: String,
    pub(crate) kind: String,
    pub(crate) filter_ik: bool,
    pub(crate) is_builtin: bool,
}

impl From<&SourceDef> for ResolvedSource {
    fn from(def: &SourceDef) -> Self {
        Self {
            id: def.info.id.to_string(),
            name: def.info.name.to_string(),
            repo: def.info.repo.to_string(),
            family: def.info.family.to_string(),
            kind: def.info.kind.to_string(),
            filter_ik: def.filter_ik,
            is_builtin: true,
        }
    }
}

pub(crate) fn resolve_source(
    source_id: Option<&str>,
    repo: Option<&str>,
) -> Result<ResolvedSource, String> {
    if let Some(id) = source_id
        .map(str::trim)
        .filter(|s| !s.is_empty() && *s != "custom")
    {
        let def = find_source(id).ok_or_else(|| "未知的版本来源。".to_string())?;
        return Ok(ResolvedSource::from(def));
    }
    if let Some(raw_repo) = repo.map(str::trim).filter(|s| !s.is_empty()) {
        let normalized = crate::runtimes::normalize_github_repo(raw_repo)?;
        if let Some(def) = sources()
            .iter()
            .find(|def| def.info.repo.eq_ignore_ascii_case(&normalized))
        {
            return Ok(ResolvedSource::from(def));
        }
        let repo_name = normalized
            .split('/')
            .nth(1)
            .unwrap_or(&normalized)
            .to_string();
        return Ok(ResolvedSource {
            id: format!("custom:{normalized}"),
            name: repo_name.clone(),
            repo: normalized,
            family: repo_name,
            kind: "fork".to_string(),
            filter_ik: false,
            is_builtin: false,
        });
    }
    Err("请选择内置来源或填写 GitHub 仓库。".to_string())
}

#[derive(Debug, Clone, Serialize)]
pub struct RuntimeUpdateCheck {
    pub runtime_id: String,
    pub repo: String,
    pub channel: String,
    pub current_tag: String,
    pub current_build: String,
    pub latest_tag: String,
    pub latest_name: String,
    pub published_at: String,
    pub prerelease: bool,
    pub release_url: String,
    /// "up_to_date" | "update_available" | "older_than_current" | "unknown_current" | "no_releases"
    pub status: String,
    pub matched_by_build: bool,
    pub has_compatible_assets: bool,
}

#[derive(Debug, Serialize)]
pub struct RuntimeSourcesView {
    pub sources: Vec<SourceInfo>,
    pub install_root: String,
    pub recommended_backends: Vec<String>,
    pub gpu_summary: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AssetView {
    pub name: String,
    pub label: String,
    pub size: u64,
    pub extra_size: u64,
    pub url: String,
    pub backend: String,
    pub recommended: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct ReleaseView {
    pub tag: String,
    pub name: String,
    pub published_at: String,
    pub prerelease: bool,
    pub assets: Vec<AssetView>,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallProgress {
    pub source_id: String,
    pub asset: String,
    /// download | extract | done
    pub phase: String,
    pub received: u64,
    pub total: u64,
    pub step: u32,
    pub steps: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct InstallRuntimeResult {
    pub runtime: RuntimeView,
    pub warning: String,
}

#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
pub struct GithubAuthStatus {
    pub mode: String,
    pub has_token: bool,
    pub token_preview: String,
    pub auto_authorize_gh: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct GithubRateLimit {
    pub limit: u64,
    pub remaining: u64,
    pub reset: u64,
}

#[derive(Debug, Clone, Serialize)]
pub struct GithubAuthCheckResult {
    pub status: GithubAuthStatus,
    pub rate_limit: Option<GithubRateLimit>,
    pub warning: String,
}

#[derive(Debug, Clone, Deserialize)]
struct GhRateLimitResponse {
    resources: GhRateLimitResources,
}

#[derive(Debug, Clone, Deserialize)]
struct GhRateLimitResources {
    core: GithubRateLimit,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GhAsset {
    pub(crate) name: String,
    pub(crate) size: u64,
    pub(crate) browser_download_url: String,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct GhRelease {
    pub(crate) tag_name: String,
    #[serde(default)]
    pub(crate) name: Option<String>,
    #[serde(default)]
    pub(crate) draft: bool,
    #[serde(default)]
    pub(crate) prerelease: bool,
    #[serde(default)]
    pub(crate) published_at: Option<String>,
    #[serde(default)]
    pub(crate) assets: Vec<GhAsset>,
}

/// 探测本机 GPU 硬件并产出推荐后端：
/// 1. 优先复用已有 NVML 实例检测 NVIDIA；
/// 2. 未命中时在 Windows 下读取显示适配器注册表（VEN_10DE / VEN_1002 / VEN_8086）；
/// 3. 无独显时推荐 CPU。
fn detect_gpu_hardware() -> (Vec<String>, String) {
    let nvml_names = crate::metrics::nvidia_gpu_names();
    if !nvml_names.is_empty() {
        let mut unique = Vec::new();
        for name in nvml_names {
            if !unique.contains(&name) {
                unique.push(name);
            }
        }
        return (vec!["CUDA".to_string()], unique.join(", "));
    }

    #[cfg(windows)]
    {
        let (vendors, names) = detect_windows_display_adapters();
        if vendors.nvidia {
            let summary = if names.is_empty() {
                "NVIDIA GPU".to_string()
            } else {
                names.join(", ")
            };
            return (vec!["CUDA".to_string()], summary);
        }
        if vendors.amd || vendors.intel {
            let summary = if names.is_empty() {
                if vendors.amd {
                    "AMD GPU".to_string()
                } else {
                    "Intel GPU".to_string()
                }
            } else {
                names.join(", ")
            };
            return (vec!["Vulkan".to_string()], summary);
        }
    }

    (vec!["CPU".to_string()], String::new())
}

#[cfg(windows)]
#[derive(Default)]
struct DetectedVendors {
    nvidia: bool,
    amd: bool,
    intel: bool,
}

#[cfg(windows)]
fn detect_windows_display_adapters() -> (DetectedVendors, Vec<String>) {
    use windows_sys::Win32::Foundation::{ERROR_NO_MORE_ITEMS, ERROR_SUCCESS};
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegOpenKeyExW, RegQueryValueExW, HKEY, HKEY_LOCAL_MACHINE,
        KEY_ENUMERATE_SUB_KEYS, KEY_QUERY_VALUE,
    };

    const DISPLAY_CLASS_KEY: &str =
        r"SYSTEM\CurrentControlSet\Control\Class\{4d36e968-e325-11ce-bfc1-08002be10318}";

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    fn read_reg_sz(key: HKEY, value_name: &str) -> Option<String> {
        let name = wide(value_name);
        let mut kind = 0u32;
        let mut bytes = 0u32;
        // SAFETY: key 有效；name 为 NUL 结尾 UTF-16；lpData 为空用于查询长度。
        let rc = unsafe {
            RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null(),
                &mut kind,
                std::ptr::null_mut(),
                &mut bytes,
            )
        };
        if rc != ERROR_SUCCESS || bytes == 0 {
            return None;
        }
        let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
        // SAFETY: buf 容量至少为 bytes 字节。
        let rc = unsafe {
            RegQueryValueExW(
                key,
                name.as_ptr(),
                std::ptr::null(),
                &mut kind,
                buf.as_mut_ptr() as *mut u8,
                &mut bytes,
            )
        };
        if rc != ERROR_SUCCESS {
            return None;
        }
        while buf.last() == Some(&0) {
            buf.pop();
        }
        String::from_utf16(&buf).ok()
    }

    let sub_key = wide(DISPLAY_CLASS_KEY);
    let mut class_key: HKEY = std::ptr::null_mut();
    // SAFETY: sub_key 为 NUL 结尾 UTF-16，class_key 仅在 ERROR_SUCCESS 时有效。
    let rc = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            sub_key.as_ptr(),
            0,
            KEY_ENUMERATE_SUB_KEYS,
            &mut class_key,
        )
    };
    if rc != ERROR_SUCCESS {
        return (DetectedVendors::default(), Vec::new());
    }

    let mut vendors = DetectedVendors::default();
    let mut names: Vec<String> = Vec::new();
    let mut index = 0u32;
    loop {
        let mut name_buf = [0u16; 256];
        let mut name_len = name_buf.len() as u32;
        // SAFETY: class_key 来自成功的 RegOpenKeyExW；name_buf 与 name_len 对应有效。
        let rc = unsafe {
            RegEnumKeyExW(
                class_key,
                index,
                name_buf.as_mut_ptr(),
                &mut name_len,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
            )
        };
        index += 1;
        if rc == ERROR_NO_MORE_ITEMS {
            break;
        }
        if rc != ERROR_SUCCESS {
            continue;
        }
        let sub_name = String::from_utf16_lossy(&name_buf[..name_len as usize]);
        // 只读 4 位数字适配器子键（0000、0001…），跳过 Properties 等非设备键。
        if sub_name.len() != 4 || !sub_name.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let sub_wide = wide(&sub_name);
        let mut dev_key: HKEY = std::ptr::null_mut();
        // SAFETY: class_key 与 sub_wide 均有效。
        let open_rc = unsafe {
            RegOpenKeyExW(
                class_key,
                sub_wide.as_ptr(),
                0,
                KEY_QUERY_VALUE,
                &mut dev_key,
            )
        };
        if open_rc != ERROR_SUCCESS {
            continue;
        }
        let match_id = read_reg_sz(dev_key, "MatchingDeviceId")
            .unwrap_or_default()
            .to_ascii_uppercase();
        let driver_desc = read_reg_sz(dev_key, "DriverDesc").unwrap_or_default();
        // SAFETY: dev_key 来自成功的 RegOpenKeyExW，此处关闭一次。
        unsafe { RegCloseKey(dev_key) };

        let matched_vendor = if match_id.contains("VEN_10DE") {
            vendors.nvidia = true;
            true
        } else if match_id.contains("VEN_1002") {
            vendors.amd = true;
            true
        } else if match_id.contains("VEN_8086") {
            vendors.intel = true;
            true
        } else {
            false
        };
        if matched_vendor {
            let trimmed = driver_desc.trim();
            if !trimmed.is_empty() && !names.iter().any(|existing| existing == trimmed) {
                names.push(trimmed.to_string());
            }
        }
    }
    // SAFETY: class_key 来自成功的 RegOpenKeyExW，此处关闭一次。
    unsafe { RegCloseKey(class_key) };
    (vendors, names)
}

fn find_source(id: &str) -> Option<&'static SourceDef> {
    sources().iter().find(|def| def.info.id == id)
}

#[tauri::command]
pub fn list_runtime_sources() -> Result<RuntimeSourcesView, String> {
    let root = install_root()?;
    let (recommended_backends, gpu_summary) = &*HARDWARE_INFO;
    Ok(RuntimeSourcesView {
        sources: sources().iter().map(|def| def.info).collect(),
        install_root: display_path(&root),
        recommended_backends: recommended_backends.clone(),
        gpu_summary: gpu_summary.clone(),
    })
}

#[tauri::command]
pub async fn list_source_releases(
    source_id: Option<String>,
    repo: Option<String>,
    tag: Option<String>,
) -> Result<Vec<ReleaseView>, String> {
    let resolved = resolve_source(source_id.as_deref(), repo.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
        let (recommended_backends, _) = &*HARDWARE_INFO;
        if let Some(tag) = tag.as_deref().map(str::trim).filter(|tag| !tag.is_empty()) {
            let release = fetch_release(&resolved.repo, tag)?;
            return Ok(vec![release_view(&resolved, release, recommended_backends)]);
        }
        if let Some(releases) = cache_read(&resolved.repo) {
            return Ok::<_, String>(release_views(&resolved, releases, recommended_backends));
        }
        match fetch_releases(&resolved.repo) {
            Ok(releases) => {
                cache_write(&resolved.repo, &releases);
                Ok(release_views(&resolved, releases, recommended_backends))
            }
            // 限流/断网时退回过期缓存：列表可能旧几分钟，但比直接拒绝可用。
            Err(err) => match cache_read_stale(&resolved.repo) {
                Some(releases) => Ok(release_views(&resolved, releases, recommended_backends)),
                None => Err(err),
            },
        }
    })
    .await
    .map_err(|err| format!("读取发布信息失败：{err}"))?
}

fn cache_key(repo: &str) -> String {
    repo.trim().to_ascii_lowercase()
}

fn cache_read(repo: &str) -> Option<Vec<GhRelease>> {
    let key = cache_key(repo);
    let guard = RELEASE_CACHE.lock().ok()?;
    let map = guard.as_ref()?;
    let (at, releases) = map.get(&key)?;
    if at.elapsed() > CACHE_TTL {
        return None;
    }
    Some(releases.clone())
}

fn cache_read_stale(repo: &str) -> Option<Vec<GhRelease>> {
    let key = cache_key(repo);
    let guard = RELEASE_CACHE.lock().ok()?;
    let map = guard.as_ref()?;
    map.get(&key).map(|(_, releases)| releases.clone())
}

fn cache_write(repo: &str, releases: &[GhRelease]) {
    let key = cache_key(repo);
    let Ok(mut guard) = RELEASE_CACHE.lock() else {
        return;
    };
    let map = guard.get_or_insert_with(HashMap::new);
    map.insert(key, (Instant::now(), releases.to_vec()));
}

fn normalize_tag_token(raw: &str) -> String {
    raw.trim()
        .trim_start_matches(['v', 'V', 'b', 'B'])
        .to_ascii_lowercase()
}

fn parse_build_version(raw: &str) -> Option<u64> {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    let digits = lower.strip_prefix('b').unwrap_or(&lower);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

#[derive(Debug, PartialEq, Eq)]
enum SemPrereleaseIdentifier<'a> {
    Numeric(u64),
    Text(&'a str),
}

#[derive(Debug, PartialEq, Eq)]
struct SemVersion<'a> {
    core: Vec<u64>,
    prerelease: Vec<SemPrereleaseIdentifier<'a>>,
}

fn parse_numeric_identifier(raw: &str) -> Option<u64> {
    if raw.is_empty()
        || !raw.bytes().all(|byte| byte.is_ascii_digit())
        || (raw.len() > 1 && raw.starts_with('0'))
    {
        return None;
    }
    raw.parse().ok()
}

fn parse_semver(raw: &str) -> Option<SemVersion<'_>> {
    let trimmed = raw.trim();
    let without_prefix = if trimmed.len() > 1 && matches!(trimmed.as_bytes()[0], b'v' | b'V') {
        &trimmed[1..]
    } else {
        trimmed
    };
    let without_build = without_prefix.split('+').next()?;
    let (core_raw, prerelease_raw) = match without_build.split_once('-') {
        Some((core, prerelease)) => (core, Some(prerelease)),
        None => (without_build, None),
    };
    let core = core_raw
        .split('.')
        .map(parse_numeric_identifier)
        .collect::<Option<Vec<_>>>()?;
    if core.is_empty() || core.len() > 3 {
        return None;
    }
    let prerelease = match prerelease_raw {
        Some(raw) => raw
            .split('.')
            .map(|identifier| {
                if identifier.is_empty() {
                    return None;
                }
                if identifier.bytes().all(|byte| byte.is_ascii_digit()) {
                    parse_numeric_identifier(identifier).map(SemPrereleaseIdentifier::Numeric)
                } else if identifier
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                {
                    Some(SemPrereleaseIdentifier::Text(identifier))
                } else {
                    None
                }
            })
            .collect::<Option<Vec<_>>>()?,
        None => Vec::new(),
    };
    Some(SemVersion { core, prerelease })
}

fn compare_semver(left: &SemVersion<'_>, right: &SemVersion<'_>) -> VersionOrdering {
    let core_length = left.core.len().max(right.core.len());
    for index in 0..core_length {
        let left_part = left.core.get(index).copied().unwrap_or(0);
        let right_part = right.core.get(index).copied().unwrap_or(0);
        let ordering = left_part.cmp(&right_part);
        if ordering != VersionOrdering::Equal {
            return ordering;
        }
    }
    match (left.prerelease.is_empty(), right.prerelease.is_empty()) {
        (true, false) => VersionOrdering::Greater,
        (false, true) => VersionOrdering::Less,
        (true, true) => VersionOrdering::Equal,
        (false, false) => {
            for (left_id, right_id) in left.prerelease.iter().zip(&right.prerelease) {
                let ordering = match (left_id, right_id) {
                    (
                        SemPrereleaseIdentifier::Numeric(left),
                        SemPrereleaseIdentifier::Numeric(right),
                    ) => left.cmp(right),
                    (SemPrereleaseIdentifier::Numeric(_), SemPrereleaseIdentifier::Text(_)) => {
                        VersionOrdering::Less
                    }
                    (SemPrereleaseIdentifier::Text(_), SemPrereleaseIdentifier::Numeric(_)) => {
                        VersionOrdering::Greater
                    }
                    (SemPrereleaseIdentifier::Text(left), SemPrereleaseIdentifier::Text(right)) => {
                        left.cmp(right)
                    }
                };
                if ordering != VersionOrdering::Equal {
                    return ordering;
                }
            }
            left.prerelease.len().cmp(&right.prerelease.len())
        }
    }
}

fn compare_version_strings(left: &str, right: &str) -> Option<VersionOrdering> {
    match (parse_build_version(left), parse_build_version(right)) {
        (Some(left), Some(right)) => Some(left.cmp(&right)),
        (Some(_), None) | (None, Some(_)) => None,
        (None, None) => {
            let left = parse_semver(left)?;
            let right = parse_semver(right)?;
            Some(compare_semver(&left, &right))
        }
    }
}

pub(crate) fn compare_release_status(
    current_tag: &str,
    current_build: &str,
    latest_tag: &str,
) -> (&'static str, bool) {
    let clean_tag = current_tag.trim();
    let clean_latest = latest_tag.trim();
    if !clean_tag.is_empty() {
        if clean_tag.eq_ignore_ascii_case(clean_latest) {
            return ("up_to_date", false);
        }
        return match compare_version_strings(clean_tag, clean_latest) {
            Some(VersionOrdering::Greater) => ("older_than_current", false),
            Some(VersionOrdering::Less) => ("update_available", false),
            Some(VersionOrdering::Equal) => ("up_to_date", false),
            None => ("unknown_current", false),
        };
    }
    let clean_build = current_build.trim();
    if !clean_build.is_empty() {
        let norm_build = normalize_tag_token(clean_build);
        let norm_latest = normalize_tag_token(clean_latest);
        if !norm_build.is_empty() && norm_build == norm_latest {
            return ("up_to_date", true);
        }
        return match compare_version_strings(clean_build, clean_latest) {
            Some(VersionOrdering::Greater) => ("older_than_current", false),
            Some(VersionOrdering::Less) => ("update_available", false),
            Some(VersionOrdering::Equal) => ("up_to_date", true),
            None => ("unknown_current", false),
        };
    }
    ("unknown_current", false)
}

pub(crate) fn normalize_update_channel(raw: &str) -> Result<&'static str, String> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "stable" => Ok("stable"),
        "prerelease" | "preview" => Ok("prerelease"),
        _ => Err("更新通道无效，请选择正式版或预览版。".to_string()),
    }
}

pub(crate) fn release_matches_channel(release: &GhRelease, channel: &str) -> bool {
    !release.draft
        && match channel {
            "prerelease" => release.prerelease,
            _ => !release.prerelease,
        }
}

pub(crate) fn update_channel_for_release(prerelease: bool) -> String {
    if prerelease {
        "prerelease".to_string()
    } else {
        crate::runtimes::default_update_channel()
    }
}

#[tauri::command]
pub async fn check_runtime_update(id: String) -> Result<RuntimeUpdateCheck, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let app_data = crate::resolve_app_data()?;
        let path = store_path(&app_data);
        let (repo, current_tag, current_build, update_channel) = {
            let _guard = RUNTIME_STORE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let store = load_store_checked(&path)?;
            let entry = store
                .runtimes
                .iter()
                .find(|rt| rt.id == id)
                .ok_or_else(|| "未找到该版本。".to_string())?;
            let source = entry
                .source
                .as_ref()
                .filter(|src| src.kind == "github" && !src.repo.trim().is_empty())
                .ok_or_else(|| "该版本尚未配置 GitHub 更新源，请先在编辑中设置。".to_string())?;
            let repo = crate::runtimes::normalize_github_repo(&source.repo)?;
            (
                repo,
                source.tag.trim().to_string(),
                entry.build.trim().to_string(),
                entry.update_channel.clone(),
            )
        };
        let channel = normalize_update_channel(&update_channel)?;

        let resolved = resolve_source(None, Some(&repo))?;
        let _update_check_guard = acquire_update_check(&resolved.repo)?;
        let latest = fetch_latest_release_for_channel(&resolved, channel)?;

        let Some(latest) = latest else {
            return Ok(RuntimeUpdateCheck {
                runtime_id: id,
                repo: resolved.repo,
                channel: channel.to_string(),
                current_tag,
                current_build,
                latest_tag: String::new(),
                latest_name: String::new(),
                published_at: String::new(),
                prerelease: false,
                release_url: String::new(),
                status: "no_releases".to_string(),
                matched_by_build: false,
                has_compatible_assets: false,
            });
        };

        let (status, matched_by_build) =
            compare_release_status(&current_tag, &current_build, &latest.tag_name);
        let has_compatible_assets = !filtered_release_assets(&resolved, &latest).is_empty();
        let release_url = format!(
            "https://github.com/{}/releases/tag/{}",
            resolved.repo,
            percent_encode_segment(&latest.tag_name)
        );

        Ok(RuntimeUpdateCheck {
            runtime_id: id,
            repo: resolved.repo,
            channel: channel.to_string(),
            current_tag,
            current_build,
            latest_tag: latest.tag_name,
            latest_name: latest.name.unwrap_or_default(),
            published_at: latest.published_at.unwrap_or_default(),
            prerelease: latest.prerelease,
            release_url,
            status: status.to_string(),
            matched_by_build,
            has_compatible_assets,
        })
    })
    .await
    .map_err(|err| format!("检查更新失败：{err}"))?
}

#[tauri::command]
pub fn cancel_runtime_install() {
    if let Ok(guard) = INSTALL_CANCEL.lock() {
        if let Some(flag) = guard.as_ref() {
            flag.store(true, Ordering::Relaxed);
        }
    }
}

#[tauri::command]
pub async fn install_runtime(
    app: tauri::AppHandle,
    source_id: Option<String>,
    repo: Option<String>,
    tag: String,
    asset_name: String,
    parent_dir: String,
) -> Result<InstallRuntimeResult, String> {
    let resolved = resolve_source(source_id.as_deref(), repo.as_deref())?;
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut guard = INSTALL_CANCEL
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.is_some() {
            return Err("已有版本正在下载安装中，请等待当前任务完成或取消后再试。".to_string());
        }
        *guard = Some(cancel.clone());
    }
    let _slot_guard = InstallSlotGuard;
    let joined = tauri::async_runtime::spawn_blocking(move || {
        install_blocking(app, &resolved, &tag, &asset_name, &parent_dir, &cancel)
    })
    .await;
    joined.map_err(|err| format!("安装失败：{err}"))?
}

/// reqwest 的 rustls-no-provider 要求进程级 CryptoProvider；updater 只在检查更新时
/// 安装，下载运行时可能早于它。幂等安装 ring provider，重复调用无副作用。
fn ensure_tls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// 与自动更新共用同一个代理设置：GitHub 在部分网络下必须走代理，
/// 让用户在设置里填一次即可，不额外加一套下载代理配置。
fn resolve_proxy() -> Result<Option<reqwest::Proxy>, String> {
    let Ok(app_data) = crate::resolve_app_data() else {
        return Ok(None);
    };
    let proxy = crate::load_settings(&app_data).update_proxy;
    let proxy = proxy.trim();
    if proxy.is_empty() {
        return Ok(None);
    }
    reqwest::Proxy::all(proxy)
        .map(Some)
        .map_err(|err| format!("代理地址无效：{err}"))
}

fn with_proxy(
    builder: reqwest::blocking::ClientBuilder,
) -> Result<reqwest::blocking::ClientBuilder, String> {
    match resolve_proxy()? {
        Some(proxy) => Ok(builder.proxy(proxy)),
        None => Ok(builder),
    }
}

fn with_async_proxy(builder: reqwest::ClientBuilder) -> Result<reqwest::ClientBuilder, String> {
    match resolve_proxy()? {
        Some(proxy) => Ok(builder.proxy(proxy)),
        None => Ok(builder),
    }
}

fn api_client() -> Result<reqwest::blocking::Client, String> {
    api_client_with_timeout(API_REQUEST_TIMEOUT)
}

fn api_client_with_timeout(timeout: Duration) -> Result<reqwest::blocking::Client, String> {
    ensure_tls_provider();
    with_proxy(reqwest::blocking::Client::builder())?
        .user_agent(USER_AGENT)
        .connect_timeout(timeout.min(Duration::from_secs(15)))
        .timeout(timeout)
        .build()
        .map_err(|err| format!("初始化网络客户端失败：{err}"))
}

fn download_client() -> Result<reqwest::Client, String> {
    ensure_tls_provider();
    // 大包总耗时可能几分钟，不设总 timeout；用 read_timeout 防止连接静默卡死。
    with_async_proxy(reqwest::Client::builder())?
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .read_timeout(Duration::from_secs(30))
        .build()
        .map_err(|err| format!("初始化下载客户端失败：{err}"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum GithubAuthMode {
    None,
    GhCli,
    Token,
}

impl GithubAuthMode {
    pub(crate) fn parse(raw: &str) -> Self {
        match raw.trim() {
            GITHUB_AUTH_GH_CLI => Self::GhCli,
            GITHUB_AUTH_TOKEN => Self::Token,
            _ => Self::None,
        }
    }

    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::None => GITHUB_AUTH_NONE,
            Self::GhCli => GITHUB_AUTH_GH_CLI,
            Self::Token => GITHUB_AUTH_TOKEN,
        }
    }
}

pub(crate) fn mask_token(token: &str) -> String {
    let trimmed = token.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let chars: Vec<char> = trimmed.chars().collect();
    if chars.len() <= 8 {
        return "••••".to_string();
    }
    let prefix: String = chars.iter().take(4).collect();
    let suffix: String = chars[chars.len() - 4..].iter().collect();
    format!("{prefix}••••{suffix}")
}

pub(crate) fn validate_manual_token(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("请输入有效的 GitHub Token。".to_string());
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err("GitHub Token 格式无效（不能包含空白或控制字符）。".to_string());
    }
    Ok(trimmed.to_string())
}

pub(crate) fn status_from_settings(settings: &crate::AppSettings) -> GithubAuthStatus {
    let mode = GithubAuthMode::parse(&settings.github_auth_mode);
    let clean_token = settings.github_token.trim();
    let has_manual_token = !clean_token.is_empty();
    let effective_mode = match mode {
        GithubAuthMode::Token if !has_manual_token => GithubAuthMode::None,
        other => other,
    };
    let expose_token = effective_mode == GithubAuthMode::Token;
    GithubAuthStatus {
        mode: effective_mode.as_str().to_string(),
        has_token: expose_token,
        token_preview: if expose_token {
            mask_token(clean_token)
        } else {
            String::new()
        },
        auto_authorize_gh: settings.github_auto_authorize_gh,
    }
}

fn clear_gh_token_cache() {
    GH_CACHE_EPOCH.fetch_add(1, Ordering::SeqCst);
    if let Ok(mut guard) = GH_CLI_TOKEN_CACHE.lock() {
        *guard = None;
    }
}

fn cache_gh_token(token: &str, expected_epoch: Option<u64>) {
    if let Ok(mut guard) = GH_CLI_TOKEN_CACHE.lock() {
        if let Some(epoch) = expected_epoch {
            if GH_CACHE_EPOCH.load(Ordering::SeqCst) != epoch {
                return;
            }
        }
        *guard = Some(token.to_string());
    }
}

fn cached_gh_token() -> Option<String> {
    let guard = GH_CLI_TOKEN_CACHE.lock().ok()?;
    guard.as_ref().filter(|token| !token.is_empty()).cloned()
}

/// 仅在用户显式授权或已开启永久授权时调用，绝不静默探测凭据。
fn read_gh_cli_token_raw_with_timeout(timeout: Duration) -> Result<String, String> {
    let mut cmd = Command::new("gh");
    cmd.args(["auth", "token", "--hostname", "github.com"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // CREATE_NO_WINDOW：桌面端调用 gh 不应闪黑框。
        cmd.creation_flags(0x0800_0000);
    }
    let mut child = cmd.spawn().map_err(|err| {
        if err.kind() == std::io::ErrorKind::NotFound {
            "未检测到 gh CLI，请先安装 GitHub CLI（gh），或改用手动输入 GitHub Token。".to_string()
        } else {
            format!("调用 gh CLI 失败：{err}")
        }
    })?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) => {
                let elapsed = started.elapsed();
                if elapsed >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("调用 gh CLI 超时，请检查本机 gh 是否可用。".to_string());
                }
                std::thread::sleep(Duration::from_millis(20).min(timeout.saturating_sub(elapsed)));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("调用 gh CLI 失败：{err}"));
            }
        }
    }
    let output = child
        .wait_with_output()
        .map_err(|err| format!("读取 gh CLI 输出失败：{err}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
        if stderr.is_empty() {
            return Err(
                "本机 gh 尚未登录 github.com，请先在终端运行 gh auth login，或改用手动输入 Token。"
                    .to_string(),
            );
        }
        return Err(format!(
            "读取本机 gh auth 失败，请先确认已登录 github.com（gh auth login）：{stderr}"
        ));
    }
    let raw = String::from_utf8_lossy(&output.stdout);
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(
            "本机 gh 未返回有效 Token，请先运行 gh auth login，或改用手动输入 Token。".to_string(),
        );
    }
    if trimmed
        .chars()
        .any(|ch| ch.is_control() || ch.is_whitespace())
    {
        return Err("本机 gh 返回的 Token 格式无效。".to_string());
    }
    Ok(trimmed.to_string())
}

fn read_gh_cli_token_raw() -> Result<String, String> {
    read_gh_cli_token_raw_with_timeout(GH_CLI_TIMEOUT)
}

fn get_cached_or_read_gh_token_with_deadline(
    force_refresh: bool,
    deadline: Option<Instant>,
) -> Result<String, String> {
    if !force_refresh {
        if let Ok(guard) = GH_CLI_TOKEN_CACHE.lock() {
            if let Some(cached) = guard.as_ref().filter(|t| !t.is_empty()) {
                return Ok(cached.clone());
            }
        }
    }
    let timeout = match deadline {
        Some(deadline) => remaining_request_timeout(deadline)?.min(GH_CLI_TIMEOUT),
        None => GH_CLI_TIMEOUT,
    };
    let epoch = GH_CACHE_EPOCH.load(Ordering::SeqCst);
    let token = read_gh_cli_token_raw_with_timeout(timeout)?;
    cache_gh_token(&token, Some(epoch));
    Ok(token)
}

pub(crate) fn resolve_auth_from_settings(
    settings: &crate::AppSettings,
) -> Result<(GithubAuthMode, Option<String>), String> {
    resolve_auth_from_settings_with_deadline(settings, None)
}

fn resolve_auth_from_settings_with_deadline(
    settings: &crate::AppSettings,
    deadline: Option<Instant>,
) -> Result<(GithubAuthMode, Option<String>), String> {
    match GithubAuthMode::parse(&settings.github_auth_mode) {
        GithubAuthMode::None => Ok((GithubAuthMode::None, None)),
        GithubAuthMode::GhCli => {
            let token = get_cached_or_read_gh_token_with_deadline(false, deadline)?;
            Ok((GithubAuthMode::GhCli, Some(token)))
        }
        GithubAuthMode::Token => {
            let clean = settings.github_token.trim();
            if clean.is_empty() {
                Ok((GithubAuthMode::None, None))
            } else {
                Ok((GithubAuthMode::Token, Some(clean.to_string())))
            }
        }
    }
}

fn resolve_current_github_auth_with_deadline(
    deadline: Option<Instant>,
) -> Result<(GithubAuthMode, Option<String>), String> {
    let Ok(app_data) = crate::resolve_app_data() else {
        return Ok((GithubAuthMode::None, None));
    };
    let settings = crate::load_settings(&app_data);
    resolve_auth_from_settings_with_deadline(&settings, deadline)
}

fn send_github_get(
    client: &reqwest::blocking::Client,
    url: &str,
    token: Option<&str>,
) -> Result<reqwest::blocking::Response, String> {
    send_github_get_with_timeout(client, url, token, API_REQUEST_TIMEOUT)
}

fn send_github_get_with_timeout(
    client: &reqwest::blocking::Client,
    url: &str,
    token: Option<&str>,
    timeout: Duration,
) -> Result<reqwest::blocking::Response, String> {
    let mut req = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .timeout(timeout);
    if let Some(tok) = token {
        req = req.bearer_auth(tok);
    }
    req.send().map_err(|err| format!("连接 GitHub 失败：{err}"))
}

fn unauthorized_error(mode: GithubAuthMode) -> String {
    match mode {
        GithubAuthMode::GhCli => {
            "GitHub 认证失败（401），本机 gh 登录凭证可能已失效，请重新运行 gh auth login 后重试。"
                .to_string()
        }
        GithubAuthMode::Token => {
            "GitHub Token 无效或已过期（401），请在设置中更新或清除 Token。".to_string()
        }
        GithubAuthMode::None => "GitHub 返回 HTTP 401。".to_string(),
    }
}

/// 用当前认证配置发起 GET 请求；若为 `gh_cli` 模式且返回 401，自动清缓存并重读一次
/// `gh auth token` 重试，避免 gh 刷新/切换账号后继续使用过期内存缓存。
fn github_get_authed(
    client: &reqwest::blocking::Client,
    url: &str,
    mode: GithubAuthMode,
    token: Option<&str>,
) -> Result<reqwest::blocking::Response, String> {
    github_get_authed_with_deadline(
        client,
        url,
        mode,
        token,
        Instant::now() + API_REQUEST_TIMEOUT,
    )
}

fn github_get_authed_with_deadline(
    client: &reqwest::blocking::Client,
    url: &str,
    mode: GithubAuthMode,
    token: Option<&str>,
    deadline: Instant,
) -> Result<reqwest::blocking::Response, String> {
    let timeout = remaining_request_timeout(deadline)?;
    let mut response = send_github_get_with_timeout(client, url, token, timeout)?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        if mode == GithubAuthMode::GhCli {
            clear_gh_token_cache();
            if let Ok(refreshed) = get_cached_or_read_gh_token_with_deadline(true, Some(deadline)) {
                if token != Some(refreshed.as_str()) {
                    let timeout = remaining_request_timeout(deadline)?;
                    response =
                        send_github_get_with_timeout(client, url, Some(&refreshed), timeout)?;
                }
            }
        }
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            if mode == GithubAuthMode::GhCli {
                clear_gh_token_cache();
            }
            return Err(unauthorized_error(mode));
        }
    }
    Ok(response)
}

fn rate_limit_remaining_zero(headers: &reqwest::header::HeaderMap) -> bool {
    headers
        .get("x-ratelimit-remaining")
        .and_then(|value| value.to_str().ok())
        .map(|value| value.trim() == "0")
        .unwrap_or(false)
}

pub(crate) fn format_rate_limit_error(
    mode: GithubAuthMode,
    status: reqwest::StatusCode,
    remaining_zero: bool,
) -> String {
    match mode {
        GithubAuthMode::None => {
            "GitHub API 请求受限（匿名访问每小时限 60 次），请稍后再试，或授权读取 gh auth / 配置 GitHub Token。"
                .to_string()
        }
        GithubAuthMode::GhCli | GithubAuthMode::Token => {
            if status == reqwest::StatusCode::TOO_MANY_REQUESTS || remaining_zero {
                "GitHub API 请求受限（当前认证账号已触发限流），请稍后再试。".to_string()
            } else {
                format!("GitHub API 拒绝访问（HTTP {status}，可能是 Token 权限不足或触发限流），请稍后再试。")
            }
        }
    }
}

enum RateLimitError {
    Unauthorized,
    Other(String),
}

fn parse_rate_limit_response(
    response: reqwest::blocking::Response,
    mode: GithubAuthMode,
) -> Result<GithubRateLimit, String> {
    let status = response.status();
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        let remaining_zero = rate_limit_remaining_zero(response.headers());
        return Err(format_rate_limit_error(mode, status, remaining_zero));
    }
    if !status.is_success() {
        return Err(format!("GitHub 返回 HTTP {status}。"));
    }
    let text = response
        .text()
        .map_err(|err| format!("读取 GitHub 响应失败：{err}"))?;
    let parsed: GhRateLimitResponse =
        serde_json::from_str(&text).map_err(|err| format!("解析 GitHub 配额信息失败：{err}"))?;
    Ok(parsed.resources.core)
}

fn fetch_rate_limit_with_token(
    token: Option<&str>,
    mode: GithubAuthMode,
) -> Result<GithubRateLimit, RateLimitError> {
    let client = api_client().map_err(RateLimitError::Other)?;
    let url = format!("{GITHUB_API}/rate_limit");
    let response = send_github_get(&client, &url, token).map_err(RateLimitError::Other)?;
    if response.status() == reqwest::StatusCode::UNAUTHORIZED {
        return Err(RateLimitError::Unauthorized);
    }
    parse_rate_limit_response(response, mode).map_err(RateLimitError::Other)
}

#[tauri::command]
pub fn get_github_auth_status() -> Result<GithubAuthStatus, String> {
    let app_data = crate::resolve_app_data()?;
    let settings = crate::load_settings(&app_data);
    Ok(status_from_settings(&settings))
}

fn authorize_gh_cli_blocking() -> Result<GithubAuthCheckResult, String> {
    let token = read_gh_cli_token_raw()?;
    let (rate_limit, warning) =
        match fetch_rate_limit_with_token(Some(&token), GithubAuthMode::GhCli) {
            Ok(rl) => (Some(rl), String::new()),
            Err(RateLimitError::Unauthorized) => {
                clear_gh_token_cache();
                return Err(
                    "本机 gh 返回的凭证已被 GitHub 拒绝（401），请重新运行 gh auth login。"
                        .to_string(),
                );
            }
            Err(RateLimitError::Other(msg)) => (
                None,
                format!("已授权读取本机 gh auth，但暂时无法校验配额：{msg}"),
            ),
        };
    clear_gh_token_cache();
    cache_gh_token(&token, None);
    let app_data = crate::resolve_app_data()?;
    let mut settings = crate::load_settings(&app_data);
    settings.github_auth_mode = GITHUB_AUTH_GH_CLI.to_string();
    settings.github_token.clear();
    crate::save_settings_json(&app_data, &settings)?;
    Ok(GithubAuthCheckResult {
        status: status_from_settings(&settings),
        rate_limit,
        warning,
    })
}

#[tauri::command]
pub async fn authorize_gh_cli() -> Result<GithubAuthCheckResult, String> {
    tauri::async_runtime::spawn_blocking(authorize_gh_cli_blocking)
        .await
        .map_err(|err| format!("授权读取 gh auth 失败：{err}"))?
}

pub(crate) fn apply_auto_authorize_setting(settings: &mut crate::AppSettings, enabled: bool) {
    settings.github_auto_authorize_gh = enabled;
    if enabled {
        settings.github_auth_mode = GITHUB_AUTH_GH_CLI.to_string();
        settings.github_token.clear();
    } else if settings.github_auth_mode == GITHUB_AUTH_GH_CLI {
        settings.github_auth_mode = GITHUB_AUTH_NONE.to_string();
    }
}

#[tauri::command]
pub fn set_github_auto_authorize(enabled: bool) -> Result<GithubAuthStatus, String> {
    let app_data = crate::resolve_app_data()?;
    let mut settings = crate::load_settings(&app_data);
    clear_gh_token_cache();
    apply_auto_authorize_setting(&mut settings, enabled);
    crate::save_settings_json(&app_data, &settings)?;
    Ok(status_from_settings(&settings))
}

#[tauri::command]
pub async fn ensure_github_auto_auth() -> Result<GithubAuthCheckResult, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let app_data = crate::resolve_app_data()?;
        let settings = crate::load_settings(&app_data);
        if !settings.github_auto_authorize_gh {
            return Ok(GithubAuthCheckResult {
                status: status_from_settings(&settings),
                rate_limit: None,
                warning: String::new(),
            });
        }
        if cached_gh_token().is_some() {
            return Ok(GithubAuthCheckResult {
                status: status_from_settings(&settings),
                rate_limit: None,
                warning: String::new(),
            });
        }
        if GH_AUTO_AUTH_IN_FLIGHT
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return Ok(GithubAuthCheckResult {
                status: status_from_settings(&settings),
                rate_limit: None,
                warning: String::new(),
            });
        }
        let result = authorize_gh_cli_blocking();
        GH_AUTO_AUTH_IN_FLIGHT.store(false, Ordering::Release);
        result
    })
    .await
    .map_err(|err| format!("自动读取 gh auth 失败：{err}"))?
}

#[tauri::command]
pub async fn save_github_token(token: String) -> Result<GithubAuthCheckResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let clean = validate_manual_token(&token)?;
        let (rate_limit, warning) =
            match fetch_rate_limit_with_token(Some(&clean), GithubAuthMode::Token) {
                Ok(rl) => (Some(rl), String::new()),
                Err(RateLimitError::Unauthorized) => {
                    return Err("GitHub Token 无效或已过期（401），未保存。".to_string());
                }
                Err(RateLimitError::Other(msg)) => {
                    (None, format!("Token 已保存，但暂时无法校验配额：{msg}"))
                }
            };
        clear_gh_token_cache();
        let app_data = crate::resolve_app_data()?;
        let mut settings = crate::load_settings(&app_data);
        settings.github_auth_mode = GITHUB_AUTH_TOKEN.to_string();
        settings.github_auto_authorize_gh = false;
        settings.github_token = clean;
        crate::save_settings_json(&app_data, &settings)?;
        Ok(GithubAuthCheckResult {
            status: status_from_settings(&settings),
            rate_limit,
            warning,
        })
    })
    .await
    .map_err(|err| format!("保存 GitHub Token 失败：{err}"))?
}

#[tauri::command]
pub fn clear_github_auth() -> Result<GithubAuthStatus, String> {
    clear_gh_token_cache();
    if let Ok(mut guard) = RELEASE_CACHE.lock() {
        *guard = None;
    }
    let app_data = crate::resolve_app_data()?;
    let mut settings = crate::load_settings(&app_data);
    settings.github_auth_mode = GITHUB_AUTH_NONE.to_string();
    settings.github_auto_authorize_gh = false;
    settings.github_token.clear();
    crate::save_settings_json(&app_data, &settings)?;
    Ok(status_from_settings(&settings))
}

#[tauri::command]
pub async fn check_github_auth() -> Result<GithubAuthCheckResult, String> {
    tauri::async_runtime::spawn_blocking(|| {
        let app_data = crate::resolve_app_data()?;
        let settings = crate::load_settings(&app_data);
        let status = status_from_settings(&settings);
        let (mode, token) = resolve_auth_from_settings(&settings)?;
        let client = api_client()?;
        let url = format!("{GITHUB_API}/rate_limit");
        let response = github_get_authed(&client, &url, mode, token.as_deref())?;
        let rate_limit = parse_rate_limit_response(response, mode)?;
        Ok(GithubAuthCheckResult {
            status,
            rate_limit: Some(rate_limit),
            warning: String::new(),
        })
    })
    .await
    .map_err(|err| format!("检查 GitHub 配额失败：{err}"))?
}

fn get_json_optional_with_deadline<T: serde::de::DeserializeOwned>(
    url: &str,
    deadline: Instant,
) -> Result<Option<T>, String> {
    let (mode, token) = resolve_current_github_auth_with_deadline(Some(deadline))?;
    let timeout = remaining_request_timeout(deadline)?;
    let client = api_client_with_timeout(timeout)?;
    let response = github_get_authed_with_deadline(&client, url, mode, token.as_deref(), deadline)?;
    let status = response.status();

    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        let remaining_zero = rate_limit_remaining_zero(response.headers());
        return Err(format_rate_limit_error(mode, status, remaining_zero));
    }
    if status == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    if !status.is_success() {
        return Err(format!("GitHub 返回 HTTP {status}。"));
    }
    let text = response
        .text()
        .map_err(|err| format!("读取 GitHub 响应失败：{err}"))?;
    serde_json::from_str(&text)
        .map(Some)
        .map_err(|err| format!("解析 GitHub 响应失败：{err}"))
}

fn get_json<T: serde::de::DeserializeOwned>(url: &str) -> Result<T, String> {
    get_json_with_deadline(url, Instant::now() + API_REQUEST_TIMEOUT)
}

fn get_json_with_deadline<T: serde::de::DeserializeOwned>(
    url: &str,
    deadline: Instant,
) -> Result<T, String> {
    get_json_optional_with_deadline(url, deadline)?.ok_or_else(|| {
        "未找到对应的 GitHub 仓库或发布信息（404），请检查仓库名称是否正确。".to_string()
    })
}

fn remaining_request_timeout(deadline: Instant) -> Result<Duration, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("检查更新超时，请稍后重试。".to_string());
    }
    Ok(remaining.min(API_REQUEST_TIMEOUT))
}

fn fetch_releases_page(repo: &str, page: usize, per_page: usize) -> Result<Vec<GhRelease>, String> {
    let url = format!("{GITHUB_API}/repos/{repo}/releases?per_page={per_page}&page={page}");
    get_json(&url)
}

fn fetch_releases_page_with_deadline(
    repo: &str,
    page: usize,
    per_page: usize,
    deadline: Instant,
) -> Result<Vec<GhRelease>, String> {
    let url = format!("{GITHUB_API}/repos/{repo}/releases?per_page={per_page}&page={page}");
    get_json_with_deadline(&url, deadline)
}

fn fetch_releases(repo: &str) -> Result<Vec<GhRelease>, String> {
    fetch_releases_page(repo, 1, FETCH_PER_PAGE)
}

fn fetch_latest_stable_release(repo: &str, deadline: Instant) -> Result<Option<GhRelease>, String> {
    let url = format!("{GITHUB_API}/repos/{repo}/releases/latest");
    if let Some(release) = get_json_optional_with_deadline::<GhRelease>(&url, deadline)? {
        return Ok(Some(release));
    }
    let repo_url = format!("{GITHUB_API}/repos/{repo}");
    if get_json_optional_with_deadline::<serde_json::Value>(&repo_url, deadline)?.is_none() {
        return Err("未找到 GitHub 仓库或无权访问，请检查仓库地址与认证配置。".to_string());
    }
    Ok(None)
}

fn fetch_latest_release_for_channel(
    resolved: &ResolvedSource,
    channel: &str,
) -> Result<Option<GhRelease>, String> {
    let deadline = Instant::now() + UPDATE_CHECK_DEADLINE;
    if channel == "stable" {
        return fetch_latest_stable_release(&resolved.repo, deadline);
    }
    fetch_latest_release_with_loader(
        resolved,
        channel,
        |repo, page, per_page| fetch_releases_page_with_deadline(repo, page, per_page, deadline),
        deadline,
    )
}

pub(crate) fn fetch_latest_release_with_loader<F>(
    resolved: &ResolvedSource,
    channel: &str,
    mut loader: F,
    deadline: Instant,
) -> Result<Option<GhRelease>, String>
where
    F: FnMut(&str, usize, usize) -> Result<Vec<GhRelease>, String>,
{
    let mut page = 1usize;
    loop {
        if Instant::now() >= deadline {
            return Err("检查更新超时，请稍后重试。".to_string());
        }
        if page > UPDATE_CHECK_MAX_PAGES {
            return Err("Release 页数过多，已停止检查。".to_string());
        }
        let releases = loader(&resolved.repo, page, UPDATE_FETCH_PER_PAGE)?;
        if Instant::now() >= deadline {
            return Err("检查更新超时，请稍后重试。".to_string());
        }
        if releases.is_empty() {
            return Ok(None);
        }
        let release_count = releases.len();
        for release in releases {
            if release_matches_channel(&release, channel) {
                return Ok(Some(release));
            }
        }
        if release_count < UPDATE_FETCH_PER_PAGE {
            return Ok(None);
        }
        page += 1;
    }
}

fn percent_encode_segment(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for byte in raw.as_bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            out.push(*byte as char);
        } else {
            out.push_str(&format!("%{:02X}", byte));
        }
    }
    out
}

fn fetch_release(repo: &str, tag: &str) -> Result<GhRelease, String> {
    let trimmed = tag.trim();
    if trimmed.is_empty()
        || trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-' | '+' | '/'))
    {
        return Err("版本标签包含非法字符。".to_string());
    }
    let url = format!(
        "{GITHUB_API}/repos/{repo}/releases/tags/{}",
        percent_encode_segment(trimmed)
    );
    get_json(&url)
}

pub(crate) fn filtered_release_assets<'a>(
    resolved: &ResolvedSource,
    release: &'a GhRelease,
) -> Vec<&'a GhAsset> {
    let strict: Vec<&GhAsset> = release
        .assets
        .iter()
        .filter(|asset| asset_allowed(resolved, &asset.name) && asset_matches_platform(&asset.name))
        .collect();
    if !strict.is_empty() || resolved.is_builtin {
        return strict;
    }
    release
        .assets
        .iter()
        .filter(|asset| asset_matches_custom_zip(&asset.name))
        .collect()
}

pub(crate) fn release_view(
    resolved: &ResolvedSource,
    release: GhRelease,
    recommended_backends: &[String],
) -> ReleaseView {
    let matched = filtered_release_assets(resolved, &release);
    let mut assets: Vec<AssetView> = matched
        .into_iter()
        .map(|asset| {
            let extra_size = find_cudart_asset(&release, asset)
                .map(|extra| extra.size)
                .unwrap_or(0);
            AssetView {
                name: asset.name.clone(),
                label: asset_label(&asset.name),
                size: asset.size,
                extra_size,
                url: asset.browser_download_url.clone(),
                backend: asset_backend(&asset.name),
                recommended: is_recommended_asset(&asset.name, recommended_backends),
            }
        })
        .collect();
    assets.sort_by(|a, b| {
        b.recommended
            .cmp(&a.recommended)
            .then_with(|| asset_rank(&a.name).cmp(&asset_rank(&b.name)))
            .then_with(|| a.name.cmp(&b.name))
    });
    ReleaseView {
        tag: release.tag_name,
        name: release.name.unwrap_or_default(),
        published_at: release.published_at.unwrap_or_default(),
        prerelease: release.prerelease,
        assets,
    }
}

pub(crate) fn release_views(
    resolved: &ResolvedSource,
    releases: Vec<GhRelease>,
    recommended_backends: &[String],
) -> Vec<ReleaseView> {
    let mut views = Vec::new();
    for release in releases {
        if release.draft {
            continue;
        }
        let view = release_view(resolved, release, recommended_backends);
        if view.assets.is_empty() && resolved.is_builtin {
            continue;
        }
        views.push(view);
        if views.len() >= MAX_RELEASES {
            break;
        }
    }
    views
}

pub(crate) fn ik_asset_allowed(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.contains("-cpu-") {
        return (lower.contains("-x64-")
            && (lower.ends_with("-avx2.zip") || lower.ends_with("-avx512.zip")))
            || lower.ends_with("-arm64.zip");
    }
    if lower.contains("-cuda-") {
        return lower.ends_with("-x64.zip")
            || (lower.contains("-x64-") && (lower.contains("-avx2") || lower.contains("-avx512")));
    }
    lower.contains("-vulkan-") || lower.contains("-rocm-") || lower.contains("-sycl-")
}

fn asset_allowed(resolved: &ResolvedSource, name: &str) -> bool {
    !resolved.filter_ik || ik_asset_allowed(name)
}

/// 自定义仓库资产名可能省略平台前缀，兜底放行非其它 OS 与非异构架构的 zip 主包。
pub(crate) fn asset_matches_custom_zip(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".zip") {
        return false;
    }
    if lower.contains("cudart") || lower.contains("qualification-") || has_32bit_arch_token(&lower)
    {
        return false;
    }
    let tokens: Vec<&str> = lower.split(['-', '_', '.']).collect();
    let has_tok = |target: &str| tokens.contains(&target);
    let is_win = has_tok("win") || has_tok("windows") || has_tok("win64");
    let is_linux = has_tok("ubuntu") || has_tok("linux");
    let is_macos = has_tok("macos") || has_tok("darwin") || has_tok("osx");
    if cfg!(target_os = "windows") && (is_linux || is_macos) {
        return false;
    }
    if cfg!(target_os = "linux") && (is_win || is_macos) {
        return false;
    }
    if cfg!(target_os = "macos") && (is_win || is_linux) {
        return false;
    }
    let asset_arm = has_tok("arm64") || has_tok("aarch64");
    let asset_x64 = has_tok("x64") || has_tok("x86_64") || has_tok("amd64");
    if cfg!(target_arch = "aarch64") {
        if asset_x64 {
            return false;
        }
    } else if asset_arm {
        return false;
    }
    true
}

fn has_32bit_arch_token(lower: &str) -> bool {
    let tokens: Vec<&str> = lower.split(['-', '.']).collect();
    for (idx, tok) in tokens.iter().enumerate() {
        if matches!(*tok, "win32" | "i386" | "i686") {
            return true;
        }
        // `x86` 作为独立段出现（且不是 `x86-64`、`x86_64`）视为 32 位构建。
        if *tok == "x86" && tokens.get(idx + 1).copied() != Some("64") {
            return true;
        }
    }
    false
}

/// 当前平台可用的主安装包：zip、非 cudart 附属包、匹配 OS 与架构。
pub(crate) fn asset_matches_platform(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if !lower.ends_with(".zip") {
        return false;
    }
    // cudart 是 CUDA 运行时 DLL 包，安装时按需自动附带；qualification 是校验清单。
    if lower.contains("cudart") || lower.contains("qualification-") {
        return false;
    }
    if has_32bit_arch_token(&lower) {
        return false;
    }
    let tokens: Vec<&str> = lower.split(['-', '_', '.']).collect();
    let has_tok = |target: &str| tokens.contains(&target);
    let is_win = has_tok("win") || has_tok("windows") || has_tok("win64");
    let is_linux = has_tok("ubuntu") || has_tok("linux");
    let is_macos = has_tok("macos") || has_tok("darwin");

    if cfg!(target_os = "windows") && (!is_win || is_macos || is_linux) {
        return false;
    }
    if cfg!(target_os = "linux") && (!is_linux || is_macos) {
        return false;
    }
    if cfg!(target_os = "macos") && !is_macos {
        return false;
    }
    let asset_arm = has_tok("arm64") || has_tok("aarch64");
    asset_arm == cfg!(target_arch = "aarch64")
}

pub(crate) fn is_recommended_asset(name: &str, recommended_backends: &[String]) -> bool {
    let lower = name.to_ascii_lowercase();
    let asset_arm = lower.contains("arm64") || lower.contains("aarch64");
    if asset_arm != cfg!(target_arch = "aarch64") {
        return false;
    }
    let backend = asset_backend(name).to_ascii_lowercase();
    if backend.is_empty() {
        return false;
    }
    recommended_backends.iter().any(|rec| {
        let target = rec.trim().to_ascii_lowercase();
        if target.is_empty() {
            return false;
        }
        backend == target || backend.starts_with(&format!("{target} "))
    })
}

fn asset_rank(name: &str) -> u8 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("cuda") {
        0
    } else if lower.contains("vulkan") {
        1
    } else if lower.contains("rocm") || lower.contains("hip") {
        2
    } else if lower.contains("sycl") {
        3
    } else if lower.contains("cpu") {
        4
    } else {
        5
    }
}

/// 从资产名解析后端：CUDA 版本、ROCm gfx 目标、Vulkan / CPU 等。
pub(crate) fn asset_backend(name: &str) -> String {
    let lower = name.to_ascii_lowercase();
    if let Some(idx) = lower.find("gfx") {
        let rest = &name[idx..];
        let end = rest.find('-').unwrap_or(rest.len());
        return format!("ROCm {}", &rest[..end]);
    }
    if let Some(idx) = lower.find("cuda-") {
        let rest = &lower[idx + 5..];
        let version: String = rest
            .chars()
            .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
            .collect();
        if !version.is_empty() {
            return format!("CUDA {version}");
        }
        return "CUDA".to_string();
    }
    if lower.contains("vulkan") {
        "Vulkan".to_string()
    } else if lower.contains("opencl") {
        "OpenCL".to_string()
    } else if lower.contains("sycl") {
        "SYCL".to_string()
    } else if lower.contains("hip") {
        "HIP".to_string()
    } else if lower.contains("cpu") {
        "CPU".to_string()
    } else {
        String::new()
    }
}

pub(crate) fn asset_label(name: &str) -> String {
    let backend = asset_backend(name);
    let lower = name.to_ascii_lowercase();
    let mut extras: Vec<&str> = Vec::new();
    if lower.contains("avx512") {
        extras.push("AVX512");
    } else if lower.contains("avx2") {
        extras.push("AVX2");
    }
    if lower.contains("arm64") || lower.contains("aarch64") {
        extras.push("ARM64");
    }
    if backend.is_empty() {
        return extras.join(" · ");
    }
    if extras.is_empty() {
        return backend;
    }
    format!("{backend} · {}", extras.join(" · "))
}

/// 同名 CUDA 主包对应的 cudart 附属包（官方、BeeLlama、ik 的命名都能对上）。
pub(crate) fn find_cudart_asset<'a>(release: &'a GhRelease, main: &GhAsset) -> Option<&'a GhAsset> {
    let main_lower = main.name.to_ascii_lowercase();
    let idx = main_lower.find("cuda-")?;
    let rest = &main_lower[idx + 5..];
    let version: String = rest
        .chars()
        .take_while(|ch| ch.is_ascii_digit() || *ch == '.')
        .collect();
    if version.is_empty() {
        return None;
    }
    let main_suffix = rest[version.len()..]
        .trim_start_matches('-')
        .trim_end_matches(".zip");
    let marker = format!("cuda-{version}");

    let exact = release.assets.iter().find(|asset| {
        let lower = asset.name.to_ascii_lowercase();
        if !lower.contains("cudart") || !lower.contains(&marker) {
            return false;
        }
        let suffix = lower
            .split(&marker)
            .nth(1)
            .unwrap_or("")
            .trim_start_matches('-')
            .trim_end_matches(".zip");
        suffix == main_suffix
    });
    if exact.is_some() {
        return exact;
    }

    // ik_llama.cpp 主包带 `-x64-x86_64_v3-avx2` 后缀，而 cudart 常仅以 `-x64.zip` 结尾。
    let main_arch = main_suffix.split('-').next().unwrap_or("");
    if main_arch.is_empty() {
        return None;
    }
    release.assets.iter().find(|asset| {
        let lower = asset.name.to_ascii_lowercase();
        if !lower.contains("cudart") || !lower.contains(&marker) {
            return false;
        }
        let suffix = lower
            .split(&marker)
            .nth(1)
            .unwrap_or("")
            .trim_start_matches('-')
            .trim_end_matches(".zip");
        suffix == main_arch && main_suffix.starts_with(&format!("{suffix}-"))
    })
}

pub(crate) fn safe_folder_name(asset: &str) -> String {
    let stem = asset
        .trim()
        .strip_suffix(".zip")
        .or_else(|| asset.trim().strip_suffix(".ZIP"))
        .unwrap_or(asset.trim());
    let mut out = String::new();
    for ch in stem.chars() {
        if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-') {
            out.push(ch);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').trim_matches('.');
    if trimmed.is_empty() {
        "llama-runtime".to_string()
    } else {
        trimmed.to_string()
    }
}

fn unique_dir(parent: &Path, base: &str) -> PathBuf {
    let mut candidate = parent.join(base);
    let mut n = 2u32;
    while candidate.exists() {
        candidate = parent.join(format!("{base}-{n}"));
        n += 1;
    }
    candidate
}

fn verify_github_url(repo: &str, url: &str) -> Result<(), String> {
    let expected = format!("https://github.com/{repo}/releases/download/");
    let matches_prefix = url
        .get(..expected.len())
        .map(|prefix| prefix.eq_ignore_ascii_case(&expected))
        .unwrap_or(false);
    if matches_prefix {
        Ok(())
    } else {
        Err("下载地址不属于该来源的 GitHub Release。".to_string())
    }
}

fn download_to(
    client: &reqwest::Client,
    url: &str,
    dest: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    tauri::async_runtime::block_on(async {
        let mut response = client
            .get(url)
            .send()
            .await
            .map_err(|err| format!("下载失败：{err}"))?;
        if !response.status().is_success() {
            return Err(format!("下载失败（HTTP {}）。", response.status()));
        }
        let total = response.content_length().unwrap_or(0);
        let mut file = fs::File::create(dest).map_err(|err| format!("创建下载文件失败：{err}"))?;
        let mut received = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("已取消安装。".to_string());
            }
            let chunk = response
                .chunk()
                .await
                .map_err(|err| format!("下载中断：{err}"))?;
            let Some(chunk) = chunk else {
                break;
            };
            file.write_all(&chunk)
                .map_err(|err| format!("写入下载文件失败：{err}"))?;
            received += chunk.len() as u64;
            on_progress(received, total);
        }
        file.flush()
            .map_err(|err| format!("写入下载文件失败：{err}"))?;
        if total > 0 && received != total {
            return Err(format!(
                "下载不完整：预期 {total} 字节，实际接收 {received} 字节。"
            ));
        }
        Ok(())
    })
}

pub(crate) fn extract_zip_with_limits(
    zip_path: &Path,
    dest: &Path,
    cancel: &AtomicBool,
    max_entry_bytes: u64,
    max_total_bytes: u64,
    max_entries: usize,
) -> Result<(), String> {
    let file = fs::File::open(zip_path).map_err(|err| format!("打开压缩包失败：{err}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|err| format!("无法读取压缩包：{err}"))?;
    if archive.len() > max_entries {
        return Err(format!(
            "压缩包条目数（{}）超过安全上限（{}）。",
            archive.len(),
            max_entries
        ));
    }

    let mut total_written = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    for index in 0..archive.len() {
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消安装。".to_string());
        }
        let mut entry = archive
            .by_index(index)
            .map_err(|err| format!("读取压缩包条目失败：{err}"))?;
        // enclosed_name 会拒绝 ../ 与绝对路径，防 zip-slip。
        let Some(relative) = entry.enclosed_name() else {
            continue;
        };
        let out = dest.join(&relative);
        if entry.is_dir() {
            fs::create_dir_all(&out).map_err(|err| format!("创建目录失败：{err}"))?;
            continue;
        }
        if entry.size() > max_entry_bytes {
            return Err(format!("压缩包单文件大小超限：{}", relative.display()));
        }
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|err| format!("创建目录失败：{err}"))?;
        }
        let mut target = fs::File::create(&out).map_err(|err| format!("创建文件失败：{err}"))?;
        let mut entry_written = 0u64;
        loop {
            if cancel.load(Ordering::Relaxed) {
                return Err("已取消安装。".to_string());
            }
            let read = entry
                .read(&mut buffer)
                .map_err(|err| format!("解压文件失败：{err}"))?;
            if read == 0 {
                break;
            }
            entry_written = entry_written.saturating_add(read as u64);
            total_written = total_written.saturating_add(read as u64);
            if entry_written > max_entry_bytes {
                return Err(format!("压缩包单文件实际大小超限：{}", relative.display()));
            }
            if total_written > max_total_bytes {
                return Err("压缩包总解压体积超过安全上限，已中止。".to_string());
            }
            target
                .write_all(&buffer[..read])
                .map_err(|err| format!("解压文件失败：{err}"))?;
        }
        // zip 不带执行位的话，Linux / macOS 上解出来的 llama-server 直接跑不了。
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&out, fs::Permissions::from_mode(mode));
        }
    }
    Ok(())
}

fn copy_files_flat(src: &Path, dst: &Path) -> Result<(), String> {
    let entries = fs::read_dir(src).map_err(|err| format!("读取 CUDA 运行时目录失败：{err}"))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("读取 CUDA 运行时目录失败：{err}"))?;
        let path = entry.path();
        if path.is_dir() {
            copy_files_flat(&path, dst)?;
        } else if let Some(name) = path.file_name() {
            fs::copy(&path, dst.join(name))
                .map_err(|err| format!("复制 CUDA 运行时文件失败：{err}"))?;
        }
    }
    Ok(())
}

fn subdirs(root: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(root) else {
        return Vec::new();
    };
    let mut dirs: Vec<PathBuf> = entries
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| path.is_dir())
        .filter(|path| {
            path.file_name()
                .map(|name| name != "__MACOSX")
                .unwrap_or(true)
        })
        .collect();
    dirs.sort();
    dirs
}

/// 压缩包里可能多一层以 build 命名的目录；scan_candidates 已覆盖根与 2 层子目录。
fn find_server_exe(root: &Path) -> Option<PathBuf> {
    scan_candidates(root).into_iter().next()
}

struct ProgressSink {
    app: tauri::AppHandle,
    source_id: String,
    asset: String,
    step: u32,
    steps: u32,
    last: Instant,
}

impl ProgressSink {
    fn new(app: tauri::AppHandle, source_id: &str, asset: &str, step: u32, steps: u32) -> Self {
        Self {
            app,
            source_id: source_id.to_string(),
            asset: asset.to_string(),
            step,
            steps,
            // 首帧立刻发，之后按 200ms 节流。
            last: Instant::now() - Duration::from_secs(1),
        }
    }

    fn emit(&mut self, received: u64, total: u64) {
        if self.last.elapsed() < Duration::from_millis(200) && received != total {
            return;
        }
        self.last = Instant::now();
        let _ = self.app.emit(
            PROGRESS_EVENT,
            InstallProgress {
                source_id: self.source_id.clone(),
                asset: self.asset.clone(),
                phase: "download".to_string(),
                received,
                total,
                step: self.step,
                steps: self.steps,
            },
        );
    }

    fn phase(&self, phase: &str) {
        let _ = self.app.emit(
            PROGRESS_EVENT,
            InstallProgress {
                source_id: self.source_id.clone(),
                asset: self.asset.clone(),
                phase: phase.to_string(),
                received: 0,
                total: 0,
                step: self.step,
                steps: self.steps,
            },
        );
    }
}

fn install_blocking(
    app: tauri::AppHandle,
    resolved: &ResolvedSource,
    tag: &str,
    asset_name: &str,
    parent_dir: &str,
    cancel: &AtomicBool,
) -> Result<InstallRuntimeResult, String> {
    if parent_dir.trim().is_empty() {
        return Err("请选择安装位置。".to_string());
    }
    let parent = PathBuf::from(parent_dir.trim());
    fs::create_dir_all(&parent).map_err(|err| format!("创建安装目录失败：{err}"))?;
    if !parent.is_dir() {
        return Err("安装位置不是目录。".to_string());
    }

    install_with_cancel(&app, resolved, tag, asset_name, &parent, cancel)
}

fn install_with_cancel(
    app: &tauri::AppHandle,
    resolved: &ResolvedSource,
    tag: &str,
    asset_name: &str,
    parent: &Path,
    cancel: &AtomicBool,
) -> Result<InstallRuntimeResult, String> {
    // 安装时始终重新读取精确 tag，避免列表缓存中的 prerelease 标记过期导致通道登记错误。
    let release = fetch_release(&resolved.repo, tag)?;
    if cancel.load(Ordering::Relaxed) {
        return Err("已取消安装。".to_string());
    }
    let main = release
        .assets
        .iter()
        .find(|asset| asset.name == asset_name)
        .cloned()
        .ok_or_else(|| "该版本不包含所选安装包。".to_string())?;
    let allowed = if resolved.is_builtin {
        asset_allowed(resolved, &main.name) && asset_matches_platform(&main.name)
    } else {
        asset_matches_platform(&main.name) || asset_matches_custom_zip(&main.name)
    };
    if !allowed {
        return Err("所选安装包不适用于当前平台。".to_string());
    }
    verify_github_url(&resolved.repo, &main.browser_download_url)?;
    let cudart = find_cudart_asset(&release, &main).cloned();
    if let Some(ref extra) = cudart {
        verify_github_url(&resolved.repo, &extra.browser_download_url)?;
    }

    let temp = parent.join(format!(
        ".oh-my-llama-install-{}",
        chrono::Utc::now().timestamp_millis()
    ));
    fs::create_dir_all(&temp).map_err(|err| format!("创建临时目录失败：{err}"))?;
    let outcome = install_into(
        app,
        resolved,
        &release,
        &main,
        cudart.as_ref(),
        InstallDirs {
            temp: &temp,
            parent,
        },
        cancel,
    );
    let _ = fs::remove_dir_all(&temp);
    outcome
}

struct InstallDirs<'a> {
    temp: &'a Path,
    parent: &'a Path,
}

fn install_into(
    app: &tauri::AppHandle,
    resolved: &ResolvedSource,
    release: &GhRelease,
    main: &GhAsset,
    cudart: Option<&GhAsset>,
    dirs: InstallDirs<'_>,
    cancel: &AtomicBool,
) -> Result<InstallRuntimeResult, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("已取消安装。".to_string());
    }
    let steps: u32 = if cudart.is_some() { 2 } else { 1 };
    let extract = dirs.temp.join("extract");
    fs::create_dir_all(&extract).map_err(|err| format!("创建解压目录失败：{err}"))?;
    let client = download_client()?;

    let main_zip = dirs.temp.join("main.zip");
    let mut sink = ProgressSink::new(app.clone(), &resolved.id, &main.name, 1, steps);
    sink.emit(0, main.size);
    download_to(
        &client,
        &main.browser_download_url,
        &main_zip,
        cancel,
        &mut |received, total| sink.emit(received, total),
    )?;
    if cancel.load(Ordering::Relaxed) {
        return Err("已取消安装。".to_string());
    }
    sink.phase("extract");
    extract_zip_with_limits(
        &main_zip,
        &extract,
        cancel,
        MAX_ZIP_ENTRY_BYTES,
        MAX_ZIP_TOTAL_BYTES,
        MAX_ZIP_ENTRIES,
    )?;
    if cancel.load(Ordering::Relaxed) {
        return Err("已取消安装。".to_string());
    }

    let exe = find_server_exe(&extract).ok_or_else(|| {
        "压缩包中未找到 llama-serve / llama-server；可先解压，再用「登记本地版本」指定启动程序。"
            .to_string()
    })?;
    let exe_root = exe
        .parent()
        .ok_or_else(|| "无法确定启动程序所在目录。".to_string())?
        .to_path_buf();

    if let Some(extra) = cudart {
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消安装。".to_string());
        }
        let cudart_zip = dirs.temp.join("cudart.zip");
        let mut sink = ProgressSink::new(app.clone(), &resolved.id, &extra.name, 2, steps);
        sink.emit(0, extra.size);
        download_to(
            &client,
            &extra.browser_download_url,
            &cudart_zip,
            cancel,
            &mut |received, total| sink.emit(received, total),
        )?;
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消安装。".to_string());
        }
        sink.phase("extract");
        // DLL 必须与 exe 同级：先解到临时目录，再拍平复制——不同来源的 cudart zip
        // 可能多包一层目录，直接解到 exe 旁边会让 DLL 找不到。
        let cudart_dir = dirs.temp.join("cudart");
        fs::create_dir_all(&cudart_dir)
            .map_err(|err| format!("创建 CUDA 运行时目录失败：{err}"))?;
        extract_zip_with_limits(
            &cudart_zip,
            &cudart_dir,
            cancel,
            MAX_ZIP_ENTRY_BYTES,
            MAX_ZIP_TOTAL_BYTES,
            MAX_ZIP_ENTRIES,
        )?;
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消安装。".to_string());
        }
        copy_files_flat(&cudart_dir, &exe_root)?;
    }

    // 连整个包一起搬，而不是只搬 exe 所在目录：部分 fork（如 ROCm 包）把
    // 运行时 DLL 放在 bin/ 的兄弟目录，只搬 bin 会让程序起不来。
    let package_root = {
        let top = subdirs(&extract);
        if top.len() == 1 && exe.starts_with(&top[0]) {
            top[0].clone()
        } else {
            extract.clone()
        }
    };
    let relative_exe = exe
        .strip_prefix(&package_root)
        .map(Path::to_path_buf)
        .unwrap_or_else(|_| {
            PathBuf::from(exe.file_name().unwrap_or_else(|| std::ffi::OsStr::new("")))
        });
    if cancel.load(Ordering::Relaxed) {
        return Err("已取消安装。".to_string());
    }
    let final_dir = unique_dir(dirs.parent, &safe_folder_name(&main.name));
    fs::rename(&package_root, &final_dir).map_err(|err| format!("移动安装目录失败：{err}"))?;

    let outcome = (|| -> Result<InstallRuntimeResult, String> {
        let exe_path = final_dir.join(&relative_exe);
        let probe = probe_version(&exe_path);
        let warning = if !probe.ok {
            if probe.error.trim().is_empty() {
                "安装完成，但启动程序自检失败，请检查是否缺少运行库。".to_string()
            } else {
                format!("安装完成，但启动程序自检失败：{}", probe.error)
            }
        } else {
            String::new()
        };
        let backend = asset_backend(&main.name);

        let app_data = crate::resolve_app_data()?;
        let store_file = store_path(&app_data);
        let _guard = RUNTIME_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut store = load_store_checked(&store_file)?;
        let mut name = format!("{} {}", resolved.name, release.tag_name);
        let label = asset_label(&main.name);
        if !label.is_empty() {
            name.push_str(" · ");
            name.push_str(&label);
        }
        let id = unique_id(&name, &store.runtimes);
        let entry = RuntimeEntry {
            id,
            name,
            family: resolved.family.clone(),
            kind: resolved.kind.clone(),
            root: display_path(&final_dir),
            exe: relative_to_root(&final_dir, &exe_path),
            managed: true,
            build: probe.build,
            version_line: probe.version_line,
            commit: probe.commit,
            backend,
            update_channel: update_channel_for_release(release.prerelease),
            source: Some(RuntimeSource {
                kind: "github".to_string(),
                repo: resolved.repo.clone(),
                tag: release.tag_name.clone(),
                url: main.browser_download_url.clone(),
            }),
            added_at: chrono::Utc::now().timestamp(),
        };
        store.runtimes.push(entry.clone());
        save_store(&store_file, &store)?;
        drop(_guard);
        let sink = ProgressSink::new(app.clone(), &resolved.id, &main.name, steps, steps);
        sink.phase("done");
        Ok(InstallRuntimeResult {
            runtime: RuntimeView {
                entry,
                exe_path: display_path(&exe_path),
                missing: false,
                used_by: Vec::new(),
            },
            warning,
        })
    })();
    if outcome.is_err() {
        let _ = fs::remove_dir_all(&final_dir);
    }
    outcome
}
