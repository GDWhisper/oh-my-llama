import { useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { useI18n, type MessageKey } from '../i18n';
import { listenGuarded } from '../lib/listenGuarded';
import { Button } from './Button';
import { KindBadge } from './KindBadge';
import type {
  RuntimeInstallProgress,
  RuntimeSourcesView,
  RuntimeView,
  SourceRelease,
} from '../types';

interface Props {
  open: boolean;
  onClose: () => void;
  onInstalled: () => void;
  onPickExisting: () => void;
  showToast: (message: string) => void;
}

const SOURCE_NOTES: Record<string, MessageKey> = {
  official: 'source.note.official',
  beellama: 'source.note.beellama',
  rocm: 'source.note.rocm',
  ik: 'source.note.ik',
};

function formatSize(bytes: number): string {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(1)} GB`;
  if (bytes >= 1024 ** 2) return `${Math.round(bytes / 1024 ** 2)} MB`;
  return `${Math.max(1, Math.round(bytes / 1024))} KB`;
}

function formatDate(value: string): string {
  return value ? value.slice(0, 10) : '';
}

/**
 * 从内置来源下载 llama.cpp / fork：选来源 → 选 release 与资产 → 选父目录 →
 * 下载解压并自动登记。下载进度由后端 runtime-install://progress 事件推送。
 * 已经装好的用户走同一个弹窗底部的「选择已安装目录」回到登记流程。
 */
export function SourceDialog({ open, onClose, onInstalled, onPickExisting, showToast }: Props) {
  const { t } = useI18n();
  const [view, setView] = useState<RuntimeSourcesView | null>(null);
  const [sourceId, setSourceId] = useState('');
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
  const [reload, setReload] = useState(0);
  const [sourcesReload, setSourcesReload] = useState(0);

  // 每次打开重置：来源列表、选择与进度都不跨会话保留。
  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    setView(null);
    setSourceId('');
    setReleases([]);
    setTag('');
    setAssetName('');
    setParentDir('');
    setInstalling(false);
    setCancelling(false);
    setProgress(null);
    setError('');
    setLoadingSources(true);
    invoke<RuntimeSourcesView>('list_runtime_sources')
      .then((result) => {
        if (cancelled) return;
        setView(result);
        setParentDir(result.install_root);
        setSourceId(result.sources[0]?.id ?? '');
      })
      .catch((err) => {
        if (!cancelled) setError(String(err));
      })
      .finally(() => {
        if (!cancelled) setLoadingSources(false);
      });
    return () => {
      cancelled = true;
    };
  }, [open, sourcesReload]);

  // 来源切换 → 拉最近 release；默认选第一个 release 的第一个资产。
  useEffect(() => {
    if (!open || !sourceId) return;
    let cancelled = false;
    setLoadingReleases(true);
    setReleases([]);
    setTag('');
    setAssetName('');
    setError('');
    invoke<SourceRelease[]>('list_source_releases', { sourceId })
      .then((list) => {
        if (cancelled) return;
        setReleases(list);
        const first = list[0];
        if (first) {
          setTag(first.tag);
          setAssetName(first.assets[0]?.name ?? '');
        }
      })
      .catch((err) => {
        if (!cancelled) setError(String(err));
      })
      .finally(() => {
        if (!cancelled) setLoadingReleases(false);
      });
    return () => {
      cancelled = true;
    };
  }, [open, sourceId, reload]);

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

  if (!open) return null;

  const selectedRelease = releases.find((release) => release.tag === tag) ?? null;
  const selectedAsset = selectedRelease?.assets.find((asset) => asset.name === assetName) ?? null;
  const percent =
    progress && progress.total > 0 ? Math.min(100, (progress.received / progress.total) * 100) : 0;
  const barClass =
    progress?.phase === 'download' && progress.total > 0
      ? 'progress-bar'
      : 'progress-bar progress-bar--indeterminate';
  const phaseLabel =
    progress?.phase === 'extract'
      ? t('source.phase.extract')
      : progress?.phase === 'download'
        ? `${t('source.phase.download')} ${percent.toFixed(0)}%`
        : t('source.installing');

  const changeRelease = (next: string) => {
    setTag(next);
    const release = releases.find((item) => item.tag === next);
    setAssetName(release?.assets[0]?.name ?? '');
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

  const install = async () => {
    if (!sourceId || !tag || !assetName || !parentDir) return;
    setInstalling(true);
    setProgress(null);
    setError('');
    try {
      const added = await invoke<RuntimeView>('install_runtime', {
        sourceId,
        tag,
        assetName,
        parentDir,
      });
      showToast(t('versions.downloaded', { name: added.name }));
      onInstalled();
      onClose();
    } catch (err) {
      setError(String(err));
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
    }
  };

  return (
    <div className="modal-overlay" onClick={close}>
      <div
        className="modal source-modal"
        role="dialog"
        aria-modal="true"
        aria-label={t('source.title')}
        onClick={(event) => event.stopPropagation()}
      >
        <div className="modal-title">{t('source.title')}</div>
        <div className="modal-body source-form">
          <p className="modal-hint">{t('source.hint')}</p>

          {loadingSources && <div className="runtime-note">{t('app.loading')}</div>}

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
              </div>
            </div>
          )}

          {loadingReleases && <div className="runtime-note">{t('source.loading')}</div>}

          {!loadingReleases && sourceId && releases.length === 0 && !error && (
            <div className="runtime-scan-warn">{t('source.noReleases')}</div>
          )}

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
                      {release.prerelease ? ` · ${t('source.prerelease')}` : ''}
                      {release.published_at ? ` · ${formatDate(release.published_at)}` : ''}
                    </option>
                  ))}
                </select>
              </div>

              <div className="source-section">
                <div className="source-section-label">{t('source.asset')}</div>
                <div className="source-assets">
                  {selectedRelease?.assets.map((asset) => (
                    <label
                      key={asset.name}
                      className={`source-asset${asset.name === assetName ? ' active' : ''}`}
                    >
                      <input
                        type="radio"
                        name="source-asset"
                        checked={asset.name === assetName}
                        disabled={installing}
                        onChange={() => setAssetName(asset.name)}
                      />
                      <span className="source-asset-main">
                        <span className="source-asset-label">
                          {asset.label}
                          {asset.recommended && (
                            <span className="source-badge">{t('source.recommended')}</span>
                          )}
                        </span>
                        <span className="source-asset-name" title={asset.name}>
                          {asset.name}
                        </span>
                      </span>
                      <span className="source-asset-size">{formatSize(asset.size)}</span>
                    </label>
                  ))}
                </div>
                {selectedRelease?.assets.some((asset) =>
                  asset.name.toLowerCase().includes('cpu'),
                ) && <p className="source-hint">{t('source.assetHint')}</p>}
                {selectedAsset?.name.toLowerCase().includes('cuda') && (
                  <p className="source-hint">{t('source.cudaNote')}</p>
                )}
              </div>

              <div className="source-section">
                <div className="source-section-label">{t('source.installDir')}</div>
                <div className="runtime-dir-row">
                  <code className="runtime-dir">{parentDir || t('runtimeDialog.noDir')}</code>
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
                <button
                  type="button"
                  className="source-link"
                  onClick={() => {
                    if (!view) setSourcesReload((value) => value + 1);
                    else setReload((value) => value + 1);
                  }}
                >
                  {t('source.retry')}
                </button>
              )}
            </div>
          )}

          {installing && (
            <div className="source-progress">
              <div className="source-progress-label">
                <span>{phaseLabel}</span>
                {progress && progress.total > 0 && (
                  <span>
                    {formatSize(progress.received)} / {formatSize(progress.total)}
                  </span>
                )}
              </div>
              <div className="progress">
                <div
                  className={barClass}
                  style={progress?.total ? { width: `${percent}%` } : undefined}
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
