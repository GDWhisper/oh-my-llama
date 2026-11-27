//! 运行时来源目录与 GitHub Release 下载安装（B 阶段）。
//!
//! 设计约束：
//! - 来源清单内置在二进制里，不引入远程清单（离线可用、无额外信任面）；
//! - 只允许下载该 release 的 `assets` 里列出的资产，且 URL 必须落在该仓库的
//!   `/releases/download/` 下：前端传资产名，不传 URL；
//! - 解压到用户选定父目录下的独立子目录，登记为 `managed` 条目；
//! - 解压失败 / 中断时清理临时目录，不留半成品。

use crate::runtimes::{
    display_path, install_root, load_store, probe_version, relative_to_root, save_store,
    scan_candidates, store_path, unique_id, RuntimeEntry, RuntimeSource, RuntimeView,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::Emitter;

const GITHUB_API: &str = "https://api.github.com";
const USER_AGENT: &str = "oh-my-llama";
const PROGRESS_EVENT: &str = "runtime-install://progress";
const MAX_RELEASES: usize = 6;
const CACHE_TTL: Duration = Duration::from_secs(600);

type ReleaseCache = HashMap<&'static str, (Instant, Vec<GhRelease>)>;

/// 同一会话内按来源缓存 release 列表：反复开关弹窗不重复请求 GitHub，
/// 也避开未登录 60 次/小时的限流。只活在内存里，不做磁盘缓存。
static RELEASE_CACHE: Mutex<Option<ReleaseCache>> = Mutex::new(None);

/// 当前安装的取消旗标。前端同一时间只允许一个安装，故全局单个即可。
static INSTALL_CANCEL: Mutex<Option<Arc<AtomicBool>>> = Mutex::new(None);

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
    /// 非空时只保留以这些后缀结尾的资产：ik 的发布有 160+ 个按 CPU 指令集
    /// 切分的包，全铺出来无法选择，这里只留通用 AVX2 / AVX512 与 CUDA 13.3。
    pub(crate) asset_allow: &'static [&'static str],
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
        asset_allow: &[],
    },
    SourceDef {
        info: SourceInfo {
            id: "beellama",
            name: "BeeLlama",
            repo: "Anbeeld/beellama.cpp",
            family: "BeeLlama",
            kind: "fork",
        },
        asset_allow: &[],
    },
    SourceDef {
        info: SourceInfo {
            id: "rocm",
            name: "llama.cpp ROCm",
            repo: "lemonade-sdk/llamacpp-rocm",
            family: "llama.cpp ROCm",
            kind: "fork",
        },
        asset_allow: &[],
    },
    SourceDef {
        info: SourceInfo {
            id: "ik",
            name: "ik_llama.cpp",
            repo: "Thireus/ik_llama.cpp",
            family: "ik_llama.cpp",
            kind: "fork",
        },
        asset_allow: &[
            "-bin-win-cpu-x64-avx2.zip",
            "-bin-win-cpu-x64-avx512.zip",
            "-bin-win-cuda-13.3-x64-x86_64_v3-avx2.zip",
        ],
    },
];

pub(crate) fn sources() -> &'static [SourceDef] {
    SOURCES
}

fn find_source(id: &str) -> Option<&'static SourceDef> {
    sources().iter().find(|def| def.info.id == id)
}

#[derive(Debug, Serialize)]
pub struct RuntimeSourcesView {
    pub sources: Vec<SourceInfo>,
    pub install_root: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AssetView {
    pub name: String,
    pub label: String,
    pub size: u64,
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

#[tauri::command]
pub fn list_runtime_sources() -> Result<RuntimeSourcesView, String> {
    let root = install_root()?;
    Ok(RuntimeSourcesView {
        sources: sources().iter().map(|def| def.info).collect(),
        install_root: display_path(&root),
    })
}

#[tauri::command]
pub async fn list_source_releases(source_id: String) -> Result<Vec<ReleaseView>, String> {
    let def = find_source(&source_id).ok_or_else(|| "未知的版本来源。".to_string())?;
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(releases) = cache_read(def.info.id) {
            return Ok::<_, String>(release_views(def, releases));
        }
        match fetch_releases(def.info.repo) {
            Ok(releases) => {
                cache_write(def.info.id, &releases);
                Ok(release_views(def, releases))
            }
            // 限流/断网时退回过期缓存：列表可能旧几分钟，但比直接拒绝可用。
            Err(err) => match cache_read_stale(def.info.id) {
                Some(releases) => Ok(release_views(def, releases)),
                None => Err(err),
            },
        }
    })
    .await
    .map_err(|err| format!("读取发布信息失败：{err}"))?
}

