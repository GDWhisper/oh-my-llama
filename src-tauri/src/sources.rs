//! 运行时来源目录与 GitHub Release 下载安装（B 阶段）。
//!
//! 设计约束：
//! - 来源清单内置在二进制里，不引入远程清单（离线可用、无额外信任面）；
//! - 只允许下载该 release 的 `assets` 里列出的资产，且 URL 必须落在该仓库的
//!   `/releases/download/` 下：前端传资产名，不传 URL；
//! - 解压到用户选定父目录下的独立子目录，登记为 `managed` 条目；
//! - 解压失败 / 中断时清理临时目录，不留半成品。

use crate::runtimes::{
    display_path, install_root, load_store_checked, probe_version,
    refresh_runtime_after_inplace_update, relative_to_root, save_store, scan_candidates,
    store_path, unique_id, InPlaceVersionInfo, RuntimeEntry, RuntimeSource, RuntimeView,
    RUNTIME_STORE_LOCK,
};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering as VersionOrdering;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, Ordering};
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

#[derive(Clone)]
pub(crate) struct InstallSlot {
    pub(crate) task_id: String,
    pub(crate) cancel: Arc<AtomicBool>,
    pub(crate) committing: Arc<AtomicBool>,
}

#[derive(Default)]
pub(crate) struct InstallState {
    slot: Option<InstallSlot>,
    cancelled_tasks: HashSet<String>,
    exiting: bool,
}

impl InstallState {
    pub(crate) fn begin(&mut self, task_id: &str) -> Result<InstallSlot, String> {
        if self.exiting {
            return Err("应用正在退出，已停止启动新的运行时任务。".to_string());
        }
        if self.cancelled_tasks.remove(task_id) {
            return Err("已取消安装。".to_string());
        }
        if self.slot.is_some() {
            return Err("已有版本正在下载安装中，请等待当前任务完成或取消后再试。".to_string());
        }
        let slot = InstallSlot {
            task_id: task_id.to_string(),
            cancel: Arc::new(AtomicBool::new(false)),
            committing: Arc::new(AtomicBool::new(false)),
        };
        self.slot = Some(slot.clone());
        Ok(slot)
    }

    pub(crate) fn cancel(&mut self, task_id: Option<&str>) -> Result<(), String> {
        if let Some(task_id) = task_id {
            if let Some(slot) = self.slot.as_ref() {
                if slot.task_id == task_id {
                    if slot.committing.load(Ordering::Relaxed) {
                        return Err("安装正在完成，无法取消。".to_string());
                    }
                    slot.cancel.store(true, Ordering::Relaxed);
                    return Ok(());
                }
            }
            self.cancelled_tasks.insert(task_id.to_string());
            return Ok(());
        }
        if let Some(slot) = self.slot.as_ref() {
            if slot.committing.load(Ordering::Relaxed) {
                return Err("安装正在完成，无法取消。".to_string());
            }
            slot.cancel.store(true, Ordering::Relaxed);
        }
        Ok(())
    }

    pub(crate) fn finish(&mut self, task_id: &str) {
        if self
            .slot
            .as_ref()
            .is_some_and(|slot| slot.task_id == task_id)
        {
            self.slot = None;
        }
        self.cancelled_tasks.remove(task_id);
    }

    pub(crate) fn has_active(&self) -> bool {
        self.slot.is_some()
    }

    pub(crate) fn begin_exit(&mut self) {
        self.exiting = true;
        if let Some(slot) = self.slot.as_ref() {
            if !slot.committing.load(Ordering::Relaxed) {
                slot.cancel.store(true, Ordering::Relaxed);
            }
        }
    }
}

/// 当前安装的取消旗标与提交边界。同一时间只允许一个安装，并发请求会被明确拒绝。
/// 取消请求按任务 ID 预登记，关闭「前端已 running、后端尚未建槽」的丢失窗口。
static INSTALL_STATE: LazyLock<Mutex<InstallState>> =
    LazyLock::new(|| Mutex::new(InstallState::default()));
static INSTALL_STATE_CHANGED: std::sync::Condvar = std::sync::Condvar::new();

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

struct InstallSlotGuard {
    task_id: String,
}

impl Drop for InstallSlotGuard {
    fn drop(&mut self) {
        let mut state = INSTALL_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        state.finish(&self.task_id);
        drop(state);
        INSTALL_STATE_CHANGED.notify_all();
    }
}

fn begin_runtime_install(task_id: &str) -> Result<(InstallSlot, InstallSlotGuard), String> {
    let mut state = INSTALL_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let slot = state.begin(task_id)?;
    Ok((
        slot,
        InstallSlotGuard {
            task_id: task_id.to_string(),
        },
    ))
}

fn begin_runtime_install_commit(task_id: &str) -> Result<(), String> {
    let state = INSTALL_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let active = state
        .slot
        .as_ref()
        .ok_or_else(|| "安装状态已失效，无法提交更新。".to_string())?;
    if active.task_id != task_id {
        return Err("安装任务已失效，无法提交更新。".to_string());
    }
    if active.cancel.load(Ordering::Relaxed) {
        return Err("已取消安装。".to_string());
    }
    active.committing.store(true, Ordering::Relaxed);
    Ok(())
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
    /// 与当前已装版本的后端版本一致（更新选包弹窗用）；下载场景恒为 false。
    #[serde(default)]
    pub current: bool,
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
    /// download | extract | done | commit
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
    pub self_check_passed: bool,
    #[serde(skip)]
    pub temp_dir: std::path::PathBuf,
}

