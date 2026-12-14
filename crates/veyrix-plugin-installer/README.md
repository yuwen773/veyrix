# veyrix-plugin-installer

首版官方签名 `.vxp` 插件的用户级安装事务库。宿主负责提供经过确认的
P-256 信任根，安装器只接受 `veyrix-plugin-package` 已验证的包。

## 目录

```text
%LOCALAPPDATA%\Veyrix\Plugins\
├── <plugin-id>\
│   ├── state.json
│   ├── versions\<version>\
│   ├── data\
│   └── config\
├── .staging\
└── .transactions\
```

根目录、插件目录、版本目录和状态文件使用受保护 DACL，只授予当前用户和
`SYSTEM` 完全控制。插件 ID、每个包文件路径、版本目录和状态路径均经过
Windows 路径检查。程序目录及状态文件的重解析点被拒绝。

## 事务

安装按以下顺序执行：

1. 完整验证签名、文件全集、大小和 SHA-256。
2. 验证宿主版本、协议和 Windows 架构。
3. 在 `.staging` 下创建私有目录并写入已验证明文文件。
4. 将目录切换到 `versions\<version>`。
5. 原子替换 `state.json`。
6. 删除事务日志。

目录切换后、状态提交前失败会删除新版本并保留旧状态。状态提交后中断时，
下一次打开管理器的恢复扫描识别已提交事务并保留新版本。更新成功后旧版本
仍保留，`rollback` 可恢复到上一个已记录版本。

## 调用边界

- `install_package` 和 `install_bytes` 只做安装，不启动或停止 Worker 和
  Collector。调用方必须先停止旧进程，再在新版本上执行健康检查。
- 健康检查失败时调用 `rollback`。版本和启用状态可恢复；插件自己的数据库
  迁移必须在 Worker 的迁移事务中保持可逆，或由后续数据备份层补足。
- `uninstall(id, false)` 保留 `data` 和 `config`，`uninstall(id, true)` 删除
  二者。
- 信任公钥不编译进本 crate。生产公钥必须由宿主的正式发布配置提供，测试使用
  运行时生成的临时 P-256 密钥。
