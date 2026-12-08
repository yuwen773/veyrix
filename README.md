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
- 网卡级硬绑定（`IP_UNICAST_IF` + `bind` + 三级 DNS 含跨厂商 DoH `223.5.5.5` / `1.1.1.1`），绕过 Mihomo、nekotun 等 TUN 代理干扰。
- 自动拉回主校园 SSID，支持 `ignore_profiles` 礼让手机热点等外部网络。
- 密码仅以 Windows DPAPI（`LocalMachine`）密文存于受限目录，绝不写入日志或状态文件。
- 本文件是**权威使用说明**。当前阶段状态、验证证据与未完成项见 [HANDOFF.md](HANDOFF.md)，品牌视觉规范见 [docs/BRAND.md](docs/BRAND.md)。

---

## 桌面应用

桌面端需要 Windows x64 和 Microsoft Edge WebView2 Runtime。安装包使用当前用户安装模式，便携版解压后运行 `veyrix-desktop.exe`。首次启用时选择已保存且对所有用户可用的校园 Wi-Fi，填写校园网账号密码后批准系统授权。关闭窗口后可以从托盘再次打开。后台服务使用独立的原生核心并由 Windows 服务管理器启动。

在 MSVC 开发环境中运行 `npm ci --prefix desktop` 与 `npm run --prefix desktop verify` 可验证前端。使用 `desktop/scripts/package-release.ps1` 并传入已校验的 MSVC 核心产物，可构建当前用户 NSIS 安装包和便携 ZIP。候选验证与隔离实机验收记录见 [v0.4 实施验证](docs/V0.4_VALIDATION.md)。

## 1. 运行要求

| 项目 | 要求 |
| --- | --- |
| 系统 | Windows 10 / 11 x64 |
| 权限 | `setup`、`install`、`uninstall`、`migrate-state`、`reconnect`、`pause`、`resume`、`unblock`、`run` 需要管理员终端；`status`、`diagnose`、`wifi`、`logs` 普通用户即可 |
| 依赖 | 无。服务只使用 Windows 原生 API |
| 源码构建 | Rust 1.100.0；Windows GNU 工具链 + WinLibs `windres`（见第 9 节） |

---

## 2. 快速开始