#[derive(Debug, Clone, Serialize)]
pub struct UpdateRuntimeResult {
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

static RUNTIME_QUEUE_ACTIVE: AtomicBool = AtomicBool::new(false);
const SERVER_LIFECYCLE_IDLE: u8 = 0;
const SERVER_LIFECYCLE_STARTING: u8 = 1;
const SERVER_LIFECYCLE_COMMITTING: u8 = 2;
static SERVER_LIFECYCLE: AtomicU8 = AtomicU8::new(SERVER_LIFECYCLE_IDLE);

pub(crate) struct ServerStartGuard;

impl Drop for ServerStartGuard {
    fn drop(&mut self) {
        let _ = SERVER_LIFECYCLE.compare_exchange(
            SERVER_LIFECYCLE_STARTING,
            SERVER_LIFECYCLE_IDLE,
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
    }
}

pub(crate) fn try_begin_server_start() -> Result<ServerStartGuard, String> {
    SERVER_LIFECYCLE
        .compare_exchange(
            SERVER_LIFECYCLE_IDLE,
            SERVER_LIFECYCLE_STARTING,
            Ordering::AcqRel,
            Ordering::Relaxed,
        )
        .map_err(|current| {
            if current == SERVER_LIFECYCLE_COMMITTING {
                "运行时正在完成更新，请稍后启动服务。".to_string()
            } else {
                "服务正在启动中。".to_string()
            }
        })?;
    Ok(ServerStartGuard)
}

pub(crate) struct RuntimeCommitGuard;

impl Drop for RuntimeCommitGuard {
    fn drop(&mut self) {
        let _ = SERVER_LIFECYCLE.compare_exchange(
            SERVER_LIFECYCLE_COMMITTING,
            SERVER_LIFECYCLE_IDLE,
            Ordering::AcqRel,
            Ordering::Relaxed,
        );
    }
}

pub(crate) fn try_begin_runtime_commit() -> Result<RuntimeCommitGuard, String> {
    SERVER_LIFECYCLE
        .compare_exchange(
            SERVER_LIFECYCLE_IDLE,
            SERVER_LIFECYCLE_COMMITTING,
            Ordering::AcqRel,
            Ordering::Relaxed,
        )
        .map_err(|current| {
            if current == SERVER_LIFECYCLE_STARTING {
                "服务正在启动，已取消本次更新提交。".to_string()
            } else {
                "另有运行时任务正在提交。".to_string()
            }
        })?;
    Ok(RuntimeCommitGuard)
}

#[tauri::command]
pub fn set_runtime_queue_active(active: bool) {
    RUNTIME_QUEUE_ACTIVE.store(active, Ordering::Relaxed);
}

pub(crate) fn runtime_task_active() -> bool {
    RUNTIME_QUEUE_ACTIVE.load(Ordering::Relaxed) || runtime_install_active()
}

pub(crate) fn runtime_install_active() -> bool {
    INSTALL_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .has_active()
}

#[tauri::command]
pub fn cancel_runtime_install(task_id: Option<String>) -> Result<(), String> {
    INSTALL_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .cancel(task_id.as_deref())
}

/// 确认退出后先封住新任务入口，再取消当前任务并等待其提交阶段和目录清理完成。
pub(crate) async fn stop_runtime_install_for_exit() {
    INSTALL_STATE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .begin_exit();
    let _ = tauri::async_runtime::spawn_blocking(|| {
        let mut state = INSTALL_STATE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while state.has_active() {
            state = INSTALL_STATE_CHANGED
                .wait(state)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    })
    .await;
}

#[tauri::command]
pub async fn install_runtime(
    app: tauri::AppHandle,
    task_id: String,
    source_id: Option<String>,
    repo: Option<String>,
    tag: String,
    asset_name: String,
    parent_dir: String,
) -> Result<InstallRuntimeResult, String> {
    let (slot, _slot_guard) = begin_runtime_install(&task_id)?;
    let joined = tauri::async_runtime::spawn_blocking(move || {
        let resolved = resolve_source(source_id.as_deref(), repo.as_deref())?;
        let control = InstallControl {
            task_id: &task_id,
            cancel: &slot.cancel,
        };
        install_blocking(app, &resolved, &tag, &asset_name, &parent_dir, &control)
    })
    .await;
    joined.map_err(|err| format!("安装失败：{err}"))?
}

/// 自动选包的结果：身份线索能唯一确定时直接给出安装包；
/// 线索模糊（如只登记了笼统的「CUDA」、没有版本号）时列出候选交给用户选择，
/// 绝不静默落到硬件推荐——那会把 CUDA 13 悄悄换成列表里排前面的 12.4。
pub(crate) enum UpdateAssetSelection<'a> {
    Exact(&'a GhAsset),
    NeedsChoice(Vec<&'a GhAsset>),
}

pub(crate) fn select_update_asset<'a>(
    current: &RuntimeEntry,
    resolved: &ResolvedSource,
    release: &'a GhRelease,
) -> Result<UpdateAssetSelection<'a>, String> {
    let assets = filtered_release_assets(resolved, release);
    let current_name = current
        .source
        .as_ref()
        .map(|source| {
            source
                .url
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .split('?')
                .next()
                .unwrap_or_default()
        })
        .unwrap_or_default();
    let current_label = asset_label(current_name);
    let parsed_backend = asset_backend(current_name);
    let current_backend = if parsed_backend.is_empty() {
        current.backend.trim().to_string()
    } else {
        parsed_backend
    };
    let has_identity =
        !current_name.is_empty() || !current_label.is_empty() || !current_backend.is_empty();
    if has_identity {
        if let Some(exact) = assets
            .iter()
            .find(|asset| !current_name.is_empty() && asset.name == current_name)
        {
            return Ok(UpdateAssetSelection::Exact(exact));
        }
        if !current_label.is_empty() {
            return assets
                .iter()
                .find(|asset| asset_label(&asset.name) == current_label)
                .copied()
                .map(UpdateAssetSelection::Exact)
                .ok_or_else(|| {
                    format!("未找到与当前版本标签匹配的安装包（label: {current_label}）。")
                });
        }
        if !current_backend.is_empty() {
            let matches: Vec<&GhAsset> = assets
                .iter()
                .copied()
                .filter(|asset| asset_backend(&asset.name) == current_backend)
                .collect();
            if !matches.is_empty() {
                let labels: HashSet<String> = matches
                    .iter()
                    .map(|asset| asset_label(&asset.name))
                    .collect();
                if labels.len() > 1 {
                    return Err(format!(
                        "当前版本缺少指令集标签，无法在多个安装包中安全选择（backend: {current_backend}）。"
                    ));
                }
                return Ok(UpdateAssetSelection::Exact(matches[0]));
            }
            // 后端只有大类（如手动登记的「CUDA」）：精确匹配不上任何带版本号的包。
            // 同大类的候选交给用户选，绝不静默挑一个；一个大类都没有才报错。
            let family = backend_family(&current_backend);
            let candidates: Vec<&GhAsset> = assets
                .iter()
                .copied()
                .filter(|asset| {
                    let backend = asset_backend(&asset.name);
                    !backend.is_empty() && backend_family(&backend) == family
                })
                .collect();
            if candidates.len() == 1 {
                return Ok(UpdateAssetSelection::Exact(candidates[0]));
            }
            if !candidates.is_empty() {
                return Ok(UpdateAssetSelection::NeedsChoice(sort_choice_assets(
                    candidates,
                    &HARDWARE_INFO.0,
                )));
            }
            return Err(format!(
                "未找到与当前版本匹配的安装包（backend: {current_backend}）。"
            ));
        }
        return Err("未找到与当前版本匹配的安装包。".to_string());
    }

    // 完全没有身份线索：唯一推荐包才自动选；多个或零个都交给用户。
    let recommended: Vec<&GhAsset> = assets
        .iter()
        .copied()
        .filter(|asset| is_recommended_asset(&asset.name, &HARDWARE_INFO.0))
        .collect();
    if recommended.len() == 1 {
        return Ok(UpdateAssetSelection::Exact(recommended[0]));
    }
    if assets.is_empty() {
        return Err("该版本没有匹配当前平台的安装包。".to_string());
    }
    Ok(UpdateAssetSelection::NeedsChoice(sort_choice_assets(
        assets,
        &HARDWARE_INFO.0,
    )))
}

/// 后端大类：「CUDA 12.4」→「CUDA」，「ROCm gfx110X」→「ROCm」。
fn backend_family(backend: &str) -> String {
    backend
        .split_whitespace()
        .next()
        .unwrap_or(backend)
        .to_ascii_lowercase()
}

/// 从后端标签解析 CUDA 主版本：「CUDA 13.5」→ 13；非 CUDA 或无版本号返回 None。
pub(crate) fn cuda_major_of_backend(backend: &str) -> Option<u32> {
    let rest = backend.trim().strip_prefix("CUDA")?.trim();
    let digits: String = rest.chars().take_while(|ch| ch.is_ascii_digit()).collect();
    digits.parse::<u32>().ok()
}

/// 候选包排序：本机推荐后端优先，其余按后端类别与名称，保证列表顺序稳定。
pub(crate) fn sort_choice_assets<'a>(
    mut assets: Vec<&'a GhAsset>,
    recommended_backends: &[String],
) -> Vec<&'a GhAsset> {
    assets.sort_by(|a, b| {
        let a_rec = is_recommended_asset(&a.name, recommended_backends);
        let b_rec = is_recommended_asset(&b.name, recommended_backends);
        b_rec
            .cmp(&a_rec)
            .then_with(|| asset_rank(&a.name).cmp(&asset_rank(&b.name)))
            .then_with(|| a.name.cmp(&b.name))
    });
    assets
}

