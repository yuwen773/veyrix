# Veyrix 插件市场协议与落地

2026-12-14

本文是[插件与宿主生产解耦方案](PLUGIN_DECOUPLING_PLAN.md)的市场分模块说明。
状态以[插件平台 V1](PLUGIN_PLATFORM_V1.md)的验收段落为准。

## 1. 当前结论

本地宿主已经具备签名目录、序号检查点、离线策略、受控下载、包一致性校验和
市场安装命令。独立插件仓库已经具备目录 schema、生成、签名、验签、真实最终
资产 conformance、本地 release dry-run、provenance、目录续签和篡改拒绝测试。

当前仍不能宣告生产市场完成。官方 GitHub 仓库、生产签名密钥、正式目录、
GitHub Release 上传回读、干净 Windows 远端安装、Collector 和真实校园网回归
尚未执行。

V1 的最小生产范围是 Stable-only、单官方发布密钥。当前 manifest、catalog 和
宿主都只携带一个 `publisher.keyId`，因此不能把同一协议简单复制成两把钥匙来
宣称 Beta 隔离。独立 Beta 需要另行拆分包发布者与目录签名者角色，并实现分
通道目录、缓存和信任表。

## 2. 内容放在哪里

| 内容 | 正式位置 | Git 或运行数据 |
| --- | --- | --- |
| 官方插件源码 | `yuwen773/veyrix-plugins/plugins/<plugin-slug>/`，目录名与稳定插件 ID 分离 | Git |
| 稳定目录 | `veyrix-plugins/catalog/stable/catalog.json` | Git |
| 稳定目录签名 | `veyrix-plugins/catalog/stable/catalog.sig` | Git |
| Beta 目录 | `veyrix-plugins/catalog/beta/` | Git |
| 官方 `.vxp` | `yuwen773/veyrix-plugins` GitHub Release 资产 | Release，不进入普通 Git |
| 宿主安装程序 | `%LOCALAPPDATA%\Veyrix\Plugins\<id>\versions\<version>\` | 用户运行数据 |
| 插件状态与数据 | `%LOCALAPPDATA%\Veyrix\Plugins\<id>\state.json`、`data\`、`config\` | 用户运行数据 |
| Collector 机器状态 | `%ProgramData%\Veyrix\Plugins\<id>\collector\` | 机器运行数据 |
| 市场可信缓存 | `%LOCALAPPDATA%\Veyrix\Cache\Plugins\stable\` | 用户运行数据 |
| 市场包缓存 | `%LOCALAPPDATA%\Veyrix\Cache\Plugins\stable\packages\` | 用户运行数据 |

市场缓存不保存安装事实。已安装版本、启用状态、回滚版本和数据保留仍由
`PluginManager` 的 `state.json` 管理，避免形成第二套安装状态源。

## 3. 签名信封

目录使用与插件清单相同的 P-256 验证实现，但使用独立签名域。

```text
veyrix-plugin/manifest/v1\0
veyrix-plugin/catalog/v1\0
```

`catalog.sig` 是以下 JSON 信封。

```json
{
  "key_id": "official-stable-v1",
  "payload": "<catalog.json bytes in standard base64>",
  "signature": "<64-byte raw r||s in lowercase hex>"
}
```

宿主必须按以下顺序验证。

1. 限制 `catalog.json` 和 `catalog.sig` 的字节上限。
2. 严格解析信封，拒绝未知字段。
3. 根据固定信任表找到 `key_id`。
4. 使用 catalog domain、key ID 和 base64 payload 文本计算摘要。
5. 验证 P-256 签名。
6. base64 解码 payload，并与单独下载的 `catalog.json` 逐字节比较。
7. 校验 catalog 的 `publisher.keyId` 与信封 `key_id` 相等。

签名域分离用于阻止插件清单和目录签名被交叉复用。

## 4. 目录 v1

目录字段使用 camelCase，未知字段直接拒绝。

```json
{
  "schemaVersion": 1,
  "channel": "stable",
  "sequence": 42,
  "issuedAtUnixSeconds": 1797220800,
  "expiresAtUnixSeconds": 1797480000,
  "publisher": {
    "id": "official.veyrix",
    "keyId": "official-stable-v1"
  },
  "plugins": [
    {
      "id": "official.traffic-monitor",
      "name": "流量监控",
      "summary": "查看应用流量和历史事件",
      "description": "由 Veyrix 官方维护的流量监控插件。",
      "minimumVersion": "1.0.0",
      "blockedVersions": ["1.0.1"],
      "releases": [
        {
          "version": "1.0.2",
          "availability": "available",
          "compatibility": {
            "minHost": "0.4.0",
            "maxHostExclusive": "0.5.0",
            "minProtocol": 1,
            "maxProtocol": 1,
            "platforms": [
              {
                "os": "windows",
                "architecture": "x86_64"
              }
            ]
          },
          "permissions": [
            "network_traffic_observe",
            "background_run"
          ],
          "packageUrl": "https://github.com/yuwen773/veyrix-plugins/releases/download/traffic-monitor-v1.0.2/traffic-monitor-1.0.2-windows-x64.vxp",
          "packageBytes": 1215946,
          "packageSha256": "<64 lowercase hexadecimal characters>"
        }
      ]
    }
  ]
}
```

目录约束如下。

- `sequence > 0`
- 有效期最长 7 天
- 签发时间不能领先本机时间超过 5 分钟
- 插件 ID、版本和 blocked version 不重复
- release 不含 SemVer build metadata
- 包大小不超过 512 MiB
- 包 SHA-256 固定为 32 字节
- 包 URL 只允许 HTTPS，禁止 IP literal、凭据、端口、query 和 fragment
- 平台只允许 Windows
- 权限和平台列表不重复

过期目录不能授权新的安装或升级，但仍保留最近一次可信停用策略。

## 5. 宿主缓存

```text
%LOCALAPPDATA%\Veyrix\Cache\Plugins\
├── stable\
│   ├── catalog.json
│   ├── catalog.sig
│   ├── checkpoint.json
│   ├── policy.json
│   ├── catalog.lock
│   └── packages\
│       ├── <sha256>.part
│       └── <sha256>.vxp
└── beta\
    └── ...
