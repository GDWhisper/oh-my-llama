import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { useI18n, type MessageKey } from '../i18n';
import { fileBaseName, formatBuildLabel, meaningfulFolderName, pathKey } from '../lib/runtimeUtils';
import { Button } from './Button';
import type { AddRuntimeInput, RuntimeSourceInput, UpdateRuntimeInput } from '../hooks/useRuntimes';
import type {
  RuntimeDetect,
  RuntimeProbe,
  RuntimeSourceInfo,
  RuntimeSourcesView,
  RuntimeUpdateChannel,
  RuntimeView,
} from '../types';

type RuntimeKind = 'official' | 'fork' | 'custom';

const KIND_OPTIONS: Array<{ value: RuntimeKind; label: MessageKey }> = [
  { value: 'official', label: 'versions.kind.official' },
  { value: 'fork', label: 'versions.kind.fork' },
  { value: 'custom', label: 'versions.kind.custom' },
];

function normalizeKind(kind: string): RuntimeKind {
  return kind === 'official' || kind === 'fork' ? kind : 'custom';
}

// 在目录内展示候选可执行文件的简短相对名，方便快速分辨。
function relativeCandidateLabel(candidate: string, root: string): string {
  if (!root) return fileBaseName(candidate);
  const cNorm = candidate.replace(/\\/g, '/');
  const rNorm = root.replace(/\\/g, '/').replace(/\/+$/, '');
  if (cNorm.toLowerCase().startsWith(`${rNorm.toLowerCase()}/`)) {
    return cNorm.slice(rNorm.length + 1);
  }
  return fileBaseName(candidate);
}

interface Props {
  open: boolean;
  editing?: RuntimeView | null;
  focusSource?: boolean;
  onClose: () => void;
  onSaved: (mode: 'add' | 'edit') => void;
  detect: (path: string) => Promise<RuntimeDetect>;
  probeExe: (path: string) => Promise<RuntimeProbe>;
  add: (input: AddRuntimeInput) => Promise<RuntimeView>;
  update: (input: UpdateRuntimeInput) => Promise<RuntimeView>;
}

/**
 * 登记或编辑本地版本（官方构建或任意 fork）。
 * - 新增模式：选目录后自动扫描（最多两层子目录）、识别加速后端并探测 --version。
 * - 编辑模式：预填既有信息，支持改名/家族/后端/分类/更新源、重读本地版本，或在目录移动后重新定位。
 * - 始终保留「更改启动程序」及候选快速切换芯片；异步操作均带 session 守卫防止关窗重开竞态。
 */
