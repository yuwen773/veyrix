# Phase 5 · 双插件共存联验

2026-12-14 · [总计划](PLUGIN_DUAL_INTEGRATION.md) · [Phase 4 后台](PLUGIN_DUAL_BACKGROUND.md) · [前台验收](PLUGIN_DUAL_FOREGROUND.md)

## 范围

在同一隔离插件根内安装官方远程开发启动器与官方流量监控，验证单装、双装、导航与数据隔离，以及暂停、更新、回退、卸载只影响目标插件。未发布生产目录，未切换校园网服务，未安装流量 Collector。

## 验收方法

宿主调试构建 `D:/Cache/veyrix/cargo-target/debug/veyrix-desktop.exe`（SHA-256 `BEAF8EC07D8E908E0C81FD99527D0D5ADCC398BC5ED3AE32DFE41E52B9EBA2B1`）。`plugin_admin` 复用桌面同一个 `PluginManager` 和同一份生命周期模块，按宿主顺序写入更新事务、生命周期和卸载标记。每次运行重建 `root-a`、`root-b` 与独立缓存，环境变量限定插件根、缓存和临时测试信任密钥。监管进程由测试脚本直接以 `--plugin-supervisor` 启动，登录项写入临时重定向键。

| 包 | SHA-256 |
| --- | --- |
| launcher.vxp 0.1.0 supervised | `52D1B798A24B435D3E4258956EFCF88CCE77FC152578CDA4A94847C46D91139F` |
| launcher-0.1.1.vxp supervised | `B9B5196D2B0A39168090AEC4FF0AC69C61BA28D0B8D5D3E9937678A491B46DA1` |
| launcher-foreground-0.0.9.vxp | `914A748D39393365ABC66D42A4BA1834E86C2CD23067CF4A1BDCECC42CF1CB78` |
| traffic.vxp 1.0.0 | `82AD043D7798A58FF69E03CAF1B65A21513384ABCD6C24845BB6FF3A284C8742` |

结果文件 `results.json` 记录 21 项检查全部通过，日志见同目录 `acceptance.log`，环境与哈希见 `environment.json`。打包使用的 Worker 由 `target/release-a` 与 `target/release-b` 两次独立构建得到，SHA-256 均为 `EFBAF01A288079ED29FDA0C730952EE1AB4129CBAFDFA5271346486E31074807`，符合发布脚本的字节一致要求。

## 单装与双装

| 场景 | 结果 |
| --- | --- |
| 只装流量监控 | 列表 1 项；无 lifecycle、无 runtime 目录；监管进程 4 秒内自行退出；不写登录项。 |
| 再装启动器 | 列表 2 项；启动器 Worker 与登录项出现；流量数据目录不新增任何宿主文件。 |
| 先双装再卸载流量 | 流量 state、versions、data 移除；启动器保持 `enabled`、Worker 与登录项不变。 |
| 先双装再卸载启动器 | 启动器 state、versions、data 移除；流量 `state.json` 的版本、启用状态、更新时间与卸载前一致。 |
| 监管接管 | 强杀监管进程后立即启动新监管，旧 Worker 在租约被回收后自行退出，最终只剩新 Worker 一个调度进程。 |

## 隔离

- 导航：启动器贡献 `remote-dev` 页面 `remote-dev`，流量贡献 `traffic` 页面 `dashboard`，标识与页面均不重叠。页面路径在宿主内按插件前缀限定，`navigation_is_limited_to_its_own_plugin_prefix` 覆盖越界拒绝。
- 数据：两个插件各自使用 `root/<plugin-id>/data`；启动器的 lifecycle、心跳和配置不进入流量目录，流量也不写入启动器目录。
- 生命周期写入只作用于通过启动范围校验的插件。`uses_lifecycle` 以 `apps_launch_known` 为界，流量监控沿用原有运行契约，不被监管进程接管。
- 监管进程只启动启动器 Worker；流量 Worker 仍由原有前台/按需路径管理。

## 双向操作

