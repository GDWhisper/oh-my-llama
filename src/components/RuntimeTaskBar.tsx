import { useEffect, useState } from 'react';
import { useI18n, type MessageKey, type Translator } from '../i18n';
import { formatBytes } from '../lib/runtimeUtils';
import { localizeRuntimeTaskError } from '../lib/runtimeUpdate';
import type { RuntimeTask } from '../types';
import { Button } from './Button';

interface Props {
  view: 'run' | 'versions';
  tasks: RuntimeTask[];
  activeTask: RuntimeTask | null;
  queuedCount: number;
  hasActiveTasks: boolean;
  runDismissed: boolean;
  onDismissRun: () => void;
  onOpenVersions: () => void;
  onCancelTask: (id: string) => void;
  onRetryTask: (id: string) => void;
  onRemoveTask: (id: string) => void;
  onClearFailed: () => void;
}

const STATUS_LABELS: Record<RuntimeTask['status'], MessageKey> = {
  queued: 'runtimeTasks.status.queued',
  running: 'runtimeTasks.status.running',
  succeeded: 'runtimeTasks.status.succeeded',
  failed: 'runtimeTasks.status.failed',
  cancelled: 'runtimeTasks.status.cancelled',
};

function taskPercent(task: RuntimeTask): number {
  const progress = task.progress;
  return progress && progress.total > 0
    ? Math.min(100, (progress.received / progress.total) * 100)
    : 0;
}

function taskPhaseLabel(task: RuntimeTask, t: Translator): string {
  const progress = task.progress;
  const percent = taskPercent(task);
  const stepPrefix =
    progress && progress.steps > 1
      ? `${t('source.stepPrefix', { step: progress.step, steps: progress.steps })} · `
      : '';
  if (progress?.phase === 'commit') return t('versions.updateCommitting');
  if (progress?.phase === 'extract') return `${stepPrefix}${t('source.phase.extract')}`;
  if (progress?.phase === 'download') {
    return progress.total > 0
      ? `${stepPrefix}${t('source.phase.download')} ${percent.toFixed(0)}%`
      : `${stepPrefix}${t('source.phase.preparing')}`;
  }
  return t(STATUS_LABELS[task.status]);
}

export function RuntimeTaskBadge({ count, onClick }: { count: number; onClick: () => void }) {
  const { t } = useI18n();
  return (
    <button
      type="button"
      className="runtime-task-badge"
      title={t('runtimeTasks.runSummary')}
      aria-label={t('runtimeTasks.runSummary')}
      onClick={onClick}
    >
      <svg
        width="16"
        height="16"
        viewBox="0 0 24 24"
        fill="none"
        stroke="currentColor"
        strokeWidth="2"
        aria-hidden="true"
      >
        <path d="M12 3v12m0 0 4-4m-4 4-4-4" strokeLinecap="round" strokeLinejoin="round" />
        <path d="M5 17v2a2 2 0 0 0 2 2h10a2 2 0 0 0 2-2v-2" strokeLinecap="round" />
      </svg>
      <span>{count}</span>
    </button>
  );
}

