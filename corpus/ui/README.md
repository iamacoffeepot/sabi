# corpus/ui: rustc's own tests, native rustc against the programs

The tests of `tests/ui` in the pinned `rust` upstream (`upstreams.toml`, fetched by `cargo xtask fetch rust`) are put to native rustc of the same release and to the programs (through `wasm-rustc-pipe`), and the two are compared with each other, both produced now. The expected-output files beside the tests are not read: upstream's test tool normalises them.

The runner is `crates/wasm-rustc-ui`, ported from the frozen experiment's `suite/` runner. It is tied to the header directives of upstream's test tool (`src/tools/compiletest/src/directives/` and the flags in `runtest.rs` of the pinned source), the JSON form of rustc's diagnostics, and `wasm-rustc-pipe`'s command line. No rustc internals.

## Run it

```text
cargo xtask verify ui [front-end | run-pass] [--count N | --all | --list FILE] [--jobs N] [--programs FILE]
cargo xtask record ui [front-end | run-pass] [--jobs N]
```

Both need the programs (`cargo xtask build`) and, for proc macro auxiliaries, the unwinding sysroot (`cargo xtask build sysroot`; without it those cases are a skip, `needs-a-proc-macro-crate`).

- `front-end` (the default): tests upstream checks and never builds, for `wasm32-unknown-unknown`, decided by analyse alone.
- `run-pass`: tests upstream builds and runs, for `wasm32-wasip1`, through the whole graph; both modules run with `wasm-rustc-run exec`.
- `--count N` (default 500) chooses N test files evenly across the top-level directories; `--all` is every file of the slice; `--list FILE` names them, one path relative to `tests/ui` per line.
- `--jobs N` is how many cases run at once (8 by default, never more than 24).
- `--programs FILE` (`verify ui` only) puts the tests to the programs and library set a programs file names, already in `build/store`, instead of the built ones: it is how the gate is shown to fail against a side broken on purpose.

A run writes under `build/verify/ui/<version>/<run>/`: `<run>.list`, `<run>.results` (one line per case), `<run>.rows` (whether every listed case has one row), `<run>.table.md` (the counts by cause), `kept/` (the compact form below), and `cases/<test>/` with both sides' lines, the flags and `wasm-rustc-pipe`'s output, for whoever reads a difference.

**`verify ui` is read-only.** It joins its run by case id with the record in `results/<version>/<slice>-all.*`. While no record of the slice is committed it only reports. Once one is, it fails on a regression: an equal case that now differs (`new-difference`), a compared case now skipped (`newly-skipped`), a recorded case of a listed file with no row (`missing`), or a case the runner could not run (`runner-error`). A new difference whose programs' side was only stopped by the time limit is `unsettled`: reported, not failed on. Either way it fails when the run's rows are not one for every listed case. **`record ui`** runs a whole slice and writes its record into `results/<version>/`; it is the only command that writes here.

## What a case is and how it is compared

A case is a test file, or one revision of it (`//@ revisions:`). `src/plan.rs` turns its directives into rustc flags or into the reason it cannot be compared; `src/sides/` runs both sides; `src/compare.rs` compares; `src/table.rs` counts by cause using `causes.tsv`.

