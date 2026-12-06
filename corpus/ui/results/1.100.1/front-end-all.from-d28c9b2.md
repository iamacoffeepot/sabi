# front-end-all: the check-mode record joined with the `--stop-after analyse` record

`before` is the record series 3 committed (`d28c9b2` on this branch): programs analyse=cdeaa0ba emit=57676660 link=69d0964d, library set c3fca93c, the front end run with `--stop-after analyse` alone, so analyse lowered every crate, and native rustc checked (`--emit=metadata`) and built again when analyse said more. `after` is this directory's record: programs analyse=edb92f53 emit=e9a5eafc link=7696aea2 (series 1 to 12), library set c3fca93c, both sides checked (`--emit=metadata` after the case's own flags) and a test's own `--emit` carried. Both are native rustc 1.100.1 against the programs on the same 15541 files. Written by `wasm-rustc-ui join --slice front-end-all --before <the series 3 record> --after corpus/ui/results/1.100.1`; the join itself is below the counts.

The old runner run on the new programs (series 1 to 12, fresh store) gives exactly the `before` record: 16029 equal, 73 differ, 1083 not compared, every case the same transition `same`, `still-differs` or `still-skipped`. So every change below is the runner's, none the programs'.

- **Cases:** 17185 in both runs. Before: 16029 equal, 73 differ, 1083 not compared. After: 16053 equal, 72 differ, 1060 not compared.
- **Regressions:** none (`new-difference` 0, `newly-skipped` 0, `missing` 0, runner errors 0): `joined regressions=0`.
- **`fixed` 5**, each a crate native rustc's check accepts or refuses cleanly and analyse's lowering broke (internal errors in `elaborate_box_derefs`, `validate`, `ty/instance.rs` and `mir/consts.rs`; `WebAssembly 'tail-call' feature not enabled` for `become`). A check does not lower, on either side. The old table gave 4 of them to `standard-error-text-not-in-result` (the first row their line matched) and `explicit-tail-calls/become-macro` to `no-check-only-mode`; no case matches that row now and it is deleted. The 3 `check-pass` ones need series 7: without it the check of their `bin` crate panics in analyse (`native_libraries.rs:132`).
- **`newly-compared-same` 19 and `newly-compared-differs` 4**: of the 24 cases skipped as `flag-not-carried --emit` (a test's or an auxiliary's own `--emit`), 23 are compared now; `compile-flags/invalid/emit-output-types-without-args` stays a skip, its `--emit` has no value. 19 are equal, among them every `--emit=mir,link` and `--emit link` test (analyse lowers, as native rustc builds). The 4 differences have causes of their own: `metadata-only-library-not-joined` 3 (an auxiliary built with `--emit=metadata` is not joined to a library set: `coroutine/metadata-sufficient-for-layout`, `crate-loading/crateresolve2`, `rmeta/rmeta_meta_main`) and `codegen-layout-error-printed` 1 (`limits/vtable`).
- **Equal only to native rustc's full build before: 30**, now equal to its check (`native-mode=build` gone; the fallback that built natively is removed). 4 of them, `check-pass` tests, change outcome: both sides failed the build and both pass the check (`abi/compatibility#host`, `abi/unsized-args-in-c-abi-issues-94223-115845`, `lint/non-snake-case/non-snake-ffi-issue-31924`, `nll/polonius/array-literal-index-oob-2024`).
- **Still differing, changed:** none of the 68 in status, outcome, kind or place. Only values that vary from run to run moved: native rustc's ICE thread ids (14), long-type file hashes (8), and one memo count in a `complaint`.
- **By cause** (cases before -> after): `standard-error-text-not-in-result` 21 -> 17, `no-check-only-mode` 1 -> 0 (row deleted), `metadata-only-library-not-joined` 0 -> 3 (new), `codegen-layout-error-printed` 0 -> 1 (new); every other cause the same count.

## The join

| Run | Equal | Differ | Not compared |
|---|---|---|---|
| before | 16029 | 73 | 1083 |
| after | 16053 | 72 | 1060 |

| Transition | Cases | Meaning |
|---|---|---|
| `fixed` | 5 | differed before, equal now |
| `newly-compared-same` | 19 | not compared before, equal now |
| `newly-compared-differs` | 4 | not compared before, differs now |
| `still-differs` | 68 | differed before and differs now |
| `same` | 16029 | equal before and now |
| `still-skipped` | 1060 | not compared before or now, for the same reason |

```text
fixed case=borrowck/borrowck-describe-field-generic-param-owned-box	before=differ kind=both native=fail ours=fail	after=same
fixed case=coercion/vtable-impossible-predicates-async	before=differ kind=extra native=pass ours=fail	after=same
fixed case=const-generics/generic_const_exprs/poly-const-uneval-ice-106423	before=differ kind=extra native=pass ours=fail	after=same
fixed case=explicit-tail-calls/become-macro	before=differ kind=extra native=pass ours=fail	after=same
fixed case=type-alias-impl-trait/type-error-drop-elaboration	before=differ kind=both native=fail ours=fail	after=same
newly-compared-same case=comptime/emit-mir	before=skip flag-not-carried	after=same
newly-compared-same case=const-generics/mgca/type-const-free-value-used-in-body	before=skip flag-not-carried	after=same
newly-compared-same case=const_prop/ice-assert-fail-div-by-zero	before=skip flag-not-carried	after=same
newly-compared-same case=consts/const-eval/unused-broken-const	before=skip flag-not-carried	after=same
newly-compared-same case=consts/issue-67696-const-prop-ice	before=skip flag-not-carried	after=same
newly-compared-same case=consts/issue-68264-overflow	before=skip flag-not-carried	after=same
newly-compared-same case=consts/issue-96169	before=skip flag-not-carried	after=same
newly-compared-same case=drop/drop_elaboration_with_errors	before=skip flag-not-carried	after=same
newly-compared-same case=drop/recursion-check-on-erroneous-impl	before=skip flag-not-carried	after=same
newly-compared-same case=limits/vtable-try-as-dyn#full-debuginfo	before=skip flag-not-carried	after=same
newly-compared-same case=limits/vtable-try-as-dyn#no-debuginfo	before=skip flag-not-carried	after=same
newly-compared-same case=lint/lint-type-overflow3	before=skip flag-not-carried	after=same
newly-compared-same case=mir/issue-60390	before=skip flag-not-carried	after=same
newly-compared-same case=mir/issue-66930	before=skip flag-not-carried	after=same
newly-compared-same case=no_std/no-std-no-start-binary	before=skip flag-not-carried	after=same
newly-compared-same case=rmeta/rmeta	before=skip flag-not-carried	after=same
newly-compared-same case=trivial-bounds/trivial-bounds-inconsistent-associated-functions	before=skip flag-not-carried	after=same
newly-compared-same case=unsized/issue-115203	before=skip flag-not-carried	after=same
newly-compared-same case=unsized/issue-115809	before=skip flag-not-carried	after=same
newly-compared-differs case=coroutine/metadata-sufficient-for-layout	before=skip flag-not-carried	after=differ kind=auxiliary native=auxiliary-built ours=auxiliary-failed
newly-compared-differs case=crate-loading/crateresolve2	before=skip flag-not-carried	after=differ kind=auxiliary native=auxiliary-built ours=auxiliary-failed
newly-compared-differs case=limits/vtable	before=skip flag-not-carried	after=differ kind=detail native=fail ours=fail
newly-compared-differs case=rmeta/rmeta_meta_main	before=skip flag-not-carried	after=differ kind=auxiliary native=auxiliary-built ours=auxiliary-failed
```

joined regressions=0
