# tests/ui, run-pass-all, Rust 1.100.1

Native rustc 1.100.1 against the programs, both run now with the same flags for `wasm32-wasip1`; 3795 test files of the pinned `rust` upstream's `tests/ui` (every file of the slice).

The programs, by the digest of each module, and the library set: analyse=cdeaa0baae8c1df2bcb0379d06f5d7c9ec0964b8975abcc43d2e17a6a19723a6 emit=5767666032a5d5a44ce38636b8d2f5a0392b4c0389749191e95b62456dfd6beb link=69d0964d63841235088006ec7e7e38fa32ff762abf83da19a00f8c9d060f466e libraries=4d68d3b7b5d54f1ca9e2c6daa1fb3fe6e91374041184d3f1f9625da5c2b11d61.

Took 66 seconds with 24 cases at once on 64 threads; load average 33.75 23.77 13.73 before and 60.97 32.59 17.39 after. Rows: whole listed=3795 rows=4034 missing=0 repeated=0 other-shape=0 runner-errors=0 same-but-unmet=27.

| | Cases |
|---|---|
| All cases (a test file, or one revision of it) | 4034 |
| Compared | 3546 |
| Same outcome and the same diagnostic lines | 3477 |
| Differ | 69 |
| Not compared | 488 |

The 69 differing cases by the class of their cause: cannot-apply 43, noise 9, real 17.

2 of the differing cases ended at the time limit on the programs' side (`ours=timeout` or `ours-run=timeout`): a slow host can make these, so run them again alone (`cargo xtask verify ui <slice> --list FILE --jobs 1`) before reading one as a difference of behaviour.

The compared cases by what running the two modules in Wasmtime gave (`same`: the same standard output, standard error and exit status; `neither-built`: neither side compiled the test; `not-linked`: native rustc built it and the programs did not): differs 17, neither-built 66, not-linked 11, same 3452.

