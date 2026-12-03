import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type {
  RuntimeDetect,
  RuntimeProbe,
  RuntimeUpdateAssets,
  RuntimeUpdateChannel,
  RuntimeUpdateCheck,
  RuntimeView,
  UpdateRuntimeResult,
} from '../types';

export interface RuntimeSourceInput {
  repo: string;
  tag: string;
}

export interface ProbeSnapshotInput {
  ok: boolean;
  build: string;
  commit: string;
  versionLine: string;
}

export interface AddRuntimeInput {
  name: string;
  family: string;
  kind: string;
  root: string;
  exe: string;
  build: string;
  versionLine: string;
  commit: string;
  backend: string;
  updateChannel: RuntimeUpdateChannel;
  source?: RuntimeSourceInput | null;
}

export interface UpdateRuntimeInput {
  id: string;
  name: string;
  family: string;
  kind: string;
  root: string;
  exe: string;
  backend: string;
  updateChannel: RuntimeUpdateChannel;
  source?: RuntimeSourceInput | null;
  probe?: ProbeSnapshotInput | null;
}

// 运行时登记表（官方构建与各类 fork）的前端入口。
// 列表在挂载、窗口重新聚焦、以及每次写操作后刷新：用户可能在外部挪动目录 / 新编译一份。
export function useRuntimes() {
  const [runtimes, setRuntimes] = useState<RuntimeView[]>([]);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState('');

  const refresh = useCallback(async () => {
    try {
      const list = await invoke<RuntimeView[]>('list_runtimes');
      setRuntimes(list);
      setError('');
    } catch (err) {
      setError(String(err));
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => {
    void refresh();
  }, [refresh]);

  useEffect(() => {
    const onFocus = () => {
      void refresh();
    };
    window.addEventListener('focus', onFocus);
    return () => window.removeEventListener('focus', onFocus);
  }, [refresh]);

  const detect = useCallback(
    (path: string) => invoke<RuntimeDetect>('detect_runtime_dir', { path }),
    [],
  );

  const probeExe = useCallback(
    (path: string) => invoke<RuntimeProbe>('probe_runtime_exe', { path }),
    [],
  );

  const add = useCallback(
    async (input: AddRuntimeInput) => {
      const added = await invoke<RuntimeView>('add_runtime', { input });
      await refresh();
      return added;
    },
    [refresh],
  );

  const update = useCallback(
    async (input: UpdateRuntimeInput) => {
      const updated = await invoke<RuntimeView>('update_runtime', { input });
      await refresh();
      return updated;
    },
    [refresh],
  );

  const getDiskUsage = useCallback(
    (id: string) => invoke<number>('get_runtime_disk_usage', { id }),
    [],
  );

  const remove = useCallback(
    async (id: string, deleteFiles = false) => {
      await invoke('remove_runtime', { id, deleteFiles });
      await refresh();
    },
    [refresh],
  );

  const probe = useCallback(
    async (id: string) => {
      const result = await invoke<RuntimeProbe>('probe_runtime', { id });
      await refresh();
      return result;
    },
    [refresh],
  );

  const setKind = useCallback(
    async (id: string, kind: string) => {
      await invoke('set_runtime_kind', { id, kind });
      await refresh();
    },
    [refresh],
  );

  const migrateConfigs = useCallback(
    async (fromExePath: string, toExePath: string) => {
      const updatedNames = await invoke<string[]>('migrate_runtime_configs', {
        fromExePath,
        toExePath,
      });
      await refresh();
      return updatedNames;
    },
    [refresh],
  );

  const checkUpdate = useCallback(
    (id: string) => invoke<RuntimeUpdateCheck>('check_runtime_update', { id }),
    [],
  );

  const updateVersion = useCallback(
    async (id: string, tag: string, taskId: string, assetName?: string) => {
      try {
        return await invoke<UpdateRuntimeResult>('update_runtime_version', {
          id,
          tag,
          taskId,
          assetName: assetName ?? null,
        });
      } finally {
        await refresh();
      }
    },
    [refresh],
  );

  const listUpdateAssets = useCallback(
    (id: string, tag: string) =>
      invoke<RuntimeUpdateAssets>('list_runtime_update_assets', { id, tag }),
    [],
  );

  return {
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
    updateVersion,
    listUpdateAssets,
    setKind,
    migrateConfigs,
  };
}
