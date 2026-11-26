<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/brand/svg/lockup-horizontal-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="assets/brand/svg/lockup-horizontal.svg">
    <img alt="Veyrix" src="assets/brand/svg/lockup-horizontal.svg" width="320">
  </picture>
</p>

<p align="center"><strong>Quietly resilient.</strong> · 无声守护，自然恢复。</p>

---

# Veyrix（极简原生 Rust 版）

只解决一件事：**Windows 校园网后台自愈重连**——开机无人值守、断网自动拉回主校园 Wi-Fi、Dr.COM 认证失效自动重新登录。

- 单一原生可执行文件 `veyrix.exe`（内嵌品牌图标与版本信息），零 .NET / PowerShell 7 / Node / WebView2 / GUI 依赖。
- 网卡级硬绑定（`IP_UNICAST_IF` + `bind` + 三级 DNS 含跨厂商 DoH `223.5.5.5` / `1.12.12.12`），绕过 Mihomo、nekotun 等 TUN 代理干扰。
- 自动拉回主校园 SSID，支持 `ignore_profiles` 礼让手机热点等外部网络。
- 密码仅以 Windows DPAPI（`LocalMachine`）密文存于受限目录，绝不写入日志或状态文件。
- 本文件是**权威使用说明**。当前阶段状态、验证证据与未完成项见 [HANDOFF.md](HANDOFF.md)，品牌视觉规范见 [docs/BRAND.md](docs/BRAND.md)。

---

## 1. 运行要求

| 项目 | 要求 |
| --- | --- |
| 系统 | Windows 10 / 11 x64 |
| 权限 | `setup`、`install`、`uninstall`、`migrate-state`、`reconnect`、`pause`、`resume`、`unblock`、`run` 需要管理员终端；`status`、`diagnose`、`wifi`、`logs` 普通用户即可 |
| 依赖 | 无。服务只使用 Windows 原生 API |
| 源码构建 | Rust stable；本机使用 GNU 工具链 + WinLibs `windres`（见第 9 节） |

---

## 2. 快速开始

```powershell
# 1. 先在 Windows 中连接一次校园 Wi-Fi，确保配置已保存
# 2. 管理员终端：交互式选择主校园 Wi-Fi、拉回策略、礼让名单与账号密码
& "C:\Program Files\Veyrix\veyrix.exe" setup

# 3. 管理员终端：安装并启动服务 Veyrix
& "C:\Program Files\Veyrix\veyrix.exe" install

# 4. 日常查看（普通终端即可）
& "C:\Program Files\Veyrix\veyrix.exe" status
& "C:\Program Files\Veyrix\veyrix.exe" logs -n 50
```

首次部署前可先运行只读诊断（不修改网络、不加载或发送凭据）：

```powershell
& "C:\Program Files\Veyrix\veyrix.exe" diagnose
```

---

## 3. 命令参考

| 命令 | 用途 | 管理员 |
| --- | --- | :---: |
| `setup` | 交互式配置主 Wi-Fi、自动拉回、礼让名单与账号密码（不回显；**绝不清除**已有认证安全暂停或损坏状态） | 是 |
| `install` | 安装/覆盖升级并启动服务 `Veyrix`；覆盖前自动采集完整 SCM 快照并备份旧二进制 | 是 |
| `install --allow-coexist` | 仅当旧版 `AutoNet` 或 `AutoNetGuard` 存在冲突时使用：只装文件、设为手动启动且不主动启动（不绕过运行时互斥） | 是 |
| `uninstall` | 停止并删除服务 `Veyrix`；默认保留配置、凭据与日志 | 是 |
| `uninstall --purge` | 同时删除数据目录（受固定目标/递归无重解析点/所有者三道校验） | 是 |
| `migrate-state` | 将过渡版 `AutoNetGuard` 的安全暂停、待决提交与断线额度保守迁移至 `Veyrix` | 是 |
| `run` | 前台运行自愈循环（调试用，与后台服务互斥） | 是 |
| `status` | 服务状态、旧服务冲突提示、连通性分类与上次恢复耗时 | 否 |
| `diagnose [--profile <名称>]` | 只读诊断：Wi-Fi 链路、绑定网卡外网探测、门户前置检查 | 否 |
| `wifi` | 列出本机已保存的 Wi-Fi 配置 | 否 |
| `logs -n <行数>` | 查看最近日志（默认 50 行） | 否 |
| `pause` / `resume` | 暂停 / 恢复自动恢复（2 秒内生效） | 是 |
| `unblock` | 显式解除安全认证暂停（状态文件损坏时拒绝自动解除，需人工排查） | 是 |
| `reconnect` | 手动触发一次主校园 Wi-Fi 连接/拉回（服务运行时委托守护者统一执行，未运行时持独占租约执行） | 是 |

