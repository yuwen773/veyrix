# Veyrix R0-Final 交接与基线文档

> 日期：2026-11-26  
> 适用对象：后续接手的开发者 / AI Agent / 本机运维  
> 权威使用说明见 [README.md](README.md)，品牌视觉规范见 [docs/BRAND.md](docs/BRAND.md)。

---

## 1. 背景与核心决策

原项目 `d:\Work\code\auto-net`（C# / .NET 10 / Avalonia）长期迭代后膨胀至 5 万+ 行，偏离了唯一核心目标——**Windows 校园网自愈重连**。

本轮在 `D:\Dev\active\autonet` 完成了 **R0-Final 安全收口 + Veyrix 全栈品牌化 + 首次 Git 基线**，坚持：

1. **极简 Rust Service + CLI 闭环**：单一原生可执行文件 `veyrix.exe`，不引入 GUI / Tauri / React / WebView2 / .NET。
2. **一步到位全栈品牌化**：采用 `Veyrix-Brand-Assets-v1.0.zip` 原样品牌资产（107 个文件逐一通过 SHA-256 校验，未重绘），Crate/EXE/服务名/数据目录/安装目录统一为 **Veyrix**，MIT 许可。
3. **严格隔离现网切换**：在独立源码复审完成并由项目所有者单独批准 R1 之前，**不启停生产服务、不修改现网配置、不提交真实凭据、不执行真实断线测试**。

---

## 2. 基线指标与候选产物（2026-11-26 实测）

### 2.1 源码与构建基线

| 指标 | 数值 |
| --- | --- |
| 品牌 / 版本 / 许可 | **Veyrix** `0.1.0` / MIT License |
| Rust 源码规模 | 13 个 `.rs` 文件（`src/` 12 个 + `build.rs`），共 **9,623 行**（含 64 项单测） |
| 品牌资产 | 107 个原样文件（`assets/brand/`、`docs/BRAND.md`、`docs/brand-colors.json`），全部通过 `SHA256SUMS.txt` 校验 |
| 工具链 | `rustc 1.100.0 (0ef1bc386 2026-11-09)`（`stable-x86_64-pc-windows-gnu` + WinLibs `windres`） |
| 格式化与静态检查 | `cargo fmt --check` PASS；`cargo clippy --all-targets -- -D warnings` **0 警告** |
| 单元测试 | **64 / 64 通过**（0 FAIL） |
| 候选 Release 产物 | `target/release/veyrix.exe`：1,580,544 字节 = **1.51 MiB**（十进制 1.58 MB） |
| 候选 EXE SHA-256 | `24B3994E2B52EB27CB3A9333C8752D048341C52B7049535DAAF2959550BA6022` |
| 内嵌资源校验 | `ProductName=Veyrix`、`ProductVersion=0.1.0`、`FileVersion=0.1.0.0`（派生自 `Cargo.toml`）；内嵌图标 `32x32` 抽取通过 |

### 2.2 本机生产状态（全程未改动）

| 服务 | 当前状态 | 启动类型 | 说明 |
| --- | --- | --- | --- |
| `AutoNetGuard`（过渡版 Rust） | **Running** | **Automatic** | 仍运行原 1,496,064 字节旧构建；本轮未启停、未覆盖 |
| `AutoNet`（旧版 C#） | Stopped | Manual | 保留作回退对照 |
| `Veyrix`（新版候选） | 未安装 | — | 待独立复审与用户单独批准 R1 后受控切换 |

---

## 3. R0-Final 安全收口清单

