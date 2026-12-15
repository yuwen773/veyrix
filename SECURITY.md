# Security Policy / 安全策略

## Supported Versions / 支持版本

| Version | Supported |
| :--- | :--- |
| `0.4.x` | Yes |
| `< 0.4.0` | No |

## Reporting a Vulnerability / 报告安全漏洞

Please **do not** report security vulnerabilities, credential handling flaws, privilege-escalation paths, or plugin signature bypasses through public GitHub Issues.

Instead, report them privately via **GitHub Security Advisories**:
- https://github.com/yuwen773/veyrix/security/advisories/new

请勿通过公开 Issue 披露安全漏洞（如凭据泄露、提权边界绕过或插件验签缺陷），请使用上方 GitHub Security Advisories 私密提交。我们会在确认后及时回复并提供修复时间线。

Please include:
- Veyrix version and build target (`veyrix --version` or desktop version)
- Reproduction steps or proof of concept
- **Never** include real campus account passwords or raw credentials in any report or diagnostic bundle

## Release & Plugin Verification / 产物与插件校验

- **Host Releases**: Every official release on [GitHub Releases](https://github.com/yuwen773/veyrix/releases) is built cleanly on GitHub Actions with deterministic double-build SHA-256 verification and accompanied by `SHA256SUMS.txt`. See [docs/CODE_SIGNING.md](docs/CODE_SIGNING.md) for verification instructions and Authenticode signing status.
- **Official Plugins**: Official plugins from [yuwen773/veyrix-plugins](https://github.com/yuwen773/veyrix-plugins) are signed with ECDSA P-256 (`official-v1`, public key SHA-256 fingerprint `02d0d302ed269eb39c3399e7b1f84d0593116f4e325b6b840926deea01bf61e5`) and verified locally by Veyrix before extraction or execution.
- **Credentials & Privacy**: Campus credentials are encrypted locally via Windows DPAPI under a SYSTEM/Administrators-only directory and zeroized in memory. See [PRIVACY.md](PRIVACY.md).
