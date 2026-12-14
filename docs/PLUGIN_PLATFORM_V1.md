# Veyrix 插件平台 V1

市场协议与宿主接入细节见
[`PLUGIN_MARKET_PROTOCOL.md`](PLUGIN_MARKET_PROTOCOL.md)。

2026-12-14 · 当前主文档 · 实施状态以第 15、16 节为准

本文记录 Veyrix 插件平台的目标架构、当前实现和尚未闭合的生产门槛。当前可确认的是独立构建与运行边界的技术验证里程碑，不是正式插件市场发布，也不是全部生产生命周期完成。官方外部仓库、生产签名目录、GitHub Release、干净 Windows 完整验收和 Collector 运行矩阵仍待完成。

### 文档入口

| 文档 | 定位 |
| --- | --- |
| `PLUGIN_PLATFORM_V1.md` | 当前架构、实施状态和剩余门槛的唯一主文档 |
| `PLUGIN_DECOUPLING_PLAN.md` | 生产分仓、官方发行位置和执行门禁 |
| `PLUGIN_MARKET_PROTOCOL.md` | 签名目录、缓存、下载和停用协议 |
| `PLUGIN_MIGRATION_RUNBOOK.md` | 旧流量服务、数据库族和插件版本切换的回退步骤 |
| `PLUGIN_RELEASE_RUNBOOK.md` | 候选包、真实包验签、Release 和签名目录发布门禁 |
| `PLUGIN_RUNTIME_ARCHITECTURE.md` | 过渡实验记录与未完成隔离矩阵 |
| `PLUGIN_ETW_VALIDATION.md` | ETW 实测证据，不代表完整 Collector 验收 |
| `PLUGIN_PROXY_TRAFFIC.md` | 流量监控产品设计和待验证目标 |
| `PLUGIN_PROXY_TRAFFIC_VALIDATION.md` | 解耦前采集与旧 UI 的历史实机证据 |
| `PLUGIN_MARKET_PHASE1.md` 至 `PLUGIN_MARKET_PHASE4.md`、`PLUGIN_MARKET_REVIEW.md` | 历史阶段和测试夹具说明，不作为当前状态来源 |

首个官方插件的源码已经迁到独立本地仓库
`D:\Dev\active\veyrix-plugins\plugins\traffic-monitor`。该仓库尚未配置远端，
正式目标是 `yuwen773/veyrix-plugins/plugins/traffic-monitor`。宿主仓库已经
不再携带该插件源码。

## 1. 目标

本方案的目标是让 Veyrix 桌面端与具体插件的业务实现解耦，使插件能够独立开发、构建、发布、安装、升级和卸载。当前工作树已经完成独立 workspace、运行入口和基础生命周期验证，生产发行与完整产品验收仍在进行。

首版的验收句是：

> Veyrix 桌面端发布后，官方插件可以在不重新构建宿主的情况下独立发布新版本，并由用户从市场安装和更新。

首版只服务 Veyrix 官方签名插件。社区插件、付费市场和插件间依赖不在本轮范围内。

### 1.1 必须达成

- 流量监控的前端、业务后端、采集程序和数据库逻辑不再编译进桌面宿主。
- 插件启用后，退出桌面托盘也能继续采集。用户暂停插件后才停止记录。
- 未安装插件时，基础安装包不包含该插件程序，也不启动插件进程或插件服务。
- 插件故障不阻断校园网认证、重连和守护服务。
- 插件更新失败时恢复上一个可用版本、数据库和启用状态。
- 插件页面保留在主窗口内，主题、DPI、深浅色和窗口缩放与宿主一致。
- 现有流量记录、规则和启用状态能够迁移。

### 1.2 本轮不做

- 社区开发者平台、第三方原生插件、评分、评论、付费和云同步。
- 插件之间相互调用或依赖解析。
- UDP、IPv6、代理真实出口归因和更复杂的流量计费能力。
- 为实现插件平台而重做已经确认的流量监控视觉界面。
- 自动替换用户当前正在运行的 Lab 服务或历史数据库。

## 2. 架构决策

| 项目 | 决策 |
| --- | --- |
| 插件后端 | 独立 Rust 可执行文件 |
| 插件前端 | 独立构建的 React 页面 |
| 页面承载 | 优先验证受限子 WebView，失败时评估受限 iframe |
| 进程通信 | 本地受限 IPC，候选 Named Pipe |
| 消息协议 | 版本化 JSON 消息 |
| 插件包 | `.vxp`，容器使用 ZIP |
| 官方仓库 | 目标为 `yuwen773/veyrix-plugins`，当前尚未建立或发布 |
| 插件发行 | 目标为 GitHub Releases，当前未发布正式包 |
| 官方目录 | 目标为项目方控制的签名静态目录，当前未部署 |
| SDK | 版本化 Rust SDK 与 TypeScript SDK |
| 权限 | 目标为清单声明、安装前逐项确认和运行时授权；当前仅展示清单权限，确认与运行时门控尚未实现 |
| 后台模式 | `ui-only`、`on-demand`、`background` |

独立进程提供故障隔离和独立升级能力。普通用户权限下的原生 EXE 仍能访问该用户有权访问的本机资源，因此首版继续限定官方签名插件。

自定义协议只用于提供已校验的静态资源，不能作为来源隔离边界。Windows 上的 Tauri 自定义协议 host 仍映射到同一 `http://<scheme>.localhost` origin。插件隔离必须依赖独立 WebView、WebView 级 capability、受限通用桥和宿主端身份校验。

上表中的官方仓库、Release 和签名目录是目标发行模型。公开查询 `yuwen773/veyrix-plugins` 当前返回 404，不能据此排除私有仓库，但可以确认尚无公开可消费的正式目录和发行包。

## 3. 目标结构

```text
                  官方签名目录与 GitHub Releases
                              │
                              ▼
┌─────────────────────────────────────────────────────┐
│ Veyrix Desktop                                      │
│                                                     │
│  校园网守护与诊断   Plugin Host    Plugin Market     │
│                          │                           │
│                 受限插件 WebView                     │
└──────────────────────────┼───────────────────────────┘
                           │ 版本化本地协议
                           ▼
┌─────────────────────────────────────────────────────┐
│ 插件 Worker                                          │
│ 业务聚合、规则、查询、SQLite 和通知决策               │
└──────────────────────────┼───────────────────────────┘
                           │ 受限 IPC 或健康状态
                           ▼
┌─────────────────────────────────────────────────────┐
│ 插件 Collector                                       │
│ Windows 服务、ETW 采集和最小状态输出                  │
└─────────────────────────────────────────────────────┘

校园网自愈服务独立运行，不依赖 Plugin Host、Worker 或 Collector。
```

