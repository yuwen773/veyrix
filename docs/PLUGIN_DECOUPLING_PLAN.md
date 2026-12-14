# Veyrix 插件与宿主生产解耦方案

2026-12-14 · 执行方案

本文回答三个问题。

1. 当前插件市场和流量监控开发能否阶段收尾。
2. 插件市场、官方插件源码和正式发行物分别放在哪里。
3. 怎样把当前工作树里的独立插件 workspace 推进为真正跨仓库、跨发布节奏的解耦。

当前平台事实、测试证据和未闭合风险仍以
[`PLUGIN_PLATFORM_V1.md`](PLUGIN_PLATFORM_V1.md) 为准。本文只定义生产分仓
目标和执行顺序。

市场签名、缓存、下载、策略和宿主命令的模块细节见
[`PLUGIN_MARKET_PROTOCOL.md`](PLUGIN_MARKET_PROTOCOL.md)。

## 1. 收尾判断

当前可以做一次**技术验证里程碑收尾**。已经成立的边界包括：

- 流量监控的 React 页面、Rust Core、Worker 和 Collector 不再由宿主
  Cargo workspace 编译。
- 宿主通过通用 Plugin Host、受限子 WebView、专用桥和 Named Pipe 加载插件。
- 插件安装、启停、更新、回退、保留数据卸载和彻底卸载已有隔离实机证据。
- 基础宿主中没有静态流量页面、宿主专属流量命令、`market_lab` 或旧预置路径。
- 插件可以自有锁文件、自有 Node 依赖和独立构建命令。

当前不能宣告**生产解耦完成**，原因是：

- 独立插件仓库尚无提交、远端和生产发版历史。
- 官方插件仓库、生产签名目录和正式 GitHub Release 尚未建立。
- 插件已为协议与 IPC 的 vendor 副本建立 SDK `0.1.0`、wire protocol `1`、
  精确 Cargo 版本约束和逐文件哈希基线，但尚未消费正式发布的 SDK 发行物。
- Collector 的 SCM、UAC、LocalSystem 最小权限、多用户和注销重启矩阵未验收。
- 干净 Windows、真实 TUN、校园网回归和 24 至 72 小时稳定性未验收。

建议状态名称使用：

> 插件市场与第一个官方插件已完成独立构建、基础运行边界和首轮源码分仓，
> 正在进入官方发行与生产验收阶段。

## 2. 存放位置

插件相关内容分为七个生命周期层。源码、目录、发行包、安装程序、运行数据
和机器级状态不能混在同一个目录或仓库。

