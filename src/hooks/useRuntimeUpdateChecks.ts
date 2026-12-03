import { useCallback, useEffect, useRef, useState } from 'react';
import type { RuntimeUpdateChannel, RuntimeUpdateCheck, RuntimeView } from '../types';

// 版本更新检查结果与在途请求的状态。挂在 App 层（与 useRuntimes 同级），
// 切页卸载 VersionsView 不丢结果；仍在内存里，应用重启后重新检查。
export function useRuntimeUpdateChecks(runtimes: RuntimeView[]) {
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
  const runtimeRequestEpochRef = useRef<Record<string, number>>({});

  useEffect(() => {
    runtimeChannelsRef.current = Object.fromEntries(
      runtimes.map((runtime) => [
        runtime.id,
        runtime.update_channel === 'prerelease' ? 'prerelease' : 'stable',
      ]),
    );
  }, [runtimes]);

  // 编辑/移除/探测等会改变版本身份的操作：作废在途检查并清掉旧结果。
  const invalidate = useCallback((runtimeId: string) => {
    runtimeRequestEpochRef.current[runtimeId] =
      (runtimeRequestEpochRef.current[runtimeId] ?? 0) + 1;
    setCheckingIds((prev) => {
      if (prev[runtimeId] === undefined) return prev;
      const next = { ...prev };
      delete next[runtimeId];
      return next;
    });
    setUpdateChecks((prev) => {
      if (!prev[runtimeId]) return prev;
      const next = { ...prev };
      delete next[runtimeId];
      return next;
    });
  }, []);

  // 只清结果，不作废在途请求（调用方如需作废请另用 invalidate）。
  const clearChecks = useCallback((runtimeIds: string[]) => {
    setUpdateChecks((prev) => {
      const next = { ...prev };
      let changed = false;
      for (const id of runtimeIds) {
        if (next[id]) {
          delete next[id];
          changed = true;
        }
      }
      return changed ? next : prev;
    });
  }, []);

  // 发起一次检查：返回 epoch 与 isCurrentRequest 守卫（通道变化或再次 invalidate 即过期）。
  const beginCheck = useCallback((runtimeId: string) => {
    const requestEpoch = (runtimeRequestEpochRef.current[runtimeId] ?? 0) + 1;
    runtimeRequestEpochRef.current[runtimeId] = requestEpoch;
    setCheckingIds((prev) => ({ ...prev, [runtimeId]: requestEpoch }));
    const isCurrentRequest = (requestChannel: RuntimeUpdateChannel) =>
      requestChannel === runtimeChannelsRef.current[runtimeId] &&
      requestEpoch === (runtimeRequestEpochRef.current[runtimeId] ?? 0);
    return { requestEpoch, isCurrentRequest };
  }, []);

  const finishCheck = useCallback((runtimeId: string, requestEpoch: number) => {
    setCheckingIds((prev) => {
      if (prev[runtimeId] !== requestEpoch) return prev;
      const next = { ...prev };
      delete next[runtimeId];
      return next;
    });
  }, []);

  const recordCheck = useCallback((runtimeId: string, result: RuntimeUpdateCheck) => {
    setUpdateChecks((prev) => ({ ...prev, [runtimeId]: result }));
  }, []);

  return {
    checkingIds,
    updateChecks,
    invalidate,
    clearChecks,
    beginCheck,
    finishCheck,
    recordCheck,
  };
}

export type RuntimeUpdateChecksApi = ReturnType<typeof useRuntimeUpdateChecks>;
