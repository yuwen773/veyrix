# Veyrix 演进路线图与架构红线（Roadmap）

> 文档状态：规范草案（对齐 R0-D 基线 `c84530c`）\
> 适用范围：Veyrix 从 `v0.1.x` 到 `v1.0` 的阶段规划、非目标约束与架构红线\
> 关联文档：[HANDOFF.md](../HANDOFF.md) · [docs/R0-D.md](R0-D.md) · [docs/CLI_JSON_DRAFT.md](CLI_JSON_DRAFT.md) · [docs/RELEASE_SPEC.md](RELEASE_SPEC.md)

---

## 1. 核心定位与防膨胀原则

Veyrix 只解决一件事：**Windows 校园网后台无人值守自愈重连**（*Quietly resilient. 无声守护，自然恢复。*）。

前代项目（C# / .NET / Avalonia）因过早抽象与界面耦合膨胀至 5 万+ 行。Veyrix 的全部演进必须遵循三条总纲：

1. **稳定优先，按需演进**：先完成 `v0.1.x` 的复审与真实现场验收，再做 `v0.2` 轻量增强；绝不在只有一个门户和一个入口时提前拆仓或引入过渡性外壳。
2. **双形态永久正交**：长期仅维持两种形态——**纯 Rust 零依赖的 `CLI + Windows Service` 核心版**，以及未来（`v0.4`）作为独立消费者外壳的 **`Tauri 2 + React` 桌面版**。核心服务永不引入 WebView2、前端构建链或桌面自启依赖。
3. **安全不变量单向收敛**：`c84530c`（R0-D）建立的全部 16 项安全与恢复边界为硬底线，任何后续阶段只允许收紧，绝不允许为了便捷性松动。

---

## 2. 五阶段演进路线

| 阶段 | 核心目标 | 交付范围 | 阶段准出门槛 |
| --- | --- | --- | --- |
| **`v0.1.x`**<br>*(当前 · R0-D `c84530c` → R0-E → R1)* | 核心稳定性与真实现场验收 | 完成 `c84530c` 的再次独立源码复审（R0-E）；补齐 `docs/R0-D.md` 中 5 类隔离 Windows `NOT_RUN` 实机验收矩阵；经项目所有者授权后执行 `AutoNetGuard → Veyrix` 受控切换并稳定观察。 | 独立复审 0 P0 / 0 P1；5 类隔离验收有真实证据；R1 现网切换与回退验证通过。 |
| **`v0.2`**<br>*(单 Crate 轻量演进)* | 实验性 JSON CLI、配置管理、白名单脱敏诊断、统一发行规范 | 保留单 Crate 结构；提供 `0.2-experimental` 实验性 `--json` 输出；拆分公开摘要（`status`）与管理员私有配置（`config show/set`）；落地严格结构化白名单的 `diagnose --export`；启用统一 CI/Release 流水线。 | 100% 保留 R0-D 安全不变量与单测；新增白名单隐私防泄漏单测全绿；CI 双轨与 Release 双构建哈希一致。 |
| **`v0.3`**<br>*(按需拆仓 · 多高校扩展)* | 多高校认证适配、无绕过协议抽象、Workspace 拆分 | 当真实引入第二类高校门户（如其他 Dr.COM 变体 / 深澜 SRun）时，拆分严格 DAG 的 Cargo Workspace；落地由核心层垄断最终认证提交权的 `PortalAdapter` 架构；提供离线 `FakeHttp` 门户合规测试套。 | 编译期无循环依赖；第三方/新增适配器无法绕过写前 WAL 闸门与校园本地 DNS 约束。 |
| **`v0.4`**<br>*(独立桌面客户端)* | 独立 `Tauri 2 + React` 桌面外壳与安装器 | 开发独立桌面客户端（内置系统托盘与安全暂停通知，复用 `assets/brand/tray/`）；**专项安全设计与独立评审 GUI ↔ Service 提权通信边界**；提供 Windows 安装向导（Inno Setup / WiX）。 | 核心 `veyrix.exe` 保持纯 Rust 零 WebView2 依赖；GUI 提权通道通过独立安全评审。 |
| **`v1.0`**<br>*(正式开源稳定版)* | 成熟开源产品与稳定兼容契约 | 经过 `v0.2–v0.4` 真实场景验证后，正式冻结 `Contract v1`（semver 兼容承诺），完善多高校社区贡献文档与发行维护流程。 | Contract v1 冻结并具备回归兼容测试；稳定运行周期达标。 |

---

## 3. 明确的 Non-Goals（长期与阶段性不做清单）

为杜绝范围蔓延，以下事项明确排除：

1. **不做一次性纯 Win32 托盘伴侣**：避免引入跨用户会话自启、升级时进程占用冲突、高 DPI/主题/Toast 维护成本，以及与 `v0.4` Tauri 2 内置托盘形成双托盘债务。
2. **不做独立 TUI（全屏终端界面）**：Veyrix 是后台无声守护程序，不是需要全天候盯盘的服务器工具；`CLI + GUI` 双形态已完整覆盖极客与普通用户，维护第三套界面得不偿失。
3. **`v0.2` 不拆分多 Crate Workspace**：在仅支持单一门户且尚无桌面外壳前，保留单 Crate 以最小化维护成本和与 R0-E/R1 的合并摩擦。
4. **`v0.2` 不提供非交互式凭据/配置 CLI（如 `setup --stdin-json`）**：在真实桌面客户端出现前提前暴露特权非交互输入面属于无收益安全风险；该能力推迟至 `v0.4` 专项安全设计。
5. **`v0.2` 不冻结 `Contract v1`**：先以 `0.2-experimental` 实验性 Schema 迭代，待多高校与桌面外壳真实消费后再于 `v1.0` 冻结。
6. **核心服务永久零遥测、零静默自动更新**：除已声明的外网连通性探测（`robots.txt` / AliDNS & Cloudflare DoH）和目标校园认证门户外，核心服务绝不进行任何外部上报或后台拉取更新。

