# Repository Guidelines

## Project Structure

Veyrix is a native Rust Windows service and CLI for campus Wi-Fi recovery. `src/main.rs` starts the CLI, and `src/cli.rs` parses and dispatches commands. The recovery loop lives in `service.rs`, with decisions in `policy.rs`. Network and portal behavior lives in `wifi.rs`, `net.rs`, `probe.rs`, and `portal.rs`. Service installation, process coordination, and state storage live in `scm.rs`, `interlock.rs`, and `store.rs`. Unit tests live alongside their modules in `src/`. `build.rs` embeds the executable icon and version metadata. Brand assets live in `assets/brand/` and follow `docs/BRAND.md`.

## Build and Development

Use Windows x64 and the Rust version pinned in `rust-toolchain.toml`. For the documented GNU build, use `x86_64-pc-windows-gnu` with WinLibs and `windres` on PATH. Cache the pinned toolchain and dependencies before running Cargo offline. Use PowerShell 7 (`pwsh.exe`) for shell commands.

- `cargo fmt --check` checks formatting.
- `cargo clippy --all-targets --locked --offline -- -D warnings` lints source and tests, treating warnings as errors.
- `cargo test --locked --offline` runs the unit suite.
- `cargo build --release --locked --offline` builds `target/release/veyrix.exe`.
- `cargo run --locked --offline -- diagnose` runs read-only diagnostics without administrator privileges.

## Coding Style and Testing

Follow Rust 2024 and rustfmt defaults, including four-space indentation. Use `snake_case` for modules and functions, `PascalCase` for types, and `SCREAMING_SNAKE_CASE` for constants. Put regression tests in the relevant `#[cfg(test)] mod tests` and name them for the expected behavior, such as `purge_guard_rejects_non_fixed_target`. Run a focused test with `cargo test --locked --offline purge_guard_rejects_non_fixed_target`. Use existing fakes such as the `ScmOps` test implementation for rollback failures. Follow `docs/R0-D.md` for isolated Windows acceptance. Get project-owner approval before live service cutover, and keep credentials out of commits and logs.

## Commits and Pull Requests

Git history uses `feat:` and `fix:` followed by concise Chinese summaries. In pull requests, describe the behavior change, link the relevant issue when available, and list the checks run. Report isolated Windows checks still pending and update `README.md` when CLI behavior changes.
