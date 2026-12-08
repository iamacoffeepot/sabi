#!/usr/bin/env python3
"""Differential verification of real crates.io workloads (including SIMD128) against native rustc."""

import argparse
import os
import subprocess
import sys
import time
from pathlib import Path

MEMBERS = ["simd-bench", "compress-parse", "jiff-text"]


def run_cmd(cmd, *, cwd=None, env=None, capture=False):
    if capture:
        res = subprocess.run(cmd, cwd=cwd, env=env, text=True, capture_output=True)
        if res.returncode != 0:
            sys.stderr.write(f"command failed ({res.returncode}): {' '.join(map(str, cmd))}\n")
            if res.stdout:
                sys.stderr.write(res.stdout)
            if res.stderr:
                sys.stderr.write(res.stderr)
            sys.exit(res.returncode)
        return res
    res = subprocess.run(cmd, cwd=cwd, env=env)
    if res.returncode != 0:
        sys.stderr.write(f"command failed ({res.returncode}): {' '.join(map(str, cmd))}\n")
        sys.exit(res.returncode)
    return res


def exec_wasm(runner: Path, wasm_path: Path):
    t0 = time.monotonic()
    res = run_cmd([str(runner), "exec", str(wasm_path)], capture=True)
    elapsed_millis = int((time.monotonic() - t0) * 1000)
    return res.stdout, elapsed_millis


def verify_member(root: Path, member: str, simd128: bool, jobs: int):
    manifest = root / "corpus/crates/Cargo.toml"
    mode_tag = "simd128" if simd128 else "default"
    work_dir = root / "build/verify/crates" / f"{member}-{mode_tag}"
    native_target_dir = root / "build/verify/crates/native-target" / mode_tag
    runner = root / "target/release/sabi-run"

    # 1. Native rustc build
    native_env = os.environ.copy()
    native_env["CARGO_TARGET_DIR"] = str(native_target_dir)
    if simd128:
        native_env["RUSTFLAGS"] = "-C target-feature=+simd128"
    else:
        native_env.pop("RUSTFLAGS", None)

    print(f"==> [{member} / {mode_tag}] native cargo build")
    run_cmd(
        [
            "cargo",
            "build",
            "--locked",
            "--release",
            "--target",
            "wasm32-wasip1",
            "--manifest-path",
            str(manifest),
            "-p",
            member,
        ],
        cwd=root,
        env=native_env,
    )
    native_wasm = native_target_dir / "wasm32-wasip1/release" / f"{member}.wasm"
    native_bytes = native_wasm.stat().st_size
    native_out, native_run_millis = exec_wasm(runner, native_wasm)

    # 2. Sabi build via cargo xtask graph
    print(f"==> [{member} / {mode_tag}] sabi graph build")
    graph_cmd = [
        "cargo",
        "xtask",
        "graph",
        "--manifest-path",
        str(manifest),
        "--work",
        str(work_dir),
        "--build",
        "--jobs",
        str(jobs),
        "--opt-level",
        "2",
    ]
    if simd128:
        graph_cmd.extend(["-C", "target-feature=+simd128"])
    graph_cmd.extend(["-p", member])
    run_cmd(graph_cmd, cwd=root)

    crate_ident = member.replace("-", "_")
    sabi_wasm = work_dir / "out" / f"{crate_ident}.wasm"
    if not sabi_wasm.is_file():
        candidates = sorted((work_dir / "out").glob("*.wasm"))
        assert candidates, f"missing sabi output wasm in {work_dir / 'out'}"
        sabi_wasm = candidates[0]
    sabi_bytes = sabi_wasm.stat().st_size
    sabi_out, sabi_run_millis = exec_wasm(runner, sabi_wasm)

    if sabi_out != native_out:
        sys.stderr.write(f"FAIL [{member} / {mode_tag}]: output mismatch!\n")
        sys.stderr.write(f"--- native ---\n{native_out}\n--- sabi ---\n{sabi_out}\n")
        sys.exit(1)

    ratio = sabi_bytes / native_bytes if native_bytes else 0.0
    print(
        f"PASS member={member} mode={mode_tag} native_bytes={native_bytes} sabi_bytes={sabi_bytes} "
        f"size_ratio={ratio:.2f}x native_run_millis={native_run_millis} sabi_run_millis={sabi_run_millis}"
    )


def main():
    parser = argparse.ArgumentParser(description="Differential verify real crates.io workloads.")
    parser.add_argument("--member", choices=MEMBERS, help="Verify a single workspace member")
    parser.add_argument("--simd128", action="store_true", help="Enable -C target-feature=+simd128")
    parser.add_argument("--jobs", type=int, default=4, help="Parallel worker jobs for sabi-pipe")
    args = parser.parse_args()

    root = Path(__file__).resolve().parent.parent
    run_cmd(["cargo", "build", "--release", "-p", "sabi-run", "-p", "sabi-pipe"], cwd=root)

    targets = [args.member] if args.member else MEMBERS
    for member in targets:
        verify_member(root, member, args.simd128, args.jobs)


if __name__ == "__main__":
    main()