宿主只理解插件身份、版本、包、生命周期、权限、页面入口和通用消息路由。流量统计口径属于流量监控插件。

## 4. 运行模型

| 模式 | 启动时机 | 结束条件 | 示例 |
| --- | --- | --- | --- |
| `ui-only` | 打开插件页面 | 页面离开后释放 | 简单计算或说明工具 |
| `on-demand` | 用户执行插件功能 | 空闲超时 | 网络测速 |
| `background` | 用户启用插件 | 用户暂停、禁用或卸载 | 流量监控 |

后台 Worker 与 Windows 服务是两个独立能力。只有确需机器级采集或跨登录会话运行的插件才安装服务。

流量监控首版采用以下生命周期。

| 状态 | Desktop | Worker | Collector | 可查历史 |
| --- | --- | --- | --- | --- |
| 未安装 | 无入口 | 无 | 无 | 否 |
| 已安装未启用 | 可打开 | 停止 | 停止 | 是 |
| 已启用 | 可退出 | 运行 | 运行 | 是 |
| 已暂停 | 可打开 | 按需启动只读查询，空闲后退出 | 停止 | 是 |
| 更新中 | 市场显示进度 | 旧或新版本之一 | 旧或新版本之一 | 是 |
| 更新失败 | 恢复旧版本 | 旧版本运行 | 旧服务恢复 | 是 |
| 卸载并保留数据 | 入口移除 | 已删除 | 已删除 | 重装后 |

## 5. 插件包

### 5.1 容器

插件包使用 `.vxp` 扩展名，容器为标准 ZIP。宿主验证完成前不按插件代码执行任何压缩包内文件。

```text
traffic-monitor-1.0.0-windows-x64.vxp
├── manifest.json
├── manifest.sig
├── ui/
│   ├── index.html
│   └── assets/
├── bin/
│   ├── worker.exe
│   └── collector.exe
├── assets/
└── LICENSE
```

简单插件可以省略 `bin` 或 `collector.exe`。

### 5.2 清单

清单至少包含以下字段。

| 字段 | 内容 |
| --- | --- |
| `schemaVersion` | 清单格式版本 |
| `id` | 全局稳定插件 ID |
| `version` | 独立语义化版本 |
| `publisher` | 发布者身份 |
| `compatibility` | 宿主、协议、系统、架构范围 |
| `entrypoints` | 页面、Worker、Collector 入口 |
| `runtime` | 运行模式、登录启动和闲置策略 |
| `permissions` | 安装时展示的能力 |
| `contributes` | 页面、通知入口和导航贡献 |
| `files` | 完整文件清单与 SHA-256 |
| `data` | 数据格式版本和迁移声明 |

正式清单必须列出全部可执行文件和 UI 资源。缺失文件、未登记文件和大小写重名均拒绝。

### 5.3 校验顺序

1. 校验目录序号、签发时间、有效期、签名和内置公钥。
2. 校验插件版本仍在目录中，且宿主、协议、架构和系统兼容。
3. 下载前检查声明大小，下载过程中执行字节上限。
4. 校验外层包哈希。
5. 校验清单签名和 publisher。
6. 校验条目路径、重解析点、链接、压缩比、文件数和解压总大小。
7. 校验每个文件的哈希，拒绝额外文件。
8. 特权端重新检查文件身份和 ACL，再提交安装事务。

## 6. 官方目录与发行

```text
veyrix-plugins/
├── catalog/
│   ├── stable/catalog.json
│   ├── stable/catalog.sig
│   ├── beta/catalog.json
│   └── beta/catalog.sig
├── plugins/traffic-monitor/
│   ├── manifest.json
│   ├── frontend/
│   ├── worker/
│   ├── collector/
│   └── tests/
├── tools/
└── .github/workflows/
```

本节描述目标发行模型。官方插件计划使用统一仓库和独立版本，每个版本单独构建、签名并发布 GitHub Release，目录作为稳定的静态入口。当前外部仓库、生产签名根、签名静态目录和正式 Release 均尚未建立。现有包和目录 URL 只用于测试夹具。

目录至少包含递增序号、生成时间、有效期、插件介绍、版本、兼容范围、权限摘要、包地址、大小和哈希。宿主持久保存已验证的最高序号与摘要，拒绝旧序号和同序号不同内容。

普通下架阻止新安装和升级，保留已安装版本。紧急停用阻止指定版本继续启动。离线客户端只执行最近一次可信停用决定。

## 7. 宿主与插件协议

本节是目标协议面。当前宿主已经提供本地包安装、列出、启停、回退、卸载、视图打开关闭、通用 `plugin_bridge_invoke`，以及本地验签目录、受控下载和市场安装更新。正式公开目录、正式 GitHub Release、干净 Windows 远端验收、通用通知、稳定 Rust SDK 和可分发的 TypeScript SDK 仍未完成。

### 7.1 宿主管理接口

```text
plugins.listInstalled()
plugins.checkUpdates()
plugins.install(id, version)
plugins.enable(id)
plugins.pause(id)
plugins.update(id, version)
plugins.uninstall(id, options)
plugins.open(id, page)
plugins.status(id)
```

这些接口由宿主统一实现，不包含插件业务命令。

### 7.2 插件业务接口

流量监控示例。

```text
traffic.snapshot
traffic.history
traffic.applications
traffic.alerts
traffic.configure
traffic.clear
```

插件命令由插件 Worker 处理。新增、删除或修改这些命令不应要求修改宿主。

### 7.3 消息

每条请求包含协议版本、消息 ID、插件 ID、命令、截止时间和结构化参数。响应包含消息 ID、成功状态、结果或稳定错误码。

宿主执行以下约束。

- 页面只能调用当前插件身份下的命令。
- Worker 只能接收宿主或该插件 Collector 的连接。
- IPC 对端身份必须验证。
- 请求体、响应体和并发数有上限。
- 每个命令有超时，页面断开后释放对应资源。
- 页面不能决定正式执行时限。宿主在创建请求时覆盖截止时间，协议只接受从接收时刻起不超过 30 秒的实验上限。
- Worker 日志不得记录端点、请求内容、完整路径或用户身份。

### 7.4 前端 SDK

