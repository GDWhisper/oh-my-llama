# 更新日志 / Changelog

本项目所有重要变更都记录在此文件。格式参考 [Keep a Changelog](https://keepachangelog.com/zh-CN/)，版本号遵循 [语义化版本](https://semver.org/lang/zh-CN/)。

> 本文件为**详细改动历史**（含涉及的文件与实现机制）；GitHub Release 页面为对应版本的**总结性**说明。

## [0.3.0] - 2026-12-03

### 新增功能
- **llama.cpp 版本管理（一级导航「版本」页）**：新增 `src-tauri/src/runtimes.rs`。登记表 `%APPDATA%/OhMyLlama/runtimes.json` 为唯一真源，所有读-改-写经 `RUNTIME_STORE_LOCK` 串行化并以同目录临时文件原子替换；`schema` 与逐字段 `#[serde(default)]` 兼容旧条目，文件损坏或为空时拒绝覆盖以防清单丢失。条目身份 = 目录 + 启动程序，版本号仅作展示字段（fork 可能不提供 `--version`）；`managed` 标记本应用下载解压的目录，引用型条目只登记、不向目录写任何文件、卸载也不删磁盘文件。启动程序扫描规则为 `llama-serve` / `llama-server` / `server`（含 `.exe`、大小写不敏感，最多 2 层子目录，跳过 `.git` / `target` / `node_modules` 等目录）；`probe_version` 带 5 秒硬超时与每路流 64KB 输出上限，解析新格式 `version: 1.1.0-dev (build 12939, commit xxx)` 时提取构建号与 commit、旧格式行为不变，并以 DLL 名与路径片段推断加速后端；启动程序路径以相对版本目录的形式存储，目录移动后可在编辑弹窗重新定位。命令集：`list_runtimes` / `detect_runtime_dir` / `add_runtime` / `update_runtime` / `set_runtime_kind` / `get_runtime_disk_usage` / `remove_runtime` / `probe_runtime` / `probe_runtime_exe`，另有 `src-tauri/src/lib.rs` 的 `migrate_runtime_configs` 批量改写引用旧版本的命名配置；移除前校验配置引用与运行中进程，被占用时提供迁移入口，托管条目可勾选删除目录。
- **版本页前端**：新建 `src/components/VersionsView.tsx`（卡片列表、按名称/家族/后端/build 搜索、全部/官方/分支/自定义筛选、当前配置标记、应用与应用并保存、检测版本、移除/卸载/迁移/磁盘占用/打开目录/查看发布页）与配套 `KindBadge.tsx`（分类徽标）、`RuntimeDialog.tsx`（登记/编辑/重新定位/更新源与通道）、`RuntimeAssetChoiceDialog.tsx`（更新选包）。`src/hooks/useRuntimes.ts` 挂在 `src/App.tsx` 顶层，运行页与版本页共用同一份实时数据，切页无闪烁且增删改立即同步；`src/lib/runtimeUtils.ts` 集中提供 `pathKey`（与后端同构）、`formatBuildLabel`、`formatBytes` 等格式化逻辑。
- **内置来源下载安装**：新增 `src-tauri/src/sources.rs`，内置官方 `ggml-org/llama.cpp`、BeeLlama、ROCm、ik_llama.cpp 与任意 `owner/repo` 自定义来源；只读 GitHub Releases（内存缓存 600 秒并分页），按当前平台/架构过滤资产并解析后端标签。推荐后端经 `src-tauri/src/metrics.rs` 新增的 `nvidia_gpu_names()`（NVML）与 Windows 显示适配器注册表识别，覆盖 CUDA / Vulkan / ROCm / SYCL / CPU。安装命令 `install_runtime` 只允许下载该 release `assets` 中列出的资产、URL 必须落在对应仓库的 `/releases/download/` 下（前端传资产名不传 URL），校验 `Content-Length`，解压上限为单文件 4GiB / 总量 8GiB / 8192 条，失败或中断清理临时目录，同一时间只允许一个安装任务，支持取消；CUDA 包自动附带下载 cudart 运行时。前端 `src/components/SourceDialog.tsx` 负责来源/release/资产/安装位置选择，默认落点 `%LOCALAPPDATA%/OhMyLlama/runtimes/<资产名>/`；`src/hooks/useRuntimeTasks.ts` + `src/components/RuntimeTaskBar.tsx` 维护下载队列、进度、取消与重试，退出时若有任务经 `runtime-task-exit-prompt` 让用户确认。
- **版本更新检查与一键原地更新**：每个版本持久化 `stable` / `prerelease` 更新通道；`check_runtime_update` 按通道筛选 Release，做 SemVer 比较、404 语义处理、90 秒截止与分页上限，并按仓库并发去重防止重复分页。`src/hooks/useRuntimeUpdateChecks.ts` 挂在 `App.tsx` 顶层，切换页面不丢已查结果。`update_runtime_version` 采用原地覆盖：先以 `StageOnly` 下载解压并自检启动程序，再覆盖版本目录中的同名文件，目录名与启动程序路径保持不变、用户自放文件不被动；覆盖前校验启动程序确在版本目录内，覆盖失败自动还原，备份清单与 journal 支持崩溃恢复（按 `registered` 标记与清单 tag 判断是否回退，幂等可重试），手动登记条目更新后保留自定义名称，下载期间登记信息变化则中止更新。选包由 `list_runtime_update_assets` + `RuntimeAssetChoiceDialog.tsx` 承担：能从已装 DLL（`cudart64_N` / `cublas64_N` / `cublasLt64_N`）或登记后端唯一确定时自动选，同大类多候选或缺少身份线索时列出候选交用户选择，并给当前已装版本标「当前版本」徽标、默认选中。
- **GitHub 认证**：`src-tauri/src/lib.rs` 的 `AppSettings` 新增 `github_auth_mode` / `github_auto_authorize_gh` / `github_token`（均 `#[serde(default)]`，旧 `settings.json` 回落匿名）。`sources.rs` 新增 `get_github_auth_status` / `authorize_gh_cli` / `set_github_auto_authorize` / `ensure_github_auto_auth` / `save_github_token` / `clear_github_auth` / `check_github_auth`：gh CLI token 仅在进程内存缓存、绝不落盘（`GH_CLI_TOKEN_CACHE` + `GH_CACHE_EPOCH` 防止清除后旧 token 回写），手动 PAT 写入 settings；进入版本页可按需自动复用授权并显示配额与认证状态。`src/components/GithubAuthPanel.tsx` 同时嵌入设置浮窗新增的「GitHub 认证」分组（`SettingsDialog.tsx`）与下载弹窗（紧凑模式）。

### 功能优化
- **运行页版本联动**：`src/components/BasicParamsPanel.tsx` 把已登记版本合并进启动程序路径候选（按 `pathKey` 去重、显示版本名与「已登记 · 后端」徽标、不可从历史遗忘），新增「管理版本」快捷入口与路径为空引导；`src/components/ControlPanel.tsx` 的当前版本行改为显示登记名称、分类徽标与「家族 · 构建号 · 后端」，运行中版本与当前配置不一致时提示重启；`src/components/PathField.tsx` 的候选支持自定义 `label` / `badge` 并按这些字段搜索；`src/components/ConfirmDialog.tsx` 支持忙碌锁定，移除/卸载确认期间不可重复提交；`src/lib/runtimeUpdate.ts` 把后端 `runtime_update:<code>` 错误映射为本地化文案。
- **版本页维护能力**：支持切换分类（官方/分支/自定义，首次读取旧清单时按路径中的 `llama` / `llama.cpp` 目录段自动归类一次，改过后不再自动改）、查看磁盘占用、打开目录、查看发布页/更新源信息；被多个配置引用时可批量迁移到目标版本；`src/App.tsx` 新增「运行 / 版本」一级视图切换，切页时服务状态轮询与日志接收不中断。
- **退出与应用生命周期**：`src-tauri/src/lib.rs` 新增 `request_app_exit`，有下载/更新任务时先取消并清空队列、经前端确认后再退出；`resolve_close_choice` 支持强制退出；启动时 `sources::recover_interrupted_install()` 清理上次中断留下的安装状态。
- **配套类型与样式**：`src/types.ts` 同步 Runtime / Source / GitHub 认证类型；`src/i18n/messages.ts` 补齐 `versions.*` / `source.*` / `runtimeDialog.*` / `runtimeTasks.*` / `githubAuth.*` 中英双键；`src/App.css` 新增版本页、卡片、弹窗、任务栏与候选徽标样式。

### Bug 修复
- **新版 llama.cpp `--version` 输出显示错误**：旧解析把 `version: 1.1.0-dev (build 12939, commit xxx)` 中的语义化版本当构建号、整段括号当 commit，卡片显示 `1.1.0-dev`；`parse_version_line` 识别括号内 `build NNNN` 时取构建号为 build 并单独提取 commit（兼容 `build:` 键与括号内冒号变体、无 commit 情形），卡片/编辑弹窗/搜索统一用 `formatBuildLabel` 给纯数字构建号补 `b` 前缀，更新检查的构建号比较恢复正常。
- **切换页面后更新检查结果丢失**：检查结果与在途请求状态原放在 `VersionsView` 本地，组件卸载即清空并作废在途检查；提升为 `useRuntimeUpdateChecks` 挂 `App.tsx` 顶层，切页保留结果、在途检查仍会写入，通道/epoch 守卫保留，编辑/移除/探测/保存后显式作废并清结果。
- **一键更新可能静默选错安装包**：手动登记版本只有笼统「CUDA」后端时，自动选包会落到硬件推荐，可能把 CUDA 13 覆盖成列表靠前的 12.4 且来源记录被写死；`select_update_asset` 改为三态（能唯一确定才自动选；同大类多候选或无线索时返回 `needs_asset_choice` 并列出候选），新增选包对话框，并从已装目录的 CUDA DLL 探测主版本以标记、默认选中当前版本，登记带小版本时精确匹配、主版本冲突时不猜。
- **移除确认与已装目录匹配**：移除/卸载确认期间锁定忙碌按钮，避免重复提交；已安装目录名改为精确匹配，避免同名前缀误判。

## [0.2.17] - 2026-11-15

### 新增功能
- 无

### 功能优化
- 无

### Bug 修复
- **Windows 用户主动休眠或合盖睡眠时程序异常崩溃退出**：修复 `src-tauri/src/keep_awake.rs` 中 `win_resume::register` 调用 Windows API `PowerRegisterSuspendResumeNotification` 时误将回调函数指针强转为 `HANDLE` 传入的问题。改用原生结构体 `DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS` 封装回调与上下文指针并传入结构体指针，消除 Windows 控制流防护（CFG）因函数指针类型不匹配触发的非法间接调用校验失败（`0xc0000409` FAST_FAIL_GUARD_ICALL_CHECK_FAILURE），解决进入休眠时程序被操作系统静默终止的问题。

## [0.2.16] - 2026-11-12

### 新增功能
- 无

### 功能优化
- 无

### Bug 修复
- **用户主动休眠（开始菜单睡眠 / 合盖 / 电源键）恢复后「阻止休眠」失效**：Windows 在用户主动休眠时会终止 `SetThreadExecutionState` 注册的电源请求（PowerSetRequest 文档明示），恢复后进程原样唤醒、不走 `init_on_startup`，请求不会自动回来；而常驻线程的 `last` 幂等缓存仍记着「已持有」，后续下发全被短路——托盘仍勾选但系统已无阻止能力。`src-tauri/src/keep_awake.rs` 在 Windows 上给常驻线程注册 `PowerRegisterSuspendResumeNotification`（`win_resume` 模块），收到 `PBT_APMRESUMEAUTOMATIC` / `PBT_APMRESUMESUSPEND` 回调即经新增 `Cmd::Reassert` 绕过幂等、重建仍应持有的 guard；回调运行在线程池线程，只下发命令，guard 创建/销毁仍由常驻线程独占（`SetThreadExecutionState` 线程绑定约束不变）。`dispatch` 拆出 `dispatch_cmd` 供 Configure 与 Reassert 共用；reassert 全路径 `#[cfg(windows)]` 门控，非 Windows 的 guard 本就跨睡眠存活，不引入死代码。`src-tauri/Cargo.toml` 给现有 windows-sys 补 `Win32_System_Power` feature（非新增依赖）；注册失败只记日志、阻止休眠按原逻辑工作，仅失去恢复自愈。

## [0.2.15] - 2026-11-10

### 新增功能
- 无

### 功能优化
- **任务栏性能小窗改为原生 GDI 自绘，去掉第二个 WebView2 实例**：新增 `src-tauri/src/taskbar_render.rs`——把条带画成 32 位预乘 ARGB 位图、经 `UpdateLayeredWindow` 贴到分层窗口；GDI 写 32 位 DIB 不维护 alpha，故先以「黑底白字」掩膜位图取覆盖率（灰度即 alpha）再由 Rust 侧合成，文字阴影用三次 box blur 近似高斯，布局全在物理像素下算再按 DPI 折算回逻辑尺寸（避两套取整差 1px 被裁），字体按段选（中文微软雅黑 UI / 数值等宽 / 其余 Segoe UI Semibold）并 2 倍超采样下采样。`src-tauri/src/taskbar_widget.rs` 重写为**裸 Win32 分层窗口**（建窗即带 `WS_EX_LAYERED`+`WS_EX_TOPMOST`+`WS_EX_TRANSPARENT`+`WS_EX_NOACTIVATE`，由本模块自己的线程 `SetTimer`+消息循环驱动、空闲 0% CPU），指标在 Rust 侧计算、标签经新命令 `set_taskbar_metrics_labels`（主窗口按当前语言注入、后端中文兜底）下发；`src-tauri/src/lib.rs` 的 `run()` 注册 `set_taskbar_metrics_labels` 替换原 `taskbar_widget_ready`，新增 `mod taskbar_render`；`src-tauri/Cargo.toml` 给 windows-sys 补 `Win32_UI_HiDpi`+`Win32_System_LibraryLoader`（GDI 文字掩膜 / 注册窗口类所需）。删除前端第二入口（`src/widget/TaskbarMetrics.tsx`/`main.tsx`/`widget.css`、`widget.html`、`vite.config.ts` 双 entry）与 `src-tauri/capabilities/taskbar-widget.json`（小窗不再需要独立 webview 权限）；`src/App.tsx` 新增 `useEffect` 在挂载与切语言时推送标签；`src/components/MetricsPanel.tsx`/`src/i18n/I18nProvider.tsx` 同步注释。实测常驻渲染进程（工作集约 74MB / 私有约 36MB）彻底消失，后台内存与 CPU 占用下降；`src-tauri/src/lib.rs` 的 `mod taskbar_render` 加 `#[cfg(windows)]` 门控（模块直接 `use windows-sys`、该依赖仅 Windows 链接，非 Windows 平台不编译，避免三平台构建失败）。

### Bug 修复
- **托盘「阻止休眠」子菜单「关闭」与时长项同时勾选的状态错乱**：根因是 `build_tray_menu` 重建菜单后、`set_menu` 挂载前才更新静态句柄 `TRAY_KEEP_AWAKE_ITEMS`，菜单实例若与静态留存句柄不一致，勾选态对齐 `sync_tray_keep_awake_check` 打在看不见的孤儿菜单上，可见菜单停在 muda 自动翻转后的「关闭 + 时长」双勾态。`src-tauri/src/lib.rs` 改 `build_tray_menu` 返回 `(menu, handles)`（含 keep_awake 复选项句柄），静态句柄改由返回句柄赋值、`set_menu` 先挂载再提交句柄后再调 `sync_tray_keep_awake_check`；`set_checked` 失败改为可见（不再静默吞错，漂移即报错）；`on_menu_event` 对整组 keep-awake 在每次点击后统一对齐（取消弹窗等任一分支都留一个勾）。新增 `keep_awake_item_id`/`keep_awake_minutes_from_id`/`is_keep_awake_group_id` 统一 ID 生成与解析；补单测 `keep_awake_menu_has_exactly_one_active_item`（单选组必恰好命中 presets 一项、presets 键不得重复）与 `keep_awake_tray_ids_round_trip`（ID 生成解析同源）。`src/App.tsx` 注释同步 `TRAY_MENU_REBUILD` 锁串行化重建。

## [0.2.14] - 2026-11-10

### 新增功能
- **阻止系统休眠**：新增 `keepawake = "0.6.1"` 依赖（`src-tauri/Cargo.toml`，MIT，单 crate 统一三平台原生电源 API：Windows `SetThreadExecutionState` / macOS `IOPMAssertionCreateWithName` / Linux systemd logind `Inhibit` + freedesktop `ScreenSaver`），后端新增 `src-tauri/src/keep_awake.rs`——因 Windows 实现是线程绑定（调用线程建 guard、同线程 Drop 复位），自封唯一常驻 OS 线程独占 guard（`dispatch` 只经 channel 下发目标 `(hold, display)`、幂等创建/销毁，绝不让任意线程 Drop）；Linux `display=true` 的 `Drop` 内 `un_inhibit().unwrap()` 在 D-Bus 断开时会 panic，故销毁一律 `catch_unwind` 兜住；定时时长只约束「手动开关」，计时放独立一次性线程（不碰持有 `STATE` 锁的常驻线程，避免与调用方互等死锁），用墙上时钟分片 sleep、系统休眠/时间调整后不误判；生效是「先生效、再布计时、最后落盘」三段式，任一段失败都整体回滚到操作前 `Snapshot`（防「界面关、系统仍不休眠」假态），`EXPIRY_GENERATION` 让旧计时线程自作废，锁序固定 `MANUAL_MUTEX → STATE`。
  `src-tauri/src/lib.rs` 的 `AppSettings` 新增 `keep_awake_manual` / `keep_awake_with_server` / `keep_awake_display` / `keep_awake_duration_minutes` / `keep_awake_until`（均 `#[serde(default)]` 兼容旧 `settings.json`）；新增命令 `set_keep_awake_prefs`（`with_server` / `display` 两项一并写入，乐观回填 + 写失败回滚，与托盘 `set_manual` 同语义收口）与 `set_keep_awake_manual`（托盘时长项与自定义输入共用）；托盘菜单新增「阻止休眠」子菜单（`KEEP_AWAKE_PRESETS` 九项：关闭 / 永久 / 30m / 1h / 2h / 3h / 6h / 12h / 自定义，与 `DEFAULT_KEEP_AWAKE_LABELS` 文案一一对应，`validate_keep_awake_labels_len` 校验前端下发数量须一致），`on_menu_event` 分发到 `keep_awake::set_manual`、自定义项 `emit("keep-awake://custom")` 唤起主窗弹输入；`run()` 的 `setup` 阶段 `keep_awake::init_on_startup` 按落盘恢复 guard 与计时、清理已过期定时，`get_status` / 启停路径调 `keep_awake::set_server_running` 让「跟随服务」随服务启停生效，`sync_tray_keep_awake_check` 对齐勾选态。
  前端：`src/components/SettingsDialog.tsx` 新增「电源与休眠」分组（「运行模型时自动阻止休眠」「保持屏幕常亮」两复选，乐观回填 + 写失败回滚并就地提示，整体读-改-写落盘）；`src/components/KeepAwakeCustomDialog.tsx` 新建（托盘「自定义…」输入弹窗，确认走 `set_keep_awake_manual`）；`src/App.tsx` 托盘文案下发新增 `keepAwake` / `keepAwakeItems` 九项、监听 `keep-awake://custom` 打开自定义弹窗；`src/types.ts` 同步 `AppSettings` 五字段；`src/i18n/messages.ts` 补 `settings.keepAwake*` 与 `tray.keepAwake*`（中英双键）。新增单测 `keep_awake_should_hold_truth_table` / `keep_awake_settings_fields_serde_default_and_round_trip` / `keep_awake_duration_selection_and_validation` / `keep_awake_tray_labels_length_must_match_presets`。

### 功能优化
- 无

### Bug 修复
- 无

## [0.2.13] - 2026-10-27

### 新增功能
- 无

### 功能优化
- 无

### Bug 修复
- **应用可重复启动出多个实例**：此前没有任何单实例守卫，每次启动都会新建一整套主窗口、托盘图标与任务栏小窗，并共用 `settings.json` / `configs.toml`（整体读-改-写会互相覆盖）与 llama-server 端口。`src-tauri/Cargo.toml` 新增官方 `tauri-plugin-single-instance`；`src-tauri/src/lib.rs` 的 `run()` 在 release 构建中把该插件注册为第一个插件——第二实例把参数转发给首实例后退出，回调调用 `show_main_window()` 唤起已运行实例的主窗，`start_hidden_to_tray` 开着时也能把隐藏窗口带出来。dev 构建（`debug_assertions`）刻意不注册：插件互斥名基于 identifier，dev 与安装版共用同一 identifier，若 dev 也参与会与正式版互抢，开发时无法同时跑两个实例。

## [0.2.12] - 2026-10-16

### 新增功能
- **「启动设置」卡片与「启动时隐藏到托盘」选项**：`src-tauri/src/lib.rs` 的 `AppSettings` 新增 `start_hidden_to_tray`（`#[serde(default)]` + 手写 `Default` 同步 `false`，旧 `settings.json` 缺字段回落 `false`）与 `set_start_hidden_to_tray` 命令（只落盘、无立即生效语义，改动下次启动生效）；`run()` 的 `setup` 阶段读一次设置，为真则 `win.hide()` + `emit_window_visible(false)`。启动阶段 `hide()` 的 `window://visible` 广播早于前端监听建立、必然丢失，为避免「实际已隐藏、前端仍按可见满频轮询」复现，新增 `get_main_window_visible` 命令（实查 `win.is_visible()`），`src/hooks/useWindowHidden.ts` 挂载时主动对齐初始可见状态（已收到过事件则以事件为准，防迟到查询把新状态回拨）。前端：`src/types.ts` 同步字段；`src/components/SettingsDialog.tsx` 的「开机自启」卡片改名「启动设置」，卡内新增复选控件（乐观回填 + 写失败回滚并就地提示；开机自启行保留平台门控，非 Windows 只隐藏该行、卡片仍渲染以承载平台无关的新选项）；`src/i18n/messages.ts` 换 `settings.startup*` 键并新增 `settings.startHiddenToTrayLabel`（zh「启动时隐藏到托盘」/ en「Start hidden to tray」）。补序列化往返单测 `start_hidden_to_tray_round_trip_and_legacy_default`。
- **托盘菜单「性能监控」复选开关**：`src-tauri/src/lib.rs` 新增 `TRAY_ID_METRICS` 菜单项与 `build_tray_menu`——托盘菜单由两段（显示主窗口 / 退出）扩为三段，「性能监控」是 `CheckMenuItem`，仅 Windows 建这一项（任务栏小窗本身仅 Windows 提供，其余平台点了必然报错，与设置卡片同款门控）；勾选态在 `build_tray_menu` 内读 `settings.json` 持久化真源（`taskbar_metrics_enabled`，读失败按关），与设置面板同名开关同一真源。`set_tray_labels` 命令加 `metrics` 参数下发文案（`src/i18n/messages.ts` 补 `tray.metrics` 中英键，`src/App.tsx` 的 `useEffect` 随语言切换重新下发，后端未就绪时静默忽略）。点击托盘菜单项走 `toggle_taskbar_metrics_tray` → `taskbar_widget::toggle`（`src-tauri/src/taskbar_widget.rs` 把 `set_taskbar_metrics` 的「归一化 → 运行时生效 → 落盘」核心抽为 `apply`，托盘入口与设置面板命令共用同一生效路径；`next_toggle_state` 算目标状态：开关取反，勾选为空（此前被全部取消过）时回落 `default_taskbar_metrics_items` 默认全选——空勾选 = 无内容可显示，直接开会被 apply 按关闭处理、菜单勾选态随之翻回，用户看到「点了没反应」，与设置面板勾掉最后一项后重开同款语义）。勾选态对齐走 `sync_tray_metrics_check`（`TRAY_METRICS_ITEM` 静态句柄存最新 `CheckMenuItem`，`build_tray_menu` 每次建菜单时换新，旧句柄随菜单释放）；`apply` 落盘后 `emit("taskbar-metrics://enabled")` 广播，`src/components/SettingsDialog.tsx` 用 `listenGuarded` 监听并对齐本地 `enabled`——不同步的话，托盘改的开关设置浮窗看不到，随后改样式 / 排列会把陈旧 `enabled` 一起写回，把用户刚从托盘关掉的小窗又打开。新增单测 `tray_toggle_next_state`（关→开沿用勾选 / 空勾选回落默认全选；开→关只翻开关、勾选原样带回）。

### 功能优化
- 无

### Bug 修复
- 无

## [0.2.11] - 2026-10-15

### 新增功能
- 无

### 功能优化
- **任务栏小窗收起期核对降频 + 整机 CPU 高负载前端轮询降速**：`src-tauri/src/taskbar_widget.rs` 的定位线程按 `STATE.hidden`（`Shared` 新增 `#[cfg(windows)] hidden: AtomicBool`，由 `apply_step` 的显隐分支 `show` / `hide` 后维护，`disable` 时复位）分两支——条带可见时完整核对 1s 一拍 + 50ms 被压检测（原 `TICK_MS` / `PRESS_CHECK_MS` 路径不变）；收起期间（任务栏自动隐藏 / 前台全屏 / explorer 重启间隙）完整核对降到 2s 一拍（`HIDDEN_TICK_MS`）、停跑被压检测（条带不在屏上，任务栏压不到它）、循环睡眠放到 200ms（`HIDDEN_SLEEP_MS`）。实测全屏出现后 1.3s 收起、退出后 1.2s 恢复。`src/widget/TaskbarMetrics.tsx` 的指标轮询从固定 `setInterval` 改为自调度 `setTimeout`，下一拍间隔由本次快照的整机 CPU 占用（`global_cpu_info` 全局口径，判定零成本）决定——≥90%（`BUSY_PCT`）降到 5s（`SLOW_INTERVAL`），其余 1.5s，占用回落后自动恢复常速；采集异常保留旧值、按常速重试。主面板轮询不受影响（不可见时本已停表）。

### Bug 修复
- **点击任务栏条带被盖住致闪烁**：根因是点击任务栏（托盘区收展 / 任务栏空白均然）时 Windows 激活 shell 把 `Shell_TrayWnd` 提到条带之上盖住它，定位线程 1s 才核对一次，实测被盖住 0.3~0.5s 才由 `reassert_topmost` 顶回。修复（`src-tauri/src/taskbar_widget.rs`）：定位线程在每秒完整核对之外另挂 50ms 轻量检测（`PRESS_CHECK_MS` / `pressed_by_taskbar`），只读 z 序、不碰任何 tao 窗口 API（v0.2.10 AB-BA 死锁修复的锁序约束不变；句柄缓存 `STATE.hwnd` 为独立锁，`cache_hwnd` 在任何 `STATE` 锁之外调用），命中即排队顶回，实测被盖时间从 0.3~0.5s 压到 30ms 内。同时把 z 序查找从 `reassert_topmost` 抽为 `taskbar_above`，与高频检测共用同一「被压住」判据，防两处理解漂移。

## [0.2.10] - 2026-10-14

### 新增功能
- **假死诊断探针（默认关闭，设 `OML_DIAG=1` 启用）**：新增 `src-tauri/src/diag.rs`——定长环形缓冲（256 条，标签全为 `&'static str`、热路径零分配，内存上界恒定约 20KB）记录各线程的命令进出与自定义标记；RAII 守卫 `diag::cmd()` 在 `get_status` / `read_logs` / `get_system_metrics` / `get_perf_stats` / `set_taskbar_metrics` / `taskbar_widget_ready` / `write_log_file` 及任务栏小窗定位每拍（`widget_step` / `widget_theme_read` / `widget_set_size` 等）埋点，`lib.rs` 的 `run()` setup 阶段经 `main_window_hwnd` 注入主窗口句柄并 `spawn_watchdog`；看门狗线程每 2s 用 `SendMessageTimeout(WM_NULL)`（3s 超时）探主窗口，连续 2 次超时判定假死，把探针缓冲与「有进入无离开」的未配对标记写入 `%APPDATA%/OhMyLlama/diag-hang_<ts>.log`，事后看最后一条未离开标记即卡点。启用闸门读环境变量缓存，禁用时每次调用只读一个缓存值、零分配零锁；探针任何情况下不参与业务逻辑。单测覆盖进入/离开配对检测、环形缓冲写满覆盖最旧且容量封顶、缓冲锁缺失时 dump 仍可读。

### 功能优化
- **设置浮窗改两列摆放**：`src/components/SettingsDialog.tsx` 的 `modal-body` 分组按语义分包进 `.settings-columns` / `.settings-column`（语言 / 主题 / 更新与代理归左列，关闭偏好 / 开机自启 / 任务栏小窗 / 关于归右列）；`src/App.css` 的 `.settings-modal` 宽由 `min(420px, 90vw)` 改 `min(760px, 92vw)`，列容器 `flex-wrap: wrap` + 列 `flex: 1 1 300px`、`min-width: 0`，弹窗窄到放不下两列时整体换行回落单列，无需断点；总高度压平、少滚动。
- **dev-server 脚本 stop 改杀整个 dev 会话**：`scripts/dev-server.ps1` 原 `stop` 只杀端口占用者的进程树（vite 只是会话叶子，cargo 与 app 挂在另一分支，实测整条漏杀），改为从端口占用者沿祖先链找最顶端带 `tauri dev` 的会话根，连祖先链 / 后代链整树杀（自建进程快照表反查后代，不用 `taskkill /T` 逐层杀——父死子被改父会漏分支）；端口已无监听时按「命令行含 `tauri dev` + 本仓库目录」直接找出会话根兜底；`-Dir` 默认值从调用方当前目录改脚本所在仓库根（全路径调用不再在错误目录跑 npm）；补 UTF-8 BOM（无 BOM 时 Windows PowerShell 5.1 按 GBK 解码中文注释、合并行号，实测报 `CimInstance 不包含 op_Addition`）；`start` 前预检 package.json 与 `tauri` script，失败时子窗口 `|| pause` 保持打开可读；杀掉调用方终端自身及其祖先的进程一律排除。
- **智能体规范外置三篇常驻文档**：`agents.md` 精简改写（净减 22 行），git 安全操作（`-c gc.auto=0`、`origin/*` 陈旧、worktree 结构、gh 代理）、开发机与运行期环境约束、IPC / 配置 / 参数 / 设置 / 文案五类改动流程分别外置为 `AGENTS/git-safety.md` / `AGENTS/environment.md` / `AGENTS/recipes.md`，文件头建索引表登记「何时读取 / 何时维护」。

### Bug 修复
- **任务栏小窗休眠唤醒后整应用卡死**：根因是定位线程每秒直接调 `set_size` / `set_position` / `show` / `hide` 与事件广播——tao 窗口 API 在调用方线程同步取 `window_state` 锁，与主线程路径（IPC `taskbar_widget_ready`、窗口过程回调）构成 AB-BA 死锁（2026-10-13 休眠唤醒实测：两线程互等，整应用 hung、托盘点不动）。修复（`src-tauri/src/taskbar_widget.rs`）：`step()` 拆为 `plan_step`（持 `STATE.tick` 锁期间算出纯数据 `StepPlan`，不碰任何窗口调用）与 `apply_step`（完全释放该锁后执行窗口操作与广播），锁序天然一致；所有 `step()` 入口改经 `queue_step` 用 `run_on_main_thread` 排到事件循环线程串行执行，已有排队未跑时跳过本拍（`STEP_QUEUED`，防主线程繁忙时队列无界增长），`taskbar_widget_ready` 不再直调；`step()` 入口加 `STEPPING` 可重入守卫（`StepGuard` RAII，panic 路径同样清标记），挡掉窗口操作同步回调经 IPC 二次进入导致的主线程自锁。新增 5 个 `StepPlan::decide` 单测固化行为（首拍尺寸 / 位置 / 竖排 / 显示 / 置顶纠正全做；重复拍除置顶纠正外全部去重；任务栏不可用时收起一次、不重复 hide；明暗只在翻转时广播、读不到不广播；记账在 decide 内推进，几何漂移后回来仍能纠正）与 `Placement::at` 测试替身。

## [0.2.9] - 2026-10-12

### 新增功能
- **任务栏常驻系统性能小窗（TrafficMonitor 风格，仅 Windows）**：新增 `src-tauri/src/taskbar_widget.rs`——无边框、透明、置顶、点击穿透、不抢焦点的独立 WebView2 小窗贴在托盘区左侧（竖任务栏贴托盘上方），按勾选显示 CPU / 内存 / GPU / 显存占用。任务栏矩形取自 `Shell_TrayWnd`、托盘区取其子窗 `TrayNotifyWnd`（找不到托盘区退回任务栏右缘），1s 定位线程负责落位、任务栏自动隐藏 / 前台全屏时收起、explorer 重启自愈、DPI 自跟；几何与可见性判定为纯函数，`mod tests` 覆盖横 / 竖任务栏、托盘缺失兜底、全屏判定排除桌面 Progman / WorkerW 等。前端新增第二入口 `widget.html` + `src/widget/main.tsx` + `src/widget/TaskbarMetrics.tsx` + `src/widget/widget.css`（`vite.config.ts` 以 `rollupOptions.input` 配双 entry），量出条带尺寸经 `taskbar_widget_ready` 上报、由后端换算物理尺寸落位；新增命令 `get_taskbar_widget_support` / `set_taskbar_metrics`、`run()` 里 `taskbar_widget::init_on_startup`，权限走新建的 `src-tauri/capabilities/taskbar-widget.json`（窗口 `taskbar-metrics`，仅 `core:event:default`）。实测修正两处平台坑：tauri 的 `skip_taskbar` 不改 ex-style 且 tao 每次显隐会重写回 `WS_EX_APPWINDOW`（任务栏多按钮、漏进 Alt-Tab），定位线程每拍兜底改回 `WS_EX_TOOLWINDOW`；inline 条带基线留白把内容下推 4px 导致下半截被裁，改 block 级 flex。开销实测（托盘态 30s 进程树 CPU A/B）：小窗关 0.47% → 开 0.89% 单核，净 +0.42%。
- **小窗样式 / 排列 / 详细数据三项设置**：`src-tauri/src/taskbar_widget.rs` 增 `STYLE_DEFAULT` / `STYLE_TRANSPARENT`、`LAYOUT_SINGLE` / `LAYOUT_DOUBLE` 与 `normalize_style` / `normalize_layout` 兜底；透明样式无底色、文字直接叠在任务栏上，任务栏明暗由后端每秒读 `HKCU\...\Themes\Personalize\SystemUsesLightTheme` 去重广播（任务栏跟随「Windows 模式」键而非应用的 `AppsUseLightTheme`，两者分开设置过时必须取前者），前端按 `theme-light` / `theme-dark` 选深浅字色并加 `text-shadow` 描边，注册表读不到时不加类、由 CSS `prefers-color-scheme` 兜底；两行为 2x2 网格（`row-gap` 压到 1px 放进常见任务栏高度），竖任务栏以 `:not(.vertical)` 忽略两列。「显示具体数据」让内存 / 显存在百分比后追加「已用 / 总量 GB」，数据取现有快照字段、采集层零改动。`AppSettings` 新增 `taskbar_metrics_style` / `taskbar_metrics_layout` / `taskbar_metrics_detailed`（均带 `#[serde(default)]`，旧 `settings.json` 回落 default / single / 关），设置事件载荷扩为 `{items, style, layout, detailed}`，改动即时热更小窗（尺寸差经 `ResizeObserver` 重报、定位线程跟随）；`src/types.ts` 同步三字段。
- **设置面板「任务栏性能显示」卡片**：`src/components/SettingsDialog.tsx` 加总开关 + CPU / 内存 / GPU / 显存四项复选（默认全选，勾空自动关）+ 样式 / 排列单选 + 详细数据复选；非 Windows 整卡不渲染（`get_taskbar_widget_support` 为假时隐藏，`settings.json` 里开着也不建窗）；`src/types.ts` 同步 `taskbar_metrics_enabled` / `taskbar_metrics_items`；`src/i18n/messages.ts` 补 `settings.taskbarMetrics*` 中英键集，`src/i18n/I18nProvider.tsx` 配套。
- **主窗口停表与小窗轮询解耦**：`src/components/MetricsPanel.tsx` 在「窗口不可见即完全停表」处注明例外——小窗是常驻监控，主窗口进托盘后照常轮询，属独立窗口、不经由此处停表，防止后续把两者联动（可见性事件只发 `taskbar-widget://visible`，跟随任务栏几何 / 全屏判定）。

### 功能优化
- **系统指标采集加进程内快照缓存去重**：`src-tauri/src/metrics.rs` 把原 `get_system_metrics` 的采集体拆为 `collect_snapshot()`，命令侧新增 `CACHE`（`LazyLock<Mutex<Option<(Instant, MetricsSnapshot)>>>`）与 `CACHE_TTL = 1s`——略小于两端 1.5s 轮询间隔，单端连续轮询永不被缓存截住，主面板与任务栏小窗错峰发起的重复调用被消掉（NVML 每卡多个查询是采集里最贵的一段），陈旧上限 1s 在 1.5s 粒度下无感；缓存锁在采集前释放，避免 `CACHE` / `SYSTEM` / `NVML` 三把锁嵌套。新增单测 `snapshot_cache_reuses_within_window_and_recollects_after`（注入快照标记串验证窗口内复用、拨出窗口后重新采集），`snapshot_reads_cpu_and_memory_without_process_list` 的第二次取样等待由 150ms 改为越过 1s 缓存窗口。

### Bug 修复
- **设置浮窗滚动条风格不统一**：`src/App.css` 原 `scrollbar-width` / `scrollbar-color` 与各 `::-webkit-scrollbar*` 规则只覆盖 `.column.sidebar` / `.column.main`，设置浮窗正文走系统默认粗滚动条；把 `.settings-modal .modal-body` 并入这组选择器（细、低对比、hover 略加深），并在注释固化「新增滚动区往这组加一行、别另起一套」。

## [0.2.8] - 2026-10-03

### 新增功能
- **度量面板解析草稿接受率（官方投机解码 / MTP）**：`src-tauri/src/lib.rs` 解析官方 llama.cpp 的 `draft acceptance` 日志行（含 MTP draft-mtp），`src-tauri/src/perf.rs` 的 `PerfSnapshot` 增 `last_draft_accepted` / `last_draft_total` / `last_draft_accept_rate` / `last_draft_mean_len`（无投机解码 / KVMem fork 时均 `null`、整行不渲染，不显示 0% 占位）；`src/types.ts` 同步四字段；`src/components/MetricsPanel.tsx` 展开态新增「草稿接受率」指标卡（接受数/验证数 + 均长小字），收起态追加「草稿」百分比；`src/i18n/messages.ts` 补 `metrics.draft` / `metrics.draftAccept` / `metrics.draftMeanLen` 中英键。

### 功能优化
- 无

### Bug 修复
- **运行中改端口 / 换配置不再误报「已停止」**：`src-tauri/src/lib.rs` 重构状态推进契约——「运行中」改以配置 host:port 上 `GET /health` 返回 200 为准（模型已加载、可服务），不再依赖裸 TCP 连接；受管态 `managed` 与 `running` 解耦（进程存活即 `managed=true`、Stop 始终可用，外部服务 `running=true` 但 `managed=false`、Stop 禁用）。运行中切换端口 / 地址、或外部服务被本应用接管时，不再错误翻成「llama-server 已停止」或误挂「外部服务」徽章；`mod tests` 新增 `advance_status_*` / `align_display_*` / `stop_grace_addr_*` 等单测固化上述行为。
- **一键传参正确剥离 PowerShell 续接符并归位位置模型**：`src/lib/parseArgs.ts` 的 `tokenize` 续接符正则由 `/\\+$/` 扩为 `/[\\`]+$/`，覆盖 PowerShell 行尾反引号 `` ` ``（此前孤立成 token 污染 `extra_args`，并会粘在前一个 flag 上被当成取值，如 `--no-mmproj` 误存 `["--no-mmproj", "`"]`）；位置参数（无 `-m` 的模型文件）按 `MODEL_FILE_RE` 归位 `model` 字段并推导 `model_dir`，双模型第二次出现降级 `positional` 并标黄；`isExeToken` 与位置模型归位共用同一后缀真源。存量脏数据重新粘贴一次干净命令即由 `applyPlan` 整份重算覆盖。详见 `docs/parse-args-powershell-backtick-2026-10-03.md`。

