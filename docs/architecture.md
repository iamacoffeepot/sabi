# Architecture

## Pure Three-Stage Pipeline

Compilation is factored into three deterministic `wasm32-wasip1` programs communicating only through content-addressed artifacts (BLAKE3 digests):

```text
SourceTree + Options + LibrarySet
   │
   ▼  analyse.wasm  (rustc_driver_impl + rustc_codegen_cranelift + wasmi)
AnalyseResult { diagnostics, metadata (.rmeta), units: [UnitIr], link_directives }
   │
   ▼  emit.wasm     (clif-to-wasm, one independent invocation per CGU)
EmitResult { object (.o) }
   │
   ▼  link.wasm     (libwild)
LinkResult { diagnostics, module (.wasm) }
```

Each program reads its typed input from `/in/input`, fetches referenced blobs from `/store/<digest>`, writes new blobs to `/store/<digest>`, and emits its result to `/out/result`. No stage reads host environment variables, clocks, or external network/filesystem paths outside that sandbox.

## Key Design Choices

### Procedural Macros via Embedded `wasmi`
Procedural macros invoke `rustc`'s token/span bridge thousands of times per crate mid-expansion (for example, `serde_derive` performs ~1,800 bridge round-trips on a single test file). Re-entering `analyse.wasm` per macro call is prohibitively slow, and host callbacks break stage purity.

Instead, `analyse.wasm` embeds `wasmi` and executes compiled proc-macro `.wasm` artifacts in-process over the standard `proc_macro` bridge. Because `wasmi` does not natively execute the WebAssembly exception-handling proposal, a load-time pass lowers exception-handling instructions inside unwinding proc-macro modules before instantiation so macro `catch_unwind` works identically to native `rustc`. The interpreter runs simd128 and relaxed SIMD; a local patch of `wasmi_core` makes `i32x4.relaxed_dot_i8x16_i7x16_add_s` sum each lane exactly, so every relaxed instruction gives the deterministic profile's result, the one the runner's Wasmtime gives.

### Host-Width Parity on `wasm32` (`rustc-hash` & `hashbrown`)
Running `rustc` on 32-bit WebAssembly exposes two subtle differences against 64-bit native `rustc` that leak into `.rmeta` byte order:
- `rustc-hash` mixes `usize`-width words differently on 32-bit vs 64-bit hosts; a local patch computes the 64-bit hash path on `wasm32`.
- `hashbrown` probes 8 slots per group on `wasm32` versus 16 slots (SSE2) on `x86_64`, changing hash-table iteration order in hygiene tables; a local patch selects 16-slot probing for the compiler's own `hashbrown` instances.

With both patches applied, `core`'s `.rmeta` matches native `rustc` byte-for-byte.

Both crates, and `wasmi_core` (above), are pinned in `upstreams.toml` by version and the sha256 of their `.crate` archive. Each pin's whole dependency closure is recorded beside it, as cargo writes it, in `upstream-locks/<name>.lock`. When an archive is not already in the cargo cache, `cargo xtask prepare rust` fetches it through a throwaway project that carries the recorded lock, with `cargo fetch --locked`, so a fresh `CARGO_HOME` downloads exactly the recorded packages and nothing else. After changing a crate pin, run `cargo xtask record upstream-locks`; `cargo xtask check locks` fails while a recorded lock no longer matches its pin.

### LLVM WebAssembly Unwind-Loop Codegen Gate
Official Rust toolchains can hit an LLVM WebAssembly backend miscompilation that hoists/sinks a pointer increment across an unwinding call inside `analyse.wasm`. The build pipeline runs an automated codegen gate over compiled unwinding objects to verify zero affected patterns before accepting a build.

### Reproducibility & Browser Compatibility
- **Two-root reproducibility:** All build scripts scrub checkout, target, sysroot, and registry paths so building the same commit from two separate directory paths, with a warm or a fresh `CARGO_HOME`, yields byte-identical `analyse.wasm`, `emit.wasm`, and `link.wasm` digests. The registry paths are listed after `cargo fetch` has unpacked every package a program builds. `cargo xtask verify repro` proves it: it rebuilds in two differently named checkouts, the second with a fresh `CARGO_HOME`, and fails on any differing byte or any host path in a program.
- **Minimal WASI surface:** Programs use a tight, audited subset of `wasi_snapshot_preview1` imports. The exact same `.wasm` artifacts run natively under Wasmtime and inside browser Web Workers backed by an in-memory WASI shim and IndexedDB/OPFS cache.

### Single-Version `main` & Versioned Release Branches
`main` always tracks one active Rust toolchain (`rust-toolchain.toml`) without multi-version `#[cfg]` clutter. Cutting a release creates a `release/<rust-version>` branch, commits the verified proof ledger (`RELEASE.toml`), tags `rustc-<rust-version>`, and publishes reproducible prebuilt `.wasm` assets.
