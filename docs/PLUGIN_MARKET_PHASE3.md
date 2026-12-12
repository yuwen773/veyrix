# 流量监控插件第三阶段

内部验收目录提供「流量监控」`0.1.0`。从「插件 › 发现」安装，在「插件 › 已安装」点击「打开」。桌面页面、Tauri 命令和 SQLite 统计逻辑直接运行，市场所用的签名包和流量来源均为受控验收样例。

## 验收路径

1. 打开「今天」，选择上传较高的小时。应用排行按上传量显示 `magpie.exe`、代理及其他样例进程，每行同时显示上传和下载。网卡表单独显示 Wi-Fi 与 TUN，顶部只汇总物理网卡计数。
2. 切到「近 7 天」并选择一个未覆盖的小时。应用和网卡分别显示覆盖分钟数，未覆盖窗口显示「缺少数据」。完整采集且没有流量的分钟按零流量处理。
3. 新增 `magpie.exe` 上传提醒，阈值设为 `100 MiB`。保持「上传突增」，点击「推进 1 分钟」，核对第一条模拟提醒，再推进一次，提醒计数应保持一条。也可以选择 Wi-Fi 或 TUN、上传或下载。
4. 返回「已安装」暂停插件，再打开流量监控。历史和规则仍可查看，模拟采集操作暂停。恢复后从当前窗口接续，间隔由覆盖统计显示。
5. 默认卸载并重新安装，核对保留的记录、规则与提醒去重状态。清空记录保留规则，卸载时明确勾选删除记录与规则则清理本插件的数据。

真实桌面 WebView 已验证安装、时间范围切换、缺口展示、提醒去重、暂停、保留数据重装和清空记录。异常小时显示 `magpie.exe` 上传约 450 MiB、代理约 447 MiB，物理 Wi-Fi 网卡上传约 465 MiB，均来自同一组受控样例。连续两次上传突增产生一条提醒，保留数据重装后仍可查看，清空记录后规则继续存在。网卡下载提醒和卸载清理规则由 Rust 测试验证。

## 统计与存储

- 每个来源按 UTC 分钟存储已完成的汇总，页面用本地时间展示。应用与网卡分别存储覆盖记录，网卡汇总排除虚拟 TUN，应用和代理进程仍各显示自身计数。
- 每条规则只有取得目标来源连续 60 个完整分钟才比较阈值。超出阈值写入一条提醒，完整窗口回到阈值或以下才重新计次。SQLite 保存评估位置和当前超标状态。对已评估分钟的迟到汇总采用替换语义，可以修正历史和未来窗口，并避免对已评估窗口重复提醒。
- 记录按实际时间滚动保留 14 × 24 小时。边界分钟超出时整分钟剔除。恢复、重装或查看前执行清理。清空覆盖、用量和提醒历史在同一个 SQLite 事务完成，规则及去重状态继续保存。
- 验收数据位于当前用户的 `com.yuwen773.veyrix.traffic-lab` 应用数据目录。库中保存字节汇总、覆盖、规则和提醒状态，诊断导出沿用宿主现有字段。

## 构建与验证

使用 PowerShell 7，在仓库根目录执行。内部验收版使用独立应用标识。

```powershell
npm.cmd --prefix desktop ci --offline --no-audit --no-fund
npm.cmd --prefix desktop run verify
cargo test --locked --offline -p veyrix-desktop --features market-lab --bin veyrix-desktop --test market_spike --example market_etw_spike
npm.cmd --prefix desktop run build -- --mode traffic-lab
$trafficPreviousTauriConfig = $env:TAURI_CONFIG
try {
  $env:TAURI_CONFIG = '{"identifier":"com.yuwen773.veyrix.traffic-lab"}'
  cargo build --locked --offline -p veyrix-desktop --features market-lab --bin veyrix-desktop
} finally {
  $env:TAURI_CONFIG = $trafficPreviousTauriConfig
  npm.cmd --prefix desktop run build
}
.\target\debug\veyrix-desktop.exe
```

## 正式插件待验收

实际 ETW 字节口径与进程身份、直连／系统代理／TUN 的受控流量误差、服务运行身份、跨 SID 数据隔离、退出桌面后持续采集、登录会话中的 Windows 通知以及官方发行签名与安装，仍需隔离 Windows 验证。相应条件见 [第一阶段验证](PLUGIN_MARKET_PHASE1.md) 与 [第二阶段验证](PLUGIN_MARKET_PHASE2.md)。
