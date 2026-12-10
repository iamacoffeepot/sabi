#!/usr/bin/env python3
"""Compiles the library crates of cargo packages for `wasm32-wasip1` through the pipeline, crate by crate.

usage: pipeline-crates --programs FILE --libraries DIGEST --work DIR --panic abort|unwind
                       --workspace DIR --package NAME [--package NAME]...

Cargo builds the packages for the target once, with stock rustc, in a target directory of its own under
`--work`, only to say what each crate's compilation is: `cargo build -vv` prints the rustc command line of each
crate, with the `--cfg` lines the build scripts printed and cargo's `CARGO_PKG_*` variables. Nothing that build
makes is used. The build scripts run natively under cargo, as the owner allowed for the macro test inputs.

Each crate is then compiled by team verify's `sabi-pipe compile` (analyse, then emit per unit) against the
libraries packed so far, starting from `--libraries`: a library crate's line is `packed library-set=<digest>`,
and that set, which holds the libraries it was compiled against and the crate, is the next crate's libraries.
`SABI_STORE` names the store; `SABI_PIPE` the `sabi-pipe` tool.

What is carried from cargo's command line: the crate name, edition, crate types, `--cfg`, `--check-cfg`,
`--cap-lints`, the target, the crates named with `--extern` (by name) and the `CARGO_PKG_*` and
`CARGO_CRATE_NAME` variables. `-C panic` is `--panic`, and `-C opt-level=2`. A crate whose source is not
under cargo's registry is one of ours and may use unstable features (`bin/settings` exports
`RUSTC_BOOTSTRAP`). Paths cargo hands a crate (`CARGO_MANIFEST_DIR`, `OUT_DIR`) are not carried: a crate that
reads one fails to compile, and that is a finding.

Prints one line per crate, status first, and a last line:
    crate name=<crate> status=<sabi-pipe's crate line> [library-set=<digest>]
    libraries library-set=<digest> crates=<compiled> failed=<count>
Stops at the first crate that does not pack, since every later crate may depend on it. Exit status 0 when every
crate packed, 1 otherwise.
"""

import argparse
import os
import shlex
import subprocess
import sys

KEPT_WITH_VALUE = {"--crate-name", "--crate-type", "--cfg", "--check-cfg", "--cap-lints", "--target", "--edition"}
CARRIED_VARIABLES = ("CARGO_PKG_", "CARGO_CRATE_NAME")


def parse_arguments():
    parser = argparse.ArgumentParser()
    parser.add_argument("--programs", required=True)
    parser.add_argument("--libraries", required=True)
    parser.add_argument("--work", required=True)
    parser.add_argument("--panic", required=True, choices=["abort", "unwind"])
    parser.add_argument("--workspace", required=True)
    parser.add_argument("--package", action="append", required=True)
    return parser.parse_args()


def compilations(arguments, target_dir):
    """The rustc command lines cargo ran for the target, in the order it ran them, as (variables, words)."""
    command = ["cargo", "build", "-vv", "-j", "1", "--color", "never", "--release", "--target", "wasm32-wasip1",
               "--target-dir", target_dir]
    for package in arguments.package:
        command += ["-p", package]
    environment = dict(os.environ)
    environment["CARGO_TERM_COLOR"] = "never"
    environment["CARGO_TARGET_WASM32_WASIP1_RUSTFLAGS"] = f"-Cpanic={arguments.panic}"
    finished = subprocess.run(command, cwd=arguments.workspace, env=environment, capture_output=True, text=True)
    if finished.returncode != 0:
        sys.stderr.write(finished.stderr[-4000:])
        sys.exit("pipeline-crates: cargo could not build the packages with stock rustc")
    blocks = []
    pending = None
    for raw_line in finished.stderr.splitlines():
        if pending is None:
            stripped = raw_line.lstrip()
            if not stripped.startswith("Running `"):
                continue
            if stripped.rstrip().endswith("`"):
                blocks.append(stripped.rstrip()[len("Running `"):-1])
            else:
                pending = stripped[len("Running `"):]
        else:
            if raw_line.rstrip().endswith("`"):
                blocks.append(pending + "\n" + raw_line.rstrip()[:-1])
                pending = None
            else:
                pending += "\n" + raw_line
    found = []
    for block in blocks:
        words = shlex.split(block)
        variables = {}
        while words and "=" in words[0] and not words[0].startswith("-"):
            name, value = words.pop(0).split("=", 1)
            variables[name] = value
        targeted = "--target" in words and words[words.index("--target") + 1] == "wasm32-wasip1"
        is_build_script = "--crate-name" in words and words[words.index("--crate-name") + 1].startswith("build_script")
        if words and targeted and not is_build_script:
            found.append((variables, words[1:]))
    return found


