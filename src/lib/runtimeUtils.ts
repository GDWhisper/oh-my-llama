// 运行时路径与展示格式化辅助函数：集中管理路径归一、有意义目录名推断与字节格式化，
// 避免 VersionsView / RuntimeDialog / SourceDialog / PathField / ControlPanel 各自重复实现。

const GENERIC_BUILD_DIRS = new Set([
  'bin',
  'release',
  'debug',
  'x64',
  'x86',
  'relwithdebinfo',
  'minsizerel',
  'build',
]);

// 与后端 runtimes.rs::path_key 同构：清理 \\?\ 前缀、统一 /、去掉 . 与重复/末尾斜杠、转小写。
export function pathKey(path: string): string {
  let s = path.trim().replace(/\\/g, '/');
  if (s.startsWith('//?/')) {
    s = s.slice(4);
    if (s.toLowerCase().startsWith('unc/')) {
      s = '//' + s.slice(4);
    }
  }
  const hasUncPrefix = s.startsWith('//');
  const parts = s.split('/').filter((seg) => seg !== '' && seg !== '.');
  let joined = parts.join('/');
  if (hasUncPrefix) {
    joined = '//' + joined;
  } else if (s.startsWith('/')) {
    joined = '/' + joined;
  }
  return joined.toLowerCase();
}

// 取文件或目录最后一段名称。
export function fileBaseName(path: string): string {
  const trimmed = path.trim().replace(/[\\/]+$/, '');
  if (!trimmed) return '';
  const parts = trimmed.split(/[\\/]/);
  return parts[parts.length - 1] || trimmed;
}

// 从目录路径推导有意义的构建名称：跳过 bin / Release / Debug / x64 等泛化子目录名。
export function meaningfulFolderName(path: string): string {
  const segments = path.trim().replace(/\\/g, '/').split('/').filter(Boolean);
  for (let i = segments.length - 1; i >= 0; i -= 1) {
    const seg = segments[i];
    if (/^[a-z]:$/i.test(seg)) break;
    if (!GENERIC_BUILD_DIRS.has(seg.toLowerCase())) {
      return seg;
    }
  }
  return segments[segments.length - 1] || 'llama.cpp';
}

// 将完整可执行文件路径拆出父目录；无目录分隔符或仅有盘符时返回空串。
export function parentDirOf(exePath: string): string {
  const normalized = exePath.trim().replace(/\\/g, '/');
  const slash = normalized.lastIndexOf('/');
  if (slash <= 0) return '';
  const dir = normalized.slice(0, slash);
  // Windows 盘符根（如 "C:"）补成 "C:/"，但仍视为根前缀；空串表示无父目录。
  return /^[a-z]:$/i.test(dir) ? `${dir}/` : dir;
}

export function formatBytes(bytes: number): string {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
  if (bytes >= 1024 ** 2) return `${Math.round(bytes / 1024 ** 2)} MB`;
  if (bytes >= 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  return `${Math.max(0, Math.round(bytes))} B`;
}

// 卡片上的构建号展示：纯数字构建号补 b 前缀（与 GitHub tag b12939 一致）；
// 已带 b/v 前缀或非数字（如旧登记误存的 1.1.0-dev）原样返回。
export function formatBuildLabel(build: string): string {
  const trimmed = build.trim();
  if (/^\d+$/.test(trimmed)) return `b${trimmed}`;
  return trimmed;
}