| 生命周期层 | 正式位置 | 是否进入 Git | 当前状态 |
| --- | --- | --- | --- |
| 官方插件源码 | `yuwen773/veyrix-plugins/plugins/<plugin-slug>/`，目录名与稳定插件 ID 分离 | 是 | 已迁入本地独立仓库 `D:\Dev\active\veyrix-plugins`，尚未配置远端 |
| 官方市场目录 | `yuwen773/veyrix-plugins/catalog/<channel>/catalog.json` 与 `catalog.sig` | 是 | 目标静态签名目录，尚未部署 |
| 官方 `.vxp` 发行包 | `yuwen773/veyrix-plugins` 的 GitHub Releases | 否，只保存构建产物 | 尚未发布。当前候选包使用测试签名 |
| 宿主用户级安装程序 | `%LOCALAPPDATA%\Veyrix\Plugins\<id>\versions\<version>\` | 否 | 用户级安装器已实现 |
| 用户状态、数据和配置 | `%LOCALAPPDATA%\Veyrix\Plugins\<id>\state.json`、`data\`、`config\` | 否 | 当前实现 |
| Collector 机器级状态 | `%ProgramData%\Veyrix\Plugins\<id>\collector\` | 否 | 设计位置。完整 SCM/UAC 矩阵未验收 |
| 市场下载缓存 | `%LOCALAPPDATA%\Veyrix\Cache\Plugins\` | 否 | 本地事务缓存、checkpoint、policy 和包缓存已实现，生产上游未部署 |

首个官方插件的稳定 ID 是 `official.traffic-monitor`，源码目录使用短名
`traffic-monitor`。正式对应关系如下。

| 内容 | 路径 |
| --- | --- |
| 官方插件源码 | `yuwen773/veyrix-plugins/plugins/traffic-monitor/` |
| Stable 目录 | `yuwen773/veyrix-plugins/catalog/stable/catalog.json` 与 `catalog.sig` |
| Beta 目录 | `yuwen773/veyrix-plugins/catalog/beta/catalog.json` 与 `catalog.sig` |
| 正式发行包 | `yuwen773/veyrix-plugins` 的 GitHub Releases |
| 用户安装程序 | `%LOCALAPPDATA%\Veyrix\Plugins\official.traffic-monitor\versions\<version>\` |

建议的官方插件仓库最终结构。

```text
veyrix-plugins/
├── .github/
│   └── workflows/
│       ├── verify.yml
│       ├── release.yml
│       └── catalog.yml
├── catalog/
│   ├── beta/
│   │   ├── catalog.json
│   │   └── catalog.sig
│   └── stable/
│       ├── catalog.json
│       └── catalog.sig
├── plugins/
│   └── traffic-monitor/
│       ├── Cargo.toml
│       ├── Cargo.lock
│       ├── package.json
│       ├── package-lock.json
│       ├── plugin.json
│       ├── frontend/
│       ├── rust/
│       ├── scripts/
│       └── tests/
├── schemas/
│   ├── manifest-v1.schema.json
│   ├── catalog-v1.schema.json
│   └── package-v1.schema.json
├── tools/
│   ├── build-package/
│   ├── generate-catalog/
│   └── verify-package/
└── README.md
```

GitHub Release 资产名称应稳定且不覆盖历史版本。

```text
traffic-monitor-1.0.0-windows-x64.vxp
traffic-monitor-1.0.0-windows-x64.vxp.sha256
traffic-monitor-1.0.0-provenance.json
```

`.vxp` 不提交到普通 Git 历史。普通分支只提交源码、版本清单和指向
Release 的目录记录。

## 3. 仓库职责

### 3.1 宿主仓库 `veyrix`

宿主仓库负责通用能力和兼容契约。

- 校园网守护、诊断和桌面壳。
- Plugin Manager、Plugin Host 和受限 WebView。
- `.vxp` 包格式、清单校验、静态目录校验和安装事务。
- Named Pipe 传输、身份校验和通用消息路由。
- 可版本化 Rust SDK、TypeScript SDK、JSON Schema 和 conformance tests。
- 内置公钥与兼容版本范围。
- 通用通知、导航、主题和权限接口。

宿主仓库不负责：

- 流量业务和流量专属 UI。
- 维护官方插件发布目录。
- 签署官方 `.vxp`。
- 保存官方插件源码副本。

### 3.2 官方插件仓库 `veyrix-plugins`

官方插件仓库负责官方插件产品和发行编排。

- 流量监控前端、Core、Worker 和 Collector。
- 插件清单、数据版本和迁移。
- 插件自身测试和可复现构建。
- `.vxp` 打包、签名输入校验和 Release 编排。
- Stable、Beta 目录生成。
- 官方插件文档和变更日志。

### 3.3 SDK 依赖方向

允许的依赖方向只有：

```text
veyrix host workspace
  └── publishes versioned protocol, package, IPC and SDK artifacts
          └── consumed at pinned versions by veyrix-plugins
```

禁止的依赖方向：

```text
veyrix host checkout
  └── path dependency into plugins/traffic-monitor

veyrix-plugins
  └── path dependency back into a local veyrix checkout