## [0.2.7] - 2026-09-21

### 新增功能
- **上下文长度快捷预设标签（8K–256K）**：`src/components/AdvancedParamsPanel.tsx` 上下文长度输入框下方新增一排 chip 预设（8K / 64K / 96K / 128K / 200K / 256K，标签是日常记法、点击填入 llama-server 实际接受的 token 数），`src/App.css` 加 `.ctx-presets`；数字记法各语言通用、无需 i18n。
- **度量面板解析 KVMem fork 日志**：`src-tauri/src/lib.rs` 新增解析 KVMem fork 的 `KVMEM_*` 日志行（预处理墙钟与缓存命中率），`src-tauri/src/perf.rs` 的 `PerfSnapshot` 增 `last_prompt_wait_ms` / `last_prompt_cache_hit_pct`（仅该 fork 有值、官方 llama.cpp 恒为 `null`）；`src/types.ts` 的 `PerfSnapshot` 同步两字段；`src/components/MetricsPanel.tsx` 的 `PerfCard` 小字支持覆盖项——KVMem fork 预处理卡小字改显「本轮等待 + 命中率」（该 fork 预处理速率受命中率主导、单看 t/s 失真），`src/i18n/messages.ts` 补 `metrics.wait` / `metrics.hit` 中英键，`src/components/MetricsPanel.css` 同步。