export function RuntimeDialog({
  open,
  editing = null,
  focusSource = false,
  onClose,
  onSaved,
  detect,
  probeExe,
  add,
  update,
}: Props) {
  const { t } = useI18n();
  const [root, setRoot] = useState('');
  const [auto, setAuto] = useState<string | null>(null);
  const [candidates, setCandidates] = useState<string[]>([]);
  const [exe, setExe] = useState('');
  const [probe, setProbe] = useState<RuntimeProbe | null>(null);
  const [reprobed, setReprobed] = useState(false);
  const [name, setName] = useState('');
  const [family, setFamily] = useState('');
  const [backend, setBackend] = useState('');
  const [kind, setKind] = useState<RuntimeKind>('fork');
  const [updateChannel, setUpdateChannel] = useState<RuntimeUpdateChannel>('stable');
  const [builtinSources, setBuiltinSources] = useState<RuntimeSourceInfo[]>([]);
  const [sourceMode, setSourceMode] = useState('none');
  const [sourceRepo, setSourceRepo] = useState('');
  const [sourceTag, setSourceTag] = useState('');
  const [scanning, setScanning] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState('');

  // 用于区分「自动带出的预设名称」与「用户手工改过的名称」，切换目录时仅覆盖自动预设值。
  const nameTouchedRef = useRef(false);
  const lastAutoNameRef = useRef('');
  // 每次打开 / 关闭 / 切换 editing 对象递增，丢弃过期异步回调结果。
  const sessionRef = useRef(0);
  const initialEditingRepoRef = useRef('');
  const sourceSectionRef = useRef<HTMLDivElement | null>(null);
  const sourceSelectRef = useRef<HTMLSelectElement | null>(null);

  const isEdit = Boolean(editing);
  const busy = scanning || submitting;

  useEffect(() => {
    if (!open) return;
    let alive = true;
    invoke<RuntimeSourcesView>('list_runtime_sources')
      .then((view) => {
        if (!alive) return;
        setBuiltinSources(view.sources);
        const initRepo = initialEditingRepoRef.current;
        if (!initRepo) return;
        const match = view.sources.find((s) => s.repo.toLowerCase() === initRepo.toLowerCase());
        if (match) {
          setSourceMode((prev) => (prev === 'custom' ? match.id : prev));
        }
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [open]);

  useEffect(() => {
    if (!open || sourceMode !== 'official') return;
    const official = builtinSources.find((source) => source.id === 'official');
    if (official) setSourceRepo(official.repo);
  }, [open, sourceMode, builtinSources]);

  useEffect(() => {
    sessionRef.current += 1;
    if (!open) return;

    if (editing) {
      setRoot(editing.root);
      setAuto(null);
      setCandidates([]);
      setExe(editing.exe_path || editing.exe);
      setProbe(
        editing.build || editing.version_line
          ? {
              ok: !editing.missing,
              build: editing.build,
              commit: editing.commit,
              version_line: editing.version_line,
              error: '',
            }
          : null,
      );
      setReprobed(false);
      setName(editing.name);
      setFamily(editing.family);
      setBackend(editing.backend);
      const editingKind = normalizeKind(editing.kind);
      setKind(editingKind);
      setUpdateChannel(editing.update_channel === 'prerelease' ? 'prerelease' : 'stable');
      if (editing.source?.kind === 'github' && editing.source.repo.trim()) {
        const repoVal = editing.source.repo.trim();
        initialEditingRepoRef.current = repoVal;
        const match = builtinSources.find((s) => s.repo.toLowerCase() === repoVal.toLowerCase());
        setSourceMode(match ? match.id : 'custom');
        setSourceRepo(repoVal);
        setSourceTag(editing.source.tag ?? '');
      } else {
        initialEditingRepoRef.current = '';
        setSourceMode(editingKind === 'official' ? 'official' : 'none');
        setSourceRepo('');
        setSourceTag('');
      }
      nameTouchedRef.current = true;
      lastAutoNameRef.current = '';
    } else {
      initialEditingRepoRef.current = '';
      setRoot('');
      setAuto(null);
      setCandidates([]);
      setExe('');
      setProbe(null);
      setReprobed(false);
      setName('');
      setFamily('');
      setBackend('');
      setKind('fork');
      setUpdateChannel('stable');
      setSourceMode('none');
      setSourceRepo('');
      setSourceTag('');
      nameTouchedRef.current = false;
      lastAutoNameRef.current = '';
    }
    setScanning(false);
    setSubmitting(false);
    setError('');
    // eslint-disable-next-line react-hooks/exhaustive-deps -- builtinSources 异步补全由上一条 effect 处理，避免覆盖用户正在选择的来源
  }, [open, editing]);

  useEffect(() => {
    if (!open || !focusSource) return;
    const frame = requestAnimationFrame(() => {
      sourceSectionRef.current?.scrollIntoView({ block: 'nearest' });
      sourceSelectRef.current?.focus();
    });
    return () => cancelAnimationFrame(frame);
  }, [open, focusSource]);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape' && !submitting) onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, submitting, onClose]);

  if (!open) return null;

  const requestClose = () => {
    if (submitting) return;
    sessionRef.current += 1;
    onClose();
  };

  const pickDir = async () => {
    if (busy) return;
    const sid = sessionRef.current;
    const picked = await openDialog({
      directory: true,
      multiple: false,
      defaultPath: root || undefined,
    });
    if (sid !== sessionRef.current || typeof picked !== 'string') return;
    setScanning(true);
    setError('');
    try {
      const result = await detect(picked);
      if (sid !== sessionRef.current) return;
      setRoot(result.root);
      setAuto(result.auto);
      setCandidates(result.candidates);
      setExe(result.auto ?? result.candidates[0] ?? '');
      setProbe(result.probe);
      if (result.backend) {
        setBackend(result.backend);
      } else if (!isEdit) {
        setBackend('');
      }
      if (!nameTouchedRef.current || !name.trim() || name === lastAutoNameRef.current) {
        const suggested = meaningfulFolderName(result.root);
        setName(suggested);
        lastAutoNameRef.current = suggested;
        nameTouchedRef.current = false;
      }
      if (!family.trim()) setFamily('llama.cpp');
    } catch (err) {
      if (sid === sessionRef.current) setError(String(err));
    } finally {
      if (sid === sessionRef.current) setScanning(false);
    }
  };

  const runProbeExe = async (targetPath: string, markReprobed = false) => {
    const sid = sessionRef.current;
    setExe(targetPath);
    if (!markReprobed) setProbe(null);
    setScanning(true);
    setError('');
    try {
      const probed = await probeExe(targetPath);
      if (sid === sessionRef.current) {
        setProbe(probed);
        if (markReprobed) setReprobed(true);
      }
    } catch (err) {
      if (sid === sessionRef.current) setError(String(err));
    } finally {
      if (sid === sessionRef.current) setScanning(false);
    }
  };

  const pickExe = async () => {
    if (busy) return;
    const sid = sessionRef.current;
    const picked = await openDialog({ multiple: false, defaultPath: root || undefined });
    if (sid !== sessionRef.current || typeof picked !== 'string') return;
    await runProbeExe(picked);
  };

  const selectCandidate = async (candidatePath: string) => {
    if (busy || pathKey(candidatePath) === pathKey(exe)) return;
    await runProbeExe(candidatePath);
  };

  const buildSourceInput = (): RuntimeSourceInput | null => {
    if (sourceMode === 'none') return null;
    if (sourceMode === 'custom') {
      return { repo: sourceRepo.trim(), tag: sourceTag.trim() };
    }
    const matched = builtinSources.find((s) => s.id === sourceMode);
    const repo = matched?.repo ?? sourceRepo.trim();
    return repo ? { repo, tag: sourceTag.trim() } : null;
  };

  const submit = async () => {
    if (busy) return;
    if (!exe.trim()) {
      setError(t('runtimeDialog.needExe'));
      return;
    }
    if (!name.trim()) {
      setError(t('runtimeDialog.needName'));
      return;
    }
    if (sourceMode === 'custom' && !sourceRepo.trim()) {
      setError(t('runtimeDialog.needRepo'));
      return;
    }
    const sourcePayload = buildSourceInput();
    const sid = sessionRef.current;
    setSubmitting(true);
    setError('');
    try {
      if (editing) {
        await update({
          id: editing.id,
          name: name.trim(),
          family: family.trim(),
          kind,
          root,
          exe,
          backend: backend.trim(),
          updateChannel,
          source: sourcePayload,
          probe:
            reprobed && probe
              ? {
                  ok: probe.ok,
                  build: probe.build,
                  commit: probe.commit,
                  versionLine: probe.version_line,
                }
              : null,
        });
      } else {
        await add({
          name: name.trim(),
          family: family.trim(),
          kind,
          root,
          exe,
          build: probe?.build ?? '',
          versionLine: probe?.version_line ?? '',
          commit: probe?.commit ?? '',
          backend: backend.trim(),
          updateChannel,
          source: sourcePayload,
        });
      }
      if (sid !== sessionRef.current) return;
      onSaved(editing ? 'edit' : 'add');
      onClose();
    } catch (err) {
      if (sid === sessionRef.current) setError(String(err));
    } finally {
      if (sid === sessionRef.current) setSubmitting(false);
    }
  };

  const exeKey = pathKey(exe);
  const titleText = isEdit ? t('runtimeDialog.editTitle') : t('runtimeDialog.title');

  return (
    <div className="modal-overlay" onClick={requestClose}>
      <div
        className="modal runtime-modal"
        role="dialog"
        aria-modal="true"
        aria-label={titleText}
        onClick={(event) => event.stopPropagation()}
      >
        <div className="modal-title">
          {titleText}
          <button
            type="button"
            className="modal-close"
            aria-label={t('common.close')}
            disabled={submitting}
            onClick={requestClose}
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

        <div className="modal-body runtime-form">
          <p className="modal-hint">
            {isEdit ? t('runtimeDialog.editHint') : t('runtimeDialog.hint')}
          </p>

          <div className="runtime-dir-row">
            <code className="runtime-dir" title={root || undefined}>
              {root || t('runtimeDialog.noDir')}
            </code>
            <Button variant="secondary" type="button" onClick={pickDir} disabled={busy}>
              {t('runtimeDialog.pickDir')}
            </Button>
          </div>

          {scanning && <div className="runtime-note">{t('runtimeDialog.scanning')}</div>}

          {!scanning && root && auto && (
            <div className="runtime-scan-ok">
              {t('runtimeDialog.found', { name: fileBaseName(auto) })}
              {probe?.build
                ? ` · ${t('runtimeDialog.probed', { build: formatBuildLabel(probe.build) })}`
                : ''}
            </div>
          )}

          {!scanning && root && !auto && candidates.length === 0 && !isEdit && (
            <div className="runtime-scan-warn">{t('runtimeDialog.notFound')}</div>
          )}

          {(root || exe) && (
            <div className="runtime-dir-row">
              <code className="runtime-dir" title={exe || undefined}>
                {exe || t('runtimeDialog.needExe')}
              </code>
              <Button variant="secondary" type="button" onClick={pickExe} disabled={busy}>
                {exe ? t('runtimeDialog.changeExe') : t('runtimeDialog.pickExe')}
              </Button>
            </div>
          )}

          {exe && (
            <div className="runtime-dir-row">
              <span className="runtime-note" title={probe?.version_line || undefined}>
                {t('runtimeDialog.localVersionValue', {
                  value: probe?.build ? formatBuildLabel(probe.build) : t('versions.buildUnknown'),
                })}
              </span>
              <Button
                variant="secondary"
                type="button"
                disabled={busy}
                onClick={() => void runProbeExe(exe, true)}
              >
                {scanning ? t('runtimeDialog.reprobing') : t('runtimeDialog.reprobe')}
              </Button>
            </div>
          )}

          {candidates.length > 0 && (
            <div className="runtime-candidates-wrap">
              <div className="source-section-label">{t('runtimeDialog.candidates')}</div>
              <div className="runtime-candidates">
                {candidates.map((cand) => {
                  const selected = exeKey !== '' && pathKey(cand) === exeKey;
                  return (
                    <button
                      key={cand}
                      type="button"
                      className={`runtime-candidate-chip${selected ? ' active' : ''}`}
                      title={cand}
                      disabled={busy}
                      onClick={() => void selectCandidate(cand)}
                    >
                      {relativeCandidateLabel(cand, root)}
                    </button>
                  );
                })}
              </div>
            </div>
          )}

          {probe && !probe.ok && probe.error && (
            <div className="runtime-scan-warn">
              {t('runtimeDialog.probeFailed', { error: probe.error })}
            </div>
          )}

          <div className="field">
            <label htmlFor="runtime-name">{t('runtimeDialog.name')}</label>
            <input
              id="runtime-name"
              value={name}
              disabled={busy}
              placeholder={t('runtimeDialog.namePlaceholder')}
              onChange={(event) => {
                nameTouchedRef.current = true;
                setName(event.currentTarget.value);
              }}
            />
          </div>

          <div className="fields">
            <div className="field">
              <label htmlFor="runtime-family">{t('runtimeDialog.family')}</label>
              <input
                id="runtime-family"
                value={family}
                disabled={busy}
                placeholder={t('runtimeDialog.familyPlaceholder')}
                onChange={(event) => setFamily(event.currentTarget.value)}
              />
            </div>
            <div className="field">
              <label htmlFor="runtime-backend">{t('runtimeDialog.backend')}</label>
              <input
                id="runtime-backend"
                value={backend}
                disabled={busy}
                placeholder={t('runtimeDialog.backendPlaceholder')}
                onChange={(event) => setBackend(event.currentTarget.value)}
              />
            </div>
          </div>

          <div className="field">
            <label>{t('runtimeDialog.kind')}</label>
            <div
              className="runtime-kind-group"
              role="radiogroup"
              aria-label={t('runtimeDialog.kind')}
            >
              {KIND_OPTIONS.map((option) => (
                <button
                  key={option.value}
                  type="button"
                  role="radio"
                  aria-checked={kind === option.value}
                  disabled={busy}
                  className={`runtime-kind-btn${kind === option.value ? ' active' : ''}`}
                  onClick={() => {
                    if (option.value === kind) return;
                    setKind(option.value);
                    if (option.value === 'official' && sourceMode === 'none') {
                      setSourceMode('official');
                    }
                  }}
                >
                  {t(option.label)}
                </button>
              ))}
            </div>
          </div>

          <div className="runtime-source-box" ref={sourceSectionRef}>
            {focusSource && <div className="runtime-scan-warn">{t('versions.needSourceHint')}</div>}
            <div className="field">
              <label htmlFor="runtime-source-mode">{t('runtimeDialog.updateSource')}</label>
              <select
                id="runtime-source-mode"
                ref={sourceSelectRef}
                className="source-select"
                value={sourceMode}
                disabled={busy}
                onChange={(event) => {
                  const next = event.currentTarget.value;
                  setSourceMode(next);
                  const matched = builtinSources.find((s) => s.id === next);
                  if (matched) {
                    setSourceRepo(matched.repo);
                  } else if (next === 'none') {
                    setSourceRepo('');
                    setSourceTag('');
                  }
                }}
              >
                <option value="none">{t('runtimeDialog.sourceNone')}</option>
                {builtinSources.map((src) => (
                  <option key={src.id} value={src.id}>
                    {src.name} ({src.repo})
                  </option>
                ))}
                <option value="custom">{t('runtimeDialog.sourceCustom')}</option>
              </select>
            </div>

            {sourceMode !== 'none' && (
              <div className="field">
                <label htmlFor="runtime-update-channel">{t('versions.updateChannel')}</label>
                <select
                  id="runtime-update-channel"
                  className="source-select"
                  value={updateChannel}
                  disabled={busy}
                  onChange={(event) =>
                    setUpdateChannel(event.currentTarget.value as RuntimeUpdateChannel)
                  }
                >
                  <option value="stable">{t('versions.channelStable')}</option>
                  <option value="prerelease">{t('versions.channelPrerelease')}</option>
                </select>
                <p className="source-hint">{t('versions.updateChannelHint')}</p>
              </div>
            )}

            {sourceMode === 'custom' && (
              <div className="field">
                <label htmlFor="runtime-source-repo">{t('runtimeDialog.sourceRepo')}</label>
                <input
                  id="runtime-source-repo"
                  value={sourceRepo}
                  disabled={busy}
                  placeholder={t('runtimeDialog.sourceRepoPlaceholder')}
                  onChange={(event) => setSourceRepo(event.currentTarget.value)}
                />
              </div>
            )}

            {sourceMode !== 'none' && (
              <div className="field">
                <label htmlFor="runtime-source-tag">{t('runtimeDialog.sourceTag')}</label>
                <input
                  id="runtime-source-tag"
                  value={sourceTag}
                  disabled={busy}
                  placeholder={t('runtimeDialog.sourceTagPlaceholder')}
                  onChange={(event) => setSourceTag(event.currentTarget.value)}
                />
              </div>
            )}
            <p className="source-hint">{t('runtimeDialog.sourceHint')}</p>
          </div>

          {error && <div className="runtime-scan-warn">{error}</div>}
        </div>

        <div className="modal-actions">
          <Button variant="secondary" type="button" onClick={requestClose} disabled={submitting}>
            {t('common.cancel')}
          </Button>
          <Button type="button" onClick={() => void submit()} disabled={busy || !root || !exe}>
            {submitting
              ? isEdit
                ? t('runtimeDialog.saving')
                : t('runtimeDialog.submitting')
              : isEdit
                ? t('common.save')
                : t('runtimeDialog.submit')}
          </Button>
        </div>
      </div>
    </div>
  );
}
