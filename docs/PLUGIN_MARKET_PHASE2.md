# 插件市场第二阶段验证

基于 `v0.4.0-rc.2`，本阶段已接通桌面市场页面、Tauri 命令、签名测试目录和独立 SQLite 数据库。构建使用 `market-lab`，由签名测试包驱动安装状态和示例数据。当前测试包为数据样例，后台角色、授权取消与健康检查由验收场景模拟。

## 构建和运行

使用 PowerShell 7。在仓库根目录先构建默认桌面资源，运行回归，再构建内部验收版。

```powershell
Push-Location desktop
npm.cmd ci --offline --no-audit --no-fund
npm.cmd run verify
Pop-Location
cargo test --locked --offline -p veyrix-desktop --features market-lab --bin veyrix-desktop --test market_spike --example market_etw_spike

npm.cmd --prefix desktop run build -- --mode market-lab
$marketPreviousTauriConfig = $env:TAURI_CONFIG
$env:TAURI_CONFIG = '{"identifier":"com.yuwen773.veyrix.market-lab"}'
try {
  cargo build --locked --offline -p veyrix-desktop --features market-lab --bin veyrix-desktop
} finally {
  $env:TAURI_CONFIG = $marketPreviousTauriConfig
}
.\target\debug\veyrix-desktop.exe
```

内部验收版直接打开插件市场。测试数据位于当前用户的验收版应用数据目录 `market-lab/market.sqlite`。目录和包清单由测试公钥验证，每次安装或更新重新读取当前场景的签名目录。缓存与序号检查点写入同一个 SQLite 事务。默认构建排除验收命令及测试信任根。

## 桌面流程

侧栏「插件 › 发现」用于浏览目录和安装。「插件 › 已安装」打开时读取本机状态，在这里检查更新、启用、暂停或卸载。发现页上的「已安装」按钮可直接跳转。

| 验收场景 | 操作和预期 |
| --- | --- |
| 空目录、初始目录 | 目录空时显示空状态。初始目录显示版本、宿主兼容范围和后台权限，安装后显示启用状态和模拟记录。 |
| 断网、缓存过期 | 显示最近一次验证的目录与时间，禁用安装和更新。可管理本机已安装项。首次离线且无缓存时显示重试提示。 |
| 下载失败、包校验失败、取消管理员授权 | 分别显示错误，已安装版本及数据保持可读。 |
| 新版健康检查超时 | 保留 0.2.0、启用状态、模拟记录和提醒状态。切换「提供更新」后可以重试。 |
| 提供更新 | 切换到 0.3.0，迁移模拟用量的存储单位。更新前后的用户可见字节数与提醒去重状态一致。 |
| 新版协议不兼容 | 展示新版及不兼容状态，阻止安装或切换。 |
| 普通下架、紧急停用 | 普通下架后原安装保持启用。紧急停用后阻止再次启用，断网重开继续执行停用。 |
| 卸载 | 默认保留记录和规则，重新安装继续使用。只有勾选删除记录与规则才清理数据。 |

测试目录序号按空目录、初始目录、提供更新、协议不兼容、下架和紧急停用依次递增。选回较早场景可以验证重放拒绝。下载失败、取消授权、坏包和健康失败使用同一个更新目录。

测试进程在暂存、已校验、停旧版、备份、切换及健康检查通过这六个持久化阶段分别被强制终止。每次重开后验证旧版本、暂停状态和数据恢复，并完成一次成功重试。验收库的活动版本与迁移数据在最终 SQLite 事务一起切换。通知状态用同一条模拟超标记录验证去重，隔离使用两份不同的应用数据目录验证。跨 Windows 账户 SID 的访问限制仍依赖受信服务端验收。

在真实桌面 WebView 中，已通过 Tauri IPC 跑通安装、离线暂停、健康检查失败回退、更新、保留数据卸载、重新安装、下架、紧急停用与清除数据。默认构建和内部验收版的最大 JS chunk 均为 417,367 字节。

## 隔离 Windows 待验收

接入正式目录与发行包、流式下载与归档解包、跨管理员账户 UAC、真实 SCM 启停、真实 IPC 端身份授权、宿主升级与卸载互斥、NSIS 数据清理及安装包体积，需要可回滚的隔离 Windows 以及第一阶段的权限、ETW 和签名证据。正式流量监控以市场的真机闭环通过为开发入口。[第一阶段验证](PLUGIN_MARKET_PHASE1.md)