### 功能优化
- **读写超时改为可选结构化参数（移除强制注入）**：原启动器无条件在每条命令塞 `--timeout 2400`（`src-tauri/src/lib.rs` 的 `build_server_args` 与 `src/lib/parseArgs.ts` 的 `configToCommand` 两处硬编码），且与结构化参数 `timeout`（flag `-to`）同义重复。现删除两处硬编码、默认回落 llama-server 默认 600s；`scripts/gen_structured_params.py` 把 `timeout` 的 flag 由 `-to` 改为 `--timeout`、注册表默认 `0 → 2400`（`src-tauri/src/params.rs` 同步 `flag: "--timeout"` / `default: "2400"`），超时统一由「读写超时」卡片控制（粘贴 `--timeout` 由 `ignore` 改 `known`、粘入即升级为可编辑卡片，与 `-to` 同现走既有判重提醒，`ignore` 机制整体移除）。

### Bug 修复
- **推理速度卡片小字折行不一致**：`src/components/MetricsPanel.tsx` + `MetricsPanel.css` 两卡小字原固定折到大字下一行、KVMem「等待 · 命中」更长导致两卡行高不齐；改为默认同排贴右下角、放不下时按「大字+间距+小字」实测宽度（`ResizeObserver`）任一张放不下就让两张一起折行（`.stack-sub`）、小字右对齐，两卡基线一致、不抖动；`sameSnapshot` 不受影响。

## [0.2.6] - 2026-09-18

### 新增功能
- 无

### 功能优化
- **系统性能面板改版（推理速度卡片 / GPU 功耗条 / CPU 型号）**：`src/components/MetricsPanel.tsx` 推理性能区由两行「最近·平均」改为两张卡片（`PerfCard`：大字 `metrics.est`「估计」+ 小字 `metrics.last`「最近」，卡片够宽贴右下角、放不下折行；估计未就绪回退最近值），`metrics.requests` 由内嵌「平均」+ 插值改为独立一行纯数字；GPU 行把功耗并入「已用 / 上限」占用条（`Meter` + 百分比，基准取 NVML `power_management_limit()` 或 `enforced_power_limit()`，`power_limit_w` 取不到时只显示数值、不画条），温度仅在无功耗行时并入型号行；CPU 行新增型号（`MetricsSnapshot.cpu_brand` 由 `sys.cpus().first().brand()` 取，前端 `shortCpuName` 按 Intel i 系列 / Ultra / AMD Ryzen 白名单简写，取不到不渲染）；`sameSnapshot` 同步加 `cpu_brand` / `power_limit_w` 比较。`src-tauri/src/metrics.rs` 的 `GpuMetrics` 增 `power_limit_w`、`MetricsSnapshot` 增 `cpu_brand`（sysinfo 品牌串）；`src/types.ts` 同步 `GpuMetrics.power_limit_w` / `MetricsSnapshot.cpu_brand`；`src/i18n/messages.ts` 的 `metrics.requests` 改为不带插值的「累计请求数」（中）/「Total requests」（英）。

### Bug 修复
- **推理速度口径修正（下限包络拟合替代被拉低的平均值）**：原「平均」= `Σtokens / Σ时间` 在小样本（每批固定开销主导，14-token 缓存命中断被报 48 t/s）与多 slot 并发（同一墙钟被两 slot 各记一次、算两遍）下系统性偏低，实测预处理 48 t/s 而真实约 1700。重写为不丢任何样本、不设门槛的**下限包络拟合**（`src-tauri/src/perf.rs` 的 `RateModel` / `fit_model` / `offer_candidate`：候选直线须落所有样本下方且 `overhead_ms ≥ 0`、斜率有限为正，取总残差最小、并列取更慢斜率；候选集 = 过任意两点直线 ∪ 固定开销 = 0 边界线——后者解决生成侧每 token 成本随长度上升、过两点必带负固定开销而被否决、否则无估计的问题）；显示口径「估计」= `1000 / ms_per_token`（会话净速度）、「最近」= 单样本净速率 `tokens / max(ms − overhead, tokens × ms_per_token)`（扣固定开销，上修比例 = 固定开销 / 该请求总时长，慢设备不被抬高），两样本 tokens 差 < 64 不给估计（「最近」回退原始读数）。`src/types.ts` 的 `PerfSnapshot` 删 4 个累计字段（`*_tokens_total` / `*_ms_total`）、增 `prompt_tps_est` / `gen_tps_est`；`src/i18n/messages.ts` 的 `metrics.avg` → `metrics.est`（zh「估计」/ en "Est."）；`src-tauri/src/lib.rs` 的 `mod tests` 新增 4 个单测固化真实日志回放结论（`perf_accumulator_denoises_real_request_samples` / `perf_envelope_ignores_slow_outliers_and_rejects_tiny_spans` / `perf_envelope_does_not_inflate_slow_devices` / `perf_envelope_zero_overhead_boundary_candidate`）。审查与回放结论见 `docs/perf-metrics-audit-2026-09-18.md`。

## [0.2.5] - 2026-09-17

