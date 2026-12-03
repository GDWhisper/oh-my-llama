import { useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { useServer } from './hooks/useServer';
import { useRuntimes } from './hooks/useRuntimes';
import { useRuntimeUpdateChecks } from './hooks/useRuntimeUpdateChecks';
import { useRuntimeTasks } from './hooks/useRuntimeTasks';
import { pathKey } from './lib/runtimeUtils';
import { ControlPanel } from './components/ControlPanel';
import { LogPanel } from './components/LogPanel';
import { BasicParamsPanel } from './components/BasicParamsPanel';
import { AdvancedParamsPanel, type ExtraArgList } from './components/AdvancedParamsPanel';
import { RawParams } from './components/RawParams';
import { IconButton } from './components/IconButton';
import { ConfigManager } from './components/ConfigManager';
import { configToCommand, splitExtraArg, type ApplyPlan } from './lib/parseArgs';
import { listenGuarded } from './lib/listenGuarded';
import { serverStatusState } from './lib/statusState';
import { useI18n } from './i18n';
import { SettingsDialog } from './components/SettingsDialog';
import { VersionsView } from './components/VersionsView';
import { UpdateDialog } from './components/UpdateDialog';
import { UpdateToast } from './components/UpdateToast';
import { Toast } from './components/Toast';
import { ConfirmDialog } from './components/ConfirmDialog';
import { CloseBehaviorDialog } from './components/CloseBehaviorDialog';
import { RuntimeTaskBadge, RuntimeTaskBar } from './components/RuntimeTaskBar';
import { KeepAwakeCustomDialog } from './components/KeepAwakeCustomDialog';
import { MetricsPanel } from './components/MetricsPanel';
import { TitleBar } from './components/TitleBar';
import { useUpdater } from './hooks/useUpdater';
import type { AppSettings } from './types';
import { applyUiTheme, normalizeUiTheme } from './lib/uiTheme';
import './App.css';

// 复制到剪切板：优先 navigator.clipboard（安全上下文），失败时回退 execCommand。
async function copyToClipboard(text: string): Promise<boolean> {
  try {
    if (navigator.clipboard?.writeText) {
      await navigator.clipboard.writeText(text);
      return true;
    }
  } catch {
    // 落到下方回退
  }
  try {
    const ta = document.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.top = '-9999px';
    ta.style.opacity = '0';
    document.body.appendChild(ta);
    ta.focus();
    ta.select();
    const ok = document.execCommand('copy');
    document.body.removeChild(ta);
    return ok;
  } catch {
    return false;
  }
}

// 轻量周期自动检查间隔（毫秒）：默认 6 小时。程序常驻时按此间隔再查一次，
// 避免只靠启动时那一次导致常驻用户永远收不到更新提醒。
const AUTO_CHECK_INTERVAL_MS = 6 * 60 * 60 * 1000;

export default function App() {
  // 更新（方案 A）：手动检查、下载可见且可取消、安装需显式确认。
  const { t } = useI18n();
  const server = useServer();
  // 在顶层持有版本列表：运行页与版本页共用同一份实时数据，切页无闪烁且增删改立即同步。
  const runtimesState = useRuntimes();
  // 更新检查结果同样挂在顶层：切页卸载版本视图不丢已查到的结果。
  const updateChecksState = useRuntimeUpdateChecks(runtimesState.runtimes);
  // 更新（方案 A）：手动检查、下载可见且可取消、安装需显式确认。
  const updater = useUpdater();
  // 一级视图：运行（配置/日志）与版本（运行时登记表）。
  // 两个视图共用 header 与 useServer：切到版本页时服务状态轮询与日志接收不中断。
  const [view, setView] = useState<'run' | 'versions'>('run');

  // 任务栏小窗是原生自绘（没有 webview，也就没有 i18n 环境）：标签由本窗口按当前语言
  // 注入，后端在收到之前用中文兜底。t 随语言变化换引用，故切语言会重推一次。
  useEffect(() => {
    invoke('set_taskbar_metrics_labels', {
      cpu: t('metrics.cpu'),
      mem: t('metrics.memory'),
      gpu: t('metrics.gpu'),
      vram: t('metrics.vram'),
    }).catch(() => {});
  }, [t]);

  const {
    config,
    configEpoch,
    isDirty,
    status,
    unresponsive,
    logs,
    perf,
    error,
    toast,
    showToast,
    dismissToast,
    models,
    modelMissing,
    modelSize,
    saving,
    starting,
    stopping,
    adjustingAdvanced,
    previewUrl,
    advancedFlashAttn,
    advancedThreads,
    advancedBatchSize,
    advancedPredict,
    availableAdvancedOptions,
    enabledAdvancedKeys,
    disabledAdvancedKeys,
    configs,
    defaultConfig,
    activeName,
    renameTarget,
    nameDialog,
    nameDialogModelName,
    selectConfig,
    requestCreateEmpty,
    requestSaveAsNew,
    requestRename,
    confirmName,
    cancelName,
    deleteConfig,
    setConfig,
    applyEnabled,
    setAdjustingAdvanced,
    handleSave,
    saveRuntimeToActive,
    reloadConfigsAfterMigrate,
    handleStart,
    handleStop,
    handleOpenPreview,
    handleClearLogs,
    addAdvancedKey,
    removeAdvancedKey,
    toggleDisableKey,
    clearAdvanced,
    setAdvancedEnabled,
    registry,
    serverCandidates,
    forgetServerPath,
    modelDirCandidates,
    forgetModelDir,
    addStructuredKey,
    removeStructuredKey,
    setStructuredValue,
    toggleDisableStructuredKey,
  } = server;

  // 配置管理卡片（.config-manager）吸顶在侧栏最顶端（top:0）。高级参数卡片与原始参数
  // 卡片的标题也要吸顶（原始参数仅编辑态吸顶，只读态保持现状），但不能与之重叠——因此
  // 把它们吸顶在配置管理卡片「正下方」。这里量出配置管理卡片的实时高度写入 CSS 变量
  // --config-manager-h，供 .advanced-panel 与 .raw-params.editing 的 .section-header
  // 的 top 使用。用 ResizeObserver 跟随其内容高度变化（如布局回流），不影响卡片本身。
  // 注意：App 有加载门控（config 为 null 时只渲染「加载中」），首次挂载时 ConfigManager
  // 尚未进入 DOM，故以 configReady 为依赖——仅在 config 就绪、ConfigManager 已挂载后才
  // 测量并写变量；若用 [] 依赖会提前跑一次拿到 null 后永不重试，--config-manager-h 始终
  // 为空、top 回退 0、标题被配置管理卡片压住（看似"没吸顶"）。
  const configReady = config != null;
  useEffect(() => {
    if (!configReady || view !== 'run') return;
    const el = document.querySelector<HTMLElement>('.config-manager');
    if (!el) return;
    const apply = () => {
      document.documentElement.style.setProperty('--config-manager-h', `${el.offsetHeight}px`);
    };
    apply();
    const observer = new ResizeObserver(apply);
    observer.observe(el);
    return () => observer.disconnect();
  }, [configReady, view]);

  // 切配置守卫：当前有未保存改动时，先弹二次确认而非静默丢弃（脏数据提示）。
  const [pendingSelect, setPendingSelect] = useState<string | null>(null);
  const requestSelect = (name: string) => {
    if (isDirty) {
      setPendingSelect(name);
      return;
    }
    selectConfig(name);
  };

  // 恢复为当前选中配置的已保存版本：有未保存改动时弹确认（避免误点丢改动），
  // 否则直接回滚（此时回滚是无害的同配置重载）。按钮在干净时 disabled，故通常只脏时触发。
  const [pendingRestore, setPendingRestore] = useState(false);
  const requestRestore = () => {
    if (!isDirty) {
      selectConfig(activeName);
      return;
    }
    setPendingRestore(true);
  };

  // （追加参数提醒弹窗已移除：原始参数卡片改为实时回写，不再区分覆盖/追加）

  // 设置浮窗开关：齿轮图标触发，承载语言等偏好设置。
  const [showSettings, setShowSettings] = useState(false);

  // 界面风格：启动时读 settings.json 并写 html[data-theme]（index.html 默认 parchment，
  // 避免首屏闪白；后端返回后再校准，用户选过 default 会立刻切回）。
  useEffect(() => {
    let alive = true;
    invoke<AppSettings>('read_settings')
      .then((s) => {
        if (alive) applyUiTheme(normalizeUiTheme(s.ui_theme));
      })
      .catch(() => {
        applyUiTheme('parchment');
      });
    return () => {
      alive = false;
    };
  }, []);

  // 轻量周期自动检查：程序长时间不关闭时也按固定间隔再查一次（默认 6 小时），
  // 避免「只靠启动时那一次」导致常驻用户永远收不到更新提醒。
  // 仅当设置开启、且当前无待处理更新时联网；已知有待处理更新（徽标已显示）则跳过，
  // 避免重复弹提示。间隔为可调常量（见文件顶部 AUTO_CHECK_INTERVAL_MS）。
  // updater.check 由 useCallback 保持稳定：抽取为本地常量，使 effect 依赖稳定、
  // 不被每次渲染重建的 updater 对象干扰（避免定时器被反复重建）。
  const autoCheck = updater.check;
  // 启动检查只跑一次（ref 防重复触发）。
  const didAutoCheck = useRef(false);
  useEffect(() => {
    if (didAutoCheck.current) return;
    didAutoCheck.current = true;
    let alive = true;
    invoke<AppSettings>('read_settings')
      .then((s) => {
        if (alive && s.auto_check_updates) autoCheck(true);
      })
      .catch(() => {});
    return () => {
      alive = false;
    };
  }, [autoCheck]);

  useEffect(() => {
    const id = setInterval(() => {
      invoke<AppSettings>('read_settings')
        .then((s) => {
          if (s.auto_check_updates) autoCheck(true);
        })
        .catch(() => {});
    }, AUTO_CHECK_INTERVAL_MS);
    return () => clearInterval(id);
  }, [autoCheck]);

  // 托盘菜单文案：i18n 真源在前端，语言切换时（t 仅随 lang 变化）重新下发。
  // 四段顶层文案 + 「阻止休眠」子菜单九项（顺序须与后端 KEEP_AWAKE_PRESETS 一致）。
  // 后端在托盘尚未就绪时静默忽略；StrictMode 双挂载会连发两次 invoke，后端以
  // TRAY_MENU_REBUILD 锁串行化菜单重建，保证静态句柄与托盘实际挂上的菜单一致。
  // 复选项勾选态由后端读 settings.json 真源，此处只下发文案。
  useEffect(() => {
    invoke('set_tray_labels', {
      show: t('tray.show'),
      metrics: t('tray.metrics'),
      quit: t('tray.quit'),
      keepAwake: t('tray.keepAwake'),
      keepAwakeItems: [
        t('tray.keepAwakeOff'),
        t('tray.keepAwakeForever'),
        t('tray.keepAwake30m'),
        t('tray.keepAwake1h'),
        t('tray.keepAwake2h'),
        t('tray.keepAwake3h'),
        t('tray.keepAwake6h'),
        t('tray.keepAwake12h'),
        t('tray.keepAwakeCustom'),
      ],
      // 后端会校验子菜单文案数量；数量不符时整单失败，这里必须让错误可见，
      // 否则前端静默吞掉后菜单停在旧版本，排查无从下手。
    }).catch((err) => console.error('托盘文案下发失败', err));
  }, [t]);

  // 关闭行为询问：用户未选择过关闭偏好时，点窗口 X 由后端 emit 触发。
  // 监听随组件卸载解除（StrictMode 挂载-卸载-挂载后不留残留回调）。
  const [closePromptOpen, setClosePromptOpen] = useState(false);
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    listen('window-close-prompt', () => setClosePromptOpen(true)).then((u) => {
      if (disposed) u();
      else unlisten = u;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);
  // 弹窗决策落点：remember 时后端固化偏好；「退出」路径上后端停服并退出进程，
  // invoke 无响应属预期，故 catch 吞掉连接中断类错误。
  const resolveClosePrompt = (minimize: boolean, remember: boolean) => {
    setClosePromptOpen(false);
    invoke('resolve_close_choice', { minimize, remember }).catch(() => {});
  };

  const [runtimeExitPromptOpen, setRuntimeExitPromptOpen] = useState(false);
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    listenGuarded(
      'runtime-task-exit-prompt',
      () => setRuntimeExitPromptOpen(true),
      () => disposed,
    ).then((stop) => {
      if (stop) unlisten = stop;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  const resolveRuntimeExitPrompt = () => {
    setRuntimeExitPromptOpen(false);
    runtimeTasks.shutdown();
    invoke('resolve_close_choice', { minimize: false, remember: false, force: true }).catch(
      () => {},
    );
  };

  // 托盘「自定义…」：原生菜单没有输入框，后端点该项时唤起主窗并 emit，这里弹输入弹窗。
  const [keepAwakeCustomOpen, setKeepAwakeCustomOpen] = useState(false);
  useEffect(() => {
    let disposed = false;
    let unlisten: (() => void) | undefined;
    listenGuarded(
      'keep-awake://custom',
      () => setKeepAwakeCustomOpen(true),
      () => disposed,
    ).then((u) => {
      if (u) unlisten = u;
    });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, []);

  // 「分享配置」：复制当前选中配置的【已落盘快照】（不含未保存改动）。
  // 快照取 default 模板(defaultConfig) 或 命名配置(configs[activeName])，
  // 与 live config 区分——编辑中未保存的改动不会进入分享内容。
  // 与原始参数卡片【复制】(复制框内 live 当前态) 形成对照。
  const shareConfig = async () => {
    const saved = activeName === 'default' ? defaultConfig : configs[activeName];
    const source = saved ?? config;
    if (!source) {
      return;
    }
    const text = configToCommand(source, registry);
    const name = activeName === 'default' ? t('config.default') : activeName;
    const ok = await copyToClipboard(text);
    showToast(
      ok ? t('app.share.copiedNamed', { name }) : t('app.share.copyFailed'),
      ok ? 'success' : 'error',
    );
  };

  // 版本页「应用 / 应用并保存」：
  // 命名配置直接写入并保存 configs.toml；默认配置只读，写入编辑区并提示用户回运行页另存。
  const applyRuntime = async (exePath: string) => {
    if (!config) return;
    if (activeName === 'default') {
      setConfig((current) => (current ? { ...current, llama_server_path: exePath } : current));
      showToast(t('versions.appliedDefault'), 'info');
      return;
    }
    try {
      await saveRuntimeToActive(exePath);
      void runtimesState.refresh();
      const runningDiffers =
        !!status?.managed &&
        status.exe_path.trim() !== '' &&
        pathKey(status.exe_path) !== pathKey(exePath);
      if (runningDiffers) {
        showToast(t('versions.appliedSavedRestart', { name: activeName }), 'info');
      } else {
        showToast(t('versions.appliedSaved', { name: activeName }), 'success');
      }
    } catch (err) {
      showToast(String(err), 'error');
    }
  };

  const runtimeTasks = useRuntimeTasks({
    updateVersion: runtimesState.updateVersion,
    onUpdateSucceeded: (result) => {
      // 原地更新：版本目录与启动程序路径不变，配置无需重新加载或改写。
      const tag = result.runtime.source?.tag ?? '';
      showToast(
        result.warning
          ? t('versions.updatedWithWarning', { tag, warning: result.warning })
          : t('versions.updatedTo', { tag }),
        result.warning ? 'info' : 'success',
      );
    },
    onDownloadSucceeded: async (result) => {
      await runtimesState.refresh();
      showToast(
        result.warning
          ? t('versions.downloadedWithWarning', {
              name: result.runtime.name,
              warning: result.warning,
            })
          : t('versions.downloaded', { name: result.runtime.name }),
        result.warning ? 'info' : 'success',
      );
    },
  });

  useEffect(() => {
    invoke('set_runtime_queue_active', { active: runtimeTasks.hasActiveTasks }).catch(() => {});
  }, [runtimeTasks.hasActiveTasks]);

  const [runTaskDismissed, setRunTaskDismissed] = useState(false);

  const openVersionsView = () => {
    setView('versions');
    void runtimesState.refresh();
    void invoke('ensure_github_auto_auth').catch(() => {});
  };

  // 把解析出的套用计划真正写入配置：已知 flag 落到对应字段并启用高级键，
  // 未知 flag 以自定义参数（extra_args）原样进入启动命令。
  // 编辑态统一以覆盖方式实时回写配置（含必要参数一并套用，复原按钮负责回退）。
  const applyPlan = (plan: ApplyPlan) => {
    setConfig((current) => {
      if (!current) return current;
      const next = { ...current, ...plan.patch };
      // -m/--model 附带推导 model_dir，让下拉框仍能定位到模型所在目录。
      if (plan.patch.model !== undefined) {
        const v = plan.patch.model as string;
        const idx = Math.max(v.lastIndexOf('/'), v.lastIndexOf('\\'));
        next.model_dir = idx > 0 ? v.slice(0, idx) : current.model_dir;
      }
      const enabledSet = new Set(current.enabled_advanced_params);
      plan.enable.forEach((key) => enabledSet.add(key));
      next.enabled_advanced_params = [...enabledSet];
      next.extra_args = plan.extraArgs;
      // 命中注册表的官方参数升级为结构化高级参数：整份重算（与 extra_args 同语义），
      // 未出现在本次命令里的结构化参数视为已移除，避免残留旧值静默生效。
      next.enabled_structured_params = plan.enableStructured;
      next.structured_params = plan.structured;
      // 套用粘帖命令是「重算整份自定义参数」，临时禁用态无意义：禁用列表一并清空，
      // 避免残留的禁用标记与本次套用结果脱节。
      next.disabled_advanced_params = [];
      next.disabled_extra_args = [];
      next.disabled_structured_params = [];
      return next;
    });
    setAdvancedEnabled((current) => {
      const next = { ...current };
      plan.enable.forEach((key) => {
        next[key] = true;
      });
      return next;
    });
  };

  // （handleAppend 已移除：原始参数卡片编辑态统一覆盖回写，不再区分追加模式）

  // 自定义参数的归属列表：'enabled' 写入启动命令行，'disabled' 仅保留文本。

  // 移除某个自定义参数（按扁平数组里的起始下标，连同其值一并删掉）。
  const removeExtraArg = (list: ExtraArgList, start: number) => {
    setConfig((current) => {
      if (!current) return current;
      const key = list === 'enabled' ? 'extra_args' : 'disabled_extra_args';
      return {
        ...current,
        [key]: current[key].filter((_, i) => i < start || i >= start + 2),
      };
    });
  };

  // 编辑某个自定义参数：把整行文本重新拆成 [flag, value]，就地写回扁平数组的
  // [start, start+1] 两个槽位（保持成对结构不变，不影响其它条目的下标）。
  const updateExtraArg = (list: ExtraArgList, start: number, text: string) => {
    const [flag, value] = splitExtraArg(text);
    setConfig((current) => {
      if (!current) return current;
      const key = list === 'enabled' ? 'extra_args' : 'disabled_extra_args';
      const next = [...current[key]];
      next[start] = flag;
      next[start + 1] = value;
      return { ...current, [key]: next };
    });
  };

  // 临时禁用 / 启用某个自定义参数：把整组 [flag, value]（两个槽位）在两条列表间移动，
  // 文本保留，仅决定是否写入启动命令行。
  const toggleExtraArg = (list: ExtraArgList, start: number) => {
    setConfig((current) => {
      if (!current) return current;
      const fromKey = list === 'enabled' ? 'extra_args' : 'disabled_extra_args';
      const toKey = list === 'enabled' ? 'disabled_extra_args' : 'extra_args';
      const pair: [string, string] = [
        current[fromKey][start] ?? '',
        current[fromKey][start + 1] ?? '',
      ];
      const from = current[fromKey].filter((_, i) => i < start || i >= start + 2);
      const to = [...current[toKey], ...pair];
      return { ...current, [fromKey]: from, [toKey]: to };
    });
  };

  // 加载门前拦截：配置从后端拉取完成前不渲染表单，避免任何默认值落到前端硬编码。
  // decorations:false 下必须仍挂 TitleBar，否则加载期窗口无任何系统边框与窗控。
  if (!config) {
    return (
      <main className="app">
        <TitleBar />
        <div className="app-shell">
          <div style={{ padding: '48px', textAlign: 'center', color: 'var(--ink-3)' }}>
            {t('app.loading')}
          </div>
        </div>
      </main>
    );
  }

  // 徽章五态：运行中 / 外部服务（端口有服务应答但不归本应用管）/ 无响应（曾可服务但
  // 持续失联，疑似假死）/ 模型加载中（本应用已拉起、模型仍在加载）/ 已停止。
  // running 单独不足以区分「自己的服务」与「外部占用者」——归属差异在 managed 上，
  // 判定收敛在 src/lib/statusState.ts；unresponsive 由 useServer 按 UNRESPONSIVE_MS 判定，
  // 单独标识"进程存活但已假死"，避免与正常加载中混为一谈。
  const statusState = serverStatusState(status, unresponsive);
  const statusText = t(`status.${statusState}`);
  const statusClass = statusState;
  const runTerminalTaskCount = runtimeTasks.tasks.filter(
    (task) => task.status === 'failed' || task.status === 'cancelled',
  ).length;
  const showRunTaskBadge =
    view === 'run' && (runtimeTasks.hasActiveTasks ? runTaskDismissed : runTerminalTaskCount > 0);
  const runTaskBadgeCount = runtimeTasks.hasActiveTasks
    ? runtimeTasks.activeCount
    : runTerminalTaskCount;

  return (
    <main className="app">
      <TitleBar />
      <div className="app-shell">
        <nav className="rail" aria-label={t('nav.title')}>
          <button
            type="button"
            className={`rail-btn${view === 'run' ? ' active' : ''}`}
            title={t('nav.run')}
            aria-label={t('nav.run')}
            aria-current={view === 'run' ? 'page' : undefined}
            onClick={() => setView('run')}
          >
            <svg
              viewBox="0 0 24 24"
              width="20"
              height="20"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.8"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden
            >
              <rect x="3" y="4" width="18" height="16" rx="2" />
              <path d="m7 9 3 3-3 3M13 15h4" />
            </svg>
            <span className="rail-label">{t('nav.run')}</span>
          </button>
          <button
            type="button"
            className={`rail-btn${view === 'versions' ? ' active' : ''}`}
            title={t('nav.versions')}
            aria-label={t('nav.versions')}
            aria-current={view === 'versions' ? 'page' : undefined}
            onClick={openVersionsView}
          >
            <svg
              viewBox="0 0 24 24"
              width="20"
              height="20"
              fill="none"
              stroke="currentColor"
              strokeWidth="1.8"
              strokeLinecap="round"
              strokeLinejoin="round"
              aria-hidden
            >
              <path d="M12 3 3 7.5 12 12l9-4.5L12 3Z" />
              <path d="M3 12l9 4.5 9-4.5M3 16.5 12 21l9-4.5" />
            </svg>
            <span className="rail-label">{t('nav.versions')}</span>
          </button>
        </nav>
        <div className="app-main">
          <header className="header">
            <div className="header-top">
              <div className="header-title">
                <h1>Oh My Llama</h1>
                <div className={`status ${statusClass}`}>{statusText}</div>
              </div>
              <div className="header-actions">
                {showRunTaskBadge && (
                  <RuntimeTaskBadge
                    count={runTaskBadgeCount}
                    onClick={() => {
                      if (runtimeTasks.hasActiveTasks) setRunTaskDismissed(false);
                      else openVersionsView();
                    }}
                  />
                )}
                <IconButton label={t('settings.title')} onClick={() => setShowSettings(true)}>
                  <svg width="18" height="18" viewBox="0 0 24 24" aria-hidden="true">
                    <path
                      fill="currentColor"
                      d="M19.14,12.94c0.04-0.3,0.06-0.61,0.06-0.94c0-0.32-0.02-0.64-0.07-0.94l2.03-1.58c0.18-0.14,0.23-0.41,0.12-0.61 l-1.92-3.32c-0.12-0.22-0.37-0.29-0.59-0.22l-2.39,0.96c-0.5-0.38-1.03-0.7-1.62-0.94L14.4,2.81c-0.04-0.24-0.24-0.41-0.48-0.41 h-3.84c-0.24,0-0.43,0.17-0.47,0.41L9.25,5.35C8.66,5.59,8.12,5.92,7.63,6.29L5.24,5.33c-0.22-0.08-0.47,0-0.59,0.22L2.74,8.87 C2.62,9.08,2.66,9.34,2.86,9.48l2.03,1.58C4.84,11.36,4.8,11.69,4.8,12s0.02,0.64,0.07,0.94l-2.03,1.58 c-0.18,0.14-0.23,0.41-0.12,0.61l1.92,3.32c0.12,0.22,0.37,0.29,0.59,0.22l2.39-0.96c0.5,0.38,1.03,0.7,1.62,0.94l0.36,2.54 c0.05,0.24,0.24,0.41,0.48,0.41h3.84c0.24,0,0.44-0.17,0.47-0.41l0.36-2.54c0.59-0.24,1.13-0.56,1.62-0.94l2.39,0.96 c0.22,0.08,0.47,0,0.59-0.22l1.92-3.32c0.12-0.22,0.07-0.47-0.12-0.61L19.14,12.94z M12,15.6c-1.98,0-3.6-1.62-3.6-3.6 s1.62-3.6,3.6-3.6s3.6,1.62,3.6,3.6S13.98,15.6,12,15.6z"
                    />
                  </svg>
                </IconButton>
              </div>
            </div>
            <ControlPanel
              status={status}
              config={config}
              runtimes={runtimesState.runtimes}
              modelMissing={modelMissing}
              modelSize={modelSize}
              starting={starting}
              stopping={stopping}
              previewUrl={previewUrl}
              onStart={handleStart}
              onStop={handleStop}
              onOpenPreview={handleOpenPreview}
            />
          </header>

          {view === 'run' ? (
            <div className="layout">
              <section className="column sidebar">
                <ConfigManager
                  configs={configs}
                  activeName={activeName}
                  isDirty={isDirty}
                  renameTarget={renameTarget}
                  onSelect={requestSelect}
                  onRestoreConfig={requestRestore}
                  onCreateEmpty={requestCreateEmpty}
                  onShare={shareConfig}
                  onSaveAsNew={requestSaveAsNew}
                  onSave={handleSave}
                  saving={saving}
                  onRename={requestRename}
                  onDelete={deleteConfig}
                  nameDialog={nameDialog}
                  nameDialogModelName={nameDialogModelName}
                  onNameConfirm={confirmName}
                  onNameCancel={cancelName}
                />
                <RawParams
                  config={config}
                  registry={registry}
                  configName={activeName}
                  configEpoch={configEpoch}
                  onApply={(p) => applyPlan(p)}
                  onRestore={(cfg) => {
                    setConfig(cfg);
                    applyEnabled(cfg);
                  }}
                  showToast={showToast}
                />
                {/* （追加提醒弹窗已移除） */}
                <BasicParamsPanel
                  config={config}
                  models={models}
                  serverCandidates={serverCandidates}
                  onForgetServerPath={forgetServerPath}
                  runtimes={runtimesState.runtimes}
                  onOpenVersions={openVersionsView}
                  modelDirCandidates={modelDirCandidates}
                  onForgetModelDir={forgetModelDir}
                  onChange={setConfig}
                />
                <AdvancedParamsPanel
                  config={config}
                  adjustingAdvanced={adjustingAdvanced}
                  availableAdvancedOptions={availableAdvancedOptions}
                  enabledAdvancedKeys={enabledAdvancedKeys}
                  disabledAdvancedKeys={disabledAdvancedKeys}
                  advancedFlashAttn={advancedFlashAttn}
                  advancedThreads={advancedThreads}
                  advancedBatchSize={advancedBatchSize}
                  advancedPredict={advancedPredict}
                  onRemoveExtraArg={removeExtraArg}
                  onUpdateExtraArg={updateExtraArg}
                  onToggleExtraArg={toggleExtraArg}
                  onToggleAdjust={() => setAdjustingAdvanced((value) => !value)}
                  onAddKey={addAdvancedKey}
                  onRemoveKey={removeAdvancedKey}
                  onToggleDisableKey={toggleDisableKey}
                  onClearAdvanced={clearAdvanced}
                  onChange={setConfig}
                  registry={registry}
                  onAddStructuredKey={addStructuredKey}
                  onRemoveStructuredKey={removeStructuredKey}
                  onStructuredValueChange={setStructuredValue}
                  onToggleDisableStructuredKey={toggleDisableStructuredKey}
                />
              </section>

              <section className="column main log-side">
                <MetricsPanel perf={perf} />
                <LogPanel
                  logs={logs}
                  onClear={handleClearLogs}
                  onError={(message) => showToast(message, 'error')}
                />
              </section>
            </div>
          ) : (
            <VersionsView
              config={config}
              activeName={activeName}
              isDirty={isDirty}
              status={status}
              unresponsive={unresponsive}
              saving={saving}
              runtimesState={runtimesState}
              runtimeTasks={runtimeTasks}
              updateChecksState={updateChecksState}
              exitPromptOpen={runtimeExitPromptOpen}
              closePromptOpen={closePromptOpen}
              onApply={applyRuntime}
              onConfigsMigrated={reloadConfigsAfterMigrate}
              onGoRun={() => setView('run')}
              showToast={showToast}
            />
          )}

          {error && <div className="error-banner">{error}</div>}
        </div>
      </div>
      <RuntimeTaskBar
        view={view}
        tasks={runtimeTasks.tasks}
        activeTask={runtimeTasks.activeTask}
        queuedCount={runtimeTasks.queuedCount}
        hasActiveTasks={runtimeTasks.hasActiveTasks}
        runDismissed={runTaskDismissed}
        onDismissRun={() => setRunTaskDismissed(true)}
        onOpenVersions={openVersionsView}
        onCancelTask={(id) => void runtimeTasks.cancelTask(id)}
        onRetryTask={runtimeTasks.retryTask}
        onRemoveTask={runtimeTasks.removeTask}
        onClearFailed={runtimeTasks.clearFailed}
      />
      {toast && (
        <Toast key={toast.id} message={toast.message} tone={toast.tone} onDismiss={dismissToast} />
      )}
      <SettingsDialog
        open={showSettings}
        onClose={() => setShowSettings(false)}
        onCheckUpdate={updater.check}
        checking={updater.status.kind === 'checking'}
        pendingUpdate={updater.pendingUpdate}
        onOpenUpdate={updater.openUpdate}
      />
      <UpdateDialog
        status={updater.status}
        onDownload={updater.download}
        onCancel={updater.cancel}
        onInstall={updater.install}
        onDismiss={updater.dismiss}
        onRetry={updater.check}
      />
      {updater.toast && (
        <UpdateToast
          toast={updater.toast}
          onView={updater.openUpdate}
          onDismiss={updater.dismissToast}
        />
      )}
      <ConfirmDialog
        open={pendingSelect !== null}
        title={t('config.dirtySwitch.title')}
        message={t('config.dirtySwitch.body')}
        confirmText={t('config.dirtySwitch.confirm')}
        cancelText={t('common.cancel')}
        danger
        onConfirm={() => {
          if (pendingSelect) selectConfig(pendingSelect);
          setPendingSelect(null);
        }}
        onCancel={() => setPendingSelect(null)}
      />
      <ConfirmDialog
        open={pendingRestore}
        title={t('config.restoreTitle')}
        message={t('config.restoreBody', {
          name: activeName === 'default' ? t('config.default') : activeName,
        })}
        confirmText={t('config.restoreConfirm')}
        cancelText={t('common.cancel')}
        danger
        onConfirm={() => {
          selectConfig(activeName);
          setPendingRestore(false);
        }}
        onCancel={() => setPendingRestore(false)}
      />
      <CloseBehaviorDialog
        open={closePromptOpen}
        onDecide={resolveClosePrompt}
        onCancel={() => setClosePromptOpen(false)}
      />
      <ConfirmDialog
        open={runtimeExitPromptOpen}
        title={t('runtimeTasks.exitTitle')}
        message={t('runtimeTasks.exitBody')}
        confirmText={t('runtimeTasks.exitConfirm')}
        cancelText={t('runtimeTasks.exitCancel')}
        danger
        onConfirm={resolveRuntimeExitPrompt}
        onCancel={() => setRuntimeExitPromptOpen(false)}
      />
      <KeepAwakeCustomDialog
        open={keepAwakeCustomOpen}
        onClose={() => setKeepAwakeCustomOpen(false)}
      />
    </main>
  );
}
