# Veyrix 统一构建、CI 与发行验收规范（Release Spec）

> 文档状态：生效规范（对齐 `v0.4` 双工具链核心 + Tauri 桌面端发行流水线）\
> 目标：统一本地构建、GitHub Actions CI 与 GitHub Release 的工具链、哈希复现口径与发布准入门槛，杜绝跨 ABI 口径混淆与未验证产物发布。

---

## 1. 单一工具链真值

- Rust 编译器版本由仓库根目录 `rust-toolchain.toml` 唯一锁定（当前 `c84530c` 基线为 `channel = "1.100.0"`、`profile = "minimal"`、`components = ["rustfmt", "clippy"]`）。
- 本地开发、CI 验证与官方 Release **必须**使用 `rust-toolchain.toml` 锁定的同一 Rust 版本，禁止在 CI 工作流中硬编码与之冲突的浮动 `stable` 版本。
- `Cargo.lock` 必须纳入版本控制，所有 CI 与 Release 命令一律携带 `--locked`。

---

## 2. ABI 目标分工与哈希复现口径

Windows 存在两套工具链 ABI（MSVC 与 GNU），两者生成的 PE 二进制指令与 CRT 链接布局天然不同，**绝不可跨 ABI 比较原始 SHA-256**。本仓库确立如下统一口径：

| 角色 | Target Triple | 构建环境 | 确定性链接机制（`build.rs` 已内置） | 哈希复现校验方式 |
| --- | --- | --- | --- | --- |
| **官方 Release 权威目标** | `x86_64-pc-windows-msvc` | GitHub Actions `windows-latest` | 链接器参数 `/Brepro` + Windows SDK `rc.exe` | 同一 Runner 双独立 `--target-dir` 构建，断言原始 SHA-256 **逐字节一致** |
| **本地开发 / 兼容验证目标** | `x86_64-pc-windows-gnu` | 本地 Windows（WinLibs GCC + `windres`）及 CI `gnu-verify` Job | 链接器参数 `-Wl,--no-insert-timestamp` + GNU `windres` | 同一环境双独立 `--target-dir` 构建，断言原始 SHA-256 **逐字节一致** |

规则说明：
1. **官方 GitHub Release 产物以 `x86_64-pc-windows-msvc` 为单一权威发行目标**，并在压缩包文件名中显式携带目标三元组（`veyrix-vX.Y.Z-x86_64-pc-windows-msvc.zip`），杜绝模糊命名。
2. **本地离线验证与复审（如 `docs/R0-D.md`）继续完整支持 `x86_64-pc-windows-gnu`**，且 CI 在第 3 节规定的 PR 与推送中均并行运行 `gnu-verify` Job，确保 GNU 工具链与 `windres` 资源嵌入永不退化。
3. **原始 SHA-256 复现承诺范围**：同一 Runner 上两次构建的 Windows EXE 在相同 Target Triple、同一 `rust-toolchain.toml` 版本、同一链接器与 `Cargo.lock` 条件下须原始 SHA-256 一致。`SHA256SUMS.txt` 记录本次发布的 EXE 和 ZIP 的实际哈希，供用户下载验真。ZIP 的压缩器与文件时间戳可能使归档字节随打包变化。

---

## 3. CI 持续集成准入门槛（`.github/workflows/ci.yml`）

向 `master` 或 `main` 推送，以及发起 `pull_request` 时，若涉及业务代码、构建脚本、依赖锁文件或 CI 配置变更，必须全部通过以下三个 Job。仅修改纯文档或官网静态页（`**.md`、`docs/**`、`site/**`、`.github/workflows/pages.yml`、`LICENSE`）时自动跳过全量 Windows 构建；但打标触发 Release（`workflow_call`）或手动触发（`workflow_dispatch`）时始终强制执行完整三轨门禁。

### Job A：`msvc-verify`（权威发行目标门禁）
1. 校验 `rust-toolchain.toml` 存在，输出 `rustc -Vv` / `cargo -V`。
2. `cargo fmt --check`（零格式漂移）。
3. `cargo clippy --target x86_64-pc-windows-msvc --all-targets --locked -- -D warnings`（零警告）。
4. `cargo test --target x86_64-pc-windows-msvc --locked`（全量单测 0 失败、0 未预期忽略）。
5. 双目录干净 Release 构建（`target/ci-msvc-a` 与 `target/ci-msvc-b`）：
   - 断言两份 `veyrix.exe` **原始 SHA-256 完全一致**。