### 新增功能
- **开机自启开关（默认关闭）**：新增 `src-tauri/src/autostart.rs`，直接用 windows-sys 的 `Win32_System_Registry`（不引第三方自启插件）读写 `HKCU\...\Run` 下自有 `VALUE_NAME` 条目；`src-tauri/Cargo.toml` 为 windows-sys 补 `Win32_System_Registry` feature。`src-tauri/src/lib.rs` 新增 `get_autostart`（`Option<bool>`，`None`=平台不支持、前端据此隐藏卡片）与 `set_autostart`（写入当前 exe 路径、返回读回真实状态供前端校准），均注册进 `generate_handler!`；`AppSettings` 不存自启镜像（避免与注册表漂移，每次实查）。`run()` 启动期调用 `autostart::heal_stale_entry()`：已开启但条目指向旧路径（便携版挪目录）时静默改指，失败不拦启动。`src/components/SettingsDialog.tsx` 加「开机自启动」卡片（仅 `get_autostart` 非 `null` 时渲染），`saveAutostart` 乐观回填 + 后端校准 + 失败回滚；`src/i18n/messages.ts` 补 `settings.autostart` / `settings.autostartHint` / `settings.autostartLabel` 中英键。

### 功能优化
- **隐藏态真正停表，降低后台 CPU**：根因 = `window.hide()` 后 WebView2 不把页面置 `document.visibilityState === 'hidden'`，旧「隐藏降频 8s」分支（`useServer` 与 `MetricsPanel` 各判一份 `visibilitychange`）从未生效，实测空闲仍占约 7% 单核。新增 `src-tauri/src/lib.rs` 的 `emit_window_visible`（唯一真源）在 `hide`/`show` 调用点广播 `window://visible`；新增 `src/hooks/useWindowHidden.ts` 合并「后端广播」与 `document.visibilityState` 双真源（`MetricsPanel` 不可见即停表、`useServer` 不可见才降频共用）。`MetricsPanel.tsx` 改为 `hidden` 时直接 `return` 完全停表，收起态 `INTERVAL` 由作废的 8s 改为 3s（`INTERVAL_COLLAPSED`，收起仍显示一行紧凑摘要、不能停表），新增 `sameSnapshot`（利用率取整 + 内存/显存 16MB 桶）等价则复用旧引用跳过 `setState`。`useServer.ts` 轮询门控与 `MetricsPanel` 统一走 `useWindowHidden`。
- **日志批量 flush 改为事件驱动单次 timeout**：`useServer.ts` 的日志 flush 由常驻 `setInterval(LOG_FLUSH_MS)`（每秒 5 次空转）改为「首行到达挂一次 `setTimeout`、到点整批交 state、期间行自然合并」，无日志时不挂定时器，空闲期零心跳。
- **后端指标采集瘦身**：`src-tauri/src/metrics.rs` 的 `SYSTEM` 由 `System::new_all()`（枚举整机进程表常驻）改 `System::new()` + 只 `refresh_cpu_specifics(with_cpu_usage())`（不刷主频），内存占用更低；新增单测 `snapshot_reads_cpu_and_memory_without_process_list` 覆盖空 System 组合。

### Bug 修复
- **29 处伪类选择器误写空格**：`src/App.css` 把 `.icon-btn: hover`、`.select-trigger: disabled`、`button: disabled`、`.column.sidebar: :-webkit-scrollbar-thumb` 等 29 条 `: `（冒号后空格）修正为 `:`，此前浏览器整条丢弃导致部分悬停 / 禁用 / 聚焦样式不生效；其中 `.field input:focus` 改为 `:not(.extra-value-input):focus`、`select-trigger:hover` 改为 `:hover:not(:disabled)` 以消除特异性冲突（前者让专属紫光环不被橙描边覆盖，后者让禁用态下拉边框不因悬停加深）。`scripts/check-css-selectors.mjs` + `package.json` 的 `check:css` 把该写法纳入门禁防回潮。
- **缩略图预览头部图标仍发虚**：`src-tauri/src/lib.rs` 缩略图预览头部改按 `ICON_SMALL`（系统小图标尺寸）精确喂图，修掉 v0.2.4 仍残留的发虚（`aa52550`）；`d9eff7e` 给 `TASKBAR_ICON_BASE` 加 `#[cfg(windows)]` 修掉非 Windows 构建 dead_code（仅构建期影响，不影响发布产物）。

## [0.2.4] - 2026-09-15

### 新增功能
- **界面风格切换（羊皮纸 parchment / 冷灰蓝 default）**：`src-tauri/src/lib.rs` 的 `AppSettings` 新增 `ui_theme`（`Option<String>`，`#[serde(default)]`，旧 `settings.json` 缺字段解析为 `None`、前端兜底羊皮纸），新增 `set_ui_theme` 命令（校验 `default`/`parchment` 后整体读-改-写落盘并返回完整设置，注册进 `generate_handler!`，单测 `ui_theme_round_trip_and_legacy_default` 覆盖 None / 显式 null / default / parchment 四种情形）；`src/lib/uiTheme.ts` 新增 `normalizeUiTheme` / `applyUiTheme`，在启动与切换时写 `html[data-theme]`，`index.html` 默认 `data-theme="parchment"` 防首屏闪白；`src/App.css` 把暖纸 token 收进 `:root` / `[data-theme='parchment']` 并新增 default 冷灰蓝色板与结构差异 token（标题栏木纹 vs 现代深灰、硬描边 vs 软描边），`src/App.tsx` 挂载即 `read_settings` 校准主题；`src/components/SettingsDialog.tsx` 加风格单选，`src/i18n/messages.ts` 补 `settings.theme` / `settings.themeHint` / `settings.themeDefault` / `settings.themeParchment` 双语键；`src/types.ts` 同步 `AppSettings.ui_theme` 与 `UiTheme`；`src-tauri/tauri.conf.json` 窗口宽 `1120 → 1140`。
- **性能面板展示 GPU 功耗**：`src-tauri/src/metrics.rs` 的 `GpuMetrics` 新增 `power_usage_w`（`Option<f32>`，NVML `power_usage()` 毫瓦转瓦，不支持时为 `None`），`src/components/MetricsPanel.tsx` 展开态明细追加「功耗 X W」、收起态摘要多卡以「/」显示；`src/i18n/messages.ts` 补 `metrics.power` 中英键，`src/types.ts` 同步 `GpuMetrics.power_usage_w`。

### 功能优化
- **GPU 信息展示优化**：`src/components/MetricsPanel.tsx` 新增 `shortGpuName`（去 `NVIDIA GeForce ` 前缀，完整型号保留为 DOM `title`），GPU 核心温度由明细行移到与利用率同主行（`detailBits` 合并型号 + 温度），型号行更紧凑；`src/components/MetricsPanel.css` 同步微调。
- **README 中英「llama-server」改为指向 llama.cpp 仓库超链接**：`README.md` / `README_En.md` 顶部术语链接更新，便于读者溯源上游项目。

### Bug 修复
- **任务栏 / 系统托盘图标发虚**：新增 `scripts/gen_app_icons.py` 从矢量母版 `assets/logo-original/app-icon.svg` 按各目标尺寸（含此前缺失的 16 / 20 / 24 / 25 / 40 / 48）精确渲染 PNG，`public/llama.png` 与 `public/oml-logo.svg` 品牌图、`src-tauri/app-icon.png` 及 `src-tauri/icons/*` 全套平台图标重新生成，按 DPI 喂精确尺寸修掉任务栏 / 托盘处的发虚；纯资源替换，未改动任何 Rust / TS 逻辑。
- **缩略图预览头部图标发虚**：`src-tauri/src/lib.rs` 新增 `icon_big` 模块，把任务栏按钮（读 `ICON_BIG`，24×scale）、hover 任务栏弹出的缩略图预览头部（读 `ICON_SMALL`，16×scale = `SM_CXSMICON`）与系统托盘（16×scale）拆分为三个图标槽分别按 DPI 喂精确尺寸，修掉预览头部 24px 图标被 shell 双线性缩糊的问题；`src-tauri/Cargo.toml` 为 windows-sys 补 `Win32_UI_WindowsAndMessaging` 与 `Win32_Graphics_Gdi`，`scripts/gen_app_icons.py` 文档补「两个消费者读不同槽」的实测结论，`src-tauri/src/icon_assets.rs` 随之重生成。

## [0.2.3] - 2026-09-14

### 新增功能
- **自定义标题栏与暖纸米色主题**：`src-tauri/tauri.conf.json` 窗口 `decorations: false`，新增 `src/components/TitleBar.tsx`（品牌区 OML 标 + 最小化/最大化还原/关闭），`src-tauri/capabilities/default.json` 补 `core:window:allow-minimize` / `toggle-maximize` / `maximize` / `unmaximize` / `close` / `start-dragging`；`src/App.css` 整体切换为暖纸仪表台 token（米黄底 `#faf5e6`、赤陶 accent `#c45c26`、木纹棕标题栏、卡片表面与描边全套变量），`src/App.tsx` 外层包 `TitleBar` + `app-shell`，日志终端仍保持深色。`src/i18n/messages.ts` 新增 `titlebar.minimize` / `titlebar.maximize` / `titlebar.restore` / `titlebar.close` 双语键。
- **系统性能面板占用条**：`src/components/MetricsPanel.tsx` 新增 `Meter` 组件，CPU / 内存 / GPU 利用率与显存占用改为横向占用条 + 百分比，≥70% 高亮、≥90% 用停止色；内存与显存明细（已用/总量、温度）下移为次要行。收起态仍显示紧凑百分比摘要。

### 功能优化
- **主窗口默认宽度 1120**：`src-tauri/tauri.conf.json` 的 `width` 由 1100 调整为 1120，配合性能面板栅格对齐。
- **性能面板与右栏卡片栅格对齐**：`src/components/MetricsPanel.css` 行布局改为 label / meter / 百分比 / 明细固定列，与右侧日志卡片边缘对齐。

### Bug 修复
- **右栏卡片右边缘向内缩进约 8px**：`src/App.css` 的 `.log-side` 移除 `scrollbar-gutter: stable`（右栏容器本身无溢出，日志在终端面板内部滚动；常驻预留槽导致系统性能与日志卡片无法与标题卡片对齐）。
- **标题栏拖拽误触发与加载期无窗控**：`src/components/TitleBar.tsx` 拖拽改为 Pointer 事件 + 位移阈值武装（未最大化/从其它窗口点入均不因单击立刻拖走或还原），用 Pointer Capture 保证划出标题栏仍可完成拖拽；`src/App.tsx` 配置加载中（`!config`）仍渲染 `TitleBar`，避免 `decorations:false` 下加载期无系统窗控。

## [0.2.2] - 2026-09-07

### 新增功能
- 无

### 功能优化
- 无

### Bug 修复
- **停止服务后不再把自己的服务误报为外部服务**：`src-tauri/src/lib.rs` 的 `stop_server_inner` 原先在发出终止请求的同时就复位受管态（`managed=false` / `pid=None`），而 llama-server 真正让出端口还要走完「礼貌等待 1.5s + 强制终止 + 套接字回收」（Windows 下 `CTRL_C_EVENT` 对非进程组 leader 无效，必然走满这段）；期间 `get_status` 看到「端口仍应答 + 归属不明」会记一条「检测到外部服务在该地址监听」、前端渲染出「外部服务」徽章。新增停止宽限期：`stop` 时记下目标 `host:port`，`get_status` 在窗口期内保持沉默（不写结论性日志、不把 `running` 翻成 `true`），新进程接管或端口释放即结束窗口，超时回归常态、真实外部服务仍如实提示。纯后端内部状态，`ServerStatus` / `src/types.ts` 契约不变。
- **日志面板放大按钮默认隐藏**：`src/App.css` 的 `.term-maximize` 改为默认 `opacity:0 + pointer-events:none`，仅在鼠标 hover 终端视口（`terminal-viewport`）或键盘 `focus-visible` 时显示，并加 `opacity` 过渡避免突兀闪现；修复空日志状态下放大按钮与「暂无日志输出…」占位文案重叠的问题，平时不挡字、功能保留。
- **更新下载窗准备阶段不再假装进度**：`src/components/UpdateDialog.tsx` 原先在 `tauri-plugin-updater` 的 `Started` 事件到来前（`total` 未知、`received` 为 0）仍硬填 40% 宽度进度条并配「正在下载…」标题，与下方「0 B」自相矛盾。新增 `update.preparing`（zh/en），`total` 未知时标题改为「正在准备下载…」；`src/App.css` 新增 `.progress-bar--indeterminate` 以横向平移动效替代固定 40% 宽度；底部文案在 `received` 为 0 时显示省略号，不再显示 `0 B`。

## [0.2.1] - 2026-09-06

### 新增功能
- **重复参数黄字提醒（解析预览 + 高级参数卡片）**：一键传参粘贴的命令行中若同一参数出现多次（含别名，如 `-c` 与 `--ctx-size`），解析预览会以黄字列出重复 flag 并把重复行标黄——只提醒不拦截，不阻止保存、不改变套用行为。实现：`src/lib/parseArgs.ts` 新增 `flagIdentityOf`（flag→归一身份的唯一入口，已知 flag 按落点归一为 `field:<field>` / `structured:<key>`，未收录的自定义 flag 按 `extra:<flag>` 精确同名判定），`buildPlan` 经统一入口 `pushRow` 维护与预览行严格对齐的身份平行数组，汇总出 `dupCount` / `dupFlags`；`src/components/RawParams.tsx` 在预览标题旁显示黄字提醒、行级 `dup` 黄色盖过自定义紫色。高级参数卡片（`src/components/AdvancedParamsPanel.tsx`）同口径复用 `flagIdentityOf`，把生效中的基础/结构化/自定义条目按身份分组计数，同一身份被 ≥2 个生效条目占用即在该身份下所有条目名称旁挂黄字 `DupBadge`（禁用项不参与判定）；`src/i18n/messages.ts` 补 `rawParams.previewDup` / `advanced.dupBadge` 等双语键，`src/App.css` 配套 `.dup-warn` / `.dup-badge` / `.dup` 样式。

- **日志窗口支持放大与 ESC 还原**：`src/components/LogPanel.tsx` 工具栏新增放大/还原悬浮按钮（`src/App.css` 新增 `.term-maximize`），放大态日志面板脱流为固定浮层，盖住顶部标题卡以外的全部区域；浮层 top 用 `useLayoutEffect` 实测标题卡底边（窗口 resize 重测），避免先以回退位置闪一帧；放大态下按 ESC 还原（对话框开着时让位给对话框的自关逻辑）；只切换样式与监听、不重建终端 DOM，贴底跟随/时间显隐等状态原样保留。`src/i18n/messages.ts` 新增 `log.maximize` / `log.restore` 双语键。

- **原始参数编辑态标题与操作按钮吸顶**：`src/App.css` 的吸顶规则由仅 `.advanced-panel .section-header` 扩展为同时命中 `.raw-params.editing .section-header`——原始参数编辑态下，标题与「复原」「完成」按钮随卡片滚到顶部时仍可见可操作（只读态不吸顶，保持现状）；吸顶位置沿用既有 CSS 变量 `--config-manager-h`，钉在常驻吸顶的配置管理卡片正下方不重叠。

### 功能优化
- 无

### Bug 修复
- **模型加载期间无法中途停止服务**：`src-tauri/src/lib.rs` 的 `start_server` 原先要等就绪轮询（最长 90 秒）结束才写 `managed=true`，加载期间 `get_status` 报 `managed=false` → 前端停止按钮置灰、`stop_server_inner` 拒绝停止，用户只能干等或杀进程。修复：进程拉起即记受管态（running 保持 false，就绪后自然翻转）；`start_server` 守卫条件由 `running && managed` 改为「受管且进程仍存活」（否则加载中重复点启动会 spawn 出第二个 llama-server）；新增 `LAST_USER_STOP_PID` 原子标记区分启动等待期进程退出的两种成因——用户手动停止（静默成功收场）与进程自行崩溃（照常报「启动失败」）；前端 `useServer.ts` 轮询门控补 `starting` 态，保证启动期间 ~1.5s 内点亮停止按钮并及时感知就绪。
- **慢加载不再误报「启动较慢」，报错透传具体原因**：`start_server` 等待超时且进程存活时，原先返回 Err 弹「启动较慢」提示，实为模型加载慢的误报；改为静默转后台监控（写入一条 info 日志说明已转后台，`get_status` 轮询接管，端口就绪自动翻转为运行中），窗口内进程退出才判启动失败。另外 `src/hooks/useServer.ts` 的启动错误提示原只认 `Error` 实例，后端以 String 返回的具体原因（端口占用/路径不存在/进程退出等）被笼统兜底文案吞掉，现在优先透传后端原文。

