<div align="center">
  <br />
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/svg/lockup-horizontal-dark.svg" />
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/svg/lockup-horizontal.svg" />
    <img alt="Veyrix" src="assets/brand/svg/lockup-horizontal.svg" width="320" />
  </picture>

  <p><strong>Quietly resilient.</strong> · 无声守护，自然恢复。</p>
  <p>面向 Windows 的原生 Rust 校园网自愈守护服务与轻量桌面客户端（CSUST Dr.COM）</p>

  <p>
    <a href="https://github.com/yuwen773/veyrix/actions/workflows/ci.yml">
      <img alt="CI" src="https://img.shields.io/github/actions/workflow/status/yuwen773/veyrix/ci.yml?branch=main&style=flat-square&label=CI&color=4B2E8F" />
    </a>
    <a href="https://github.com/yuwen773/veyrix/releases">
      <img alt="Release" src="https://img.shields.io/github/v/release/yuwen773/veyrix?include_prereleases&style=flat-square&label=Release&color=6C48C6" />
    </a>
    <img alt="Platform" src="https://img.shields.io/badge/Platform-Windows%2010%2F11%20x64-211B30?style=flat-square" />
    <img alt="Rust" src="https://img.shields.io/badge/Rust-1.100.0-4B2E8F?style=flat-square" />
    <a href="LICENSE">
      <img alt="License" src="https://img.shields.io/badge/License-MIT-6C48C6?style=flat-square" />
    </a>
  </p>

  <p>
    <a href="https://yuwen773.github.io/veyrix/">项目首页</a> ·
    <a href="https://github.com/yuwen773/veyrix/releases">下载发行版</a> ·
    <a href="#快速开始">快速开始</a> ·
    <a href="#架构与安全模型">架构与安全</a> ·
    <a href="#cli-命令参考">CLI 参考</a> ·
    <a href="#从源码构建">源码构建</a>
  </p>
  <br />
</div>

---

## 简介

**Veyrix** 专注于解决一个核心问题：**Windows 校园网后台无人值守自愈重连**。

无论是开机停留在 Windows 登录界面、宿舍/实验室 Wi-Fi 偶发断链、系统自动漂移到其他校内热点，还是 Dr.COM 认证过期或链路假死，Veyrix 都会在后台静默检测并受控恢复连接，不弹干扰窗口，不与系统代理 / TUN 冲突。

---

## 核心特性

- **双形态正交设计**
  - **纯核心版（`veyrix.exe`）**：单一原生 Rust 可执行文件，承载 Windows Service 与 CLI，零 .NET / PowerShell / Node / WebView2 依赖。
  - **桌面端（可选）**：基于 Tauri 2 + React 的轻量桌面应用与紧凑托盘菜单，关闭窗口自动回收渲染进程，常驻私有内存仅约 2–3 MiB。
- **物理网卡硬绑定，绕过 TUN 代理干扰**
  - 外网与门户的 HTTP/HTTPS 请求通过 `IP_UNICAST_IF` + `bind` 绑定目标物理 Wi-Fi 网卡。公网 DNS 依次尝试物理网卡 UDP:53、过滤 Fake-IP 的系统解析、跨厂商 HTTPS DoH。TUN 的过滤规则仍可能阻断探测。
- **聚焦自愈，杜绝死锁与误断线**
  - 校园门户域名（`*.csust.edu.cn`）独立走目标网卡校园 DNS，外网 DNS 被网关阻断时仍持续检查门户并在确认需登录时自动认证。
  - 外网探测细分为 6 类 `ConnectivityKind`，严格区分纯 DNS 故障、HTTP/TLS 异常与真实链路黑洞；仅在双无域名公网 IP 均不可达且具备门户侧独立佐证时才计入 30 秒 / 3 轮假死窗口，配合 3 次额度与 120 秒冷却防止断线风暴。
- **智能拉回与热点礼让**
  - 检测到漂移至其他校内 SSID 时自动拉回主校园 Wi-Fi；支持 `ignore_profiles` 礼让名单，切换至个人手机热点等外部网络时主动让权。
