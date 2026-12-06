# front-end-all: a library checked with `--emit=metadata` packed, joined with the series 21 record

`before` is the record on `75179cd` (the 21-series bundle): programs analyse=edb92f53 emit=e9a5eafc link=7696aea2. `after` is this directory's record: programs analyse=43cc4ed6 emit=58e6748b link=55e487c1, library set 553862bb, after the change that packs a library checked with `--emit=metadata` with its metadata alone (`LibraryCode::Metadata`; `library_set.v2`, `analyse.input.v2`). Both are native rustc 1.100.1 against the programs on the same 15541 files, the programs run unmemoized (`WASM_RUSTC_FRESH=1`). Written by `wasm-rustc-ui join --slice front-end-all --before <the 75179cd record> --after corpus/ui/results/1.100.1`; the join itself is below the counts.

- **Cases:** 17185 in both runs. Before: 16053 equal, 72 differ, 1060 not compared. After: 16055 equal, 70 differ, 1060 not compared.
- **Regressions:** none (`new-difference` 0, `newly-skipped` 0, `missing` 0, runner errors 0): `joined regressions=0`.
- **`fixed` 2**, the two cases of the cause `metadata-only-library-not-joined` that an auxiliary checked with `--emit=metadata` decides: `coroutine/metadata-sufficient-for-layout` (check-pass) and `rmeta/rmeta_meta_main` (check-fail). The auxiliary is now packed (`packed ... code=metadata`), the test is compiled against its set, and both sides end the same.
- **Still differing, changed: 1.** `crate-loading/crateresolve2`, the third case of that cause, now gets past its auxiliaries: both sides refuse it with the same E0464 (multiple candidates for `rmeta` dependency `crateresolve2`), and only the candidates' file names differ (native rustc's `auxiliary-native/libcrateresolve2-1.rmeta`, the programs' `/out/scratch/libraries/libcrateresolve2-<digest>.rmeta`). It moves from `kind=auxiliary` to `kind=detail` under the existing noise cause `auxiliary-library-path`, which now counts 5 cases. The cause `metadata-only-library-not-joined` has no case left and is dropped from `causes.tsv`.
- **Nothing else moved** in status, outcome, kind or place. Only values that vary from run to run: native rustc's ICE thread ids (14 cases), long-type file hashes (8), and wall times.
- **Times (hints):** this run took 374 s with 12 cases at once (the 75179cd record: 721 s with 16 at once, at a load about three times higher); native rustc 439 s and the programs 2939 s over the compared cases.

| Run | Equal | Differ | Not compared |
|---|---|---|---|
| before | 16053 | 72 | 1060 |
| after | 16055 | 70 | 1060 |

| Transition | Cases | Meaning |
|---|---|---|
| `fixed` | 2 | differed before, equal now |
| `still-differs` | 70 | differed before and differs now |
| `same` | 16053 | equal before and now |
| `still-skipped` | 1060 | not compared before or now, for the same reason |

```text
fixed case=coroutine/metadata-sufficient-for-layout	before=differ kind=auxiliary native=auxiliary-built ours=auxiliary-failed	after=same
fixed case=rmeta/rmeta_meta_main	before=differ kind=auxiliary native=auxiliary-built ours=auxiliary-failed	after=same
```

joined regressions=0
