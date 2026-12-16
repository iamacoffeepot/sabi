# Sabi

**Sabi** is a pure, deterministic WebAssembly (`wasm32-wasip1`) compiler for Rust split into three self-contained programs — no LLVM, no `lld`, and no imports beyond WASI — capable of compiling real multi-crate Rust workspaces (including `core`, `alloc`, `std`, SIMD128, and procedural macros) directly inside Wasmtime or a web browser tab.

**[Try the Live Browser Playground →](https://iamacoffeepot.github.io/sabi/)** *(100% client-side in parallel Web Workers — turn off Wi-Fi after first boot and it still compiles 15 real `crates.io` crates locally!)*

[![Sabi Browser Playground compiling 15 real crates.io crates across 8 Web Workers](docs/playground-washi.png)](https://iamacoffeepot.github.io/sabi/)

> **Trademark Notice:** Sabi is an independent project. It builds on upstream Rust compiler source code licensed under MIT/Apache-2.0 and is not affiliated with or endorsed by the Rust Foundation.

## Architecture

Compilation is split into three pure, content-addressed WASI stages (`wasi_only=true`):

1. **`analyse.wasm`** — Upstream Rust `1.100.1` frontend (`rustc_driver_impl`) + `rustc_codegen_cranelift` + an embedded `wasmi` interpreter (with load-time WebAssembly exception lowering) for sandboxed WASI procedural macros. Takes source files, options, and dependency libraries; emits diagnostics, crate metadata (`.rmeta`), and Cranelift IR per codegen unit (`UnitIr`).
2. **`emit.wasm`** — `clif-to-wasm` with optimization and LTO passes turning each `UnitIr` independently (and in parallel) into a relocatable WebAssembly object (`.o`).
3. **`link.wasm`** — `libwild` linking emitted objects and dependency archives into a standalone `.wasm` module.

See [`docs/architecture.md`](docs/architecture.md) for wire contracts, the patch set, reproducibility gates, and browser execution details.

## Native `rustc` (LLVM) vs. Sabi

### Architecture

| Dimension | Native `rustc 1.100.1` | **Sabi (`v0.1.0-rc1`)** |
| :--- | :--- | :--- |
| Compiler runtime | Native OS binary | **Pure WASI (`wasm32-wasip1`)**, no other imports |
| Codegen backend | LLVM | `rustc_codegen_cranelift` → `clif-to-wasm` (`emit.wasm`, Opt+LTO) |
| Linker | `rust-lld` | `libwild` (`link.wasm`) |
| Proc-macros | Native `.so`/`.dylib` host plugins | Sandboxed WASI `.wasm`: in Wasmtime under `sabi-run`, in the embedded `wasmi` in a browser |
| Runs in a browser | No (requires server) | **Yes — 100% client-side** across parallel Web Workers (`~62 MB gz`, `0 B` repeat via Cache API) |
| Determinism | Best-effort | Bit-for-bit deterministic, content-addressed stages |
| Targets | ~90 native + Wasm targets | `wasm32-unknown-unknown`, `wasm32-wasip1`, and `x86_64-unknown-linux-musl` (static ELF, no `catch_unwind` yet) |

### Compile Speed

| Workload | Native `rustc` / `cargo` (LLVM `-O3`) | **Sabi (`v0.1.0-rc1`)** |
| :--- | ---: | ---: |
| Single crate serial (`regex_automata`) | `1.83 s` | `~3.8–4.3 s` |
| 60-crate workspace (`jaq`, 201 CGUs) | `30.9–33.6 s` (`cargo --release`) | **`~15–19 s` (`1.7–2.1×` faster than `cargo`)** |
| 15 real `crates.io` crates in Chrome (8 Web Workers) | N/A | **`~3.8–4.8 s` cold** (`~2.9×` parallel) / **`~690 ms` warm edit** (`66/69` cached) |

### Generated `.wasm` Output Quality

| Benchmark | Native `rustc` (LLVM `-O3`) | **Sabi (`v0.1.0-rc1`)** | Gap vs. LLVM |
| :--- | :---: | :---: | :--- |
| `jaq-bf` (tight interpreter loop) | `1.00×` | **`1.02×` cycles** (`0.94×` Wasm instrs) | `+2.0%` |
| `jaq-json` (JSON workload) | `1.00×` | **`1.03×` cycles** (`1.01×` Wasm instrs) | `+2.8%` |
| `tree` (17-crate regex / serde / hashbrown) | `1.00×` | **`1.23×` cycles** | `+22.7%` *(down from `+94%` pre-opt)* |
| `simd-bench` (`+simd128`: `wide`, `glam`, `memchr`, `blake3`, `crc32fast`, `base64`) | `135 KB` | **`151 KB`** (`1.12×` size) | Bit-identical stdout |
| `jiff-text` (`jiff`, `unicode-segmentation`, `aho-corasick`, `serde_json`, `serde_derive`) | `571 KB` | **`625 KB`** (`1.10×` size) | Bit-identical stdout |
| `jaq.wasm` binary size | `3.0 MB` | **`~5.4 MB`** *(down `−44.5%`)* | `~1.8×` |

### Verification & Parity

- **Differential micro-corpus (`corpus/src/`):** `95/95` programs identical to native `rustc 1.100.1` (`outcome`, return value, stdout buffer, JSON diagnostics, `pipeline-twice` reproducibility, and `5/5` break canaries caught).
- **Real `crates.io` workspaces:** 100% runtime parity across the 17-crate `corpus/tree` (`regex`, `serde` + `serde_derive`, `serde_json`, `hashbrown`), 60-crate `jaq 3.2.0` (201 CGUs), and 59-package `corpus/crates/` (`wide`, `glam`, `memchr`, `blake3`, `flate2`/`miniz_oxide`, `pulldown-cmark`, `toml`, `petgraph`, `jiff`, `unicode-segmentation`).
- **Upstream `rustc` `tests/ui` (`run-pass`, ~4,034 cases):** Zero regressions against the recorded `1.100.1` baseline (`3,477+` equal).

## Quickstart

```sh
# 1. Fast workspace checks (fmt, clippy, cargo-deny, patch provenance, upstream locks, unit tests)
cargo xtask check

# 2. Fetch pinned upstream sources (rust 1.100.1, clif-to-wasm, wild)
#    Or set SABI_UPSTREAM=/path/to/cached/upstreams
cargo xtask fetch

# 3. Build all three pure WASI compiler programs into build/programs/
cargo xtask build all

# 3b. Build the pure-browser playground into build/web/
cargo xtask build web
python3 -m http.server 8765 --directory build/web

# 4. Run verification gates (zero external wasmtime CLI required)
cargo xtask verify browser-surface              # WASI-only import audit + raw/compressed sizes
cargo xtask verify corpus                       # 95 differential programs vs native rustc 1.100.1
cargo xtask verify tree                         # 17-crate tree (regex, serde + serde_derive, serde_json, hashbrown)
cargo xtask verify speed                        # rp_tree_large.wasm: size and work within limits of native's
cargo xtask verify ui run-pass --shard 1/5      # Sharded upstream tests/ui parity check
python3 tools/crates-verify.py --simd128        # Real crates.io + SIMD128 differential verification
cargo xtask verify fuzz --first-seed 1 --count 200  # Random programs vs native rustc
```

## Releases & Nightly CI

- **PR CI (`.github/workflows/ci.yml`):** Runs workspace checks (`fmt`, `clippy`, `deny`, `provenance`, `locks`, workspace tests) and the unit tests of `programs/emit`, `programs/link`, `programs/analyse`, and `programs/macro`. Then compiles the corpus and the 17-crate tree with the pull request's own `emit.wasm` and `link.wasm`. `analyse.wasm` comes from the newest nightly, or is built when the change reaches it.
- **Nightly Release Gates (`.github/workflows/nightly.yml`):** Daily sharded GitHub Actions pipeline building all three `.wasm` programs once, running `browser-surface`, `corpus`, `tree`, `speed`, 4 SIMD/real-world crate shards, and 5+5 upstream `tests/ui` shards, and publishing a dated `nightly-YYYY-MM-DD` prerelease with `SHA256SUMS.txt` when all gates pass.
- **One-Click Promotion (`.github/workflows/promote.yml`):** Promotes any passing nightly tag bit-for-bit (zero rebuild) to a versioned release tag and deploys the browser playground.
- **Nightly fuzzing:** The nightly also compares 2,000 new random programs with native `rustc`. A difference turns the run red and keeps the program, and does not hold the prerelease back.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