```ts
import { plugin, host } from "@veyrix/plugin-sdk";

const summary = await plugin.invoke("traffic.snapshot");

await host.notifications.show({
  title: "检测到异常流量",
  body: "最近五分钟内有应用上传量异常",
  target: { page: "dashboard", params: { tab: "alerts" } },
});
```

插件页面不直接获得任意宿主 Tauri 命令。宿主按当前页面所属插件身份路由，并在调度层执行权限检查。

### 7.5 WebView capability 矩阵

| WebView | 允许能力 | 禁止能力 |
| --- | --- | --- |
| `main` | 当前宿主页面使用的命令、事件和窗口控制 | 插件原生执行、任意文件访问 |
| `tray-menu` | 状态、重连、窗口显隐和托盘动作 | 守护配置修改、诊断导出、插件市场 |
| `veyrix-plugin-<id, dots as colons>` | 通用插件桥、主题事件、按清单授予的通知或导航 | 宿主任意命令、其他插件 ID、任意路径 |

Capability 必须按 `webviews` 指定，不能按 `windows` 指定。窗口级 capability 会授予该窗口下的全部 WebView，无法形成插件隔离。

宿主在编译期无法知道未来安装的全部插件 ID，因此公共插件 capability 使用 `veyrix-plugin-*` 匹配受限通用桥。保留前缀只覆盖插件 WebView，不会误匹配普通宿主或实验页面。具体插件身份不能从页面参数取得，必须由宿主维护的 `受控 WebView 标签 -> 插件租约 -> 插件 ID` 映射决定。每新增业务命令不应要求重建宿主，也不应要求新增 capability。

P1 的最小恶意插件测试已经尝试调用宿主状态和守护相关命令，并证明插件 WebView 被 ACL 拒绝。正式发布前仍需把该矩阵扩展到插件包安装后的所有宿主命令、导航边界、主题事件和通知能力。

## 8. 插件 UI

第一阶段必须证明插件页面可以嵌入主窗口，且不会损害现有体验。

### 8.1 WebView 验证门槛

- 主窗口内容区嵌入独立构建页面。
- 页面只访问自身插件源和宿主桥。
- 深浅色、主题切换和强调色同步。
- 100%、125%、150%、175% 和 200% DPI 正常。
- 最小窗口、1280、1920 和最大化布局正常。
- 圆角、透明背景、玻璃层和滚动区域表现一致。
- 宿主窗口拖动、最小化、最大化和关闭正常。
- 页面离开后释放 WebView 和监听器。
- 插件页面不可导航到外部页面或打开任意新窗口。
- 插件页面不能调用任何未授予的宿主命令。
- 自定义协议响应设置严格 CSP，不开放通配 CORS。

WebView 子窗口无法满足门槛时，验证受限 iframe。两种方式都失败时暂停流量 UI 迁移，先解决承载层。

当前已实测主窗口内独立子 WebView、专用桥、宿主命令拒绝、插件协议页加载、主题入口、打开和关闭。100% 至 200% DPI、最小窗口、最大化布局、长时间资源增长、同 label 异步关闭/重建竞态和所有导航拒绝组合尚未形成完整矩阵。

### 8.2 UI SDK

建立版本化包。

```text
@veyrix/plugin-ui
├── design tokens
├── Glass and Surface
├── Button and Input
├── SegmentedControl
├── ScrollArea
├── Card and Dialog
├── Empty and Loading
└── chart container styles
```

插件构建时固定 SDK 版本，运行时只接收主题和本地化参数。当前流量监控继续使用 React、Recharts、Glisse 和已确认样式，迁移目标是保持用户界面稳定。

## 9. 安装、更新和回退

### 9.1 目录