/// 列出某版本更新到目标 tag 时的可选安装包（仅本平台兼容项），供前端弹窗让用户选择。
/// 返回的 assets 已按「本机推荐优先」排序；auto_name 非空表示身份线索能唯一确定、可自动选。
#[derive(Debug, Clone, Serialize)]
pub struct RuntimeUpdateAssets {
    pub tag: String,
    pub auto_name: String,
    pub assets: Vec<AssetView>,
}

#[tauri::command]
pub async fn list_runtime_update_assets(
    id: String,
    tag: String,
) -> Result<RuntimeUpdateAssets, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let tag = tag.trim().to_string();
        if tag.is_empty() {
            return Err("目标版本标签为空。".to_string());
        }
        let app_data = crate::resolve_app_data()?;
        let path = store_path(&app_data);
        let entry = {
            let _guard = RUNTIME_STORE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let store = load_store_checked(&path)?;
            store
                .runtimes
                .iter()
                .find(|runtime| runtime.id == id)
                .cloned()
                .ok_or_else(|| "未找到该版本。".to_string())?
        };
        let source = entry
            .source
            .as_ref()
            .filter(|source| source.kind == "github" && !source.repo.trim().is_empty())
            .ok_or_else(|| "尚未配置 GitHub 更新源。".to_string())?;
        let resolved = resolve_source(None, Some(&source.repo))?;
        let release = fetch_release(&resolved.repo, &tag)?;
        if release.draft {
            return Err("目标版本尚未正式发布。".to_string());
        }
        let selection = select_update_asset(&entry, &resolved, &release)?;
        let (auto_name, chosen) = match selection {
            UpdateAssetSelection::Exact(asset) => (asset.name.clone(), vec![asset]),
            UpdateAssetSelection::NeedsChoice(assets) => (String::new(), assets),
        };
        // 当前已装版本的后端版本：登记信息带版本号就用它；只有笼统「CUDA」时
        // 从目录里的 cudart64_N / cublas64_N DLL 文件名探测主版本，用于标记「当前版本」。
        let current_backend = asset_backend(
            entry
                .source
                .as_ref()
                .map(|source| {
                    source
                        .url
                        .rsplit('/')
                        .next()
                        .unwrap_or_default()
                        .split('?')
                        .next()
                        .unwrap_or_default()
                })
                .unwrap_or_default(),
        );
        let current_backend = if current_backend.is_empty() {
            entry.backend.trim().to_string()
        } else {
            current_backend
        };
        let current_cuda_major = cuda_major_of_backend(&current_backend).or_else(|| {
            if backend_family(&current_backend) == "cuda" {
                let root = Path::new(entry.root.trim());
                let exe = crate::runtimes::resolve_exe(&entry);
                crate::runtimes::cuda_major_from_dlls(Path::new(&exe))
                    .or_else(|| crate::runtimes::cuda_major_from_dlls(root))
            } else {
                None
            }
        });
        // 登记标签带小版本（如 CUDA 12.4）时只标完全一致的包（登记信息优先于磁盘实测，
        // 不再用主版本兜底，避免 12.4/12.7 并列或标签与 DLL 冲突时双标）；
        // 只有主版本（DLL 探测或笼统标签）时才按主版本标。
        let current_has_minor = current_backend
            .trim()
            .strip_prefix("CUDA")
            .map(str::trim)
            .is_some_and(|rest| rest.contains('.'));
        let assets = chosen
            .into_iter()
            .map(|asset| {
                let extra_size = find_cudart_asset(&release, asset)
                    .map(|extra| extra.size)
                    .unwrap_or(0);
                let backend = asset_backend(&asset.name);
                let current = if current_has_minor {
                    !backend.is_empty() && backend.eq_ignore_ascii_case(&current_backend)
                } else {
                    match (current_cuda_major, cuda_major_of_backend(&backend)) {
                        (Some(installed), Some(candidate)) => installed == candidate,
                        _ => {
                            !current_backend.is_empty()
                                && !backend.is_empty()
                                && backend.eq_ignore_ascii_case(&current_backend)
                        }
                    }
                };
                AssetView {
                    name: asset.name.clone(),
                    label: asset_label(&asset.name),
                    size: asset.size,
                    extra_size,
                    url: asset.browser_download_url.clone(),
                    backend,
                    recommended: is_recommended_asset(&asset.name, &HARDWARE_INFO.0),
                    current,
                }
            })
            .collect();
        Ok(RuntimeUpdateAssets {
            tag: release.tag_name,
            auto_name,
            assets,
        })
    })
    .await
    .map_err(|err| format!("获取更新安装包失败：{err}"))?
}

fn runtime_update_error(code: &str, detail: &str) -> String {
    if detail.trim().is_empty() {
        format!("runtime_update:{code}")
    } else {
        format!("runtime_update:{code}:{detail}")
    }
}