## [0.2.0] - 2026-09-05

### 新增功能
- **推理性能指标展示**：新增 `src-tauri/src/perf.rs`，解析 llama-server 日志中的 timings 行（兼容时间戳/slot 前缀与 ConPTY 折断行拼接），维护预处理/生成速度的最近一次与进程生命周期平均（Σtokens/Σ时间），经新事件 `perf://update` 推送前端；服务启停即清零测量窗口。`src/components/MetricsPanel.tsx` 展开态显示预处理/生成的「最近·平均」与累计请求数，`src/types.ts` 同步 `PerfSnapshot` IPC 契约，`src/i18n/messages.ts` 补 `metrics.*` 双语键。
- **运行日志落盘**：llama-server 运行日志逐行写入 `%APPDATA%/OhMyLlama/logs/llama-server_*.log`，滚动保留 20 份；`src-tauri/src/lib.rs` 新增 `open_logs_dir` 命令（注册进 `generate_handler!`），`src/components/LogPanel.tsx` 工具栏新增「日志文件」按钮直达目录。
- **多模态投影（--mmproj）与聊天模板文件（--chat-template-file）支持文件选择器**：`scripts/gen_structured_params.py` 引入 `FILE_PICKER` 旁路标注，`ParamSpec` 新增 `widget` 字段（仅提示前端控件形态，序列化与 `to_args` 语义不变），重跑生成同步 `src-tauri/src/params.rs`；`src/components/AdvancedParamsPanel.tsx` 按 `spec.widget === 'file'` 数据驱动渲染「输入 + 浏览」，选中即回填提交，无逐参数硬编码。

### 功能优化
- **显卡型号并入 GPU 行，收起态预览补生成速度**：`src/components/MetricsPanel.tsx` / `MetricsPanel.css` 将显卡型号并入 GPU 一行显示，收起态摘要附预处理/生成速度。
- **文件浏览默认目录更贴心**：聊天模板文件（`--chat-template-file`）浏览默认从 llama-server 路径所在目录打开；mmproj 浏览默认从已设置的模型目录打开（`src/components/AdvancedParamsPanel.tsx`）。

### Bug 修复
- **上下文长度输入清空后不再自动补 0**：`src/components/AdvancedParamsPanel.tsx` 数字字段清空后保持空白（原失焦即回填 `0`，打断连续输入），`src/i18n/messages.ts` 补占位提示键。
- **启动失败提示改用 Toast**：`src/hooks/useServer.ts` 启动失败提示由弹窗改为与其他操作一致的轻量 Toast。

## [0.1.10] - 2026-09-05

### 新增功能
- **日志时间显隐开关**：`src/components/LogPanel.tsx` 工具栏新增「时间」切换按钮，可在日志行前显示/隐藏时间戳；开关状态存入设置（`src-tauri/src/lib.rs` 的 `AppSettings` 新增 `log_show_timestamp` 字段，`#[serde(default)]`，旧 `settings.json` 向后兼容；新增 `get_log_show_timestamp` / `set_log_show_timestamp` 命令注册进 `generate_handler!`），`src/types.ts` 同步 IPC 契约。关闭时后端日志正文不再含时间列，日志正文铺满整行；`src/i18n/messages.ts` 新增 `log.toggleTimestamp` / `log.showTimestamp` / `log.hideTimestamp` 中英双键。
- **路径字段「打开」按钮（系统文件管理器直达）**：`src/components/PathField.tsx` 为 llama-server 路径与模型目录输入框在已有值时显示「打开」按钮，一键在系统文件管理器中定位该目录/文件。`src-tauri/src/lib.rs` 新增 `open_in_file_manager` 命令（Windows 走 `explorer /select,`、macOS 走 `open -R`、Linux 走 `xdg-open`，按目标存在性自动选择暴露文件还是目录），`src/components/BasicParamsPanel.tsx` 为模型目录字段接线；`src/i18n/messages.ts` 新增 `path.open` 中英双键，`src/App.css` 配套按钮样式。

### 功能优化
- **下拉展开时自动滚动到当前选中项**：共享 hook `src/hooks/useDropdownSearch.ts` 在下拉展开时把当前选中项 `scrollIntoView` 定位到可视区顶部，长列表（如模型候选）展开后无需手动寻找当前值；`src/components/ConfigManager.tsx` / `src/components/ModelSelect.tsx` 接线传递选中值。
- **「浏览」按钮文案去掉省略号**：`src/i18n/messages.ts` 的 `path.browse` 文案由「浏览…」改为「浏览」，与「打开」按钮并列时视觉更一致。

### Bug 修复
- **日志时间戳与墙钟差 8 小时**：`src-tauri/src/lib.rs` 的日志时间戳此前按 UTC 计算（显示与本地时间差 8 小时），改用本地时区（`Local`）格式化。

## [0.1.9] - 2026-09-04

### 新增功能
- **模型目录「最近使用」候选**：模型目录输入框升级为与 llama-server 路径输入框同款的「输入 + 候选」组合框，两处共用同一套后端路径历史机制。`src-tauri/src/lib.rs` 将原 llama-server 专属的 `server_key` / `remember_recent_server` / `server_candidates` 泛化为 `path_key` / `remember_recent_path` / `path_candidates`（候选来源由调用方按路径种类提取：`llama_server_path` / `model_dir`，合并、归一化去重、排序与 MRU 上限 10 的语义全部共享，纯函数可直接单测）；`AppSettings` 新增 `recent_model_dirs` 字段（`#[serde(default)]`，旧 `settings.json` 向后兼容），新增 `list_recent_model_dirs` / `remove_recent_model_dir` 命令（注册进 `generate_handler!`），`start_server` 成功拉起后在记 llama-server 路径的同时 `touch_model_dir_used`。前端 `src/types.ts` 将 `ServerCandidate` 更名为 `PathCandidate`（载荷注释同步），`src/hooks/useServer.ts` 新增 `modelDirCandidates` / `forgetModelDir` / `refreshModelDirCandidates`（与路径候选同批刷新：挂载、窗口聚焦、启动成功后），`src/components/BasicParamsPanel.tsx` 为模型目录字段传入 `suggestions` / `onRemoveSuggestion`，`src/components/PathField.tsx` 类型注解同步（组合框本体零改动即复用）。llama-server 路径与模型目录历史各自独立记账、互不串扰。
- **选择配置下拉可搜索**：`src/components/ConfigManager.tsx` 的下拉框获得与「选择模型」同款的搜索能力——抽出共享 hook `src/hooks/useDropdownSearch.ts`（过滤 / 打开聚焦 / 点外关闭 / 空间不足向上展开 / 回车选中首项，`ModelSelect` 与 `ConfigManager` 共用，消除两处重复逻辑）。配置条目统一渲染：默认配置按展示文案参与搜索且不显示 ✎/×，命名配置按名称过滤并保留重命名 / 删除按钮。`src/i18n/messages.ts` 新增 `config.searchPlaceholder` / `config.noMatch` 中英双键；视觉复用 `.model-search` 系列样式，零新增 CSS。

### 功能优化
- **首次启动语言跟随系统**：`src/i18n/I18nProvider.tsx` 的 `detectLang` 在无已保存语言偏好（首次启动）时改为按 `navigator.language` 判定——`zh` 前缀 → 中文，其余 → English（原固定返回中文）；`localStorage` 不可用同样退回系统语言检测，仅当 `navigator` 也不可用时才兜底中文。已手动切换过语言的用户行为不变（保存的偏好优先）。
- **设置浮窗「更新」卡片版本行布局**：`src/App.css` 的 `.settings-meta-row` 由两端分布（`space-between`）改为左侧聚拢成组，版本标签、版本号、NEW 徽标与检查按钮视觉归拢。

### Bug 修复
- 无

## [0.1.8] - 2026-09-03

### 新增功能
- **日志面板按需扩窗「加载更早日志」**：`src/components/LogPanel.tsx` 引入渲染窗口（`INITIAL_VISIBLE_LOGS = 800` / `LOAD_OLDER_STEP = 800`），默认只渲染过滤结果的尾部 800 行，仍有更早日志时顶部出现「↑ 加载更早日志」按钮按批扩窗（`src/i18n/messages.ts` 新增 `log.loadOlder` 中英双键，`src/App.css` 新增 `.term-older`）。满载 5000 行 × 每行 4 节点 ≈ 2 万 DOM 节点，此前每次批量 flush 都对全表做 reconciliation；改为窗口化后不引入虚拟滚动依赖即把开销降一个量级，流式场景（用户只关心最新输出）代价恒定。

### 功能优化
- **CPU 占用优化（前端渲染与轮询链路）**：静态审查结论与实施记录见 `docs/cpu-memory-audit-2026-09-03.md`（无内存泄露；2 处高优先级 CPU 热点 + 2 处中优先级持续开销，四项均已落地）。`src/hooks/useServer.ts`：`log://line` 增量行先写入 `logBufferRef`（ref 承载，高频写不参与渲染），由 `LOG_FLUSH_MS = 200` 定时器批量 flush 进 state，渲染频率与日志行频解耦（模型加载期 llama-server 以 `\r` 原地刷进度，逐行 `setLogs` 会让整棵 App 以行频重渲染）；行 key 由 `${ts}-${index}` 改单调递增 id（新增前端派生类型 `LogLine = ServerLogLine & { id }`，IPC 契约 `src/types.ts` 不变），消除后端有界缓冲满载 `shift()` 后全列表 key 变化导致的整列表重挂载；`setStatus` 前经 `sameStatus` 浅比较去重，服务静止时不再每 1.5s 触发全树重渲染；`handleClearLogs` 与 `log://clear` 一并丢弃未 flush 的缓冲行，保持清空时序语义。轮询频率随窗口可见性切换（可见 1.5s / 隐藏或托盘常驻 8s，`visibilitychange` 重建定时器），`src/components/MetricsPanel.tsx` 同构处理；状态轮询再加门控——仅 `managed || running` 时探测，空闲态 `useInterval` 传 `delay = null` 完全停表（外部起停服务属用户自身行为，OML 不为外部状态兜底探测；本应用启动撞端口时 `start_server` 即报失败，用户有反馈；冷启动必无受管进程，挂载时一次性 `loadStatus` 确认初始态）。
- **后端进程探测与状态锁优化**：`src-tauri/src/lib.rs` 的 `is_process_running` 原每次调用 `System::new_all()` + `refresh_processes()` 全量枚举整机进程表（受管期间每 1.5s、启动等待期每 500ms 各一次），改为 `static PROCESS_PROBE_SYS: LazyLock<Mutex<System>>` 常驻实例 + `refresh_process(pid)` 单点增量刷新（与 `metrics.rs` 的 `SYSTEM` 分离，二者刷新语义不同、互不干扰）；`get_status` 的 `probe_health` 移出状态锁执行（该探测同步阻塞最长约 2.3s = 连接超时 800ms + 读超时 1500ms，端口被「TCP 可连但不回 HTTP」的服务占用时才会走满），消除劣化路径下 `stop_server` / `start_server` / `open_preview` 排队等锁；`owned_alive` 仍在拿锁后计算，语义不变。
- **设置浮窗「更新」卡片整合**：`src/components/SettingsDialog.tsx` 将原先分散的版本信息、「检查更新」/「自动检查」开关与「更新代理」合并为单一「更新」卡片（`sectionIcons.proxy` 改为 `update`，新增 `settings.update` / `settings.updateHint` 文案），版本行与待更新徽标、检查按钮同排；「关于」卡片改为应用简介（新增 `about.desc`）+ 仓库入口。`src/App.css` 配套 `.settings-meta-row` 等样式，降低设置页信息密度。

### Bug 修复
- **外部服务占用端口被误标为本应用「运行中」**：后端 `get_status` 只要配置端口上有 `/health` 应答就置 `running = true`，归属差异只体现在 `managed`，而展示层判定只看 `running`——外部终端启动的 llama-server 或恰巧占用端口的其他 HTTP 服务会被渲染成自己的服务「运行中」，且此时停止按钮恰为禁用，状态与可执行操作自相矛盾。修复：展示态由四态扩为五态，判定收敛为纯函数 `src/lib/statusState.ts`（新增 `serverStatusState` / `StatusState`，供 `src/App.tsx` 头部徽章与 `src/components/ControlPanel.tsx` 控制区共用），`running && !managed` 判为「外部服务」并以蓝色信息态呈现（新增 `status.external`），地址行明确提示占用（新增 `control.externalAddr`）、「打开预览」禁用，停止按钮的红色危险态改由 `managed` 判定（仅受管含加载中时出现）。后端语义未动，仍忠实表达「端口有应答但不归本应用管」。
- **关闭询问弹窗选「直接退出」后应用无响应**：`src-tauri/src/lib.rs` 的 `resolve_close_choice` 是 `async` 命令（跑在 tokio worker 线程上），原先调用 `graceful_exit`，而后者内部 `tauri::async_runtime::block_on` 会在 runtime 线程上嵌套创建 runtime，触发 tokio panic「Cannot start a runtime from within a runtime」——表现为点「直接退出」后既不退出也无任何报错。改为直接 `stop_server_inner(&app).await` 后再 `app.exit(0)`（`app.exit` 先于 `Ok` 返回终止进程，前端该次 invoke 响应丢失属预期）；`graceful_exit` 补注释限定其仅可用于主线程 / 事件循环上下文（托盘菜单、`on_window_event`），该约束同源适用于 v0.1.7「退出统一走 graceful_exit」的托盘路径。

## [0.1.7] - 2026-09-02

