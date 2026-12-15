# Contributing to Veyrix

Thank you for your interest in contributing to Veyrix.

## Development Setup

- **OS**: Windows x64 (`pwsh.exe` / PowerShell 7 recommended)
- **Rust**: Pinned in `rust-toolchain.toml`
- **Desktop frontend**: Node.js 22 LTS (`desktop/`)

## Local Verification Gates

Before opening a pull request, run the relevant checks locally:

```powershell
# Rust core & workspace
cargo fmt --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked

# Desktop frontend & Tauri host (when modifying desktop/)
npm run --prefix desktop verify
cargo test -p veyrix-desktop --features trusted-bootstrap,plugin-catalog-v2

# Homepage (when modifying site/)
npm run --prefix site build
```

## Guidelines

- Keep pull requests focused and describe the behavior change clearly.
- Add unit or regression tests alongside bug fixes.
- **Never** commit real credentials, private signing keys, or raw unredacted diagnostic dumps.
- Official plugins live in the separate repository [yuwen773/veyrix-plugins](https://github.com/yuwen773/veyrix-plugins); do not add plugin source trees directly into this host repository.
- Update `README.md` when CLI flags or user-visible behavior change.