```powershell
# 1. 先在 Windows 中连接一次校园 Wi-Fi，确保配置已保存
# 2. 管理员终端：交互式选择主校园 Wi-Fi、拉回策略、礼让名单与账号密码
& ".\veyrix.exe" setup

# 3. 管理员终端：安装并启动服务 Veyrix
& ".\veyrix.exe" install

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
| `migrate-state --to-legacy` | 两边停写后将安全状态回写 AutoNetGuard，校验兼容格式和回读，并保留暂停 | 是 |
| `run` | 前台运行自愈循环（调试用，与后台服务互斥） | 是 |
| `status [--json]` | 服务状态、旧服务冲突提示、连通性分类、非敏感生效策略摘要与上次恢复耗时（`--json` 为 `0.2-experimental` 实验性格式） | 否 |
| `diagnose [--profile <名称>] [--json] [--export <路径>]` | 只读诊断：Wi-Fi 链路、绑定网卡外网探测、门户前置检查；`--export` 按严格结构化字段白名单导出脱敏 JSON（不含凭据、日志原文、IP/MAC、SSID） | 否 |
| `wifi [--json]` | 列出本机已保存的 Wi-Fi 配置 | 否 |
| `logs -n <行数> [--json]` | 查看最近日志（默认 50 行） | 否 |
| `config show [--json]` | 读取私有磁盘配置真值与凭据存在性（绝不解密或打印凭据），并对比运行中状态快照 | 是 |
| `config set [策略选项] [--json]` | 局部原子更新非凭据策略（拉回、主动断线、交流防休眠、礼让名单、主 Wi-Fi；未传入项保留原值，**绝不清除**安全暂停） | 是 |
| `pause` / `resume` | 暂停 / 恢复自动恢复，当前守卫事务结束后生效 | 是 |
| `unblock` | 显式解除安全认证暂停（状态文件损坏时拒绝自动解除，需人工排查） | 是 |
| `reconnect` | 手动触发一次主校园 Wi-Fi 连接/拉回（有同目录守护者时等待动作回执，无守护者时持独占租约执行） | 是 |

> `service` 是供 Windows SCM 调用的隐藏入口，请勿手动执行。

---

## 4. 安全模型

- **凭据加密**：经 DPAPI `CRYPTPROTECT_LOCAL_MACHINE` 加密写入 `private\credentials.dpapi`；应用层明文凭据、编码后的登录查询和请求缓冲区使用 `zeroize` 清理。`Credentials` 的调试输出与门户认证摘要不包含账号或密码，关闭控制台回显失败时取消密码输入。
- **私有存储**。建立目录时设置受保护的 DACL，读写前检查路径组件、对象类型、所有者和权限。安装目录、现有 EXE 及备份同样校验。Guard 持有数据目录句柄期间阻止普通的目录替换。
- **认证写前记录**。DNS、TCP 和 TLS 完成后，先持久化在途标记和本次额度，再复核旧版冲突，随即发出请求。写前失败会阻止请求。进程在保存结果前退出时，重启根据在途标记进入安全暂停，管理员核验后可执行 `unblock`。
- **认证状态事务**。`setup` 只保存配置和凭据。守护轮次和 `unblock` 共用文件锁，显式解除以新的代际生效，保留断线额度和冷却。已初始化的守卫状态缺失或损坏时，须恢复可信备份并核对，删除状态文件无法解除暂停。
- **迁移**。两个写入端停写后迁移，未知分叉历史的额度保守累加。导入标记与安全状态原子保存，已经处理的旧快照在解除暂停后不会重新导入。应急回退流程见第 8.3 节。
- **删除范围**。Release 固定使用 `C:\ProgramData\Veyrix`。`uninstall --purge` 需确认 SCM 服务已停止或确实不存在、持有守护排他权，并校验固定路径、所有者、ACL 和目录树。

默认 ACL：

| 对象 | 权限 |
| --- | --- |
| `C:\ProgramData\Veyrix\private`（及内部既有文件） | 仅 `SYSTEM` 与 `Administrators` 完全控制（目录 DACL 受保护，子文件权限受限） |
| `C:\ProgramData\Veyrix\`、`logs\` | `SYSTEM`/`Administrators` 完全控制，`Users` 只读与执行 |
| `C:\Program Files\Veyrix\` | `SYSTEM`/`Administrators` 完全控制，`Users` 只读与执行 |
| `Global\Veyrix.Guardian.Mutex` / `Global\Veyrix.Install.Mutex` | 仅 `SYSTEM` 与 `Administrators` 完全控制（`D:P(A;;GA;;;SY)(A;;GA;;;BA)`） |

---

## 5. 网络探测与恢复策略

### 5.1 绑定物理网卡与三级 DNS

所有 TCP/TLS/HTTP 流量均经 `IP_UNICAST_IF` + `bind` 硬绑定目标物理 Wi-Fi 网卡，避开 TUN / 系统代理。

| 级别 | 方式 | 说明 |
| --- | --- | --- |
| Tier 1 | 绑定网卡 UDP:53 | 每个网卡 DNS 最多 450ms（最多前两个）。公网查询的 UDP 全部失败后退避 30 秒 |
| Tier 2 | 系统解析 | 等待最多 450ms，最多四个系统解析同时在途。剔除 Fake-IP、环回、链路本地、广播与组播地址 |
| Tier 3 | 绑定网卡跨厂商 HTTPS DoH | 总预算最多 1 秒，按剩余端点分配。AliDNS 使用固定 IP 的 `/resolve`。Cloudflare 使用固定 IP 和 `cloudflare-dns.com/dns-query`，TLS 核验服务名。详情见 [Cloudflare JSON 接口](https://developers.cloudflare.com/1.1.1.1/encryption/dns-over-https/make-api-requests/dns-json/) |

校园 `csust.edu.cn` 及其子域只使用目标 Wi-Fi 提供的 DNS，并且不受公网 UDP 退避影响（外网 DNS 失败时仍独立检测校园门户状态；同一 Wi-Fi 关联上校园 DNS 短时超时时可复用本关联已解析的校园 IP 继续直连校验 TLS 证书）。TCP、TLS 和 HTTP 读写按绝对截止时间重新计算剩余时间。

### 5.2 连通性分类与主动断线独立准入

探针结果细分为 6 类 `ConnectivityKind`，在避免纯 DNS 故障或 HTTP/TLS 错误误断线的同时，防止真实黑洞因公网 DNS 缓存过期而卡死：

| 分类 | 触发条件 | 是否允许触发主动断线 |
| --- | --- | :---: |
| `Online` | 任一 HTTPS `robots.txt` 校验通过 | 否 |
| `DnsFailure` | 全部探针 DNS 失败，且至少一个无域名公网 IP（`223.5.5.5` / `1.1.1.1`）有响应 | **绝不** |
| `ConnectivityUnknown` | 全部探针 DNS 失败，且无域名公网 IP 也未响应 | **仅满足下方双 IP + 门户黑洞独立准入时** |
| `MixedFailure` | 部分探针 DNS 失败、部分非 DNS 失败（若非 DNS 项出现 TLS/HTTP 响应则绝不断线） | **仅非 DNS 项全为 TCP 不可达且满足下方独立准入时** |
| `HttpOrTlsFailure` | DNS 已解析成功，但失败来自 TLS 校验、HTTP 状态码、门户劫持或正文不匹配 | **绝不** |
| `TransportUnreachable` | 全部探针实际尝试 TCP 连接且均确认连接超时或目的地不可达 | **需满足下方独立准入条件** |

**主动断线独立准入条件**（必须同时满足才开始累计 30s + 3 轮假死窗口）：
1. Wi-Fi 已就绪（`Ready`）且外网不在线；
2. 外网探测未出现 DNS 成功后的 HTTP/TLS 响应（`TransportUnreachable`，或黑洞期间外网 DNS 缓存过期退化出的 `MixedFailure` / `ConnectivityUnknown`）；
3. 无域名双公网 IP 存活探针（`223.5.5.5` 与 `1.1.1.1`）**TCP 均确认不可达**；
4. 具备门户侧独立黑洞佐证：门户明确报告 `LoggedIn`（已认证但外网数据面全黑洞）**或**门户自身同样有明确的 TCP 不可达结果。

### 5.3 常规自愈参数

- 15s 快重试窗口，之后指数退避（10s 起，封顶 60s）。
- 已落盘的未知提交结果会在 +2s、+6s 只读复检，冷却 60s 后需要门户明确仍未登录才能重试。单次断网最多提交 3 次，包含门户暂时错误响应。
- 明确凭据/VLAN/交互/协议错误：立即持久暂停，等待人工核查后 `veyrix unblock`。
- 主动断线默认关闭，重复运行 `setup` 保留已有开关。启用后须连续满足独立准入条件至少 30 秒、3 轮，额度先落盘，WLAN 调用前再校验目标与 IPv4 状态。断线最多 3 次，冷却 120 秒。持续在线 60 秒后重置断线额度和未暂停的提交额度。

---

## 6. 守护者互斥与竞争边界

- 服务、前台和一次性重连共用机器级守护租约与数据目录锁。安装或卸载持有维护租约，新的 SCM 服务通过授权启动参数接续同一个守护租约。安装事务未提交时服务暂停恢复动作。
- 同目录的守护进程就绪后注册重连接收会话。CLI 发送带会话和到期时间的请求，收到 WLAN 调用结果后才报告是否发起了连接。CLI 等待回执最多 15 秒，超时表示结果未确认。过期请求或已退出会话的请求会被丢弃。
- 旧版冲突检查涵盖已知 `AutoNet`、`AutoNetGuard` 服务及已知可执行文件名。操作前再次检查。旧版程序不共享新版租约，切换须禁用旧服务并确认旧前台进程退出，包括重命名的旧程序。

---

## 7. 数据目录与日志

| 路径 | 内容 |
| --- | --- |
| `private\config.toml` | 主 Wi-Fi、拉回策略、礼让名单、门户地址 |
| `private\credentials.dpapi` | DPAPI 加密凭据 |
| `private\guard_state.json` | 安全暂停、在途标记、提交和断线额度及冷却、解除和迁移记录 |
| `private\reconnect.req`、`private\reconnect.reply` | 按守护会话和请求标识关联的委托与回执 |
| `private\install-journal.json` | 安装快照和恢复阶段，提交或成功回滚后删除 |
| `guardian.lock` | 守护者目录独占锁（存在不代表正在运行） |
| `status.json` | 普通用户只读状态快照（不含凭据） |
| `logs\veyrix-YYYY-MM-DD.log` | 按日滚动日志（保留 14 天；启动时 + 运行期每 6 小时清理） |

---

### 恢复历史

Windows 服务将恢复过程与结构化步骤写入私有的 SQLite 数据库。数据库与日志均由后台服务维护。恢复历史保留最近 14 个本地自然日，界面查询走独立的本机只读通道。普通卸载保留历史，`uninstall --purge` 在既有固定路径和权限校验通过后删除历史文件。参阅 [恢复历史契约](docs/RECOVERY_HISTORY_CONTRACT.md)。

## 8. 安装、升级、回滚与从 AutoNetGuard 切换

### 8.1 完整快照与回滚

- 安装前验证配置，采集服务状态、启动类型、原始命令行、依赖、描述和失败动作。保护并同步旧二进制备份，停服前写入安装事务日志。
- 安装使用同目录原子替换。后续安装先恢复未完成的事务，再开始新事务。恢复关键文件或服务配置失败时保留日志和备份，原服务不会在恢复失败后被重新启动。
- `install --allow-coexist` 留下手动启动且已停止的服务。正常安装以 SCM 报告配置、守卫状态和接收会话均已加载为就绪条件。

### 8.2 从过渡版 `AutoNetGuard` 受控切换（需先完成离线预检与独立批准）

```powershell
# 1. 停止并禁用旧服务，确认旧前台进程均已退出
Stop-Service AutoNetGuard
Set-Service AutoNetGuard -StartupType Disabled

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
Set-Service Veyrix -StartupType Disabled
Set-Service AutoNetGuard -StartupType Disabled

