# Veyrix `v0.2` 实验性 CLI JSON 与白名单诊断规范草案

> 文档状态：**实验性草案（Experimental Draft）**\
> 适用版本：`v0.2.x`\
> 稳定性声明：**本文定义的 Schema 明确标记为 `0.2-experimental`，不构成长期向后兼容承诺**。字段结构可随 `v0.3` 多高校适配与 `v0.4` 桌面客户端实战反馈调整；正式兼容契约 `Contract v1` 将在 `v1.0` 冻结。

---

## 1. 权限分层与数据源边界（严格二分）

`v0.2` 彻底区分**公开只读摘要**与**管理员私有配置**，不放宽 `C:\ProgramData\Veyrix\private\` 的 `SY/BA` ACL，也不引入任何非交互凭据写入入口：

| 命令 | 所需权限 | 数据源 | 语义与安全边界 |
| --- | :---: | --- | --- |
| `veyrix status [--json]` | **普通用户** | SCM 只读查询 + `status.json`（`Users` 只读） | 展示服务运行态、旧服务冲突与服务投影出的非敏感 `effective_config` 公开摘要；**绝不接触 `private\`**。 |
| `veyrix diagnose [--profile <名称>] [--json]` | **普通用户** | 本地只读 WLAN + 绑定网卡探测 | 只读排查链路、外网与门户前置条件；不修改网络、不加载或发送凭据。 |
| `veyrix diagnose --export <路径>` | **普通用户** | 上述只读探测 + `status.json` 白名单字段 | 按**严格结构化字段白名单**导出脱敏排障 JSON；**严禁读取原始日志文件或 `private\`**。 |
| `veyrix wifi [--json]` | **普通用户** | Win32 WLAN 只读接口 | 列出本机已保存无线配置（控制台/本地只读排查用）。 |
| `veyrix logs [-n <行数>] [--json]` | **普通用户** | `logs\veyrix-*.log`（`Users` 只读） | 按行返回本地运行日志（仅用于本机终端查看，不进入诊断导出包）。 |
| `veyrix config show [--json]` | **管理员** | `private\config.toml` + `private\credentials.dpapi`（仅查存在性） | 经受保护目录句柄与 ACL/所有者校验读取**磁盘配置真值**（绝不解密或打印凭据），并在同一状态锁内与服务最近发布的私有配置快照配对比较。 |
| `veyrix config set ...` | **管理员** | `private\config.toml`（持状态/存储安全路径原子写） | 仅局部修改非凭据策略开关；未传入项保持原值；**绝不修改凭据，绝不清除 `guard_state.json`**。 |
| `veyrix setup` | **管理员** | 交互式控制台输入 → `private\` | **`v0.2` 保持纯交互式**（继承 `c84530c` 关闭回显失败即中止、保留既有 `allow_active_disconnect` 与 `guard_state.json`）；**不提供 `--stdin-json` 或 `--password` 参数**。 |

---

## 2. 实验性 JSON 统一输出信封

所有带 `--json` 的 CLI 命令均向 `stdout` 输出单个 UTF-8 JSON 对象（人类提示信息不混入 `stdout`）：

```json
{
  "schema_version": "0.2-experimental",
  "stability": "experimental",
  "veyrix_version": "0.2.0",
  "generated_at": "2026-11-27T00:00:00Z",
  "ok": true,
  "data": {}
}
```

失败时返回非零退出码，并输出结构化错误信封（`error.code` 为稳定机器码，`error.message` 不含任何凭据或敏感路径泄露）：

```json
{
  "schema_version": "0.2-experimental",
  "stability": "experimental",
  "veyrix_version": "0.2.0",
  "generated_at": "2026-11-27T00:00:00Z",
  "ok": false,
  "error": {
    "code": "ACCESS_DENIED",
    "message": "需要管理员权限执行此操作"
  }
}
```

### 建议错误码集合（实验性）

- `ACCESS_DENIED`：权限不足（如普通用户调用 `config show/set`）
- `INVALID_ARGUMENT`：参数值非法或缺失
- `CONFIG_NOT_FOUND`：尚未执行 `setup` 初始化配置
- `CONFIG_INVALID`：配置校验失败（如无效 Wi-Fi 配置名或门户 Origin）
- `STORAGE_SECURITY_ERROR`：目录句柄、所有者、DACL、重解析点或硬链接校验失败
- `LOCK_CONFLICT`：状态锁或守护者互斥冲突
- `INTERNAL_ERROR`：其他运行期错误

参数解析失败且在 `--` 分隔符前显式传入 `--json` 时，输出 `INVALID_ARGUMENT` 信封，退出码为 2。`--help` 和 `--version` 使用标准文本输出。运行期错误退出码为 1。

---

## 3. `status.json` 公开投影扩展（`effective_config`）

为在不放宽 `private\config.toml` 权限的前提下让普通用户（及未来桌面外壳）查看当前已生效的非敏感策略开关，`StatusSnapshot` 以 `#[serde(default)]` 向后兼容追加以下字段：

