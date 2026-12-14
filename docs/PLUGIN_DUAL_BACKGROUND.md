# Phase 4 · 后台监管、登录恢复与更新回退

2026-12-14 · [总计划](PLUGIN_DUAL_INTEGRATION.md) · [前台验收](PLUGIN_DUAL_FOREGROUND.md) · [双插件联验](PLUGIN_DUAL_ACCEPTANCE.md)

## 责任划分

宿主拥有生命周期，插件只拥有业务配置和执行。监管进程是 `veyrix-desktop.exe --plugin-supervisor`，不承载任何插件业务逻辑，不创建计划任务，也不写入校园网服务。

| 事项 | 实现 |
| --- | --- |
| 登录恢复 | HKCU `Software\Microsoft\Windows\CurrentVersion\Run` 值 `VeyrixPluginSupervisor`，内容为带引号的宿主路径加 `--plugin-supervisor`。没有可监管插件时删除该值。桌面启动、安装和启用后调用 `ensure_running`，以 `DETACHED_PROCESS`、`CREATE_NO_WINDOW` 启动，不随主窗口退出。 |
| 监管范围 | 只监管同时满足以下条件的插件：已启用、有 Worker、`runtime.mode=background`、`startAtLogin=true`、权限含 `background_run` 与 `apps_launch_known`、通过严格启动范围校验（`knownApps` 恰为 uu-remote、t3-code）。流量监控没有 `apps_launch_known`，因此不产生 lifecycle、runtime 文件或登录项。 |
| 跨会话互斥 | 每用户每插件命名互斥量 `Global\Veyrix.Plugin.<SID>.<plugin-id>.supervisor`。只有持锁会话启动调度 Worker；其余会话看到已被领先时退出，不重复调度。 |
| 生命周期 | 宿主在 `data/state/lifecycle.json` 写入 `installed_disabled`、`enabled`、`paused`、`updating`、`uninstalling`、`incompatible`。写入使用与插件相同的 `Global\...lifecycle` 互斥量，采用临时文件加 `MoveFileExW` 原子替换，并收紧目录 DACL。`enabled`、`paused` 必须携带 `suppressBefore` 水位，每次转移单调增加 `lifecycleEpoch`。 |
| 心跳租约 | 监管进程每 2 秒为当前 Worker 原子刷新 `data/runtime/supervisor-heartbeat-<监管实例>.json`（含 pid 与时间戳），Worker 只认启动时收到的那个租约路径。Worker 在租约超过 15 秒未更新、租约文件消失或生命周期离开 `enabled` 时退出，配合调度器最长 15 秒轮询，监管进程消失后 30 秒内必停。新监管接管时先回收旧租约，崩溃监管留下的孤儿 Worker 不会凭新心跳继续运行。 |
| 暂停 | 先写 `paused` 再停止运行时；监管进程看到不可监管即停子进程、删除登录项并退出。启用时重新写 `enabled` 并推进水位，旧计划不能补跑。 |
| 更新 | 安装前写 `updating`、`preUpdateState` 与事务号，安装完成后恢复目标状态并清空事务字段。监管进程在 `updating` 时写 `update_recovery_required` 健康码并拒绝调度；即使安装快到两次轮询之间完成，版本号变化也会使旧 Worker 退役。 |
| 中断恢复 | 桌面启动时，`initialize` 用安装记录修复残留的 `updating`、`uninstalling`，安装记录优先，避免覆盖权限扩展后的禁用状态。`sync_with_install` 在离开 `updating` 时清空事务字段。 |
| 权限扩展 | 安装器检测新增 `background_run` 时强制 `enabled=false` 并写入 `pausedAtUnixMs`，保留原有前台启用状态不进入自动调度。用户须显式重新启用，重新启用推进水位。 |
| 故障预算 | Worker 崩溃自动重启，10 分钟内最多 3 次；超限写 `worker_restart_exhausted`。登录项写入失败写 `autostart_unavailable`，卡在更新写 `update_recovery_required`，租约存在但失效写 `supervisor_unavailable`（从未写入过租约的前台配置不会误报监管缺失），均经快照健康标志呈现。 |
| 回退与卸载 | 回退先写 `updating`，卸载先写 `uninstalling`。Windows 上运行中的镜像和日志会短暂拒绝删除，安装器对版本、数据、配置目录做 10 秒有界重试，由监管进程在生命周期切换后停止 Worker，避免用户操作因共享冲突失败。 |
| 时间变化 | 调度使用 `ManualClock` 覆盖时钟回拨与跨夜前跳：回拨不重复启动已执行计划，长前跳只记录一次错过，不补跑。 |
| 损坏票据 | 生命周期文件损坏、超出大小或 schema 更新时，暂停、卸载、策略停用和启动修复使用路径安全的 `reset` 原子替换为安全状态，不允许用户被永久锁死。 |

