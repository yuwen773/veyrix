# 插件运行架构过渡记录

2026-12-13 至 2026-12-14

本文保留插件平台早期实验和尚未完成的隔离验收清单，不再描述当前运行架构。当前实现、状态和构建入口以[插件平台 V1](PLUGIN_PLATFORM_V1.md)为准。

旧 `live-lab`、`market_lab`、宿主内置应用流量采集、`VeyrixLabTraffic` 服务和 NSIS 预置流程属于解耦前实验。相关宿主源码、无引用 UI、旧命令、旧 ETW 示例和构建路径已经从当前工作树删除。本文保留的场景只作为历史证据和后续 Collector 验收清单。

## 当前运行边界

- 宿主只理解插件身份、版本、生命周期、权限、页面入口和通用消息路由。
- 插件页面在按插件 ID 隔离的子 WebView 中运行，只能调用受限通用桥。
- 插件 Worker 是独立 EXE，通过 Named Pipe 与宿主通信。
- 启用插件时 Worker 后台常驻。暂停时后台 Worker 停止，打开历史页面临时创建按需 Worker，视图关闭后释放。
- Collector 是独立进程或 Windows 服务入口，不编译进宿主，也不依赖校园网自愈服务。
- 插件安装、状态、数据和配置位于用户级目录。Collector 的机器级状态目录仍是设计位置。
- 官方插件的源码、`.vxp` 打包、签名目录、Release 和目录续签均在宿主仓库外
  维护。宿主只消费已签名目录和包。本地 dry-run 使用临时密钥验证运行时消费
  边界，不改变上述运行架构。

## 仍需完成的隔离验收

| 条件 | 通过标准 | 当前状态 |
| --- | --- | --- |
| 无校园网服务，普通用户安装，管理员仅批准必要特权 | 插件可运行，原用户能查本人记录，其他账户无法读取 | 未验收 |
| 关闭主窗口、退出托盘、桌面崩溃、注销、重启 | 已启用任务持续或恢复，暂停保持，缺口可见 | 桌面退出和宿主重启复用 Worker 已验证。注销、重启和崩溃恢复未验收 |
| Collector 异常退出和重复失败 | 记录重试次数和时间，达到上限后停止，校园网认证和重连保持可用 | 未验收 |
| 更新各阶段中断 | 恢复已验程序、SQLite 一致副本、规则和启用状态 | 用户级安装器事务恢复已测试。Collector 交接和机器级事务未验收 |
| 普通下架、紧急停用、离线重启 | 下架阻止新装，停用阻止启动，离线沿用最近可信决定 | 本地实现和自动测试已通过。正式远端目录与干净 Windows 离线重启未验收 |
| 多用户和 Collector 身份 | 用户 SID、IPC 对端、服务 ACL 和数据所有者一致 | 未验收 |
| 真实网络 | TUN、代理、直连、IPv6、UDP、物理网卡和校园网回归 | 未验收 |
| 稳定性 | 资源、缓存、数据库和日志在 24 至 72 小时内保持可接受 | 未验收 |

## 历史实验结论

- WebView 级 capability 能阻止独立插件页调用宿主业务命令。
- 不同插件协议 host 仍映射到同一 `http://veyrix-plugin.localhost` origin，不能把 hostname 当来源隔离边界。
- 按插件分开的 WebView2 data directory 比自定义 host 更适合隔离 localStorage、cookies 和其他浏览数据。
- Named Pipe 和独立 Worker 已经验证宿主退出后的进程边界。
- Worker-only 插件已完成安装、启停、按需视图、更新、回退、卸载和重装的数据保留验收。
- ETW 探针已在开发机普通令牌和提升令牌下取得受控环回证据，但完整 Collector 服务身份和真实网络矩阵未完成。

## 历史构建路径

解耦前 `live-lab` 和 `market-lab` 的 `TAURI_CONFIG`、Cargo feature、`traffic_service` example 和 NSIS 命令已经不可执行，不应从本文件复制运行。当前独立插件构建入口位于宿主仓库外的 `<path-to-veyrix-plugins>`。以下路径相对于该独立仓库根目录。

```text
plugins/traffic-monitor/Cargo.toml
plugins/traffic-monitor/package.json
plugins/traffic-monitor/build-vxp.ps1
```

宿主验证入口见[插件平台 V1](PLUGIN_PLATFORM_V1.md)第 16 节。