> `service` 是供 Windows SCM 调用的隐藏入口，请勿手动执行。

---

## 4. 安全模型

- **凭据加密**：经 DPAPI `CRYPTPROTECT_LOCAL_MACHINE` 加密写入 `private\credentials.dpapi`；进程内明文与登录 URL 均使用 `zeroize` 清零；`Credentials` 的 `Debug` 输出脱敏为 `***redacted***`。
- **写入前 ACL 闭环**：`setup` 询问密码前、`save_credentials` 落盘前、`install` 停服前均强制执行 `prepare_private_storage()`：创建目录 → 拒绝重解析点 → 收紧 ACL → **回读验证** DACL（含 `private\` 下所有既有文件）；任一步失败即拒绝写入。
- **凭据发送写前/写后持久化**：
  - 生产代码仅保留带写前闸门的 `login_with_pre_submit`（无回调版本仅限 `#[cfg(test)]`）。
  - 在全部只读预检通过、即将发送 `:802/login` 之前，先复核旧服务冲突并将 `submission_pending = true` 落盘；写盘失败则**零发包中止**并进入安全暂停。
  - 发送后再次持久化最终结果；若发送后落盘失败，进程内持续维持安全暂停阻断后续发包，且磁盘已保留写前待决证据，崩溃重启后强制先只读复检。
- **`setup` 与 `unblock` 职责分离**：`veyrix setup` 绝不清除、覆盖或重置 `guard_state.json`。如当前处于安全暂停或状态文件损坏，`setup` 保存配置后仅打印提醒，需由人工核查后显式执行 `veyrix unblock`。
- **保守状态迁移**：从过渡版 `AutoNetGuard` 迁移到 `Veyrix` 时，保守继承 `paused_reason`、`submission_pending`、`submission_attempts` 与 `disconnect_attempts`；旧状态损坏则按失败关闭写入安全暂停，绝不因品牌更名或新建目录而重置安全态。
- **删除与路径安全**：`VEYRIX_DATA_DIR` 仅在 **debug 构建**生效；release 固定使用 `C:\ProgramData\Veyrix`。`uninstall --purge` 仅接受该固定目录，递归校验无重解析点（上限 10,000 项）且所有者为 `SYSTEM` 或 `Administrators`。

默认 ACL：

