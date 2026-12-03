import type { MessageKey, Translator } from '../i18n';
import type { RuntimeTask, RuntimeUpdateCheck, RuntimeView } from '../types';

const UPDATE_ERROR_KEYS = {
  not_found: 'versions.updateError.notFound',
  no_source: 'versions.updateError.noSource',
  already_latest: 'versions.updateError.alreadyLatest',
  running: 'versions.updateError.running',
  invalid_target: 'versions.updateError.invalidTarget',
  no_asset: 'versions.updateError.noAsset',
  needs_asset_choice: 'versions.updateError.needsAssetChoice',
  busy: 'versions.updateError.busy',
  cancelled: 'versions.updateError.cancelled',
  self_check_failed: 'versions.updateError.selfCheckFailed',
  target_changed: 'versions.updateError.targetChanged',
  rollback_failed: 'versions.updateError.rollbackFailed',
  failed: 'versions.updateError.failed',
  cancel_failed: 'versions.updateError.cancelFailed',
} as const satisfies Record<string, MessageKey>;

export function localizeRuntimeUpdateError(error: unknown, t: Translator): string {
  const raw = String(error);
  const match = /^runtime_update:([a-z_]+)(?::[\s\S]*)?$/.exec(raw);
  if (!match) return t('versions.updateError.failed');
  const code = match[1] as keyof typeof UPDATE_ERROR_KEYS;
  return t(UPDATE_ERROR_KEYS[code] ?? 'versions.updateError.failed');
}

export function localizeRuntimeTaskError(task: RuntimeTask, t: Translator): string {
  return task.kind === 'update'
    ? localizeRuntimeUpdateError(task.error, t)
    : t('runtimeTasks.downloadFailed');
}

export function canOfferRuntimeUpdate(
  runtime: RuntimeView,
  update: RuntimeUpdateCheck | undefined,
): boolean {
  return Boolean(
    update &&
    (update.status === 'update_available' || update.status === 'unknown_current') &&
    update.has_compatible_assets &&
    runtime.source?.kind === 'github' &&
    runtime.source.repo.trim() !== '',
  );
}