### 新增功能
- **关闭窗口可最小化到系统托盘**：`src-tauri/Cargo.toml` 为 tauri 启用 `tray-icon` feature；`src-tauri/src/lib.rs` 创建托盘——左键单击恢复窗口，右键菜单「显示 / 退出」，菜单文案由前端经 `set_tray_labels` 命令按 i18n 下发（切语言后同步）。关闭分流收拢到 `on_window_event`：选托盘时仅隐藏窗口、服务照常运行；退出统一走 `graceful_exit` 先停服再退出，替换原先端 `tauri://close-requested` 监听（`prevent_close` 下该事件仍会发出，曾会在托盘场景误停服务）。`AppSettings` 新增 `minimize_to_tray` 三态偏好（`None`=每次询问 / `Some(true)`=托盘 / `Some(false)`=直接退出），旧 `settings.json` 缺字段按 `None` 解析、向后兼容。前端新建 `src/components/CloseBehaviorDialog.tsx`：首次关闭窗口时弹窗询问，勾选「记住选择」固化偏好；设置浮窗新增「关闭窗口时」三选一。`src/types.ts` 同步 `AppSettings`，`src/i18n/messages.ts` 补双语文案，`src/App.tsx` 接线。
- **llama-server 路径「输入 + 候选」组合框**：`src/components/PathField.tsx` 由纯输入框升级为聚焦即弹候选列表。候选两来源：本机最近启动成功过的路径（`settings.json` 新增 `recent_servers` 字段，MRU 上限 10，`lib.rs` 在启动成功时经 `remember_recent_server` 记录）+ 各命名配置里已填的路径（每次现扫 `configs.toml`，不落盘、不改配置结构），因此首次启动前也有内容。判重统一走 `server_key`（trim + `\` 转 `/` + 小写），与前端候选过滤同构，避免「看着一样其实两行」；配置路径按 `server_key` 排序补在后面，抵消 HashMap 迭代顺序不稳定。被命名配置占用的路径不显示删除 ×；`save_settings` 改为读-改-写，避免新字段覆盖 `settings.json` 其他设置。新增 `list_recent_servers` 命令与 `ServerCandidate` 类型（`src/types.ts` 同步），`src/components/BasicParamsPanel.tsx` 换用组合框。
- **配置命名弹窗「填入模型名称」按钮**：`src/components/NameDialog.tsx` 新增一键把所选模型文件名回填到名称输入框（自动去掉目录与 `.gguf` 后缀，`src/lib/advanced.ts` 新增 `modelBasename`）。三种弹窗形态取各自候选：「另存为」取当前表单模型，「重命名」取被重命名配置的模型（下拉框可重命名非激活配置，不能沿用表单值），「新建空配置」无候选则不显示按钮。按钮 `mousedown` 阻止默认行为以保持输入框焦点，回填后回车仍是提交。`src/hooks/useServer.ts` 提供各形态候选模型，`src/i18n/messages.ts` 补双语文案。
- **应用内展示更新说明**：更新弹窗原先只有占位正文（`latest.json.notes` 恒为空），用户在应用内看不到新版本改了什么。新建 `src/components/ReleaseNotes.tsx` 渲染 Markdown 子集（标题 / 列表 / 引用 / 粗体 / 链接），`ready` 态保留 version/body 在「重启安装」确认界面继续展示；新增「在 GitHub 查看完整说明」链接，`REPO_URL` 抽到 `src/lib/repo.ts` 与设置页共用。CI `.github/workflows/release.yml` 新增「Read release notes」步骤，按 tag 名读 `.dev_docs/release-notes-vX.Y.Z.md` 注入 `releaseBody`（同时落 GitHub Release 正文与 `latest.json.notes`）；发布指南与模板改为要求说明文件在打标签前随版本号一起 commit。

### 功能优化
- **轻量提示（toast）可手动关闭**：原 toast 为纯 div + 2.2s `setTimeout`，鼠标悬停也会消失、误操作时看不清内容。抽成 `src/components/Toast.tsx`：底部进度条动画走完才关闭，悬停暂停动画，点 × 立即关闭；消失时机直接监听该动画的 `animationend`，倒计时与动画同源、不会与 CSS 时长失步；`src/hooks/useServer.ts` 只存消息与用于重挂载重置动画的序号，避免每帧刷新进度导致整个 App 重渲染。
- **设置浮窗分组卡片化**：`src/components/SettingsDialog.tsx` 选项按组以卡片呈现，选项行整行可点、图标辅助扫读（`src/App.css` 配套样式），降低长表单的视觉密度。
- **自动检查更新对已忽略版本静默**：`src/hooks/useUpdater.ts` 新增 `dismissedRef`——用户点过「以后再说」或关闭弹窗的版本，自动检查不再重复弹提示与徽标，直到出现更高版本；手动检查不受此限制（那是用户主动要的反馈）。

### Bug 修复
- **手动「检查更新」被误判为自动检查**：设置页按钮 `onClick={onCheckUpdate}` 把点击事件对象透传进 `check(auto)`，事件对象为 truthy 被当成自动检查——v0.1.6 中手动检查无更新时毫无反馈、发现更新也不弹主窗（仅角落提示）。`check` 签名改为 `auto?: boolean` 且只认字面 `true`（`auto === true`），手动检查恢复正常弹窗与「已是最新」反馈。

## [0.1.6] - 2026-08-27

### 新增功能
- **HuggingFace / 推测解码参数识别（一键传参）**：`src/lib/parseArgs.ts` 在 `FLAG_INFO` 新增 `--hf` / `--hfd` / `--spec-draft` / `--spec-draft-n-max` / `--spec-draft-n-min` / `--spec-draft-p-min` 等条目（`kind:'known'`，原样转发并在「原始参数」卡片以友好文案展示），并在解析时剥离 shell 行续接符 `\`（多行命令行行尾的续接符不是参数内容）。`src/i18n/messages.ts` 新增对应 `preview.hf` / `preview.hfd` / `preview.spec_draft*` 中英文案。粘贴含 HuggingFace 仓库或推测解码（draft model）的命令行不再因换行续接符而解析错位。

### 功能优化
- **性能卡片 GPU 单行显示**：`src/components/MetricsPanel.tsx` + `MetricsPanel.css` 将 GPU 型号、显存、温度合并到同一行（展开态由「型号单独一行 + 显存/温度另起一行」改为「型号一行 + 显存·温度同行」），提升窄栏可读性；收起态保持单行紧凑。复用既有 `metrics.vram` / `metrics.temp` 文案。

### Bug 修复
- **日志实时性 + ConPTY 秒退**：后端 `src-tauri/src/lib.rs` 改用 `portable-pty` 伪终端（PTY）启动 llama-server（`Cargo.toml` 新增 `portable-pty` 依赖），替代原管道重定向——管道下子进程 stdout 被 CRT 全缓冲，表现为「原生日志直到进程退出才一次性涌出」；PTY 让子进程按行缓冲，遇换行即 flush。同时修复 ConPTY 生命周期管理（master PTY 宿主句柄随 `wait_process` 持有到子进程退出，避免刚启动即崩溃）；非 Windows 由 portable-pty 的 `setsid` 建立进程组、Windows 保留 Job Object（`CREATE_NO_WINDOW` 不再需要）。`src/hooks/useServer.ts` 新增 `listenGuarded`，消除 React StrictMode 双挂载下残留事件监听导致的日志双份；日志实时推送处补充空行分隔，流式可读性更佳。

## [0.1.5] - 2026-08-09

### 新增功能
- **支持 Linux 平台**：新增 Linux 安装包（`.deb` / `.rpm` / `.AppImage`），由 CI 在 `ubuntu-22.04` 构建。后端进程守护在非 Windows 上采用 **POSIX 进程组**方案：`start_server` 在 spawn 前经 `std::os::unix::process::CommandExt::process_group(0)` 把 llama-server 放入新进程组（组长即其自身），停止时 `request_graceful_stop` 对进程组发 `SIGINT`（终端 Ctrl-C 的等价信号），兜底强杀 `terminate_process` 向进程组发 `SIGKILL`（ESRCH 忽略）。Windows 侧 Job Object（`KILL_ON_JOB_CLOSE`，launcher 崩溃时内核回收子进程）语义原样保留——统一抽象为 `ProcessGuard`（Windows 持 `Option<JobHandle>` / 非 Windows 空结构体，`is_active()` 判定守护是否建立，字段有真实读取点避免 dead_code 误报）。`src-tauri/src/lib.rs`（全部 Windows 专属 import——`AsRawHandle` / `CommandExt` / `windows_sys`——加 `#[cfg(windows)]` 门控；`signal_console_ctrl_c` 更名 `request_graceful_stop` 并分平台实现）+ `src-tauri/Cargo.toml`（`windows-sys` 移入 `[target.'cfg(windows)'.dependencies]` 非 Windows 不编译；新增 `libc = "0.2"`，为 tauri 依赖树既有 crate、Cargo.lock 已锁定，零新增下载）。
- **支持 macOS（Apple Silicon / arm64）**：新增 macOS 安装包（`.dmg` / `.app.tar.gz`），由 CI 在 `macos-latest`（GitHub 原生 arm64 runner）构建。当前为**未签名版**（Gatekeeper 需右键打开；macOS 自动更新通道待 Apple Developer 证书就绪后启用）。推理侧无需适配——llama.cpp 官方提供 arm64 Metal 预编译二进制。
- **CI 三平台构建矩阵**：`.github/workflows/release.yml` 矩阵由单平台扩展为 `windows-latest` / `ubuntu-22.04`（新增 Tauri v2 官方 Linux 系统依赖安装步骤：`libwebkit2gtk-4.1-dev` 等）/ `macos-latest`；`latest.json` 由 tauri-action 自动聚合三平台更新资产。新增 `.github/workflows/build-check.yml`：dev 分支推送 / 手动触发时在三平台跑 `npm run check` 门禁 + `npm run tauri build` 完整打包冒烟（不发版、不上传产物），使非 Windows 编译问题在合并进 main 前即暴露。

### 功能优化
- 无

### Bug 修复
- 无

## [0.1.4] - 2026-08-08

### 新增功能
- **高级参数内联原始参数对照**：每个高级参数标签直接显示「名称（原始参数）」，如 `上下文长度（--ctx-size）`、`Top-P（--top-p）`。原始 flag 用等宽字体渲染（`App.css` 新增 `.param-flag`，字体栈 `ui-monospace, SFMono-Regular, Menlo, Consolas, 'Liberation Mono', monospace`），解决中文无衬线字体里 `--` 偏高、不居中的问题；flag 与括号包进 `.param-flag-wrapper`（`white-space: nowrap`），避免布尔型参数标签被拆行错位。`src/lib/advanced.ts`（新增 `ADVANCED_FLAG` 映射表，为 9 个传统高级键各配规范长 flag：`--ctx-size` / `--n-predict` / `--n-gpu-layers` / `--threads` / `--batch-size` / `--temp` / `--flash-attn` / `--mmap` / `--mlock`）+ `src/components/AdvancedParamsPanel.tsx`（`withFlag` 改为返回 ReactNode，flag 包进等宽 `<span className="param-flag">`，友好名缺译回退到 flag 时不再重复包裹）+ `src/App.css`（`.param-flag` / `.param-flag-wrapper` + `.bool-field` 增加 `white-space: nowrap`）。

### 功能优化
- **「调整参数」选择器整合**：原「传统可选参数」与「官方参数注册表」分两区块渲染，搜索框被传统参数 chips 挤到第二行。现合并为单一选择器——搜索框置顶，下方 chips 同时含两类参数，按中文名 / key / flag 统一过滤；点击传统参数 chip 走 `onAddKey`，结构化参数 chip 走 `onAddStructuredKey`。`src/components/AdvancedParamsPanel.tsx`（新增 `AddableItem` 类型统一描述两类可添加参数，合并 `advanced-chooser` 与 `structured-chooser` 为统一 `structured-chooser`，复用既有样式）。
- **高级参数标题与「调整参数」按钮吸顶**：滚动到卡片底部时，标题与按钮钉在侧栏配置管理卡片正下方，始终可操作，且不影响配置管理卡片原有吸顶。实现上用 `ResizeObserver` 测量配置管理卡片实时高度写入 CSS 变量 `--config-manager-h`（`App.tsx` 新增 effect，依赖 `configReady = config != null` 以正确跨越加载门控时序——首次挂载时 `ConfigManager` 未渲染，`[]` 依赖会提前跑空永不重试，故在 `config` 就绪后才测量）；`.advanced-panel .section-header` 的 `top` 由 `0` 改为 `var(--config-manager-h)`，z-index(4) 低于配置管理卡片(5) 互不遮挡。

### Bug 修复
- **布尔型参数标签错位**：等宽 flag 与中文全角括号被浏览器拆行，导致 `mmap（--mmap）` 等名称、括号、flag 错位到不同行。已通过 `.param-flag-wrapper { white-space: nowrap }` 与 `.bool-field { white-space: nowrap }` 修复。`src/App.css`。
- **自定义参数删除按钮行为不一致**：自定义参数（`ExtraArgRow`）无条件显示删除按钮，而标准 / 结构化参数仅在「调整参数」开启时显示。现自定义参数删除按钮统一受 `adjustingAdvanced` 控制，与另两类参数一致。`src/components/AdvancedParamsPanel.tsx`（`ExtraArgRow` 新增 `removable` 属性，两个调用点传 `removable={adjustingAdvanced}`）。

## [0.1.3] - 2026-08-02

### 新增功能
- **服务状态新增「无响应」指示**：受管进程仍存活、但持续不响应（如系统睡眠后 CUDA/GPU 上下文失效挂死）时，顶栏状态徽章显示橙色「无响应」，与「运行中 / 加载中 / 已停止」三者区分。判定锚定「曾可服务」——仅当 `managed && 曾观测到 running===true && 连续 !running ≥ 60s（UNRESPONSIVE_MS）` 才置位；从没 Ready 过（大模型仍在慢加载）的进程**永不**进「无响应」，从而从结构上排除慢加载误判。`src/hooks/useServer.ts`（新增 `unresponsive` 状态 + `wasReadyRef`/`unreachableSinceRef` 两 ref + 模块常量 `UNRESPONSIVE_MS`，逻辑落在 `loadStatus` 内单一真源；`running===true` 或 `managed===false` 时清零）+ `src/App.tsx`（四态分支解构 `unresponsive`）+ `src/i18n/messages.ts`（新增 `status.unresponsive` 中「无响应」/英「Unresponsive」）+ `src/App.css`（新增 `.status.unresponsive` 橙 `#ffedd5`/`#9a3412`）。

### 功能优化
- **顶栏状态徽章升级为感知「加载中」**：原徽章只看 `running` 布尔（二态：运行中/已停止），导致「本应用已拉起进程、但模型尚未就绪（GET /health 未返回 200）」时误标红「已停止」。现感知 `managed` 字段，新增黄色「加载中」态，与控制区「模型加载中…」、启动按钮「启动中…」口径一致。`src/App.tsx`（状态推导三态→四态分支）+ `src/i18n/messages.ts`（新增 `status.loading` 中「加载中」/英「Loading」）+ `src/App.css`（新增 `.status.loading` 黄 `#fef3c7`/`#92400e`）。
- **系统唤醒即刷新服务状态**：原前端每 1.5s 轮询 `get_status` 一个 JS 定时器，系统睡眠/休眠期间被挂起，唤醒后需等最多一个周期才反映「睡眠中进程被回收/挂死」。现新增监听 Tauri 应用级事件 `tauri://resume`，系统唤醒即刻触发 `refreshNow()`（从轮询体抽出的 `useCallback` 单一真源，轮询与唤醒事件共用），状态秒级回正。`src/hooks/useServer.ts`（抽出 `refreshNow` + `resume` effect，补 `useCallback` import）。

### Bug 修复
- **修复系统睡眠/休眠后状态不刷新**：外部终端/任务管理器杀掉受管进程本已由 1.5s 轮询 + 后端 `owned_alive = managed && is_process_running(pid)` 自检复位正确捕捉；唯一缺口在系统睡眠——唤醒后状态延迟反映。已通过上面的 `tauri://resume` 即时刷新闭环解决（纯前端、零新依赖、不破分层）。

## [0.1.2] - 2026-08-02

### 功能优化
- **高级参数面板升级为数据驱动注册表（覆盖约 162 个官方 llama-server 参数）**：原高级参数仅含少量固定字段 + 约 150 个「已知 flag 原样透传」（粘贴进 extra_args，无结构化 UI）。现新增后端 `src-tauri/src/params.rs` 的 `PARAM_REGISTRY`（`&'static [ParamSpec]`，由 `scripts/gen_structured_params.py` 从识别表一次性生成，含类型 / 默认值 / 取值范围 / 枚举选项），`ServerConfig` 仅增 `enabled_structured_params` / `disabled_structured_params` / `structured_params` 三字段（枚举表（HashMap）置于结构体末尾以满足 TOML 序列化「表须在标量后」约束）；`build_server_args` 通用序列化启用项（bool 真值输出裸 flag、其余空值视为未设置）；前端 `get_param_registry` 拉取注册表后通用渲染 `AdvancedParamsPanel` 的 `StructuredParamRow`（按 ptype 分派 checkbox / number / select / input、可搜索过滤、支持临时禁用），未知 flag 仍原样透传。对应 `src-tauri/src/lib.rs` + `src-tauri/src/params.rs`（新增）+ `src/types.ts` + `src/lib/parseArgs.ts`（`structuredKeyOf` 复用 `preview.<key>` 后缀路由 known 解析到结构化、零新增识别字段）+ `src/hooks/useServer.ts`（拉注册表 + 四个结构化操作）+ `src/components/AdvancedParamsPanel.tsx` + `src/i18n/messages.ts`（中/英 `advanced.structured.*` 162 条 + 搜索文案）+ `src/App.tsx` / `src/components/RawParams.tsx`（接线传 registry）+ `scripts/gen_structured_params.py`（新增）。
- **i18n 模块拆分**：`src/i18n/index.tsx` 拆为 `I18nProvider.tsx`（组件）与 `useI18n.ts`（context + hook），桶文件仅 re-export，消除 `react-refresh/only-export-components` 告警，符合 Fast Refresh 单一导出约定。对应 `src/i18n/index.tsx` + `src/i18n/I18nProvider.tsx`（新增）+ `src/i18n/useI18n.ts`（新增）+ `src/main.tsx`（改从 `./i18n/I18nProvider` 导入组件）。
- **AGENTS.md 补充奥卡姆剃刀与可维护性平衡准则**：新增必须主动抽象的 3 条触发信号（逻辑重复 / 修改影响面大 / 业务易变），优先「未来改起来省力」而非「当下代码最少」。

