# Phase 1 · 双官方插件接入契约

2026-12-14 · [整合方案](PLUGIN_DUAL_INTEGRATION.md) · [基线与证据](PLUGIN_DUAL_BASELINE.md)

本文件记录 Phase 1 的目标设计。[Phase 3 交付记录](PLUGIN_DUAL_FOREGROUND.md)列出前台子集，[Phase 4 后台记录](PLUGIN_DUAL_BACKGROUND.md)和[Phase 5 联验](PLUGIN_DUAL_ACCEPTANCE.md)列出后台权限、生命周期、监管与恢复的已实现行为，判断现状以交付记录为准。现有平台以 [V1](PLUGIN_PLATFORM_V1.md)、[市场协议](PLUGIN_MARKET_PROTOCOL.md) 和[运行时](PLUGIN_RUNTIME_ARCHITECTURE.md)为基准。启动器需求来源为 0149662 的 docs/PLUGIN_REMOTE_DEV_LAUNCHER.md 和 docs/PLUGIN_PLATFORM_REMOTE_DEV_ADDENDUM.md。以下变更均待实现，不代表现有宿主已经支持。

## 1. 接入前复现

| 位置 | 结果 | 处理 |
| --- | --- | --- |
| 启动器 build-vxp.ps1 与宿主 crates/veyrix-plugin-package/src/manifest.rs | 实际临时签名包经 VerifiedPackage::verify 返回 ManifestEncoding，单独解析定位到 apps_launch_known | 扩展权限和受签名保护的应用声明 |
| crates/veyrix-plugin-catalog/src/lib.rs | 在流量演练目录的内存副本增加第二条记录，minHost 为 99.0.0，添加新权限之前可反序列化，之后整个 Catalog 反序列化失败 | 分版本目录，不能只靠 minHost |
| desktop/src-tauri/src/plugin_bridge.rs 和启动器 ui/app.js | 直接提取编译 valid_command，现有 7 条命令全部拒绝，下表 7 条全部符合语法 | 改启动器调用方，保留平台校验 |
| 桥接响应 | 用实际页面 invoke 函数和模拟宿主响应复现，页面返回整个信封而非 result | 对齐流量插件 src/sdk.ts 的身份、命令和响应检查 |
| plugin_host/supervisor.rs 与启动器 rust/worker/src/main.rs | 宿主传管道身份参数，启动器只识别 CLI 子命令和 --root | 增加正式 IPC 服务入口 |
| plugin_manager.rs 与启动器状态文件 | 禁用路由、暂停和未启用视图、重置水位尚未形成同一事务 | 明确状态所有权及受限辅助进程 |

证据目录见基线。package-probe.log 为真实验包和目录类型测试，probe.log 为命令语法测试，response.log 为模拟响应。目录负例没有修改签名目录或经过线上刷新，命令语法通过也不代表已注册路由。

## 2. 包、权限与旧宿主

1. 保留 official.traffic-monitor 和 official.remote-dev-launcher。保留 runtime.startAtLogin 的实际拼写，淘汰补充设计中的 startOnLogin。已有流量包也声明 true，升级宿主不得据此为存量用户静默新增登录项。仅在明确启用并确认后台行为后注册，暂停、卸载和策略停用均撤销。
2. 现有流量包保持 schemaVersion 1。启动器用 manifest v2，权限为 background_run、storage_private、apps_launch_known。增加签名字段 knownApps，首版仅允许 uu-remote、t3-code 两个稳定 ID，必须非空、唯一，与授权范围一致。缺声明、未知 ID、无权限却声明、重复或扩大未确认授权均拒绝。安装和权限扩展时展示具体应用列表。保留严格字段检查，不忽略未知权限。
3. Stable 老路径 catalog/stable 只提供旧格式和旧宿主支持的插件。新宿主使用 catalog/v2/stable，目录 schemaVersion 2，含两个插件，允许引用原版流量包。新旧目录各自签名、校验、缓存和维护 sequence，按版本及频道区分 checkpoint 和策略。新目录首次建立时继承旧版已知停用及最低版本限制，不能通过换目录解除限制。两个目录同步更新旧插件的撤销策略，发布使用同一次原子提交。不得把旧目录替换为 v2，失败时不自动降级到另一信任路径。
4. v2 的 release 绑定权限及 knownApps，与验签后清单逐项匹配。宿主先验签和结构校验，再做兼容筛选。minHost 取实际具备所需功能的首个版本，禁止以测试包的 0.4.0-rc.2 作为支持证明。正式 Beta 独立密钥仍延期。
5. 版本决策独立处理。复用 SDK 0.1.0 与 wire 1 的请求响应格式和 vendored 哈希基线。仅新增业务命令无需改帧。若后台心跳或身份协商需要改变帧或必填字段，先单独升级协议与 SDK，保留流量 v1 回归，禁止悄悄改 vendor。

已知应用授权是审计边界。宿主校验官方签名、插件身份、权限、声明及当前启用策略。Worker 只接收 appId，由已知适配器解析，启动前重验安装根、文件名、重解析点、文件身份与签名者。拒绝任意路径、参数、环境、shell 或提权。定时触发遵守相同授权和最终检查。原生 Worker 仍以当前用户权限运行。

## 3. 页面、命令和进程

保留静态 UI。调用 plugin_bridge_invoke，request 只含 leaseToken、claimedPluginId、command、payload。宿主绑定调用 WebView 和有效租约。页面验证响应 pluginId 与 command 后读取 result，拒绝串包，处理 Tauri 拒绝和业务错误。拒绝未知字段。命令使用两个校验器共同允许的小写点分格式，不向宿主全局开放任意命令。

