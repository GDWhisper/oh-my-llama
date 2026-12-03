import { useEffect, useRef, useState } from 'react';
import { useI18n } from '../i18n';
import { formatBytes } from '../lib/runtimeUtils';
import type { RuntimeUpdateAssets, RuntimeView, SourceAsset } from '../types';
import { Button } from './Button';

interface Props {
  runtime: RuntimeView;
  tag: string;
  // 打开弹窗前 startUpdate 已取到的候选列表，直接复用，避免重复请求 GitHub。
  initial: RuntimeUpdateAssets;
  listUpdateAssets: (id: string, tag: string) => Promise<RuntimeUpdateAssets>;
  onConfirm: (assetName: string) => void;
  onClose: () => void;
}

// 默认选中：能唯一确定用 auto_name；否则优先与当前已装版本一致的包，再退到列表首位。
function pickDefaultAsset(result: RuntimeUpdateAssets): string {
  return (
    result.auto_name ||
    result.assets.find((asset) => asset.current)?.name ||
    result.assets[0]?.name ||
    ''
  );
}

// 更新前的安装包选择：当前版本的身份线索（后端/指令集）不足以唯一确定新包时，
// 由用户在这里明确选择，避免静默装成另一个 CUDA 版本或后端。
export function RuntimeAssetChoiceDialog({
  runtime,
  tag,
  initial,
  listUpdateAssets,
  onConfirm,
  onClose,
}: Props) {
  const { t } = useI18n();
  const dialogRef = useRef<HTMLDialogElement>(null);
  const [assets, setAssets] = useState<SourceAsset[] | null>(initial.assets);
  const [assetName, setAssetName] = useState(pickDefaultAsset(initial));
  const [error, setError] = useState(
    initial.assets.length === 0 ? t('versions.assetChoiceEmpty') : '',
  );
  const [reload, setReload] = useState(0);

  useEffect(() => {
    const dialog = dialogRef.current;
    if (dialog && !dialog.open) dialog.showModal();
  }, []);

  // 仅在用户点重试时重新请求；首次打开直接用传入的候选。
  useEffect(() => {
    if (reload === 0) return;
    let disposed = false;
    setAssets(null);
    setError('');
    listUpdateAssets(runtime.id, tag)
      .then((result) => {
        if (disposed) return;
        if (result.assets.length === 0) {
          setError(t('versions.assetChoiceEmpty'));
          return;
        }
        setAssets(result.assets);
        setAssetName(pickDefaultAsset(result));
      })
      .catch((err) => {
        if (!disposed) setError(String(err));
      });
    return () => {
      disposed = true;
    };
  }, [runtime.id, tag, reload, listUpdateAssets, t]);

  return (
    <dialog
      ref={dialogRef}
      className="modal runtime-update-modal"
      aria-labelledby="runtime-asset-choice-title"
      onCancel={(event) => {
        event.preventDefault();
        onClose();
      }}
    >
      <div className="modal-title" id="runtime-asset-choice-title">
        {t('versions.assetChoiceTitle', { name: runtime.name, tag })}
      </div>
      <div className="modal-body">
        <p className="modal-hint">{t('versions.assetChoiceHint')}</p>
        {error && (
          <div className="runtime-scan-warn" role="alert">
            {error}
          </div>
        )}
        {!assets && !error && <div className="source-busy">{t('versions.assetChoiceLoading')}</div>}
        {assets && (
          <div className="source-assets">
            {assets.map((asset) => {
              const labelText =
                !asset.label || asset.label === 'generic' ? t('source.generic') : asset.label;
              return (
                <label
                  key={asset.name}
                  className={`source-asset${asset.name === assetName ? ' active' : ''}`}
                >
                  <input
                    type="radio"
                    name="update-asset"
                    checked={asset.name === assetName}
                    onChange={() => setAssetName(asset.name)}
                  />
                  <span className="source-asset-main">
                    <span className="source-asset-label">
                      {labelText}
                      {asset.current && (
                        <span className="source-badge source-badge--installed">
                          {t('versions.assetChoiceCurrent')}
                        </span>
                      )}
                    </span>
                    <span className="source-asset-name" title={asset.name}>
                      {asset.name}
                    </span>
                  </span>
                  <span className="source-asset-size-col">
                    <span className="source-asset-size">{formatBytes(asset.size)}</span>
                    {asset.extra_size > 0 && (
                      <span className="source-asset-extra">
                        {t('source.extraSize', { size: formatBytes(asset.extra_size) })}
                      </span>
                    )}
                  </span>
                </label>
              );
            })}
          </div>
        )}
      </div>
      <div className="modal-actions">
        <Button variant="secondary" type="button" onClick={onClose}>
          {t('common.cancel')}
        </Button>
        {error && !assets ? (
          <Button type="button" onClick={() => setReload((value) => value + 1)}>
            {t('runtimeTasks.retry')}
          </Button>
        ) : (
          <Button
            type="button"
            disabled={!assets || !assetName}
            onClick={() => onConfirm(assetName)}
          >
            {t('versions.assetChoiceConfirm')}
          </Button>
        )}
      </div>
    </dialog>
  );
}
