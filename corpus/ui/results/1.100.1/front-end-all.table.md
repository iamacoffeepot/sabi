# tests/ui, front-end-all, Rust 1.100.1

Native rustc 1.100.1 against the programs, both run now with the same flags for `wasm32-unknown-unknown`; 15541 test files of the pinned `rust` upstream's `tests/ui` (every file of the slice).

The programs, by the digest of each module, and the library set: analyse=edb92f53d92cd6d7738d1062cba9afb35bedf98619d7423be7645bc3b99d128f emit=e9a5eafc2fb3b00a1855219db323f6a933dab3c300f3c946a0cc2671f9b93fca link=7696aea2b098848c4c1d7ff201d43f5c130df58a9b3c1f5130351d99b430e4d1 libraries=c3fca93ce8e2b9b52a8cf97e7e53fab288f4b26c5858c680aa248d238f99b366.

Took 721 seconds with 16 cases at once on 64 threads; load average 48.44 37.42 26.03 before and 53.69 64.10 49.86 after. Rows: whole listed=15541 rows=17185 missing=0 repeated=0 other-shape=0 runner-errors=0 same-but-unmet=5.

| | Cases |
|---|---|
| All cases (a test file, or one revision of it) | 17185 |
| Compared | 16125 |
| Same outcome and the same diagnostic lines | 16053 |
| Differ | 72 |
| Not compared | 1060 |

The 72 differing cases by the class of their cause: cannot-apply 30, noise 20, real 22.

