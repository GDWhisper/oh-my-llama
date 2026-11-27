import { useCallback, useEffect, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { RuntimeDetect, RuntimeProbe, RuntimeView } from '../types';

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
    async (input: {
      name: string;
      family: string;
      kind: string;
      root: string;
      exe: string;
      build: string;
      versionLine: string;
      commit: string;
      backend: string;
    }) => {
      const added = await invoke<RuntimeView>('add_runtime', { input });
      await refresh();
      return added;
    },
    [refresh],
  );

  const remove = useCallback(
    async (id: string) => {
      await invoke('remove_runtime', { id });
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

  return {
    runtimes,
    loading,
    error,
    refresh,
    detect,
    probeExe,
    add,
    remove,
    probe,
    setKind,
  };
}