---

## 4. 必须继承的 R0-D（`c84530c`）核心安全底线

所有后续版本（`v0.2` 及以上）不得破坏以下已收口不变量：

- **主动断线保守默认**：`allow_active_disconnect` 默认为 `false`；重复运行 `setup` 或执行 `config set` 局部更新时必须保留既有开关，且绝不清除或重置 `guard_state.json`。
- **校园域名本地 DNS 严格隔离**：校园门户域名仅从目标物理网卡配置的 DNS 解析，严禁回退到公网 DoH（AliDNS / Cloudflare）；公网连通性探测的备用 DoH 遵循 `c84530c` 规范（AliDNS + Cloudflare）。
- **存储与并发硬边界**：对 `private\` 及安装路径保持目录句柄、所有者、DACL 与硬链接数校验；守护者与管理员 CLI 共用状态锁与维护闸门；写前持久化失败零发包、断线额度落盘失败零调用 WLAN。
- **凭据最小暴露**：凭据仅经 `CRYPTPROTECT_LOCAL_MACHINE` DPAPI 密文落盘，内存中零化，绝不进入命令行参数、日志、只读状态快照或诊断导出包；认证日志与状态仅使用固定安全摘要。

---

## 5. `v0.3` 架构红线（前置 RFC 约束）

在 `v0.3` 引入多高校门户适配并按需拆分 Cargo Workspace 时，以下两条 P0 级设计红线必须在编码前强制满足：

### 5.1 严格无循环 DAG 依赖（杜绝 Core 反向依赖 PortalRegistry）

```text
veyrix-cli (装配层：CLI / Service / SCM)
 ├──► veyrix-core    (零门户实现依赖：状态机 / 网卡硬绑定 / DNS / 存储 / 互斥 / Auth Executor)
 └──► veyrix-portals (PortalRegistry + 各高校适配器实现，如 csust-drcom)
        └──► veyrix-core
```

- `veyrix-core` 中的 `Config::validate_structural()` **只执行协议无关的结构校验**（网卡 GUID、`wifi_profile` 非空、适配器 ID 字符合法性、Origin 为合法 HTTPS URL）。
- 适配器专属校验（未知适配器 ID 拒绝、允许的校园域名/Origin 策略等）一律由 `veyrix-portals::PortalRegistry` 或装配层执行，**`veyrix-core` 绝不持有或反向依赖 `PortalRegistry`**。

### 5.2 可信核心层垄断最终认证提交权（杜绝写前闸门被适配器绕过）

`v0.3` 的门户抽象**严禁**将 `&Credentials` 与不受限的 `&dyn HttpTransport` 同时交给适配器并依赖适配器“自觉调用 `before_submit` 回调”。必须采用**两阶段密封提交（Core-Owned Sealed Submission）**：

1. **阶段 1 · 无凭据只读预检**：`adapter.prepare_login(read_only_campus_http, origin)`
   - 仅注入绑定目标网卡且锁定校园本地 DNS 的只读客户端；**不传入 `Credentials`**。
   - 返回预检上下文 `PreparedSubmission`（或已登录/暂态/前置不满足等只读结论）。
2. **阶段 2 · 无网络纯函数构造密封请求**：`adapter.build_submission(prepared, creds) -> Result<SealedHttpRequest, LoginOutcome>`
   - **纯函数，不传入任何网络句柄**；返回包含目标主机/端口/路径/头/体的 `SealedHttpRequest`（内部敏感缓冲实现 `ZeroizeOnDrop`）。
3. **阶段 3 · 可信核心层执行写前闸门并亲自发包**：`core::auth_executor`
   - 校验 `SealedHttpRequest` 符合门户目标策略；
   - 执行 **写前 WAL 落盘（`submission_pending` + 提交额度计数）与旧服务/旧进程冲突即时复核**，任一失败立即丢弃并清零请求缓冲、**零字节发包**；
   - 闸门通过后由**核心层亲自**通过校园网卡本地 DNS 发送请求，发包完成立刻 `zeroize` 请求缓冲。
4. **阶段 4 · 无网络纯函数分类与核心固定摘要映射**：`adapter.classify_response(raw_response) -> LoginOutcome`
   - 纯函数分类结果，再经核心层统一映射为受控固定安全摘要，杜绝上游回显内容进入日志或状态文件。

---

## 6. `v0.4` 桌面客户端安全前置条件

在启动 `v0.4`（`Tauri 2 + React` 独立桌面外壳）之前，必须先完成一份独立的《GUI 提权通信安全设计》并过审，明确回答：

- 普通用户桌面进程如何只读消费核心状态与事件流（无需放宽 `private\` ACL）；
- 高风险操作（凭据配置、服务安装/卸载、解除安全暂停）与低风险操作（暂停/恢复/重连）的 UAC 提权边界；
- 凭据从桌面界面传递到提权后端时的进程隔离、内存清零与防本机进程窃听方案。