fn cache_read(source_id: &str) -> Option<Vec<GhRelease>> {
    let guard = RELEASE_CACHE.lock().ok()?;
    let map = guard.as_ref()?;
    let (at, releases) = map.get(source_id)?;
    if at.elapsed() > CACHE_TTL {
        return None;
    }
    Some(releases.clone())
}

fn cache_read_stale(source_id: &str) -> Option<Vec<GhRelease>> {
    let guard = RELEASE_CACHE.lock().ok()?;
    let map = guard.as_ref()?;
    map.get(source_id).map(|(_, releases)| releases.clone())
}

fn cache_write(source_id: &'static str, releases: &[GhRelease]) {
    let Ok(mut guard) = RELEASE_CACHE.lock() else {
        return;
    };
    let map = guard.get_or_insert_with(HashMap::new);
    map.insert(source_id, (Instant::now(), releases.to_vec()));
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
    source_id: String,
    tag: String,
    asset_name: String,
    parent_dir: String,
) -> Result<RuntimeView, String> {
    let def = find_source(&source_id).ok_or_else(|| "未知的版本来源。".to_string())?;
    // 旗标在进入阻塞线程前注册：用户点开下载立刻取消也不会漏掉。
    let cancel = Arc::new(AtomicBool::new(false));
    if let Ok(mut guard) = INSTALL_CANCEL.lock() {
        *guard = Some(cancel.clone());
    }
    let joined = tauri::async_runtime::spawn_blocking(move || {
        install_blocking(app, def, &tag, &asset_name, &parent_dir, &cancel)
    })
    .await;
    if let Ok(mut guard) = INSTALL_CANCEL.lock() {
        *guard = None;
    }
    joined.map_err(|err| format!("安装失败：{err}"))?
}

/// reqwest 的 rustls-no-provider 要求进程级 CryptoProvider；updater 只在检查更新时
/// 安装，下载运行时可能早于它。幂等安装 ring provider，重复调用无副作用。
fn ensure_tls_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

/// 与自动更新共用同一个代理设置：GitHub 在部分网络下必须走代理，
/// 让用户在设置里填一次即可，不额外加一套下载代理配置。
fn with_proxy(
    builder: reqwest::blocking::ClientBuilder,
) -> Result<reqwest::blocking::ClientBuilder, String> {
    let Ok(app_data) = crate::resolve_app_data() else {
        return Ok(builder);
    };
    let proxy = crate::load_settings(&app_data).update_proxy;
    let proxy = proxy.trim();
    if proxy.is_empty() {
        return Ok(builder);
    }
    let proxy = reqwest::Proxy::all(proxy).map_err(|err| format!("代理地址无效：{err}"))?;
    Ok(builder.proxy(proxy))
}

fn api_client() -> Result<reqwest::blocking::Client, String> {
    ensure_tls_provider();
    with_proxy(reqwest::blocking::Client::builder())?
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .timeout(Duration::from_secs(45))
        .build()
        .map_err(|err| format!("初始化网络客户端失败：{err}"))
}

fn download_client() -> Result<reqwest::blocking::Client, String> {
    ensure_tls_provider();
    // 下载不设总超时：大包可能跑几分钟，只限制连接阶段。
    with_proxy(reqwest::blocking::Client::builder())?
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(15))
        .build()
        .map_err(|err| format!("初始化下载客户端失败：{err}"))
}

