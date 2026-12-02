import { useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { openUrl } from '@tauri-apps/plugin-opener';
import { useI18n, type MessageKey } from '../i18n';
import { listenGuarded } from '../lib/listenGuarded';
import { fileBaseName, formatBytes } from '../lib/runtimeUtils';
import { Button } from './Button';
import { GithubAuthPanel } from './GithubAuthPanel';
import { KindBadge } from './KindBadge';
import type { ToastTone } from './Toast';
import type {
  InstallRuntimeResult,
  RuntimeInstallProgress,
  RuntimeSourcesView,
  RuntimeView,
  SourceAsset,
  SourceRelease,
} from '../types';

export interface SourceDialogTarget {
  repo: string;
  tag?: string;
}

interface Props {
  open: boolean;
  runtimes: RuntimeView[];
  initialTarget?: SourceDialogTarget | null;
  onClose: () => void;
  onInstalled: () => void;
  onPickExisting: () => void;
  showToast: (message: string, tone?: ToastTone) => void;
}

type BackendGroup = 'CUDA' | 'Vulkan' | 'ROCm' | 'SYCL' | 'CPU' | 'Other';

const DEFAULT_GROUP_ORDER: BackendGroup[] = ['CUDA', 'Vulkan', 'ROCm', 'SYCL', 'CPU', 'Other'];

const SOURCE_NOTES: Record<string, MessageKey> = {
  official: 'source.note.official',
  beellama: 'source.note.beellama',
  rocm: 'source.note.rocm',
  ik: 'source.note.ik',
};

function formatDate(value: string): string {
  return value ? value.slice(0, 10) : '';
}

function classifyBackendGroup(backend: string): BackendGroup {
  const b = backend.trim().toLowerCase();
  if (b.includes('cuda')) return 'CUDA';
  if (b.includes('vulkan')) return 'Vulkan';
  if (b.includes('rocm') || b.includes('hip')) return 'ROCm';
  if (b.includes('sycl')) return 'SYCL';
  if (b.includes('cpu')) return 'CPU';
  return 'Other';
}

function assetStem(name: string): string {
  return name.replace(/\.(zip|tar\.gz|tgz|tar\.xz|7z)$/i, '');
}

// 匹配安装目录名：精确匹配安装包 stem 或 unique_dir 追加的数字后缀（-2、-3…），
// 避免用 substring includes 把 `...-cpu-x64` 误判成 `...-cpu-x64-avx2` 已安装。
function matchesAssetFolder(folder: string, stem: string): boolean {
  const lower = folder.toLowerCase();
  const cleanStem = stem.toLowerCase();
  if (!cleanStem) return false;
  if (lower === cleanStem) return true;
  if (!lower.startsWith(`${cleanStem}-`)) return false;
  return /^\d+$/.test(lower.slice(cleanStem.length + 1));
}

function pickDefaultAsset(assets: SourceAsset[]): string {
  return assets.find((asset) => asset.recommended)?.name ?? assets[0]?.name ?? '';
}

function normalizeRepoSlug(raw: string): string {
  const clean = raw
    .trim()
    .replace(/^https?:\/\/(www\.)?github\.com\//i, '')
    .replace(/^(www\.)?github\.com\//i, '')
    .split(/[?#]/)[0]
    .replace(/^\/+|\/+$/g, '');
  const parts = clean.split('/').filter(Boolean);
  if (parts.length < 2) return '';
  return `${parts[0]}/${parts[1].replace(/\.git$/i, '')}`;
}

/**
 * 从内置来源或任意自定义 GitHub 仓库下载 llama.cpp / fork：
 * 展示本机 GPU 推荐后端、按后端分组展示安装包、透出两步透明进度（含 cudart），
 * 并在失败时区分拉取失败与安装失败精准重试。
 */
export function SourceDialog({
  open,
  runtimes,
  initialTarget = null,
  onClose,
  onInstalled,
  onPickExisting,
  showToast,
}: Props) {
  const { t } = useI18n();
  const [view, setView] = useState<RuntimeSourcesView | null>(null);
  const [sourceId, setSourceId] = useState('');
  const [customRepoInput, setCustomRepoInput] = useState('');
  const [activeCustomRepo, setActiveCustomRepo] = useState('');
  const [releases, setReleases] = useState<SourceRelease[]>([]);
  const [tag, setTag] = useState('');
  const [assetName, setAssetName] = useState('');
  const [parentDir, setParentDir] = useState('');
  const [loadingSources, setLoadingSources] = useState(false);
  const [loadingReleases, setLoadingReleases] = useState(false);
  const [installing, setInstalling] = useState(false);
  const [cancelling, setCancelling] = useState(false);
  const [progress, setProgress] = useState<RuntimeInstallProgress | null>(null);
  const [error, setError] = useState('');
  const [errorKind, setErrorKind] = useState<'sources' | 'releases' | 'install' | null>(null);
  const [reload, setReload] = useState(0);
  const [sourcesReload, setSourcesReload] = useState(0);
  const preferredTagRef = useRef('');
  const preferredRepoRef = useRef('');

  // 每次打开重置：来源列表、选择与进度都不跨会话保留（若传入 initialTarget 则自动定位）。
  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    setView(null);
    setSourceId('');
    setCustomRepoInput(initialTarget?.repo ?? '');
    setActiveCustomRepo('');
    preferredTagRef.current = initialTarget?.tag ?? '';
    preferredRepoRef.current = normalizeRepoSlug(initialTarget?.repo ?? '');
    setReleases([]);
    setTag('');
    setAssetName('');
    setParentDir('');
    setInstalling(false);
    setCancelling(false);
    setProgress(null);
    setError('');
    setErrorKind(null);
    setLoadingSources(true);
    invoke<RuntimeSourcesView>('list_runtime_sources')
      .then((result) => {
        if (cancelled) return;
        setView(result);
        setParentDir(result.install_root);
        const targetRepo = initialTarget?.repo?.trim() ?? '';
        if (targetRepo) {
          const normalized = normalizeRepoSlug(targetRepo) || targetRepo;
          const matched = result.sources.find(
            (s) => s.repo.toLowerCase() === normalized.toLowerCase(),
          );
          if (matched) {
            setSourceId(matched.id);
          } else {
            setSourceId('custom');
            setCustomRepoInput(normalized);
            setActiveCustomRepo(normalized);
          }
        } else {
          setSourceId(result.sources[0]?.id ?? '');
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setError(String(err));
          setErrorKind('sources');
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingSources(false);
      });
    return () => {
      cancelled = true;
    };
  }, [open, initialTarget, sourcesReload]);

  // 来源切换 → 拉最近 release；优先选中推荐安装包。
  useEffect(() => {
    if (!open || !sourceId) return;
    if (sourceId === 'custom' && !activeCustomRepo.trim()) {
      setLoadingReleases(false);
      setReleases([]);
      setTag('');
      setAssetName('');
      setError('');
      setErrorKind(null);
      return;
    }
    let cancelled = false;
    setLoadingReleases(true);
    setReleases([]);
    setTag('');
    setAssetName('');
    setError('');
    setErrorKind(null);
    const currentRepo =
      sourceId === 'custom'
        ? normalizeRepoSlug(activeCustomRepo)
        : (view?.sources.find((source) => source.id === sourceId)?.repo ?? '');
    let preferred = preferredTagRef.current.trim();
    const preferredRepo = preferredRepoRef.current.trim();
    if (
      preferred &&
      preferredRepo &&
      currentRepo &&
      preferredRepo.toLowerCase() !== currentRepo.toLowerCase()
    ) {
      preferredTagRef.current = '';
      preferredRepoRef.current = '';
      preferred = '';
    }
    const params =
      sourceId === 'custom'
        ? { sourceId: null, repo: activeCustomRepo.trim(), tag: preferred || null }
        : { sourceId, repo: null, tag: preferred || null };
    invoke<SourceRelease[]>('list_source_releases', params)
      .then((list) => {
        if (cancelled) return;
        setReleases(list);
        const picked = preferred ? list.find((item) => item.tag === preferred) : list[0];
        if (picked) {
          if (preferred) {
            preferredTagRef.current = '';
            preferredRepoRef.current = '';
          }
          setTag(picked.tag);
          setAssetName(pickDefaultAsset(picked.assets));
        } else if (preferred) {
          setError(t('source.targetReleaseNotFound', { tag: preferred }));
          setErrorKind('releases');
        }
      })
      .catch((err) => {
        if (!cancelled) {
          setError(String(err));
          setErrorKind('releases');
        }
      })
      .finally(() => {
        if (!cancelled) setLoadingReleases(false);
      });
    return () => {
      cancelled = true;
    };
  }, [open, sourceId, activeCustomRepo, view, reload, t]);

  // 安装进度：StrictMode 双挂载用 listenGuarded，避免残留监听。
  useEffect(() => {
    if (!open) return;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    listenGuarded<RuntimeInstallProgress>(
      'runtime-install://progress',
      (payload) => setProgress(payload),
      () => disposed,
    ).then((stop) => {
      if (stop) unlisten = stop;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !installing) onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, installing, onClose]);

  const currentSource = useMemo(
    () => view?.sources.find((s) => s.id === sourceId) ?? null,
    [view, sourceId],
  );

  const selectedRelease = useMemo(
    () => releases.find((release) => release.tag === tag) ?? null,
    [releases, tag],
  );

  const selectedAsset = useMemo(
    () => selectedRelease?.assets.find((asset) => asset.name === assetName) ?? null,
    [selectedRelease, assetName],
  );

  // 按计算后端分组：本机推荐后端排在最前，其余依 CUDA / Vulkan / ROCm / SYCL / CPU / Other。
  const groupedAssets = useMemo(() => {
    const assets = selectedRelease?.assets ?? [];
    const buckets = new Map<BackendGroup, SourceAsset[]>();
    for (const asset of assets) {
      const group = classifyBackendGroup(asset.backend);
      const list = buckets.get(group) ?? [];
      list.push(asset);
      buckets.set(group, list);
    }
    const recommendedGroups = (view?.recommended_backends ?? []).map((b) =>
      classifyBackendGroup(b),
    );
    const orderedKeys: BackendGroup[] = [
      ...recommendedGroups.filter((g, i) => recommendedGroups.indexOf(g) === i),
      ...DEFAULT_GROUP_ORDER.filter((g) => !recommendedGroups.includes(g)),
    ];
    return orderedKeys
      .filter((key) => (buckets.get(key)?.length ?? 0) > 0)
      .map((key) => ({
        group: key,
        label: key === 'Other' ? t('source.group.other') : key,
        assets: buckets.get(key) ?? [],
      }));
  }, [selectedRelease, view, t]);

  if (!open) return null;

  const isCustomSource = sourceId === 'custom';
  const activeRepoSlug =
    currentSource?.repo ?? (isCustomSource ? normalizeRepoSlug(activeCustomRepo) : '');

  const isAssetInstalled = (asset: SourceAsset): boolean => {
    if (!activeRepoSlug || !selectedRelease) return false;
    const stem = assetStem(asset.name);
    return runtimes.some(
      (rt) =>
        rt.source?.repo?.toLowerCase() === activeRepoSlug.toLowerCase() &&
        rt.source?.tag === selectedRelease.tag &&
        (rt.source?.url === asset.url || matchesAssetFolder(fileBaseName(rt.root), stem)),
    );
  };

  const percent =
    progress && progress.total > 0 ? Math.min(100, (progress.received / progress.total) * 100) : 0;
  const barClass =
    progress?.phase === 'download' && progress.total > 0
      ? 'progress-bar'
      : 'progress-bar progress-bar--indeterminate';
  const stepPrefix =
    progress && progress.steps > 1
      ? `${t('source.stepPrefix', { step: progress.step, steps: progress.steps })} · `
      : '';
  const phaseLabel =
    progress?.phase === 'extract'
      ? `${stepPrefix}${t('source.phase.extract')}`
      : progress?.phase === 'download'
        ? progress.total > 0
          ? `${stepPrefix}${t('source.phase.download')} ${percent.toFixed(0)}%`
          : `${stepPrefix}${t('source.phase.preparing')}`
        : t('source.preparing');

  const changeRelease = (next: string) => {
    setTag(next);
    const release = releases.find((item) => item.tag === next);
    setAssetName(release ? pickDefaultAsset(release.assets) : '');
    if (errorKind === 'install') {
      setError('');
      setErrorKind(null);
    }
  };

  const pickDir = async () => {
    const picked = await openDialog({
      directory: true,
      multiple: false,
      defaultPath: parentDir || undefined,
    });
    if (typeof picked === 'string') setParentDir(picked);
  };

  const close = () => {
    if (installing) return;
    onClose();
  };

  const loadCustomRepo = () => {
    const trimmed = customRepoInput.trim();
    if (!trimmed) {
      setError(t('source.needCustomRepo'));
      setErrorKind('releases');
      return;
    }
    if (trimmed === activeCustomRepo) {
      setReload((value) => value + 1);
    } else {
      setActiveCustomRepo(trimmed);
    }
  };

  const install = async () => {
    if (!sourceId || !tag || !assetName || !parentDir) return;
    if (isCustomSource && !activeCustomRepo.trim()) return;
    setInstalling(true);
    setCancelling(false);
    setProgress(null);
    setError('');
    setErrorKind(null);
    try {
      const result = await invoke<InstallRuntimeResult>('install_runtime', {
        sourceId: isCustomSource ? null : sourceId,
        repo: isCustomSource ? activeCustomRepo.trim() : null,
        tag,
        assetName,
        parentDir,
      });
      if (result.warning) {
        showToast(
          t('versions.downloadedWithWarning', {
            name: result.runtime.name,
            warning: result.warning,
          }),
          'info',
        );
      } else {
        showToast(t('versions.downloaded', { name: result.runtime.name }), 'success');
      }
      onInstalled();
      onClose();
    } catch (err) {
      setError(String(err));
      setErrorKind('install');
    } finally {
      setInstalling(false);
      setCancelling(false);
    }
  };

  const cancelInstall = async () => {
    setCancelling(true);
    try {
      await invoke('cancel_runtime_install');
    } catch (err) {
      setError(String(err));
      setErrorKind('install');
      setCancelling(false);
    }
  };

  const handleRetry = () => {
    if (errorKind === 'install') {
      void install();
    } else if (errorKind === 'sources') {
      setSourcesReload((value) => value + 1);
    } else {
      setReload((value) => value + 1);
    }
  };

  const releaseUrl =
    activeRepoSlug && selectedRelease
      ? `https://github.com/${activeRepoSlug}/releases/tag/${encodeURIComponent(selectedRelease.tag)}`
      : '';
  const showCudaNote =
    !!selectedAsset &&
    (selectedAsset.extra_size > 0 ||
      selectedAsset.backend.toLowerCase().includes('cuda') ||
      selectedAsset.name.toLowerCase().includes('cuda'));

  return (
    <div className="modal-overlay" onClick={close}>
      <div
        className="modal source-modal"
        role="dialog"
        aria-modal="true"
        aria-label={t('source.title')}
        onClick={(event) => event.stopPropagation()}
      >
        <div className="modal-title">
          {t('source.title')}
          <button
            type="button"
            className="modal-close"
            aria-label={t('common.close')}
            disabled={installing}
            onClick={close}
          >
            <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
              <path
                d="M4 4l8 8M12 4l-8 8"
                stroke="currentColor"
                strokeWidth="1.5"
                strokeLinecap="round"
                fill="none"
              />
            </svg>
          </button>
        </div>

        <div className="modal-body source-form">
          <p className="modal-hint">{t('source.hint')}</p>

          {loadingSources && <div className="runtime-note">{t('source.loadingSources')}</div>}

          {view && (view.gpu_summary || view.recommended_backends.length > 0) && (
            <div className="source-gpu-banner">
              <div className="source-gpu-head">
                <span>
                  {t('source.gpuDetected', {
                    gpu: view.gpu_summary || t('source.gpuUnknown'),
                  })}
                </span>
                {view.recommended_backends.length > 0 && (
                  <span className="source-gpu-rec">
                    {t('source.gpuRecommend', {
                      backends: view.recommended_backends.join(' / '),
                    })}
                  </span>
                )}
              </div>
              <div className="source-gpu-guide">{t('source.backendGuide')}</div>
            </div>
          )}

          {view && view.sources.length > 0 && (
            <div className="source-section">
              <div className="source-section-label">{t('source.label')}</div>
              <div className="source-list">
                {view.sources.map((source) => (
                  <button
                    key={source.id}
                    type="button"
                    className={`source-card${source.id === sourceId ? ' active' : ''}`}
                    disabled={installing}
                    onClick={() => setSourceId(source.id)}
                  >
                    <span className="source-card-head">
                      <span className="source-card-name">{source.name}</span>
                      <KindBadge kind={source.kind} />
                    </span>
                    <span className="source-card-repo">{source.repo}</span>
                    <span className="source-card-note">
                      {t(SOURCE_NOTES[source.id] ?? 'source.note.official')}
                    </span>
                  </button>
                ))}
                <button
                  type="button"
                  className={`source-card source-card--custom${isCustomSource ? ' active' : ''}`}
                  disabled={installing}
                  onClick={() => setSourceId('custom')}
                >
                  <span className="source-card-head">
                    <span className="source-card-name">{t('source.customName')}</span>
                    <KindBadge kind="fork" />
                  </span>
                  <span className="source-card-repo">{t('source.customRepoLabel')}</span>
                  <span className="source-card-note">{t('source.customNote')}</span>
                </button>
              </div>
            </div>
          )}

          {isCustomSource && (
            <div className="source-section">
              <label className="source-section-label" htmlFor="source-custom-repo">
                {t('source.customInputLabel')}
              </label>
              <div className="runtime-dir-row">
                <input
                  id="source-custom-repo"
                  className="source-select"
                  value={customRepoInput}
                  disabled={installing}
                  placeholder={t('source.customPlaceholder')}
                  onChange={(event) => setCustomRepoInput(event.currentTarget.value)}
                  onKeyDown={(event) => {
                    if (event.key === 'Enter' && !installing) {
                      event.preventDefault();
                      loadCustomRepo();
                    }
                  }}
                />
                <Button
                  variant="secondary"
                  type="button"
                  disabled={installing || loadingReleases}
                  onClick={loadCustomRepo}
                >
                  {t('source.customLoad')}
                </Button>
              </div>
            </div>
          )}

          {loadingReleases && <div className="runtime-note">{t('source.loading')}</div>}

          {!loadingReleases &&
            sourceId &&
            (!isCustomSource || activeCustomRepo.trim() !== '') &&
            releases.length === 0 &&
            !error && <div className="runtime-scan-warn">{t('source.noReleases')}</div>}

          {releases.length > 0 && (
            <>
              <div className="source-section">
                <label className="source-section-label" htmlFor="source-release">
                  {t('source.release')}
                </label>
                <select
                  id="source-release"
                  className="source-select"
                  value={tag}
                  disabled={installing}
                  onChange={(event) => changeRelease(event.currentTarget.value)}
                >
                  {releases.map((release) => (
                    <option key={release.tag} value={release.tag}>
                      {release.tag}
                      {release.name && release.name !== release.tag ? ` — ${release.name}` : ''}
                      {release.prerelease ? ` · ${t('source.prerelease')}` : ''}
                      {release.published_at ? ` · ${formatDate(release.published_at)}` : ''}
                    </option>
                  ))}
                </select>
                {selectedRelease && (
                  <div className="source-release-meta">
                    <span className="source-hint">
                      {[
                        selectedRelease.name || selectedRelease.tag,
                        formatDate(selectedRelease.published_at),
                      ]
                        .filter(Boolean)
                        .join(' · ')}
                    </span>
                    {releaseUrl && (
                      <button
                        type="button"
                        className="source-link"
                        onClick={() => void openUrl(releaseUrl).catch(() => {})}
                      >
                        {t('source.viewReleaseNotes')}
                      </button>
                    )}
                  </div>
                )}
              </div>

              <div className="source-section">
                <div className="source-section-label">{t('source.asset')}</div>
                {groupedAssets.length === 0 ? (
                  <div className="runtime-scan-warn">
                    {t('source.noPlatformAssets')}
                    {releaseUrl && (
                      <>
                        {' '}
                        <button
                          type="button"
                          className="source-link"
                          onClick={() => void openUrl(releaseUrl).catch(() => {})}
                        >
                          {t('source.viewReleaseNotes')}
                        </button>
                      </>
                    )}
                  </div>
                ) : (
                  <div className="source-assets">
                    {groupedAssets.map((group) => (
                      <div key={group.group} className="source-asset-group">
                        <div className="source-asset-group-title">{group.label}</div>
                        {group.assets.map((asset) => {
                          const installed = isAssetInstalled(asset);
                          const labelText =
                            !asset.label || asset.label === 'generic'
                              ? t('source.generic')
                              : asset.label;
                          return (
                            <label
                              key={asset.name}
                              className={`source-asset${asset.name === assetName ? ' active' : ''}`}
                            >
                              <input
                                type="radio"
                                name="source-asset"
                                checked={asset.name === assetName}
                                disabled={installing}
                                onChange={() => {
                                  setAssetName(asset.name);
                                  if (errorKind === 'install') {
                                    setError('');
                                    setErrorKind(null);
                                  }
                                }}
                              />
                              <span className="source-asset-main">
                                <span className="source-asset-label">
                                  {labelText}
                                  {asset.recommended && (
                                    <span className="source-badge">{t('source.recommended')}</span>
                                  )}
                                  {installed && (
                                    <span className="source-badge source-badge--installed">
                                      {t('source.installedBadge')}
                                    </span>
                                  )}
                                </span>
                                <span className="source-asset-name" title={asset.name}>
                                  {asset.name}
                                </span>
                              </span>
                              <span className="source-asset-size-col">
                                <span className="source-asset-size">{formatBytes(asset.size)}</span>
                                {asset.extra_size > 0 && (
                                  <span className="source-asset-extra">
                                    {t('source.extraSize', { size: formatBytes(asset.extra_size) })}
                                  </span>
                                )}
                              </span>
                            </label>
                          );
                        })}
                      </div>
                    ))}
                  </div>
                )}
                {showCudaNote && <p className="source-hint">{t('source.cudaNote')}</p>}
              </div>

              <div className="source-section">
                <div className="source-section-label">{t('source.installDir')}</div>
                <div className="runtime-dir-row">
                  <code className="runtime-dir" title={parentDir || undefined}>
                    {parentDir || t('runtimeDialog.noDir')}
                  </code>
                  <Button variant="secondary" type="button" disabled={installing} onClick={pickDir}>
                    {t('source.changeDir')}
                  </Button>
                </div>
                <p className="source-hint">{t('source.installDirHint')}</p>
              </div>
            </>
          )}

          {error && (
            <div className="runtime-scan-warn">
              {error}{' '}
              {!installing && (
                <button type="button" className="source-link" onClick={handleRetry}>
                  {t('source.retry')}
                </button>
              )}
            </div>
          )}

          <GithubAuthPanel
            open={open}
            compact
            forceExpanded={errorKind === 'releases' || errorKind === 'install'}
            disabled={installing}
            onAuthorized={() => {
              if (
                errorKind === 'releases' ||
                (!loadingReleases && sourceId && releases.length === 0)
              ) {
                setReload((value) => value + 1);
              } else if (errorKind === 'install') {
                setError('');
                setErrorKind(null);
              }
            }}
            onCleared={() => {
              if (errorKind === 'releases') {
                setReload((value) => value + 1);
              } else if (errorKind === 'install') {
                setError('');
                setErrorKind(null);
              }
            }}
          />

          {installing && (
            <div className="source-progress">
              <div className="source-progress-label">
                <span>{phaseLabel}</span>
                {progress && (progress.total > 0 || progress.received > 0) && (
                  <span>
                    {progress.total > 0
                      ? `${formatBytes(progress.received)} / ${formatBytes(progress.total)}`
                      : formatBytes(progress.received)}
                  </span>
                )}
              </div>
              {progress?.asset && (
                <div className="source-progress-asset" title={progress.asset}>
                  {progress.asset}
                </div>
              )}
              <div className="progress">
                <div
                  className={barClass}
                  style={
                    progress?.phase === 'download' && progress.total > 0
                      ? { width: `${percent}%` }
                      : undefined
                  }
                />
              </div>
              <div className="source-busy">{t('source.busy')}</div>
            </div>
          )}

          <button
            type="button"
            className="source-link"
            disabled={installing}
            onClick={onPickExisting}
          >
            {t('source.alreadyHave')} {t('source.pickExisting')}
          </button>
        </div>

        <div className="modal-actions">
          <Button
            variant="secondary"
            type="button"
            disabled={cancelling}
            onClick={() => (installing ? void cancelInstall() : close())}
          >
            {installing
              ? cancelling
                ? t('source.cancelling')
                : t('source.cancelInstall')
              : t('common.cancel')}
          </Button>
          <Button
            type="button"
            disabled={installing || !selectedAsset || !parentDir}
            onClick={() => void install()}
          >
            {installing ? t('source.installing') : t('source.install')}
          </Button>
        </div>
      </div>
    </div>
  );
}