pub(crate) fn runtime_update_target_matches(
    current: &RuntimeEntry,
    expected: &RuntimeEntry,
) -> bool {
    current == expected
}

#[tauri::command]
pub async fn update_runtime_version(
    app: tauri::AppHandle,
    task_id: String,
    id: String,
    tag: String,
    asset_name: Option<String>,
) -> Result<UpdateRuntimeResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let (slot, _slot_guard) = begin_runtime_install(&task_id).map_err(|err| {
            let code = if err.contains("已取消") {
                "cancelled"
            } else {
                "busy"
            };
            runtime_update_error(code, &err)
        })?;
        let running_exe = crate::running_managed_server_exe_blocking(&app);
        let tag = tag.trim().to_string();
        if tag.is_empty() {
            return Err(runtime_update_error("invalid_target", "目标版本标签为空。"));
        }
        let app_data =
            crate::resolve_app_data().map_err(|err| runtime_update_error("failed", &err))?;
        let path = store_path(&app_data);
        let (
            resolved,
            parent_dir,
            target_root,
            current_exe,
            current_relative_exe,
            update_channel,
            current_entry,
        ) = {
            let _guard = RUNTIME_STORE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let store =
                load_store_checked(&path).map_err(|err| runtime_update_error("failed", &err))?;
            let entry = store
                .runtimes
                .iter()
                .find(|runtime| runtime.id == id)
                .ok_or_else(|| runtime_update_error("not_found", "未找到该版本。"))?;
            let source = entry
                .source
                .as_ref()
                .filter(|source| source.kind == "github" && !source.repo.trim().is_empty())
                .ok_or_else(|| runtime_update_error("no_source", "尚未配置 GitHub 更新源。"))?;
            if source.tag.trim().eq_ignore_ascii_case(&tag) {
                return Err(runtime_update_error("already_latest", "该版本已经是最新。"));
            }
            let resolved = resolve_source(None, Some(&source.repo))
                .map_err(|err| runtime_update_error("no_source", &err))?;
            let root = Path::new(entry.root.trim());
            if !root.is_absolute() || !root.is_dir() {
                return Err(runtime_update_error("invalid_target", "版本目录无效。"));
            }
            let root_canonical = fs::canonicalize(root).map_err(|err| {
                runtime_update_error("invalid_target", &format!("版本目录无效：{err}"))
            })?;
            let current_exe = crate::runtimes::resolve_exe(entry);
            let exe_canonical = fs::canonicalize(&current_exe).map_err(|err| {
                runtime_update_error("invalid_target", &format!("启动程序无效：{err}"))
            })?;
            if !exe_canonical.is_file() {
                return Err(runtime_update_error("invalid_target", "启动程序无效。"));
            }
            // 登记的启动程序必须真的位于版本目录内：指向目录外的绝对路径时，
            // 覆盖只会写进目录、真正的启动程序不会被更新，属于必须拦下的假成功。
            let current_relative_exe = exe_canonical
                .strip_prefix(&root_canonical)
                .map(Path::to_path_buf)
                .map_err(|_| {
                    runtime_update_error("invalid_target", "启动程序不在版本目录内，无法原地更新。")
                })?;
            if current_relative_exe.as_os_str().is_empty() {
                return Err(runtime_update_error("invalid_target", "启动程序路径无效。"));
            }
            let target_root = root_canonical.clone();
            let parent_dir = root_canonical
                .parent()
                .map(Path::to_path_buf)
                .filter(|parent| !parent.as_os_str().is_empty())
                .ok_or_else(|| runtime_update_error("invalid_target", "版本目录无效。"))?;
            (
                resolved,
                parent_dir,
                target_root,
                current_exe,
                current_relative_exe,
                entry.update_channel.clone(),
                entry.clone(),
            )
        };
        if let Some(running_exe) = running_exe.as_deref() {
            if crate::path_key(running_exe) == crate::path_key(&current_exe) {
                return Err(runtime_update_error("running", "该版本正在运行中。"));
            }
        }
        let channel = normalize_update_channel(&update_channel)
            .map_err(|err| runtime_update_error("invalid_target", &err))?;
        let release = fetch_release(&resolved.repo, &tag).map_err(|err| {
            let code = if err.contains("非法字符") || err.contains("404") {
                "invalid_target"
            } else {
                "failed"
            };
            runtime_update_error(code, &err)
        })?;
        if slot.cancel.load(Ordering::Relaxed) {
            return Err(runtime_update_error("cancelled", "已取消更新。"));
        }
        if release.draft || !release_matches_channel(&release, channel) {
            return Err(runtime_update_error(
                "invalid_target",
                "目标版本不属于当前更新通道。",
            ));
        }
        // 前端弹窗选定的安装包优先；未指定时走自动选包，身份线索模糊则拒绝并提示先选择。
        let main = match asset_name
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            Some(name) => filtered_release_assets(&resolved, &release)
                .into_iter()
                .find(|asset| asset.name == name)
                .ok_or_else(|| {
                    runtime_update_error("no_asset", "所选安装包不在该版本中或不适用于当前平台。")
                })?
                .clone(),
            None => match select_update_asset(&current_entry, &resolved, &release)
                .map_err(|err| runtime_update_error("no_asset", &err))?
            {
                UpdateAssetSelection::Exact(asset) => asset.clone(),
                UpdateAssetSelection::NeedsChoice(_) => {
                    return Err(runtime_update_error(
                        "needs_asset_choice",
                        "无法确定当前版本对应的安装包，请先在弹窗中选择。",
                    ));
                }
            },
        };
        let mut staged_temp = None;
        // 覆盖已开始且未能自动还原：备份还在临时目录里，必须保留现场供启动恢复。
        let mut preserve_scene = false;
        let control = InstallControl {
            task_id: &task_id,
            cancel: &slot.cancel,
        };
        let outcome = (|| -> Result<UpdateRuntimeResult, String> {
            let installed = install_release_with_cancel(
                &app,
                &resolved,
                &release,
                &main.name,
                &parent_dir,
                &control,
                InstallMode::StageOnly,
            )
            .map_err(|err| {
                let code = if slot.cancel.load(Ordering::Relaxed) {
                    "cancelled"
                } else {
                    "failed"
                };
                runtime_update_error(code, &err)
            })?;
            staged_temp = Some(installed.temp_dir.clone());
            if slot.cancel.load(Ordering::Relaxed) {
                return Err(runtime_update_error("cancelled", "已取消更新。"));
            }
            if !installed.self_check_passed {
                return Err(runtime_update_error(
                    "self_check_failed",
                    &installed.warning,
                ));
            }

            let _commit_guard =
                try_begin_runtime_commit().map_err(|err| runtime_update_error("busy", &err))?;
            let running_exe = crate::running_managed_server_exe_blocking(&app);
            if let Some(running_exe) = running_exe.as_deref() {
                if crate::path_key(running_exe) == crate::path_key(&current_exe) {
                    return Err(runtime_update_error("running", "该版本正在运行中。"));
                }
            }

            let runtime_path = store_path(&app_data);
            let _runtime_guard = RUNTIME_STORE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut store = load_store_checked(&runtime_path)
                .map_err(|err| runtime_update_error("failed", &err))?;
            let current = store
                .runtimes
                .iter()
                .find(|runtime| runtime.id == id)
                .ok_or_else(|| runtime_update_error("target_changed", "要更新的版本已被移除。"))?;
            if !runtime_update_target_matches(current, &current_entry) {
                return Err(runtime_update_error(
                    "target_changed",
                    "更新期间版本登记信息已改变，已取消更新。",
                ));
            }
            let staged_root = PathBuf::from(&installed.runtime.entry.root);
            let package_files = collect_package_files(&staged_root)
                .map_err(|err| runtime_update_error("failed", &err))?;
            // 登记的启动程序必须真的会被新包替换：入口名不同（如 llama-serve 与
            // llama-server）时覆盖不会碰旧启动程序，登记却会指向新版，属于假成功。
            if !package_files.iter().any(|relative| {
                crate::path_key(&display_path(relative))
                    == crate::path_key(&display_path(&current_relative_exe))
            }) {
                return Err(runtime_update_error(
                    "no_asset",
                    "新版安装包不含当前登记的启动程序，无法原地更新。",
                ));
            }
            let backup = installed.temp_dir.join("overlay-backup");
            begin_runtime_install_commit(&task_id).map_err(|err| {
                let code = if err.contains("已取消") {
                    "cancelled"
                } else {
                    "failed"
                };
                runtime_update_error(code, &err)
            })?;
            ProgressSink::new(app.clone(), &resolved.id, &main.name, 1, 1).phase("commit");
            write_in_place_update_journal(
                &app_data,
                &installed.temp_dir,
                &target_root,
                &backup,
                &id,
                &release.tag_name,
            )
            .map_err(|err| runtime_update_error("failed", &err))?;
            if let Err(failure) = overlay_files(&staged_root, &target_root, &backup) {
                preserve_scene = !failure.restored;
                let code = if failure.restored {
                    "failed"
                } else {
                    "rollback_failed"
                };
                return Err(runtime_update_error(code, &failure.error));
            }
            let source = installed
                .runtime
                .entry
                .source
                .clone()
                .ok_or_else(|| runtime_update_error("failed", "新版运行时缺少更新源。"))?;
            let commit_result = (|| -> Result<RuntimeEntry, String> {
                let updated = refresh_runtime_after_inplace_update(
                    &mut store,
                    &id,
                    &InPlaceVersionInfo {
                        build: installed.runtime.entry.build,
                        commit: installed.runtime.entry.commit,
                        version_line: installed.runtime.entry.version_line,
                        backend: installed.runtime.entry.backend,
                        update_channel: installed.runtime.entry.update_channel,
                        source,
                        name: installed.runtime.entry.name,
                    },
                )
                .map_err(|err| runtime_update_error("failed", &err))?;
                save_store(&runtime_path, &store)
                    .map_err(|err| runtime_update_error("failed", &err))?;
                Ok(updated)
            })();
            let updated = match commit_result {
                Ok(updated) => updated,
                Err(err) => {
                    // 登记未保存：按备份还原。还原失败必须保留日志与备份供启动恢复重试。
                    if let Err(rollback_err) = undo_overlay(&target_root, &backup) {
                        preserve_scene = true;
                        return Err(runtime_update_error(
                            "rollback_failed",
                            &format!("{err}；回滚失败：{rollback_err}"),
                        ));
                    }
                    return Err(err);
                }
            };
            // 登记已保存：先落 registered 标记再清理，两步之间崩溃也不会把新版文件回退。
            // 标记失败不回滚也不报失败：文件与清单都已提交，恢复侧还能按清单 tag 兜底判定。
            let mut warning = installed.warning;
            if let Err(err) = mark_in_place_registered(&app_data) {
                let note = format!("更新完成，但收尾标记写入失败：{err}");
                if warning.is_empty() {
                    warning = note;
                } else {
                    warning.push('\n');
                    warning.push_str(&note);
                }
            }
            let used_by = crate::named_config_server_paths()
                .into_iter()
                .filter(|(_, path)| crate::path_key(path) == crate::path_key(&current_exe))
                .map(|(name, _)| name)
                .collect();
            ProgressSink::new(app.clone(), &resolved.id, &main.name, 1, 1).phase("done");
            // 覆盖已成功，备份删除失败只影响磁盘占用，不回退更新，但必须告知用户。
            if let Err(err) = remove_dir_all_if_exists(&backup) {
                let note = format!("更新完成，但旧文件备份清理失败，可稍后手动删除：{err}");
                if warning.is_empty() {
                    warning = note;
                } else {
                    warning.push('\n');
                    warning.push_str(&note);
                }
            }
            Ok(UpdateRuntimeResult {
                runtime: RuntimeView {
                    entry: updated,
                    exe_path: current_exe,
                    missing: false,
                    used_by,
                },
                warning,
            })
        })();
        match outcome {
            Ok(result) => {
                if let Some(temp) = staged_temp {
                    if let Err(err) = remove_dir_all_if_exists(&temp) {
                        // 更新已成功，临时目录清理失败只影响磁盘占用；保留日志让启动恢复重试删除。
                        eprintln!("更新后清理临时目录失败，保留日志供下次重试：{err}");
                        return Ok(result);
                    }
                }
                clear_install_journal(&app_data);
                Ok(result)
            }
            Err(err) => {
                if !preserve_scene {
                    // 临时目录清理失败时保留日志，交给启动恢复重试删除，与安装侧语义一致。
                    // staged_temp 为 None 说明失败发生在安装侧、本次没产生暂存目录，
                    // 安装侧可能已特意保留日志，这里不能替它清掉。
                    let cleaned = match staged_temp {
                        Some(temp) => remove_dir_all_if_exists(&temp).is_ok(),
                        None => false,
                    };
                    if cleaned {
                        clear_install_journal(&app_data);
                    }
                }
                Err(err)
            }
        }
    })
    .await
    .map_err(|err| runtime_update_error("failed", &err.to_string()))?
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
                current: false,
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
        let version = version.trim_end_matches('.');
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

