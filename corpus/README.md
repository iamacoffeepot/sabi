# The Differential Corpus

Small programs with known behaviour (`corpus/src/`) plus real `crates.io` workspaces (`corpus/tree/`, `corpus/crates/`). Each program is compiled two ways (native `rustc` vs. Sabi) and compared by `sabi-diff` (`crates/sabi-diff`): behaviour is compared, never the bytes of the compiled module.

## Commands

Run from the repository root with the Rust toolchain pinned in `rust-toolchain.toml`:

| Command | What it does |
| :--- | :--- |
| `cargo xtask verify corpus` | Runs all differential micro-corpus programs in `corpus/src/` against native `rustc` (including `pipeline-twice` reproducibility and `--cfg rp_break` break canaries). |
| `cargo xtask record corpus` | Records native `rustc` reference observations in `corpus/reference/<version>/`. Run once when adding programs or bumping the pinned Rust version. |
| `cargo xtask verify tree` | Compiles and differentially executes the 17-crate `corpus/tree/` workspace (`regex`, `serde` + WASI `serde_derive`, `serde_json`, `hashbrown`). |
| `cargo xtask verify macro-simd` | Verifies the SIMD128 proc-macro case (`corpus/macro-simd/`). |
| `cargo xtask verify metadata-library` | Verifies compiling crates against `--emit=metadata` libraries (`corpus/metadata-library/`). |
| `python3 tools/crates-verify.py [--member NAME] [--simd128]` | Compiles and differentially executes the 59-package real-world & SIMD128 `corpus/crates/` workloads (`simd-bench`, `compress-parse`, `jiff-text`) via `cargo xtask graph`. |
| `cargo xtask verify ui [run-pass \| front-end] [--shard K/N]` | Runs upstream `rustc` `tests/ui` cases against the committed records in `corpus/ui/results/<version>/`. |

## Micro-Corpus Programs (`corpus/src/`)

Each `src/<name>.rs` is a `#![no_std]` crate whose first line declares what native `rustc` must observe: `//@ expect: returns`, `traps`, or `fails` (does not compile). An optional `//@ flags: <rustc flags>` line appends program-specific flags (such as `-C target-feature=+simd128` or `-C opt-level=...`).

Every program includes `mod support;` (`src/support.rs`), providing a trapping panic handler, an output buffer (`out_*` writers), `opaque(...)` to prevent constant folding, and exports `rp_out_len`, `rp_out_byte`, and `rp_main() -> i64`. Floats are written via `out_f32` / `out_f64`, which canonicalize NaN payloads.

Programs are compiled as `--edition 2024 --crate-type cdylib --target wasm32-unknown-unknown -C panic=abort -C opt-level=2 --check-cfg cfg(rp_break)` and executed inside Wasmtime via `crates/sabi-diff/src/probe.wat`.

### Multi-File and Multi-Crate Cases

- A directory `src/<name>/` belongs to `src/<name>.rs` and is included in the source tree (`modules_nested`).
- A header line `//@ dependencies: <crate> <crate>...` builds each `src/<name>/<crate>/lib.rs` in order and passes it via `--extern <crate>` to downstream crates and the root program (`crates_several`, `fail_crates_private`).

### Compared Channels

| Channel | Compared how |
| :--- | :--- |
| `outcome` | Compiled or failed; returned or trapped. |
| `return` | The 64-bit value returned by `rp_main`. |
| `buffer` | Every byte written via `out_*`. |
| `diagnostics` | Whole `--error-format=json` lines in order (linker error wording normalized to `LINK_ERROR`). |

Not compared: output `.wasm` bytes, engine trap wording, panic message text, output written before a trap, NaN payloads, and wall-clock timing.

## Adding a Micro-Corpus Case

1. Add `corpus/src/<name>.rs` with `//@ expect: ...` and a concise doc comment describing what it tests.
2. Run `cargo xtask record corpus` to record `corpus/reference/<version>/<name>.txt`.
3. Run `cargo xtask verify corpus` to verify parity and `pipeline-twice` reproducibility, then commit both files.