6. 校验 PE 内嵌元数据：
   - `ProductName == "Veyrix"`
   - `ProductVersion == <Cargo.toml version>`
   - `FileVersion == "<major>.<minor>.<patch>.0"`（按语义版本主/次/修订号派生）
7. 运行只读 CLI 冒烟：`veyrix.exe --version`。

### Job B：`gnu-verify`（本地开发同构目标门禁）
1. 安装与 `rust-toolchain.toml` 同版本的 `x86_64-pc-windows-gnu` 目标，启用 Runner 内置 MinGW-w64 (`windres` / `gcc`)。
2. `cargo clippy --target x86_64-pc-windows-gnu --all-targets --locked -- -D warnings` 与 `cargo test --target x86_64-pc-windows-gnu --locked`。
3. 双目录干净 Release 构建（`target/ci-gnu-a` 与 `target/ci-gnu-b`）：
   - 断言两份 `veyrix.exe` **原始 SHA-256 完全一致**。
4. 校验 PE 内嵌元数据与 `veyrix.exe --version`。

### Job C：`desktop-verify`（桌面端与受信引导门禁）
1. 安装 Node.js 22 并执行 `npm ci --prefix desktop` 与 `npm run --prefix desktop verify`（TypeScript 类型检查、glisse 隔离检查、Vitest、前端构建与体积校验）。
2. 执行 `cargo test -p veyrix-desktop --locked --features trusted-bootstrap` 与 `cargo clippy -p veyrix-desktop --locked --features trusted-bootstrap --all-targets -- -D warnings`。
3. 构建 MSVC Release 核心，调用 `desktop/scripts/package-release.ps1` 完成 `veyrix-bootstrap.exe` 的 `dumpbin /loadconfig` System32 依赖标志校验、当前用户 NSIS 安装包与便携 ZIP 试打包。

---

## 4. Release 正式发布准入门槛（`.github/workflows/release.yml`）

推送 `v*.*.*`（含预发布 `v*.*.*-rc.N`）Tag 时触发，**任一步骤失败即中止发布、绝不上传半成品**：

1. **版本三方一致性校验**：
   - Git Tag 去掉前缀 `v` 后必须严格等于 `Cargo.toml` 的 `package.version`。
   - 构建产物的 PE `ProductVersion` 必须等于 `Cargo.toml` 版本，`FileVersion` 必须等于 `<major>.<minor>.<patch>.0`。
2. **完整质量与安全门禁**：
   - 复用第 3 节的完整 CI。`msvc-verify`、`gnu-verify` 与 `desktop-verify` 均通过后才进入发布构建。
   - 核对检出工作树在构建前及上传前均无修改或未跟踪文件。
3. **双构建原始哈希一致断言**：
   - 使用 `x86_64-pc-windows-msvc` 执行两次干净 Release 构建（`target/rel-msvc-a`、`target/rel-msvc-b`），原始 SHA-256 不一致则立即失败退出。
4. **品牌资产完整性核对**：
   - `.github/release-brand-assets.txt` 锁定 `assets/brand/` 完整清单及随发布核对的文档。实际跟踪的品牌资产路径必须与清单一致，且清单中的每个文件都必须存在、非空，并且是普通文件。
5. **标准发行产物清单**：
   - `veyrix-v<VERSION>-x86_64-pc-windows-msvc.zip`（纯核心包：包含 `veyrix.exe`、`README.md`、`LICENSE`）
   - `veyrix-v<VERSION>-x86_64-pc-windows-msvc.exe`（独立核心可执行文件副本，便于直接校验下载）
   - `Veyrix_<VERSION>_x64-setup.exe`（当前用户 NSIS 桌面安装包）
   - `veyrix-desktop-portable-x64.zip`（桌面便携版，内含 `veyrix-desktop.exe` 与 `payload\`）
   - `SHA256SUMS.txt`（包含上述 4 份产物的小写 SHA-256，标准 `<hash>  <filename>` 格式）
6. **预发布自动识别**：
   - 版本带预发布后缀（如 `v0.4.0-rc.1`）自动标记 GitHub Release 为 `Prerelease`；正式版须在隔离实机验收与独立复审确认 GO 后方可打正式 Tag。

---

## 5. R1 与正式发布的红线提醒

- 通过自动化 CI 门禁仅证明**离线构建与单元测试通过**，**不代表 R1 现网切换自动变为 GO**。
- 涉及安全边界、SCM 升级回滚、权限 ACL 或校园认证协议变动的正式版本，在打正式 Release Tag 前仍须补齐对应的隔离 Windows 实机验收记录并经项目所有者显式批准。