| 阻塞项 | 修复要点 | 涉及文件 |
| --- | --- | --- |
| **OPEN-001 + OPEN-005**<br>DNS 混合失败与断线独立准入 | 细分为 6 类 `ConnectivityKind`（`Online` / `DnsFailure` / `ConnectivityUnknown` / `MixedFailure` / `HttpOrTlsFailure` / `TransportUnreachable`）；全 DNS 失败、混合失败及 DNS 成功后的 HTTP/TLS 异常一律绝不触发主动断线；主动断线引入独立准入条件（全外网传输不可达 + 跨厂商无域名 IP `223.5.5.5`/`1.12.12.12` 均不可达 + 门户已登录或门户同为传输不可达）；Tier 3 DoH 扩展为 `223.5.5.5` + `1.12.12.12` 双厂商严格 TLS 校验回退 | [net.rs](src/net.rs) · [probe.rs](src/probe.rs) · [portal.rs](src/portal.rs) · [policy.rs](src/policy.rs) · [service.rs](src/service.rs) |
| **OPEN-002**<br>写前/写后持久化、`setup` 边界与状态迁移 | 移除生产空回调 `login`（仅限 `#[cfg(test)]`）；`login_with_pre_submit` 发包前写盘 `submission_pending=true` 并复核旧服务，写盘失败零发包中止并进入安全暂停；发包后写盘失败持续内存阻断且保留磁盘待决证据；`setup` 绝不清除或重置 `guard_state.json`；新增 `AutoNetGuard` → `Veyrix` 保守安全状态迁移（`migrate-state` + `install`/`setup`/启动保护），旧状态损坏失败关闭 | [portal.rs](src/portal.rs) · [policy.rs](src/policy.rs) · [store.rs](src/store.rs) · [service.rs](src/service.rs) · [cli.rs](src/cli.rs) |
| **OPEN-003**<br>SCM 全量快照回滚与故障注入测试 | 停服前采集完整 SCM 快照（二进制、存在性、启动类型、原始命令行、依赖、显示名、描述、失败重启策略、运行态）；通过 `ScmOps` trait 覆盖 5 类故障注入单测（部分复制失败、启动超时、并发安装/前台冲突、首次安装中途异常、回滚自身失败显式报告“部分回滚失败”） | [scm.rs](src/scm.rs) |
| **OPEN-004**<br>机器级互斥 ACL、单写者 `reconnect` 与操作前复核 | 新增显式 `SY/BA` SDDL ACL 的全局互斥量 `Global\Veyrix.Guardian.Mutex` 与 `Global\Veyrix.Install.Mutex`（独立于数据目录，跨 Session 0）；`AutoNet` 与 `AutoNetGuard` 均纳入旧服务冲突检测（覆盖 `Running`、`Other` 过渡态、`AutoStart` 及查询失败）；全部 Wi-Fi/认证动作前即时复核；`cmd_reconnect` 在守护者运行时改写 `private\reconnect.req` 单写者委托 | [interlock.rs](src/interlock.rs) · [scm.rs](src/scm.rs) · [service.rs](src/service.rs) · [cli.rs](src/cli.rs) · [store.rs](src/store.rs) |

### 既有修复项复核留证（已存在并核验，无重复开发）

- **ACL 时序**：`cli.rs` `cmd_setup` 在询问密码前调用 `store.prepare_private_storage()`；`store.rs` `save_credentials` 落盘前强制调用；`scm.rs` `install_with_ops` 在停服前完成目录与 ACL 准备（单测 `prepare_private_storage_locks_down_and_verifies_acl` 通过）。
- **重解析点防护**：`store.rs` `assert_no_reparse_points` / `assert_tree_without_reparse_points`（上限 10,000 项）、`scm.rs` `assert_not_reparse_point`、`interlock.rs` `guardian.lock` 检查，本轮同步覆盖 `migrate_legacy_guard_state_from` 与 `reconnect.req`。
- **已有文件权限收紧**：`store.rs` `prepare_private_storage` 在收紧目录前枚举 `private/` 既有文件，逐一应用 `PRIVATE_DIR_SDDL` 并回读验证。
- **`purge` 固定路径与所有权**：`VEYRIX_DATA_DIR` 仅限 `#[cfg(debug_assertions)]`；`validate_purge_target` 校验固定目标 `C:\ProgramData\Veyrix`、无重解析点且所有者为 `SYSTEM`/`Administrators`（单测 `purge_guard_rejects_non_fixed_target` 通过）。
- **定期日志清理**：14 天保留策略；`service.rs` 在服务启动、前台启动及每 6 小时（`LOG_PRUNE_INTERVAL`）自动滚动清理 `veyrix-YYYY-MM-DD.log`。

---

## 4. 验证矩阵（PASS / FAIL / NOT_RUN）