- **最小暴露安全边界**
  - 凭据仅经 Windows DPAPI（`CRYPTPROTECT_LOCAL_MACHINE`）加密写入受保护目录（`SYSTEM` 与 `Administrators` 独占 DACL），内存中即时 `zeroize` 清零，绝不写入日志、状态快照或脱敏诊断包。
  - 认证前写前落盘（WAL），发包结果未知时进入只读复检与受控退避，明确凭据/绑定拒绝立即持久安全暂停，避免账号锁死。
- **14 日本地恢复历史**
  - 后台服务内置轻量 SQLite 记录最近 14 个自然日的断网恢复轨迹与耗时，通过独立只读命名管道供桌面端渲染趋势图与时间线，零遥测、零外部上报。
- **插件平台与官方插件市场（本地技术验证阶段）**
  - 桌面宿主提供签名目录、受控下载、安装事务、受限插件 WebView、通用 IPC 桥和动态插件导航。首个官方插件“流量监控”的源码与构建已迁出宿主，正式公开目录和 Release 尚未发布。

---

## 发行形态对比

所有官方发行产物均在 GitHub Actions `windows-latest` 上使用锁定工具链（`x86_64-pc-windows-msvc`）通过双构建逐字节 SHA-256 一致性校验后自动发布，并随附统一 `SHA256SUMS.txt`。

| 形态 | 发行产物 | 运行依赖 | 适用场景 |
| --- | --- | --- | --- |
| **桌面安装版（推荐）** | `Veyrix_<版本>_x64-setup.exe` | Windows 10/11 x64 + WebView2 Runtime | 日常桌面使用：向导配置、单次 UAC 启用、托盘快捷操作与 14 日趋势观测 |
| **桌面便携版** | `veyrix-desktop-portable-x64.zip` | Windows 10/11 x64 + WebView2 Runtime | 解压即用（保留同目录 `payload\` 后运行 `veyrix-desktop.exe`） |
| **纯核心版（CLI + 服务）** | `veyrix-v<版本>-x86_64-pc-windows-msvc.zip` / `.exe` | **无任何外部依赖** | 极简部署、无 GUI 服务器/远程主机、脚本化运维与无人值守主机 |

---

## 快速开始

### 方式一：桌面客户端

1. 前往 [GitHub Releases](https://github.com/yuwen773/veyrix/releases) 下载 `Veyrix_<版本>_x64-setup.exe`（或便携版 ZIP），建议按 `SHA256SUMS.txt` 核验哈希。
2. 提前在 Windows 中连接一次目标校园 Wi-Fi（确保配置已保存且对所有用户可用）。
3. 打开 Veyrix 桌面端，在首次启用向导中选择校园 Wi-Fi、填写校园网账号密码并批准**一次 UAC 授权**，后台 Windows 服务即自动安装并进入静默守护。
4. 如需在「已连接 Wi-Fi 但外网彻底黑洞」时启用受控断开重连，可在设置页开启 **「允许主动断线恢复」**。

### 方式二：纯核心 CLI 与后台服务

```powershell
# 1. 只读诊断（普通终端即可，不修改网络、不加载凭据）
& ".\veyrix.exe" diagnose

# 2. 管理员终端：交互式配置主校园 Wi-Fi、拉回策略、礼让名单与账号密码
& ".\veyrix.exe" setup

# 3. 管理员终端：安装并启动 Windows 服务 Veyrix
& ".\veyrix.exe" install

# 4. 管理员终端（可选，推荐）：开启严格准入下的主动断线兜底（3 次额度 / 120s 冷却）
& "C:\Program Files\Veyrix\veyrix.exe" config set --allow-active-disconnect true