Over the compared cases native rustc took 965 seconds in all and the programs 7812 seconds (each case's wall time, cases side by side).

Of the 16053 equal cases, in 5 native rustc itself did not do what the test's mode says (the test assumes another target or flags this runner does not give); the two sides still agree on them.
Both sides checked every case (`--emit=metadata` after the case's own flags), as upstream's test tool checks a test it does not build.
In 838 of the equal cases native rustc named a standard library source file by where the toolchain is installed on this host, and the programs by the path the library records (`/rustc/<commit>/...`). That prefix is replaced in native rustc's lines before comparing; nothing else is rewritten.
How `wasm-rustc-pipe` ended the equal cases (`analysed`: accepted, nothing emitted or linked; `stopped`: rustc printed what an option asked for; `none`: refused): analysed 4070, none 11926, stopped 57.

## Differences by cause

| Cause | Class | Owner | Cases | Example | What |
|---|---|---|---|---|---|
| standard-error-text-not-in-result | real | programs/analyse | 17 | `consts/const-eval/const-eval-query-stack` | Native rustc writes plain text to standard error, not a JSON diagnostic, for an error found while a `--cfg` or `--check-cfg` value is parsed (`error: invalid suffix \`x\` for number literal`, `error[E0762]: unterminated character literal`). The program prints the same text on its own standard error and the result's standard error text is empty. |
| llvm-only-option | cannot-apply | programs/emit | 15 | `codegen/llvm-args-invalid-flag` | The test passes an option of the LLVM backend (`-C instrument-coverage`), which the Cranelift backend refuses. |
| long-type-file | noise | programs/analyse | 8 | `dropck/dropck_no_diverge_on_nonregular_1` | With `-Z write-long-types-to-disk=yes` a note names the file the long type was written to: `<output directory>/<crate>.long-type-<hash>.txt`. The directory is each side's own (the host's output directory, `/out/scratch` in the program) and the number is a hash of an interned pointer, which upstream's own test tool blanks. Not checked here: whether any artifact carries the file the program wrote. |
| auxiliary-file-overwritten | cannot-apply | crates/wasm-rustc-ui | 8 | `svh/changing-crates` | The test builds two versions of one crate into the same file (`a.rs`, then `a-change-lit.rs` with `#![crate_name = "a"]`), so natively the second overwrites the first and the crate built against the first finds only the newer one (E0460). A library set has no file to overwrite: both versions stay in it and analyse finds two candidates (E0464). Comparing it needs a way to drop a library from a set (or to build the test's set without the first version), which `wasm-rustc-pipe` does not have. |
| llvm-only-print | cannot-apply | programs/emit | 6 | `print-request/stability#code_models` | `--print code-models`, `relocation-models`, `stack-protector-strategies`, `target-cpus`, `target-features`, `tls-models`: native rustc prints the lists LLVM knows; the Cranelift backend has no such lists and the program prints nothing. |
| library-file-name | noise | crates/wasm-rustc-sysroot | 5 | `error-codes/E0152-duplicate-lang-items` | E0152 (duplicate lang item) names the library file the first definition was loaded from. Native rustc: `<sysroot>/lib/rustlib/<target>/lib/libcore-<hash>.rmeta`; the programs: `/out/scratch/libraries/libcore-<other hash>.rlib`. The directory is each side's own; the file name and its hash are the library set's. |
| auxiliary-library-path | noise | crates/wasm-rustc-ui | 4 | `crate-loading/crateresolve1` | E0464 (multiple candidates for a crate) lists each candidate library by its file. Native rustc names the auxiliary built into the case's directory on this host (`<case>/auxiliary-native/libcrateresolve1-1.rlib`, the `-1` from the auxiliary's `-C extra-filename`); the programs name the file analyse writes for the library set (`/out/scratch/libraries/libcrateresolve1-<metadata digest>.rlib`). The same candidates in the same order; only the path differs. |
| metadata-only-library-not-joined | real | crates/wasm-rustc-pipe | 3 | `coroutine/metadata-sufficient-for-layout` | An auxiliary's own `compile-flags` ask for `--emit=metadata`, as `cargo check` builds a dependency. Native rustc writes the `.rmeta` and the test loads it; `wasm-rustc-pipe` ends such a crate after analyse (`analysed units=0`) and joins nothing to the library set, so the test has no library to load. |
| program-host-view | noise | programs/analyse | 3 | `compile-flags/version-info-flags#long-verbose-version` | By design (analyse-lower): `--version --verbose` prints `host: wasm32-wasip1` and no `LLVM version:` line; `--print host-tuple` prints `wasm32-wasip1`; `--print target-libdir` prints the program's own path. |
| macro-program-failed | real | programs/macro | 1 | `proc-macro/span-from-proc-macro` | `tools/pipeline-macro-program.sh` did not make the macro program of a proc macro auxiliary native rustc built (or `wasm-rustc-run admit` refused it); the frozen runner called the script it replaces `macro-library`. |
| codegen-layout-error-printed | real | programs/emit | 1 | `limits/vtable` | With `--emit=mir` both sides generate code (`OutputTypes::should_codegen` counts `mir`), and building a vtable meets a type too big for the target. Native rustc's backend reports it with no span; the Cranelift backend raises it at the crate file's first byte, and its print guard writes the statement and the function's MIR to standard output as the error unwinds. |
| auxiliary-not-a-library | cannot-apply | crates/wasm-rustc-ui | 1 | `error-codes/E0462` | The auxiliary is a `staticlib` (or another type that is not a Rust library); natively it is a file in the directory the test searches, and the test checks that rustc refuses it (E0462). `wasm-rustc-pipe` ends such a crate when its units are emitted and packs nothing, and a library set has no place for a file of another kind, so there is nothing to give the test. |

## Not compared, by reason

| Reason | Cases | Most frequent detail |
|---|---|---|
| needs-llvm | 429 | `needs-llvm-components x86` 146, `needs-llvm-components aarch64` 62, `needs-llvm-components riscv` 34, `needs-llvm-components arm` 28 |
| needs-another-target | 260 | `only-x86_64` 66, `needs-asm-support` 46, `force-host` 28, `only-aarch64` 21 |
| flag-not-carried | 190 | `--diagnostic-width` 50, `--test` 39, `--error-format` 22, `--jobs` 11 |
| not-a-test | 47 | `ignore-auxiliary` 36, `should-fail` 7, `ignore-test` 4 |
| not-front-end | 35 | `run-pass` 19, `build-pass` 12, `build-fail` 2, `run-fail` 2 |
| needs-incremental-state | 30 | `incremental` 30 |
| names-a-host-path | 22 | `--remap-path-prefix={{src-base}}=remapped` 12, `--remap-path-prefix={{src-base}}/errors/auxiliary=remapped-aux` 2, `-C profile-sample-use` 2, `@{{src-base}}/argfile/commandline-argfile-missing.args` 2 |
| needs-a-debug-build-of-rustc | 15 | `needs-rustc-debug-assertions` 15 |
| needs-unwinding | 15 | `needs-unwind proc` 7, `needs-unwind` 5, `needs-unwind since` 2, `needs-unwind (affects` 1 |
| needs-an-environment | 7 | `rustc-env RUSTC_BOOTSTRAP` 6, `unset-rustc-env RUSTC_BOOTSTRAP` 1 |
| reads-outside-its-directory | 4 | `../ with auxiliaries` 1, `../: ../../data.bin is not a file under the tree` 1, `../: ../not_existing_file.md is not a file under the tree` 1, `../: ../parser is not a file under the tree` 1 |
| auxiliary-fails-natively | 2 | `open-ns-my_api_core.rs exit-1` 2 |
| directive-not-evaluated | 2 | `pp-exact` 2 |
| needs-a-process | 2 | `needs-subprocess` 2 |