fn safe_package_relative(path: &Path) -> bool {
    !path.is_absolute()
        && path
            .components()
            .all(|component| matches!(component, Component::Normal(_)))
}

fn collect_package_files(root: &Path) -> Result<Vec<PathBuf>, String> {
    fn visit(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) -> Result<(), String> {
        let entries = fs::read_dir(dir).map_err(|err| format!("读取安装包目录失败：{err}"))?;
        for entry in entries {
            let entry = entry.map_err(|err| format!("读取安装包目录失败：{err}"))?;
            let path = entry.path();
            let file_type = entry
                .file_type()
                .map_err(|err| format!("读取安装包文件类型失败：{err}"))?;
            if file_type.is_dir() {
                visit(root, &path, files)?;
            } else if file_type.is_file() {
                let relative = path
                    .strip_prefix(root)
                    .map_err(|err| format!("计算安装包文件路径失败：{err}"))?
                    .to_path_buf();
                if !safe_package_relative(&relative) {
                    return Err("安装包包含不安全的文件路径。".to_string());
                }
                files.push(relative);
            } else {
                return Err("安装包包含不支持的文件类型。".to_string());
            }
        }
        Ok(())
    }

    let mut files = Vec::new();
    visit(root, root, &mut files)?;
    files.sort();
    Ok(files)
}