| 旧页面命令 | 冻结命令 | 输入与执行方 |
| --- | --- | --- |
| remoteDev.snapshot | remotedev.snapshot | 空对象，Worker 或 SnapshotHelper 返回应用、计划、健康和生命周期快照 |
| remoteDev.setSchedule | remotedev.schedule.set | appId、enabled、timeLocal，24 小时 HH:mm，Worker 或 ConfigWriteHelper |
| remoteDev.clearSchedule | remotedev.schedule.clear | appId，同上 |
| remoteDev.launchNow | remotedev.launch.now | appId，仅已启用且授权有效的 leader Worker |
| remoteDev.restoreConfig | remotedev.restore.config | 空对象，经用户确认，由维护模式下的插件恢复逻辑校验备份 |
| remoteDev.restoreExecutions | remotedev.restore.executions | 空对象，同上，恢复后推进水位避免重放 |
| remoteDev.resetWatermark | lifecycle.watermark.reset | 空对象，宿主校验当前插件及修复资格，确认后停调度，在互斥区写入当前可信时间、暂停和新 epoch，须显式恢复 |

恢复和重置只允许操作当前插件，不能透传目标目录、时间或其他插件 ID。没有有效备份时保留原文件。读写成功后重新拉取快照，超时不自动重发启动动作。重置属于宿主生命周期操作，不能当作普通 Worker 命令转发。

正式 Worker 使用宿主传入的 --data-root、--ipc-plugin、--ipc-nonce、--host-image，复用 Named Pipe、双方身份校验、请求关联、大小和超时限制。禁止降级到 CLI 或默认数据根。保留诊断 CLI，但不能绕过授权和生命周期。宿主与后台监管共用同一 Worker，桌面连入已有实例，避免重复拉起。辅助进程同样验身份，单请求后退出，不能启动调度或应用。

## 4. 生命周期和故障恢复

宿主安装器拥有版本、安装事务和期望状态。宿主独占写入 state/lifecycle.json，作为运行时准入依据，包含状态、lifecycleEpoch 和 suppressBefore。Worker 拥有 config/schedules.json、state/executions.json、应用 claim 及去重。禁止两方各自改写启停状态。安装记录和运行状态不一致、损坏、缺失或版本不兼容时禁止启动，先依据事务记录恢复。旧版启用与暂停信息须从 enabled 和 paused_at_unix_ms 显式映射。

| 状态 | 页面与路由 | 后台处理 |
| --- | --- | --- |
| 已安装未启用 | 仅快照 | 无常驻实例、无写入 |
| 已启用 | 正常 RPC，Worker 不可用时只允许受控快照和配置辅助请求 | 恢复监管，只有 leader 调度 |
| 已暂停 | 保留页面，可读和编辑计划，禁止立即启动 | 停止常驻实例并撤销登录项 |
| 更新或恢复中 | 只显示进度或诊断 | 阻止触发，不启动新旧调度 |
| 策略停用、不兼容、卸载中 | 仅宿主诊断，撤销旧租约及路由 | 禁止运行插件代码，清理登录和进程 |
| 已卸载 | 删除导航，按用户选择保留或清理数据 | 残留实例见卸载标记退出 |

- 每用户每会话可有监管进程，按 SID 与插件 ID 竞争跨会话 leader，只有 leader 启动调度 Worker。登录入口指向稳定监管程序。主窗口退出不终止后台。注销交接时重读记录，心跳丢失 30 秒内停止 Worker，崩溃重启上限 10 分钟 3 次。后台同样执行紧急停用和离线策略。
- 暂停、卸载、维护先在 lifecycleGate 内原子持久化阻断状态、递增 epoch、推进水位，再停止进程并处理登录项。最终启动提交在同一把锁内复核状态、epoch、配置 revision、有效授权及应用身份。保留每应用 claim、launching 恢复和 60 秒成功去重。唤醒和时区变化重算，时区切换推进水位，避免补跑旧时区任务。
- 更新先记旧版本、配置、启停状态和维护事务，再停止 Worker、迁移并做无副作用健康检查。成功后提交版本再恢复原启停状态。失败恢复旧版与配置，执行历史不回滚，推进水位。事务无法判定时保持阻断并报告 update_recovery_required。v0 同布局迁移不能用于未知字段布局。

## 5. 后续验收与边界

| 阶段 | 必须验证 |
| --- | --- |
| 2 | 逐文件对比迁移来源。插件仓库 CI 分开验证静态 UI 和 React，不要求启动器具有 npm、Collector 或管理员权限 |
| 3 | 双版本目录、首次迁移及撤销同步，错误频道、序列回退、清单权限不匹配均拒绝。实际安装后逐条核对命令、错误信封、跨插件租约、伪造身份、暂停和禁用。先在隔离目录测试，后台未闭环前不上架 |
| 4 | 关闭窗口、注销接管、双会话并发、心跳中断、暂停与触发竞态、旧时钟修复、时区变化、配置损坏、每个更新中断点和卸载残留。旧流量插件不能因新能力被静默启用 |
| 5 | 将 tools/test-release-dry-run.ps1 中流量专属 npm、Worker、Collector 构建拆回插件，复用签包、验包、目录和篡改负例。实测双装、互相独立启停更新及保留数据卸载，检查旧宿主仍可刷新 |

本阶段完成设计和负例核对。包格式、命令、双目录、监管和生命周期均未修改产品实现。首个实际兼容宿主版本、生产签名、托管资产回读、干净 Windows 与长期运行证据仍待后续阶段确定。
