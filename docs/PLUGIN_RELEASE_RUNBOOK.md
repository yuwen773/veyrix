# Veyrix 官方插件发布 Runbook

2026-12-14 · 模板状态

本文定义官方插件从源码到签名目录的发布步骤。当前没有生产密钥、公开仓库或正式 Release，因此以下步骤尚未执行。

## 1. 权限与密钥

- V1 最小生产范围是 Stable-only，并只使用一把官方发布密钥。该密钥位于受控
  CI secret 或硬件密钥服务，不进入 Git、构建缓存或日志。
- 当前包 manifest、catalog 和宿主信任根只表达一个 `publisher.keyId`。在协议
  增加包发布者、目录签名者和通道信任表之前，不创建公开 Beta 信任根。
- 只有受保护的 Release workflow 能读取对应私钥。
- 宿主源码内置公钥和 Key ID，发布前核对二者与目录一致。
- Release 人、审批人、目录维护人和密钥轮换人必须有独立审计记录。

## 2. 候选构建

1. 从干净工作树检出固定提交，确认分支保护、无未跟踪源码和无本地绝对路径依赖。
2. 核对 `plugin.json`、`package.json`、`package-lock.json`、`Cargo.toml` 与 `Cargo.lock` 的版本和锁文件。
3. 使用固定 Rust、Node 和 Windows SDK 工具链执行前端、Rust、Clippy、打包和目录工具测试。
4. 构建 Worker 和 Collector，记录编译器版本、目标三元组和二进制 SHA-256。
5. 使用固定 ZIP 条目顺序和时间戳生成 `.vxp`，记录 `manifestSha256` 和最终包 SHA-256。
6. 在独立目录重建一次。要求 manifest 字节和内容摘要相同。ECDSA 签名包含随机值，最终包 SHA-256 不要求相同。
7. 先运行 `tools/test-release-dry-run.ps1`，用临时 P-256 密钥验证同一最终
   `.vxp`、目录、签名、固定宿主 verifier 和 provenance。该步骤只证明本地
   工具链，不产生生产密钥或 Release 证据。

## 3. 宿主验收

发布前必须在宿主工作树运行两层验证。

1. 宿主 `VerifiedPackage::verify` 打开真实 `.vxp`，验证 manifest 签名、文件全集、哈希、路径、入口、压缩边界和大小。
2. 宿主 `VerifiedCatalog::open_detached` 验证 catalog 签名、payload 逐字节一致性、有效期、信道、序号和兼容范围。
3. 保留固定 checkpoint，验证旧序号、同序号不同内容和跨信道复制被拒绝。
4. 篡改 catalog payload 和包内至少一个资源，确认两者都被拒绝。
5. 对即将上传的精确资产运行 `tools/test-release-asset-conformance.ps1`。

只验证 manifest JSON 元数据不构成包验收。

## 4. Release 资产

1. 先创建不可变 GitHub Release 并上传最终 `.vxp`。
2. 从已上传资产重新下载，记录服务端返回的长度和 SHA-256。
3. 使用下载后的资产重新执行宿主包验证。
4. 生成资产名称稳定的 `.sha256` 和 provenance 记录。
5. 禁止覆盖同名历史资产。替换版本必须使用新 Release 资产并要求目录显式替换。

## 5. 目录发布

1. 从已回读 Release 资产生成 catalog，不从本地未上传文件抄写大小和哈希。
2. 严格递增 sequence。新目录少于七天内到期，超过时使用
   `tools/refresh-catalog.ps1` 重新签发。
3. 使用对应信道私钥签名 `catalog.json`，生成独立 `catalog.sig` 信封。
4. 运行 catalog 验签和篡改拒绝测试。
5. 将 `catalog.json` 与 `catalog.sig` 通过受保护分支发布，保留旧序号检查点。
6. 写入后从公开 URL 回读两份文件和 Release 资产，执行一次真实客户端刷新。

仅续签目录时，旧 `catalog.json` 与 `catalog.sig` 必须先通过验签。刷新工具
只替换 `sequence`、`issuedAtUnixSeconds`、`expiresAtUnixSeconds` 三个顶层
整数 token，release、URL、权限、availability 和 blocked versions 必须逐字节
不变。staging pair 验证通过后才发布，发布后再次验签。正常失败必须保持旧
pair 不变。刷新工具在输出目录独占打开 `.catalog-refresh.lock`，这种文件句柄
锁能阻止解析到同一锁文件的协作式并发刷新；写入前还会比较目标 pair 与启动
快照。目标目录已有 pair 时，该 pair 必须在请求的 channel 和 key ID 下验签
通过，且 `catalog.json` 与源 payload 逐字节一致。独立输出目录因此只能为空
或为源 pair 的完全副本，不能用源 sequence 覆盖不同内容、不同 channel、不同
key ID 或更高 sequence 的目标。发布后验签失败时恢复两份旧文件并在工具内部
再次验签。快照比较不构成对非协作写入者的原子 compare-and-swap，正式远端仍
应通过单一 Git commit 或不可变 sequence 目录发布，不能用双文件本地写入代替
CDN 原子性设计。

## 6. 发布后检查

- 客户端显示正确 sequence、有效期、版本、大小和哈希。
- 新装、更新、回退、普通下架和紧急停用的行为符合协议。
- 断网时使用最近可信目录，损坏缓存不能静默解除安全限制。
- 已安装但被 blocked 或低于最低版本的插件被停止。
- Collector 和 Worker 故障不影响校园网守护。
- 日志不包含私钥路径、公钥坐标、凭据、端点或用户敏感信息。

## 7. 失效与轮换

- 私钥泄漏时立即停止该 Key ID 的新发布，发布带新公钥的宿主更新和签名目录。
- 错误包使用定向 blocked version，不删除历史 Release。
- 错误目录用更高 sequence 修正，不覆盖旧目录文件。
- 目录丢失或损坏时从受保护历史和 Release 资产重建，并保持 sequence 不回退。
- 每次事故记录影响版本、时间范围、客户端动作、回退结果和后续密钥状态。

## 8. 当前未执行项

- 创建并保护 `yuwen773/veyrix-plugins` 远端。
- 建立 Stable-only 的生产密钥和公钥发布流程；独立 Beta 单独立项。
- 发布首个正式 Release 与签名目录。
- 在干净 Windows 上完成真实远端安装、更新、回退、停用和离线恢复。
- 完成 Collector、SCM、UAC、真实校园网和 24 至 72 小时稳定性验收。