/// 覆盖失败的结果：restored 表示目录是否已完整还原到覆盖前。
/// false 时旧文件备份仍在，现场必须保留（日志与临时目录都不能清），供启动恢复重试。
#[derive(Debug)]
pub(crate) struct OverlayFailure {
    pub error: String,
    pub restored: bool,
}

/// 将暂存包覆盖到现有运行时目录；被覆盖的旧文件按相对路径备份，其它用户文件不动。
/// 中途失败时立即按备份还原；无论还原成败都返回 OverlayFailure，不吞还原错误。
pub(crate) fn overlay_files(
    staging: &Path,
    root: &Path,
    backup: &Path,
) -> Result<Vec<PathBuf>, OverlayFailure> {
    let files = match collect_package_files(staging) {
        Ok(files) => files,
        Err(error) => {
            return Err(OverlayFailure {
                error,
                restored: true,
            })
        }
    };
    let result = (|| -> Result<(), String> {
        for relative in &files {
            let source = staging.join(relative);
            let target = root.join(relative);
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent).map_err(|err| format!("创建运行时目录失败：{err}"))?;
            }
            if target.exists() {
                if !target.is_file() {
                    return Err(format!("覆盖目标不是文件：{}", target.display()));
                }
                let saved = backup.join(relative);
                if let Some(parent) = saved.parent() {
                    fs::create_dir_all(parent).map_err(|err| format!("创建备份目录失败：{err}"))?;
                }
                let saved_tmp = saved.with_extension(format!(
                    "{}.tmp",
                    saved
                        .extension()
                        .and_then(|value| value.to_str())
                        .unwrap_or("")
                ));
                fs::copy(&target, &saved_tmp)
                    .map_err(|err| format!("备份旧运行时文件失败：{err}"))?;
                fs::rename(&saved_tmp, &saved)
                    .map_err(|err| format!("提交旧运行时文件备份失败：{err}"))?;
            }
            fs::copy(&source, &target).map_err(|err| format!("覆盖运行时文件失败：{err}"))?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        return Err(match undo_overlay(root, backup) {
            Ok(()) => OverlayFailure {
                error,
                restored: true,
            },
            Err(rollback_err) => OverlayFailure {
                error: format!("{error}；回滚失败：{rollback_err}"),
                restored: false,
            },
        });
    }
    Ok(files)
}

/// 撤销一次覆盖：只依据备份目录里实际存在的文件还原，可重复执行——
/// 崩溃恢复不依赖阶段标记或提交时的文件清单，避免把未备份的旧文件误当新增文件移走。
/// 包里新增的文件（旧版没有、无备份）留在目录里，与旧版共存不影响运行。
pub(crate) fn undo_overlay(root: &Path, backup: &Path) -> Result<(), String> {
    if !backup.exists() {
        return Ok(());
    }
    let files = collect_package_files(backup)?;
    for relative in files {
        let saved = backup.join(&relative);
        let target = root.join(&relative);
        if target.exists() {
            if !target.is_file() {
                return Err(format!("还原目标不是文件：{}", target.display()));
            }
            fs::remove_file(&target).map_err(|err| format!("移除新版运行时文件失败：{err}"))?;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|err| format!("恢复运行时目录失败：{err}"))?;
        }
        fs::rename(&saved, &target).map_err(|err| format!("恢复旧运行时文件失败：{err}"))?;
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

/// 原地更新的提交现场。backup_dir 必须位于 temp_dir 内（恢复时校验）；
/// registered 标记「文件已覆盖且登记已保存」，此后恢复只清理、绝不回退文件。
/// runtime_id / target_tag 用于兜底：save_store 成功后、registered 标记落盘前崩溃时，
/// 恢复靠「清单里该条目的 source.tag 已是目标 tag」识别登记已保存，避免把新版文件回退。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct InPlaceUpdateJournal {
    pub(crate) target_root: String,
    pub(crate) backup_dir: String,
    #[serde(default)]
    pub(crate) registered: bool,
    #[serde(default)]
    pub(crate) runtime_id: String,
    #[serde(default)]
    pub(crate) target_tag: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct InstallJournal {
    #[serde(default)]
    pid: u32,
    temp_dir: String,
    final_dir: Option<String>,
    #[serde(default)]
    in_place: Option<InPlaceUpdateJournal>,
}

fn install_journal_path(app_data: &Path) -> PathBuf {
    app_data.join("OhMyLlama").join("runtime-install.journal")
}

fn append_install_journal(app_data: &Path, journal: &InstallJournal) -> Result<(), String> {
    let path = install_journal_path(app_data);
    let parent = path
        .parent()
        .ok_or_else(|| "安装日志目录无效。".to_string())?;
    fs::create_dir_all(parent).map_err(|err| format!("创建安装日志目录失败：{err}"))?;
    let mut text =
        serde_json::to_vec(journal).map_err(|err| format!("序列化安装日志失败：{err}"))?;
    text.push(b'\n');
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
        .map_err(|err| format!("打开安装日志失败：{err}"))?;
    file.write_all(&text)
        .and_then(|_| file.sync_all())
        .map_err(|err| format!("写入安装日志失败：{err}"))?;
    Ok(())
}

fn write_install_journal(
    app_data: &Path,
    temp_dir: &Path,
    final_dir: Option<&Path>,
) -> Result<(), String> {
    append_install_journal(
        app_data,
        &InstallJournal {
            pid: std::process::id(),
            temp_dir: display_path(temp_dir),
            final_dir: final_dir.map(display_path),
            in_place: None,
        },
    )
}

/// 原地更新的提交日志。final_dir 留空：目标目录是用户既有目录，
/// 绝不能走普通安装恢复里「未登记目录删除」的分支。
pub(crate) fn write_in_place_update_journal(
    app_data: &Path,
    temp_dir: &Path,
    target_root: &Path,
    backup_dir: &Path,
    runtime_id: &str,
    target_tag: &str,
) -> Result<(), String> {
    append_install_journal(
        app_data,
        &InstallJournal {
            pid: std::process::id(),
            temp_dir: display_path(temp_dir),
            final_dir: None,
            in_place: Some(InPlaceUpdateJournal {
                target_root: display_path(target_root),
                backup_dir: display_path(backup_dir),
                registered: false,
                runtime_id: runtime_id.to_string(),
                target_tag: target_tag.to_string(),
            }),
        },
    )
}

/// 登记保存成功后立刻落盘 registered 标记，再允许清理备份与日志；
/// 两步之间崩溃时，恢复只清理不回退，避免「文件新、登记旧」被倒转。
pub(crate) fn mark_in_place_registered(app_data: &Path) -> Result<(), String> {
    let path = install_journal_path(app_data);
    let text = fs::read_to_string(&path).map_err(|err| format!("读取安装日志失败：{err}"))?;
    let mut journal = text
        .lines()
        .rev()
        .find_map(|line| serde_json::from_str::<InstallJournal>(line).ok())
        .ok_or_else(|| "安装日志缺失或损坏，无法标记登记完成。".to_string())?;
    let in_place = journal
        .in_place
        .as_mut()
        .ok_or_else(|| "安装日志不是原地更新日志。".to_string())?;
    in_place.registered = true;
    append_install_journal(app_data, &journal)
}

fn clear_install_journal(app_data: &Path) {
    let _ = fs::remove_file(install_journal_path(app_data));
}

fn install_journal_paths_are_safe(temp_dir: &Path, final_dir: Option<&Path>) -> bool {
    if !temp_dir.is_absolute() {
        return false;
    }
    let Some(temp_name) = temp_dir.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !temp_name.starts_with(".oh-my-llama-install-") {
        return false;
    }
    match final_dir {
        None => true,
        Some(final_dir) => {
            final_dir.is_absolute()
                && final_dir != temp_dir
                && final_dir.file_name().is_some()
                && final_dir.parent() == temp_dir.parent()
        }
    }
}

fn remove_dir_all_if_exists(path: &Path) -> Result<(), String> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(format!("删除 {} 失败：{err}", path.display())),
    }
}

