import { useCallback, useEffect, useMemo, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listenGuarded } from '../lib/listenGuarded';
import { pathKey } from '../lib/runtimeUtils';
import type {
  InstallRuntimeResult,
  RuntimeInstallProgress,
  RuntimeTask,
  RuntimeView,
  UpdateRuntimeResult,
} from '../types';

export interface EnqueueRuntimeDownloadInput {
  sourceId: string | null;
  repo: string | null;
  tag: string;
  assetName: string;
  parentDir: string;
  title: string;
  subtitle: string;
}

interface QueueCallbacks {
  updateVersion: (
    id: string,
    tag: string,
    taskId: string,
    assetName?: string,
  ) => Promise<UpdateRuntimeResult>;
  onUpdateSucceeded: (result: UpdateRuntimeResult, task: RuntimeTask) => void | Promise<void>;
  onDownloadSucceeded: (result: InstallRuntimeResult, task: RuntimeTask) => void | Promise<void>;
}

export type RuntimeTasksApi = ReturnType<typeof useRuntimeTasks>;

let taskSequence = 0;

function nextTaskId(): string {
  taskSequence += 1;
  return `runtime-task-${Date.now()}-${taskSequence}`;
}

export function useRuntimeTasks(callbacks: QueueCallbacks) {
  const [tasks, setTasks] = useState<RuntimeTask[]>([]);
  const tasksRef = useRef<RuntimeTask[]>([]);
  const callbacksRef = useRef(callbacks);
  const runningRef = useRef(false);
  const shuttingDownRef = useRef(false);
  const mountedRef = useRef(true);
  const pumpRef = useRef<() => Promise<void>>(async () => {});
  const successTimersRef = useRef(new Map<string, ReturnType<typeof setTimeout>>());
  callbacksRef.current = callbacks;

  const commitTasks = useCallback(
    (update: RuntimeTask[] | ((current: RuntimeTask[]) => RuntimeTask[])) => {
      const next = typeof update === 'function' ? update(tasksRef.current) : update;
      tasksRef.current = next;
      setTasks(next);
    },
    [],
  );

  const updateTask = useCallback(
    (id: string, patch: Partial<RuntimeTask>) => {
      commitTasks((current) =>
        current.map((task) => (task.id === id ? { ...task, ...patch } : task)),
      );
    },
    [commitTasks],
  );

  const pump = useCallback(async () => {
    if (runningRef.current) return;
    runningRef.current = true;
    try {
      while (mountedRef.current && !shuttingDownRef.current) {
        const next = tasksRef.current.find((task) => task.status === 'queued');
        if (!next) break;
        updateTask(next.id, {
          status: 'running',
          progress: null,
          error: undefined,
          cancelError: undefined,
          cancelRequested: false,
        });
        try {
          if (next.kind === 'update') {
            const result = await callbacksRef.current.updateVersion(
              next.runtimeId ?? '',
              next.tag,
              next.id,
              next.assetName,
            );
            try {
              await callbacksRef.current.onUpdateSucceeded(result, next);
            } catch (err) {
              console.error('运行时更新后的界面同步失败', err);
            }
          } else {
            const result = await invoke<InstallRuntimeResult>('install_runtime', {
              taskId: next.id,
              sourceId: next.sourceId ?? null,
              repo: next.repo ?? null,
              tag: next.tag,
              assetName: next.assetName ?? '',
              parentDir: next.parentDir ?? '',
            });
            try {
              await callbacksRef.current.onDownloadSucceeded(result, next);
            } catch (err) {
              console.error('运行时下载后的界面同步失败', err);
            }
          }
          updateTask(next.id, {
            status: 'succeeded',
            progress: null,
            error: undefined,
            cancelError: undefined,
          });
          const timer = setTimeout(() => {
            successTimersRef.current.delete(next.id);
            commitTasks((current) => current.filter((task) => task.id !== next.id));
          }, 3000);
          successTimersRef.current.set(next.id, timer);
        } catch (err) {
          const raw = String(err);
          const current = tasksRef.current.find((task) => task.id === next.id) ?? next;
          const cancelled =
            current.cancelRequested ||
            raw.startsWith('runtime_update:cancelled') ||
            raw.includes('已取消安装');
          updateTask(next.id, {
            status: cancelled ? 'cancelled' : 'failed',
            error: raw,
            cancelRequested: false,
          });
        }
      }
    } finally {
      runningRef.current = false;
      if (
        mountedRef.current &&
        !shuttingDownRef.current &&
        tasksRef.current.some((task) => task.status === 'queued')
      ) {
        void pumpRef.current();
      }
    }
  }, [commitTasks, updateTask]);
  pumpRef.current = pump;

  useEffect(() => {
    mountedRef.current = true;
    const successTimers = successTimersRef.current;
    let disposed = false;
    let unlisten: (() => void) | undefined;
    listenGuarded<RuntimeInstallProgress>(
      'runtime-install://progress',
      (payload) => {
        const running = tasksRef.current.find((task) => task.status === 'running');
        if (running) updateTask(running.id, { progress: payload });
      },
      () => disposed,
    ).then((stop) => {
      if (disposed) return;
      unlisten = stop;
    });
    return () => {
      mountedRef.current = false;
      disposed = true;
      unlisten?.();
      for (const timer of successTimers.values()) clearTimeout(timer);
      successTimers.clear();
    };
  }, [updateTask]);

  const enqueue = useCallback(
    (draft: Omit<RuntimeTask, 'id' | 'status' | 'progress'>) => {
      if (shuttingDownRef.current) return '';
      const existing = tasksRef.current.find(
        (task) => task.key === draft.key && (task.status === 'queued' || task.status === 'running'),
      );
      if (existing) return existing.id;
      void invoke('set_runtime_queue_active', { active: true }).catch(() => {});
      const task: RuntimeTask = {
        ...draft,
        id: nextTaskId(),
        status: 'queued',
        progress: null,
      };
      commitTasks((current) => [...current, task]);
      void pumpRef.current();
      return task.id;
    },
    [commitTasks],
  );

  const enqueueUpdate = useCallback(
    (runtime: RuntimeView, tag: string, assetName?: string) =>
      enqueue({
        kind: 'update',
        key: `update:${runtime.id}:${tag}:${assetName ?? ''}`,
        title: runtime.name,
        subtitle: tag,
        runtimeId: runtime.id,
        runtimeExePath: runtime.exe_path,
        tag,
        assetName,
      }),
    [enqueue],
  );

  const enqueueDownload = useCallback(
    (input: EnqueueRuntimeDownloadInput) =>
      enqueue({
        kind: 'download',
        key: `download:${(input.repo ?? input.sourceId ?? 'custom').toLowerCase()}:${input.tag}:${input.assetName}:${pathKey(input.parentDir)}`,
        title: input.title,
        subtitle: input.subtitle,
        sourceId: input.sourceId,
        repo: input.repo,
        tag: input.tag,
        assetName: input.assetName,
        parentDir: input.parentDir,
      }),
    [enqueue],
  );

  const cancelTask = useCallback(
    async (id: string) => {
      const task = tasksRef.current.find((candidate) => candidate.id === id);
      if (!task) return;
      if (task.status === 'queued') {
        updateTask(id, { status: 'cancelled' });
        return;
      }
      if (task.status !== 'running' || task.progress?.phase === 'commit') return;
      updateTask(id, { cancelRequested: true, cancelError: undefined });
      try {
        await invoke('cancel_runtime_install', { taskId: id });
      } catch (err) {
        updateTask(id, { cancelRequested: false, cancelError: String(err) });
      }
    },
    [updateTask],
  );

  const removeTask = useCallback(
    (id: string) => {
      const timer = successTimersRef.current.get(id);
      if (timer) clearTimeout(timer);
      successTimersRef.current.delete(id);
      commitTasks((current) => current.filter((task) => task.id !== id));
    },
    [commitTasks],
  );

  const shutdown = useCallback(() => {
    shuttingDownRef.current = true;
    const running = tasksRef.current.find((task) => task.status === 'running');
    commitTasks((current) =>
      current.map((task) => (task.status === 'queued' ? { ...task, status: 'cancelled' } : task)),
    );
    if (running && running.progress?.phase !== 'commit') {
      updateTask(running.id, { cancelRequested: true, cancelError: undefined });
      void invoke('cancel_runtime_install', { taskId: running.id }).catch((err) => {
        updateTask(running.id, { cancelRequested: false, cancelError: String(err) });
      });
    }
  }, [commitTasks, updateTask]);

  const retryTask = useCallback(
    (id: string) => {
      if (shuttingDownRef.current) return;
      const task = tasksRef.current.find((candidate) => candidate.id === id);
      if (!task || (task.status !== 'failed' && task.status !== 'cancelled')) return;
      void invoke('set_runtime_queue_active', { active: true }).catch(() => {});
      commitTasks((current) => [
        ...current.filter((candidate) => candidate.id !== id),
        {
          ...task,
          status: 'queued',
          progress: null,
          error: undefined,
          cancelError: undefined,
          cancelRequested: false,
        },
      ]);
      void pumpRef.current();
    },
    [commitTasks],
  );

  const clearFailed = useCallback(() => {
    commitTasks((current) => current.filter((task) => task.status !== 'failed'));
  }, [commitTasks]);

  const activeTask = useMemo(
    () =>
      tasks.find((task) => task.status === 'running') ??
      tasks.find((task) => task.status === 'queued') ??
      null,
    [tasks],
  );
  const queuedCount = useMemo(
    () => tasks.filter((task) => task.status === 'queued').length,
    [tasks],
  );
  const hasActiveTasks = useMemo(
    () => tasks.some((task) => task.status === 'queued' || task.status === 'running'),
    [tasks],
  );
  const activeCount = useMemo(
    () => tasks.filter((task) => task.status === 'queued' || task.status === 'running').length,
    [tasks],
  );

  return {
    tasks,
    activeTask,
    queuedCount,
    hasActiveTasks,
    activeCount,
    enqueueUpdate,
    enqueueDownload,
    cancelTask,
    shutdown,
    retryTask,
    removeTask,
    clearFailed,
  };
}
