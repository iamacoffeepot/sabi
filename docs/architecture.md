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

### Pausing a Compilation
`analyse.wasm` can return to its runner part of the way through a compilation and go on in a later call. It pauses at one of the two late callbacks of upstream's driver, after expansion or after analysis: the callback answers "stop", and where upstream would then free the compiler, the global context and the session globals and close the diagnostics, the program keeps all of it on its heap. Nothing is on its stack, so the whole compilation is the program's memory and globals, which is the state a runner can keep or copy.

Going on enters the kept state again and runs upstream's own code from that callback. Two patches cut that code into functions without changing it (`patches/rust/0500-paused-compilation.patch`, `0501-resume-after-callback.patch`), so no step of the driver is written twice and a compilation that paused does what one that never paused does, in the same order. Diagnostics emitted before a pause stay where they were, and a crate with errors ends in upstream's own `abort_if_errors` after it goes on.

The program exports `rp_analyse_run_until` and `rp_analyse_resume_until` beside its `main`. The first runs `main` itself up to the pause, so the standard library's runtime is as a whole run has it. Setting `WASM_RUSTC_PAUSES` (for example `1,2`) in the runner's environment makes it take every `analyse` run in parts, never answer one from the run log, and fault with `Impure` when the result differs from the one the log holds for the whole run, so every verification command doubles as a check of the pause. The run log is where those faults are counted: the UI suite compares with native rustc, and a file that already differs from native stays in its row whatever the fault.

A result must not depend on where the compiler's allocations fall, since a compilation in parts allocates differently from a whole one. Upstream named the file it writes a long type to by the type's address (`patches/rust/0008-long-type-file-named-by-content.patch` names it by what the type prints as).

### Moving a Paused Compilation
A paused program is the state of its instance and its world, and the runner can keep both and give them to another instance. The state is what a library-set snapshot keeps: the pages of the memory that differ from a fresh instance's, the mutable globals, and the fuel burned. The world is what the program has made of the runner's side: the files it wrote, what each descriptor is open on and where it has reached, and how far the clock and the random bytes have run (`wasm_rustc_wasi::World`). The standard streams are the run's and stay with it.

Setting `WASM_RUSTC_PAUSES_FRESH` beside `WASM_RUSTC_PAUSES` makes the runner do that at every pause: it keeps the paused program, drops the instance and its store, and goes on in a fresh instance given what was kept. The `Impure` check of a run in parts then shows whether that is everything a paused program is. On Linux the kept memory is an image the kernel holds (an anonymous file in memory), mapped private and copy-on-write into every instance the program is given to, so giving costs a page fault for each page an instance touches. A run whose program is to be kept has its instance's memory made as such a file from the start, a shared mapping through the engine's hook for memories its host makes, so the file is the image and keeping copies nothing. That image is good only until the instance it was kept from is called again: the runner does not call a program while what was kept from it, or an instance mapped from it, is alive. An instance that was itself given an image is kept by writing its memory to a file of its own. Elsewhere the pages that differ from a fresh instance's are held by the runner and copied in.

### Tasks on a Paused Compilation
A task is one piece of work the analyse program does on its paused compilation, in an instance of its own. The runner keeps the paused program, gives what it kept to a fresh instance with the task's artifact at `/in/task`, and calls `rp_analyse_task`. The task looks at the compilation without going on with it, writes its answer where a run writes its result, and the instance is dropped. The compilation goes on in another instance, which no task touched. Each task is an artifact kind of its own, and so is its answer, so a new task never changes a kind. The first, `BodiesTask`, names every body of the crate.

Three rules hold for every task, so that an answer can be reused after the crate is edited:

- **An item is named by its def path hash** (`ItemName`), never by an index of one compilation. The name is the same in every compilation of the crate that has the item.
- **An answer is remembered under an opaque key**: a digest of the program, the pause, the task and the task's dependencies. Nothing reads the key apart.
- **The dependencies are recorded beside the answer**: a list of names, each with the digest of what the answer depended on. Today the list is one entry, the whole input of the run, so any edit to the crate gives every task a new key. A task that depends on less names less, and neither the key nor the record changes shape.

The record is a line of the run log (`"event":"task"`). Setting `WASM_RUSTC_PAUSE_TASK=bodies` beside `WASM_RUSTC_PAUSES` gives every paused program the task twice: the two answers must be one artifact, and the one remembered under the key, or the run faults with `Impure`. A task that faults has no answer; that is recorded (`"event":"task-fault"`) and does not fail the run.

### Lowering Units as Tasks
A compilation can pause a third time, once code generation has been started (pause 3). On the way there the backend splits the crate into units where upstream asks it for the crate's code, as it always does, and lowers none of them: the units are owed. Upstream's own code then runs on to the end of what it does inside the global context (the metadata is encoded, the linker is built), and the driver pauses before the context is left. No step of upstream's is restated or reordered; going on from the pause leaves the context and links, as upstream's driver does next.

Whoever goes on with the compilation says where the owed units come from:

- **Tasks lowered them.** The paused program leaves the names of the units it owes at `/out/units` (`Units`), and takes the list away again when it goes on. One `LowerUnitTask` for each name answers that unit's `UnitIr`, each in an instance of its own, several at once on threads (`WASM_RUSTC_TASK_THREADS`, 16 unless it says otherwise). The runner hands the run the lowered units as a `LoweredUnits` at `/in/units`, and the run lists them in its result. A crate of one unit is not given tasks: one unit gains nothing from an instance of its own.
- **Nobody did.** The run lowers its units itself before it leaves the global context, through the function the backend lowers them with (`wasm_rustc_analyse_lower::units::all`).

A lowering task that fails, or whose lowering emits a diagnostic, has no answer: the diagnostic would be lost with its instance. The run is then handed nothing and lowers every unit itself, so the plain compiler is the fallback for anything a task cannot carry.

Setting `WASM_RUSTC_PAUSES=2,3` takes every run through the third pause, and `WASM_RUSTC_PAUSE_TASK=units` beside it has tasks lower the units. The check is the one every run in parts has: the result must be the artifact the whole run gave, or the run faults with `Impure`. A run that took its units from tasks leaves a line in the run log (`"event":"units-by-tasks"`) with how many and how long it waited for them.

A unit is named by the name rustc's partitioning gives it, which holds within one compilation. Naming units so that they survive an edit belongs with the keys that follow what a task read.

### Single-Version `main` & Versioned Release Branches
`main` always tracks one active Rust toolchain (`rust-toolchain.toml`) without multi-version `#[cfg]` clutter. Cutting a release creates a `release/<rust-version>` branch, commits the verified proof ledger (`RELEASE.toml`), tags `rustc-<rust-version>`, and publishes reproducible prebuilt `.wasm` assets.