```

第一阶段可以发布 Git tag 上的 Rust crates 和 npm tarball。等接口稳定后再发布到
Cargo registry 与 npm registry。无论采用哪种分发方式，插件构建只能解析
明确版本或不可变提交，不能依赖开发机的兄弟目录。

当前独立仓库中的 `plugins/traffic-monitor/rust/vendor/` 是迁移期快照。生产分仓后应改为
消费宿主发布的协议与 IPC 版本。若要离线构建，应在 CI 缓存中执行
`cargo vendor`，不应把长期手抄副本作为唯一真源。

## 4. 运行时 seam

宿主和插件之间保留四个小型 public interface。插件业务变化不应扩大这些 seam。

| Seam | 宿主职责 | 插件职责 | 兼容单位 |
| --- | --- | --- | --- |
| 包与清单 | 校验身份、版本、权限、文件和签名 | 生成完整清单和不可变包 | manifest v1 |
| 生命周期 | 安装、启停、更新、回退、卸载和进程监督 | 处理启动、健康检查和优雅退出 | plugin API v1 |
| 消息桥 | 从受控 WebView 和租约推导插件身份，再路由命令 | 只处理本插件命令 | protocol v1 |
| UI 贡献 | 提供动态导航、主题和受限页面容器 | 提供独立构建的页面 | contribution v1 |

宿主只理解插件身份、版本、包、生命周期、权限、贡献和通用消息，不解析
`traffic.*` 命令含义。Worker 只处理插件自己的业务命令。

通用通知属于下一个必须补深的宿主模块。插件提交目标为插件页面的结构化通知，
宿主负责权限检查、去重、持久化、单实例唤醒和导航。Worker 不应持有桌面
`AppHandle`。

## 5. 官方签名与目录

生产签名材料不进入任何 Git 仓库。

| 材料 | 存放位置 | 权限 |
| --- | --- | --- |
| Stable 私钥 | 受控 CI secret 或硬件密钥服务 | V1 最小范围只启用这一把官方发布密钥，且仅 Release workflow 可读 |
| Beta 私钥 | 暂不创建；若启用独立 Beta，再建立独立受控 CI secret | 仅 Beta workflow |
| 公钥与 key ID | 宿主发布配置和官方插件仓库公开文档 | 可公开 |
| 目录序号检查点 | 先使用受保护分支上的 `catalog/stable` 历史；Beta 单独立项后再建立 | 仅维护者与 Release bot |
| 插件候选包 | GitHub Actions 临时产物 | Release 前短期保留 |
| 正式 `.vxp` | GitHub Release 不可变资产 | 公开发布 |

当前 manifest 与 catalog v1 只表达一个 `publisher.keyId`，宿主也只加载一把
Stable 信任根。因此 V1 的生产最小范围应明确为 **Stable-only、单官方发布
密钥**。如果未来要求 Stable 与 Beta 使用不同密钥，必须先把包发布者身份、
目录签名者和通道信任表拆成独立字段，并补齐错通道、轮换和吊销测试。不能仅
复制两份目录就宣称 Beta 已被安全隔离。

目录更新规则：

1. 每次发布先生成候选 `.vxp` 和 SHA-256。
2. 在隔离安装根验证清单、权限、文件和生命周期。
3. Release workflow 签名包并上传不可变资产。
4. 目录生成器从已上传资产读取大小、哈希和版本，不信任手工输入。
5. 目录序号严格递增，签名后提交到受保护分支。
6. 宿主拒绝旧序号、同序号不同内容、无效签名和超出有效期的目录。
7. 仅续签有效期时先验证旧目录与旧签名，再只替换 `sequence`、
   `issuedAtUnixSeconds`、`expiresAtUnixSeconds` 三个 token，其余载荷逐字节
   保持不变。

首版发布以最终签名包的 SHA-256 作为不可变发行身份。ECDSA 签名包含随机值，
同一源码重建不保证相同 `.vxp` 哈希。可复现门禁约束源码、锁定依赖和包内文件，
最终哈希必须在签名完成后写入目录并通过 Release 校验。

紧急停用只增加目录决定，不修改或删除历史 Release。普通下架阻止新安装与升级，
不强制删除用户已有数据。

## 6. 迁出宿主仓库的执行阶段

### D0 · 基线冻结

目标：

- 固定当前宿主与插件测试结果。
- 保存候选 `.vxp` 哈希和测试签名身份。
- 记录真实服务、旧数据库和安装版只读状态。

验收：

- 当前插件 workspace 可以从自身锁文件构建。
- 宿主在不启动插件的情况下构建。
- 工作树边界和未提交改动清单可复查。

### D1 · 建立本地独立插件仓库

目标：

- 在主仓库目录外建立 `D:\Dev\active\veyrix-plugins`。
- 复制 `traffic-monitor` 源码，排除 `node_modules`、`dist`、`target` 和临时包。
- 初始化仓库和分支，不添加远端。
- 添加官方仓库 README、许可证边界、目录骨架和验证脚本。

验收：

- 独立目录中的插件可以运行全部前端与 Rust 验证。
- 插件源码不引用宿主 checkout。
- 宿主工作树中的原目录此时仍作为迁移对照保留。

### D2 · 消除隐式依赖

目标：

- 删除插件 README、脚本和测试中的宿主相对路径示例。
- 第一阶段以有版本、协议号和逐文件哈希的迁移快照替代手抄 vendor；公开发布
  前再改为固定 Git revision、正式 SDK 包或 registry 版本。
- 将开发机绝对路径测试改为可选环境变量夹具。
- 为 Rust、Node 和 Windows 构建环境设置独立锁文件。
- 添加独立仓库 CI 和本地一键验证脚本。

验收：

- 断开宿主目录或临时重命名宿主 checkout 后，独立插件仓库仍能构建和测试。
- `rg` 不发现 `D:\Dev\...`、`desktop/src` 或宿主 `node_modules` 的构建依赖。
- Rust 与前端均有可复现的 locked build。

### D3 · 宿主停止携带插件源码

目标：

- 从宿主工作树删除 `plugins/traffic-monitor`。
- 从宿主 CI 删除插件源码构建步骤。
- 保留宿主通用包、协议、安装器和测试夹具。
- 增加一个可选跨仓冒烟 workflow，只消费已发布的 `.vxp` 或显式构建产物。

验收：

- 宿主 clean checkout 不包含任何 `official.traffic-monitor` 业务源码。
- 宿主全部 Rust、桌面、前端和安全测试通过。
- 宿主仍可以从外部文件路径安装候选 `.vxp`。
- 删除外部插件仓库不影响宿主构建。

### D4 · 官方目录和 Release 演练

目标：

- 在私有测试通道生成签名目录和测试 Release。
- 接通宿主缓存、下载、哈希校验、目录序号和紧急停用。
- 验证测试签名信任根。
- 先用临时 P-256 密钥演练真实最终 `.vxp`、目录、签名、宿主验签和 provenance。

验收：

- 本地临时密钥 dry-run 必须验证同一最终 `.vxp`、目录和签名，并在结束后删除私钥。
- 客户端从远端目录发现、下载、安装和更新插件是正式远端验收，不属于本地 dry-run。
- 篡改包、旧目录、同序号换内容、无效签名和过期目录全部拒绝。
- 下架与紧急停用的行为可重复。

### D5 · 流量 Collector 生产验收

目标：

- 验证 SCM 安装与升级交接。
- 验证 UAC、LocalSystem 最小权限、多用户和注销重启。
- 验证真实 TUN、代理、IPv6、UDP 和物理网卡行为。
- 核对旧流量数据库迁移、保留和彻底卸载。

验收：

- 服务身份、ACL、权限和安装参数有机器可读证据。
- 任一 Collector 或 Worker 故障都不影响校园网守护服务。
- 旧服务和旧数据库切换有明确回退路径。

### D6 · 干净环境与稳定性

目标：

- 干净 Windows 全新安装宿主。
- 从远端测试目录安装插件。
- 执行完整生命周期和校园网回归。
- 运行 24 至 72 小时稳定性测试。

验收：

- 宿主基础包不包含插件文件和进程。
- 安装、更新、回退、暂停、恢复、保留数据卸载和彻底卸载全部通过。
- CPU、内存、句柄、磁盘缓存和 Worker 重启次数处于预算内。
- 校园网认证、重连和诊断无回归。

## 7. 当前执行顺序

本轮已经完成 D0、D1 和 D3 的首轮执行，D4 的本地签名目录、真实资产
conformance、完整 release dry-run、目录续签、缓存、下载、市场安装、前端
市场页和离线停用链路也已完成。D2 已完成可追溯的离线 SDK baseline，仍需在
宿主提交和 SDK 发行后把 vendor path 替换为固定 revision 或正式 registry
版本。D4 的公开仓库、生产密钥、Release、上传后回读和干净 Windows 远端演练
仍未执行。

| 顺序 | 工作项 | 完成证据 |
| --- | --- | --- |
| 1 | 落盘本方案 | 已完成，本文与主文档互链 |
| 2 | 建立 `D:\Dev\active\veyrix-plugins` 本地仓库 | 已完成，`main` 已初始化且未配置远端 |
| 3 | 复制流量插件并排除构建产物 | 已完成，独立仓库包含迁移源码、独立锁文件、vendored 契约快照和新增治理文件；`node_modules`、`dist`、`target` 与 `.vxp` 均被忽略 |
| 4 | 在独立仓库执行前端和 Rust 验证 | 已完成，前端 7 项、Rust 48 项通过且 2 项按设计忽略；fmt 和严格 Clippy 通过 |
| 5 | 修复独立仓库的宿主相对路径 | 已完成首轮，仓库检查脚本无命中。vendor SDK 已有版本、协议、精确 Cargo 约束和哈希 baseline，正式发行版本仍待替换 |
| 6 | 从宿主工作树删除源码 | 已完成，宿主和独立插件测试在删除前均已通过 |
| 7 | 签名目录与缓存协议 | 已完成，签名域、catalog v1、checkpoint 和离线 policy 测试通过 |
| 8 | 宿主市场安装链路 | 已完成本地实现，主窗口命令、受控下载、包一致性校验和紧急停用已接入 |
| 9 | 官方目录工具链 | 已完成本地生成、签名、验签和篡改拒绝测试 |
| 10 | 启动安全与升级兼容复验 | 已完成，缓存丢失 fail-closed、持久 Worker 受限清理和宿主兼容性复验通过；独立复审剩余 P0/P1 均为 0 |
| 11 | 真实 release asset conformance | 已完成，实际 `.vxp`、catalog、signature 通过宿主验证，catalog、签名和包内容篡改均被拒绝 |
| 12 | 完整本地 release dry-run | 已完成，临时 P-256 密钥走通构建、打包、目录签发、宿主验收和 provenance，随后删除私钥 |
| 13 | 签名目录续签 | 已完成，旧 pair 先验签，只修改三个顶层整数 token，releases/URL/权限/下架信息逐字节保留；失败不改已有 pair |

本地独立仓库只是一次源码边界迁移，不等于 GitHub 仓库创建、推送或正式发布。
外部远端、生产密钥和 Release 发布仍需单独授权。

### 7.1 本轮执行记录

| 检查 | 结果 |
| --- | --- |
| 独立仓库 | `D:\Dev\active\veyrix-plugins`，`main`，无远端、无提交 |
| 产品版本源 | `plugin.json` 与 `package.json` 为 `1.0.0`，构建脚本拒绝版本不一致 |
| Worker-only 打包 | `1,034,203` 字节，SHA-256 `e04207174cdef4bb0114cecec1f43a7e05e3c7ffd5a702ada453f3f1ce1db6e3`，manifest SHA-256 `719c3300386d7987e684c0b45025010ee9cb749e7dca5f4fc737cd3270d8126b` |
| 完整打包 | `1,215,946` 字节，SHA-256 `0abf7be3c6436465c575b46db742f5172b30e470d7832923dceb7c85c0ecbff4`，manifest SHA-256 `bb7d4cda49ac60124677bcb896bf35efecacdca52f7aab8270dcb8cd95237a2f` |
| 跨仓安装 | 宿主安装器在隔离根接受完整包，安装为启用态 `official.traffic-monitor 1.0.0` |
| 真实验签 conformance | 独立仓库构建带签名的真实 `.vxp`，宿主 `VerifiedPackage::verify` 与 `VerifiedCatalog::open_detached` 同时通过；catalog payload 和包内资源篡改均被拒绝 |
| 内容复现 | 连续两次构建得到相同 manifest SHA-256、相同 ZIP 条目顺序和固定时间戳；ECDSA 随机签名使最终包 SHA-256 不同，清单和内容摘要保持一致 |
| SDK baseline | IPC 与 protocol 的 vendored 文件由 `SOURCE.sha256` 固定，`SDK_COMPATIBILITY.json` 绑定 SDK `0.1.0` 和 wire protocol `1`；验证脚本检查精确 Cargo 约束，并拒绝 crate 版本、协议版本、文件篡改、缺失、额外文件和依赖版本漂移 |
| Release asset conformance | `tools/test-release-asset-conformance.ps1` 使用实际 `.vxp`、`catalog.json`、`catalog.sig` 调用固定宿主验证器；payload、signature 和包内容篡改均被拒绝 |
| 本地 release dry-run | 临时 P-256 密钥完成前端、Rust、Worker/Collector release build、包内容复现、最终包、目录签发、宿主验收和 provenance；目录中无私钥残留 |
| dry-run 最终包 | `1,215,953` 字节，SHA-256 `4650a94bc07aa55955abb09d7c59587aa3fafdf22e06ed7a17120a6519ecd427`，manifest SHA-256 `f807b77ba5d168a25e0d15bdfa550e5a620a7990b7263bd0fe6045453ab251d1` |
| dry-run 目录 | SHA-256 `6f3e989e2ee45942f535139e9c2dae7e43938a7479bf1b4ea4657c6ffc7638db`；签名 SHA-256 `e41b23375c3a4e078086641d6b6fea71c4e85d6d9672d2b2e6ca054f754981f7` |
| 目录续签 | 正常刷新、原位刷新、紧凑 JSON、损坏输入、错误通道/key ID/公钥/私钥、超长有效期、并发拒绝、发布前变更检测、发布后双文件回滚和空目标故障清理均通过；目标已有更高 sequence、不同 payload、不同 channel 或不同 key ID 时拒绝且双文件不变 |
| 宿主源码 | `plugins/traffic-monitor`、Cargo 排除项和宿主 CI 插件步骤已删除 |
| 防回流 | 宿主 CI 的 `Test-PluginSourceBoundary.ps1` 已拒绝插件源码目录和构建路径 |
| 清单契约 | Worker-only 与完整包均通过 `manifest-v1.schema.json`，三类非法打包输入均被拒绝 |
| 签名边界 | 早期 Worker-only 与完整包使用 `local-test-v1`；后续 dry-run 使用 `release-dry-run-v1`。两者都不构成生产签名或 Release 证据 |
| 宿主最终回归 | `cargo test --workspace --locked --offline` 307 项通过；桌面普通和 feature 测试均为 78 项通过；前端 13 项通过；workspace 严格 Clippy 和 `cargo fmt --all -- --check` 通过 |
| 插件最终回归 | 前端 7 项、Rust 48 项通过且 2 项按设计忽略；fmt 和严格 Clippy 通过 |

## 8. 删除测试

以下删除测试用于证明 seam 真正成立。

| 临时删除或断开 | 预期结果 |
| --- | --- |
| 插件仓库 | 宿主仍可构建、启动和运行校园网功能 |
| 宿主 checkout | 插件仓库在依赖已还原的情况下仍可构建和测试 |
| 插件业务命令 | 宿主只出现结构化未知命令错误，不增加业务分支 |
| 单个插件包 | Host 移除对应入口，其他插件和守护服务不受影响 |
| 远端目录 | 宿主继续管理本地已安装版本，并显示离线状态 |

如果断开某一侧会迫使另一侧增加专属代码，说明 seam 尚未成立。

## 9. 完成定义

生产解耦完成必须同时满足：

- 宿主 Git 仓库不包含流量监控业务源码。
- 插件在独立仓库使用独立 lock 文件、CI 和发布版本。
- 新插件版本发布不需要重新构建宿主。
- 宿主只从版本化 SDK 和 `.vxp` 消费插件。
- 正式目录、Release、签名和公钥链路可验证。
- 基础宿主在没有插件时无插件文件、进程、WebView 或服务。
- 插件任何可恢复故障都不影响校园网自愈。
- 干净 Windows、完整 Collector 和校园网回归通过。

只有一个或多个官方插件源码仍被宿主构建引用、仍依赖宿主相对路径，或发布插件
必须修改宿主业务代码时，均不能标记为完成。
