import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { useI18n } from '../i18n';
import { Button } from './Button';
import type { GithubAuthCheckResult, GithubAuthStatus, GithubRateLimit } from '../types';

interface Props {
  open: boolean;
  /** 紧凑模式用于「下载并安装版本」弹窗内嵌：默认折叠为单行状态，限流报错或点击展开后显示操作区。 */
  compact?: boolean;
  forceExpanded?: boolean;
  disabled?: boolean;
  onAuthorized?: (result: GithubAuthCheckResult) => void;
  onCleared?: () => void;
}

type BusyAction = 'gh' | 'token' | 'check' | 'clear' | 'auto' | null;

/**
 * GitHub API 认证面板（设置浮窗与下载弹窗共用）：
 * 支持「授权读取本机 gh auth」（仅内存缓存 token，不落盘）与「手动输入 GitHub Token」两种模式，
 * 以及配额检测与一键清除。
 */
export function GithubAuthPanel({
  open,
  compact = false,
  forceExpanded = false,
  disabled = false,
  onAuthorized,
  onCleared,
}: Props) {
  const { t } = useI18n();
  const [status, setStatus] = useState<GithubAuthStatus | null>(null);
  const [rateLimit, setRateLimit] = useState<GithubRateLimit | null>(null);
  const [tokenInput, setTokenInput] = useState('');
  const [busy, setBusy] = useState<BusyAction>(null);
  const [okMessage, setOkMessage] = useState('');
  const [warning, setWarning] = useState('');
  const [error, setError] = useState('');
  const [expanded, setExpanded] = useState(false);
  const activeRef = useRef(false);

  useEffect(() => {
    activeRef.current = open;
    if (!open) return;
    setRateLimit(null);
    setTokenInput('');
    setBusy(null);
    setOkMessage('');
    setWarning('');
    setError('');
    setExpanded(false);
    invoke<GithubAuthStatus>('get_github_auth_status')
      .then((next) => {
        if (activeRef.current) setStatus(next);
      })
      .catch((err) => {
        if (activeRef.current) setError(String(err));
      });
    return () => {
      activeRef.current = false;
    };
  }, [open]);

  const mode = status?.mode ?? 'none';
  const autoAuthorize = Boolean(status?.auto_authorize_gh);
  const statusText =
    mode === 'gh_cli'
      ? t('githubAuth.statusGhCli')
      : mode === 'token'
        ? t('githubAuth.statusToken', { preview: status?.token_preview || '••••' })
        : t('githubAuth.statusNone');

  const isDisabled = disabled || busy !== null;
  const showControls = !compact || expanded || forceExpanded || Boolean(warning);

  const toggleAutoAuthorize = async () => {
    const next = !autoAuthorize;
    setBusy('auto');
    setOkMessage('');
    setWarning('');
    setError('');
    try {
      const nextStatus = await invoke<GithubAuthStatus>('set_github_auto_authorize', {
        enabled: next,
      });
      if (!activeRef.current) return;
      setStatus(nextStatus);
      setRateLimit(null);
      setOkMessage(t(next ? 'githubAuth.autoEnabled' : 'githubAuth.autoDisabled'));
    } catch (err) {
      if (activeRef.current) setError(String(err));
    } finally {
      if (activeRef.current) setBusy(null);
    }
  };

  const authorizeGh = async () => {
    setBusy('gh');
    setOkMessage('');
    setWarning('');
    setError('');
    try {
      const result = await invoke<GithubAuthCheckResult>('authorize_gh_cli');
      if (!activeRef.current) return;
      setStatus(result.status);
      setRateLimit(result.rate_limit);
      setWarning(result.warning);
      setOkMessage(t('githubAuth.ghAuthorized'));
      onAuthorized?.(result);
    } catch (err) {
      if (activeRef.current) setError(String(err));
    } finally {
      if (activeRef.current) setBusy(null);
    }
  };

  const saveToken = async () => {
    if (!tokenInput.trim()) return;
    setBusy('token');
    setOkMessage('');
    setWarning('');
    setError('');
    try {
      const result = await invoke<GithubAuthCheckResult>('save_github_token', {
        token: tokenInput,
      });
      if (!activeRef.current) return;
      setStatus(result.status);
      setRateLimit(result.rate_limit);
      setWarning(result.warning);
      setTokenInput('');
      setOkMessage(t('githubAuth.tokenSaved'));
      onAuthorized?.(result);
    } catch (err) {
      if (activeRef.current) setError(String(err));
    } finally {
      if (activeRef.current) setBusy(null);
    }
  };

  const checkQuota = async () => {
    setBusy('check');
    setOkMessage('');
    setWarning('');
    setError('');
    try {
      const result = await invoke<GithubAuthCheckResult>('check_github_auth');
      if (!activeRef.current) return;
      setStatus(result.status);
      setRateLimit(result.rate_limit);
      setWarning(result.warning);
    } catch (err) {
      if (activeRef.current) setError(String(err));
    } finally {
      if (activeRef.current) setBusy(null);
    }
  };

  const clearAuth = async () => {
    setBusy('clear');
    setOkMessage('');
    setWarning('');
    setError('');
    try {
      const next = await invoke<GithubAuthStatus>('clear_github_auth');
      if (!activeRef.current) return;
      setStatus(next);
      setRateLimit(null);
      setTokenInput('');
      setOkMessage(t('githubAuth.cleared'));
      onCleared?.();
    } catch (err) {
      if (activeRef.current) setError(String(err));
    } finally {
      if (activeRef.current) setBusy(null);
    }
  };

  const controls = (
    <>
      {!compact && (
        <>
          <label className="settings-option-row">
            <input
              type="checkbox"
              className="settings-checkbox"
              checked={autoAuthorize}
              disabled={isDisabled}
              onChange={() => void toggleAutoAuthorize()}
            />
            <span className="settings-check-label">{t('githubAuth.autoAuthorize')}</span>
          </label>
          <p className="source-hint">{t('githubAuth.autoAuthorizeHint')}</p>
        </>
      )}
      <div className="github-auth-actions">
        <Button
          variant="secondary"
          type="button"
          disabled={isDisabled}
          onClick={() => void authorizeGh()}
        >
          {busy === 'gh'
            ? t('githubAuth.authorizing')
            : mode === 'gh_cli'
              ? t('githubAuth.refreshGh')
              : t('githubAuth.authorizeGh')}
        </Button>
        {!compact && (
          <Button
            variant="secondary"
            type="button"
            disabled={isDisabled}
            onClick={() => void checkQuota()}
          >
            {busy === 'check' ? t('githubAuth.checking') : t('githubAuth.checkQuota')}
          </Button>
        )}
        {mode !== 'none' && (
          <Button
            variant="secondary"
            type="button"
            disabled={isDisabled}
            onClick={() => void clearAuth()}
          >
            {t('githubAuth.clear')}
          </Button>
        )}
      </div>

      <div className="settings-proxy-row">
        <input
          className="settings-proxy-input"
          type="password"
          autoComplete="off"
          placeholder={t('githubAuth.tokenPlaceholder')}
          value={tokenInput}
          disabled={isDisabled}
          onChange={(event) => {
            setTokenInput(event.target.value);
            setError('');
            setOkMessage('');
          }}
          onKeyDown={(event) => {
            if (event.key === 'Enter' && tokenInput.trim() && !isDisabled) {
              event.preventDefault();
              void saveToken();
            }
          }}
        />
        <Button
          variant="secondary"
          type="button"
          disabled={isDisabled || !tokenInput.trim()}
          onClick={() => void saveToken()}
        >
          {busy === 'token' ? t('githubAuth.savingToken') : t('githubAuth.saveToken')}
        </Button>
      </div>

      {okMessage && <div className="settings-proxy-ok">{okMessage}</div>}
      {warning && <div className="github-auth-warn">{warning}</div>}
      {error && <div className="settings-proxy-err">{error}</div>}
    </>
  );

  if (compact) {
    return (
      <div className={`github-auth-compact${forceExpanded ? ' github-auth-compact--alert' : ''}`}>
        <div className="github-auth-compact-head">
          <span className="github-auth-compact-status">
            <span className="github-auth-compact-label">{t('githubAuth.compactLabel')}</span>
            <span>{statusText}</span>
            {rateLimit && (
              <span className="github-auth-quota">
                {t('githubAuth.quota', {
                  remaining: rateLimit.remaining,
                  limit: rateLimit.limit,
                })}
              </span>
            )}
          </span>
          {!forceExpanded && (
            <button
              type="button"
              className="source-link"
              disabled={disabled}
              onClick={() => setExpanded((prev) => !prev)}
            >
              {expanded ? t('githubAuth.collapse') : t('githubAuth.manage')}
            </button>
          )}
        </div>
        {forceExpanded && <div className="github-auth-quick-tip">{t('githubAuth.quickTip')}</div>}
        {showControls && <div className="github-auth-compact-body">{controls}</div>}
      </div>
    );
  }

  return (
    <div className="github-auth-panel">
      <div className="github-auth-status-row">
        <span className={`github-auth-pill${mode !== 'none' ? ' active' : ''}`}>{statusText}</span>
        {rateLimit && (
          <span className="github-auth-quota">
            {t('githubAuth.quota', {
              remaining: rateLimit.remaining,
              limit: rateLimit.limit,
            })}
          </span>
        )}
      </div>
      {controls}
    </div>
  );
}