## 隔离验收

证据目录 `D:/Dev/lab/veyrix-baselines/20261214-dual-01/phase45/`，脚本 `run.ps1`，结果 `results.json`，日志 `acceptance.log`。宿主为调试构建，使用独立插件根、缓存、临时 P-256 测试密钥，并把登录项重定向到 `HKCU\Software\Veyrix\Acceptance20261214\Run`；真实 Run 键未写入，验收后临时键已删除。

| 检查 | 实测 |
| --- | --- |
| 监管启动 | 首个轮询内启动 Worker，心跳年龄低于 1 秒，登录项为宿主路径加 `--plugin-supervisor`。 |
| Worker 崩溃 | 强杀 Worker 后约 2 秒出现新 PID。 |
| 监管崩溃 | 强杀监管进程后 Worker 约 14–15 秒退出，快照健康含 `supervisor_unavailable`。 |
| 重启监管 | 新监管进程在 1 秒内拉起新 Worker，健康码清空。 |
| 监管接管 | 强杀监管后立即启动新监管，旧 Worker 在租约被回收后退出，最终只剩一个新调度 Worker。 |
| 暂停 | 生命周期 `paused`，epoch 2，Worker 与登录项消失，快照不再报告监管缺失。 |
| 重新启用 | 生命周期 `enabled`，epoch 3，`suppressBefore` 前进，Worker 与登录项恢复。 |
| 更新 | 0.1.0 → 0.1.1 后生命周期保持 `enabled`、无事务号，旧版本目录保留，Worker 切换到 0.1.1。 |
| 回退 | 回到 0.1.0，生命周期 `enabled`，Worker 从回退版本运行。 |
| 更新中断 | 写入 `updating` 后监管只写 `update_recovery_required`、不启动 Worker；桌面同款恢复命令修复为 `enabled` 并清空事务号后 Worker 恢复。 |
| 前台切换 | 降级到前台配置保留用户启用状态，监管停止 Worker、删除登录项并退出。 |
| 权限扩展 | 前台 → 后台时 `enabled=false`、写入暂停时间、生命周期 `paused`，无 Worker、无登录项；显式启用后恢复。 |

发现的回退缺陷：回退删除运行中版本目录时收到 `os error 5`。修复为安装器有界重试，复跑回退在约 2 秒内成功。独立复审提出的接管重复 Worker、暂停窗口反向修复、市场安装缺监管、损坏票据锁死、恢复与安装竞争、回退权限扩展等问题均已修复，逐条见[联验记录](PLUGIN_DUAL_ACCEPTANCE.md#复审修正)。

## 待补的交互验收

以下项目需要真实用户会话，不能在当前隔离根完成，发布前必须由项目负责人补测：

- 注销并重新登录后只出现一个监管进程和一个调度 Worker。
- 关闭主窗口（含托盘退出）后监管与 Worker 继续运行，重新打开不产生第二个监管。
- 修改系统时间与时区后的实际调度行为。当前只有 `a_clock_moved_backwards_never_relaunches_a_finished_occurrence` 与 `a_large_forward_clock_jump_records_the_missed_occurrence` 两项单元验证。
- 真实 Run 键的写入与注销行为。隔离验收使用重定向键，未验证真实键在登录时的启动。

## 回归

宿主工作区 128 + 87 + 26 + 18 + 15 + 14 + 11 项等全部通过，格式与 `clippy --workspace --all-targets -D warnings` 通过；桌面前端类型检查与 13 项测试通过。启动器工作区 63 项 Core、5 项 Worker、15 项 IPC、8 项协议通过，格式与严格 Clippy 通过。新增覆盖：时钟回拨、长前跳、生命周期中断恢复、权限扩展安装、受监管插件恢复。
