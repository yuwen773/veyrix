# Phase 2 与 Phase 3 · 启动器前台接入验收

2026-12-14 · [总计划](PLUGIN_DUAL_INTEGRATION.md) · [整合前基线](PLUGIN_DUAL_BASELINE.md) · [目标契约](PLUGIN_DUAL_CONTRACT.md)

## Phase 2 迁移

从 codex/remote-dev-launcher 的 0149662f2acad992af8bb52f067d06ec5fc0cbbe 提取 plugins/remote-dev-launcher，写入独立官方插件仓库同名目录。按 Git blob 原始字节迁移，29 个文件逐个通过对象 ID 比对，适配前的 SHA-256 见 phase2.csv。原分支和主工作树未改。迁移后原始 61 项测试通过，流量插件 Rust 48 项通过、2 项按原设计忽略，页面 7 项通过。

独立仓库新增单独的 Windows CI 作业，启动器只需要 Rust 及用于 JS 测试的 Node。沿用 SDK 0.1.0、wire 1 和逐文件哈希。插件仍可独立构建，不链接宿主工作树或流量插件。CI 配置仅作本地核对，未运行托管作业。

## Phase 3 实际范围

| 事项 | 实现及边界 |
| --- | --- |
| 目录 | 默认构建继续读取 catalog/stable。带 plugin-catalog-v2 特性的桌面构建读取 catalog/v2/stable，使用独立缓存、初始化标记和序列。签名域保持既有封装版本，校验签名后再校验目录 schemaVersion。v2 接受原流量包。首次迁移遇到旧安全基线时，刷新成功前不按全新用户放行。旧最低版本和封禁不得放宽。 |
| 权限 | 预览版 manifest v2 中 knownApps 固定为 uu-remote、t3-code，严格匹配目录和安装清单。只申请 storage_private、apps_launch_known。模式 on_demand，startAtLogin 为 false。上架及后续新增后台权限须单独验证和确认。 |
| 交互 | 名称来自已签名的导航贡献。页面校验响应身份和命令，读取 result。支持快照、保存、清除、立即启动四个小写命令。传入其他应用、任意路径或额外字段均拒绝。 |
| 运行 | 宿主按安装记录建立路由，在受验证的管道内附加状态。未启用只读，暂停可编辑但无法手动启动，两种状态都在请求后结束 Worker。撤销路由与在途操作串行。已启用 Worker 仅处理请求，空闲退出，无定时循环。 |
| 数据 | 前台请求使用临时状态，不持久化启停副本。若已有 state/lifecycle.json 则阻断，避免越过旧维护状态。旧 CLI 仅保留 snapshot 诊断。持久化 epoch、登录恢复、跨会话、备份恢复与重置水位尚未接入。 |
| 工具 | generate-catalog.ps1 默认生成 v1。v2 使用 -CatalogSchemaVersion 2、独立输出路径和对应的 -PluginMetadataPath，不允许原地切换已有目录版本。公开 JSON Schema 文件仍仅覆盖 v1，v2 由 PowerShell 和 Rust 校验。 |

## 回归与实机证据

本机日志位于基线目录 D:/Dev/lab/veyrix-baselines/20261214-dual-01/。编译曾遇到 Windows 内存不足。串行复跑后按下列结果验收。

- retryhost.log 和 v2test.log 分别为默认与 v2 宿主全量测试，各 309 项通过，同一用例不重复计数。需要临时包的 foreground_package_round_trip 在常规测试中忽略，随后在 e2e.log 单独通过。
- desktop3.log 包含 13 项前端测试、类型、隔离、构建和体积检查。宿主和插件均通过格式和严格 Clippy。
- workertest3.log 记录启动器工作区 85 项通过，含原核心 61 项、IPC 15 项、协议 8 项、Worker 输入验证 1 项。finalnode.log 记录页面结果解包和错误响应拒绝 2 项通过。finalvendor.log 和 finalcross.log 记录 SDK 对比及流量跨仓复验。
- 真实桌面采用独立插件根、缓存、WebView2 配置和临时 P-256 测试密钥。通过主窗口本地安装命令装入签名包，在“已安装”点击“打开”，读取两个应用，保存 T3 Code 每天 23:05，点击“立即启动”得到已在运行，清除计划并卸载。最终插件列表为空。见 webview.log、webview.png。没有实际冷启 UU远程或第二个 T3 Code 进程。
- 目录与安装分开验证。双包目录在本地签名，宿主核对两个包和发布记录。未上传、未走线上 HTTPS 下载、未安装流量 Collector，也未做双插件同时运行验收。

## 最终本地预览包

- Release Worker SHA-256 为 D759C6040C2A499FF13DAA8FF00BF258BD1C8D011E5ED83290D8252F976ACEB2。
- phase3.vxp SHA-256 为 0D0D97D8AC48446C041B1B07131A423460C4AEED447D82BC0432076DABF5E365。
- 临时签名的 v2 目录 sequence 为 2，SHA-256 为 50c10340a5f05d5d8abafa0d5996fc0d1ba2c1d1c4f6d2a95a0adc3b35b22a61，位置见证据目录 dualpath.txt。
- 最终 WebView 使用带 plugin-catalog-v2 的调试宿主与 Release Worker。安装测试使用本地测试公钥及 minHost 0.4.0-rc.2，不能据此推断旧版 0.4.0-rc.2 具备接入能力。临时私钥已删除。

## 下一阶段

Phase 4 前不要将此包发布到生产目录。在保留原启停限制的前提下补稳定监管、持久生命周期、时间变化、恢复维护和更新回退。应用授权与日程自动执行授权需要分开处理，禁止升级后直接执行预览期保存的计划。Phase 5 再验证双插件共存和完整发布链。