| 对象 | 权限 |
| --- | --- |
| `C:\ProgramData\Veyrix\private`（及内部既有文件） | 仅 `SYSTEM` 与 `Administrators` 完全控制（不可继承） |
| `C:\ProgramData\Veyrix\`、`logs\` | `SYSTEM`/`Administrators` 完全控制，`Users` 只读与执行 |
| `C:\Program Files\Veyrix\` | `SYSTEM`/`Administrators` 完全控制，`Users` 只读与执行 |
| `Global\Veyrix.Guardian.Mutex` / `Global\Veyrix.Install.Mutex` | 仅 `SYSTEM` 与 `Administrators` 完全控制（`D:P(A;;GA;;;SY)(A;;GA;;;BA)`） |

---

## 5. 网络探测与恢复策略

### 5.1 绑定物理网卡与三级 DNS

所有 TCP/TLS/HTTP 流量均经 `IP_UNICAST_IF` + `bind` 硬绑定目标物理 Wi-Fi 网卡，避开 TUN / 系统代理。

| 级别 | 方式 | 说明 |
| --- | --- | --- |
| Tier 1 | 绑定网卡 UDP:53 | 每个网卡 DNS 450ms 超时（最多前两个）；全失败后进入 30s 退避 |
| Tier 2 | 系统解析 | 严格剔除 Fake-IP（`198.18.0.0/15`）、环回、链路本地、广播与组播地址 |
| Tier 3 | 绑定网卡跨厂商 HTTPS DoH | 依次尝试 `223.5.5.5`（AliDNS）与 `1.12.12.12`（DNSPod），均严格开启 SChannel IP-SAN 证书校验，绝不关闭 TLS 验证 |

### 5.2 连通性分类与主动断线独立准入

探针结果细分为 6 类 `ConnectivityKind`，杜绝将 DNS、混合异常或 HTTP/TLS 错误误判为物理链路假死：

| 分类 | 触发条件 | 是否允许触发主动断线 |
| --- | --- | :---: |
| `Online` | 任一 HTTPS `robots.txt` 校验通过 | 否 |
| `DnsFailure` | 全部探针 DNS 失败，且至少一个无域名公网 IP（`223.5.5.5` / `1.12.12.12`）有响应 | **绝不** |
| `ConnectivityUnknown` | 全部探针 DNS 失败，且全部无域名公网 IP 也未响应（缺少链路假死独立证据） | **绝不** |
| `MixedFailure` | 部分探针 DNS 失败、部分非 DNS 失败（混合异常，结论不充分） | **绝不** |
| `HttpOrTlsFailure` | DNS 已解析成功，但失败来自 TLS 校验、HTTP 状态码、门户劫持或正文不匹配 | **绝不** |
| `TransportUnreachable` | 全部探针越过 DNS 且均表现为超时或连接失败 | **需满足下方独立准入条件** |

**主动断线独立准入条件**（必须同时满足才开始累计 30s + 3 轮假死窗口）：
1. Wi-Fi 已就绪（`Ready`）且外网不在线；
2. `connectivity == TransportUnreachable`（无任何 DNS / TLS / HTTP 状态异常）；
3. 无域名双公网 IP 存活探针（`223.5.5.5` 与 `1.12.12.12`）**全部不可达**；
4. 具备门户侧独立黑洞佐证：门户明确报告 `LoggedIn`（已认证但外网数据面全黑洞）**或**门户自身同样因传输层超时/连接失败不可达。

### 5.3 常规自愈参数

- 15s 快重试窗口，之后指数退避（10s 起，封顶 60s）。
- 凭据提交结果未知：+2s、+6s 只读复检，60s 冷却后才允许受控重试，单次断网最多 3 次提交。
- 明确凭据/VLAN/交互/协议错误：立即持久暂停，等待人工核查后 `veyrix unblock`。
- 满足独立准入条件的持续假死：30s 且 3 轮后主动断线重连；上限 3 次，120s 冷却，持续在线 60s 后重置额度。

---

## 6. 守护者互斥与竞争边界

- **机器级双闸门**：`Global\Veyrix.Guardian.Mutex`（显式 `SY/BA` ACL，跨 Session 0 与用户会话，独立于数据目录）+ 数据目录 `guardian.lock` 独占锁，防止后台服务与前台 `veyrix run`（哪怕不同 debug 目录）并发。
- **单写者 `reconnect` 协调**：后台服务或前台守护运行时，`veyrix reconnect` 不会直接操作 Wi-Fi，而是写入受限 `private\reconnect.req` 委托守护者在 2 秒内统一执行；无守护者运行时持独占租约直接执行。
- **双旧服务全状态冲突检测**：同时监控旧版 C# `AutoNet` 与过渡版 Rust `AutoNetGuard`。任一旧服务处于 `Running`、SCM 过渡状态（`StartPending`/`StopPending`/`Paused` 等）、`AutoStart`/`BootStart`/`SystemStart` 或 SCM 查询失败，一律失败关闭拒绝操作。
- **操作前即时复核**：除 10 秒周期巡检外，在 `wifi.connect`（连接/拉回）、`wifi.disconnect`、`portal::login_with_pre_submit`（含发包前写前回调）及 `cmd_reconnect` 全部主动网络变更前均执行即时 SCM 复核。
- **已知 OS 级非原子竞争边界**：因旧版 `AutoNet` / `AutoNetGuard` 为独立进程且不共享 `Global\Veyrix.Guardian.Mutex`，若管理员在 Veyrix 刚通过操作前复核后的极短时间窗（微秒至毫秒级）内手动拉起旧服务，Windows 层面无法做到跨进程原子互斥。彻底消除竞争的方法是保持旧服务为 `Stopped + Manual/Disabled`。

---

## 7. 数据目录与日志

| 路径 | 内容 |
| --- | --- |
| `private\config.toml` | 主 Wi-Fi、拉回策略、礼让名单、门户地址 |
| `private\credentials.dpapi` | DPAPI 加密凭据 |
| `private\guard_state.json` | 安全暂停、待决提交、提交次数、断线额度 |
| `private\reconnect.req` | 管理员 `veyrix reconnect` 单写者委托请求（消费后即删） |
| `guardian.lock` | 守护者目录独占锁（存在不代表正在运行） |
| `status.json` | 普通用户只读状态快照（不含凭据） |
| `logs\veyrix-YYYY-MM-DD.log` | 按日滚动日志（保留 14 天；启动时 + 运行期每 6 小时清理） |

---

## 8. 安装、升级、回滚与从 AutoNetGuard 切换

### 8.1 完整快照与回滚

- 安装/升级获取全局安装锁 `Global\Veyrix.Install.Mutex`（防止并发 `install`）并拦截与前台 `veyrix run` 并发。
- 停服前先完成目录/ACL 准备、备份 `veyrix.exe.bak`，并采集完整 SCM 配置快照（原二进制、存在性、启动类型、原始命令行路径、依赖、显示名、描述、失败重启策略与运行态）。
- 任一步失败（含部分复制、配置修改、重启策略或启动超时）自动触发全量回滚：首次安装删除未完成服务与半截二进制；升级还原二进制、原启动类型与全部 SCM 配置及原运行态。若回滚自身某步失败，明确报告 **「部分回滚失败」** 及全部失败项。

### 8.2 从过渡版 `AutoNetGuard` 受控切换（需先完成离线预检与独立批准）

```powershell
# 1. 停止旧服务并设为 Manual（保留回退通道）
Stop-Service AutoNetGuard
Set-Service AutoNetGuard -StartupType Manual

