# 插件市场第一阶段验证

基线是 `v0.4.0-rc.2`（`a030616e5c69e00bd0ab6c187390d4919abaa7a6`）。以下验证对应 2026-12-11 评审版《Veyrix 官方插件市场开发计划》。正式协议在隔离 Windows 的权限与采集实验通过后确定。

## 本地可复现

在仓库根目录使用 PowerShell 7。

```powershell
Push-Location desktop
npm.cmd ci --offline
npm.cmd run verify
Pop-Location
cargo test --locked --offline -p veyrix-desktop --test market_spike --example market_etw_spike
```

第一阶段的浏览器集成测试用模拟的 `NotInstalled` 响应验证了配置向导 → 插件市场及直达入口。当前可用的桌面测试构建见第二阶段记录。[第二阶段验证](PLUGIN_MARKET_PHASE2.md)

签名向量由 Node 生成，经 Windows CNG 验证。目录和包清单分别以 `veyrix-market-spike/catalog/v1`、`veyrix-market-spike/manifest/v1` 为前缀，签名原文为前缀、零字节、`key_id`、零字节、解码后的 `payload` UTF-8 字节。使用 ECDSA P‑256 / SHA‑256、64 字节 P1363 签名（`r || s`），公钥为 64 字节坐标（`x || y`）。样例公钥和签名只在集成测试使用，生成脚本只保留公钥。[BCryptVerifySignature](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/nf-bcrypt-bcryptverifysignature) · [CNG 公钥格式](https://learn.microsoft.com/en-us/windows/win32/api/bcrypt/ns-bcrypt-bcrypt_ecckey_blob)

- 目录测试覆盖原文字节篡改、未知密钥、重放、同序号异内容、有效期、最低版本、下架、紧急停用和兼容范围。校验函数由测试提供可信检查点，正式实现需要验证在线来源并持久化检查点。
- 包测试覆盖签名域、目录与清单绑定、包及文件大小与 SHA‑256、Windows 文件名。测试资产内是模拟文件字节；正式安装样例还需实现有限额的流式下载、受控解包、真实后台进程、模拟流量、SQLite 和健康响应。

## 隔离 Windows 先验收权限

准备可回滚的 Windows 10/11 x64，记录构建号、WebView2 版本和网卡类型。用两个普通用户 A、B 与单独的管理员账户。各用一份干净快照测试只装基础桌面版，以及已装校园网服务。沿用现有受信引导组件的映像、对端 PID 和会话绑定，单独评估插件授权协议。[桌面权限设计](DESKTOP_PRIVILEGE_DESIGN.md) · [隔离验收](R0-D.md)

| 操作 | 应保存的验收结果 |
| --- | --- |
| A 取消 UAC，再使用另一管理员账号授权 | 取消无机器级提交。成功记录 UAC 次数、引导映像与对端身份。安装由管理员授权，数据和规则仍归 A。 |
| 比较后台身份 | 对 LocalService、NetworkService 和必要时的 LocalSystem 记录会话创建、权限错误、ETW 字段和资源使用。优先选择通过采集和跨用户隔离实验的最低权限身份。 |
| 从 B 查询 A 的应用记录，发送非预定义特权请求 | IPC 根据对端令牌拒绝跨 SID 访问；特权端根据插件 ID、版本及白名单动作定位受保护路径。 |
| 关窗、退出托盘、注销、重启、暂停，随后强制终止插件 | 记录采集连续性、启停恢复、缺口和重试限额。比较校园网服务状态、配置和重连行为。 |
| 重复发送安装、更新、卸载请求，并与宿主卸载并发 | 同一事务可重试，机器级动作串行。核对终态、SID 数据归属、NSIS 清理选项和 SCM 状态。 |

## 隔离 Windows 采集验证

编译 `market_etw_spike`，将可执行文件放进隔离机。每次运行最多 60 秒，输入 1–8 个受控进程 PID，按参数顺序输出计数，不输出 PID、路径、端点或请求内容。使用真实候选服务身份启动探针。探针读取实时会话，只聚合确认的事件 ID 和版本；异常中止时，按 stderr 里的会话名通过 `logman.exe stop <会话名> -ets` 清理这一轮会话。

```powershell
cargo build --locked --offline -p veyrix-desktop --example market_etw_spike
# 以下两步在隔离机执行。$sender 和 $proxy 代表已启动的受控进程。
Get-WinEvent -ListProvider Microsoft-Windows-Kernel-Network | Select-Object Name, Id
.\market_etw_spike.exe 30 $sender.Id $proxy.Id
```

开发机仅以只读方式检查了提供程序清单。该机的版本 0 事件有 `PID` 与 `size` 字段，ID 10/11、26/27、42/43、58/59 分别对应 TCP/IPv4、TCP/IPv6、UDP/IPv4、UDP/IPv6 的发送与接收，14/30 单列 TCP 重传。每台目标机启动采集前核对这些字段。Windows 支持多个 ETW 会话类型，候选服务身份是否能在目标 Windows 版本创建本实验的会话，以实测为准。[Windows 会话控制](https://learn.microsoft.com/en-us/windows/win32/api/evntrace/nf-evntrace-starttracew) · [会话丢失计数](https://learn.microsoft.com/en-us/windows/win32/api/evntrace/ns-evntrace-event_trace_properties)

1. 在隔离网使用固定大小的双向数据。分别运行直连、系统代理和 TUN，每组记下发送端及接收端已确认的应用字节、探针各进程收发／重传计数，以及对应物理或虚拟网卡前后读数。启动接收端和代理后再测量，确保受控进程贯穿采集窗口。记录连接和媒体类型，并用网卡计数单独计算整机用量。[网卡原始计数](https://learn.microsoft.com/en-us/windows/win32/api/netioapi/ns-netioapi-mib_if_row2)
2. 对 IPv4/IPv6 和 TCP/UDP（含 QUIC）重复。单列环回、代理进程重计数和重传。受控触发网卡重置、休眠恢复、事件缓冲过载及探针重启，记录缺口和丢失计数。固定 PID 的探针可观察 PID 复用，但生产归因需用进程生命周期和拥有者信息解决复用。
3. 采集与空载基线各重复至少三次，记录 CPU、峰值私有内存、传输吞吐和 `events_lost` / `buffers_lost`。普通受控负载以零丢失为首轮目标。根据已验证的字节层和计量设备确定误差预算，在 Windows 支持矩阵内用同一负载复测，再冻结资源预算和采集协议。

## 市场闭环的入口条件

先完成上述权限与采集证据，再定稿获准的后台能力、IPC、支持的 Windows 构建、签名信任根和宿主兼容规则。安装事务在受保护位置持久记录暂存、校验、停旧版、SQLite 一致性备份、切换、新版健康及提交。中断后核对事务记录和磁盘状态再决定重试或回退，回退同时恢复旧程序、数据、规则、启用状态和原健康检查。若回退失败，停止插件并保留恢复材料。

错误映射覆盖网络下载、目录过期、签名或哈希、版本／协议不兼容、授权取消、SCM 启动、健康超时及宿主冲突。验证普通下架允许旧副本继续运行，紧急停用在最近一次验证目录后阻止启动，并保留记录。先用等权限的内部测试插件跑完安装、暂停、更新、卸载和中断恢复，再开发正式的流量监控并从官方目录验收。