```

`checkpoint.json` 保存 channel、最高已接受 sequence 和 `catalog.json` 的
SHA-256。较低序号返回回放错误。相同序号与相同摘要可幂等接受。相同序号与
不同摘要返回冲突。

`policy.json` 保存经过签名目录产生的最低版本、blocked versions 和 release
availability。新目录省略某个插件时，旧策略条目会保留，避免目录删项自动解除
安全限制。

目录四文件在同一事务中提交。进程使用独占锁，写入先进入 staging，再通过
journal 和 commit marker 替换。中断恢复时回退到上一个完整快照。包先写入
`<sha256>.part`，长度和摘要验证通过后才原子重命名为 `.vxp`。

## 6. 刷新与安装

宿主命令只允许 `main` WebView 调用。

```text
plugin_market_snapshot()
plugin_market_refresh(force)
plugin_market_install(pluginId, version, enable)
```

刷新不使用插件生命周期的互斥锁。在线刷新流程如下。

1. 下载 `catalog.json` 和 `catalog.sig`。
2. 验证 detached payload、签名、channel、有效期、URL 和 schema。
3. 与缓存 checkpoint 比较 sequence 和 payload digest。
4. 生成 policy，并事务提交四份目录文件。
5. 从可信缓存重新加载并再次验签。
6. 更新宿主内存 policy。
7. 对已安装的 blocked 或低于最低版本的插件执行紧急停用。

安装流程如下。

1. 从当前可信缓存中精确选择插件 ID 和版本。
2. 拒绝过期目录、下架版本、blocked 版本、低于最低版本和不兼容版本。
3. 下载包到临时 `.part` 文件，限制响应大小并计算 SHA-256。
4. 交由市场 store 再次执行长度和摘要校验，原子写入最终包缓存。
5. 使用现有 `.vxp` 验证器校验包内签名清单、文件全集和压缩边界。
6. 比较目录与包内 manifest 的 ID、版本、publisher、key ID、兼容范围和权限。
7. 再次读取可信目录，确认安装期间 sequence、包大小和包摘要没有变化。
8. 获取插件生命周期锁，复用现有安装事务、Collector 和 Worker 流程。

正常下载、缓存和远端校验期间不持有生命周期锁，其他插件的启停不被长时间阻塞。

## 7. 停用语义

| 状态 | 新安装 | 升级 | 启动、启用、回退、打开 |
| --- | --- | --- | --- |
| `available` | 允许 | 允许 | 允许 |
| `delisted` | 拒绝 | 拒绝 | 允许已有安装 |
| `blockedVersions` | 拒绝 | 拒绝 | 拒绝对应版本 |
| 低于 `minimumVersion` | 拒绝 | 拒绝 | 拒绝 |
| 目录过期 | 拒绝 | 拒绝 | 不产生新的安全解除 |
| 不兼容 | 拒绝 | 拒绝 | 由现有宿主兼容检查拒绝 |

紧急停用按以下顺序执行。

1. 关闭插件子 WebView。
2. 注销 Worker router。
3. 请求 Collector pause。
4. 将插件持久化为 disabled。
5. 移除已发布的插件页面资源。

即使 WebView、Worker、Collector 或页面清理中某一项失败，也不能把 blocked 插件
重新恢复为运行状态。离线重启继续读取最近可信 policy。

## 8. 官方仓库工具

`veyrix-plugins` 提供以下工具。

```text
schemas/catalog-v1.schema.json
tools/catalog-common.ps1
tools/generate-catalog.ps1
tools/sign-catalog.ps1
tools/verify-catalog.ps1
tools/refresh-catalog.ps1
tools/test-catalog-tools.ps1
tools/test-catalog-refresh.ps1
tools/test-release-asset-conformance.ps1
tools/test-release-dry-run.ps1
```

生成器从最终 `.vxp` 读取大小和 SHA-256，并从包内 manifest 读取 publisher、
key ID、兼容范围和权限。签名私钥路径只从调用参数或 CI secret 获取，不能进入
仓库。

当前工具测试生成的数据如下。

| 项目 | 值 |
| --- | --- |
| 插件 | `official.traffic-monitor 1.0.0` |
| 包大小 | `1,215,946` 字节 |
| 包 SHA-256 | `0abf7be3c6436465c575b46db742f5172b30e470d7832923dceb7c85c0ecbff4` |
| 目录 payload | `1,434` 字节 |
| 目录 SHA-256 | `f53e5fbdbdc0581821d806c4608cc1997527bdb51d3e5518c67d8b19f3e4ee1d` |
| 测试目录 sequence | `1` |

这些数据来自本地测试签名 `local-test-v1`，不能作为生产发行证据。

## 9. 配置

正式构建通过以下编译期环境变量配置官方目录基址和 P-256 公钥。

```text
VEYRIX_PLUGIN_CATALOG_BASE_URL
VEYRIX_PLUGIN_TRUST_KEY_ID
VEYRIX_PLUGIN_TRUST_KEY_COORDINATES
```

Debug 构建可临时使用以下运行期变量做隔离验收。

```text
VEYRIX_PLUGIN_CATALOG_BASE_URL
VEYRIX_PLUGIN_CACHE_ROOT
VEYRIX_PLUGIN_USER_ROOT
VEYRIX_PLUGIN_TRUST_KEY_ID
VEYRIX_PLUGIN_TRUST_KEY_COORDINATES
```

生产目录默认位置如下。

```text
https://raw.githubusercontent.com/yuwen773/veyrix-plugins/main/catalog/stable
```

包下载只允许 GitHub Release 相关 HTTPS 主机。重定向最多三次，每一跳重新检查
scheme、host、凭据、fragment 和大小限制。

## 10. 当前未完成

- 创建并公开 `yuwen773/veyrix-plugins`。
- 配置 Stable-only 生产密钥，并发布固定公钥；独立 Beta 单独立项。
- 发布带测试签名或生产签名的官方 `.vxp` Release。
- 在受保护分支部署正式 `catalog.json` 与 `catalog.sig`。
- 从干净 Windows 通过真实远端目录完成安装、更新、回退、停用和离线恢复。
- 验证 GitHub Release 的真实重定向、代理、断网、超时和缓存修复。
- 完成 Collector SCM、UAC、LocalSystem、多用户、注销重启和真实校园网回归。
- 完成 24 至 72 小时资源、缓存和稳定性验收。
