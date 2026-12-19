#!/usr/bin/env python3
"""Benchmark a compiled tree program (native rustc vs sabi pipeline) under sabi-run exec.

Reports module size, median wall time, median work time (minus startup), and work ratio.

Fails when the two sides print something else, and when the pipeline's program has become slower or larger than the
limits below allow. The limits are on fuel (about one unit a WebAssembly instruction) and on size, which the same
compiler gives exactly on every machine. The times are only reported: they follow the machine and its load.
"""

import argparse
import os
import re
import resource
import statistics
import subprocess
import sys
import time


# The most the pipeline's program may spend and weigh, as a ratio to native rustc's at -O3. Lower a limit when a change
# improves on it, so that the gain is kept. Raise one only with the reason in the same commit.
MOST_WORK_FUEL_RATIO = 1.38
MOST_MODULE_BYTES_RATIO = 1.20


def fuel_spent(runner: str, module: str, rounds: int) -> int:
    finished = subprocess.run([runner, "fuel", module, "--", str(rounds)], capture_output=True, text=True)
    found = re.match(r"exited status=\d+ fuel=(\d+) ", finished.stdout)
    if not found:
        raise SystemExit(f"sabi-run fuel gave no count for {module}: {finished.stdout}{finished.stderr}")
    return int(found[1])


def children_cpu_millis() -> int:
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return int((usage.ru_utime + usage.ru_stime) * 1000)


def run_once(command: list[str]) -> tuple[subprocess.CompletedProcess[bytes], int, int]:
    processor = children_cpu_millis()
    started = time.monotonic()
    finished = subprocess.run(command, capture_output=True)
    wall_millis = int((time.monotonic() - started) * 1000)
    return finished, wall_millis, children_cpu_millis() - processor


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--work", required=True)
    parser.add_argument("--program", default="rp_tree_large")
    parser.add_argument("--rounds", type=int, default=500)
    parser.add_argument("--repeat", type=int, default=3)
    parser.add_argument("--fuel-rounds", type=int, default=50)
    arguments = parser.parse_args()

    repo_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    runner = os.path.join(repo_root, "target", "release", "sabi-run")
    if not os.path.isfile(runner):
        raise SystemExit(f"missing {runner} (build release sabi-run first)")

    modules = {
        "native": os.path.join(arguments.work, "native", arguments.program, f"{arguments.program}.wasm"),
        "pipeline": os.path.join(arguments.work, "pipeline", f"{arguments.program}.wasm"),
    }
    for side, module in modules.items():
        if not os.path.isfile(module):
            raise SystemExit(f"missing {side} module at {module} (run `cargo xtask verify tree` first)")

    walls: dict[tuple[str, int], list[int]] = {(side, r): [] for side in modules for r in (0, arguments.rounds)}
    processors: dict[tuple[str, int], list[int]] = {key: [] for key in walls}
    outputs: dict[tuple[str, int], tuple[int, bytes, bytes]] = {}

    for _ in range(arguments.repeat):
        for rounds in (0, arguments.rounds):
            for side, module in modules.items():
                finished, wall, cpu = run_once([runner, "exec", module, "--", str(rounds)])
                walls[(side, rounds)].append(wall)
                processors[(side, rounds)].append(cpu)
                outputs[(side, rounds)] = (finished.returncode, finished.stdout, finished.stderr)

    work: dict[str, float] = {}
    for side, module in modules.items():
        median = statistics.median(walls[(side, arguments.rounds)])
        start = statistics.median(walls[(side, 0)])
        work[side] = median - start
        each = ",".join(str(w) for w in walls[(side, arguments.rounds)])
        print(
            f"speed side={side} module_bytes={os.path.getsize(module)} rounds={arguments.rounds} "
            f"wall_millis={median:.0f} cpu_millis={statistics.median(processors[(side, arguments.rounds)]):.0f} "
            f"start_wall_millis={start:.0f} work_wall_millis={work[side]:.0f} walls={each}",
            flush=True,
        )

    native = outputs[("native", arguments.rounds)]
    pipeline = outputs[("pipeline", arguments.rounds)]
    status = "same" if native == pipeline else "differing"
    ratio = work["pipeline"] / work["native"] if work["native"] > 0 else float("nan")
    print(
        f"{status} program={arguments.program} rounds={arguments.rounds} exit={native[0]} "
        f"stdout_bytes={len(native[1])} ratio_work={ratio:.2f} cpus={os.cpu_count()} "
        f"load_average={os.getloadavg()[0]:.1f}",
        flush=True,
    )

    # Counting fuel slows a run, so it is done on runs of their own and with fewer rounds: the ratio does not need more.
    work_fuel = {
        side: fuel_spent(runner, module, arguments.fuel_rounds) - fuel_spent(runner, module, 0)
        for side, module in modules.items()
    }
    ratios = {
        "work_fuel": (work_fuel["pipeline"] / work_fuel["native"], MOST_WORK_FUEL_RATIO),
        "module_bytes": (
            os.path.getsize(modules["pipeline"]) / os.path.getsize(modules["native"]),
            MOST_MODULE_BYTES_RATIO,
        ),
    }
    within = True
    for measure, (ratio, most) in ratios.items():
        verdict = "within" if ratio <= most else "over"
        within = within and ratio <= most
        print(f"{verdict} limit={measure} ratio={ratio:.4f} most={most}", flush=True)

    return 0 if status == "same" and within else 1


if __name__ == "__main__":
    sys.exit(main())
