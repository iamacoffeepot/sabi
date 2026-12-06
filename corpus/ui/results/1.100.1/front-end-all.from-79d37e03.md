# front-end-all: this record joined with the frozen experiment's (79d37e03)

`before` is the frozen experiment's record of the same slice (commit 79d37e03, `suite/results/1.100.1/front-end-all.*`; programs analyse=5bf061fc emit=33459b40 link=79e2501d, library set d49a0e69). `after` is this directory's record (programs analyse=cdeaa0ba emit=57676660 link=69d0964d, library set c3fca93c; `front-end-all.table.md` has the full digests). Both are native rustc 1.100.1 against the programs on the same 15541 files, analyse stopped with `--stop-after analyse`. Written by `wasm-rustc-ui join --slice front-end-all --before <frozen results> --after corpus/ui/results/1.100.1`; the join itself is below the counts.

- **Cases:** 17185 in both runs. Before: 16025 equal, 75 differ, 1085 not compared. After: 16029 equal, 73 differ, 1083 not compared.
- **New differences:** none (`new-difference` 0, `newly-compared-differs` 0). Nothing newly skipped, nothing missing, no runner error: `joined regressions=0`.
- **Differences gone:** 2 `fixed`, both the frozen run's `direct-file-read` cause (rustc reading a file the program could not see: `macros/not-utf8`, `modules/module_suggestion_when_module_not_found/suggestion`); no case matches that row now. 2 cases are compared for the first time and equal (`attributes/z-crate-attr/injection`, `macros/cfg_select`): the frozen runner skipped them as `flag-not-carried` because it split a quoted `compile-flags` part wrongly; this runner splits as upstream does (CO-3).
- **Still differing, changed:** of the 73 still-differs cases, one changed how it differs: `mir/lint/storage-live` (native rustc ICEs, the program refuses) differed before in a diagnostic's children (the program's `delayed at ... disabled backtrace` note) and now only in the outcome: native rustc writes the same note now. The one change on native rustc's side is that this runner sets `RUSTC_ICE=0`, as upstream's test tool does, which is the likely reason; not checked further. The other 72 have the same kind, place, outcomes and run fields.
- **By cause** (cases before -> after): `direct-file-read` 2 -> 0, `macro-library-failed` 1 -> `macro-program-failed` 1 (renamed); every other cause the same count.

## The join

| Run | Equal | Differ | Not compared |
|---|---|---|---|
| before | 16025 | 75 | 1085 |
| after | 16029 | 73 | 1083 |

| Transition | Cases | Meaning |
|---|---|---|
| `fixed` | 2 | differed before, equal now |
| `newly-compared-same` | 2 | not compared before, equal now |
| `still-differs` | 73 | differed before and differs now |
| `same` | 16025 | equal before and now |
| `still-skipped` | 1083 | not compared before or now, for the same reason |

```text
fixed case=macros/not-utf8	before=differ kind=detail native=fail ours=fail	after=same
fixed case=modules/module_suggestion_when_module_not_found/suggestion	before=differ kind=detail native=fail ours=fail	after=same
newly-compared-same case=attributes/z-crate-attr/injection	before=skip flag-not-carried	after=same
newly-compared-same case=macros/cfg_select	before=skip flag-not-carried	after=same
```

joined regressions=0
