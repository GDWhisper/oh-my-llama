import { useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { openUrl } from '@tauri-apps/plugin-opener';
import { useI18n, type MessageKey } from '../i18n';
import type { useRuntimes } from '../hooks/useRuntimes';
import type { RuntimeTasksApi } from '../hooks/useRuntimeTasks';
import { formatBytes, meaningfulFolderName, parentDirOf, pathKey } from '../lib/runtimeUtils';
import { canOfferRuntimeUpdate } from '../lib/runtimeUpdate';
import { serverStatusState } from '../lib/statusState';
import { Button } from './Button';
import { ConfirmDialog } from './ConfirmDialog';
import { KindBadge } from './KindBadge';
import { RuntimeDialog } from './RuntimeDialog';
import { RuntimeUpdateDialog } from './RuntimeUpdateDialog';
import { RuntimeAssetChoiceDialog } from './RuntimeAssetChoiceDialog';
import { SourceDialog, type SourceDialogTarget } from './SourceDialog';
import type { ToastTone } from './Toast';
import type {
  RuntimeUpdateAssets,
  RuntimeUpdateChannel,
  RuntimeUpdateCheck,
  RuntimeView,
  ServerConfig,
  ServerStatus,
} from '../types';

type Filter = 'all' | 'official' | 'fork' | 'custom';
type RuntimesHook = ReturnType<typeof useRuntimes>;

const UPDATE_CHECK_TIMEOUT_MS = 100_000;

interface Props {
  config: ServerConfig;
  activeName: string;
  isDirty: boolean;
  status: ServerStatus | null;
  unresponsive: boolean;
  saving: boolean;
  runtimesState: RuntimesHook;
  runtimeTasks: RuntimeTasksApi;
  exitPromptOpen: boolean;
  closePromptOpen: boolean;
  onApply: (exePath: string) => Promise<void>;
  onConfigsMigrated: (updatedNames: string[], toExePath: string) => Promise<void>;
  onGoRun: () => void;
  showToast: (message: string, tone?: ToastTone) => void;
}

const FILTERS: Array<{ key: Filter; label: MessageKey }> = [
  { key: 'all', label: 'versions.filterAll' },
  { key: 'official', label: 'versions.filterOfficial' },
  { key: 'fork', label: 'versions.filterFork' },
  { key: 'custom', label: 'versions.filterCustom' },
];

/**
 * 版本管理视图：官方构建与各类 fork / 自定义构建共用同一份登记表。
 * 与运行页共享 useRuntimes() 状态：
 * - 命名配置下点击「应用并保存」即时写回 configs.toml；默认配置只读，写入编辑区并提示另存。
 * - 支持编辑/重定位、按占用情况一键迁移配置、卸载（含磁盘占用计算与删目录可选项）。
 */
export function VersionsView({
  config,
  activeName,
  isDirty,
  status,
  unresponsive,
  saving,
  runtimesState,
  runtimeTasks,
  exitPromptOpen,
  closePromptOpen,
  onApply,
  onConfigsMigrated,
  onGoRun,
  showToast,
}: Props) {
  const { t } = useI18n();
  const {
    runtimes,
    loading,
    error,
    refresh,
    detect,
    probeExe,
    add,
    update,
    getDiskUsage,
    remove,
    probe,
    checkUpdate,
    listUpdateAssets,
    setKind,
    migrateConfigs,
  } = runtimesState;

  const [dialogOpen, setDialogOpen] = useState(false);
  const [editingRuntime, setEditingRuntime] = useState<RuntimeView | null>(null);
  const [editingFocusSource, setEditingFocusSource] = useState(false);
  const [sourceOpen, setSourceOpen] = useState(false);
  const [sourceTarget, setSourceTarget] = useState<SourceDialogTarget | null>(null);
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<Filter>('all');

  const [removeTarget, setRemoveTarget] = useState<RuntimeView | null>(null);
  const [deleteFiles, setDeleteFiles] = useState(true);
  const [diskUsage, setDiskUsage] = useState<number | null>(null);
  const [loadingUsage, setLoadingUsage] = useState(false);
  const [removing, setRemoving] = useState(false);
  const usageSessionRef = useRef(0);

  const [migrateSource, setMigrateSource] = useState<RuntimeView | null>(null);
  const [migrateTargetId, setMigrateTargetId] = useState('');
  const [migrating, setMigrating] = useState(false);

  const [probingId, setProbingId] = useState<string | null>(null);
  const [checkingIds, setCheckingIds] = useState<Record<string, number>>({});
  const [updateChecks, setUpdateChecks] = useState<Record<string, RuntimeUpdateCheck>>({});
  const runtimeChannelsRef = useRef<Record<string, RuntimeUpdateChannel>>(
    Object.fromEntries(
      runtimes.map((runtime) => [
        runtime.id,
        runtime.update_channel === 'prerelease' ? 'prerelease' : 'stable',
      ]),
    ),
  );
  const updateRequestSessionRef = useRef(0);
  const runtimeRequestEpochRef = useRef<Record<string, number>>({});
  const [applyingId, setApplyingId] = useState<string | null>(null);
  const [adopting, setAdopting] = useState(false);
  const [updateTaskId, setUpdateTaskId] = useState<string | null>(null);
  const updateTask = runtimeTasks.tasks.find((task) => task.id === updateTaskId) ?? null;
  // 一键更新前的选包弹窗：先问后端能否唯一确定安装包，不能则让用户选。
  const [assetChoice, setAssetChoice] = useState<{
    runtime: RuntimeView;
    tag: string;
    initial: RuntimeUpdateAssets;
  } | null>(null);
  const [resolvingUpdateId, setResolvingUpdateId] = useState<string | null>(null);

  const startUpdate = async (runtime: RuntimeView, tag: string) => {
    if (resolvingUpdateId) return;
    setResolvingUpdateId(runtime.id);
    try {
      const result = await listUpdateAssets(runtime.id, tag);
      if (result.auto_name) {
        setUpdateTaskId(runtimeTasks.enqueueUpdate(runtime, tag, result.auto_name));
      } else {
        setAssetChoice({ runtime, tag, initial: result });
      }
    } catch (err) {
      showToast(String(err), 'error');
    } finally {
      setResolvingUpdateId(null);
    }
  };

  useEffect(() => {
    if (updateTask?.status === 'succeeded') setUpdateTaskId(null);
  }, [updateTask?.status]);

  useEffect(() => {
    if (exitPromptOpen || closePromptOpen) setUpdateTaskId(null);
  }, [exitPromptOpen, closePromptOpen]);

  useEffect(() => {
    const succeeded = runtimeTasks.tasks.filter(
      (task) => task.kind === 'update' && task.status === 'succeeded' && task.runtimeId,
    );
    if (succeeded.length === 0) return;
    setUpdateChecks((prev) => {
      const next = { ...prev };
      let changed = false;
      for (const task of succeeded) {
        if (task.runtimeId && next[task.runtimeId]) {
          delete next[task.runtimeId];
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, [runtimeTasks.tasks]);

  useEffect(() => {
    runtimeChannelsRef.current = Object.fromEntries(
      runtimes.map((runtime) => [
        runtime.id,
        runtime.update_channel === 'prerelease' ? 'prerelease' : 'stable',
      ]),
    );
  }, [runtimes]);

  useEffect(() => {
    return () => {
      updateRequestSessionRef.current += 1;
    };
  }, []);

  const currentPath = config.llama_server_path.trim();
  const currentKey = pathKey(currentPath);
  const runningKey = status?.managed && status.exe_path.trim() ? pathKey(status.exe_path) : '';

  const currentRegistered =
    currentPath !== '' && runtimes.some((runtime) => pathKey(runtime.exe_path) === currentKey);

  // 排序：当前使用 → 托管下载 → 自然名称顺序（numeric: true）。
  const visible = useMemo(() => {
    const keyword = query.trim().toLowerCase();
    return runtimes
      .filter((runtime) => {
        if (filter === 'official' && runtime.kind !== 'official') return false;
        if (filter === 'fork' && runtime.kind !== 'fork') return false;
        if (filter === 'custom' && (runtime.kind === 'official' || runtime.kind === 'fork')) {
          return false;
        }
        if (!keyword) return true;
        return [
          runtime.name,
          runtime.family,
          runtime.backend,
          runtime.build,
          runtime.exe_path,
        ].some((value) => value.toLowerCase().includes(keyword));
      })
      .sort((a, b) => {
        const aActive = currentKey !== '' && pathKey(a.exe_path) === currentKey;
        const bActive = currentKey !== '' && pathKey(b.exe_path) === currentKey;
        if (aActive !== bActive) return aActive ? -1 : 1;
        if (a.managed !== b.managed) return a.managed ? -1 : 1;
        return a.name.localeCompare(b.name, undefined, { numeric: true, sensitivity: 'base' });
      });
  }, [runtimes, filter, query, currentKey]);

  const migrateTargets = useMemo(() => {
    if (!migrateSource) return [];
    const sourceKey = pathKey(migrateSource.exe_path);
    return runtimes.filter(
      (rt) =>
        rt.id !== migrateSource.id &&
        !rt.missing &&
        rt.exe_path.trim() !== '' &&
        pathKey(rt.exe_path) !== sourceKey,
    );
  }, [runtimes, migrateSource]);

  const hasOtherTargetFor = (runtime: RuntimeView) => {
    const srcKey = pathKey(runtime.exe_path);
    return runtimes.some(
      (rt) =>
        rt.id !== runtime.id &&
        !rt.missing &&
        rt.exe_path.trim() !== '' &&
        pathKey(rt.exe_path) !== srcKey,
    );
  };

  // 打开受管版本的卸载确认窗时按需计算目录占用字节数。
  useEffect(() => {
    usageSessionRef.current += 1;
    const sid = usageSessionRef.current;
    if (!removeTarget || !removeTarget.managed) {
      setDiskUsage(null);
      setLoadingUsage(false);
      setDeleteFiles(true);
      return;
    }
    setDeleteFiles(true);
    setDiskUsage(null);
    setLoadingUsage(true);
    getDiskUsage(removeTarget.id)
      .then((bytes) => {
        if (sid === usageSessionRef.current) setDiskUsage(bytes);
      })
      .catch(() => {
        if (sid === usageSessionRef.current) setDiskUsage(null);
      })
      .finally(() => {
        if (sid === usageSessionRef.current) setLoadingUsage(false);
      });
  }, [removeTarget, getDiskUsage]);

  useEffect(() => {
    if (!migrateSource) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !migrating) setMigrateSource(null);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [migrateSource, migrating]);

  useEffect(() => {
    if (!removeTarget?.managed) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !removing) setRemoveTarget(null);
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [removeTarget, removing]);

  const invalidateRuntimeRequest = (runtimeId: string) => {
    runtimeRequestEpochRef.current[runtimeId] =
      (runtimeRequestEpochRef.current[runtimeId] ?? 0) + 1;
    setCheckingIds((prev) => {
      if (prev[runtimeId] === undefined) return prev;
      const next = { ...prev };
      delete next[runtimeId];
      return next;
    });
  };

  const handleApply = async (runtime: RuntimeView) => {
    setApplyingId(runtime.id);
    try {
      await onApply(runtime.exe_path);
    } finally {
      setApplyingId(null);
    }
  };

  const handleProbe = async (runtime: RuntimeView) => {
    invalidateRuntimeRequest(runtime.id);
    setProbingId(runtime.id);
    try {
      const result = await probe(runtime.id);
      setUpdateChecks((prev) => {
        if (!prev[runtime.id]) return prev;
        const next = { ...prev };
        delete next[runtime.id];
        return next;
      });
      if (!result.ok) showToast(t('versions.probeFailed', { error: result.error }), 'error');
      else if (result.build) showToast(t('versions.probeOk', { build: result.build }), 'success');
      else showToast(t('versions.probeNoVersion'), 'info');
    } catch (err) {
      showToast(String(err), 'error');
    } finally {
      setProbingId(null);
    }
  };

  const handleKind = async (runtime: RuntimeView, kind: string) => {
    if (kind === runtime.kind) return;
    try {
      await setKind(runtime.id, kind);
      showToast(t('versions.kindUpdated'), 'success');
    } catch (err) {
      showToast(String(err), 'error');
      void refresh();
    }
  };

  const handleRemove = async () => {
    if (!removeTarget || removing) return;
    const target = removeTarget;
    const shouldDelete = target.managed ? deleteFiles : false;
    invalidateRuntimeRequest(target.id);
    setRemoving(true);
    try {
      await remove(target.id, shouldDelete);
      setUpdateChecks((prev) => {
        if (!prev[target.id]) return prev;
        const next = { ...prev };
        delete next[target.id];
        return next;
      });
      showToast(
        target.managed ? t('versions.uninstalled', { name: target.name }) : t('versions.removed'),
        'success',
      );
      setRemoveTarget(null);
    } catch (err) {
      showToast(String(err), 'error');
    } finally {
      setRemoving(false);
    }
  };

  const openMigrate = (runtime: RuntimeView) => {
    const sourceKey = pathKey(runtime.exe_path);
    const firstTarget = runtimes.find(
      (rt) =>
        rt.id !== runtime.id &&
        !rt.missing &&
        rt.exe_path.trim() !== '' &&
        pathKey(rt.exe_path) !== sourceKey,
    );
    setMigrateSource(runtime);
    setMigrateTargetId(firstTarget?.id ?? '');
  };

  const handleMigrate = async () => {
    if (!migrateSource || !migrateTargetId || migrating) return;
    const target = runtimes.find((rt) => rt.id === migrateTargetId);
    if (!target) return;
    setMigrating(true);
    try {
      const updatedNames = await migrateConfigs(migrateSource.exe_path, target.exe_path);
      await onConfigsMigrated(updatedNames, target.exe_path);
      showToast(
        updatedNames.length > 0
          ? t('versions.migrateOk', { count: updatedNames.length, target: target.name })
          : t('versions.migrateNone'),
        updatedNames.length > 0 ? 'success' : 'info',
      );
      setMigrateSource(null);
    } catch (err) {
      showToast(String(err), 'error');
    } finally {
      setMigrating(false);
    }
  };

  const openDir = (runtime: RuntimeView) => {
    void invoke('open_path', { path: runtime.root }).catch((err) =>
      showToast(String(err), 'error'),
    );
  };

  const openAddDialog = () => {
    setEditingRuntime(null);
    setEditingFocusSource(false);
    setDialogOpen(true);
  };

  const openEditDialog = (runtime: RuntimeView, focusSource = false) => {
    invalidateRuntimeRequest(runtime.id);
    setUpdateChecks((prev) => {
      if (!prev[runtime.id]) return prev;
      const next = { ...prev };
      delete next[runtime.id];
      return next;
    });
    setEditingRuntime(runtime);
    setEditingFocusSource(focusSource);
    setDialogOpen(true);
  };

  const openSourceDialog = (target: SourceDialogTarget | null = null) => {
    setSourceTarget(target);
    setSourceOpen(true);
  };

  const handleCheckUpdate = async (runtime: RuntimeView) => {
    if (runtime.source?.kind !== 'github' || !runtime.source.repo.trim()) {
      openEditDialog(runtime, true);
      return;
    }
    const requestChannel: RuntimeUpdateChannel =
      runtime.update_channel === 'prerelease' ? 'prerelease' : 'stable';
    const requestSession = updateRequestSessionRef.current;
    const requestEpoch = (runtimeRequestEpochRef.current[runtime.id] ?? 0) + 1;
    runtimeRequestEpochRef.current[runtime.id] = requestEpoch;
    const isCurrentRequest = () =>
      requestSession === updateRequestSessionRef.current &&
      requestChannel === runtimeChannelsRef.current[runtime.id] &&
      requestEpoch === (runtimeRequestEpochRef.current[runtime.id] ?? 0);
    setCheckingIds((prev) => ({ ...prev, [runtime.id]: requestEpoch }));
    let timeoutId: ReturnType<typeof setTimeout> | null = null;
    try {
      const timeout = new Promise<never>((_, reject) => {
        timeoutId = setTimeout(
          () => reject(new Error(t('versions.updateCheckTimeout'))),
          UPDATE_CHECK_TIMEOUT_MS,
        );
      });
      const res = await Promise.race([checkUpdate(runtime.id), timeout]);
      if (!isCurrentRequest() || res.runtime_id !== runtime.id || res.channel !== requestChannel)
        return;
      setUpdateChecks((prev) => ({ ...prev, [runtime.id]: res }));
      if (res.status === 'up_to_date') {
        showToast(t('versions.upToDate', { tag: res.latest_tag }), 'success');
      } else if (res.status === 'update_available') {
        showToast(t('versions.updateAvailable', { tag: res.latest_tag }), 'info');
      } else if (res.status === 'older_than_current') {
        showToast(t('versions.olderThanCurrent', { tag: res.latest_tag }), 'info');
      } else if (res.status === 'unknown_current') {
        showToast(t('versions.updateUnknownCurrent', { tag: res.latest_tag }), 'info');
      } else {
        showToast(t('versions.updateNoReleases'), 'info');
      }
    } catch (err) {
      if (isCurrentRequest()) showToast(String(err), 'error');
    } finally {
      if (timeoutId !== null) clearTimeout(timeoutId);
      setCheckingIds((prev) => {
        if (prev[runtime.id] !== requestEpoch) return prev;
        const next = { ...prev };
        delete next[runtime.id];
        return next;
      });
    }
  };

  // 登记 live 配置正在用的启动程序；跳过 bin/Release 等泛化父目录，缺目录前缀时引导手动选目录。
  const currentParentRoot = parentDirOf(currentPath);
  const adoptCurrent = async () => {
    if (!currentParentRoot) {
      showToast(t('versions.adoptNoRoot'), 'info');
      openAddDialog();
      return;
    }
    const name = meaningfulFolderName(currentParentRoot);
    setAdopting(true);
    try {
      const [probeRes, detectRes] = await Promise.allSettled([
        probeExe(currentPath),
        detect(currentParentRoot),
      ]);
      const probed = probeRes.status === 'fulfilled' ? probeRes.value : null;
      const detected = detectRes.status === 'fulfilled' ? detectRes.value : null;
      await add({
        name,
        family: 'llama.cpp',
        kind: 'custom',
        root: currentParentRoot,
        exe: currentPath,
        build: probed?.build ?? '',
        versionLine: probed?.version_line ?? '',
        commit: probed?.commit ?? '',
        backend: detected?.backend ?? '',
        updateChannel: 'stable',
      });
      showToast(t('versions.added'), 'success');
    } catch (err) {
      showToast(String(err), 'error');
    } finally {
      setAdopting(false);
    }
  };

  const activeConfigLabel = activeName === 'default' ? t('config.default') : activeName;
  const statusState = serverStatusState(status, unresponsive);
  const runningDiffersFromConfig = Boolean(runningKey) && runningKey !== currentKey;

  return (
    <section className="versions">
      <div className="versions-head">
        <div>
          <h2>{t('versions.title')}</h2>
          <p className="versions-subtitle">{t('versions.subtitle')}</p>
        </div>
        <div className="versions-head-actions">
          <Button variant="secondary" type="button" onClick={() => void refresh()}>
            {t('versions.refresh')}
          </Button>
          <Button type="button" onClick={() => openSourceDialog(null)}>
            {t('versions.download')}
          </Button>
          <Button variant="secondary" type="button" onClick={openAddDialog}>
            {t('versions.register')}
          </Button>
        </div>
      </div>

      <div className="versions-context">
        <div className="versions-context-info">
          <span className="versions-context-item">
            {t('versions.contextConfig', { name: activeConfigLabel })}
          </span>
          {isDirty && <span className="disabled-badge">{t('config.unsaved')}</span>}
          {status?.managed && (
            <span className={`status ${statusState}`}>{t(`status.${statusState}`)}</span>
          )}
          {runningDiffersFromConfig && (
            <span className="versions-context-warn">
              {t('control.runtimeRestartHint', {
                running:
                  runtimes.find((rt) => pathKey(rt.exe_path) === runningKey)?.name ??
                  status?.exe_path ??
                  '',
              })}
            </span>
          )}
        </div>
        <Button variant="secondary" type="button" onClick={onGoRun}>
          {t('versions.goToRun')}
        </Button>
      </div>

      <div className="versions-toolbar">
        <input
          className="versions-search"
          value={query}
          placeholder={t('versions.searchPlaceholder')}
          onChange={(event) => setQuery(event.currentTarget.value)}
        />
        <div className="versions-filters">
          {FILTERS.map((entry) => (
            <button
              key={entry.key}
              type="button"
              className={`versions-seg-btn${filter === entry.key ? ' active' : ''}`}
              onClick={() => setFilter(entry.key)}
            >
              {t(entry.label)}
            </button>
          ))}
        </div>
      </div>

      {currentPath !== '' && !currentRegistered && (
        <div className="versions-current">
          <span>
            {t('versions.currentUnregistered')} <code>{currentPath}</code>
            {!currentParentRoot && (
              <span className="versions-current-note"> · {t('versions.adoptNoRoot')}</span>
            )}
          </span>
          <Button
            variant="secondary"
            type="button"
            disabled={adopting}
            onClick={() => void adoptCurrent()}
          >
            {adopting
              ? t('versions.adopting')
              : currentParentRoot
                ? t('versions.adoptCurrent')
                : t('versions.register')}
          </Button>
        </div>
      )}

      {error && (
        <div className="error-banner versions-error-banner">
          <span>
            {t('versions.loadError')}: {error}
          </span>
          <Button variant="secondary" type="button" onClick={() => void refresh()}>
            {t('source.retry')}
          </Button>
        </div>
      )}

      <div className="runtime-list">
        {loading && <div className="versions-empty">{t('versions.loading')}</div>}

        {!loading && !error && runtimes.length === 0 && (
          <div className="versions-empty">
            <p>{t('versions.empty')}</p>
            <p className="versions-empty-hint">{t('versions.emptyHint')}</p>
            <div className="versions-empty-actions">
              <Button type="button" onClick={() => openSourceDialog(null)}>
                {t('versions.download')}
              </Button>
              <Button variant="secondary" type="button" onClick={openAddDialog}>
                {t('versions.pickExisting')}
              </Button>
            </div>
          </div>
        )}

        {!loading && runtimes.length > 0 && visible.length === 0 && (
          <div className="versions-empty">
            <p>{t('versions.noMatch')}</p>
          </div>
        )}

        {visible.map((runtime) => {
          const rtKey = pathKey(runtime.exe_path);
          const active = currentKey !== '' && rtKey === currentKey;
          const isRunningThis = runningKey !== '' && rtKey === runningKey;
          const busyProbe = probingId === runtime.id;
          const busyCheck = Boolean(checkingIds[runtime.id]);
          const updateInfo = updateChecks[runtime.id];
          const busyApply = applyingId === runtime.id;
          const updateTask = runtimeTasks.tasks.find(
            (task) =>
              task.kind === 'update' &&
              task.runtimeId === runtime.id &&
              (task.status === 'queued' || task.status === 'running'),
          );
          const canUpdate = canOfferRuntimeUpdate(runtime, updateInfo);
          const updateBusy = Boolean(updateTask);
          const applyDisabled =
            runtime.missing ||
            busyApply ||
            saving ||
            updateBusy ||
            (active && (activeName === 'default' || !isDirty));
          const removeDisabled = runtime.used_by.length > 0 || isRunningThis || updateBusy;
          const removeDisabledTitle = updateBusy
            ? t('versions.updating')
            : isRunningThis
              ? t('versions.removeRunning')
              : runtime.used_by.length > 0
                ? t('versions.removeUsed')
                : undefined;
          const metaLine = [runtime.family, runtime.build, runtime.backend]
            .filter(Boolean)
            .join(' · ');
          const hasGithubSource =
            runtime.source?.kind === 'github' && runtime.source.repo.trim() !== '';

          return (
            <article
              key={runtime.id}
              className={`runtime-card${runtime.missing ? ' missing' : ''}`}
            >
              <div className="runtime-main">
                <div className="runtime-title">
                  <span className="runtime-name">{runtime.name}</span>
                  <KindBadge
                    kind={runtime.kind}
                    onChange={updateBusy ? undefined : (next) => void handleKind(runtime, next)}
                  />
                  {active && <span className="runtime-inuse">{t('versions.inUse')}</span>}
                  {runtime.managed && (
                    <span className="runtime-managed">{t('versions.managed')}</span>
                  )}
                </div>
                <div className="runtime-meta runtime-used-row">
                  <span>{metaLine || t('versions.buildUnknown')}</span>
                  {!runtime.build.trim() && !runtime.missing && (
                    <button
                      type="button"
                      className="source-link"
                      disabled={busyProbe || updateBusy}
                      onClick={() => void handleProbe(runtime)}
                    >
                      {busyProbe ? t('versions.probing') : t('versions.probeInline')}
                    </button>
                  )}
                </div>
                <div className="runtime-path" title={runtime.exe_path}>
                  {runtime.exe_path || t('versions.noExe')}
                </div>
                {hasGithubSource && (
                  <div className="runtime-note runtime-used-row">
                    <span>
                      {t('versions.sourceMeta', { repo: runtime.source?.repo ?? '' })}
                      {runtime.source?.tag ? ` · ${runtime.source.tag}` : ''}
                      {' · '}
                      {runtime.update_channel === 'prerelease'
                        ? t('versions.channelPrerelease')
                        : t('versions.channelStable')}
                    </span>
                    {updateInfo?.status === 'up_to_date' && (
                      <span className="runtime-update-ok">
                        {t('versions.upToDateShort', { tag: updateInfo.latest_tag })}
                      </span>
                    )}
                    {updateInfo?.status === 'update_available' && (
                      <>
                        <span className="runtime-update-new">
                          {t('versions.updateAvailable', { tag: updateInfo.latest_tag })}
                        </span>
                        {!canUpdate && (
                          <span className="runtime-update-old">
                            {t('versions.noCompatibleAssets')}
                          </span>
                        )}
                        {updateInfo.release_url && (
                          <button
                            type="button"
                            className="source-link"
                            onClick={() => void openUrl(updateInfo.release_url).catch(() => {})}
                          >
                            {t('versions.viewRelease')}
                          </button>
                        )}
                      </>
                    )}
                    {updateInfo?.status === 'unknown_current' && (
                      <>
                        <span className="runtime-update-old">
                          {t('versions.updateUnknownCurrent', { tag: updateInfo.latest_tag })}
                        </span>
                        {!updateInfo.has_compatible_assets && (
                          <span className="runtime-update-old">
                            {t('versions.noCompatibleAssets')}
                          </span>
                        )}
                        {updateInfo.release_url && (
                          <button
                            type="button"
                            className="source-link"
                            onClick={() => void openUrl(updateInfo.release_url).catch(() => {})}
                          >
                            {t('versions.viewRelease')}
                          </button>
                        )}
                      </>
                    )}
                    {updateInfo?.status === 'older_than_current' && (
                      <>
                        <span className="runtime-update-old">
                          {t('versions.olderThanCurrent', { tag: updateInfo.latest_tag })}
                        </span>
                        {updateInfo.release_url && (
                          <button
                            type="button"
                            className="source-link"
                            onClick={() => void openUrl(updateInfo.release_url).catch(() => {})}
                          >
                            {t('versions.viewRelease')}
                          </button>
                        )}
                      </>
                    )}
                    {updateInfo?.status === 'no_releases' && (
                      <span>{t('versions.updateNoReleases')}</span>
                    )}
                  </div>
                )}
                {runtime.missing && <div className="runtime-warn">{t('versions.missing')}</div>}
                {runtime.used_by.length > 0 && (
                  <div className="runtime-note runtime-used-row">
                    <span>{t('versions.usedBy', { names: runtime.used_by.join('、') })}</span>
                    {!updateBusy && hasOtherTargetFor(runtime) && (
                      <button
                        type="button"
                        className="source-link"
                        onClick={() => openMigrate(runtime)}
                      >
                        {t('versions.migrate')}
                      </button>
                    )}
                  </div>
                )}
              </div>
              <div className="runtime-actions">
                <Button
                  type="button"
                  disabled={applyDisabled}
                  onClick={() => void handleApply(runtime)}
                >
                  {active && (activeName === 'default' || !isDirty)
                    ? t('versions.appliedShort')
                    : activeName === 'default'
                      ? t('versions.apply')
                      : t('versions.applyAndSave')}
                </Button>
                {canUpdate && updateInfo && (
                  <Button
                    type="button"
                    disabled={isRunningThis || runtime.missing || resolvingUpdateId === runtime.id}
                    title={isRunningThis ? t('versions.removeRunning') : undefined}
                    onClick={() => void startUpdate(runtime, updateInfo.latest_tag)}
                  >
                    {updateTask?.status === 'queued'
                      ? t('runtimeTasks.status.queued')
                      : updateTask
                        ? t('versions.updating')
                        : resolvingUpdateId === runtime.id
                          ? t('versions.assetChoiceLoading')
                          : t('versions.updateNow')}
                  </Button>
                )}
                <Button
                  variant="secondary"
                  type="button"
                  disabled={updateBusy}
                  title={updateBusy ? t('versions.updating') : undefined}
                  onClick={() => openEditDialog(runtime)}
                >
                  {t('versions.edit')}
                </Button>
                <Button
                  variant="secondary"
                  type="button"
                  disabled={busyCheck}
                  onClick={() => void handleCheckUpdate(runtime)}
                >
                  {busyCheck ? t('versions.checkingUpdate') : t('versions.checkUpdate')}
                </Button>
                <Button variant="secondary" type="button" onClick={() => openDir(runtime)}>
                  {t('versions.openDir')}
                </Button>
                <Button
                  variant={runtime.managed ? 'secondary-danger' : 'secondary'}
                  type="button"
                  disabled={removeDisabled}
                  title={removeDisabledTitle}
                  onClick={() => setRemoveTarget(runtime)}
                >
                  {runtime.managed ? t('versions.uninstall') : t('versions.removeRecord')}
                </Button>
              </div>
            </article>
          );
        })}
      </div>

      <RuntimeUpdateDialog
        task={updateTask}
        onBackground={() => setUpdateTaskId(null)}
        onCancel={() => {
          if (updateTask) void runtimeTasks.cancelTask(updateTask.id);
        }}
        onRetry={() => {
          if (updateTask) runtimeTasks.retryTask(updateTask.id);
        }}
        onClose={() => setUpdateTaskId(null)}
      />

      {assetChoice && (
        <RuntimeAssetChoiceDialog
          runtime={assetChoice.runtime}
          tag={assetChoice.tag}
          initial={assetChoice.initial}
          listUpdateAssets={listUpdateAssets}
          onConfirm={(assetName) => {
            setUpdateTaskId(
              runtimeTasks.enqueueUpdate(assetChoice.runtime, assetChoice.tag, assetName),
            );
            setAssetChoice(null);
          }}
          onClose={() => setAssetChoice(null)}
        />
      )}

      <SourceDialog
        open={sourceOpen}
        runtimes={runtimes}
        initialTarget={sourceTarget}
        onClose={() => {
          setSourceOpen(false);
          setSourceTarget(null);
        }}
        onEnqueue={(input) => {
          setFilter('all');
          setQuery('');
          return runtimeTasks.enqueueDownload(input);
        }}
        onPickExisting={() => {
          setSourceOpen(false);
          setSourceTarget(null);
          openAddDialog();
        }}
        showToast={showToast}
      />

      <RuntimeDialog
        open={dialogOpen}
        editing={editingRuntime}
        focusSource={editingFocusSource}
        onClose={() => {
          setDialogOpen(false);
          setEditingRuntime(null);
          setEditingFocusSource(false);
        }}
        onSaved={(mode) => {
          if (editingRuntime) {
            const editedId = editingRuntime.id;
            setUpdateChecks((prev) => {
              if (!prev[editedId]) return prev;
              const next = { ...prev };
              delete next[editedId];
              return next;
            });
          }
          void refresh();
          showToast(mode === 'edit' ? t('versions.updated') : t('versions.added'), 'success');
        }}
        detect={detect}
        probeExe={probeExe}
        add={add}
        update={update}
      />

      {/* 非受管版本仅移除记录：走通用确认弹窗 */}
      <ConfirmDialog
        open={removeTarget !== null && !removeTarget.managed}
        title={t('versions.removeTitle')}
        message={t('versions.removeBody', { name: removeTarget?.name ?? '' })}
        confirmText={removing ? t('versions.removing') : t('versions.removeRecord')}
        cancelText={t('common.cancel')}
        danger
        busy={removing}
        onConfirm={() => void handleRemove()}
        onCancel={() => {
          if (!removing) setRemoveTarget(null);
        }}
      />

      {/* 受管（应用下载）版本卸载确认：展示目录、磁盘占用与是否删除本地文件选项 */}
      {removeTarget !== null && removeTarget.managed && (
        <div
          className="modal-overlay"
          onClick={() => {
            if (!removing) setRemoveTarget(null);
          }}
        >
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-label={t('versions.uninstallTitle')}
            onClick={(event) => event.stopPropagation()}
          >
            <div className="modal-title">
              {t('versions.uninstallTitle')}
              <button
                type="button"
                className="modal-close"
                aria-label={t('common.close')}
                disabled={removing}
                onClick={() => setRemoveTarget(null)}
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
            <div className="modal-body">
              <p className="modal-hint">
                {t('versions.uninstallBody', { name: removeTarget.name })}
              </p>
              <code className="runtime-dir" title={removeTarget.root}>
                {removeTarget.root}
              </code>
              <label className="runtime-check">
                <input
                  type="checkbox"
                  checked={deleteFiles}
                  disabled={removing}
                  onChange={(event) => setDeleteFiles(event.currentTarget.checked)}
                />
                <span>
                  {loadingUsage
                    ? t('versions.deleteFilesChecking')
                    : diskUsage !== null
                      ? t('versions.deleteFilesCheck', { size: formatBytes(diskUsage) })
                      : t('versions.deleteFilesUnknown')}
                </span>
              </label>
            </div>
            <div className="modal-actions">
              <Button
                variant="secondary"
                type="button"
                disabled={removing}
                onClick={() => setRemoveTarget(null)}
              >
                {t('common.cancel')}
              </Button>
              <Button
                variant="danger"
                type="button"
                disabled={removing}
                onClick={() => void handleRemove()}
              >
                {removing ? t('versions.uninstalling') : t('versions.uninstall')}
              </Button>
            </div>
          </div>
        </div>
      )}

      {/* 批量迁移占用配置弹窗 */}
      {migrateSource !== null && (
        <div
          className="modal-overlay"
          onClick={() => {
            if (!migrating) setMigrateSource(null);
          }}
        >
          <div
            className="modal"
            role="dialog"
            aria-modal="true"
            aria-label={t('versions.migrateTitle')}
            onClick={(event) => event.stopPropagation()}
          >
            <div className="modal-title">
              {t('versions.migrateTitle')}
              <button
                type="button"
                className="modal-close"
                aria-label={t('common.close')}
                disabled={migrating}
                onClick={() => setMigrateSource(null)}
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
            <div className="modal-body">
              <p className="modal-hint">
                {t('versions.migrateBody', { name: migrateSource.name })}
              </p>
              <div className="versions-migrate-configs">
                {migrateSource.used_by.map((cfgName) => (
                  <span key={cfgName} className="runtime-managed">
                    {cfgName}
                  </span>
                ))}
              </div>
              <div className="field">
                <label htmlFor="migrate-target-select">{t('versions.migrateTarget')}</label>
                <select
                  id="migrate-target-select"
                  className="source-select"
                  value={migrateTargetId}
                  disabled={migrating || migrateTargets.length === 0}
                  onChange={(event) => setMigrateTargetId(event.currentTarget.value)}
                >
                  {migrateTargets.map((rt) => (
                    <option key={rt.id} value={rt.id}>
                      {rt.name}
                      {rt.backend ? ` (${rt.backend})` : ''}
                    </option>
                  ))}
                </select>
              </div>
            </div>
            <div className="modal-actions">
              <Button
                variant="secondary"
                type="button"
                disabled={migrating}
                onClick={() => setMigrateSource(null)}
              >
                {t('common.cancel')}
              </Button>
              <Button
                type="button"
                disabled={migrating || !migrateTargetId}
                onClick={() => void handleMigrate()}
              >
                {migrating ? t('versions.migrating') : t('versions.migrateConfirm')}
              </Button>
            </div>
          </div>
        </div>
      )}
    </section>
  );
}