# 5. 日常查看状态与日志（普通终端即可）
& "C:\Program Files\Veyrix\veyrix.exe" status
& "C:\Program Files\Veyrix\veyrix.exe" logs -n 50
```

---

## 架构与安全模型

### 1. 网络探测与自愈状态机

- **物理网卡硬绑定与三级 DNS**：
  - Tier 1：绑定物理网卡 UDP:53（每台网卡 DNS 最多 450ms，公网 UDP 全败后退避 30s）；
  - Tier 2：受限时系统解析（最多 450ms，严格剔除 Fake-IP、环回、链路本地与组播地址）；
  - Tier 3：绑定物理网卡跨厂商 HTTPS DoH（AliDNS `223.5.5.5/resolve` 与 Cloudflare `1.1.1.1/dns-query`，严格 SChannel 域名证书校验）。
  - 校园 `*.csust.edu.cn` 使用 Wi-Fi 下发的校园 DNS。先绑定 Wi-Fi 查询，失败后通过默认路由查询同一批服务器。默认路由回退成功后在同次连接中短期优先使用它。两条路径合计最多用 900ms，均失败时记录各自结果，并可复用本次 Wi-Fi 连接已解析的校园 IP。门户 TCP/TLS 仍绑定 Wi-Fi 并校验证书。
  - 守护进程在私有目录保存同一网卡和 Wi-Fi 配置下最近验证的最多三个门户地址。新地址须由校园 DNS 解析并通过 TLS 和门户状态检查。两条 DNS 路径均失败时，可尝试最近七天验证过的地址。历史地址再次通过 TLS 和门户状态检查后更新验证时间。重连或重启后，网卡暂未提供 DNS 列表时也可使用同一 Wi-Fi 配置的历史记录。
  - 门户日志按顺序记录地址来源、网关重定向和 AC/MAC 校验结果、802 配置检查、提交结果以及直连外网复核。认证诊断只记录这些分类和值是否有效，便于从自然掉认证的日志区分门户连通、门户接受与外网恢复。
  - 门户确认需要登录、且原网关探测的公网域名解析失败时，依次对 `1.1.1.1` 和 `223.5.5.5` 发起绑定 Wi-Fi 的无凭据 HTTP 探测，每次最多 1 秒。仅使用当前探测返回的、指向受信校园门户且含有效 AC/MAC 的重定向。TLS 校验、配置校验和写前闸门随后照常执行。
  - DNS 缓存有效期 120s（切网或触发主动断线后立即清空），外网探测单次总预算 3s（无域名 IP 存活探针 2s）。
- **六态连通性分类与主动断线准入**：

| `ConnectivityKind` | 判定条件 | 是否允许触发主动断线 |
| --- | --- | :---: |
| `Online` | 任一 HTTPS `robots.txt` 正文校验通过 | 否 |
| `DnsFailure` | 全部探针 DNS 失败，但至少一个无域名公网 IP（`223.5.5.5` / `1.1.1.1`）有响应 | **绝不** |
| `HttpOrTlsFailure` | DNS 成功，但失败来自 TLS 校验、HTTP 状态码、门户劫持或正文不匹配 | **绝不** |
| `TransportUnreachable` | 全部探针均确认 TCP 连接超时或不可达 | 满足独立准入时 |
| `MixedFailure` | 部分探针 DNS 失败、部分非 DNS 失败 | 仅非 DNS 项全为 TCP 不可达且满足独立准入时 |
| `ConnectivityUnknown` | 全部探针 DNS 失败且无域名公网 IP 也未响应 | 仅满足独立准入时 |

> **主动断线独立准入（须全部满足并连续持续 30 秒且至少 3 轮）**：① Wi-Fi `Ready` 且外网不在线；② 无 DNS 成功后的 HTTP/TLS 响应；③ `223.5.5.5` 与 `1.1.1.1` 双公网 IP **TCP 均确认不可达**；④ 门户侧明确报告 `LoggedIn`（已认证数据面黑洞）或门户自身同样 TCP 不可达。单次故障最多 3 次、冷却 120 秒，持续在线 60 秒后重置额度。

### 2. 存储、权限与进程隔离

| 路径 / 对象 | 用途 | 权限边界 |
| --- | --- | --- |
| `C:\ProgramData\Veyrix\private\` | `config.toml`、`credentials.dpapi`、`guard_state.json`、`history.db`、`install-journal.json` | 仅 `SYSTEM` 与 `Administrators` 完全控制（受保护 DACL + 重解析点/所有者/链接数校验） |
| `C:\ProgramData\Veyrix\`、`logs\` | `status.json`（只读状态快照）、`guardian.lock`、14 天滚动日志 | `SYSTEM`/`Administrators` 完全控制，`Users` 只读与执行 |
| `C:\Program Files\Veyrix\` | `veyrix.exe` 服务与 CLI 可执行文件 | `SYSTEM`/`Administrators` 完全控制，`Users` 只读与执行 |
| `Global\Veyrix.Guardian.Mutex` / `Install.Mutex` | 跨 Session 0 守护者与安装维护租约 | 显式 SDDL `D:P(A;;GA;;;SY)(A;;GA;;;BA)` |
| `Veyrix.History.v1` / `Veyrix.Reconnect.v1` | 桌面端只读历史查询与受控重连命名管道 | 服务端校验客户端身份与受控协议白名单，绝不暴露凭据 |

桌面端提权由编译期 SHA-256 绑定核心载荷的 `veyrix-bootstrap.exe` 完成，CI 强制通过 `dumpbin /loadconfig` 校验 System32 静态依赖加载标志，详见 [桌面提权设计](docs/DESKTOP_PRIVILEGE_DESIGN.md)。

---

## CLI 命令参考

### 日常查看与诊断（普通用户）

| 命令 | 说明 |
| --- | --- |
| `veyrix status [--json]` | 查看服务运行状态、Wi-Fi 链路、外网直连分类、生效策略摘要与上次恢复耗时 |
| `veyrix diagnose [--profile <名>] [--json] [--export <路径>]` | 只读网络与门户前置诊断；`--export` 按严格字段白名单导出脱敏 JSON（不含凭据、日志原文、IP/MAC、SSID） |
| `veyrix wifi [--json]` | 列出本机已保存的 Wi-Fi 配置 |
| `veyrix logs [-n <行数>] [--json]` | 查看最近滚动日志（默认 50 行） |

### 安装、配置与运维控制（管理员终端）

| 命令 | 说明 |
| --- | --- |
| `veyrix setup` | 交互式配置主 Wi-Fi、拉回策略、礼让名单与加密凭据（不回显，绝不清除既有安全暂停） |
| `veyrix install [--allow-coexist]` | 原子安装/覆盖升级并启动服务（停服前自动采集完整 SCM 快照并备份旧二进制，失败自动回滚） |
| `veyrix uninstall [--purge]` | 停止并移除服务；默认保留配置与历史，`--purge` 经固定路径、所有者与目录树校验后彻底清除数据目录 |
| `veyrix config show [--json]` | 读取磁盘配置真值与凭据存在性（绝不解密或打印凭据），并对比服务运行中快照 |
| `veyrix config set [策略选项] [--json]` | 局部原子更新非凭据策略（如 `--allow-active-disconnect true`、`--reclaim-other-profiles`、`--keep-awake-on-ac`） |
| `veyrix reconnect` | 手动触发一次受控重连（有活动守护时经委托等待实际执行回执，不消耗无人值守断线额度） |
| `veyrix pause` / `veyrix resume` | 暂停 / 恢复自动守护（后台服务继续运行） |
| `veyrix unblock` | 人工排查后显式解除认证安全暂停（状态文件损坏时拒绝自动解除） |
| `veyrix run` | 前台调试运行自愈循环（与后台服务共享机器级互斥租约） |

<details>
<summary>从旧版 <code>AutoNetGuard</code> 迁移与应急回退说明</summary>

若本机曾部署早期过渡版 `AutoNetGuard`，可按以下受控顺序切换（操作前确保两边停写）：

```powershell
# 正向切换至 Veyrix
Stop-Service AutoNetGuard
Set-Service AutoNetGuard -StartupType Disabled
& ".\veyrix.exe" migrate-state
& ".\veyrix.exe" setup
& ".\veyrix.exe" install

