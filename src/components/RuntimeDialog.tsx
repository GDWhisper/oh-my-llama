import { useEffect, useState } from 'react';
import { open as openDialog } from '@tauri-apps/plugin-dialog';
import { useI18n } from '../i18n';
import { Button } from './Button';
import type { RuntimeDetect, RuntimeProbe, RuntimeView } from '../types';

interface Props {
  open: boolean;
  onClose: () => void;
  onAdded: () => void;
  detect: (path: string) => Promise<RuntimeDetect>;
  probeExe: (path: string) => Promise<RuntimeProbe>;
  add: (input: {
    name: string;
    family: string;
    kind: string;
    root: string;
    exe: string;
    build: string;
    versionLine: string;
    commit: string;
    backend: string;
  }) => Promise<RuntimeView>;
}

// 取目录名：Windows 反斜杠与 / 都要处理，末尾分隔符先剥掉。
function folderName(path: string): string {
  const trimmed = path.replace(/[\\/]+$/, '');
  const parts = trimmed.split(/[\\/]/);
  return parts[parts.length - 1] || trimmed;
}

// 文件名：只用于展示「已识别 xxx」。
function baseName(path: string): string {
  return (
    path
      .replace(/[\\/]+$/, '')
      .split(/[\\/]/)
      .pop() || path
  );
}

/**
 * 登记本地版本（官方构建或任意 fork）。
 * 识别规则：目录里有 llama-serve / llama-server 就自动选中；没有则明确告知，
 * 由用户自己指定启动程序（选择结果写进清单，后续不再依赖文件名）。
 */
export function RuntimeDialog({ open, onClose, onAdded, detect, probeExe, add }: Props) {
  const { t } = useI18n();
  const [root, setRoot] = useState('');
  const [auto, setAuto] = useState<string | null>(null);
  const [exe, setExe] = useState('');
  const [probe, setProbe] = useState<RuntimeProbe | null>(null);
  const [name, setName] = useState('');
  const [family, setFamily] = useState('');
  const [official, setOfficial] = useState(false);
  const [scanning, setScanning] = useState(false);
  const [submitting, setSubmitting] = useState(false);
  const [error, setError] = useState('');

  // 每次打开重置：登记是一次性动作，不保留上一条的残留输入。
  useEffect(() => {
    if (!open) return;
    setRoot('');
    setAuto(null);
    setExe('');
    setProbe(null);
    setName('');
    setFamily('');
    setOfficial(false);
    setScanning(false);
    setSubmitting(false);
    setError('');
  }, [open]);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') onClose();
    };
    window.addEventListener('keydown', onKey);
    return () => window.removeEventListener('keydown', onKey);
  }, [open, onClose]);

  if (!open) return null;

  const pickDir = async () => {
    const picked = await openDialog({ directory: true, multiple: false });
    if (typeof picked !== 'string') return;
    setScanning(true);
    setError('');
    try {
      const result = await detect(picked);
      setRoot(result.root);
      setAuto(result.auto);
      setExe(result.auto ?? '');
      setProbe(result.probe);
      if (!name.trim()) setName(folderName(result.root));
      if (!family.trim()) setFamily('llama.cpp');
    } catch (err) {
      setError(String(err));
    } finally {
      setScanning(false);
    }
  };

  const pickExe = async () => {
    const picked = await openDialog({ multiple: false, defaultPath: root || undefined });
    if (typeof picked !== 'string') return;
    setExe(picked);
    setProbe(null);
    setScanning(true);
    setError('');
    try {
      setProbe(await probeExe(picked));
    } catch (err) {
      setError(String(err));
    } finally {
      setScanning(false);
    }
  };

  const submit = async () => {
    if (!exe) {
      setError(t('runtimeDialog.needExe'));
      return;
    }
    if (!name.trim()) {
      setError(t('runtimeDialog.needName'));
      return;
    }
    setSubmitting(true);
    setError('');
    try {
      await add({
        name: name.trim(),
        family: family.trim(),
        kind: official ? 'official' : 'fork',
        root,
        exe,
        build: probe?.build ?? '',
        versionLine: probe?.version_line ?? '',
        commit: probe?.commit ?? '',
        backend: '',
      });
      onAdded();
      onClose();
    } catch (err) {
      setError(String(err));
    } finally {
      setSubmitting(false);
    }
  };

  return (
    <div className="modal-overlay" onClick={onClose}>
      <div
        className="modal runtime-modal"
        role="dialog"
        aria-modal="true"
        aria-label={t('runtimeDialog.title')}
        onClick={(event) => event.stopPropagation()}
      >
        <div className="modal-title">{t('runtimeDialog.title')}</div>
        <div className="modal-body runtime-form">
          <p className="modal-hint">{t('runtimeDialog.hint')}</p>

          <div className="runtime-dir-row">
            <code className="runtime-dir">{root || t('runtimeDialog.noDir')}</code>
            <Button variant="secondary" type="button" onClick={pickDir} disabled={scanning}>
              {t('runtimeDialog.pickDir')}
            </Button>
          </div>

          {scanning && <div className="runtime-note">{t('runtimeDialog.scanning')}</div>}

          {!scanning && root && auto && (
            <div className="runtime-scan-ok">
              {t('runtimeDialog.found', { name: baseName(auto) })}
              {probe?.build ? ` · ${t('runtimeDialog.probed', { build: probe.build })}` : ''}
            </div>
          )}

          {!scanning && root && !auto && (
            <div className="runtime-scan-warn">{t('runtimeDialog.notFound')}</div>
          )}

          {root && !auto && (
            <div className="runtime-dir-row">
              <code className="runtime-dir">{exe || t('runtimeDialog.needExe')}</code>
              <Button variant="secondary" type="button" onClick={pickExe} disabled={scanning}>
                {t('runtimeDialog.pickExe')}
              </Button>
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
              placeholder={t('runtimeDialog.namePlaceholder')}
              onChange={(event) => setName(event.currentTarget.value)}
            />
          </div>

          <div className="field">
            <label htmlFor="runtime-family">{t('runtimeDialog.family')}</label>
            <input
              id="runtime-family"
              value={family}
              placeholder={t('runtimeDialog.familyPlaceholder')}
              onChange={(event) => setFamily(event.currentTarget.value)}
            />
          </div>

          <label className="runtime-check">
            <input
              type="checkbox"
              checked={official}
              onChange={(event) => setOfficial(event.currentTarget.checked)}
            />
            {t('runtimeDialog.official')}
          </label>

          {error && <div className="runtime-scan-warn">{error}</div>}
        </div>
        <div className="modal-actions">
          <Button variant="secondary" type="button" onClick={onClose}>
            {t('common.cancel')}
          </Button>
          <Button type="button" onClick={submit} disabled={submitting || !root || !exe}>
            {submitting ? t('runtimeDialog.submitting') : t('runtimeDialog.submit')}
          </Button>
        </div>
      </div>
    </div>
  );
}