- **Both sides get the same flags**: the slice's target, the edition, crate type and crate name the test implies, `--cfg <revision>`, the flags upstream's test tool gives every ui test as far as the options artifact carries them (the runner's table still lists the fields of the frozen `rp.options.v3`), then the test's `compile-flags`, split as upstream splits them (a part in single quotes is one word, without its quotes) and rewritten into the spelling `wasm-rustc-pipe` reads (`-Zx` becomes `-Z x`; `-O` and `-g` become the `-C` options rustc defines them as). Unstable features are allowed on both sides (`RUSTC_BOOTSTRAP=1`, `--allow-unstable-features`), as the tests assume a nightly compiler.
- **Native rustc** runs in the test's source tree with an empty environment but `RUSTC_BOOTSTRAP=1` and `RUSTC_ICE=0` (as upstream's test tool sets it: an internal compiler error writes no report file), and `--error-format=json`; for the front end also `--emit=metadata`, which is how upstream checks a test it does not build. It uses its own sysroot, library source included. Its outcome is `ice` when it exits 101, never because of what a message says.
- **The programs**: `wasm-rustc-pipe compile --stop-after analyse` for the front end (analyse still lowers the crate, so it also reports what only code generation finds; the switch to `--emit=metadata` waits for analyse's check mode), the whole graph with `--out-module` for the run slice.
- **Equal** means the same outcome (accepted or refused), the same diagnostic lines byte for byte and in order, the same standard output, and the same other text on standard error (the lines of native rustc's standard error that are not JSON diagnostics, against the result's standard error text). One thing is rewritten, and marked on the case (`library-path=replaced`): native rustc names a library source file by where the toolchain is installed on the host, the programs by the path the library records (`/rustc/<commit>/...`).
- **`rustc-env`** sets a variable in native rustc's environment and is given to the programs with `wasm-rustc-pipe --env` (`Options.environment`). `unset-rustc-env` needs nothing, since both sides start from an empty environment; either directive on `RUSTC_BOOTSTRAP` is a skip.
- **Auxiliary crates** (`aux-build`, `aux-crate`, `proc-macro`; `src/auxiliary.rs`) are built first, as upstream's test tool builds them: each a library with its own directives, the test's revision as a cfg and no `-A unused`, an auxiliary's own auxiliaries before it, each file once. Natively into `<case>/auxiliary-native`, which the test then gets with `-L` (and `--extern NAME=<rlib>` for an `aux-crate`); through `wasm-rustc-pipe` each compiled against the set the one before it joined (`packed library-set=`), the test then with `--libraries <the last set> --extern NAME`. A proc macro auxiliary is built for the host natively, and for the programs by `tools/pipeline-macro-program.sh` from the test's tree (`--source-dir`, with the auxiliary's own flags as `--rustc-arg`), then admitted with `wasm-rustc-run admit` and given as `--proc-macro NAME=METADATA,PROGRAM`. `add-minicore` builds `tests/auxiliary/minicore.rs` last, with the test's own flags, then `--crate-type rlib -C panic=abort` and `minicore-compile-flags`. An auxiliary native rustc cannot build makes the case a skip (`auxiliary-fails-natively`); one only the programs fail on is a difference with `kind=auxiliary`.
- In the front end, when analyse says more than native rustc's check, native rustc is run again as a full build; if the two then agree in full the case is equal and marked `native-mode=build`.
- **In the run slice** each side's module is run with `wasm-rustc-run exec` under the same name from a directory of its own, with the test's `run-flags`, only its `exec-env` variables and no file system; standard output, standard error and how it ended must be equal. A trap keeps what the module wrote, adds `wasm-rustc-run: trapped reason=<code>` and exits 134 on both sides. After a failed link, what the compiler said is read from a second `wasm-rustc-pipe` call that stops after analyse.
- A case that cannot be put to the programs is a `skip` with a one-word reason, never a pass.
- A differing case's line says what each side has at the first difference inside a diagnostic (`native-detail=`, `ours-detail=`), the first line of the program's own standard error (`ours-printed=`) and its panic line (`ours-panic=`), which is what `causes.tsv` matches on.

## The causes file

`causes.tsv` has one row per cause of a difference: id, class (`real`, `cannot-apply`, `noise`), owner (the directory that holds the cause), what a result line contains, a sentence. `wasm-rustc-ui table` gives the first matching row to each differing case and counts; a case no row matches is printed as `unclassified` with the kind and place of its difference. The rows describe the programs as they are today, not the Rust version: delete a row when its cause is fixed.

## Results for a version

`results/<version>/` holds, for each recorded slice, the table and a compact form of the result lines (`wasm-rustc-ui keep`): `<slice>.table.md`, `<slice>.differ.results` (every differing line, whole), `<slice>.same.tsv` (case, mode, then only the fields that are not the usual ones), `<slice>.skip.tsv` (case, mode, reason, detail), and notes written by hand beside them (`*.md`). `<slice>.from-<commit>.md` joins a record with an older one by case id (`wasm-rustc-ui join`): what moved, and each case that did. A path of the host that ran the slice is written as a placeholder: `$ROOT` for the workspace root, `$SYSROOT` for native rustc's sysroot and `$UPSTREAM` for the upstreams' directory, so a record is the same on any host. Only the recorded text is rewritten; the join's verdicts read the case id, the status, and the outcome and reason words, never that text.
