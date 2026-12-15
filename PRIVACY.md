# Privacy Policy / 隐私政策

Effective Date / 生效日期：2026-12-15

## English

**Veyrix** is an open-source, local-first Windows network recovery service and desktop application.

- **No Telemetry or Analytics**: Veyrix does not collect, track, or transmit usage analytics, crash telemetry, device identifiers, or browsing history to the maintainer or any third party.
- **Local-Only Credentials**: Campus network credentials entered by the user are encrypted locally using Windows DPAPI (`CRYPTPROTECT_LOCAL_MACHINE`) and stored inside a restricted system directory (`C:\ProgramData\Veyrix\private`, readable only by `SYSTEM` and `Administrators`). Credentials are never logged, never included in diagnostic exports, and never sent anywhere except directly to the user's configured campus portal over the local campus Wi-Fi interface.
- **Local Recovery History**: Connection recovery events are stored locally in a SQLite database for up to 14 days and never leave the device.
- **Optional Network Requests**:
  - Campus portal login and connectivity probes communicate only with the configured campus portal and standard public connectivity probe endpoints over the local Wi-Fi adapter.
  - Desktop update checks and the official plugin catalog (when triggered) perform read-only HTTPS requests to GitHub (`api.github.com`, `raw.githubusercontent.com`, `github.com`) without sending personal data.
- **Optional Plugins**: Official plugins (such as Traffic Monitor and Remote Dev Launcher) store their own data locally under `C:\ProgramData\Veyrix\Plugins` or the user's local application data directory and do not transmit data off-device.

For questions or security reports, please open an issue at <https://github.com/yuwen773/veyrix/issues>.

---

## 中文

**Veyrix** 是一款开源、本地优先的 Windows 校园网守护服务与桌面客户端。

- **零遥测与零统计**：Veyrix 不收集、不追踪、不向维护者或任何第三方上报使用统计、设备标识、崩溃遥测或浏览记录。
- **凭据仅本地加密保存**：用户录入的校园网账号密码仅通过 Windows DPAPI（`CRYPTPROTECT_LOCAL_MACHINE`）加密后保存在受限目录（`C:\ProgramData\Veyrix\private`，仅 `SYSTEM` 与 `Administrators` 可访问），绝不写入日志、状态快照或脱敏诊断包，仅在校园网认证时直连用户配置的校内门户。
- **恢复历史仅留本机**：14 日断网恢复历史仅存于本地 SQLite 数据库，不上传云端。
- **只读联网请求**：除校园网门户认证与连通性探测外，桌面端仅在检查更新或拉取官方插件目录时向 GitHub 发起不含个人信息的只读 HTTPS 请求。
- **官方插件数据**：流量监控、远程开发启动器等官方插件产生的数据均仅保存在本机目录，不向外传输。

如有疑问或安全反馈，请通过 <https://github.com/yuwen773/veyrix/issues> 联系维护者。