# 两边停写后，备存原状态、回写并核验。
& ".\target\release\veyrix.exe" migrate-state --to-legacy
# 仅在迁移成功并核验暂停和额度后，按批准的回退步骤启动旧版。
Set-Service AutoNetGuard -StartupType Automatic
Start-Service AutoNetGuard
```

反向迁移支持已知的旧版四字段状态格式。如果旧状态不存在、格式不同或回读失败，保留已取得的证据并维持两边停写。再次切换到 Veyrix 前重新停用旧版并完成正向迁移。

---

## 9. 构建与测试

工具链版本由 `rust-toolchain.toml` 固定。R0-D 离线复现使用 `x86_64-pc-windows-gnu`、WinLibs UCRT POSIX SEH r2 的 GCC 16.1.0 和 GNU ld/windres 2.46.0.20260210。将对应编译器和资源工具放在 PATH，提前缓存该工具链与 `Cargo.lock` 中的依赖。若使用本机已缓存的 stable 别名，先核对 `rustc -Vv` 为 `1.100.0 (0ef1bc386)` 和相同目标。

```powershell
cargo fmt --check
cargo test --locked --offline
cargo clippy --all-targets --locked --offline -- -D warnings
cargo build --release --locked --offline --target-dir target/release-a
cargo build --release --locked --offline --target-dir target/release-b
Get-FileHash target/release-a/release/veyrix.exe,target/release-b/release/veyrix.exe
```

核对两份原始 SHA-256。GNU 链接禁用 PE 时间戳注入，Windows 版本资源仍从 `Cargo.toml` 生成。最新离线证据和独立复审范围见 [R0-D 交接](docs/R0-D.md)。

---

## 10. 许可证与品牌资产

- 代码遵循 [MIT License](LICENSE)（`Copyright (c) 2026 yuwen`）。
- 品牌视觉资产位于 `assets/brand/`，遵循 [docs/BRAND.md](docs/BRAND.md) 与 [docs/brand-colors.json](docs/brand-colors.json)。
