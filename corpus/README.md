# The differential corpus

Small programs with known behaviour. Each is compiled two ways and the two are compared by `rp-diff` (`harness/rp-diff`): behaviour is compared, never the bytes of the compiled module. The corpus run is the acceptance test for one Rust version.

Tied to: nothing in rustc's internals. The programs use stable Rust and `core` only; the references in `reference/<version>/` are native rustc's diagnostics text and are recorded again for each Rust version (`corpus/bin/record`); the runner is the pinned Wasmtime command line. `teams/verify/COUPLING.md` lists each dependency and how a change would show.

## One command each

Run on eve from a synced checkout (`$RP/bin/sync <team>`); the Rust version is `RP_RUST_VERSION` from `tools/env.sh`.

| Command | What it does |
|---|---|
| `corpus/bin/prove` | The acceptance test, in the form of `release/INTERFACE.md`: one `pass`, `fail` or `skip` line per case and a `proved` line. `against=native-rustc` cases are the pipeline against native rustc compiling now: `pipeline/<program>` when analyse, emit and link all ran under the runner, `pipeline-native-analyse/<program>` when analyse was the native binary outside it. A program that was not built makes them `skip ... why=<name>-not-built`. |
| `corpus/bin/programs-file <work>` | Reads the builds' `artifact` lines from `$RP/target/artifacts` (or `RP_ARTIFACTS`), puts the program modules into the store that holds the `guest-library-set`, and writes the programs file `rp-pipe` and `rp-diff`'s pipeline side read. By hand: `<directory>/bin/build \| tee -a <file>` for each program, then `RP_ARTIFACTS=<file> corpus/bin/programs-file <work>` and `RP_STORE=<store> rp-diff check --left native --right "pipeline <work>/programs" [program...]`. |
| `corpus/bin/snapshot <directory> <artifacts file>...` | For a run by hand against the teams' shared builds, which are rebuilt in place while they work: copies the programs, the native analyse binaries and the stores of the two library sets into a directory of its own and writes an artifacts file naming the copies (`RP_ARTIFACTS=<directory>/artifacts corpus/bin/prove`). A rehearsal's root needs none. |
| `rp-diff file SOURCE --left SIDE --right SIDE -- <rustc flags>` | One plain source file that is not of the corpus's shape (a file of rustc's own tests), compiled by each side with exactly its flags: compiled or not, and every diagnostic line. Never run. `harness/rp-diff/src/main.rs` has the page. |
| `corpus/bin/record` | Writes `corpus/reference/<version>/`: what native rustc of this version does with each program. Run once per Rust version and commit the result. |
| `harness/rp-diff/selfcheck` | Proves the comparison itself: native against native agrees, and a side broken on purpose is caught in exactly the programs written to break. |
| `harness/rp-pipe/selfcheck` | Proves the pipeline driver with stand-in programs: the whole graph, memoisation, purity, failures as results, faults named. It never runs a real program module, so a change to how the pipeline reads a field only a real program fills (`Compiled.linked_libraries`, `outputs`) is proved by `harness/programs/bin/prove` and `corpus/bin/prove`, not by it. |

## A program

`src/<name>.rs` is one `#![no_std]` crate. Its first line says what native rustc must observe: `//@ expect: returns`, `traps` or `fails` (does not compile). `record` refuses a program that does something else. An optional second line, `//@ flags: <rustc flags>`, gives flags that belong to the program: every side passes them after its own, so a program about a flag (the `opt_level_*` programs) keeps it whatever a side adds.

Every program has `mod support;` (`src/support.rs`): the panic handler, which traps; an output buffer with `out_*` writers; and the exports `rp_out_len` and `rp_out_byte`. The program adds `rp_main() -> i64`. A float is written through `out_f32` / `out_f64`, which write every NaN as the one quiet NaN, so a NaN compares only as "is NaN". `opaque` hides a value from constant folding so the operation is compiled and not precomputed.

It is compiled as `--edition 2024 --crate-type cdylib --target wasm32-unknown-unknown -C panic=abort -C opt-level=2 --check-cfg cfg(rp_break)` (`base_flags` in `harness/rp-diff/src/corpus.rs`), inside `src/` so that a diagnostic names `<name>.rs` and no host path, and with a sysroot that holds the target's libraries and no library source (with the source present rustc prints the host's path to it).

It runs only inside Wasmtime, through `harness/rp-diff/src/probe.wat`, which calls the three exports of one instance and prints the return value and the buffer.

## What is compared

| Channel | Compared how |
|---|---|
| `outcome` | Compiled or not; returned or trapped. |
| `return` | The 64 bits `rp_main` returned. |
| `buffer` | Every byte the program wrote. |
| `diagnostics` | The compiler's diagnostics as text: whole lines of `--error-format=json`, in order. Warnings of a program that compiles are included. |

Not compared: the module's bytes, the engine's wording of a trap, panic messages, what a program wrote before it trapped (the buffer cannot be read after a trap), NaN payloads, timing. The text of an error the linker itself reports is not compared either: native rustc's holds the linker's command line and the linker's own words, the link program has its own wording, so each such line becomes one fixed line on both sides (`LINK_ERROR` in `harness/rp-diff/src/observation.rs`). That there is one, where it stands, and the session's last lines are compared.

A program may have further source files: a directory `src/<name>/` belongs to the program `<name>`, is reached from its root file with `#[path = "<name>/..."]`, and goes into the pipeline's source tree with it (`modules_nested`).

A program may be several crates: a line `//@ dependencies: <crate> <crate>...` among the first lines names library crates in the order they are compiled; each is `src/<name>/<crate>/lib.rs`, may use the ones before it, and is a direct dependency (`--extern`) of every crate after it and of the program. Native rustc compiles each to an `rlib`; the pipeline packs each into the libraries (`rp-pipe`'s `packed library-set=` line) and marks it with `--extern <crate>`. The diagnostics of every compilation, in order, are the program's diagnostics (`crates_several`, `fail_crates_private`).

## Builds of analyse agree

`analyse-builds-agree/<program>` (in `corpus/bin/prove`, through `corpus/bin/analyse-results-agree`): the analyse module, the native release build and the native development build of the same driver must name the same `AnalyseResult` digest for every corpus program. That digest covers the diagnostics, the crate metadata and every `UnitIr`, so one byte that follows the build profile or the host shows as a failure of every program. It did happen once: Cranelift's `enable_verifier` flag followed `cfg!(debug_assertions)`, a `UnitIr` differed by one byte between builds with equal objects and modules, and a unit emitted for one build of analyse could never be remembered for another.

## Names

`fail_*` do not compile; `trap_*` trap; `warn_*` compile with warnings. `canary_*` exist to prove the harness: each behaves differently under `--cfg rp_break` in one channel (`canary_return`, `canary_buffer`, `canary_trap`, `canary_compile`, `canary_warning`). No other program may read `rp_break`.

## Adding a program

Write `src/<name>.rs` with the `//@ expect:` line and a doc line saying what it covers, run `corpus/bin/record <name>` on eve, copy `corpus/reference/<version>/<name>.txt` back and commit both. Use wrapping arithmetic unless an overflow is the point: overflow checks follow `-C opt-level`, and `selfcheck` compiles the corpus at levels 0, 2 and 3.
