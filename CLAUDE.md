# CLAUDE.md

Guidance for coding agents and contributors working in `wasm-rustc`. The code wins where this file and the code disagree.

## Overview

`wasm-rustc` packages `rustc` + Cranelift + `clif-to-wasm` + `libwild` as three pure, deterministic `wasm32-wasip1` programs (`analyse.wasm`, `emit.wasm`, `link.wasm`) with zero LLVM or native linker dependency. See `docs/architecture.md` for design details and `EXCLUSIONS.md` for stated differences from native `rustc`.

`main` always tracks one active Rust toolchain (`rust-toolchain.toml`). Frozen Rust releases live on `release/<rust-version>` branches and tags.

## Commands

- Full local/CI check: `cargo xtask check` (or individual steps: `fmt`, `clippy`, `deny`, `provenance`, `locks`, `test`)
- Format: `cargo fmt`
- Lint: `cargo clippy --workspace --all-targets --all-features -- -D warnings`
- Test: `cargo nextest run --workspace --all-features`, then `cargo test --workspace --all-features --doc`

Verification commands (`xtask verify`) must stay strictly read-only and never overwrite committed reference fixtures. Fixture updates belong only in explicit `xtask record` commands.

## Rules

- **Public repository hygiene:** Never include personal names, absolute home paths, private hostnames, mount paths, or secrets in code, docs, commit messages, or pull requests.
- **Conventional Commits:** Commits and PR titles use `type(scope): subject` (`feat`, `fix`, `refactor`, `chore`, `docs`, `test`), checked by `Lint title`.
- **Spell out units:** Use full unit words in identifiers (`millis`, `nanos`, `bytes`), never abbreviations (`ms`, `ns`, `kb`).
- **Module structure & comments:** Never write ASCII section-divider banner comments (`// ----`, `// ====`). Split distinct concerns into submodules (`foo/mod.rs`; leaves are `foo.rs`).
- **Tests earn their place:** Every test must catch a plausible bug we own. Prefer typed inputs over string mini-DSLs, consolidate integration suites rather than multiplying tiny binaries, and never rely on sleeps or timing bounds.
- **Standalone excluded workspaces:** Any workspace excluded from the root `Cargo.toml` (such as `factory/` or `sysroot/` guests) must carry its own `.gitignore` containing `/target`.
- **Reuse before reinventing:** Check shared crates before duplicating helpers or constants; announce intentional local helpers in the PR description under **Reinvented or library gaps**.
