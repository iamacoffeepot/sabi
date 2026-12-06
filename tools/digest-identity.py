#!/usr/bin/env python3
"""Checks that a change to the programs or the runner left every result digest as it was.

usage: tools/digest-identity.py --old-store DIR --old-programs FILE [--old-programs FILE]...
                                --new-store DIR --new-programs FILE [--new-programs FILE]...

Each side is a store that one set of programs and host tools wrote (`<store>/runs.jsonl`, the run log) and the
programs files that named its programs (`analyse=`, `emit=`, `link=` lines; `verify corpus` and `verify tree` each
write one, and both must name the same three programs). The two sides must have been given the same inputs: the
same corpus programs, tree and suite cases, run from scratch (`pipeline-twice`, `--fresh`, `WASM_RUSTC_FRESH`).

A run is a program applied to an input. The old side's analyse program is paired with the new side's analyse
program, and so for emit and link; any other program both logs ran under one digest (a macro program the pipeline
built) is paired with itself. For each pair, every input either side ran must have been run by the other side too,
and must have ended the same way: the same result digest, or a fault of the same reason. Printed, status first:

  `same role=<role> compared=<n>` or `differ role=<role> compared=<n> differ=<n> only-old=<n> only-new=<n>`
  `differ-input role=<role> input=<digest> old=<result> new=<result>` (the first few of each role)
  `unpaired side=<old|new> program=<digest> runs=<n>` (a program ran on one side only)
  `pass digest-identity compared=<n> ...` or `FAIL digest-identity ...`

It fails when anything differs, when a program ran on one side only, when one side gave two results for one run
(impure), when a side answered a run from its memo that it never ran (`memoized`: the program did not run, so
its result proves nothing about this side's programs), or when no analyse run was compared at all (a check that compared nothing
cannot fail). Exit status 0 on pass, 1 on FAIL, 2 on a bad command line or an unreadable file.
"""

import argparse
import json
import os
import sys

ROLES = ("analyse", "emit", "link")
SHOWN_PER_ROLE = 10


def programs_of(paths):
    """The role -> digest map the programs files name; every file must agree."""
    roles = {}
    for path in paths:
        with open(path, encoding="utf-8") as file:
            for line in file:
                name, _, value = line.strip().partition("=")
                if name not in ROLES:
                    continue
                if roles.setdefault(name, value) != value:
                    raise SystemExit(f"digest-identity: {path} names {name}={value}, another file {roles[name]}")
    missing = [role for role in ROLES if role not in roles]
    if missing:
        raise SystemExit(f"digest-identity: the programs files name no {', '.join(missing)}")
    return roles


def runs_of(store):
    """program -> input -> set of endings, and the runs answered only from the memo, from one store's run log."""
    path = os.path.join(store, "runs.jsonl")
    runs, memoized = {}, set()
    with open(path, encoding="utf-8") as file:
        for line in file:
            try:
                event = json.loads(line)
            except json.JSONDecodeError:
                # A line the disk cut short is no event (the runner's own reading, `records_transition`).
                continue
            kind = event.get("event")
            if kind == "memoized":
                memoized.add((event["program"], event["input"]))
                continue
            if kind == "transition":
                ending = event["result"]
            elif kind == "fault":
                ending = f"fault:{event['reason']}"
            else:
                continue
            runs.setdefault(event["program"], {}).setdefault(event["input"], set()).add(ending)
    # A memo answer is fine where the side also ran the pair; one that stands alone proves nothing about the side.
    unproven = {(program, input_digest) for program, input_digest in memoized
                if input_digest not in runs.get(program, {})}
    return runs, len(unproven)


def compare(role, old, new):
    """Prints the pair's lines; returns (compared, failed)."""
    inputs = sorted(set(old) | set(new))
    differ, only_old, only_new, impure, shown = 0, 0, 0, 0, 0
    for input_digest in inputs:
        old_endings, new_endings = old.get(input_digest), new.get(input_digest)
        if old_endings is None:
            only_new += 1
            continue
        if new_endings is None:
            only_old += 1
            continue
        if len(old_endings) > 1 or len(new_endings) > 1:
            impure += 1
        if old_endings != new_endings:
            differ += 1
            if shown < SHOWN_PER_ROLE:
                shown += 1
                print(f"differ-input role={role} input={input_digest} old={','.join(sorted(old_endings))} "
                      f"new={','.join(sorted(new_endings))}")
    compared = len(inputs) - only_old - only_new
    failed = differ or only_old or only_new or impure
    status = "differ" if failed else "same"
    print(f"{status} role={role} compared={compared} differ={differ} only-old={only_old} only-new={only_new} "
          f"impure={impure}")
    return compared, bool(failed)


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--old-store", required=True)
    parser.add_argument("--old-programs", action="append", required=True)
    parser.add_argument("--new-store", required=True)
    parser.add_argument("--new-programs", action="append", required=True)
    arguments = parser.parse_args()

    try:
        old_roles, new_roles = programs_of(arguments.old_programs), programs_of(arguments.new_programs)
        old_runs, old_memoized = runs_of(arguments.old_store)
        new_runs, new_memoized = runs_of(arguments.new_store)
    except OSError as error:
        print(f"digest-identity: {error}", file=sys.stderr)
        return 2

    pairs = [(role, old_roles[role], new_roles[role]) for role in ROLES]
    named = set(old_roles.values()) | set(new_roles.values())
    shared = sorted((set(old_runs) & set(new_runs)) - named)
    pairs += [(f"program-{digest[:16]}", digest, digest) for digest in shared]

    failed, total, compared_by_role = False, 0, {}
    for role, old_program, new_program in pairs:
        compared, role_failed = compare(role, old_runs.get(old_program, {}), new_runs.get(new_program, {}))
        compared_by_role[role] = compared
        total += compared
        failed = failed or role_failed

    unpaired = 0
    for side, runs, roles in (("old", old_runs, old_roles), ("new", new_runs, new_roles)):
        other = new_runs if side == "old" else old_runs
        for program in sorted(set(runs) - set(roles.values()) - set(other)):
            unpaired += 1
            print(f"unpaired side={side} program={program} runs={len(runs[program])}")

    nothing_compared = compared_by_role["analyse"] == 0
    failed = failed or unpaired or old_memoized or new_memoized or nothing_compared
    status = "FAIL" if failed else "pass"
    same_programs = ",".join(role for role in ROLES if old_roles[role] == new_roles[role]) or "none"
    print(f"{status} digest-identity compared={total} analyse={compared_by_role['analyse']} "
          f"emit={compared_by_role['emit']} link={compared_by_role['link']} unpaired={unpaired} "
          f"memoized-old={old_memoized} memoized-new={new_memoized} same-programs={same_programs}")
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