### PASS（2026-11-26，离线 + 只读实机预检）

- `cargo +stable-x86_64-pc-windows-gnu fmt --check` — PASS
- `cargo +stable-x86_64-pc-windows-gnu clippy --all-targets -- -D warnings` — PASS（0 warnings）
- `cargo +stable-x86_64-pc-windows-gnu test` — PASS（64 / 64）
- `cargo +stable-x86_64-pc-windows-gnu build --release` — PASS（1,580,544 字节 / 1.51 MiB）
- 品牌资产 107 文件 SHA-256 校验 — PASS
- `veyrix.exe` 内嵌图标与 `Cargo.toml` 派生 `VERSIONINFO` 校验 — PASS
- 非管理员只读 `.\target\release\veyrix.exe --version` 与 `.\target\release\veyrix.exe diagnose` — PASS（识别 `csust-bg`、`BaiduRobots PASS`、`门户状态：已登录`，零网络改动）

### FAIL

无（0）。

### NOT_RUN（须经独立源码复审与用户单独批准 R1 后受控验收）

| 验收项 | 状态 | 说明 |
| --- | --- | --- |
| 候选 `veyrix.exe` 现网切换部署 | NOT_RUN | 需独立复审通过后按“停旧 → `migrate-state` → `setup` → `install`”顺序执行 |
| `AutoNetGuard` → `Veyrix` 真实安全状态迁移与回退同步校验 | NOT_RUN | 需真实管理员终端切换流程验证 |
| 非管理员用户拒绝读取 `C:\ProgramData\Veyrix\private` 与全局互斥量 ACL 矩阵 | NOT_RUN | 需真实低权账户矩阵测试 |
| 真实 SCM 安装/升级回滚与 `allow-coexist` | NOT_RUN | 需隔离管理员环境验证 |
| `uninstall --purge` 真实删除安全矩阵 | NOT_RUN | 禁止在生产目录测试 |
| TUN 开关、纯 DNS / 连通性未知 / 混合失败真网验证 | NOT_RUN | 需真实网络切换 |
| 主 SSID 断线自动重连 & 同校其他 SSID 自动拉回 | NOT_RUN | 禁止在本轮主动断网 |
| 真实 Dr.COM 掉线自动重登 & 错误凭据持久安全暂停 | NOT_RUN | 禁止提交真实凭据 |
| 开机停在 Windows 登录界面无人值守 + UU 远程可达 | NOT_RUN | 需重启现场验收 |
| 手机热点 `ignore_profiles` 礼让实测 | NOT_RUN | 需真实外部热点 |
| Windows Explorer / 任务栏真实图标与多 DPI 显示校验 | NOT_RUN | 需安装后在桌面观察 |
| 长时间运行（>14 天）CPU / 内存与 6 小时滚动日志清理 | NOT_RUN | R2 稳定性验收 |

---

## 5. R1 现网切换前置条件与顺序（待用户单独批准）

1. 完成对本首次 Git 基线的独立源码复审；
2. 核对候选二进制 SHA-256 为 `24B3994E2B52EB27CB3A9333C8752D048341C52B7049535DAAF2959550BA6022`；
3. 获得用户明确批准后，在**管理员 PowerShell** 按严格顺序执行：
   - 停止并降级旧服务：`Stop-Service AutoNetGuard; Set-Service AutoNetGuard -StartupType Manual`；
   - 迁移停服后的最终安全状态：`veyrix.exe migrate-state` 并核对输出；
   - 配置凭据与 Wi-Fi：`veyrix.exe setup`（不清除已迁移暂停）；
   - 安装并启动新版：`veyrix.exe install`；
   - 校验状态与 ACL：`& "C:\Program Files\Veyrix\veyrix.exe" status` 与 `icacls "C:\ProgramData\Veyrix\private"`；
4. 如需回退到 `AutoNetGuard`：先停 `Veyrix` 并设为 `Manual`，检查 `C:\ProgramData\Veyrix\private\guard_state.json` 并保守同步任何新增暂停/待决/断线额度至 `C:\ProgramData\AutoNetGuard\private\guard_state.json`，再重启 `AutoNetGuard`。
