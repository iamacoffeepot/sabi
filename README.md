# Sabi

**Sabi** is a pure, deterministic WebAssembly (`wasm32-wasip1`) compiler for Rust split into three self-contained programs — no LLVM, no `lld`, and no native host callbacks — capable of compiling real Rust crates (including `core`, `alloc`, `std`, and procedural macros) directly inside Wasmtime or a web browser.

**Live Browser Playground:** https://iamacoffeepot.github.io/sabi/

> **Trademark Notice:** Sabi is an independent project. It builds on upstream Rust compiler source code licensed under MIT/Apache-2.0 and is not affiliated with or endorsed by the Rust Foundation.

## Architecture

Compilation is split into three pure content-addressed stages:

1. **`analyse.wasm`** — Real `rustc` (`rustc_driver_impl`) + `rustc_codegen_cranelift` + an embedded `wasmi` interpreter (with load-time WebAssembly exception lowering) for procedural macros. Takes source files, options, and dependency libraries; emits diagnostics, crate metadata (`.rmeta`), and Cranelift IR per codegen unit (`UnitIr`).
2. **`emit.wasm`** — `clif-to-wasm` turning each `UnitIr` independently (and in parallel) into a relocatable WebAssembly object (`.o`).
3. **`link.wasm`** — `libwild` linking the emitted objects and dependency archives into an executable `.wasm` module.

See [`docs/architecture.md`](docs/architecture.md) for the contract, patch set, reproducibility gates, and browser execution model.

## Quickstart

```sh
# 1. Fast workspace checks (fmt, clippy, cargo-deny, patch provenance, upstream locks, unit tests)
cargo xtask check

# 2. Fetch pinned upstream sources (rust 1.100.1, clif-to-wasm, wild)
#    Or set SABI_UPSTREAM=/path/to/cached/upstreams
cargo xtask fetch

# 3. Build all three pure WASI compiler programs into build/programs/
cargo xtask build all

# 3b. Build the pure-browser Repl.it-style playground into build/web/
cargo xtask build web
python3 -m http.server 8765 --directory build/web

# 4. Run read-only verification gates (zero external wasmtime CLI required)
cargo xtask verify browser-surface   # WASI-only import audit + raw/compressed sizes
cargo xtask verify corpus            # 63 differential programs vs native rustc 1.100.1
cargo xtask verify tree              # 17-crate / 209k-line tree (regex, serde + serde_derive, serde_json, hashbrown)
cargo xtask verify speed             # Output size + runtime benchmark on rp_tree_large.wasm
cargo xtask verify repro             # Two-checkout byte-identical check, one with a fresh CARGO_HOME (--full adds analyse.wasm)
```

## Releases

`main` tracks one active Rust toolchain pinned in `rust-toolchain.toml`. Frozen versioned releases live on `release/<rust-version>` branches and Git tags with recorded parity proofs (`RELEASE.toml`) and reproducible prebuilt `.wasm` artifacts.

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at your option.