# 应急回退至 AutoNetGuard（同步保守安全状态）
Stop-Service Veyrix
Set-Service Veyrix -StartupType Disabled
& ".\veyrix.exe" migrate-state --to-legacy
Set-Service AutoNetGuard -StartupType Automatic
Start-Service AutoNetGuard
```

</details>

---

## 从源码构建

工具链版本由 [rust-toolchain.toml](rust-toolchain.toml) 唯一锁定（当前 `1.100.0`），依赖由 `Cargo.lock` 锁定。

### 核心服务与 CLI（MSVC 官方发行目标）

需要 Windows 10/11 x64、Visual Studio C++ Build Tools 与 Windows SDK `rc.exe`（可放在 `PATH` 或通过环境变量 `RC` 指定）：

```powershell
cargo fmt --all --check
cargo test --locked
cargo clippy --all-targets --locked -- -D warnings

# 双独立目录 Release 构建并校验原始 SHA-256 逐字节一致（/Brepro）
cargo build --release --target x86_64-pc-windows-msvc --locked --target-dir target/release-a
cargo build --release --target x86_64-pc-windows-msvc --locked --target-dir target/release-b
Get-FileHash target/release-a/x86_64-pc-windows-msvc/release/veyrix.exe,target/release-b/x86_64-pc-windows-msvc/release/veyrix.exe
```

### 桌面端验证与打包（MSVC + Node.js 22）

```powershell
npm ci --prefix desktop
npm run --prefix desktop verify
cargo test -p veyrix-desktop --locked --features trusted-bootstrap
cargo clippy -p veyrix-desktop --locked --features trusted-bootstrap --all-targets -- -D warnings