export function RuntimeTaskBar({
  view,
  tasks,
  activeTask,
  queuedCount,
  hasActiveTasks,
  runDismissed,
  onDismissRun,
  onOpenVersions,
  onCancelTask,
  onRetryTask,
  onRemoveTask,
  onClearFailed,
}: Props) {
  const { t } = useI18n();
  const [minimized, setMinimized] = useState(false);

  useEffect(() => {
    if (tasks.length === 0) setMinimized(false);
  }, [tasks.length]);

  if (tasks.length === 0) return null;

  if (view === 'run') {
    if (!hasActiveTasks || runDismissed) return null;
    return (
      <div className="runtime-task-float runtime-task-run" role="status" aria-live="polite">
        <button type="button" className="runtime-task-run-main" onClick={onOpenVersions}>
          <span>{t('runtimeTasks.runSummary')}</span>
          {activeTask && (
            <span className="runtime-task-run-detail">
              {activeTask.title} · {taskPhaseLabel(activeTask, t)}
              {queuedCount > 0 ? ` · ${t('runtimeTasks.queueCount', { count: queuedCount })}` : ''}
            </span>
          )}
        </button>
        <button
          type="button"
          className="runtime-task-icon-btn"
          aria-label={t('common.close')}
          onClick={onDismissRun}
        >
          ×
        </button>
      </div>
    );
  }

  if (minimized) {
    return (
      <button
        type="button"
        className="runtime-task-float runtime-task-pill"
        onClick={() => setMinimized(false)}
        aria-label={t('runtimeTasks.expand')}
      >
        <span>{activeTask ? taskPhaseLabel(activeTask, t) : t('runtimeTasks.title')}</span>
        {activeTask && <strong>{activeTask.title}</strong>}
        {queuedCount > 0 && <span>{t('runtimeTasks.queueCount', { count: queuedCount })}</span>}
      </button>
    );
  }

  const failedCount = tasks.filter((task) => task.status === 'failed').length;

  return (
    <section className="runtime-task-float runtime-task-panel" aria-label={t('runtimeTasks.title')}>
      <div className="runtime-task-head">
        <div>
          <strong>{t('runtimeTasks.title')}</strong>
          {queuedCount > 0 && <span>{t('runtimeTasks.queueCount', { count: queuedCount })}</span>}
        </div>
        <div className="runtime-task-head-actions">
          {failedCount > 0 && (
            <button type="button" className="runtime-task-text-btn" onClick={onClearFailed}>
              {t('runtimeTasks.clearFailed')}
            </button>
          )}
          <button
            type="button"
            className="runtime-task-icon-btn"
            aria-label={t('runtimeTasks.minimize')}
            onClick={() => setMinimized(true)}
          >
            −
          </button>
        </div>
      </div>
      <div className="runtime-task-list">
        {tasks.map((task) => {
          const percent = taskPercent(task);
          const running = task.status === 'running';
          const queued = task.status === 'queued';
          const terminal = task.status === 'failed' || task.status === 'cancelled';
          return (
            <article
              key={task.id}
              className={`runtime-task-item runtime-task-item--${task.status}`}
            >
              <div className="runtime-task-item-head">
                <div className="runtime-task-item-title">
                  <strong>{task.title}</strong>
                  <span>{task.subtitle}</span>
                </div>
                <span className="runtime-task-status">{t(STATUS_LABELS[task.status])}</span>
              </div>
              {running && (
                <div className="runtime-task-item-progress">
                  <div className="runtime-task-progress-label">
                    <span>{taskPhaseLabel(task, t)}</span>
                    {task.progress && task.progress.total > 0 && (
                      <span>
                        {formatBytes(task.progress.received)} / {formatBytes(task.progress.total)}
                      </span>
                    )}
                  </div>
                  <progress
                    max="100"
                    value={
                      task.progress?.phase === 'download' && task.progress.total > 0
                        ? percent
                        : undefined
                    }
                    aria-label={taskPhaseLabel(task, t)}
                  />
                </div>
              )}
              {task.error && terminal && (
                <div className="runtime-task-error" role="alert">
                  {localizeRuntimeTaskError(task, t)}
                </div>
              )}
              {task.cancelError && (
                <div className="runtime-task-error" role="alert">
                  {t('runtimeTasks.cancelFailed')}
                </div>
              )}
              <div className="runtime-task-item-actions">
                {running && (
                  <Button
                    variant="secondary"
                    type="button"
                    disabled={task.cancelRequested || task.progress?.phase === 'commit'}
                    onClick={() => onCancelTask(task.id)}
                  >
                    {task.cancelRequested ? t('source.cancelling') : t('source.cancelInstall')}
                  </Button>
                )}
                {queued && (
                  <Button variant="secondary" type="button" onClick={() => onCancelTask(task.id)}>
                    {t('runtimeTasks.cancelQueued')}
                  </Button>
                )}
                {terminal && (
                  <>
                    <Button type="button" onClick={() => onRetryTask(task.id)}>
                      {t('runtimeTasks.retry')}
                    </Button>
                    <Button variant="secondary" type="button" onClick={() => onRemoveTask(task.id)}>
                      {t('runtimeTasks.remove')}
                    </Button>
                  </>
                )}
              </div>
            </article>
          );
        })}
      </div>
    </section>
  );
}
