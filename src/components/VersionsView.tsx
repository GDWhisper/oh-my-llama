import { useMemo, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useI18n, type MessageKey } from '../i18n';
import { useRuntimes } from '../hooks/useRuntimes';
import { Button } from './Button';
import { ConfirmDialog } from './ConfirmDialog';
import { KindBadge } from './KindBadge';
import { RuntimeDialog } from './RuntimeDialog';
import { SourceDialog } from './SourceDialog';
import type { RuntimeView, ServerConfig } from '../types';

type Filter = 'all' | 'official' | 'fork';

interface Props {
  config: ServerConfig;
  onApply: (exePath: string) => void;
  showToast: (message: string) => void;
}

const FILTERS: Array<{ key: Filter; label: MessageKey }> = [
  { key: 'all', label: 'versions.filterAll' },
  { key: 'official', label: 'versions.filterOfficial' },
  { key: 'fork', label: 'versions.filterFork' },
];

// 官方固定排在最前，其次分支，最后自定义；同类按名称排。
const KIND_ORDER: Record<string, number> = { official: 0, fork: 1, custom: 2 };

function pathKey(path: string): string {
  return path.trim().replace(/\\/g, '/').toLowerCase();
}

/**
 * 版本管理视图：官方构建与各类 fork 共用一个登记表。
 * 「应用」只改 live 配置里的启动程序路径，落盘仍走用户显式的保存动作。
 */