| 操作 | 启动器 | 流量监控 |
| --- | --- | --- |
| 暂停/停用 | lifecycle `paused`、Worker 停止、登录项删除 | 原生停用路径，无生命周期副作用 |
| 更新 | 0.1.0 → 0.1.1 保留旧版本，Worker 切换；回退恢复 0.1.0 | 未构造 1.0.1 包，沿用 Phase 2/3 的流量回归 |
| 卸载 | 仅移除启动器，流量状态逐字段未变 | 仅移除流量，启动器持续监管 |
| 权限扩展 | 前台 → 后台强制重新启用 | 不适用 |

## 故障回退与签名演练

- 中断更新：写入 `updating` 后监管只报 `update_recovery_required` 且不启动 Worker；恢复后生命周期 `enabled`、事务号清空、Worker 恢复。
- 回退：删除运行中版本目录曾被 Windows 拒绝（`os error 5`），安装器改为 10 秒有界重试后，回退在约 2 秒内完成。
- 双包签名：分别把启动器与流量包的 `manifest.json` 版本改为 9.9.9 后重新打包，两次安装均以 `plugin manifest signature is invalid` 拒绝；已安装版本、Worker 与另一插件不受影响。

## 复审修正

独立复审覆盖生命周期、监管、安装器和验收脚本，以下问题已修复并复跑：

- 监管被接管时旧 Worker 凭新监管刷新的心跳继续存活。租约改为每个监管实例独立的 `supervisor-heartbeat-<instance>.json`，接管后先回收其他租约，旧 Worker 在一个轮询内退出；新增接管检查。
- 暂停窗口内监管把宿主写入的 `paused` 翻回 `enabled`。监管现在遇到 `paused`、`installed_disabled` 或不可读生命周期一律停止 Worker，不再反向修复；真正的暂停中断由下次桌面启动的 `initialize` 修复。
- 市场安装路径没有启动监管。`ensure_running` 移入共享的 `install_verified_package`，本地与市场安装都覆盖。
- 损坏或更高 schema 的生命周期会让暂停和卸载永久失败。新增路径安全的 `reset`，暂停、卸载、策略停用和启动修复在读取失败时原子替换为安全状态。
- `PluginManager::new` 的日志恢复可能与进行中的安装竞争。恢复前必须先取得该插件的安装锁，锁被占用时跳过并在下次启动重试。
- 回退到后台清单绕过权限扩展暂停。安装器在回退时检测新增 `background_run`，清空启用并写入暂停时间；宿主回退路径改用安装状态投影而不是恢复事务前的 `enabled`。
- 回退已提交但清理失败时返回错误，调用方会重启失败版本的运行时。清理改为尽力而为，预检和安装会回收遗留的版本目录；回归测试覆盖。
- 卸载失败后重建已删除的 lifecycle 和 data 文件。仅在插件仍存在时恢复生命周期；删除重试增加 `ERROR_DIR_NOT_EMPTY`。
- 生命周期闸门被抢占时暂停/卸载不可用。重置路径允许在闸门不可用时直接原子替换；启动提交同样需要闸门，失败关闭，不会产生越权调度。

## 旧宿主刷新

未启动旧宿主可执行文件。相关行为由单元测试覆盖：v2 目录接受带 `background_run` 的受监管清单（`supervised_launch_profile_is_accepted_in_a_v2_catalog`），拒绝启动范围扩展（`launch_scope_is_v2_only_and_cannot_expand`），首次初始化缺缓存时失败关闭（`initialized_catalog_without_cache_fails_closed_on_startup`），缓存重放与同序列冲突被隔离（`repair_quarantines_*`）。旧宿主可执行文件的端到端刷新仍属发布前联调项。

## 限制与后续

- 同机另一标准用户可以抢先创建 `Global\Veyrix.Plugin.*` 互斥量，导致该用户的监管或生命周期闸门不可用。这是本机拒绝服务，不构成提权：调度闸门同样失败时启动会被拒绝（失败关闭），暂停和卸载通过生命周期重置的无闸门原子替换仍可执行。
- 两个插件同时打开 WebView 页面的人工目检未做。本次以安装、快照、导航元数据、页面前缀单元测试，以及前端 13 项测试和类型检查为证据。
- 生产签名的双包目录未生成，也未上传。测试私钥只存在于证据目录本机，未进入仓库。
- 发布前仍需完成 [Phase 4 待补交互验收](PLUGIN_DUAL_BACKGROUND.md#待补的交互验收) 与生产目录签名验收。