fn get_json<T: serde::de::DeserializeOwned>(url: &str) -> Result<T, String> {
    let client = api_client()?;
    let response = client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .map_err(|err| format!("连接 GitHub 失败：{err}"))?;
    let status = response.status();
    if status == reqwest::StatusCode::FORBIDDEN || status == reqwest::StatusCode::TOO_MANY_REQUESTS
    {
        return Err("GitHub API 请求受限（可能触发限流），请稍后再试。".to_string());
    }
    if !status.is_success() {
        return Err(format!("GitHub 返回 HTTP {status}。"));
    }
    let text = response
        .text()
        .map_err(|err| format!("读取 GitHub 响应失败：{err}"))?;
    serde_json::from_str(&text).map_err(|err| format!("解析 GitHub 响应失败：{err}"))
}

fn fetch_releases(repo: &str) -> Result<Vec<GhRelease>, String> {
    let url = format!("{GITHUB_API}/repos/{repo}/releases?per_page={MAX_RELEASES}");
    get_json(&url)
}

fn fetch_release(repo: &str, tag: &str) -> Result<GhRelease, String> {
    if tag.is_empty()
        || !tag
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '.' | '_' | '-'))
    {
        return Err("版本标签包含非法字符。".to_string());
    }
    let url = format!("{GITHUB_API}/repos/{repo}/releases/tags/{tag}");
    get_json(&url)
}

fn release_views(def: &SourceDef, releases: Vec<GhRelease>) -> Vec<ReleaseView> {
    let mut views = Vec::new();
    for release in releases {
        if release.draft {
            continue;
        }
        let mut assets: Vec<AssetView> = release
            .assets
            .iter()
            .filter(|asset| asset_allowed(def, &asset.name) && asset_matches_platform(&asset.name))
            .map(|asset| AssetView {
                name: asset.name.clone(),
                label: asset_label(&asset.name),
                size: asset.size,
                url: asset.browser_download_url.clone(),
                backend: asset_backend(&asset.name),
                recommended: is_recommended_asset(&asset.name),
            })
            .collect();
        if assets.is_empty() {
            continue;
        }
        assets.sort_by(|a, b| {
            asset_rank(&a.name)
                .cmp(&asset_rank(&b.name))
                .then_with(|| a.name.cmp(&b.name))
        });
        views.push(ReleaseView {
            tag: release.tag_name,
            name: release.name.unwrap_or_default(),
            published_at: release.published_at.unwrap_or_default(),
            prerelease: release.prerelease,
            assets,
        });
        if views.len() >= MAX_RELEASES {
            break;
        }
    }
    views
}

fn asset_allowed(def: &SourceDef, name: &str) -> bool {
    def.asset_allow.is_empty() || def.asset_allow.iter().any(|suffix| name.ends_with(suffix))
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
    if cfg!(target_os = "windows") && !lower.contains("win") {
        return false;
    }
    if cfg!(target_os = "linux") && !(lower.contains("ubuntu") || lower.contains("linux")) {
        return false;
    }
    if cfg!(target_os = "macos") && !lower.contains("macos") {
        return false;
    }
    let asset_arm = lower.contains("arm64") || lower.contains("aarch64");
    asset_arm == cfg!(target_arch = "aarch64")
}

fn is_recommended_asset(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("cpu") && !lower.contains("arm64") && !lower.contains("aarch64")
}

fn asset_rank(name: &str) -> u8 {
    let lower = name.to_ascii_lowercase();
    if lower.contains("cpu") {
        0
    } else if lower.contains("vulkan") {
        1
    } else if lower.contains("cuda") {
        2
    } else if lower.contains("rocm") || lower.contains("hip") {
        3
    } else if lower.contains("sycl") {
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
    let mut label = if backend.is_empty() {
        "通用".to_string()
    } else {
        backend
    };
    if !extras.is_empty() {
        label.push_str(" · ");
        label.push_str(&extras.join(" · "));
    }
    label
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
        suffix == main_suffix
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
    if url.starts_with(&expected) {
        Ok(())
    } else {
        Err("下载地址不属于该来源的 GitHub Release。".to_string())
    }
}

fn download_to(
    client: &reqwest::blocking::Client,
    url: &str,
    dest: &Path,
    cancel: &AtomicBool,
    on_progress: &mut dyn FnMut(u64, u64),
) -> Result<(), String> {
    let mut response = client
        .get(url)
        .send()
        .map_err(|err| format!("下载失败：{err}"))?;
    if !response.status().is_success() {
        return Err(format!("下载失败（HTTP {}）。", response.status()));
    }
    let total = response.content_length().unwrap_or(0);
    let mut file = fs::File::create(dest).map_err(|err| format!("创建下载文件失败：{err}"))?;
    let mut buffer = [0u8; 64 * 1024];
    let mut received = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err("已取消安装。".to_string());
        }
        let read = response
            .read(&mut buffer)
            .map_err(|err| format!("下载中断：{err}"))?;
        if read == 0 {
            break;
        }
        file.write_all(&buffer[..read])
            .map_err(|err| format!("写入下载文件失败：{err}"))?;
        received += read as u64;
        on_progress(received, total);
    }
    file.flush()
        .map_err(|err| format!("写入下载文件失败：{err}"))?;
    Ok(())
}

