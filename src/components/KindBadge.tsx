import { useI18n, type MessageKey } from '../i18n';

type Kind = 'official' | 'fork' | 'custom';

const KIND_LABELS: Record<Kind, MessageKey> = {
  official: 'versions.kind.official',
  fork: 'versions.kind.fork',
  custom: 'versions.kind.custom',
};

function normalizeKind(kind: string): Kind {
  return kind === 'official' || kind === 'fork' ? kind : 'custom';
}

interface Props {
  kind: string;
  /** 传了就渲染成可切换分类的下拉徽标，否则是只读徽标。 */
  onChange?: (kind: string) => void;
}

/**
 * llama.cpp 版本分类徽标：官方 / 分支 / 自定义。
 * 只读和可切换共用同一套内边距、字重与高度，避免各页面各写一份后尺寸漂移。
 */
export function KindBadge({ kind, onChange }: Props) {
  const { t } = useI18n();
  const value = normalizeKind(kind);

  if (!onChange) {
    return <span className={`kind-badge ${value}`}>{t(KIND_LABELS[value])}</span>;
  }

  return (
    <span className={`kind-badge kind-badge--select ${value}`}>
      <select
        className="kind-badge-select"
        value={value}
        aria-label={t('versions.changeKind')}
        title={t('versions.changeKind')}
        onChange={(event) => onChange(event.currentTarget.value)}
      >
        <option value="official">{t(KIND_LABELS.official)}</option>
        <option value="fork">{t(KIND_LABELS.fork)}</option>
        <option value="custom">{t(KIND_LABELS.custom)}</option>
      </select>
      <span className="kind-badge-chevron" aria-hidden="true" />
    </span>
  );
}