fn cleanup_stale_install_dirs(parent: &Path) {
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        let Some(rest) = name.strip_prefix(".oh-my-llama-install-") else {
            continue;
        };
        let Some(pid) = rest
            .split('-')
            .next()
            .and_then(|value| value.parse::<u32>().ok())
        else {
            continue;
        };
        if pid != std::process::id() && !crate::is_process_running(Some(pid)) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}

/// 恢复一次被中断的原地更新：登记已保存（registered 标记，或清单里该条目的
/// source.tag 已是目标 tag——覆盖 save_store 成功后标记落盘前崩溃的窗口）只清理现场；
/// 否则按备份目录内容还原旧文件（幂等，可反复重试）。还原或清理失败时保留日志。
pub(crate) fn recover_in_place_update_journal(
    app_data: &Path,
    temp_dir: &Path,
    in_place: &InPlaceUpdateJournal,
) -> Result<(), String> {
    let target_root = PathBuf::from(&in_place.target_root);
    let backup_dir = PathBuf::from(&in_place.backup_dir);
    if !target_root.is_absolute() || !backup_dir.is_absolute() {
        return Err("原地更新日志目录无效。".to_string());
    }
    // backup_dir 的父目录必须是 temp_dir：日志被篡改时拒绝按任意路径搬文件。
    let backup_parent = backup_dir
        .parent()
        .ok_or_else(|| "原地更新日志备份目录无效。".to_string())?;
    if crate::path_key(&display_path(backup_parent)) != crate::path_key(&display_path(temp_dir)) {
        return Err("原地更新日志备份目录无效。".to_string());
    }
    let mut registered = in_place.registered;
    if !registered && !in_place.runtime_id.is_empty() && !in_place.target_tag.is_empty() {
        let runtime_path = store_path(app_data);
        let _guard = RUNTIME_STORE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let store = load_store_checked(&runtime_path)?;
        registered = store.runtimes.iter().any(|entry| {
            entry.id == in_place.runtime_id
                && entry
                    .source
                    .as_ref()
                    .is_some_and(|source| source.tag.eq_ignore_ascii_case(&in_place.target_tag))
        });
    }
    if !registered {
        undo_overlay(&target_root, &backup_dir)?;
    }
    remove_dir_all_if_exists(temp_dir)
}

/// 启动时修复上次进程被强制终止留下的安装现场：已登记目录保留，未登记目录删除。
pub(crate) fn recover_interrupted_install() {
    let Ok(app_data) = crate::resolve_app_data() else {
        return;
    };
    let journal_path = install_journal_path(&app_data);
    if let Ok(text) = fs::read_to_string(&journal_path) {
        let journal = text
            .lines()
            .rev()
            .find_map(|line| serde_json::from_str::<InstallJournal>(line).ok());
        if let Some(journal) = journal {
            if journal.pid != 0
                && journal.pid != std::process::id()
                && crate::is_process_running(Some(journal.pid))
            {
                return;
            }
            let temp_dir = PathBuf::from(journal.temp_dir);
            let final_dir = journal.final_dir.as_deref().map(PathBuf::from);
            if install_journal_paths_are_safe(&temp_dir, final_dir.as_deref()) {
                if let Some(in_place) = journal.in_place.as_ref() {
                    if let Err(err) =
                        recover_in_place_update_journal(&app_data, &temp_dir, in_place)
                    {
                        eprintln!("恢复更新现场失败，保留日志供下次重试：{err}");
                        return;
                    }
                    let _ = fs::remove_file(journal_path);
                } else {
                    let final_registered = if let Some(final_dir) = final_dir.as_ref() {
                        let path = store_path(&app_data);
                        let _guard = RUNTIME_STORE_LOCK
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        match load_store_checked(&path) {
                            Ok(store) => {
                                let final_key = crate::path_key(&display_path(final_dir));
                                store
                                    .runtimes
                                    .iter()
                                    .any(|entry| crate::path_key(&entry.root) == final_key)
                            }
                            Err(err) => {
                                eprintln!(
                                    "恢复安装现场时读取运行时清单失败，保留目录和日志：{err}"
                                );
                                return;
                            }
                        }
                    } else {
                        false
                    };
                    if let Err(err) = remove_dir_all_if_exists(&temp_dir) {
                        eprintln!("恢复安装现场失败，保留日志供下次重试：{err}");
                        return;
                    }
                    if let Some(final_dir) = final_dir {
                        if !final_registered {
                            if let Err(err) = remove_dir_all_if_exists(&final_dir) {
                                eprintln!("恢复安装现场失败，保留日志供下次重试：{err}");
                                return;
                            }
                        }
                    }
                    let _ = fs::remove_file(journal_path);
                }
            }
        } else {
            let _ = fs::remove_file(journal_path);
        }
    }
    if let Ok(root) = install_root() {
        cleanup_stale_install_dirs(&root);
    }
}