fn extract_zip(zip_path: &Path, dest: &Path) -> Result<(), String> {
    let file = fs::File::open(zip_path).map_err(|err| format!("打开压缩包失败：{err}"))?;
    let mut archive = zip::ZipArchive::new(file).map_err(|err| format!("无法读取压缩包：{err}"))?;
    for index in 0..archive.len() {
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
        if let Some(parent) = out.parent() {
            fs::create_dir_all(parent).map_err(|err| format!("创建目录失败：{err}"))?;
        }
        let mut target = fs::File::create(&out).map_err(|err| format!("创建文件失败：{err}"))?;
        std::io::copy(&mut entry, &mut target).map_err(|err| format!("解压文件失败：{err}"))?;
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

/// 压缩包里可能多一层以 build 命名的目录；先看根，再向下找两层。
fn find_server_exe(root: &Path) -> Option<PathBuf> {
    if let Some(hit) = scan_candidates(root).into_iter().next() {
        return Some(hit);
    }
    let level_one = subdirs(root);
    for dir in &level_one {
        if let Some(hit) = scan_candidates(dir).into_iter().next() {
            return Some(hit);
        }
    }
    for dir in &level_one {
        for sub in subdirs(dir) {
            if let Some(hit) = scan_candidates(&sub).into_iter().next() {
                return Some(hit);
            }
        }
    }
    None
}

struct ProgressSink {
    app: tauri::AppHandle,
    source_id: String,
    asset: String,
    last: Instant,
}

impl ProgressSink {
    fn new(app: tauri::AppHandle, source_id: &str, asset: &str) -> Self {
        Self {
            app,
            source_id: source_id.to_string(),
            asset: asset.to_string(),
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
            },
        );
    }
}

fn install_blocking(
    app: tauri::AppHandle,
    def: &'static SourceDef,
    tag: &str,
    asset_name: &str,
    parent_dir: &str,
    cancel: &AtomicBool,
) -> Result<RuntimeView, String> {
    if parent_dir.trim().is_empty() {
        return Err("请选择安装位置。".to_string());
    }
    let parent = PathBuf::from(parent_dir.trim());
    fs::create_dir_all(&parent).map_err(|err| format!("创建安装目录失败：{err}"))?;
    if !parent.is_dir() {
        return Err("安装位置不是目录。".to_string());
    }

    install_with_cancel(&app, def, tag, asset_name, &parent, cancel)
}

fn install_with_cancel(
    app: &tauri::AppHandle,
    def: &'static SourceDef,
    tag: &str,
    asset_name: &str,
    parent: &Path,
    cancel: &AtomicBool,
) -> Result<RuntimeView, String> {
    let release = match cache_read(def.info.id)
        .and_then(|releases| releases.into_iter().find(|release| release.tag_name == tag))
    {
        Some(release) => release,
        None => fetch_release(def.info.repo, tag)?,
    };
    if cancel.load(Ordering::Relaxed) {
        return Err("已取消安装。".to_string());
    }
    let main = release
        .assets
        .iter()
        .find(|asset| asset.name == asset_name)
        .cloned()
        .ok_or_else(|| "该版本不包含所选安装包。".to_string())?;
    if !asset_allowed(def, &main.name) || !asset_matches_platform(&main.name) {
        return Err("所选安装包不适用于当前平台。".to_string());
    }
    verify_github_url(def.info.repo, &main.browser_download_url)?;
    let cudart = find_cudart_asset(&release, &main).cloned();

    let temp = parent.join(format!(
        ".oh-my-llama-install-{}",
        chrono::Utc::now().timestamp_millis()
    ));
    fs::create_dir_all(&temp).map_err(|err| format!("创建临时目录失败：{err}"))?;
    let outcome = install_into(
        app,
        def,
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
    def: &'static SourceDef,
    release: &GhRelease,
    main: &GhAsset,
    cudart: Option<&GhAsset>,
    dirs: InstallDirs<'_>,
    cancel: &AtomicBool,
) -> Result<RuntimeView, String> {
    if cancel.load(Ordering::Relaxed) {
        return Err("已取消安装。".to_string());
    }
    let extract = dirs.temp.join("extract");
    fs::create_dir_all(&extract).map_err(|err| format!("创建解压目录失败：{err}"))?;
    let client = download_client()?;

    let main_zip = dirs.temp.join("main.zip");
    let mut sink = ProgressSink::new(app.clone(), def.info.id, &main.name);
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
    extract_zip(&main_zip, &extract)?;

    let exe = find_server_exe(&extract).ok_or_else(|| {
        "压缩包中未找到 llama-serve / llama-server；可先解压，再用「登记本地版本」指定启动程序。"
            .to_string()
    })?;
    let exe_root = exe
        .parent()
        .ok_or_else(|| "无法确定启动程序所在目录。".to_string())?
        .to_path_buf();

    if let Some(extra) = cudart {
        let cudart_zip = dirs.temp.join("cudart.zip");
        let mut sink = ProgressSink::new(app.clone(), def.info.id, &extra.name);
        download_to(
            &client,
            &extra.browser_download_url,
            &cudart_zip,
            cancel,
            &mut |received, total| sink.emit(received, total),
        )?;
        sink.phase("extract");
        // DLL 必须与 exe 同级：先解到临时目录，再拍平复制——不同来源的 cudart zip
        // 可能多包一层目录，直接解到 exe 旁边会让 DLL 找不到。
        let cudart_dir = dirs.temp.join("cudart");
        fs::create_dir_all(&cudart_dir)
            .map_err(|err| format!("创建 CUDA 运行时目录失败：{err}"))?;
        extract_zip(&cudart_zip, &cudart_dir)?;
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

    let outcome = (|| -> Result<RuntimeView, String> {
        let exe_path = final_dir.join(&relative_exe);
        let probe = probe_version(&exe_path);
        let backend = asset_backend(&main.name);

        let app_data = crate::resolve_app_data()?;
        let store_file = store_path(&app_data);
        let mut store = load_store(&store_file);
        let mut name = format!("{} {}", def.info.name, release.tag_name);
        let label = asset_label(&main.name);
        if !label.is_empty() {
            name.push_str(" · ");
            name.push_str(&label);
        }
        let id = unique_id(&name, &store.runtimes);
        let entry = RuntimeEntry {
            id,
            name,
            family: def.info.family.to_string(),
            kind: def.info.kind.to_string(),
            root: display_path(&final_dir),
            exe: relative_to_root(&final_dir, &exe_path),
            managed: true,
            build: probe.build,
            version_line: probe.version_line,
            commit: probe.commit,
            backend,
            source: Some(RuntimeSource {
                kind: "github".to_string(),
                repo: def.info.repo.to_string(),
                tag: release.tag_name.clone(),
                url: main.browser_download_url.clone(),
            }),
            added_at: chrono::Utc::now().timestamp(),
        };
        store.runtimes.push(entry.clone());
        save_store(&store_file, &store)?;
        let sink = ProgressSink::new(app.clone(), def.info.id, &main.name);
        sink.phase("done");
        Ok(RuntimeView {
            entry,
            exe_path: display_path(&exe_path),
            missing: false,
            used_by: Vec::new(),
        })
    })();
    if outcome.is_err() {
        let _ = fs::remove_dir_all(&final_dir);
    }
    outcome
}