### Bug 修复
- **运行中检测误报（端口已通但模型未就绪）**：原 `running` 用裸 TCP connect 探活，llama.cpp 某些构建先 bind 端口、后加载模型，导致端口刚 bind、模型未加载完成就误报「运行中」、点开预览连不上。现改用 llama.cpp 始终开启的 `GET /health` 就绪探针（`probe_health` + `HealthProbe` 枚举：Unreachable / Loading / Ready，TCP connect + 手写最小 HTTP，`200` / 非 503 = Ready、`503` = Loading、连不上 = Unreachable；纯标准库 `TcpStream` 无新依赖），`running = matches!(probe_health, Ready)`；`start_server` 改为 `wait_until_ready` 轮询 `/health` 直到 200（≤90s，不持锁）。前端 `ControlPanel` 启动按钮按 `managed` 禁用（防加载中重复拉起）、`managed && !running` 显示「模型加载中…」。对应 `src-tauri/src/lib.rs` + `src/components/ControlPanel.tsx` + `i18n/messages.ts`（新增 `control.loading`）。
- **启动阶段原生日志不实时 / 丢失**：原重写 `start_server` 时把原生日志读取（`wait_process` 的 `spawn`）挪到阻塞等端口就绪（`wait_until_ready`，≤90s）之后，导致模型加载期输出堵在 OS 管道无人读——前端「原生」模式启动阶段看不到实时日志、且管道写满反压 llama-server 拖垮启动。现把 `wait_process` 的 `spawn` 挪回 `cmd.spawn()` 之后、`wait_until_ready` 之前，与就绪探测安全并发。对应 `src-tauri/src/lib.rs`。
- **原生日志契约：raw = 完整日志（命令行 + 全部输出）**：确立 raw（原生）模式展示全部行——`cmd`（我们发出的命令行）+ `raw`（子进程原样输出）+ 应用结构化消息（`info` / `warn` / `error`）；brief（简要）模式仅应用结构化消息（`level` 既非 `raw` 也非 `cmd`）。后端 `pump_reader` / `channel` 只传纯文本、`consumer` 仅 append 一条 `level="raw"`（修复此前每行记两条导致的重复行）；渲染统一加 `[level]` 前缀（含 `[cmd]` / `[raw]`）。对应 `src-tauri/src/lib.rs` + `src/components/LogPanel.tsx`。

## [0.1.1] - 2026-07-28

### 新增功能
- **下拉选项悬浮提示（仅截断项）**：模型选择器与配置管理下拉框中，文本过长被省略号截断的选项，鼠标 hover 时显示完整文本的悬浮提示，且**仅当该项确实被截断**时才弹出（短文本不弹窗）。新建 `src/components/TruncatedText.tsx`（纯展示、零外部依赖）：用 `scrollWidth > clientWidth + 1` 判断真实溢出，提示经 `createPortal` 挂到 `document.body` 并以 `position: fixed`（按视口坐标）渲染，避免被下拉列表的 `overflow` 裁剪；下方空间不足时自动翻到选项上方；`pointer-events: none` 不挡点击。接入 `ModelSelect.tsx`（模型名选项 + 收起态触发器）与 `ConfigManager.tsx`（配置名选项含 default + 触发器）；`App.css` 新增 `.option-tooltip` 样式，`.select-value` 补 `min-width: 0` 以支持内部截断。高级参数面板的 2 个原生 `<select>`（n_gpu_layers / flash_attn）选项均很短不会截断、且原生弹窗由 OS 渲染无法逐项提示，按奥卡姆剃刀未改造。

### 功能优化
- **「分享参数」更名「分享配置」**：配置管理卡片分享按钮文案 `config.share` 中英文案由「分享参数」/「Share Params」改为「分享配置」/「Share Config」（`src/i18n/messages.ts`），同步 README 与 `App.tsx` / `parseArgs.ts` 注释；`IconButton` 的 `label` 同时驱动 `title` 与 `aria-label`，一并更新。
- **分享 / 复制语义区分**：分享复制当前选中配置的**已落盘快照**（不含未保存改动），复制复制框内**当前态**（含未保存改动）。`App.tsx` 的 `shareConfig` 复制来源由 live `config` 改为 `activeName === 'default' ? defaultConfig : configs[activeName]`（`defaultConfig` 纳入解构），`saved ?? config` 兜底；`RawParams.tsx` 的【复制】保持 `configToCommand(config)`（框内当前态）不变。
- **分享成功提示带配置名**：新增 i18n `app.share.copiedNamed`（`已复制 {name} 的参数到剪切板` / `Copied {name} parameters to clipboard`），`shareConfig` 传入 `activeName === 'default' ? t('config.default') : activeName`；原 `app.share.copied`（「已复制启动参数到剪切板」）保留给【复制】按钮。

## [0.1.0] - 2026-07-22

### 新增功能
- **模型选择器支持搜索**：原模型下拉框为原生 `<select>`，无法内置搜索，模型较多时难以定位。现新建 `src/components/ModelSelect.tsx` 以可搜索 combobox 替换，复用项目既有 `.select-box` 自定义下拉样式与点击外部关闭交互（`mousedown` 监听）；列表顶部搜索框对 `.gguf` 文件名做大小写不敏感子串过滤，打开时自动聚焦并清空上次查询；支持 `Enter` 选过滤后首项、`Esc` 关闭；区分「该目录下无 .gguf 模型」与「没有匹配的模型」两种空态；未选模型目录时整体禁用。`BasicParamsPanel.tsx`（用 `<ModelSelect>` 替换原生 `<select>`）+ `ModelSelect.tsx`（新建）+ `i18n/messages.ts`（新增 `basic.searchModel` / `basic.noMatch`，中英）+ `App.css`（删旧 `.model-select` 死样式，新增 `.select-trigger:disabled` 与 `.model-search*` 吸顶搜索框样式）。

- **高级参数卡片支持「临时禁用」**：每个高级参数卡片（除常驻必选的上下文长度 ctx_size 外）新增「禁用 / 启用」开关；禁用后卡片仍显示、已填值保留，但本次启动不把该参数写入 llama-server 命令行（默认值由后端 `ServerConfig::default()` 单一真源，前端无硬编码）。自定义参数（extra_args）行同样支持临时禁用，采用双列表方案：`extra_args` 仅存启用项、`disabled_extra_args` 存禁用但保留的文本，切换即在这两列表间移动整组 `[flag, value]`。后端 `build_server_args`（Rust）与前端 `configToCommand`（预览 / 分享）统一按「启用且未禁用」判断，保证启动命令与「原始参数」卡片展示一致。`src-tauri/src/lib.rs`（新增 `disabled_advanced_params` / `disabled_extra_args` 字段含 `#[serde(default)]` 向后兼容旧配置 + `build_server_args` 跳过禁用项 + 单测 `build_server_args_skips_disabled`）+ `src/types.ts` + `src/hooks/useServer.ts`（`disabledAdvancedKeys` 状态、`toggleDisableKey`、`applyEnabled`/`add`/`remove`/`clearAdvanced` 同步禁用态）+ `src/components/AdvancedParamsPanel.tsx`（每卡禁用开关 + 双列表自定义参数行）+ `src/lib/parseArgs.ts`（`configToCommand` 跳过禁用项）+ `src/App.tsx`（`applyPlan` 套用粘帖命令时清空禁用列表、extra-arg 增删改列表感知 + `toggleExtraArg`）+ `i18n/messages.ts`（中/英 `advanced.disable` / `advanced.enable` / `advanced.disabled`）+ `App.css`（`.field.disabled` 置灰 + `.disabled-badge` 徽标 + `.field-actions`）。

### 功能优化
- **模型下拉框按视口空间自适应展开方向**：原生 `<select>` 无法翻转，自定义 `ModelSelect` 打开时用 `useLayoutEffect`（依赖 `open, models, query`）在绘制前测量 trigger 视口位置、列表实际高度与上下剩余空间——下方放得下则向下（默认），放不下而上方更宽裕则翻转为向上展开（`App.css` 新增 `.select-list.drop-up { top:auto; bottom:calc(100% + 4px) }`）；搜索过滤改变列表高度时重新决策，因在绘制前完成故无闪烁。`ModelSelect.tsx` + `App.css`。

### Bug 修复
- **运行时往模型目录新增模型后列表不刷新**：原下拉框只在 `config.model_dir` 字符串变化时才通过 `useEffect` 扫描一次目录，导致程序运行期间往同一目录下载新 `.gguf` 后，列表停留于启动时的旧快照、必须重启应用才能看到，且「重新选同一目录」因路径字符串不变也不会重扫。现于 `src/hooks/useServer.ts` 的 `model_dir` effect 内额外监听 `window` 的 `focus` 与 `document` 的 `visibilitychange`（可见态），切回窗口 / 从最小化恢复即调用 `loadModels(dir)` 重新向 `list_models` 后端命令拉取并刷新下拉框，无需重启、纯前端、零新依赖。`src/hooks/useServer.ts`。

## [0.0.9] - 2026-07-20

### 新增功能
- **「原始参数」卡片（替代「一键传参」）**：配置管理下方新增只读卡片，以 `configToCommand(config)` 实时派生完整启动命令行，与「必要参数 / 高级参数」卡片共用同一 `config` 工作态，天然实时同步。点击【编辑】进入编辑态——textarea 预填当前命令，改动经 ~300ms 防抖实时回写 `config` 并即时反映到必要/高级卡片；【复原】回到进入编辑时的配置快照（`onRestore` = `setConfig` + `applyEnabled`），【完成】退出并做最终归一化（清掉打字中途产生的脏 `extra_args`）。`src/components/RawParams.tsx`（由 `ParamPaste.tsx` `git mv` 重命名）+ `src/App.tsx` + `src/lib/parseArgs.ts`。
- **未保存改动提示**：`useServer` 新增派生 `isDirty`（`JSON.stringify(config)` 与已落盘基线 `configsRef[name]`/默认配置深比较），覆盖所有面板改动；配置管理标题旁常驻带圈 i 图标，脏时亮起。`src/hooks/useServer.ts` + `src/components/ConfigManager.tsx` + `App.css`（`.unsaved-icon`/`.panel-header-left`）。
- **「恢复配置」按钮**：选择配置下拉框右侧新增环形箭头图标按钮，将当前 live 配置回滚为当前选中配置的已保存版本（`selectConfig(activeName)`）；干净时置灰禁用，有未保存改动时点击弹红色确认框，避免误丢。`src/components/ConfigManager.tsx` + `src/App.tsx`（守卫 `requestRestore`）+ `i18n/messages.ts`（新增 `config.restore*`）。

### 功能优化
- **启动命令展示位置调整**：原生日志置顶的启动参数展示已彻底移除（`useServer` 的 `commandLine` state、相关监听与 `LogPanel` 置顶块全删），统一由「原始参数」卡片展示。`src/hooks/useServer.ts` + `src/components/LogPanel.tsx` + `src/App.tsx`。
- **「原始参数」只读/编辑框体统一**：两态提炼为同一 `.raw-box` 基类（几何/配色/字体只写一处），差异仅 `.raw-box--edit` 修饰符（可拖拽缩放/光标/聚焦描边），根除手动同步导致的尺寸漂移；滚动条改为优雅隐身（`scrollbar-width:none` + `::-webkit-scrollbar{width:0}`），零宽度不占排版空间，切换时文字零位移仍可滚轮/拖选滚动。`src/App.css` + `src/components/RawParams.tsx`。
- **复制按钮提示**：「原始参数」卡片【复制】复制后弹 toast（成功/失败），复用 `app.share.copied`/`copyFailed` 文案。`src/components/RawParams.tsx` + `src/App.tsx`（注入 `showToast`）。
- **`--timeout` 无损往返**：`parseArgs.ts` 注册 `--timeout` 为 `ignore` 类已知 flag，复制出的命令粘回时不污染 `extra_args`，保证往返一致。`src/lib/parseArgs.ts`。
- **文档**：双语 README 核心亮点之上添加概览图，删除英文版空 src 错误图片引用（commit 6360691）。`README.md` / `README_En.md` / `public/overview.png`。

### Bug 修复
- **切配置串台**：在「原始参数」编辑态切换/恢复配置时，残留的旧配置编辑文本与待触发防抖定时器会把旧参数误写进新配置。`useServer` 新增 `configEpoch`，每次从已落盘版本载入 `config` 时 +1；`RawParams` 编辑态重置 effect 依赖由 `[configName]` 扩为 `[configName, configEpoch]`，切换/恢复时强制退出编辑态、清空草稿、清理防抖；自身防抖回写不 bump epoch，不会误重置进行中的编辑。`src/hooks/useServer.ts` + `src/components/RawParams.tsx`。

## [0.0.8] - 2026-07-19

### 新增功能
- **系统性能面板（CPU / 内存 / NVIDIA GPU 实时占用）**：日志面板上方新增性能监控卡片，每 1.5s 轮询一次。后端新增 `src-tauri/src/metrics.rs`（`sysinfo` 采 CPU 全局占用与内存总量/已用，`global_cpu_info().cpu_usage()`；`nvml-wrapper 0.10` 动态加载 `nvml.dll` 采 N 卡利用率、显存已用/总量、温度，无 N 卡/驱动时优雅降级为空列表），以 `static SYSTEM/NVML: LazyLock` 全局单例复用；新增 `get_system_metrics` 命令返回蛇形序列化的 `MetricsSnapshot`，在 `lib.rs` 注册。前端新增 `src/components/MetricsPanel.tsx` + `.css`，挂到 `App.tsx` 日志面板上方。i18n 补 `metrics.*`（中/英）。`src-tauri/Cargo.toml` 新增 `nvml-wrapper` 依赖。

### 功能优化
- **性能面板改为纯数值 + 收起/展开**：移除占用条/迷你折线/每核热力条等图形，改为浅色主题纯文本数值（与全局白卡一致）；卡片头部加朴素文字「收起/展开」按钮（无图标）——展开=完整分行列值（CPU% / 内存 used/total% / GPU 名称·显存·温度），收起=单行紧凑（`CPU x% · 内存 x% · GPU x% · 显存 x%`，多卡以 `/` 分隔，无 N 卡/无总量时不显示显存）。i18n 补 `metrics.collapse/expand`。`src/components/MetricsPanel.tsx` + `.css`。
- **更新代理支持裸本地地址**：`save_settings`（`src-tauri/src/lib.rs`）不再强制要求 `http://` 前缀——填写裸地址（如 `127.0.0.1:7897`、`localhost`）时自动补全为 `http://`；仅当显式写了非 `http`/`https` 的协议（含 `://`）才报错，提示改为「仅支持 http:// 或 https://」。同步去掉设置项中「裸地址自动按 http 处理」的冗余提示文案（`i18n/messages.ts`），交由系统静默处理。
- **应用图标改为苹果风圆角正方形**：`src-tauri/app-icon.svg` 圆角半径由直角 `rx=4` 提升至 `rx=5.6`（≈22% 边长，iOS/macOS 图标标准圆角比例），背景平滑圆角、白色 OML 像素字保持硬边；`tauri icon` 重生成 `src-tauri/icons` 全套平台图标并同步 `src-tauri/app-icon.png` 母版与前端 `public/llama.png`(favicon)。

