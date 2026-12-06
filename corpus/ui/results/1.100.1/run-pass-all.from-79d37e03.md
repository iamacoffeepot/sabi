# run-pass-all: this record joined with the frozen experiment's (79d37e03)

`before` is the frozen experiment's record of the same slice (commit 79d37e03, `suite/results/1.100.1/run-pass-all.*`; programs analyse=5bf061fc emit=33459b40 link=79e2501d, library set d49a0e69). `after` is this directory's record (programs analyse=cdeaa0ba emit=57676660 link=69d0964d, library set 4d68d3b7; `run-pass-all.table.md` has the full digests). Both are native rustc 1.100.1 against the programs on the same 3795 files for `wasm32-wasip1`, each module run in Wasmtime. Written by `wasm-rustc-ui join --slice run-pass-all --before <frozen results> --after corpus/ui/results/1.100.1`; the join itself is below the counts.

- **Cases:** 4034 in both runs. Before: 3469 equal, 77 differ, 488 not compared. After: 3477 equal, 69 differ, 488 not compared.
- **New differences:** none (`new-difference` 0, `newly-compared-differs` 0). Nothing newly skipped, nothing missing, no runner error: `joined regressions=0`.
- **Differences gone:** 8 `fixed`, all with both sides built before. By the frozen table's causes: `constants-not-merged` 5 -> 1 (the four whose program aborted with exit 134: `consts/const-mut-refs-crate`, `consts/issue-33537`, `mir/mir_misc_casts`, `mir/mir_raw_fat_ptr`), `eii-default-chosen-over-impl` 2 -> 0 and `eii-default-not-linked` 1 -> 0 (the three `eii/...#rlib` cases, one of which did not link), `hash-order-random` 1 -> 0 (`collections/hashmap/hashmap-debug-format`; that row is noise, a random order, and may come back).
- **Still differing, changed:** none of the 69 still-differs cases changed kind, place, outcomes or run fields. The two `standard-error-text-not-in-result` cases of the frozen table are counted under this repository's `rustc-log-backtrace-unsupported` and `rustc-log-library-path` rows: the same cases, a finer cause.
- **Time limit:** the same 2 cases ended at the programs' time limit in both runs (`iterators/iter-count-overflow-ndebug`, `iterators/iter-position-overflow-ndebug`, `ours-run=timeout`).

## The join

| Run | Equal | Differ | Not compared |
|---|---|---|---|
| before | 3469 | 77 | 488 |
| after | 3477 | 69 | 488 |

| Transition | Cases | Meaning |
|---|---|---|
| `fixed` | 8 | differed before, equal now |
| `still-differs` | 69 | differed before and differs now |
| `same` | 3469 | equal before and now |
| `still-skipped` | 488 | not compared before or now, for the same reason |

```text
fixed case=collections/hashmap/hashmap-debug-format	before=differ kind=none native=pass ours=pass run=differs native-run=exit-0 ours-run=exit-0	after=same
fixed case=consts/const-mut-refs-crate	before=differ kind=none native=pass ours=pass run=differs native-run=exit-0 ours-run=exit-134	after=same
fixed case=consts/issue-33537	before=differ kind=none native=pass ours=pass run=differs native-run=exit-0 ours-run=exit-134	after=same
fixed case=eii/default/call_impl#rlib	before=differ kind=none native=pass ours=pass run=differs native-run=exit-0 ours-run=exit-0	after=same
fixed case=eii/static/cross_crate_def#rlib	before=differ kind=none native=pass ours=pass run=not-linked	after=same
fixed case=eii/static/default_cross_crate_explicit#rlib	before=differ kind=none native=pass ours=pass run=differs native-run=exit-0 ours-run=exit-0	after=same
fixed case=mir/mir_misc_casts	before=differ kind=none native=pass ours=pass run=differs native-run=exit-0 ours-run=exit-134	after=same
fixed case=mir/mir_raw_fat_ptr	before=differ kind=none native=pass ours=pass run=differs native-run=exit-0 ours-run=exit-134	after=same
```

joined regressions=0
