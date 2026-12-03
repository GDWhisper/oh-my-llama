import { useEffect, useRef } from 'react';
import { useI18n } from '../i18n';
import { formatBytes } from '../lib/runtimeUtils';
import { localizeRuntimeTaskError } from '../lib/runtimeUpdate';
import type { RuntimeTask } from '../types';
import { Button } from './Button';

interface Props {
  task: RuntimeTask | null;
  onBackground: () => void;
  onCancel: () => void;
  onRetry: () => void;
  onClose: () => void;
}

export function RuntimeUpdateDialog({ task, onBackground, onCancel, onRetry, onClose }: Props) {
  const { t } = useI18n();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const open = task !== null;

  useEffect(() => {
    const dialog = dialogRef.current;
    if (!dialog) return;
    if (open && !dialog.open) dialog.showModal();
    if (!open && dialog.open) dialog.close();
  }, [open]);

  if (!task) return null;

  const busy = task.status === 'queued' || task.status === 'running';
  const committing = task.progress?.phase === 'commit';
  const terminal = task.status === 'failed' || task.status === 'cancelled';
  const percent =
    task.progress && task.progress.total > 0
      ? Math.min(100, (task.progress.received / task.progress.total) * 100)
      : 0;
  const stepPrefix =
    task.progress && task.progress.steps > 1
      ? `${t('source.stepPrefix', { step: task.progress.step, steps: task.progress.steps })} · `
      : '';
  const phaseLabel =
    task.status === 'queued'
      ? t('runtimeTasks.status.queued')
      : task.progress?.phase === 'commit'
        ? t('versions.updateCommitting')
        : task.progress?.phase === 'extract'
          ? `${stepPrefix}${t('source.phase.extract')}`
          : task.progress?.phase === 'download'
            ? task.progress.total > 0
              ? `${stepPrefix}${t('source.phase.download')} ${percent.toFixed(0)}%`
              : `${stepPrefix}${t('source.phase.preparing')}`
            : t('versions.updating');

  return (
    <dialog
      ref={dialogRef}
      className="modal runtime-update-modal"
      aria-labelledby="runtime-update-title"
      onCancel={(event) => {
        event.preventDefault();
        if (!busy) onClose();
      }}
    >
      <div className="modal-title" id="runtime-update-title">
        {t('versions.updateTitle', { name: task.title, tag: task.tag })}
      </div>
      <div className="modal-body">
        <p className="modal-hint">{t('versions.updateBody')}</p>
        {busy && (
          <div className="source-progress">
            <div className="source-progress-label">
              <span>{phaseLabel}</span>
              {task.progress && (task.progress.total > 0 || task.progress.received > 0) && (
                <span>
                  {task.progress.total > 0
                    ? `${formatBytes(task.progress.received)} / ${formatBytes(task.progress.total)}`
                    : formatBytes(task.progress.received)}
                </span>
              )}
            </div>
            {task.progress?.asset && (
              <div className="source-progress-asset" title={task.progress.asset}>
                {task.progress.asset}
              </div>
            )}
            <progress
              max="100"
              value={
                task.progress?.phase === 'download' && task.progress.total > 0 ? percent : undefined
              }
              aria-label={phaseLabel}
            />
            <div className="source-busy">{t('source.busy')}</div>
          </div>
        )}
        {task.error && terminal && (
          <div className="runtime-scan-warn" role="alert">
            {localizeRuntimeTaskError(task, t)}
          </div>
        )}
        {task.cancelError && (
          <div className="runtime-scan-warn" role="alert">
            {t('runtimeTasks.cancelFailed')}
          </div>
        )}
      </div>
      <div className="modal-actions">
        <Button
          variant="secondary"
          type="button"
          disabled={busy && (task.cancelRequested || committing)}
          onClick={() => (busy ? onCancel() : onClose())}
        >
          {busy
            ? committing
              ? t('versions.updateCommitting')
              : task.cancelRequested
                ? t('source.cancelling')
                : task.status === 'queued'
                  ? t('runtimeTasks.cancelQueued')
                  : t('source.cancelInstall')
            : t('common.close')}
        </Button>
        {busy ? (
          <Button type="button" onClick={onBackground}>
            {t('versions.backgroundDownload')}
          </Button>
        ) : terminal ? (
          <Button type="button" onClick={onRetry}>
            {t('runtimeTasks.retry')}
          </Button>
        ) : (
          <Button type="button" onClick={onClose}>
            {t('common.close')}
          </Button>
        )}
      </div>
    </dialog>
  );
}