Over the compared cases native rustc took 297 seconds in all and the programs 758 seconds (each case's wall time, cases side by side).

Of the 3477 equal cases, in 27 native rustc itself did not do what the test's mode says (the test assumes another target or flags this runner does not give); the two sides still agree on them.
Native rustc built every case (it is not asked to check only), and both modules were run.
In 0 of the equal cases native rustc named a standard library source file by where the toolchain is installed on this host, and the programs by the path the library records (`/rustc/<commit>/...`). That prefix is replaced in native rustc's lines before comparing; nothing else is rewritten.
How `wasm-rustc-pipe` ended the equal cases (`analysed`: accepted, nothing emitted or linked; `stopped`: rustc printed what an option asked for; `none`: refused): linked 3450, none 27.

## Differences by cause

| Cause | Class | Owner | Cases | Example | What |
|---|---|---|---|---|---|
| native-link-fails | cannot-apply | crates/wasm-rustc-ui | 33 | `abi/anon-extern-mod` | The test links a C library that upstream's test tool builds for the target (`rust_test_helpers`) or names a library that does not exist, and this runner gives neither side one. Native rustc's link fails with its linker's text; the programs' link fails too. Comparable once the runner builds the helper library and a failed link is compared as team verify's corpus does (one fixed line for a linker's own error). |
| pointer-equality-after-optimisation | real | programs/emit | 12 | `codegen/equal-pointers-unequal/as-cast/inline1` | The test compares pointers whose equality LLVM's optimisations decide (`codegen/equal-pointers-unequal`, exposed provenance and inlining); natively the assertion holds, the program built by the Cranelift backend asserts `left: "false" right: "true"` and aborts. |
| llvm-only-option | cannot-apply | programs/emit | 9 | `codegen/issue-82833-slice-miscompile` | The test passes an option of the LLVM backend (`-C instrument-coverage`), which the Cranelift backend refuses. |
| tail-call-error-text | noise | crates/wasm-rustc-ui | 6 | `explicit-tail-calls/callee_is_track_caller` | The test makes explicit tail calls (`become`), which `wasm32-wasip1` does not enable (the `tail-call` feature is off for the target), so both sides refuse the crate with the same reason; only the wording differs: LLVM's line reads `error: <unknown>:0:0: in function <symbol> <LLVM signature>: WebAssembly 'tail-call' feature not enabled`, the Cranelift backend's `error: in function <symbol>: ...` (and native rustc's first line is the test's expected warning). Same behaviour, a backend's own text. |
| prints-an-address | noise | crates/wasm-rustc-ui | 2 | `binop/binops` | The test prints the address of a local or a boxed value (`{:x}` of a pointer); the two modules lay out their stacks differently, so the number printed differs. Exit status and every other line are the same. |
| loop-not-folded | real | programs/emit | 2 | `iterators/iter-count-overflow-ndebug` | The test counts `usize::MAX` items (2^32 on `wasm32`) at `-C opt-level=3`. LLVM folds the loop away and the native module ends in 0.06 s; the module built by the Cranelift backend iterates and ends correctly after 109 s (measured alone), past the run limit of 30 s. Right answer, about 2,000 times slower. |
| cranelift-panics | real | programs/emit | 1 | `simd/simd-bitmask-notpow2` | The Cranelift backend panics inside the analyse program where native rustc compiles the test (`simd/simd-bitmask-notpow2` after patch 0111: `called Option::unwrap() on a None value` at `rustc_codegen_cranelift/src/intrinsics/simd.rs:983:88`, where before 0111 it refused the bitmask's return type). Native rustc builds and runs the test. Still so at main 477fb8d (suite, run-pass-targeted, box). |
| constants-not-merged | real | programs/emit | 1 | `statics/const_generics#opt` | The test asserts that under `-O` a const generic argument `&FOO` (a copy of the static's value) is the static itself (`std::ptr::eq(X, &FOO)` is `cfg!(opt)`): LLVM's optimisations replace the constant copy with a reference to the static; the Cranelift backend keeps the copy as its own data object, so the assertion fails and the program aborts (exit 134). Rust promises neither answer; the test pins native rustc's. (The other four rows of this cause, equal constants of one unit, are equal since backend's d0125b5, run at 477fb8d.) |
| auxiliary-file-overwritten | cannot-apply | crates/wasm-rustc-ui | 1 | `linking/duplicate-rlib-crate-name-precedence` | The test builds two versions of one crate into the same file (`a.rs`, then `a-change-lit.rs` with `#![crate_name = "a"]`), so natively the second overwrites the first and the crate built against the first finds only the newer one (E0460). A library set has no file to overwrite: both versions stay in it and analyse finds two candidates (E0464). Comparing it needs a way to drop a library from a set (or to build the test's set without the first version), which `wasm-rustc-pipe` does not have. |
| rustc-log-backtrace-unsupported | real | programs/analyse | 1 | `attributes/log-backtrace` | The test sets `RUSTC_LOG` with `RUSTC_LOG_BACKTRACE` (`rustc-env`), so native rustc's `tracing` output on standard error carries a captured backtrace (`Backtrace [{ fn: ... }]`); the analyse program, a `wasm32-wasip1` module, prints `<unsupported>` where the backtrace goes, since `std::backtrace` captures nothing on that target. Both modules build and run the same. |
| rustc-log-library-path | noise | crates/wasm-rustc-ui | 1 | `rustc-env/def-path-hash-ice-157238` | The test sets `RUSTC_LOG` (`rustc-env`), so both sides print rustc's `tracing` lines on standard error, and the library locator's lines name each library file: native rustc by where the toolchain is installed on the host, the analyse program by its scratch directory (`/out/scratch/libraries/libstd-<hash>.rlib`). Every other line and both modules' runs are the same. |

## Not compared, by reason

| Reason | Cases | Most frequent detail |
|---|---|---|
| needs-another-target | 157 | `only-linux` 23, `only-x86_64` 20, `ignore-cross-compile` 14, `needs-asm-support` 12 |
| needs-unwinding | 98 | `needs-unwind` 95, `needs-unwind Size` 3 |
| needs-threads | 75 | `needs-threads` 75 |
| needs-a-process | 48 | `needs-subprocess` 48 |
| not-run-pass | 42 | `run-crash` 21, `check-fail` 17, `run-fail` 4 |
| flag-not-carried | 29 | `--test` 27, `--error-format` 1, `--extern` 1 |
| needs-llvm | 16 | `min-llvm-version 23` 6, `needs-sanitizer-support` 4, `needs-sanitizer-kcfi` 3, `needs-sanitizer-cfi` 2 |
| names-a-host-path | 9 | `--remap-path-prefix={{src-base}}=remapped` 9 |
| auxiliary-fails-natively | 8 | `anon-extern-mod-cross-crate-1.rs exit-1` 2, `foreign_lib.rs exit-1` 2, `ver-cfg-rel.rs exit-1` 2, `aux-25185-1.rs exit-1` 1 |
| not-a-test | 3 | `ignore-test` 3 |
| directive-not-evaluated | 2 | `pp-exact` 2 |
| needs-an-environment | 1 | `rustc-env in auxiliary env.rs` 1 |