# 传入已校验的 MSVC 核心产物，构建 NSIS 安装包与桌面便携 ZIP
./desktop/scripts/package-release.ps1 `
  -CorePath target/release-a/x86_64-pc-windows-msvc/release/veyrix.exe `
  -OutputDirectory dist
```

GNU 工具链（`x86_64-pc-windows-gnu` + WinLibs `windres`）同时在 CI 中并行验证，详见 [docs/RELEASE_SPEC.md](docs/RELEASE_SPEC.md)。

---

## 文档索引

| 文档 | 内容说明 |
| --- | --- |
| [docs/RELEASE_SPEC.md](docs/RELEASE_SPEC.md) | 统一构建、三轨 CI 门禁、双构建哈希一致性与 GitHub Release 发行规范 |
| [docs/ROADMAP.md](docs/ROADMAP.md) | `v0.1.x` 至 `v1.0` 演进路线图、Non-Goals 与架构红线 |
| [docs/DESKTOP_PRIVILEGE_DESIGN.md](docs/DESKTOP_PRIVILEGE_DESIGN.md) | 桌面端最小权限边界、`veyrix-bootstrap` 引导与提权通道设计 |
| [docs/RECOVERY_HISTORY_CONTRACT.md](docs/RECOVERY_HISTORY_CONTRACT.md) | 14 日 SQLite 恢复历史模型与只读命名管道协议契约 |
| [docs/V0.4_VALIDATION.md](docs/V0.4_VALIDATION.md) | `v0.4.0-rc.1` 验证矩阵、实机联调证据与待验收清单 |
| [docs/PLUGIN_PLATFORM_V1.md](docs/PLUGIN_PLATFORM_V1.md) | 插件平台当前架构、实施状态与剩余生产门槛 |
| [docs/PLUGIN_DECOUPLING_PLAN.md](docs/PLUGIN_DECOUPLING_PLAN.md) | 插件与宿主分仓、官方发行位置和执行门禁 |
| [docs/PLUGIN_MARKET_PROTOCOL.md](docs/PLUGIN_MARKET_PROTOCOL.md) | 签名目录、缓存、下载和停用协议 |
| [docs/PLUGIN_MIGRATION_RUNBOOK.md](docs/PLUGIN_MIGRATION_RUNBOOK.md) | 旧流量服务和数据库族迁移、验收与回退步骤 |
| [docs/PLUGIN_RELEASE_RUNBOOK.md](docs/PLUGIN_RELEASE_RUNBOOK.md) | 官方插件候选包、真实验签、Release 和目录发布门禁 |
| [docs/PLUGIN_RUNTIME_ARCHITECTURE.md](docs/PLUGIN_RUNTIME_ARCHITECTURE.md) | 插件运行时隔离证据和待验收矩阵 |
| [docs/releases/v0.4.0-rc.3.md](docs/releases/v0.4.0-rc.3.md) | `v0.4.0-rc.3` 候选预发布说明 |
| [docs/releases/v0.4.0-rc.2.md](docs/releases/v0.4.0-rc.2.md) | `v0.4.0-rc.2` 候选预发布说明 |
| [docs/BRAND.md](docs/BRAND.md) | Veyrix 品牌视觉规范与色板定义（`assets/brand/`） |

---

## 许可证

本项目代码基于 [MIT License](LICENSE) 开源（`Copyright (c) 2026 yuwen`）。
