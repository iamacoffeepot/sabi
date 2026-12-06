# tests/ui, front-end-all, Rust 1.100.1

Native rustc 1.100.1 against the programs, both run now with the same flags for `wasm32-unknown-unknown`; 15541 test files of the pinned `rust` upstream's `tests/ui` (every file of the slice).

The programs, by the digest of each module, and the library set: analyse=cdeaa0baae8c1df2bcb0379d06f5d7c9ec0964b8975abcc43d2e17a6a19723a6 emit=5767666032a5d5a44ce38636b8d2f5a0392b4c0389749191e95b62456dfd6beb link=69d0964d63841235088006ec7e7e38fa32ff762abf83da19a00f8c9d060f466e libraries=c3fca93ce8e2b9b52a8cf97e7e53fab288f4b26c5858c680aa248d238f99b366.

Took 95 seconds with 24 cases at once on 64 threads; load average 14.87 17.47 10.77 before and 36.52 24.13 13.79 after. Rows: whole listed=15541 rows=17185 missing=0 repeated=0 other-shape=0 runner-errors=0 same-but-unmet=5.

| | Cases |
|---|---|
| All cases (a test file, or one revision of it) | 17185 |
| Compared | 16102 |
| Same outcome and the same diagnostic lines | 16029 |
| Differ | 73 |
| Not compared | 1083 |

The 73 differing cases by the class of their cause: cannot-apply 30, noise 20, real 23.

Over the compared cases native rustc took 466 seconds in all and the programs 989 seconds (each case's wall time, cases side by side).

Of the 16029 equal cases, in 5 native rustc itself did not do what the test's mode says (the test assumes another target or flags this runner does not give); the two sides still agree on them.
In 30 of the equal cases the programs said more than native rustc's check (`--emit=metadata`) and exactly what its full build says: analyse always lowers, so it also reports what only code generation finds.
In 844 of the equal cases native rustc named a standard library source file by where the toolchain is installed on this host, and the programs by the path the library records (`/rustc/<commit>/...`). That prefix is replaced in native rustc's lines before comparing; nothing else is rewritten.
How `wasm-rustc-pipe` ended the equal cases (`analysed`: accepted, nothing emitted or linked; `stopped`: rustc printed what an option asked for; `none`: refused): analysed 4055, none 11917, stopped 57.

## Differences by cause

| Cause | Class | Owner | Cases | Example | What |
|---|---|---|---|---|---|
| standard-error-text-not-in-result | real | programs/analyse | 21 | `borrowck/borrowck-describe-field-generic-param-owned-box` | Native rustc writes plain text to standard error, not a JSON diagnostic, for an error found while a `--cfg` or `--check-cfg` value is parsed (`error: invalid suffix \`x\` for number literal`, `error[E0762]: unterminated character literal`). The program prints the same text on its own standard error and the result's standard error text is empty. |
| llvm-only-option | cannot-apply | programs/emit | 15 | `codegen/llvm-args-invalid-flag` | The test passes an option of the LLVM backend (`-C instrument-coverage`), which the Cranelift backend refuses. |
| long-type-file | noise | programs/analyse | 8 | `dropck/dropck_no_diverge_on_nonregular_1` | With `-Z write-long-types-to-disk=yes` a note names the file the long type was written to: `<output directory>/<crate>.long-type-<hash>.txt`. The directory is each side's own (the host's output directory, `/out/scratch` in the program) and the number is a hash of an interned pointer, which upstream's own test tool blanks. Not checked here: whether any artifact carries the file the program wrote. |
| auxiliary-file-overwritten | cannot-apply | crates/wasm-rustc-ui | 8 | `svh/changing-crates` | The test builds two versions of one crate into the same file (`a.rs`, then `a-change-lit.rs` with `#![crate_name = "a"]`), so natively the second overwrites the first and the crate built against the first finds only the newer one (E0460). A library set has no file to overwrite: both versions stay in it and analyse finds two candidates (E0464). Comparing it needs a way to drop a library from a set (or to build the test's set without the first version), which `wasm-rustc-pipe` does not have. |
| llvm-only-print | cannot-apply | programs/emit | 6 | `print-request/stability#code_models` | `--print code-models`, `relocation-models`, `stack-protector-strategies`, `target-cpus`, `target-features`, `tls-models`: native rustc prints the lists LLVM knows; the Cranelift backend has no such lists and the program prints nothing. |
| library-file-name | noise | crates/wasm-rustc-sysroot | 5 | `error-codes/E0152-duplicate-lang-items` | E0152 (duplicate lang item) names the library file the first definition was loaded from. Native rustc: `<sysroot>/lib/rustlib/<target>/lib/libcore-<hash>.rmeta`; the programs: `/out/scratch/libraries/libcore-<other hash>.rlib`. The directory is each side's own; the file name and its hash are the library set's. |
| auxiliary-library-path | noise | crates/wasm-rustc-ui | 4 | `crate-loading/crateresolve1` | E0464 (multiple candidates for a crate) lists each candidate library by its file. Native rustc names the auxiliary built into the case's directory on this host (`<case>/auxiliary-native/libcrateresolve1-1.rlib`, the `-1` from the auxiliary's `-C extra-filename`); the programs name the file analyse writes for the library set (`/out/scratch/libraries/libcrateresolve1-<metadata digest>.rlib`). The same candidates in the same order; only the path differs. |
| program-host-view | noise | programs/analyse | 3 | `compile-flags/version-info-flags#long-verbose-version` | By design (analyse-lower): `--version --verbose` prints `host: wasm32-wasip1` and no `LLVM version:` line; `--print host-tuple` prints `wasm32-wasip1`; `--print target-libdir` prints the program's own path. |
| macro-program-failed | real | programs/macro | 1 | `proc-macro/span-from-proc-macro` | `tools/pipeline-macro-program.sh` did not make the macro program of a proc macro auxiliary native rustc built (or `wasm-rustc-run admit` refused it); the frozen runner called the script it replaces `macro-library`. |
| no-check-only-mode | real | programs/analyse | 1 | `explicit-tail-calls/become-macro` | The test is only checked upstream (`--emit=metadata`), and native rustc's check accepts it. The analyse program has no check-only mode: it always lowers, and lowering this crate ends in an internal compiler error. Native rustc's full build of the same file fails too (the same `bug!` at the same source line, or, for `become`, an error of its own backend), so the difference is the missing mode, and that an internal error leaves no result (see `internal-error-no-result`). |
| auxiliary-not-a-library | cannot-apply | crates/wasm-rustc-ui | 1 | `error-codes/E0462` | The auxiliary is a `staticlib` (or another type that is not a Rust library); natively it is a file in the directory the test searches, and the test checks that rustc refuses it (E0462). `wasm-rustc-pipe` ends such a crate when its units are emitted and packs nothing, and a library set has no place for a file of another kind, so there is nothing to give the test. |

## Not compared, by reason

| Reason | Cases | Most frequent detail |
|---|---|---|
| needs-llvm | 429 | `needs-llvm-components x86` 146, `needs-llvm-components aarch64` 62, `needs-llvm-components riscv` 34, `needs-llvm-components arm` 28 |
| needs-another-target | 260 | `only-x86_64` 66, `needs-asm-support` 46, `force-host` 28, `only-aarch64` 21 |
| flag-not-carried | 213 | `--diagnostic-width` 50, `--test` 39, `--emit` 24, `--error-format` 22 |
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
