# SQLite 恢复历史契约

> v0.4 恢复历史契约，基线为 v0.2.0 合入提交 `5a57e25`。SQLite 保存恢复历史，Windows 服务的守护与认证使用 v0.2.0 的现有状态和权限模型。

## 1. 用户看到什么

- 首页先显示 `status --json` 提供的当前守护状态。确认没有可用状态或快照过期时显示「等待状态更新」。
- Recharts 3 用并排柱状图展示「观测到起点的中断」和「其中已恢复」，默认最近 7 天，可切换到今天。图旁说明「首次检查时已异常的记录见下方时间线」。选中一天时，同一页面下方的时间线过滤到当天。再选同一天可取消筛选。提供键盘可操作的日期控件，同步选中状态，零事件日期同样可选。
- 时间线按中断发生时间从新到旧排列。一条记录对应一个恢复过程，展示开始时间、状态和已确认的恢复耗时。展开后查看实际重连、认证、复检和短时等待。安全暂停显示为「需要处理」，界面提供对应的诊断入口。
- 新装时显示「暂无守护记录」。历史库读取失败时显示「历史暂不可用」。部分历史缺失时标注「部分记录不可用」，两种情况仍展示当前守护状态。

## 2. 一次中断和一次恢复

从 `service.rs` 中已经产生的结构化 Wi-Fi 观测、连通性结果及动作执行结果采集事件。无需额外探测。所选目标网络的连续观察期间维护至多一个活动恢复记录。GUI 按稳定类型码映射中文文案。[策略决策与动作](../src/policy.rs#L51) · [服务观测与动作执行](../src/service.rs#L440)

| 观察或操作 | 历史处理 |
| --- | --- |
| 已确认目标校园网在线，之后出现明确的链路脱离、传输不可达或门户要求重新认证 | 创建一条 `observed_transition` 记录。以服务首次得到这项故障证据的时间为起点。 |
| 启动时已有明确的校园网异常，例如已连目标 Wi-Fi 且门户确认需要登录 | 创建 `initial_fault` 记录并展示「首次检查时已异常」。该类型进入时间线，图表以观察到的在线到异常转换为计数，避免重启重复计算同一次中断。 |
| 仅有 DNS 不确定、单次 HTTP/TLS 异常、网卡不可用或尚未遇到目标 Wi-Fi | 保留当前状态说明。只有满足前述明确证据时创建中断记录。 |
| 触发 WLAN 重连、重新认证、待决复检，或进入需要人工处理的安全暂停 | 使用原记录 ID 追加类型化步骤。只记录实际尝试与结果。安全暂停保留同一记录，后续恢复观测可以完成它。 |
| 目标校园网重新通过现有绑定网卡的外网检查 | 完成当前记录。有实际的自动连接请求或经闸门提交的认证行为时记为 `recovered_with_guard`。只有已观察到的恢复时记为 `recovered_observed`。若用户主动请求的操作有明确来源，记录为 `recovered_with_user_action`。 |
| 转入礼让网络、用户暂停、切换守护目标、服务离开连续观察 | 当前记录进入 `observation_ended`，UI 显示「观察已结束，恢复结果未知」。下一个观察区间独立判断，耗时计算限于同一观察区间。 |

`WifiActionResult::Issued` 表示 Windows 已接受连接请求，门户 `Accepted` 也可能来自已经在线的预检结果。只有随后的目标校园网外网观测确认成功时，才记一次恢复。历史步骤区分「请求已发出」「认证已接受」「已确认联网」。文案用「守护执行了恢复操作，随后确认联网」表达观察到的顺序。[门户结果语义](../src/portal.rs#L76) · [认证写前门槛](../src/service.rs#L721)

排序和归属日使用 UTC 毫秒时间戳，服务以 Windows 本地日历生成查询窗口，包含今天的最近 7 个自然日。区间为左闭右开，按中断开始日归属，跨午夜恢复仍更新原日期的已恢复数。耗时用同一观察区间的单调时钟计算。时钟调整可以改变显示时间，耗时仍按单调时钟计算。无法得到可信耗时时返回 `null`。

## 3. 数据形状与读写接口

SQLite 作为嵌入式数据库随 Windows 服务交付，服务持有唯一写入权和模式管理权，GUI 走服务上的本机只读查询接口。数据库字段限定为随机 ID、状态类型、时间、耗时及固定动作结果。现有脱敏导出继续通过现有白名单生成。集成时验证 MSVC 与 GNU 两条现有构建线。[诊断导出](CLI_JSON_DRAFT.md#L144) · [构建规范](RELEASE_SPEC.md)

### 文件位置与清理

主库使用固定路径 `C:\ProgramData\Veyrix\private\recovery.sqlite3`。主库、迁移备份 `recovery.sqlite3.bak` 与备份暂存文件 `recovery.sqlite3.bak.tmp` 均为 `private` 内的普通文件。SQLite 产生的 `-wal`、`-shm`、`-journal` 附属文件以各自数据库文件为前缀，纳入同一验证与清理范围。数据库及备份连接使用固定绝对路径。备份通过 SQLite 的一致性备份机制创建。[SQLite 附属文件](https://www.sqlite.org/wal.html) · [SQLite 备份机制](https://www.sqlite.org/backup.html)

启动历史模块前，复用 R0-D 的受保护目录句柄和文件验证。校验路径组件、最终位置、普通文件类型、无重解析点、所有者、DACL 和单硬链接。历史库打开期间持有根和私有目录的保护句柄，用受限目录权限约束 SQLite 自行创建或重新打开的附属文件。新建、迁移、备份及重新打开连接时，文件按私有权限创建并回读核验。历史文件验证失败时关闭历史连接并报告历史不可用。共用私有目录异常时，核心仍按各自的 R0-D 路径和安全状态写前检查处理。[R0-D 存储规则](R0-D.md#L17) · [现有目录权限](../README.md#L94)

正常卸载继续保留数据。`uninstall --purge` 执行前确认 SCM 服务已停止或不存在，拿到守护排他权，且连接已随历史线程退出而关闭。依照现有固定目录和文件校验处理上述平面文件。发现不符合安全校验的主库、附属文件或备份时停止清理并保留现场。旧二进制回退和卸载路径也按普通文件布局验证。[现有清理实现](../src/store.rs#L853) · [现有卸载约定](../README.md#L66)

首版模式使用 `PRAGMA user_version`。以下定义给出表、必要的索引与字段约束。连接建立时启用外键。`kind`、`result` 的取值由写入接口的枚举校验并由查询接口保持兼容。

```sql
CREATE TABLE recovery_episode (
    id TEXT PRIMARY KEY NOT NULL,
    started_at_ms INTEGER NOT NULL,
    finished_at_ms INTEGER,
    elapsed_ms INTEGER CHECK (elapsed_ms >= 0),
    origin TEXT NOT NULL CHECK (origin IN ('observed_transition', 'initial_fault')),
    state TEXT NOT NULL CHECK (state IN (
        'recovering', 'attention_required', 'recovered_with_guard',
        'recovered_observed', 'recovered_with_user_action', 'observation_ended'
    )),
    CHECK ((finished_at_ms IS NULL) = (state IN ('recovering', 'attention_required'))),
    CHECK (elapsed_ms IS NULL OR state IN (
        'recovered_with_guard', 'recovered_observed', 'recovered_with_user_action'
    ))
);

CREATE TABLE recovery_step (
    episode_id TEXT NOT NULL REFERENCES recovery_episode(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK (seq > 0),
    happened_at_ms INTEGER NOT NULL,
    kind TEXT NOT NULL,
    result TEXT NOT NULL,
    PRIMARY KEY (episode_id, seq)
);

CREATE INDEX recovery_episode_date ON recovery_episode(started_at_ms DESC, id DESC);
```

服务为每条记录分配稳定的随机 ID，为步骤分配递增序号。单事务写入步骤和记录状态，重复投递以 ID 与序号识别，完成状态只提交一次。步骤类型首版覆盖 `wifi_reconnect`、`wifi_reclaim`、`wifi_disconnect`、`portal_auth`、`portal_recheck`、`internet_verified` 和 `safety_paused`。结果为稳定枚举，例如 `issued`、`accepted`、`rejected_credentials`、`submission_unknown`、`online`。同一记录的步骤按序号排列，以免系统时钟回拨改变先后。

### 只读查询

| 请求 | 参数 | 结构化返回 |
| --- | --- | --- |
| `Overview` | `today` 或 `last_7_days` | 每天日期、已观察中断数、已确认恢复数、历史可用性。未开始收集的日期返回缺少数据，观察期间没有符合口径的事件才返回零。 |
| `Episodes` | 同一时间范围、可选日期、可选分页游标 | 记录摘要、当前页下一游标及历史可用性。每页默认 30 条。 |
| `EpisodeDetails` | 记录 ID、可选分页游标 | 记录摘要和按序号排列的步骤。 |

历史模块只接受上述版本化请求。GUI 的 Rust 端通过本机只读命名管道取数据。服务端要求本机交互登录身份，显式 DACL 和拒绝远程客户端。客户端核对管道对端是 SCM 当前登记的 Veyrix 服务进程，进程退出时重新建立查询会话。查询入参有范围和长度限制。服务以绑定参数的固定语句执行查询，普通用户始终通过同一只读接口。该管道独立于首次配置用的短时提权管道，且只返回历史白名单。[管道访问控制](https://learn.microsoft.com/en-us/windows/win32/ipc/named-pipe-security-and-access-rights) · [GUI 提权通信设计](DESKTOP_PRIVILEGE_DESIGN.md)

对每个本地自然日绑定一个 UTC 查询区间。首版图表的聚合语句如下。两组数值使用同一个起点集合，恢复数表示该集合中已确认恢复的数量。时间线使用同一区间，按 `(started_at_ms, id)` 降序分页，包含标记为「首次检查时已异常」的记录。当天只有这类记录时，图表两项为零，时间线仍展示相应结果。

```sql
SELECT
    COUNT(*) AS interruptions,
    COUNT(CASE WHEN state IN (
        'recovered_with_guard', 'recovered_observed', 'recovered_with_user_action'
    ) THEN 1 END) AS confirmed_recoveries
FROM recovery_episode
WHERE started_at_ms >= :day_start_ms AND started_at_ms < :day_end_ms
  AND origin = 'observed_transition';
```

## 4. 后台开销、保留和失败

- 守护线程把有界的结构化事件交给独立写入任务。数据库打开、锁等待、提交、清理和迁移均由历史模块处理。Windows 服务启动和恢复策略继续走现有流程，认证及主动断线的安全状态按原有写前规则可靠保存。
- 写入队列满、历史数据库忙或仅历史文件写入失败时，核心守护照常按原有安全门槛执行。历史模块立即将读取状态标记为部分记录不可用，恢复写入后持久保存缺口。进程意外退出后的未完成记录以 `observation_ended` 收尾，跨重启缺口无法确认时显示为观察中断。带有缺口的日期不展示为完整统计。历史健康与收集起点由历史模块保存在自己的元数据中。
- 共享数据卷写满或共用目录故障时，历史状态降级，核心分别验证守卫状态读写。凭据请求和主动断线只在对应写前保存成功后放行。写入失败保留原有的安全暂停或在途语义。当前快照也可能过期，GUI 按更新时间和可读证据显示「等待状态更新」。[认证与断线写前保护](R0-D.md#L11)
- 写入任务与受限查询任务使用各自的服务内连接。WAL 模式作为初始候选，采用短读事务和有限的锁等待，压测确认配置。图表只在打开、切换日期或显示中的数据失效时查询，托盘状态继续来自快照。[SQLite 并发与同步](https://www.sqlite.org/wal.html)
- 建议首版历史按 14 个本地自然日保留，覆盖默认的 7 天窗口，并与文本日志量级一致。清理只删除超过保留期且已完成的记录和附属步骤。进行中的超期记录可作为当前事件继续显示，关闭后进入正常清理。库不存在时从可记录的第一天开始，文本日志按现有方式查看。[既有日志保留策略](../README.md#L155)
- 首版从新数据库开始。模式升级使用事务并保留可恢复备份。遇到较新模式、文件损坏、磁盘满或路径安全检查失败时，报告历史不可用，保留现场证据。旧版核心程序继续使用现有配置、守卫状态与文本日志。

## 5. 验收

| 场景 | 预期 |
| --- | --- |
| 同一次故障中多次尝试，最终成功 | 一条记录，按序展开步骤。发生日的中断和恢复各计一次，显示实际耗时。 |
| 认证接受后仍无法联网，之后进入安全暂停 | 恢复数维持不变。显示需要处理及固定类型步骤。 |
| 自行恢复、用户手动重连、服务自动动作 | 三种结果可辨识。记录显示确认联网的证据，自动结果归入守护操作后的恢复。 |
| 仅有首次检查时已异常且随后恢复 | 图表两项均为零，图例说明起点口径。时间线仍展示首次异常、恢复结果及已确认耗时。 |
| 跨午夜、时钟回拨、礼让、关闭服务、状态缺口 | 统计和时间线按契约展示起点、归属日和观察范围。未知结果与缺失耗时清晰可见。 |
| 历史库独有的锁竞争、队列满、文件写入失败、崩溃恢复与较新模式 | 核心按原有规则继续执行，GUI 区分空历史、部分历史与不可用。 |
| 数据卷写满，守卫状态写前保存也失败 | 分别验证凭据提交执行次数和主动断线调用次数为零。重启后原有在途和安全暂停按既有规则处理，GUI 正确区分过期状态与历史不可用。 |
| 主库、附属文件和备份的路径与权限，卸载和回退 | 普通用户只能通过只读接口取历史。路径或权限验证失败时只读历史降级。正常卸载保留历史，服务停止且通过既有验证的 `purge` 可清理固定目录下的历史文件，旧版清理行为符合相同文件边界。 |
| 键盘联动与零事件日期 | 键盘和鼠标可选同一天，趋势图与时间线显示同一筛选结果。 |
| 登录前守护到 GUI 历史 | 隔离 Windows 先用测试凭据/受控网络完成恢复并记录，登录后打开 GUI 可查看状态、耗时和步骤。真实校园网结果单独记录。 |
| 性能对照 | 同一台 Windows 和同一故障输入下，对比历史写入关闭与开启时的空闲 CPU、内存、磁盘写入、恢复耗时及七天图表首屏。加测数据库繁忙，核对核心恢复耗时和历史可用性。具体目标在观测基线后定。 |

隔离 Windows 服务查询、跨账户权限、共享卷满盘、运行性能及校园网验收见对应版本的验收记录。
