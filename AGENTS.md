# AGENTS.md — Veyrix

Veyrix is a native Rust Windows service and CLI for campus Wi-Fi recovery (CSUST Dr.COM),
with a Tauri/React desktop app and a Vite/React homepage in the same repository.

## Project Structure

- `src/` — Rust core: `main.rs` starts the CLI, `cli.rs` dispatches commands, `service.rs`
  runs the recovery loop, `policy.rs` holds decisions, `wifi.rs` / `net.rs` / `probe.rs` /
  `portal.rs` handle network and portal behavior, `scm.rs` / `interlock.rs` / `store.rs`
  handle service installation, process coordination, and state storage.
- `crates/` — workspace crates: `veyrix-proto` and the `veyrix-plugin-*` family
  (catalog, catalog-store, installer, ipc, package, protocol, signature, worker-spike).
- `desktop/` — Tauri host (`desktop/src-tauri`) + React/Vite frontend (`desktop/src`).
- `site/` — Vite/React project homepage.
- `docs/` — design and validation docs (`R0-D.md`, `BRAND.md`, plugin docs, release docs).
- `assets/brand/` — brand assets.
- Unit tests live alongside their Rust modules in `src/` and `crates/`.

Official plugins live in the separate repository `yuwen773/veyrix-plugins`; do not add
plugin source trees directly into this host repository.

## Build and Verification

Use Windows x64 and the Rust version pinned in `rust-toolchain.toml`. For the documented
GNU build, use `x86_64-pc-windows-gnu` with WinLibs and `windres` on PATH. Cache the pinned
toolchain and dependencies before relying on `--offline`. Shell commands follow the global
AGENTS.md rule (PowerShell 7 via `pwsh.exe`).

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

- `cargo build --release --locked` builds `target/release/veyrix.exe`.
- `cargo run --locked -- diagnose` runs read-only diagnostics without administrator privileges.
- Focused test: `cargo test --locked <test_name>` (e.g. `purge_guard_rejects_non_fixed_target`).
- Desktop verify runs typecheck, isolation check, vitest, vite build, and bundle-size check.

## Coding Style and Testing

Follow Rust 2024 and rustfmt defaults, including four-space indentation. Use `snake_case`
for modules and functions, `PascalCase` for types, and `SCREAMING_SNAKE_CASE` for constants.
Put regression tests in the relevant `#[cfg(test)] mod tests` and name them for expected
behavior. Use existing fakes such as the `ScmOps` test implementation for rollback failures.
Follow `docs/R0-D.md` for isolated Windows acceptance. Keep the desktop frontend consistent
with its existing TypeScript/Vite conventions.

## Commits, PRs, and Safety

- Git history uses `feat:` and `fix:` followed by concise Chinese summaries; keep PRs focused.
- In pull requests, describe the behavior change, link the relevant issue when available, and
  list the checks run. Report isolated Windows checks still pending.
- Update `README.md` when CLI flags or user-visible behavior change.
- Get project-owner approval before live service cutover.
- Never commit real credentials, private signing keys, or raw unredacted diagnostic dumps.
- Only commit/push when the user explicitly asks.
