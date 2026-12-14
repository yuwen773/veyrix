# Phase 0 · 双插件整合前基线

2026-12-14 · [整合方案](PLUGIN_DUAL_INTEGRATION.md) · [契约](PLUGIN_DUAL_CONTRACT.md)

结论为本地基线通过。原有 Git 索引均无暂存改动，没有创建提交。宿主 HEAD 不能代表当前源码，独立插件仓库也没有首个提交。以源码快照及清单恢复本次验证输入。

## 恢复清单

本机证据目录为 D:/Dev/lab/veyrix-baselines/20261214-dual-01/。以下 ZIP 均以仓库根目录为起点。每份另有同名 .json 文件逐项记录 SHA-256，.status 保留 Git 状态。宿主状态记录包含先行写入的整合方案，三个本轮文档均排除在源码哈希之外。

| 文件 | Git 基线 | 文件数 | ZIP SHA-256 |
| --- | --- | ---: | --- |
| host.zip | codex/veyrix-plugin-market · 001b059f6b63a0a016f777b6c8345d89701b981f | 281 | b30d184061361936db2cb0ffb44fc60249886f9f2b654889c5bb93bb71a50553 |
| remote.zip | codex/remote-dev-launcher · 0149662f2acad992af8bb52f067d06ec5fc0cbbe | 243 | 2844a7aadc0ac93a8fddf6161225ae3ab16c714a84c64ea8ce2e422f1f26e2b1 |
| plugins.zip | main · 无提交、无远端 | 75 | 505ccd8f7bb47d0c7483235ec3658b704ed75e0ce30796d35ceca9782e356980 |

原宿主 17 个修改、46 个删除、64 个未跟踪文件。启动器工作树干净。插件仓库 75 个未跟踪文件，包含 Cargo.lock、package-lock.json、vendored SDK 及工作流。检查过忽略目录，排除本机 Cargo 缓存配置、target、node_modules、dist 和 Tauri 生成文件。归档不包含 Git 历史、用户数据或生产密钥。

恢复时先校验 ZIP，再解压到空目录，对照 JSON 核对完整文件集合和哈希。不要覆盖现有检出，否则已删除文件会重新出现。需要 Git 历史时从相应基线另行恢复并核对删除清单。snapshot.py 加三个仓库根路径及末尾 check 参数可只读复核当前源码，脚本还会在临时目录解压并校验归档。测试前后两次还原和逐文件比对均通过。

## 复验结果

| 位置 | 执行内容 | 结果 |
| --- | --- | --- |
| 宿主根 | cargo test --workspace --locked --offline | 307 通过，含桌面 78 |
| desktop | npm.cmd run verify | 13 通过，类型、隔离、构建、体积检查通过 |
| plugins/traffic-monitor | cargo test --workspace --locked --offline -- --test-threads=1 | 48 通过，忽略子进程入口及依赖旧 ETW 会话的实机用例 |
| 流量页面 | npm.cmd run verify | 7 通过，类型及构建通过 |
| plugins/remote-dev-launcher | cargo test --workspace --locked --offline、node --check ui/app.js | 61 通过，JS 语法通过 |
| 三个 Rust 工作区 | cargo fmt --all -- --check 与 cargo clippy --workspace --all-targets --locked --offline -- -D warnings | 全部通过 |
| 独立插件仓库 | 指定 VEYRIX_HOST_WORKSPACE 后运行 tools/verify-repository.ps1 | 目录、刷新、宿主一致性、SDK 快照及负例通过，未发现私钥 |
| 流量发布演练 | tools/test-release-dry-run.ps1 | 临时签名、包和目录验签通过，拒绝目录、签名、包篡改 |

原始日志见证据目录中的 hosttest、remotetest、traffictest、desktop、ui、verify 和 dry 等 .log 文件。首次在同进程读取跨仓脚本的 LASTEXITCODE 得到 101，脚本本身输出 ok。改用独立 pwsh.exe 进程重跑，verify.exit 为 0，verify.log 所有项通过。以此次进程结果为准。

流量演练输出 D:/Cache/veyrix/plugin-test/release-dry-run-20261214-032458/。本次包 SHA-256 为 38f4d107bf79bf5be66e2691389d73db591028157ef83c2dd275adf60007b61f。临时签名包与上次哈希不同，manifest SHA-256 仍为 f807b77ba5d168a25e0d15bdfa550e5a620a7990b7263bd0fe6045453ab251d1。

启动器 MSVC release Worker 重建哈希为 8F5E67A7781DB45F0C3936F9C971AD07A096B265B9EA64B4A1964D72A9BBCF56，与交接一致。使用临时 P-256 私钥打包后已移除私钥。该包只用于兼容负例，当前宿主拒绝，见契约。未复跑双目录可复现构建、实机快照或真实数据恢复。以上不覆盖服务切换、正式密钥、安装、联合运行、长期稳定性及托管发布。