# 2. 保守迁移停服后的最终安全状态并核验输出
& ".\target\release\veyrix.exe" migrate-state

# 3. 配置主 Wi-Fi 与账号密码（不会清除已迁移的安全暂停）
& ".\target\release\veyrix.exe" setup

# 4. 安装并启动 Veyrix 服务
& ".\target\release\veyrix.exe" install

# 5. 校验状态与私有目录 ACL
& "C:\Program Files\Veyrix\veyrix.exe" status
icacls "C:\ProgramData\Veyrix\private"
```

### 8.3 应急回退至 `AutoNetGuard`（须同步安全状态）

```powershell
Stop-Service Veyrix
Set-Service Veyrix -StartupType Manual

# 回退前务必核验 C:\ProgramData\Veyrix\private\guard_state.json：
# 若 Veyrix 运行期间产生了新的认证暂停、pending 或断线额度，
# 必须先人工同步到 C:\ProgramData\AutoNetGuard\private\guard_state.json，绝不丢失安全状态！
Get-Content "C:\ProgramData\Veyrix\private\guard_state.json"

Set-Service AutoNetGuard -StartupType Automatic
Start-Service AutoNetGuard
```

---

## 9. 构建与测试

本机（无 MSVC Build Tools）使用 GNU 工具链与 WinLibs `windres`，Rust 工具链位于 `D:\environment\rust`。`build.rs` 自动从 `Cargo.toml` 派生 `VERSIONINFO` 版本并嵌入 `assets/brand/icon.ico`。

```powershell
$env:RUSTUP_HOME = "D:\environment\rust\rustup"
$env:CARGO_HOME  = "D:\environment\rust\cargo"
$env:PATH        = "D:\environment\rust\cargo\bin;$env:PATH"

cd D:\Dev\active\autonet
cargo +stable-x86_64-pc-windows-gnu fmt --check
cargo +stable-x86_64-pc-windows-gnu test
cargo +stable-x86_64-pc-windows-gnu clippy --all-targets -- -D warnings
cargo +stable-x86_64-pc-windows-gnu build --release
```

---

## 10. 许可证与品牌资产

- 代码遵循 [MIT License](LICENSE)（`Copyright (c) 2026 yuwen`）。
- 品牌视觉资产位于 `assets/brand/`，遵循 [docs/BRAND.md](docs/BRAND.md) 与 [docs/brand-colors.json](docs/brand-colors.json)。