| 内容 | 路径 | 状态 |
| --- | --- | --- |
| 用户级程序 | `%LOCALAPPDATA%\Veyrix\Plugins\<id>\versions\<version>\` | 当前安装器方向 |
| 用户状态 | `%LOCALAPPDATA%\Veyrix\Plugins\<id>\state.json` | 当前实现 |
| 用户数据 | `%LOCALAPPDATA%\Veyrix\Plugins\<id>\data\` | 当前实现 |
| 用户配置 | `%LOCALAPPDATA%\Veyrix\Plugins\<id>\config\` | 当前实现 |
| Collector 机器状态 | `%ProgramData%\Veyrix\Plugins\official.traffic-monitor\collector\` | Collector 设计位置，完整 SCM/UAC 矩阵未验收 |
| 机器级程序 | `C:\Program Files\Veyrix\Plugins\<id>\versions\<version>\` | 目标方案，尚未实现 |
| 市场缓存 | `%LOCALAPPDATA%\Veyrix\Cache\Plugins\` | 本地事务缓存和下载路径已实现，正式公开目录尚未部署 |

### 9.2 目标事务

以下是生产安装和更新的完整目标。当前用户级安装器已经实现包预检、staging、目录切换、状态提交、更新回退和多阶段恢复测试，市场链路也会在安装前后复核签名目录与包摘要。仍需完成的是 Collector 交接、真实旧数据库迁移演练、正式远端发布验收和机器级特权安装事务。

1. 下载并完整校验包。
2. 解包到受保护暂存区并重验文件。
3. 写入事务启动记录。
4. 备份旧版本状态和数据库一致性副本。
5. 停止旧 Worker 和 Collector。
6. 安装新版本并更新宿主或机器状态。
7. 执行数据库迁移。
8. 启动新版本并执行健康检查。
9. 成功后提交事务，清理旧暂存目录。

任一步失败时停止新版本，恢复旧程序、数据库、规则和启用状态。回退目标若被紧急停用，则保持停止并向用户说明。

桌面退出后的通知不能把生命周期绑定在桌面 `AppHandle` 回调上。Worker 发出带插件目标 URI 的通知，用户点击后通过单实例 IPC 唤醒桌面并打开对应页面。

## 10. 权限与故障隔离

首版权限集合只增加真实需要的项。

| 权限 | 含义 |
| --- | --- |
| `storage_private` | 读写插件个人数据 |
| `notifications` | 通过宿主投递通知 |
| `network_traffic_observe` | 观察网络流量事件 |
| `background_run` | 插件启用后持续运行 |
| `windows_service` | 安装机器级 Windows 服务 |

当前市场卡片会展示清单声明的权限。正式安装前逐项确认和运行时授权门控仍是产品目标，尚未实现。权限不足时插件不能以临时扩大权限的方式绕过声明。

| 故障 | 行为 |
| --- | --- |
| UI 崩溃 | 显示重新加载入口 |
| Worker 崩溃 | 有限重启，超过上限后停止 |
| Collector 异常 | 标记采集不可用并提供修复 |
| 请求超时 | 终止本次请求并提示可恢复操作 |
| 数据库损坏 | 停止写入，保留诊断和恢复入口 |
| 更新失败 | 恢复旧版本与数据 |
| 目录无效 | 拒绝目录，继续管理本地已安装插件 |
| 插件紧急停用 | 停止并保留用户数据 |

任何插件故障都不能停止或延迟校园网自愈服务的认证与重连。

## 11. 流量监控迁移映射

| 旧宿主路径 | 插件路径 | 当前状态 |
| --- | --- | --- |
| `desktop/src/TrafficPanel.tsx`、`desktop/src/LivePlugin.tsx`、`desktop/src/live-lab.css` | 独立仓库 `veyrix-plugins/plugins/traffic-monitor/src/` 与 `dist/` | 已移出宿主，旧无引用 UI 文件已删除 |
| `desktop/src-tauri/src/live_traffic/**` | 独立仓库 `veyrix-plugins/plugins/traffic-monitor/rust/core`、`worker` | 已移出宿主，宿主旧模块已删除 |
| `desktop/src-tauri/examples/traffic_service.rs` | 独立仓库 `veyrix-plugins/plugins/traffic-monitor/rust/collector` | 已移出宿主，Collector 完整运行矩阵未验收 |
| `desktop/src-tauri/src/tray.rs` 中的流量通知分支 | 通用通知 SDK 与插件 Worker | 旧分支已删除，通用通知接口尚未补齐 |
| `desktop/src/app.tsx` 的静态流量路由 | 动态插件导航和子 WebView | 已完成动态导航、暂停/卸载关闭视图 |
| `desktop/scripts/live-lab.nsi` 预置逻辑 | `.vxp` 安装器与用户级目录 | 已删除旧预置逻辑 |
| `market_lab` 市场、签名、事务和流量原型 | 通用 `veyrix-plugin-*` crate 与 `Plugin Host` | 旧原型已删除，生产远端目录仍待实现 |

当前独立开发与构建入口位于宿主仓库之外。

```text
<path-to-veyrix-plugins>/plugins/traffic-monitor/
├── plugin.json
├── Cargo.toml
├── Cargo.lock
├── package.json
├── package-lock.json
├── build-vxp.ps1
└── rust/vendor/
```

插件不属于根 Rust workspace。宿主只依赖通用协议、包、安装器和 IPC crate，不引用流量业务源码。

独立插件验证命令：

```powershell
$PSNativeCommandUseErrorActionPreference = $true
Push-Location "$env:VEYRIX_PLUGINS_ROOT/plugins/traffic-monitor"
try {
    npm.cmd ci
    npm.cmd run verify
    cargo fmt --check
    cargo test --locked --offline -- --test-threads=1
    cargo clippy --locked --offline --all-targets -- -D warnings
} finally {
    Pop-Location
}
```

`build-vxp.ps1` 需要显式传入 Worker、Collector、签名密钥、Key ID、宿主兼容范围和输出路径。Worker-only QA 包使用 `-SkipCollector`，该包只能用于不触发 UAC/SCM 的 UI 和 Worker 验收，不能代表完整流量插件发布包。

## 12. 实施阶段

以下 P0 至 P7 是阶段目标和退出条件，不代表已经完成。实际状态见第 15 节。部分 P5/P6 工作已经落地，但仍必须按完整退出条件验收。

### P0 · 冻结当前基线

- 审阅当前全部未提交改动。
- 记录当前可用构建、测试、安装状态和 UI 截图。
- 固定流量数据库格式和迁移输入。
- 保存当前安装包的恢复材料。
- 确认哪些功能属于当前实验版，哪些进入首版插件。

退出条件：当前版本可以从干净构建复现，回退路径明确，后续重构有可比较基线。

### P1 · 技术验证

- WebView 承载与视觉一致性验证。
- WebView 级 capability 与恶意插件命令拒绝验证。
- 最小 Rust Worker 启动、握手、请求、超时、崩溃恢复验证。
- Desktop 退出后 Worker 和 Collector 持续运行验证。
- IPC 对端身份、数据归属和最小运行权限验证。
- 无桌面时采集、暂停、恢复和缺口记录验证。

退出条件：三项验证都有可重复记录。协议字段、运行身份和安全边界据此冻结。

### P2 · 协议与 SDK

- 发布清单、包格式、签名向量和错误码。
- 实现 Rust SDK 和 TypeScript SDK。
- 制作最小内部测试插件。
- 建立插件开发模板和协议兼容测试。

退出条件：测试插件不需要修改宿主源码即可构建、安装、打开、暂停和卸载。

### P3 · 通用 Plugin Host

- 动态导航和插件页面容器。
- 安装、启用、暂停、更新、卸载和状态管理。
- 用户级与机器级安装。
- 通用通知、导航、健康检查和进程重启。
- 个人数据保留与彻底清理。

退出条件：内部测试插件完整生命周期在干净 Windows 环境通过。

### P4 · 官方分发

- 创建 `veyrix-plugins` 官方仓库。
- 实现包构建、清单生成、签名和目录生成。
- 发布测试 GitHub Release。
- 实现宿主真实下载、缓存、下架和停用处理。
- 完成更新失败回退。

退出条件：测试签名信任根下的真实远端包可从客户端安装和更新。

### P5 · 流量监控迁移

- 迁移 Collector。
- 迁移 Worker、SQLite、规则和异常判断。
- 迁移 React 页面和公共样式。
- 迁移通知跳转。
- 迁移现有用户数据。
- 对照现有行为逐项验收。

退出条件：流量监控以独立插件包运行，所有只读对照结果与实验版一致或有明确解释。

### P6 · 删除旧耦合

- 删除宿主中的流量专属命令、路由、进程启动和托盘逻辑。
- 从基础安装包移除流量程序和预置注册。
- 退出 `live-lab` 与 `traffic-lab` 的流量业务路径。
- 保留协议测试夹具和迁移测试。

退出条件：基础构建产物不包含流量插件代码，删除插件仓库不影响宿主构建。

### P7 · 干净环境验收

1. 全新安装 Veyrix 基础版。
2. 确认没有流量插件文件和进程。
3. 打开市场并安装流量监控。
4. 核对真实 TUN 应用流量。
5. 退出桌面并确认继续记录。
6. 重新打开并查询历史。
7. 更新插件并核对数据迁移。
8. 模拟更新失败并恢复旧版本。
9. 卸载并保留数据，重新安装恢复。
10. 彻底卸载并清理数据。
11. 回归校园网认证、重连和守护。

退出条件：以上场景全部留存版本、时间、结果和必要的截图或日志。

## 13. 验收矩阵

| 类别 | 验收 |
| --- | --- |
| 架构 | 插件不修改宿主即可构建和发布 |
| 隔离 | 未安装插件时没有插件进程、WebView 或服务 |
| UI | 宿主内呈现，主题一致，页面离开后释放 |
| 生命周期 | 安装、暂停、恢复、更新、卸载可重复 |
| 升级 | 各持久化阶段中断后可恢复 |
| 数据 | 旧库升级、保留、清除、重装可核对 |
| 安全 | 签名、哈希、路径、IPC 对端和权限均验证 |
| 多用户 | 会话数据相互隔离，管理员授权不改变数据所有者 |
| 后台 | 退出桌面后继续，注销后归属不串用户 |
| 稳定性 | 24 至 72 小时资源与缓存增长可接受 |
| 回归 | 校园网功能不受插件平台影响 |

建议性能预算在 P1 后冻结。当前初始目标如下。

| 指标 | 初始目标 |
| --- | --- |
| 基础安装包 | 小于 10 MB |
| 市场缓存打开 | 500 ms 内 |
| 插件页面冷启动 | 1.5 秒内 |
| 流量 Worker 空闲 CPU | 平均小于 0.5% |
| 流量 Worker 内存 | 优先控制在 30 MB 内 |

以上为设计目标，尚无正式测量结论。

## 14. 风险与停止条件

| 风险 | 处理 |
| --- | --- |
| WebView 嵌入破坏视觉或交互 | P1 失败时先验证 iframe 或调整承载方式，不进入 P2 |
| Worker 无法在无桌面时独立采集 | 保留独立 Collector，Worker 只消费受控快照 |
| 普通权限不足以取得 ETW 字段 | 重新验证最小特权 Collector，不扩大整个宿主权限 |
| 多用户归属无法可靠判断 | 标为未归属或暂不提供跨用户应用明细 |
| 原生插件的权限边界不足 | 首版保持官方签名限制，不开放社区原生包 |
| 插件业务源码可能回流宿主 | 独立仓库承担插件构建。宿主 CI 或仓库检查拒绝重新出现 `plugins/traffic-monitor` 源码路径 |
| 脏工作树混淆验证 | 每次记录基线、文件边界和命令。生命周期实验使用隔离插件根、测试签名和独立 WebView2 data directory |

## 15. 实施状态

| 阶段 | 当前状态 | 事实边界 |
| --- | --- | --- |
| P0 基线 | 部分完成 | 基线提交、工作树边界和真实服务只读状态已记录。干净安装包复现、恢复材料归档和正式数据格式冻结仍待完成 |
| P1 技术验证 | 核心路径通过，完整矩阵未闭合 | 独立 WebView、ACL 拒绝、专用桥、Named Pipe、后台 Worker 和隔离数据目录已实机跑通。Collector 身份、跨用户、注销重启、完整 DPI 和导航矩阵待完成 |
| P2 协议与 SDK | 进行中 | 协议、包格式、安装器、IPC 和可验证的插件侧 SDK `0.1.0` 离线 baseline 已落地。稳定可分发 Rust/TypeScript SDK、正式发布依赖、兼容矩阵和开发模板尚未完成 |
| P3 Plugin Host | 核心生命周期已跑通，生产验收中 | 动态导航、子 WebView、安装、启停、按需视图 Worker、更新、回退、保留/彻底卸载和 Worker 监督已实现。启动 fail-closed、持久 Worker 受限清理和宿主升级兼容复验已补强。干净 Windows、通用通知和同 label 异步竞态尚未闭合 |
| P4 官方分发 | 本地端到端演练完成，公开分发未完成 | 签名 catalog v1、detached 验签、checkpoint、transactional cache、受控 WinHTTP 下载、市场安装命令、离线 policy、紧急停用、真实最终包 conformance、本地 release dry-run、provenance 和目录续签已实现并测试。`yuwen773/veyrix-plugins` 公开 API 仍返回 404；生产公钥、Release 上传回读、正式签名目录和 GitHub Release 未部署 |
| P5 流量迁移 | 进行中 | Core、Worker、Collector 和前端已移入独立插件 workspace。Worker 旧库隔离迁移、Worker-only UI 生命周期已验证。完整 Collector 部署、旧服务切换、真实 TUN 和校园网回归未完成 |
| P6 清理旧耦合 | 源码和本地自动回归通过，跨仓运行时及 P7 待完成 | 宿主旧静态流量页、专属命令、旧 crate、`market_lab`、旧 NSIS/ETW 实验、生产协议开关和插件源码目录均已移除。独立仓库验证工作流已落盘，本地等价检查通过；由于该仓库尚无提交和远端，托管 CI 尚未执行。宿主 Rust、前端和严格 Clippy 回归已通过 |
| P7 干净环境验收 | 未开始 | 当前证据来自开发机隔离根和测试签名，不代表干净 Windows 安装、24 至 72 小时稳定性或真实校园网回归通过 |

更新本表时必须附上可复查命令、测试名称、构建产物或实机记录。计划文字本身不构成验收证据。

## 16. 当前实施记录

记录时间：2026-12-14。

### 16.1 工作树与安全边界

- 实施工作树为 `D:\Dev\worktrees\veyrix-plugin-market\veyrix`，分支为 `codex/veyrix-plugin-market`，基线提交为 `001b059f6b63a0a016f777b6c8345d89701b981f`。
- 工作树包含大量未提交的平台、安装器、插件生命周期和文档改动。本轮没有提交、推送、发布、替换安装版或操作真实 `Veyrix`、`VeyrixLabTraffic` 服务。
- 真实旧流量数据库只作为只读复制源。迁移测试复制 DB、WAL 和 SHM 到缓存隔离区后再打开副本，并比较源文件族迁移前后的字节与元数据。
- 测试签名密钥、测试插件根和测试 Worker 全部位于 `D:\Cache\veyrix\plugin-test`，不得进入正式包或提交。

### 16.2 已落地的解耦边界

- 宿主工作树不再包含 `plugins/traffic-monitor`，根 workspace 和 `Cargo.lock` 不含三个流量插件 crate。
- 插件拥有自己的 `Cargo.toml`、`Cargo.lock`、`package.json`、`package-lock.json`、Vite/TypeScript/Vitest 依赖和 `rust/vendor/` 协议快照，不引用 `desktop/node_modules` 或宿主业务源码。
- 宿主只依赖通用 `veyrix-plugin-protocol`、`veyrix-plugin-package`、`veyrix-plugin-installer` 和 `veyrix-plugin-ipc`。
- `Plugin Host` 提供动态导航、按插件隔离的 WebView data directory、受限通用桥、Worker 监督、安装、启停、更新、回退和卸载。
- 插件 Worker 使用 Named Pipe。启用时后台运行，宿主退出后继续运行，宿主重启后复用同一 Worker PID。暂停时后台 Worker 停止；用户打开历史页面临时启动按需 Worker，离开页面后释放。
- 暂停、更新、回退和卸载会主动关闭已打开的子 WebView。导航只由已安装插件贡献生成，卸载后移除。暂停插件仍可从“已安装”卡片打开历史页面，但不会恢复后台采集。
- 安装事务 nonce 加入进程内原子序号，避免同一毫秒内的并行安装共享暂存目录和事务 ID。
- 插件静态资源路径拒绝 Windows 设备名、尾随点和尾随空格，避免 `CON`、`NUL`、`COM1` 等别名绕过普通路径校验。
- `VEYRIX_DISABLE_PLUGIN_PROTOCOL` 生产环境开关已删除，插件协议始终注册。
- 宿主旧 `market_lab`、静态流量页、专属命令、旧 ETW/NSIS 实验和无引用 UI/CSS 已删除。插件源码验证由独立仓库的本地 `tools/verify-repository.ps1` 执行。Windows CI 工作流文件已落盘，但由于仓库尚无提交和远端，托管 CI 尚未运行。宿主 CI 只验证宿主和通用插件平台。

### 16.3 可复查验证

宿主 Rust 检查在 Windows 上需要可用的 C++ 工具链和资源编译器。当前开发机通过显式设置 `RC` 指向 Windows SDK 的 `rc.exe` 后运行。

| 检查 | 命令或入口 | 当前证据 |
| --- | --- | --- |
| 根 workspace Rust 测试 | `cargo test --workspace --locked --offline` | 307 项通过：`veyrix` 128、desktop 78、catalog 16、catalog store 14、安装器 23、IPC 15、包格式 10、协议 8、签名 8、Worker 探针 4、`veyrix-proto` 3 |
| Rust 格式 | `cargo fmt --all -- --check` | 通过 |
| 根 workspace Rust lint | `cargo clippy --workspace --all-targets --locked --offline -- -D warnings` | 通过 |
| 桌面宿主 Rust 测试 | `cargo test --locked --offline -p veyrix-desktop` | 78 项通过 |
| 桌面宿主 Rust lint | `cargo clippy --all-targets --locked --offline -p veyrix-desktop -- -D warnings` | 通过 |
| 通用 WebView 测试 feature | `cargo test --locked --offline -p veyrix-desktop --features plugin-platform-spike` | 78 项通过 |
| 通用 WebView feature lint | `cargo clippy --all-targets --locked --offline -p veyrix-desktop --features plugin-platform-spike -- -D warnings` | 通过 |
| 插件 Rust 测试 | 在独立仓库 `plugins/traffic-monitor` 运行 `cargo test --locked --offline -- --test-threads=1` | 48 项通过、2 项按设计忽略。忽略项为 child entry 和需要已安装旧 ETW session 的真实 Collector 测试 |
| 插件 Rust lint | `cargo clippy --locked --offline --all-targets -- -D warnings` | 通过 |
| 插件前端 | 在独立仓库 `plugins/traffic-monitor` 运行 `npm.cmd run verify` | 7 项 Vitest、类型检查和生产构建通过。大 bundle 与 `"use client"` 为非阻断构建警告 |
| 桌面前端 | `npm.cmd --prefix desktop run verify` | 13 项 Vitest、类型、Glisse 隔离、生产构建和体积检查通过 |
| 跨仓包与目录 conformance | 在独立仓库运行 `./tools/test-host-catalog-conformance.ps1 -HostWorkspace <host>` | 真实 `.vxp` 通过宿主 `VerifiedPackage` 与 detached catalog 验证；catalog 和包内容篡改均被拒绝 |
| 实际 release asset conformance | 在独立仓库运行 `./tools/test-release-asset-conformance.ps1` | 实际 `.vxp`、catalog 和 signature 通过宿主验证；manifest 元数据一致，catalog payload、目录签名和包内容篡改均被拒绝 |
| 本地完整 release dry-run | 在独立仓库运行 `./tools/test-release-dry-run.ps1 -HostWorkspace <host>` | 临时 P-256 密钥走通前端、Rust、release build、包内容复现、最终 `.vxp`、目录签发、宿主验收和 provenance；结束时删除临时私钥 |
| 签名目录续签 | 在独立仓库运行 `./tools/test-catalog-refresh.ps1` | 旧 pair 先验签；只修改三个顶层整数 token，其余目录载荷逐字节保留；错误通道/密钥、损坏输入、超长有效期和原子回滚均被拒绝或安全恢复 |
| 包内容复现 | `tools/test-package-reproducibility.ps1` | 连续构建 manifest SHA-256、ZIP 顺序和固定时间戳一致；最终包哈希因 ECDSA 随机签名不同 |

隔离桌面验收使用测试标识、`VEYRIX_PLUGIN_USER_ROOT`、独立 WebView2 data directory、测试公钥和 CDP 探针，按以下顺序执行。

1. 全新安装 Worker-only 插件，动态导航出现，插件页标题进入“已连接”。
2. 专用桥 ping、Worker identity、`worker.health`、`traffic.snapshot` 和 `traffic.configure` 成功；插件页调用宿主命令被 ACL 拒绝。
3. 暂停后后台 Worker 退出、子 WebView 关闭、导航移除；从卡片打开时创建按需 Worker，离开页面后释放。
4. 启用后恢复后台 Worker，打开页面复用同一 PID；离开页面后后台 Worker继续存在。
5. 退出宿主后 Worker 继续运行，重启宿主后复用原 PID。
6. 从 `1.0.1` 更新到 `1.0.2` 后保留旧版本并继续使用原数据库；回退恢复 `1.0.1`。
7. 卸载保留数据后导航和程序版本消失，`data/`、`config/` 和阈值配置保留；重装后读取原数据。
8. 勾选删除数据后执行彻底卸载，插件程序、数据和配置删除，测试根只保留锁文件。

2026-12-14 已从最新 Release Worker 和 Collector 重建完整测试包：

| 属性 | 值 |
| --- | --- |
| 文件 | `D:\Cache\veyrix\plugin-test\traffic-monitor-1.0.1-final-candidate-windows-x64.vxp` |
| 版本 | `1.0.1` |
| 大小 | `1,215,955` 字节 |
| SHA-256 | `9a299b89ac080609d103baa6ac3cc99ff20f230da83cb691153768b1d901ee4b` |
| 测试签名 | `local-test-v1`，仅用于隔离验收 |

该完整包在全新隔离插件根以 `enable=false` 安装成功。快照确认 `hasWorker=true`、`hasCollector=true` 和 `windows_service` 权限，而系统只保留原有 `Veyrix`、`VeyrixLabTraffic` 服务，没有创建新的 Collector 服务。随后打开暂停插件页时按需 Worker 正常启动，再次确认禁用态打开不会恢复后台采集或安装服务。该包仍不是生产发行证据，生产公钥、静态签名目录和 GitHub Release 尚未建立。

### 16.4 尚未闭合

- `yuwen773/veyrix-plugins` 尚未建立或公开，生产公钥、正式静态目录和 GitHub Release 未部署。目录序号检查点、事务缓存和紧急停用链路已在宿主本地实现，但尚未经过公开远端和干净 Windows 验收。
- 官方插件源码已经迁入 `D:\Dev\active\veyrix-plugins`，但该本地仓库尚无远端、提交或生产发版历史。
- Collector 的 SCM、UAC、LocalSystem 最小权限、多用户、用户注销/切换、重启恢复、升级交接和卸载矩阵未执行。
- 真实 TUN、代理、IPv6、UDP、物理网卡、持续负载、ETW 丢失率和校园网认证/重连回归未完成。
- 旧 `VeyrixLabTrafficLive` ETW 会话、旧服务和 live-lab 数据库没有切换或删除。
- 通用通知 SDK 尚未实现，旧流量专属通知已从宿主移除。正式发布前必须补齐通知能力或明确由后续版本承担。
- 同 label WebView 的异步 close/create 竞态、完整 DPI/窗口尺寸矩阵和 24 至 72 小时资源稳定性未系统覆盖。
- 市场持久安全 floor 和初始化标记当前位于用户可写目录，尚无签名、MAC 或独立保护 ACL。相同用户权限下的恶意程序理论上仍可篡改或删除它们；floor 的读改写也尚无跨进程文件锁，多实例并发刷新只覆盖了单进程测试和损坏后的失败关闭路径。
- 目录策略发布尚未与进行中的安装、回退共享同一生命周期事务。刷新过程中，操作可能短暂使用旧策略快照启动 Worker，随后由 `disable_for_policy` 收敛，下一次启动也会重新执行限制。
- `worker.json` 损坏或 Worker 映像已缺失时，宿主无法在保持 PID、启动时间和映像验证的前提下安全终止可能仍存活的进程；当前会失败关闭并保留清理错误。策略限制在 `open` 和各失败恢复命令上的独立故障注入，以及 `set_enabled(false)` 写状态失败后的安全恢复命令级故障注入，仍属于 P2 测试补强项。
- 官方 Release 自动组装、GitHub 上传回读、正式密钥签名和定时目录刷新工作流尚未实现。独立仓库当前只包含验证工作流，且尚未提交或接入远端，因此托管 CI 没有实际运行记录。
- 插件侧 IPC 与协议已通过 `SDK_COMPATIBILITY.json`、`SOURCE.sha256` 和精确 Cargo 版本约束形成 SDK `0.1.0`、wire protocol `1` 的离线 baseline，但仍是本地 path vendor，尚未改为固定 Git revision 或正式 SDK 发行物。
- 流量 Worker 与 Collector 的 PE 文件当前为 `NotSigned`。Windows Authenticode、证书保管、SmartScreen 接受策略和最终签名方式尚未确定；`.vxp` 内 manifest 签名不替代系统级代码签名。
- 干净 Windows 全新安装、生产签名验证和最终发行包尚未验收。

### 16.5 2026-12-14 生产源码分仓

宿主级源码分仓已完成首轮执行。

- `D:\Dev\active\veyrix-plugins` 已初始化为 `main` 分支的本地 Git 仓库，没有配置远端，也没有提交。
- 流量插件源码、独立锁文件、vendored 契约快照和治理文件已复制到独立仓库，排除 `node_modules`、`dist`、构建目标和 `.vxp` 产物。
- 独立仓库新增 `plugin.json`、清单 schema、仓库验证脚本、Rust 工具链锁定和 Windows CI 工作流文件；该工作流尚未托管执行。
- `plugin.json` 与 `package.json` 统一产品版本为 `1.0.0`，`build-vxp.ps1` 会拒绝版本不一致。
- `build-vxp.ps1` 的 `-SkipCollector` 已修复，不再强制提供 Collector 路径。
- 旧测试中的 `D:\Cache` 绝对路径已改为 `VEYRIX_PLUGIN_TEST_CACHE` 可选夹具。
- 宿主中的 `plugins/traffic-monitor`、根 Cargo workspace 排除项和宿主 CI 插件构建步骤已删除。
- 宿主 CI 新增 `.github/scripts/Test-PluginSourceBoundary.ps1`，插件源码目录或构建路径重新出现时直接失败。
- 宿主现有安装器已从独立仓库产物安装完整包，证明消费路径不依赖插件源码。
- Worker-only 与完整包均通过独立仓库 manifest schema 校验。版本不符、缺少 Collector 和非法 Key ID 的负向打包测试均被拒绝。

| 分仓验证包 | 大小 | SHA-256 |
| --- | --- | --- |
| Worker-only `1.0.0` | `1,034,203` 字节 | `e04207174cdef4bb0114cecec1f43a7e05e3c7ffd5a702ada453f3f1ce1db6e3` |
| Worker + Collector `1.0.0` | `1,215,946` 字节 | `0abf7be3c6436465c575b46db742f5172b30e470d7832923dceb7c85c0ecbff4` |

两包均使用 `local-test-v1` 测试签名。完整包通过宿主
`veyrix-plugin-installer` 的签名、兼容性、事务和文件校验，并在隔离根安装为
`official.traffic-monitor 1.0.0`。这不是 GitHub 发布或生产签名证据。

结论：插件与宿主已经完成结构、构建、源码目录和基础运行边界解耦，并跑通
当前开发机上的 Worker-only 插件生命周期以及跨仓库包安装。该结果可以作为
阶段收尾，但不能替代正式发布、完整 Collector 和干净环境验收。

### 16.6 2026-12-14 P1 安全强化

最终只读安全复审发现并关闭了三个 P1。独立复审轮到结束时剩余
P0 为 0、P1 为 0。

- 宿主仅在目录初始化 marker、持久安全 floor 和 Stable 缓存全部不存在时
  接受首次运行。缓存不存在但 marker 或 floor 任一存在时，视为初始化后
  缓存丢失并进入 `RuntimePolicy::Unavailable`。缓存、marker 或 floor
  损坏，或缓存已存在但验签失败时也失败关闭。只有三个基线文件全部不存在
  的首次启动进入 `RuntimePolicy::None`。
- 当运行策略强制停用插件时，`initialize` 会直接读取并关闭桌面退出后仍存活的
  持久 Worker，不依赖当前内存 router。关闭前验证插件 ID、PID、进程启动时间
  和映像路径。身份不一致时拒绝终止，已退出时只清理状态。未受限插件仍执行
  正常启动或复用流程。
- 已安装 manifest 在 `list/get/set_enabled/initialize/enable/open/rollback`
  和失败恢复路径上重新检查 `minHost`、`maxHostExclusive`、协议和 Windows
  架构。回退预检与实际回退都会单独拒绝不兼容的回退目标。
- 新增回归覆盖目录初始化后缓存丢失、安全 floor 损坏、持久 Worker
  无内存 router 启动、宿主升级后当前版本不兼容、回退目标单独不兼容、
  协议不兼容和架构不兼容。

最终本地验证结果：

| 检查 | 结果 |
| --- | --- |
| 宿主 workspace | `cargo test --workspace --locked --offline`，307 项通过 |
| 桌面宿主 | 普通与 `plugin-platform-spike` feature 均为 78 项通过 |
| 宿主前端 | Vitest 13 项、类型检查、隔离检查、生产构建和体积检查通过 |
| 独立插件 Rust | 48 项通过、2 项按设计忽略；fmt 和严格 Clippy 通过 |
| 独立插件前端 | Vitest 7 项、类型检查和生产构建通过 |
| 跨仓验证 | catalog、catalog tools、宿主 package/catalog conformance、vendor snapshot 均为 `ok` |
| 包内容复现 | 相同 manifest SHA-256、ZIP 顺序和固定时间戳；最终包哈希因 ECDSA 签名不同 |
| 独立复审 | 剩余 P0 0、P1 0 |

该记录关闭的是本轮发现的安全 P1，不等同于正式市场、Collector
生产矩阵、真实网络回归或干净 Windows 验收完成。

### 16.7 2026-12-14 本地发行链路闭合

本地发行链路已从 fixture 级推进到真实最终资产级。

- `tools/test-release-asset-conformance.ps1` 直接消费实际 `.vxp`、
  `catalog.json`、`catalog.sig` 和目标公钥，调用宿主
  `VerifiedCatalog::open_detached`、`VerifiedPackage::verify` 与
  `catalog.validate_manifest`。
- `tools/test-release-dry-run.ps1` 使用临时 P-256 密钥执行前端与 Rust 验证、
  Worker/Collector release build、包内容复现、最终 `.vxp` 组装、目录签发、
  宿主 conformance 和 provenance 生成，并在结束时删除临时私钥。
- `tools/refresh-catalog.ps1` 只用于续签已有目录。它先验证旧 pair，再把
  `sequence`、`issuedAtUnixSeconds`、`expiresAtUnixSeconds` 三个顶层 token
  替换为下一值，其他目录字节保持不变；先在 staging 重新签名和验签，再发布
  pair 并再次验签。输出目录通过独占 `.catalog-refresh.lock` 文件句柄阻止并发
  刷新，写入前比较目标快照；已有目标 pair 必须在请求的 channel 和 key ID
  下验签通过，且 `catalog.json` 与源 payload 逐字节一致。独立输出目录只能是
  空目录或源 pair 的完全副本，不能覆盖不同内容、不同 channel、不同 key ID
  或更高 sequence 的目标。发布后失败会恢复旧 pair 并在工具内部重新验签。
- `tools/test-catalog-refresh.ps1` 已覆盖正常刷新、原位刷新、输入损坏、错误
  channel/key ID/公钥/私钥、非法有效期、签名轮换、并发刷新、发布前目标变更
  和发布后双文件回滚。目标已有更高 sequence、不同 payload、不同 channel 或
  不同 key ID 时均被拒绝且目标双文件不变；空目标在发布后故障时会清理为无
  文件状态，回滚后的内部验签失败也会作为 rollback failure 暴露。
- 独立仓库 `tools/verify-repository.ps1` 与 GitHub Actions Verify workflow
  已接入 catalog refresh 门禁。

最近一次本地 dry-run 的主要证据如下。

| 属性 | 值 |
| --- | --- |
| 输出目录 | `D:\Cache\veyrix\plugin-test\release-dry-run-20261214-p1-final-1` |
| Package | `official.traffic-monitor-1.0.0-windows-x64.vxp` |
| Package bytes | `1,215,953` |
| Package SHA-256 | `4650a94bc07aa55955abb09d7c59587aa3fafdf22e06ed7a17120a6519ecd427` |
| Manifest SHA-256 | `f807b77ba5d168a25e0d15bdfa550e5a620a7990b7263bd0fe6045453ab251d1` |
| Catalog SHA-256 | `6f3e989e2ee45942f535139e9c2dae7e43938a7479bf1b4ea4657c6ffc7638db` |
| Signature SHA-256 | `e41b23375c3a4e078086641d6b6fea71c4e85d6d9672d2b2e6ca054f754981f7` |
| Provenance | `provenance.json` |
| SDK / protocol | `0.1.0` / `1` |

临时 key ID `release-dry-run-v1` 只属于本次本地测试，不能作为生产信任根。
该结果证明发布工具链可以在无远端、无生产密钥条件下构建和验收同一最终资产，
但不证明 GitHub Release 上传回读、托管 CI、正式签名、Authenticode、干净
Windows 或真实校园网环境已完成。