## [0.0.7] - 2026-07-18

### 新增功能
- （本版本无新增功能。）

### 功能优化
- （本版本无功能优化。）

### Bug 修复
- **「更新代理」设置保存报错**：正式版在「设置 → 更新代理」填写地址（如 `127.0.0.1:7897`）点保存，报错 `invalid args updateProxy for command save_settings: command save_settings missing required key updateProxy`，导致代理设置无法保存。根因为 Tauri v2 默认把命令的蛇形形参名（Rust 侧 `save_settings(_app, update_proxy)`）按**驼峰**暴露给 JS，而前端 `invoke` 当初错传蛇形 `update_proxy`。修复仅改前端传参键名为驼峰 `{ updateProxy: proxy }`（`src/components/SettingsDialog.tsx`），与项目其它命令（`oldName`/`newName`/`config` 等）约定一致；Rust 侧 `save_settings` 及返回值结构体 `AppSettings` 的 `update_proxy` 字段均不变。

## [0.0.6] - 2026-07-18

### 功能优化
- **替换应用图标为像素风 OML 品牌图标**：弃用 Tauri 默认图标，改为极客像素风——黑底圆角方 + 白色像素字体 **OML**（Oh My Llama 缩写）。新增矢量母版 `src-tauri/app-icon.svg`（逐像素 `<rect>` 手工绘制、`shape-rendering="crispEdges"` 保证硬边像素感、无 AI 水印），由其渲染 1024² PNG 源图后通过 `tauri icon` 一键重生成 `src-tauri/icons` 全套平台图标（ico/icns/png/Windows StoreLogo/64×64/iOS/Android），覆盖原默认图标；前端 favicon 改用同源 `public/llama.png`，移除占位的 `public/vite.svg`，`index.html` 引用同步更新。经实测确认运行图标（标题栏/任务栏/Dock）与安装图标（安装器 exe / .app 包）均统一为新图标。

### 新增功能
- （本版本无新增功能。）

### Bug 修复
- （本版本无专门缺陷修复。）

## [0.0.5] - 2026-07-16

### 新增功能
- **更新代理设置（显式可选）**：设置浮窗新增「更新代理」输入项，仅当用户主动填写 `http(s)://` 地址时，更新检查才经由该代理；留空则更新直连系统网络（启动时主动 `remove_var` 清掉 `HTTPS_PROXY/HTTP_PROXY` 等，避免被未运行的本地代理坑住）。后端新增 `AppSettings` 结构（与服务器启动配置 `ServerConfig` 解耦）及 `read_settings`/`save_settings` 两个命令，单独持久化到 `APPDATA/OhMyLlama/settings.json`，不污染 `configs.toml`，也不干预用户代理客户端的全局/规则模式；`save_settings` 写入后立即 `apply_update_proxy_env` 生效，无需重启。`src-tauri/src/lib.rs` + `src/types.ts`（`AppSettings` 接口）+ `src/components/SettingsDialog.tsx` + `i18n/messages.ts`（中/英 `settings.updateProxy*`）。

### 功能优化
- **更新失败报错细化**：`UpdateDialog` 新增 `classifyUpdateError`，将底层 Rust/reqwest 抛出的原始错误归类为代理未连通 / 连接超时 / 404 未发布 / 签名校验失败 / 通用，给出对应中文提示，并以等宽文本 `<pre>` 原样展示底层英文错误供排查；新增 `update.errProxy`/`errTimeout`/`errNotFound`/`errSignature`/`errGeneric`/`errorDetail` 等 i18n 键（中/英）。`src/components/UpdateDialog.tsx` + `i18n/messages.ts`。
- **布尔参数表现优化**：`mmap`/`mlock` 由「字段内额外占一行的独立 checkbox（名称 `mmap` 文字hardcode）」改为与参数名称**同行**的紧凑复选框（名称在前、复选框紧贴名称），`AdvancedParamsPanel` 通过 `isBool` 分支渲染 `.bool-field`，并移除原 field 内冗余的 `mmap`/`mlock` checkbox 块；`App.css` 新增 `.bool-field`。`src/components/AdvancedParamsPanel.tsx` + `App.css`。
- **分享参数改为带边框图标**：「分享参数」按钮由文字按钮改为带边框 SVG 图标（仿设置齿轮按钮的 `.icon-btn` 白底灰边方盒样式），置于配置管理卡片标题行右上角；同步提取公共组件 `IconButton`（`label` 同时驱动 `title` 与 `aria-label`，`children` 传 SVG），标题栏齿轮按钮与配置管理分享按钮均改用之。`src/components/IconButton.tsx`（新建）+ `src/components/ConfigManager.tsx` + `src/App.tsx` + `App.css`（`.icon-btn`/`.panel-header`/`.settings-*`)。

### Bug 修复
- （本版本无专门缺陷修复；更新报错细化与布尔参数排版归为功能优化。）

## [0.0.4] - 2026-07-16

### 功能优化
- **日志面板交互重构**：「回到底部」按钮由滚动容器内的绝对定位改为固定在日志区右下角（新增不滚动的 `.terminal-viewport` 包裹层，相对其定位），始终可见可点；自动跟随改用 `useLayoutEffect` 在绘制前同步置底，消除流式输出下的滚动竞态，阈值由 24px 放宽至 32px；新增 `wheel`（上滚即时解锁）与 `pointerdown/up`（拖拽期间暂停）监听以精确识别用户意图；切模式（简要/原生）后若处锁定态则重新贴底。`LogPanel.tsx` + `App.css`。
- **「一键传参」面板常驻显示**：移除配置管理卡片的「一键传参」入口按钮（及 `onParamPaste` prop），面板改为始终渲染于配置管理与必要参数卡片之间；移除面板自身的关闭 × 与「取消」按钮，套用后清空输入框避免重复套用；清理 `messages.ts` 的 `config.paramPaste` 键（中/英）与 `App.css` 的 `.param-close` 样式。`App.tsx` / `ConfigManager.tsx` / `ParamPaste.tsx` / `i18n/messages.ts`。
- **保存配置按钮统一并常驻顶部**：移除「必要参数」「高级参数」两张卡片内的「保存配置」按钮及其 `saving`/`onSave` prop；仅保留配置管理卡片右侧一处。配置管理卡片加 `position:sticky; top:0; z-index:5`，侧栏滚动时（含下拉列表 `z-index:20` 与全屏弹窗 `z-index:1000`）仍钉在顶部，始终可点保存。`BasicParamsPanel.tsx` / `AdvancedParamsPanel.tsx` / `App.tsx` / `App.css`。

### Bug 修复
- **日志「回到底部」按钮不可点**：原 `.term-jump` 绝对定位在会滚动的 `.terminal` 内部，仅滚到底时落在视口内可见，而上滚查阅历史时正需该按钮却已被滚出视口，形同虚设。已通过新增不滚动包裹层并相对其定位修正。
- **流式输出下自动跟随被误解除**：原 `useEffect` 异步置底 + 24px 阈值在日志快速追加时，程序化置底触发的 scroll 事件读到尚未一致的 `scrollHeight`/`scrollTop`，误判为用户上滚而中断自动跟随；改用 `useLayoutEffect` 与 32px 阈值消除竞态。

## [0.0.3] - 2026-07-14

### 新增功能
- **国际化（i18n）框架 — 中 / English 双语**：新增无第三方依赖的轻量 i18n 层（`src/i18n/`：字典 `messages.ts`、`I18nProvider` + `useI18n` 钩子），语言选择持久化并即时切换。全部界面组件（`ConfigManager` / `BasicParamsPanel` / `PathField` / `AdvancedParamsPanel` / `LogPanel` / `NameDialog` / `ConfirmDialog` / `App` / `useServer` 等）改为 `t(key)` 取文案；中英字典键在编译期保持一致（TypeScript 键类型约束），漏键即报错。
- **设置浮窗（齿轮入口）**：标题栏右上角新增齿轮按钮（Material Design 标准 settings 路径）打开居中 Modal `SettingsDialog`（复用 `.modal-overlay`/`.modal`，支持 Esc 与遮罩关闭）。语言切换由标题栏移入设置浮窗，`LangSwitch` 支持 `variant='segment'`（标题栏分段）与 `'list'`（浮窗内列表式单选，「中文 / English」带选中勾）两种形态。服务状态标签移至「Oh My Llama」标题左侧。
- **应用内更新通道（方案 A：`tauri-plugin-updater`）**：设置浮窗「关于」分组新增「检查更新」按钮，**手动触发**（不做启动自动检查、暂不提供开关）。Rust 侧 `Cargo.toml` 引入 `tauri-plugin-updater`、`lib.rs` 注册插件、`capabilities/default.json` 加 `updater:default`、`tauri.conf.json` 加 `plugins.updater`（`endpoints` 指向 Release 的 `latest.json`、`pubkey` 公钥、Windows `installMode: passive`）。前端新增 `src/hooks/useUpdater.ts`（状态机 idle→checking→available→downloading→ready→no-update→error）与 `src/components/UpdateDialog.tsx`（版本对比 + 发布说明 + 进度条 + 取消 + 「重启安装」）。下载**可见、可取消**（`Update.close()` best-effort 中断），安装**必须显式确认**，绝不后台静默安装。CI（`release.yml`）加 `TAURI_SIGNING_PRIVATE_KEY` 注入 + `includeUpdaterArtifacts: true` + `updaterJsonPreferNsis: true`，产出 `.sig` 与 `latest.json`。

### 功能优化
- **语言按钮样式自适应**：设置浮窗内语言选项 `.lang-list` 由竖向改为 `row + flex-wrap`（空间足够并排、不够自动换行）；`.lang-list-item` 去除占满整行的 `width:100%`，改为按字体自适应的内边距（`0.55em 1.1em`）+ `white-space:nowrap`，选中勾图标改 `1em` 跟随字体；`.modal-body` 加 `gap:18px`，语言栏与关于栏之间留出间距。
- **英文文档**：新增 `README_En.md`（`README.md` 全文英译），两文件顶部加语言互索引（`中文 | English`，当前语言加粗、另一语言超链接互指）。
- **发布文档**：`.dev_docs/release-guide.md` 补「六、更新机制（方案 A）」章节（密钥/签名/CI 产物/发版生效/坑）；`agents.md` 同步索引。

### Bug 修复
- **清理既有 Rust 告警**（`check:rust` 要求 `-D warnings`，与本版功能无关但阻断门禁）：`lib.rs` 测试中 3 处 `..ConfigStore::default()` 因字段已全赋值触发 `clippy::needless_update`，已删除；仅测试使用的 `serialize_config_value` 触发 lib 目标 `dead_code`，加 `#[cfg(test)]` 限定。

## [0.0.2] - 2026-07-14

### 新增功能
- **配置管理【保存为新配置】**：`ConfigManager` 新增按钮，点击后基于当前表单参数调用 `confirmName` 的 `save-as-new` 分支，以新名称另存为独立命名配置并立即激活，不覆盖原配置（默认配置与命名配置均适用）。`NameDialog` 文案改为「将以当前参数生成一个新的配置（不影响原配置）」。
- **后端 `file_size` 命令**：`src-tauri/src/lib.rs` 新增 `#[tauri::command] fn file_size(path: String) -> Option<u64>`。空路径或文件不存在返回 `None`，否则返回字节数；已注册进 `invoke_handler`。前端 `useServer` 新增 `modelSize` 状态与 `loadModelSize`（调用 `invoke('file_size')`），在模型路径变化 `useEffect` 与 1.5s `useInterval` 两处加载，文件缺失 / 空时置 `null`。

### 功能优化
- **标题卡片模型大小展示**：`ControlPanel` 接收 `modelSize` prop，在「当前模型」行后附 `· X.X GB`（`modelSize / 1024 / 1024 / 1024` 取一位小数），仅模型存在且有大小时显示。
- **地址文案统一**：未启动由「请先启动服务」改为「服务地址：服务未启动」；启动后由「预览地址：…」改为「服务地址：…」（保留 `.preview-url` 类名）。
- **按钮配色（非修复部分）**：【启动】补 `variant="secondary"` 保持白底；服务运行中【停止】切换为 `danger` 红色；`ControlPanel` 从 `extra_args` 偶数索引检测 `--no-webui`，命中则【打开预览】置灰（`disabled` + `title="预览因参数已禁用"`）。
- **一键传参拆分为两个按钮**：`ParamPaste` 底部由单个【确认添加】改为【覆盖参数】（整体替换 `extra_args`，与原行为一致）与【追加参数】（拼接至现有 `extra_args` 之后）；两按钮均为白底、`disabled` 当无解析结果。
- **追加模式剔除必要参数**：`applyPlan(plan, 'append')` 仅套用高级参数并启用对应高级键、拼接自定义参数，**不覆盖** `model / host / port / llama_server_path / model_dir`（这些必要参数保持当前配置；`model_dir` 派生仅在覆盖模式执行）。若粘贴内容含必要参数，弹窗列出并引导点击【覆盖参数】。
- **重复参数提醒移入弹窗**：追加前在 `setConfig` 之外比对现有 `extra_args` 的 `[flag, value]` 对，找出完全相同的自定义参数，在追加确认弹窗内非阻塞列出（列表超 3 个折叠为「等 N 个」），不再使用 toast。

### Bug 修复
- **按钮禁用态误显蓝底**：根因为通用规则 `button:disabled { background:#93c5fd }` 特异度 (0,1,1) 高于 `.btn-secondary { background:#fff }` (0,1,0)，致使任何禁用态按钮（运行中置灰的【启动】、未运行时的【打开预览】）回退为浅蓝。`App.css` 新增 `.btn-secondary:disabled { background:#fff; color:#9ca3af; border-color:#e5e7eb; cursor:not-allowed }`（特异度 0,2,0）压制通用规则，禁用态保持白底灰字。

## [0.0.1] - 2026-07-13

### 新增功能
- 首次发布。
- **多配置管理**：切换 / 新增 / 重命名 / 删除 / 保存配置（默认配置不可重命名与删除）。
- **一键传参**：粘贴 `llama-server` 完整命令行，自动解析并将参数套用到对应字段，未知参数以自定义参数（`extra_args`）保留。
- **配置分享**：当前配置序列化为完整启动命令行并复制到剪贴板，便于直接分享给他人运行。
- **实时进程控制**：启动 / 停止服务、打开预览，并实时显示进程状态。
- **后端进程守护**：基于 Windows Job Object 的进程守护与优雅退出（`KILL_ON_JOB_CLOSE` + `CTRL_C_EVENT`），服务停止时一并清理子进程。

### 说明
- 本版本仅提供 Windows 安装包（`.exe` NSIS / `.msi`），无需预先安装 Node / Rust。

[0.2.7]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.2.7
[0.2.6]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.2.6
[0.1.8]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.1.8
[0.1.7]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.1.7
[0.1.6]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.1.6
[0.1.3]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.1.3
[0.1.2]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.1.2
[0.1.1]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.1.1
[0.1.0]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.1.0
[0.0.9]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.0.9
[0.0.8]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.0.8
[0.0.7]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.0.7
[0.0.6]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.0.6
[0.0.5]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.0.5
[0.0.4]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.0.4
[0.0.3]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.0.3
[0.0.2]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.0.2
[0.0.1]: https://github.com/GDWhisper/oh-my-llama/releases/tag/v0.0.1