def translated(arguments, variables, words):
    """sabi-pipe's arguments for one crate: (source directory, root, sabi-pipe options, rustc flags)."""
    flags = []
    options = []
    root = None
    at = 0
    while at < len(words):
        word = words[at]
        if word in KEPT_WITH_VALUE:
            flags += [word, words[at + 1]]
            at += 2
            continue
        if word.startswith("--edition="):
            flags += ["--edition", word.split("=", 1)[1]]
        elif word == "--extern":
            name = words[at + 1].split("=", 1)[0].split(":")[-1]
            options += ["--extern", name]
            at += 2
            continue
        elif word in ("-C", "-L", "--out-dir", "--emit", "--error-format", "--json", "--diagnostic-width"):
            at += 2
            continue
        elif not word.startswith("-") and word.endswith(".rs"):
            root = word
        at += 1
    source = variables["CARGO_MANIFEST_DIR"]
    if not os.path.isabs(root):
        root = os.path.join(arguments.workspace, root)
    root = os.path.relpath(os.path.realpath(root), os.path.realpath(source))
    for name in sorted(variables):
        if name.startswith(CARRIED_VARIABLES):
            options += ["--env", f"{name}={variables[name]}"]
    ours = f"{os.sep}registry{os.sep}src{os.sep}" not in os.path.realpath(source)
    if ours:
        options.append("--allow-unstable-features")
    flags += ["-C", f"panic={arguments.panic}", "-C", "opt-level=2"]
    return source, root, options, flags


def main():
    arguments = parse_arguments()
    os.makedirs(arguments.work, exist_ok=True)
    pipe = os.environ.get("SABI_PIPE") or os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "target", "release", "sabi-pipe")
    libraries = arguments.libraries
    compiled = 0
    for variables, words in compilations(arguments, os.path.join(arguments.work, "cargo")):
        name = words[words.index("--crate-name") + 1]
        source, root, options, flags = translated(arguments, variables, words)
        command = [pipe, "compile", "--programs", arguments.programs, "--source", source, "--root", root,
                   "--libraries", libraries, "--scratch", os.path.join(arguments.work, name), *options, "--", *flags]
        finished = subprocess.run(command, capture_output=True, text=True)
        log = os.path.join(arguments.work, f"{name}.log")
        with open(log, "w") as written:
            written.write(shlex.join(command) + "\n" + finished.stdout + finished.stderr)
        crate_lines = [line for line in finished.stdout.splitlines() if not line.startswith(("input ", "ran "))]
        status = crate_lines[-1] if crate_lines else f"no-crate-line exit={finished.returncode}"
        packed = status.startswith("packed library-set=")
        if not packed:
            print(f"crate name={name} status={status.split(' ', 1)[0]} log={log}")
            print(f"libraries library-set={libraries} crates={compiled} failed=1")
            return 1
        libraries = status.split()[1].split("=", 1)[1]
        compiled += 1
        print(f"crate name={name} status=packed library-set={libraries}")
    print(f"libraries library-set={libraries} crates={compiled} failed=0")
    return 0


if __name__ == "__main__":
    sys.exit(main())
