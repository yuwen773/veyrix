# Veyrix 签名与证书指南

Veyrix 的发版安全体系由两套彼此独立的签名组成：**插件平台信任根（ECDSA P-256）**与 **Windows 安装包代码签名（Authenticode）**。

## 1. 插件平台生产签名（ECDSA P-256 · `official-v1`）

用于验证官方 `.vxp` 插件包与 `catalog/v2/stable` 目录的完整性与来源，不依赖第三方 CA。

- **Key ID**：`official-v1`
- **公钥坐标（64 字节未压缩 X||Y，十六进制）**：
  `82c7e14122022def35b0fde2a13e90e9f9c5a66fc266ef539c506250da8429b1260ea8599e7c99450b7ecfa7adbf1d694843022ac0ce0f229ec3300df6a2d1f9`
- **公钥 SHA-256 指纹**：
  `02d0d302ed269eb39c3399e7b1f84d0593116f4e325b6b840926deea01bf61e5`
- **宿主内置位置**：`desktop/src-tauri/src/plugin_manager.rs`（同时支持通过编译期变量 `VEYRIX_PLUGIN_TRUST_KEY_ID` / `VEYRIX_PLUGIN_TRUST_KEY_COORDINATES` 覆盖以便密钥轮换）。
- **私钥存放纪律**：
  - 绝不提交到 Git、构建缓存、Release 资产或日志。
  - 本地离线主备份与异地加密备份分开保存；接入 `yuwen773/veyrix-plugins` 发布流水线时仅写入受保护环境的 GitHub Actions Secret。
  - 若私钥泄漏，按 [PLUGIN_RELEASE_RUNBOOK.md](./PLUGIN_RELEASE_RUNBOOK.md) 第 7 节生成 `official-v2` 并发布含新公钥的宿主版本。

## 2. Windows EXE / 安装器代码签名（Authenticode）

Windows SmartScreen 与安全软件对安装器的信任只认受公开 CA 签发的 Authenticode 证书；**切勿用本机自签证书分发公开正式版**（其他机器不信任，反而会引入额外的不可信证书告警）。

### 当前发布校验（无公信 Authenticode 证书阶段）

每次正式 Release 都随附 `SHA256SUMS.txt`（由 `.github/workflows/release.yml` 在干净 CI 双重确定性构建后生成）。用户下载后可通过 PowerShell 核对：

```powershell
Get-FileHash -Algorithm SHA256 .\Veyrix_0.4.0_x64-setup.exe
```

### 后续接入公信 Authenticode 证书的两种推荐路径

#### 路径 A：SignPath.io Foundation（开源免费，推荐）

适合公开发布的 MIT 开源项目，审核通过后免费获得受 Windows 信任的 Authenticode 签名与时间戳。

1. 在 `https://signpath.org` 提交开源项目申请（需仓库公开、MIT 许可证、CI 构建可复现、明确安全策略，并具备一定公开社区可见度与活跃度；项目成长后可重新申请）。
2. 在 SignPath 控制台建立 `veyrix` 项目与审批策略，并将 GitHub Actions 设为 Artifact Submitter。
3. 在仓库 Settings → Secrets 添加 `SIGNPATH_API_TOKEN`，在 `.github/workflows/release.yml` 的打包完成后、`gh release create` 之前调用 `signpath/github-action-submit-signing-request` 签发 `veyrix.exe`、`veyrix-bootstrap.exe`、`veyrix-desktop.exe` 与 `Veyrix_<ver>_x64-setup.exe`，再重新生成 `SHA256SUMS.txt`。

#### 路径 B：Azure Trusted Signing（付费按月，最快落地）

适合希望快速消除 SmartScreen 提示的个人或组织维护者（基础版约 \$9.99/月，需通过实名或组织身份验证）。

1. 在 Azure Portal 创建 Trusted Signing Account，完成 Identity Validation 并创建 Public Trust 类型的 Certificate Profile。
2. 配置 GitHub OIDC 联合凭据并授予 `Trusted Signing Certificate Profile Signer` 角色。
3. 在 `.github/workflows/release.yml` 接入官方 `azure/trusted-signing-action@v0`，对核心二进制和 NSIS 安装器打上 RFC 3161 时间戳签名后再生成 `SHA256SUMS.txt`。