struct InstallControl<'a> {
    task_id: &'a str,
    cancel: &'a AtomicBool,
}

fn install_blocking(
    app: tauri::AppHandle,
    resolved: &ResolvedSource,
    tag: &str,
    asset_name: &str,
    parent_dir: &str,
    control: &InstallControl<'_>,
) -> Result<InstallRuntimeResult, String> {
    if parent_dir.trim().is_empty() {
        return Err("请选择安装位置。".to_string());
    }
    let parent = PathBuf::from(parent_dir.trim());
    if !parent.is_absolute() {
        return Err("安装位置必须使用绝对路径。".to_string());
    }
    fs::create_dir_all(&parent).map_err(|err| format!("创建安装目录失败：{err}"))?;
    let parent = fs::canonicalize(&parent).map_err(|err| format!("解析安装位置失败：{err}"))?;
    if !parent.is_dir() {
        return Err("安装位置不是目录。".to_string());
    }

    install_with_cancel(&app, resolved, tag, asset_name, &parent, control)
}

fn install_with_cancel(
    app: &tauri::AppHandle,
    resolved: &ResolvedSource,
    tag: &str,
    asset_name: &str,
    parent: &Path,
    control: &InstallControl<'_>,
) -> Result<InstallRuntimeResult, String> {
    // 安装时始终重新读取精确 tag，避免列表缓存中的 prerelease 标记过期导致通道登记错误。
    let release = fetch_release(&resolved.repo, tag)?;
    install_release_with_cancel(
        app,
        resolved,
        &release,
        asset_name,
        parent,
        control,
        InstallMode::Register,
    )
}

/// Register：解压后落盘为独立新目录并登记；StageOnly：只下载、解压、自检，
/// 包留在临时目录里供原地覆盖使用，不登记、不删临时目录（由调用方负责收尾）。
#[derive(Clone, Copy, PartialEq, Eq)]
enum InstallMode {
    Register,
    StageOnly,
}

fn install_release_with_cancel(
    app: &tauri::AppHandle,
    resolved: &ResolvedSource,
    release: &GhRelease,
    asset_name: &str,
    parent: &Path,
    control: &InstallControl<'_>,
    mode: InstallMode,
) -> Result<InstallRuntimeResult, String> {
    let cancel = control.cancel;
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
    let cudart = find_cudart_asset(release, &main).cloned();
    if let Some(ref extra) = cudart {
        verify_github_url(&resolved.repo, &extra.browser_download_url)?;
    }

    cleanup_stale_install_dirs(parent);
    let app_data =
        crate::resolve_app_data().map_err(|err| format!("定位应用数据目录失败：{err}"))?;
    let temp = parent.join(format!(
        ".oh-my-llama-install-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap_or(0)
    ));
    write_install_journal(&app_data, &temp, None)?;
    if let Err(err) = fs::create_dir_all(&temp) {
        clear_install_journal(&app_data);
        return Err(format!("创建临时目录失败：{err}"));
    }
    let outcome = install_into(
        app,
        resolved,
        release,
        &main,
        cudart.as_ref(),
        InstallDirs {
            temp: &temp,
            parent,
            mode,
        },
        control,
    );
    // StageOnly 成功时保留临时目录（包在里面），由调用方在覆盖提交后统一清理；
    // 失败仍立即清理，不留半成品。清理失败时保留日志，交给启动恢复重试删除。
    if (mode == InstallMode::Register || outcome.is_err())
        && remove_dir_all_if_exists(&temp).is_ok()
    {
        clear_install_journal(&app_data);
    }
    outcome
}

struct InstallDirs<'a> {
    temp: &'a Path,
    parent: &'a Path,
    mode: InstallMode,
}

fn install_into(
    app: &tauri::AppHandle,
    resolved: &ResolvedSource,
    release: &GhRelease,
    main: &GhAsset,
    cudart: Option<&GhAsset>,
    dirs: InstallDirs<'_>,
    control: &InstallControl<'_>,
) -> Result<InstallRuntimeResult, String> {
    let cancel = control.cancel;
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
    let staged_exe = package_root.join(&relative_exe);
    let probe = probe_version(&staged_exe);
    let self_check_passed = probe.ok;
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
    let mut name = format!("{} {}", resolved.name, release.tag_name);
    let label = asset_label(&main.name);
    if !label.is_empty() {
        name.push_str(" · ");
        name.push_str(&label);
    }
    if cancel.load(Ordering::Relaxed) {
        return Err("已取消安装。".to_string());
    }
    let register = dirs.mode == InstallMode::Register;
    if register {
        begin_runtime_install_commit(control.task_id)?;
        ProgressSink::new(app.clone(), &resolved.id, &main.name, steps, steps).phase("commit");
    }

    let final_dir = if register {
        unique_dir(dirs.parent, &safe_folder_name(&main.name))
    } else {
        package_root.to_path_buf()
    };
    let app_data = crate::resolve_app_data()?;
    if register {
        write_install_journal(&app_data, dirs.temp, Some(&final_dir))?;
        fs::rename(&package_root, &final_dir).map_err(|err| format!("移动安装目录失败：{err}"))?;
    }

    let outcome = (|| -> Result<InstallRuntimeResult, String> {
        let exe_path = final_dir.join(&relative_exe);
        let mut id = String::new();
        let mut pending_store = None;
        if register {
            let store_file = store_path(&app_data);
            let guard = RUNTIME_STORE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let store = load_store_checked(&store_file)?;
            id = unique_id(&name, &store.runtimes);
            pending_store = Some((store_file, guard, store));
        }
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
        if let Some((store_file, guard, mut store)) = pending_store {
            store.runtimes.push(entry.clone());
            save_store(&store_file, &store)?;
            drop(guard);
        }
        if register {
            let sink = ProgressSink::new(app.clone(), &resolved.id, &main.name, steps, steps);
            sink.phase("done");
        }
        Ok(InstallRuntimeResult {
            runtime: RuntimeView {
                entry,
                exe_path: display_path(&exe_path),
                missing: false,
                used_by: Vec::new(),
            },
            warning,
            self_check_passed,
            temp_dir: dirs.temp.to_path_buf(),
        })
    })();
    if outcome.is_err() {
        let _ = fs::remove_dir_all(&final_dir);
    }
    outcome
}
