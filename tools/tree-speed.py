#!/usr/bin/env python3
"""Benchmark a compiled tree program (native rustc vs wasm-rustc pipeline) under wasm-rustc-run exec.

Reports module size, median wall time, median work time (minus startup), and work ratio.
"""

import argparse
import os
import resource
import statistics
import subprocess
import sys
import time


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
    arguments = parser.parse_args()

    repo_root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    runner = os.path.join(repo_root, "target", "release", "wasm-rustc-run")
    if not os.path.isfile(runner):
        raise SystemExit(f"missing {runner} (build release wasm-rustc-run first)")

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
    return 0 if status == "same" else 1


if __name__ == "__main__":
    sys.exit(main())
