import { useEffect, useRef, useState } from 'react';
import { open } from '@tauri-apps/plugin-dialog';
import { useI18n } from '../i18n';
import { pathKey } from '../lib/runtimeUtils';
import type { PathCandidate } from '../types';

interface DialogFilter {
  name: string;
  extensions: string[];
}

export interface PathSuggestion extends PathCandidate {
  label?: string;
  badge?: string;
  removable?: boolean;
}

interface Props {
  label: string;
  value: string;
  onChange: (value: string) => void;
  filters?: DialogFilter[];
  directory?: boolean;
  hint?: string;
  hintTone?: 'default' | 'error';
  // 传入即变成「输入 + 候选」组合框：候选由上层给（已登记版本 + 路径历史），点击回填。
  suggestions?: PathSuggestion[];
  // 「从历史中忘掉」一条：仅对仍能被忘掉的历史路径显示 ×。
  onRemoveSuggestion?: (value: string) => void;
  // 传入则在「浏览」按钮右侧再渲染一个「打开」按钮：路径为空时禁用。
  onOpen?: () => void;
  // 传入则在「浏览」按钮右侧渲染额外快捷按钮（如跳转「版本管理」）。
  actionLabel?: string;
  onAction?: () => void;
}

// 按已输入内容做子串过滤，并排除与当前值指向同一文件的那条。
// 空输入不过滤：直接给出全部候选。
function filterCandidates(suggestions: PathSuggestion[], query: string): PathSuggestion[] {
  const typed = pathKey(query);
  const typedRaw = query.trim().toLowerCase();
  return suggestions.filter((item) => {
    const key = pathKey(item.path);
    if (key === typed) return false;
    if (typed === '') return true;
    return (
      key.includes(typed) ||
      (item.label?.toLowerCase().includes(typedRaw) ?? false) ||
      (item.badge?.toLowerCase().includes(typedRaw) ?? false)
    );
  });
}

// 通过 Tauri 官方 dialog 插件打开系统原生对话框，回填真实绝对路径。
// directory=true 时打开目录选择（用于模型目录）；否则打开文件选择。
// 前端只负责触发原生能力并把结果交回上层，不在此实现任何文件读写逻辑（严守分层）。
export function PathField({
  label,
  value,
  onChange,
  filters,
  directory,
  hint,
  hintTone,
  suggestions,
  onRemoveSuggestion,
  onOpen,
  actionLabel,
  onAction,
}: Props) {
  const { t } = useI18n();
  const [showList, setShowList] = useState(false);
  const boxRef = useRef<HTMLDivElement | null>(null);
  const candidates = suggestions ? filterCandidates(suggestions, value) : [];

  // 点击组件外部时收起候选列表（与模型下拉同一套交互）。
  useEffect(() => {
    if (!showList) return;
    const onDown = (event: MouseEvent) => {
      if (boxRef.current && !boxRef.current.contains(event.target as Node)) {
        setShowList(false);
      }
    };
    document.addEventListener('mousedown', onDown);
    return () => document.removeEventListener('mousedown', onDown);
  }, [showList]);

  const pick = async () => {
    const selected = directory
      ? await open({ directory: true })
      : await open({ multiple: false, filters });
    if (typeof selected === 'string') {
      onChange(selected);
    }
  };

  return (
    <div className="field">
      <label>{label}</label>
      <div className="field-path" ref={boxRef}>
        <input
          value={value}
          onChange={(event) => {
            onChange(event.currentTarget.value);
            setShowList(true);
          }}
          onFocus={() => setShowList(true)}
          onKeyDown={(event) => {
            if (event.key === 'Escape') setShowList(false);
          }}
        />
        <button type="button" className="browse-btn" onClick={pick}>
          {t('common.browse')}
        </button>
        {onOpen && (
          <button type="button" className="browse-btn" disabled={!value.trim()} onClick={onOpen}>
            {t('common.open')}
          </button>
        )}
        {actionLabel && onAction && (
          <button type="button" className="browse-btn" onClick={onAction}>
            {actionLabel}
          </button>
        )}
        {showList && candidates.length > 0 && (
          <ul className="path-suggest">
            {candidates.map((item) => (
              <li key={item.path} className="path-suggest-item">
                <button
                  type="button"
                  className={`path-suggest-text${item.label ? ' path-suggest-text--rich' : ''}`}
                  title={item.path}
                  onClick={() => {
                    onChange(item.path);
                    setShowList(false);
                  }}
                >
                  {item.label ? (
                    <>
                      <span className="path-suggest-head">
                        <span className="path-suggest-label">{item.label}</span>
                        {item.badge && <span className="path-suggest-badge">{item.badge}</span>}
                      </span>
                      <span className="path-suggest-sub">{item.path}</span>
                    </>
                  ) : (
                    item.path
                  )}
                </button>
                {onRemoveSuggestion && item.removable !== false && !item.used_by_config && (
                  <button
                    type="button"
                    className="path-suggest-remove"
                    title={t('common.forgetCandidate')}
                    aria-label={t('common.forgetCandidate')}
                    // 不阻止默认行为的话，输入框会先失焦、列表随即被「点外部」逻辑收起，
                    // 这次「移除」就永远点不到。
                    onMouseDown={(event) => event.preventDefault()}
                    onClick={() => onRemoveSuggestion(item.path)}
                  >
                    ×
                  </button>
                )}
              </li>
            ))}
          </ul>
        )}
      </div>
      {hint && (
        <div className={`field-hint${hintTone === 'error' ? ' field-hint-error' : ''}`}>{hint}</div>
      )}
    </div>
  );
}