export function VersionsView({ config, onApply, showToast }: Props) {
  const { t } = useI18n();
  const { runtimes, loading, error, refresh, detect, probeExe, add, remove, probe, setKind } =
    useRuntimes();
  const [dialogOpen, setDialogOpen] = useState(false);
  const [sourceOpen, setSourceOpen] = useState(false);
  const [query, setQuery] = useState('');
  const [filter, setFilter] = useState<Filter>('all');
  const [removeTarget, setRemoveTarget] = useState<RuntimeView | null>(null);
  const [probingId, setProbingId] = useState<string | null>(null);
  const [adopting, setAdopting] = useState(false);

  const currentPath = config.llama_server_path.trim();
  const currentKey = pathKey(currentPath);
  // 当前配置用的启动程序还没登记：老用户的路径若只在 live 配置里（未保存 / 默认模板），
  // 后端首次采纳扫描不到，这里给一条一次点击就能登记的路。
  const currentRegistered =
    currentPath !== '' && runtimes.some((runtime) => pathKey(runtime.exe_path) === currentKey);
  const visible = useMemo(() => {
    const keyword = query.trim().toLowerCase();
    return runtimes
      .filter((runtime) => {
        if (filter === 'official' && runtime.kind !== 'official') return false;
        if (filter === 'fork' && runtime.kind === 'official') return false;
        if (!keyword) return true;
        return [runtime.name, runtime.family, runtime.build, runtime.exe_path].some((value) =>
          value.toLowerCase().includes(keyword),
        );
      })
      .sort((a, b) => {
        const rank = (KIND_ORDER[a.kind] ?? 9) - (KIND_ORDER[b.kind] ?? 9);
        return rank !== 0 ? rank : a.name.localeCompare(b.name);
      });
  }, [runtimes, filter, query]);

  const handleProbe = async (runtime: RuntimeView) => {
    setProbingId(runtime.id);
    try {
      const result = await probe(runtime.id);
      if (!result.ok) showToast(t('versions.probeFailed', { error: result.error }));
      else if (result.build) showToast(t('versions.probeOk', { build: result.build }));
      else showToast(t('versions.probeNoVersion'));
    } catch (err) {
      showToast(String(err));
    } finally {
      setProbingId(null);
    }
  };

  const handleKind = async (runtime: RuntimeView, kind: string) => {
    if (kind === runtime.kind) return;
    try {
      await setKind(runtime.id, kind);
      showToast(t('versions.kindUpdated'));
    } catch (err) {
      showToast(String(err));
      // 落盘失败时把下拉框恢复成清单里的真实值。
      void refresh();
    }
  };

  const handleRemove = async () => {
    if (!removeTarget) return;
    try {
      await remove(removeTarget.id);
      showToast(t('versions.removed'));
    } catch (err) {
      showToast(String(err));
    } finally {
      setRemoveTarget(null);
    }
  };

  const openDir = (runtime: RuntimeView) => {
    void invoke('open_path', { path: runtime.root }).catch((err) => showToast(String(err)));
  };

  // 登记 live 配置正在用的启动程序（不依赖后端首次采纳，覆盖未保存的路径）。
  const adoptCurrent = async () => {
    const normalized = currentPath.replace(/\\/g, '/');
    const slash = normalized.lastIndexOf('/');
    const root = slash > 0 ? normalized.slice(0, slash) : '';
    const name = root.split('/').filter(Boolean).pop() || 'llama.cpp';
    setAdopting(true);
    try {
      const probe = await probeExe(currentPath);
      await add({
        name,
        family: '',
        kind: 'custom',
        root,
        exe: currentPath,
        build: probe.build,
        versionLine: probe.version_line,
        commit: probe.commit,
        backend: '',
      });
      showToast(t('versions.added'));
    } catch (err) {
      showToast(String(err));
    } finally {
      setAdopting(false);
    }
  };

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
          <Button type="button" onClick={() => setSourceOpen(true)}>
            {t('versions.download')}
          </Button>
          <Button variant="secondary" type="button" onClick={() => setDialogOpen(true)}>
            {t('versions.register')}
          </Button>
        </div>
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
              className={`seg-btn${filter === entry.key ? ' active' : ''}`}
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
          </span>
          <Button
            variant="secondary"
            type="button"
            disabled={adopting}
            onClick={() => void adoptCurrent()}
          >
            {adopting ? t('versions.adopting') : t('versions.adoptCurrent')}
          </Button>
        </div>
      )}

      <div className="runtime-list">
        {loading && <div className="versions-empty">{t('app.loading')}</div>}

        {!loading && error && (
          <div className="versions-empty">
            {t('versions.loadError')}: {error}
          </div>
        )}

        {!loading && !error && runtimes.length === 0 && (
          <div className="versions-empty">
            <p>{t('versions.empty')}</p>
            <p className="versions-empty-hint">{t('versions.emptyHint')}</p>
            <div className="versions-empty-actions">
              <Button type="button" onClick={() => setSourceOpen(true)}>
                {t('versions.download')}
              </Button>
              <Button variant="secondary" type="button" onClick={() => setDialogOpen(true)}>
                {t('versions.pickExisting')}
              </Button>
            </div>
          </div>
        )}

        {!loading && !error && runtimes.length > 0 && visible.length === 0 && (
          <div className="versions-empty">
            <p>{t('versions.noMatch')}</p>
          </div>
        )}

        {visible.map((runtime) => {
          const active = currentKey !== '' && pathKey(runtime.exe_path) === currentKey;
          const busy = probingId === runtime.id;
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
                    onChange={(next) => void handleKind(runtime, next)}
                  />
                  {active && <span className="runtime-inuse">{t('versions.inUse')}</span>}
                  {runtime.managed && (
                    <span className="runtime-managed">{t('versions.managed')}</span>
                  )}
                </div>
                <div className="runtime-meta">
                  {[runtime.family, runtime.build, runtime.backend].filter(Boolean).join(' · ') ||
                    t('versions.buildUnknown')}
                </div>
                <div className="runtime-path" title={runtime.exe_path}>
                  {runtime.exe_path || t('versions.noExe')}
                </div>
                {runtime.missing && <div className="runtime-warn">{t('versions.missing')}</div>}
                {runtime.used_by.length > 0 && (
                  <div className="runtime-note">
                    {t('versions.usedBy', { names: runtime.used_by.join('、') })}
                  </div>
                )}
              </div>
              <div className="runtime-actions">
                <Button
                  type="button"
                  disabled={runtime.missing}
                  onClick={() => onApply(runtime.exe_path)}
                >
                  {t('versions.apply')}
                </Button>
                <Button
                  variant="secondary"
                  type="button"
                  disabled={busy}
                  onClick={() => void handleProbe(runtime)}
                >
                  {busy ? t('versions.probing') : t('versions.probe')}
                </Button>
                <Button variant="secondary" type="button" onClick={() => openDir(runtime)}>
                  {t('versions.openDir')}
                </Button>
                <Button
                  variant="secondary-danger"
                  type="button"
                  disabled={runtime.used_by.length > 0}
                  title={runtime.used_by.length > 0 ? t('versions.removeUsed') : undefined}
                  onClick={() => setRemoveTarget(runtime)}
                >
                  {t('versions.remove')}
                </Button>
              </div>
            </article>
          );
        })}
      </div>

      <SourceDialog
        open={sourceOpen}
        onClose={() => setSourceOpen(false)}
        onInstalled={() => {
          // 新条目按来源可能是 official 或 fork；清掉筛选，保证它立刻可见。
          setFilter('all');
          setQuery('');
          void refresh();
        }}
        onPickExisting={() => {
          setSourceOpen(false);
          setDialogOpen(true);
        }}
        showToast={showToast}
      />

      <RuntimeDialog
        open={dialogOpen}
        onClose={() => setDialogOpen(false)}
        onAdded={() => {
          void refresh();
          showToast(t('versions.added'));
        }}
        detect={detect}
        probeExe={probeExe}
        add={add}
      />

      <ConfirmDialog
        open={removeTarget !== null}
        title={t('versions.removeTitle')}
        message={t('versions.removeBody', { name: removeTarget?.name ?? '' })}
        confirmText={t('versions.remove')}
        cancelText={t('common.cancel')}
        danger
        onConfirm={() => void handleRemove()}
        onCancel={() => setRemoveTarget(null)}
      />
    </section>
  );
}