```json
{
  "schema_version": "0.2-experimental",
  "effective_config": {
    "enabled": true,
    "reclaim_other_profiles": true,
    "allow_active_disconnect": false,
    "keep_awake_on_ac": true,
    "ignore_profiles_count": 1,
    "has_credentials": true
  }
}
```

约束：
- `effective_config` 仅反映**服务当前已加载生效的布尔开关与计数**，绝不包含账号、密码、凭据哈希或私有目录详情。
- 旧版 `status.json` 缺少 `schema_version` 或 `effective_config` 时，解析器必须平滑降级为 `None`，不影响既有命令运行。
- 安全暂停时快照另带可选 `paused_code`（稳定分类码，如 `credentials_rejected`/`state_unreadable`/`storage_write`）：桌面端按码映射用户文案，不再对自由文本 `paused_reason` 做关键词匹配；旧快照无此字段时桌面端兼容回退原文分类。

### 3.1 `logs --json` 数据结构

`logs --json` 的 `data` 为 `{ requested_lines, count, entries, events }`：`entries` 是最近文本日志行（`veyrix-*.log`，兼容保留）；`events` 是结构化事件数组（`veyrix-*.events.jsonl`，含 `date/time/timestamp_ms/level/message/kind/state/state_code/wifi/wifi_code/detail/duration_seconds/topics/recovered/fault`）。`count` 等于 `events` 条数。结构化事件只覆盖最近日期时，更早日期的旧文本日志会被解析（回填 `state_code`/`wifi_code`）后拼到 `events` 前部，避免升级后历史记录丢失；文本行与结构化双写同日不会重复出现。

> 桌面端插件快照的错误不是字符串数组，而是 `PluginIssue` 对象数组 `{ code, detail?, pluginId? }`（`code` 为稳定机器码，前端按码映射文案，未知码统一显示通用提示、不回显 `detail` 原文），见桌面端 IPC 契约。

---

## 4. `config show / set` 精细配置规范

### 4.1 `veyrix config show [--json]`（管理员）

输出 `private\config.toml` 的磁盘真值（不含凭据内容）：

```json
{
  "enabled": true,
  "interface_id": "{XXXXXXXX-XXXX-XXXX-XXXX-XXXXXXXXXXXX}",
  "wifi_profile": "csust-bg",
  "reclaim_other_profiles": true,
  "ignore_profiles": ["MyHotspot"],
  "allow_active_disconnect": false,
  "keep_awake_on_ac": true,
  "portal_origin": "https://login.csust.edu.cn",
  "has_credentials": true,
  "matches_running_snapshot": true
}
```

`matches_running_snapshot` 比较完整磁盘配置与服务最近发布的私有配置快照，并比较磁盘凭据文件是否存在与服务报告的凭据状态。它能识别等长礼让名单变化。无对应的私有快照（例如旧版 `status.json`）时返回 `null`。私有快照与公开 `status.json` 按发布时间配对，礼让名单只保存在 `private/`。

### 4.2 `veyrix config set`（管理员）

允许局部修改的选项（每次调用至少指定一项，未指定字段严格保留原值）：

| 参数 | 类型 | 说明 |
| --- | --- | --- |
| `--reclaim-other-profiles <bool>` | `true \| false` | 是否自动从其他未礼让 Wi-Fi 拉回主校园 Wi-Fi |
| `--allow-active-disconnect <bool>` | `true \| false` | 是否允许满足严格独立准入条件后的主动断线兜底（默认 `false`） |
| `--keep-awake-on-ac <bool>` | `true \| false` | 接通交流电且启用自动守护时是否阻止系统自动休眠 |
| `--add-ignore-profile <名称>` | `String`（可重复） | 向礼让名单添加外部 Wi-Fi 配置（去重，大小写不敏感） |
| `--remove-ignore-profile <名称>` | `String`（可重复） | 从礼让名单移除指定名称 |
| `--clear-ignore-profiles` | flag | 清空礼让名单（与 `--add-ignore-profile` 互斥） |
| `--wifi-profile <名称>` | `String` | 切换主校园 Wi-Fi（自动校验本机已保存配置存在并同步更新 `interface_id`；若仅当前用户可见则打印警告） |

