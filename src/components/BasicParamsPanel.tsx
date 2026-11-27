import { useMemo } from 'react';
import { invoke } from '@tauri-apps/api/core';
import type { PathCandidate, RuntimeView, ServerConfig } from '../types';
import { modelBasename } from '../lib/advanced';
import { pathKey } from '../lib/runtimeUtils';
import { useI18n } from '../i18n';
import { PathField, type PathSuggestion } from './PathField';
import { ModelSelect } from './ModelSelect';

interface Props {
  config: ServerConfig;
  // 检测到的 .gguf 模型文件名列表（不含绝对路径，仅用于下拉框展示）
  models: string[];
  // llama-server 路径候选（后端合并「最近使用」与「各命名配置里用过的路径」）
  serverCandidates: PathCandidate[];
  onForgetServerPath: (path: string) => void;
  // 已登记版本列表：优先合并进 llama-server 路径候选并附带名称与后端提示。
  runtimes: RuntimeView[];
  onOpenVersions: () => void;
  // 模型目录候选：与 llama-server 路径候选同款机制（最近使用 + 命名配置兜底 + 可遗忘）
  modelDirCandidates: PathCandidate[];
  onForgetModelDir: (path: string) => void;
  onChange: (config: ServerConfig) => void;
}

// 目录路径与模型名拼接为完整模型文件路径（llama-server 需要的 --model 参数）。
// 用 / 作分隔符，Windows 与 llama.cpp 均接受。
const joinModelPath = (dir: string, name: string): string => `${dir.replace(/[\\/]$/, '')}/${name}`;

export function BasicParamsPanel({
  config,
  models,
  serverCandidates,
  onForgetServerPath,
  runtimes,
  onOpenVersions,
  modelDirCandidates,
  onForgetModelDir,
  onChange,
}: Props) {
  const { t } = useI18n();
  const serverFilters = [
    { name: t('basic.filterExe'), extensions: ['exe'] },
    { name: t('basic.filterAll'), extensions: ['*'] },
  ];
  const dirSet = !!config.model_dir.trim();
  const selectedBasename = config.model ? modelBasename(config.model) : '';

  // 合并「已登记版本」与「历史路径」：同一可执行路径按 pathKey 去重，已登记版本优先展示在顶部。
  const mergedServerSuggestions = useMemo<PathSuggestion[]>(() => {
    const seen = new Set<string>();
    const list: PathSuggestion[] = [];
    const registeredBadge = t('basic.runtimeRegisteredBadge');
    for (const rt of runtimes) {
      const exe = rt.exe_path.trim();
      if (rt.missing || !exe) continue;
      const key = pathKey(exe);
      if (seen.has(key)) continue;
      seen.add(key);
      list.push({
        path: exe,
        used_by_config: true,
        removable: false,
        label: rt.name,
        badge: rt.backend ? `${registeredBadge} · ${rt.backend}` : registeredBadge,
      });
    }
    for (const cand of serverCandidates) {
      const key = pathKey(cand.path);
      if (seen.has(key)) continue;
      seen.add(key);
      list.push({ ...cand, removable: true });
    }
    return list;
  }, [runtimes, serverCandidates, t]);

  // 选择模型目录：重置已选模型（旧路径在新目录下大概率失效）。
  const handleDirChange = (dir: string) => {
    onChange({ ...config, model_dir: dir, model: '' });
  };
  // 从下拉框选择模型：拼接目录 + 模型名，回填完整路径（仅展示模型名）。
  const handleModelSelect = (name: string) => {
    onChange({ ...config, model: name ? joinModelPath(config.model_dir, name) : '' });
  };
  // 在系统文件管理器中打开当前模型目录（后端 open_path 命令校验存在性并调用 opener）。
  const handleOpenModelDir = async () => {
    try {
      await invoke('open_path', { path: config.model_dir });
    } catch (err) {
      console.error('打开模型目录失败', err);
    }
  };

  return (
    <div className="panel">
      <h2>{t('basic.title')}</h2>
      <div className="fields">
        <PathField
          label={t('basic.serverPath')}
          value={config.llama_server_path}
          filters={serverFilters}
          suggestions={mergedServerSuggestions}
          onRemoveSuggestion={onForgetServerPath}
          onChange={(value) => onChange({ ...config, llama_server_path: value })}
          actionLabel={t('basic.manageVersions')}
          onAction={onOpenVersions}
        />
        <PathField
          label={t('basic.modelDir')}
          value={config.model_dir}
          directory
          suggestions={modelDirCandidates}
          onRemoveSuggestion={onForgetModelDir}
          onChange={handleDirChange}
          onOpen={handleOpenModelDir}
        />
        <div className="field">
          <label>{t('basic.selectModel')}</label>
          <ModelSelect
            models={models}
            value={selectedBasename}
            disabled={!dirSet}
            onSelect={handleModelSelect}
          />
        </div>
        <div className="field">
          <label>{t('basic.host')}</label>
          <input
            value={config.host}
            onChange={(event) => onChange({ ...config, host: event.currentTarget.value })}
          />
        </div>
        <div className="field">
          <label>{t('basic.port')}</label>
          <input
            type="number"
            value={config.port}
            onChange={(event) =>
              onChange({ ...config, port: Number(event.currentTarget.value || 0) })
            }
          />
        </div>
      </div>
      {!config.llama_server_path.trim() && (
        <div className="basic-runtime-tip">
          <span>{t('basic.serverPathEmptyHint')}</span>
          <button type="button" className="source-link" onClick={onOpenVersions}>
            {t('basic.serverPathEmptyLink')}
          </button>
        </div>
      )}
    </div>
  );
}