安全与原子性要求：
- 同一次更新不得同时添加和移除同一个礼让 Wi-Fi 名称。比较名称时忽略首尾空白和 ASCII 大小写。
- 安装事务日志存在时拒绝更新并返回 `LOCK_CONFLICT`，须先恢复安装事务。
- 写入前必须通过 `c84530c` 建立的受保护目录句柄与 ACL/所有者/硬链接校验，并在校验 `Config::validate()` 通过后原子落盘。
- 保留凭据文件与安全暂停状态。凭据文件存在性校验失败时，配置写入中止。
- 配置保存后，使用 `config show` 检查服务最近发布的快照是否已与磁盘配置一致。

---

## 5. `diagnose --export <路径>` 严格结构化字段白名单规范

> [!IMPORTANT]
> **隐私防泄漏设计原则**：`diagnose --export` **禁止使用“先收集日志/文本再做正则脱敏”的黑名单模式**。导出数据必须由独立的强类型白名单结构体 `SanitizedDiagnosticBundle` 逐字段构造，凡未列入下表的字段一律不可进入导出文件。

导出会使用显式指定的 `--profile`，默认自动识别当前连接的 Wi-Fi。导出会拒绝目标或父路径上的重解析点，并以原子替换写入目标 JSON。

### 5.1 明确禁止进入导出包的字段（零容忍黑线）

- 任何原始日志文件（`logs\veyrix-*.log`）或自由文本异常堆栈
- 任何凭据、账号、密码、Cookie、登录 URL 或上游门户返回的自由文本消息
- 客户端 IPv4/IPv6 地址、网卡 MAC 地址、AC IP、网卡 DNS 服务器 IP 列表
- 本机计算机名（Hostname）、Windows 用户名、任何包含 `C:\Users\...` 或自定义绝对路径的字符串
- Wi-Fi SSID / Profile 名称及礼让名单名称（避免暴露个人手机热点名或位置信息）
- 网卡 GUID（仅保留布尔就绪状态，不暴露硬件标识符）

### 5.2 允许导出的结构化白名单 Schema

```json
{
  "schema_version": "0.2-experimental",
  "stability": "experimental",
  "veyrix_version": "0.2.0",
  "generated_at": "2026-11-27T00:00:00Z",
  "os_build": {
    "platform": "windows",
    "arch": "x86_64",
    "major": 10,
    "minor": 0,
    "build": 26100
  },
  "service": {
    "veyrix_state": "Running",
    "legacy_conflict_detected": false
  },
  "status": {
    "state": "Online",
    "enabled": true,
    "wifi_state": "Ready",
    "direct_online": true,
    "connectivity": "Online",
    "portal_state": "LoggedIn",
    "is_safety_paused": false,
    "paused_category": null,
    "submission_pending": false,
    "total_attempts": 0,
    "disconnect_attempts": 0,
    "last_recovery_seconds": null
  },
  "wifi": {
    "profile_configured": true,
    "link_state": "Ready",
    "has_ipv4": true,
    "dns_server_count": 2
  },
  "internet": {
    "online": true,
    "connectivity": "Online",
    "ip_liveness_reachable": null,
    "probes": [
      {
        "target": "BaiduRobots",
        "passed": true,
        "status": "Passed",
        "elapsed_ms": 42
      },
      {
        "target": "MicrosoftRobots",
        "passed": true,
        "status": "Passed",
        "elapsed_ms": 88
      }
    ]
  },
  "portal": {
    "portal_state": "LoggedIn",
    "has_client_ipv4": true,
    "gateway_redirect_seen": false,
    "gateway_ready_for_login": false,
    "config_flags_ok": true,
    "elapsed_ms": 35,
    "diagnosis_code": "PORTAL_LOGGED_IN_OK"
  }
}
```

### 5.3 白名单回归测试要求（Phase 2 必测）

在 `src/diag_export.rs` 的单元测试中，必须构造包含真实形态敏感样本（模拟密码、学号账号、`10.x.x.x` IPv4、`AA:BB:CC:DD:EE:FF` MAC、热点名 `Alice-iPhone`、路径 `C:\Users\alice\secret`、模拟门户自由文本报错）的输入上下文，经过 `SanitizedDiagnosticBundle` 转换与序列化后，断言导出 JSON 字符串对全部敏感样本**零子串命中**。
