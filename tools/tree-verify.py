#!/usr/bin/env python3
"""Compiles a cargo dependency tree crate by crate, through the pipeline and with native rustc, for `wasm32-wasip1`;
compares each crate, and runs each program in Wasmtime on both sides.

usage: corpus/bin/tree --work DIR [--workspace DIR] [--libraries DIGEST] [--sides native|both] [--times] [--cold]
                      [--lints warn|own] [--rustflags FLAGS] PACKAGE...

Run it in a root, after the root's builds: `corpus/bin/in-root <root> <root>/wt/release/corpus/bin/tree ...`
(`tools/build-version 1.100.1 --no-proofs` makes such a root). PACKAGE names a `bin` package of the workspace
(default `corpus/tree`): `rp-tree-large`, `rp-tree-serde-user`, `rp-tree-hashbrown-user`.

What happens, in order:

1. Every registry package in the workspace's `Cargo.lock` must have the version and checksum that the pinned rust
   tree's own lockfile gives it (`$RP/upstream/rust-<version>/Cargo.lock`; CHARTER.md, decisions: "Dependencies an
   upstream pins"). Cargo fetches the sources and checks them against those checksums.
2. Cargo says what it would compile (`cargo build --unit-graph --release --target wasm32-wasip1`): each crate,
   its features, its dependencies under their extern names, its profile. Nothing is built and no build script is
   run. A package with a build script takes what the script would print from `<workspace>/build-scripts.toml`,
   stated by hand; one with no entry there stops the run.
3. The proc macro crate (`serde_derive`) is made twice: as a macro program by the pipeline alone (team macro's
   `programs/macro/bin/pipeline-macro-program`, whose libraries cargo describes and whose build scripts of
   `proc-macro2` and `quote` cargo runs natively, as for team macro's own serde case), and natively as the proc
   macro library native rustc loads (CHARTER.md, decisions: "Native macro reference").
4. Each crate for the target, dependencies first, is compiled by native rustc and by `rp-pipe compile` with the
   same rustc flags: cargo's for that unit (`--crate-name`, `--edition`, `--crate-type`, `--cfg feature=...`,
   `--check-cfg`, `-C opt-level=3 -C embed-bitcode=no -C strip=debuginfo -C metadata=<digest of the unit>`,
   `--cap-lints allow` for a registry crate, `--target`) and the same compile-time environment (`CARGO_PKG_*`,
   `CARGO_CRATE_NAME`, `CARGO_PRIMARY_PACKAGE` for a member, `OUT_DIR` for a build script's files). Each side
   names the libraries its own way: native rustc `--extern NAME=<rlib>` and `-L dependency=`, the pipeline
   `--libraries <the set packed so far> --extern NAME` and `--proc-macro serde_derive=<metadata>,<program>`.
   Each crate's source tree is a copy of its package (and `out/` for a build script's files), with the root
   given relative to it; native rustc runs in that copy. `OUT_DIR` is `<copy>/out` natively and `/out` in the
   pipeline, whose source tree is rooted at `/`; it is the one value that differs, and only by that prefix.
5. Compared per crate: whether it compiled, and every diagnostic (level, code, message, each span's file, line
   and column, the rendered text), with the copy's path and the standard library's host prefix mapped to the
   pipeline's names. For a program, also: both modules run under the Wasmtime the runner's settings describe
   (`rp-run settings --command-flags`), and standard output, standard error and exit status are compared.

`--libraries` is the standard library set the pipeline compiles against (default: team sysroot's `wasm32-wasip1`
set, the toolchain's own library, from `sysroot/bin/library-set`); a pipeline-built `std` set is given by its
digest. Native rustc always uses the toolchain's library. `--rustflags` gives further rustc flags, split as a shell
would, to every crate for the target on both sides after the codegen flags (`-C target-feature=+simd128`); the
proc macro and its native library do not take them. `--sides native` compiles and runs the native side only.

Times (`--times`, `--cold`): every compiler process is timed by wall clock and by processor time (user and system,
its own and that of every process it waited for, from `getrusage(RUSAGE_CHILDREN)`); the driver runs one at a time,
crates in dependency order, native rustc then `rp-pipe` for each crate. `rp-pipe` runs its programs one after
another (analyse, then each emit unit in turn, then link), never two at once. Each `rp-pipe` process's time is split
by the runner's own records in `<store>/runs.jsonl`: module load (opening the runner's compiled form of a program,
or compiling it first when the cache `<store>/.compiled` lacks it), analyse, emit and link runs, and the rest (the
runner's engine, inputs and outputs, and `rp-pipe`'s own work, packing a library among it). `--times` also makes
the macro side's runs unmemoized (`RP_PIPE_FRESH=1` for the `rp-pipe` processes team macro's script starts) and
builds the native macro reference with `cargo -j 1`, one crate at a time like the pipeline. `--cold` empties the
store's compiled-program cache first, so the first run of each program compiles it. `--lints` gives registry crates
`--cap-lints warn` (`warn`: every lint is printed and nothing fails for one) or no cap (`own`: each crate's own lint
levels, so a deny-by-default lint fails a crate, as `allocator-api2` 0.2.21 fails under rustc 1.100.1 for
`dangerous_implicit_autorefs`) in place of cargo's `--cap-lints allow`, so that the libraries' diagnostics are
compared too. A crate whose dependency did not compile on either side is `not-compiled`.

Writes under `--work`: `stage/` (the copies), `native/`, `pipeline/<crate>.log` (rp-pipe's output), `macro/`,
`run/`, and `table.tsv`: one row per crate with lines of source, units, wall times of analyse, emit (sum and the
largest unit) and link, analyse's peak `memory_bytes`, object bytes and native rustc's time and output size, and
each side's processor time and the split of `rp-pipe`'s wall time (load, the rest).

Prints one line per crate and per program, status first, and a last line:
    same crate=<name> kind=<lib|bin> lines=<n> units=<n> ... | differing crate=<name> channels=<...> ...
    same program=<name> exit=<status> stdout_bytes=<n> | differing program=<name> channels=<...>
    tree crates=<n> same=<n> differing=<n> not-compiled=<n> programs=<n> programs-same=<n>
and, before it, the sums (wall and processor milliseconds; `target` is the crates of the tree, `macro` the
serde_derive macro program on the pipeline side and the cargo build of its native library on the other):
    times target_pipeline_wall=<n> target_pipeline_cpu=<n> target_native_wall=<n> target_native_cpu=<n>
          macro_pipeline_wall=<n> macro_pipeline_cpu=<n> macro_native_wall=<n> macro_native_cpu=<n>
          load=<n> loads_compiled=<n> analyse=<n> emit=<n> link=<n> rest=<n> driver_wall=<n> driver_cpu=<n>
Exit status 0 when every crate and program is the same on both sides, 1 otherwise, 2 for a refused input.
"""

import argparse
import hashlib
import json
import os
import re
import resource
import shlex
import shutil
import subprocess
import sys
import time
import tomllib

TARGET = "wasm32-wasip1"
CODEGEN = ["-C", "opt-level=3", "-C", "embed-bitcode=no", "-C", "strip=debuginfo"]
REPOSITORY = os.path.dirname(os.path.dirname(os.path.realpath(__file__)))


class Refused(Exception):
    pass


def run(command, **keywords):
    return subprocess.run(command, capture_output=True, text=True, **keywords)


def children_cpu_millis():
    """Processor time, user and system, of every child this process has waited for (and of theirs)."""
    usage = resource.getrusage(resource.RUSAGE_CHILDREN)
    return int((usage.ru_utime + usage.ru_stime) * 1000)


def timed(command, **keywords):
    """`run`, with the command's wall time and processor time in milliseconds."""
    processor = children_cpu_millis()
    started = time.monotonic()
    finished = run(command, **keywords)
    return finished, int((time.monotonic() - started) * 1000), children_cpu_millis() - processor


def built_tool(name):
    """Path to a release workspace binary under target/release."""
    mapped = name.replace("rp-", "wasm-rustc-")
    path = os.path.join(REPOSITORY, "target", "release", mapped)
    if not os.path.exists(path):
        raise Refused(f"missing built tool {path} (run cargo build --release)")
    return path


def lock_packages(path):
    with open(path, "rb") as file:
        return tomllib.load(file).get("package", [])


def check_lock(workspace, version):
    """Every registry package of the workspace's lockfile is in the rust tree's lockfile, same version and checksum."""
    upstream_base = os.environ.get("WASM_RUSTC_UPSTREAM") or os.path.join(REPOSITORY, "build", "upstreams")
    upstream = os.path.join(upstream_base, f"rust-{version}", "Cargo.lock")
    pinned = {(p["name"], p["version"]): p.get("checksum") for p in lock_packages(upstream)}
    registry = 0
    for package in lock_packages(os.path.join(workspace, "Cargo.lock")):
        if "source" not in package:
            continue
        registry += 1
        key = (package["name"], package["version"])
        if key not in pinned:
            raise Refused(f"{key[0]} {key[1]} is not in {upstream}: a new dependency is the owner's decision")
        if pinned[key] != package.get("checksum"):
            raise Refused(f"{key[0]} {key[1]} has another checksum than {upstream} gives it")
    return registry


def cargo(workspace, arguments, unstable=False):
    environment = dict(os.environ)
    environment.pop("RUSTC_BOOTSTRAP", None)
    if unstable:
        # `--unit-graph` is behind `-Z unstable-options`; cargo honours RUSTC_BOOTSTRAP as rustc does.
        environment["RUSTC_BOOTSTRAP"] = "1"
    finished = run(["cargo", *arguments], cwd=workspace, env=environment)
    if finished.returncode != 0:
        raise Refused(f"cargo {' '.join(arguments[:2])} failed: {finished.stderr[-3000:]}")
    return finished.stdout


def unit_graph(workspace, packages):
    command = ["build", "--unit-graph", "-Z", "unstable-options", "--release", "--locked", "--target", TARGET]
    for package in packages:
        command += ["-p", package]
    return json.loads(cargo(workspace, command, unstable=True))


def ordered(graph):
    """The target's crates and the proc macro crates, dependencies first, as unit indices."""
    units = graph["units"]
    seen, order = set(), []
    stack = [(root, False) for root in reversed(graph["roots"])]
    while stack:
        index, expanded = stack.pop()
        if expanded:
            order.append(index)
            continue
        if index in seen:
            continue
        seen.add(index)
        stack.append((index, True))
        if "proc-macro" in units[index]["target"]["kind"]:
            # Its libraries are the macro program's, made with it (`Tree.serde_derive`), not crates of the target.
            continue
        for dependency in reversed(units[index]["dependencies"]):
            if "custom-build" not in units[dependency["index"]]["target"]["kind"]:
                stack.append((dependency["index"], False))
    return order


def pkg_name(unit):
    return unit["pkg_id"].rsplit("#", 1)[-1].rsplit("@", 1)[0]


def pkg_version(unit):
    return unit["pkg_id"].rsplit("@", 1)[-1]


def has_build_script(graph, unit):
    return any("custom-build" in graph["units"][d["index"]]["target"]["kind"] for d in unit["dependencies"])


def cfg_value(text):
    return text.replace("\\", "\\\\").replace('"', '\\"')


class Tree:
    def __init__(self, arguments):
        self.arguments = arguments
        self.workspace = os.path.realpath(arguments.workspace)
        self.work = os.path.realpath(arguments.work)
        self.version = re.search(r"release: (\S+)", run(["rustc", "-vV"]).stdout).group(1)
        self.both = arguments.sides == "both"
        with open(os.path.join(self.workspace, "build-scripts.toml"), "rb") as file:
            self.stated = tomllib.load(file)
        sysroot = run(["rustc", "--print", "sysroot"]).stdout.strip()
        self.rustc = os.path.join(sysroot, "bin", "rustc")
        self.sysroot = sysroot
        self.self_contained = os.path.join(sysroot, "lib", "rustlib", TARGET, "lib", "self-contained")
        commit = re.search(r"commit-hash: (\S+)", run([self.rustc, "-vV"]).stdout).group(1)
        self.library_prefix = (os.path.join(sysroot, "lib", "rustlib", "src", "rust") + "/", f"/rustc/{commit}/")
        # Each run stages the packages afresh: a copy left by an earlier run would hide every edit made since.
        shutil.rmtree(os.path.join(self.work, "stage"), ignore_errors=True)
        for directory in ("stage", "native/deps", "pipeline", "run", "macro"):
            os.makedirs(os.path.join(self.work, directory), exist_ok=True)
        self.metadata = json.loads(cargo(self.workspace, ["metadata", "--format-version", "1", "--locked"]))
        self.packages = {package["id"]: package for package in self.metadata["packages"]}
        self.members = set(self.metadata["workspace_members"])
        self.native_rlibs = {}
        self.metadata_digests = {}
        # Crates that did not compile on one side or both: a crate that uses one is not compiled.
        self.failed = set()
        self.native_failed = set()
        self.rows = []
        self.spent = {key: 0 for key in ("target_pipeline_wall", "target_pipeline_cpu", "target_native_wall",
                                         "target_native_cpu", "macro_pipeline_wall", "macro_pipeline_cpu",
                                         "macro_native_wall", "macro_native_cpu", "load", "loads_compiled", "analyse",
                                         "emit", "link", "other_programs")}
        self.tally = {"crates": 0, "same": 0, "differing": 0, "not-compiled": 0, "programs": 0, "programs-same": 0}

    def tools(self):
        self.pipe = built_tool("wasm-rustc-pipe")
        self.store_tool = built_tool("wasm-rustc-store")
        self.runner = built_tool("wasm-rustc-run")
        self.programs = os.path.realpath(self.arguments.programs)
        self.store = os.path.realpath(os.environ.get("WASM_RUSTC_STORE") or os.path.join(REPOSITORY, "build", "store"))
        os.environ["WASM_RUSTC_STORE"] = self.store
        with open(self.programs) as lines:
            self.roles = {value: key for key, value in (line.strip().split("=", 1) for line in lines if "=" in line)}
        if self.arguments.cold:
            cache = os.path.join(self.store, ".compiled")
            forgotten = [name for name in (os.listdir(cache) if os.path.isdir(cache) else []) if name.endswith(".cwasm")]
            for name in forgotten:
                os.remove(os.path.join(cache, name))
            print(f"forgot compiled-programs={len(forgotten)} cache={cache}", flush=True)
        if self.arguments.libraries:
            self.libraries = self.arguments.libraries
        else:
            with open(self.programs) as fh:
                found = re.search(r"^libraries=([0-9a-f]{64})", fh.read(), re.M)
            if not found:
                raise Refused(f"{self.programs} has no libraries=<digest> line")
            self.libraries = found.group(1)

    def package_of(self, unit):
        return self.packages[unit["pkg_id"]]

    def stage(self, unit):
        """A copy of the unit's package, with the build script's stated files in `out/`; the root relative to it."""
        package = self.package_of(unit)
        source = os.path.dirname(package["manifest_path"])
        stage = os.path.join(self.work, "stage", f"{package['name']}-{package['version']}")
        if not os.path.isdir(stage):
            shutil.copytree(source, stage, ignore=shutil.ignore_patterns("target", ".git"))
        root = os.path.relpath(os.path.realpath(unit["target"]["src_path"]), os.path.realpath(source))
        return stage, root

    def stated_script(self, unit):
        name, version = pkg_name(unit), pkg_version(unit)
        entry = self.stated.get(name, {}).get(version)
        if entry is None:
            raise Refused(f"{name} {version} has a build script and build-scripts.toml states nothing for it")
        return entry

    def flags_and_environment(self, unit, stage):
        """The rustc flags and compile-time environment both sides take, and the stated `OUT_DIR` files."""
        package = self.package_of(unit)
        target = unit["target"]
        crate = target["name"].replace("-", "_")
        flags = ["--crate-name", crate, "--edition", target["edition"]]
        for kind in target["crate_types"]:
            flags += ["--crate-type", kind]
        flags += CODEGEN
        flags += shlex.split(self.arguments.rustflags)
        flags += ["-C", "metadata=" + hashlib.sha256(unit["pkg_id"].encode()).hexdigest()[:16]]
        for feature in unit["features"]:
            flags += ["--cfg", f'feature="{cfg_value(feature)}"']
        flags += ["--check-cfg", "cfg(docsrs,test)"]
        declared = ", ".join(f'"{cfg_value(name)}"' for name in sorted(package["features"]))
        flags += ["--check-cfg", f"cfg(feature, values({declared}))"]
        out_files = {}
        if has_build_script(self.graph, unit):
            entry = self.stated_script(unit)
            for cfg in entry.get("cfg", []):
                flags += ["--cfg", cfg]
            for cfg in entry.get("check_cfg", []):
                flags += ["--check-cfg", cfg]
            out_files = entry.get("out_dir", {})
        member = unit["pkg_id"] in self.members
        if not member:
            if self.arguments.lints == "warn":
                flags += ["--cap-lints", "warn"]
            elif not self.arguments.lints:
                flags += ["--cap-lints", "allow"]
        flags += ["--target", TARGET]
        version = package["version"]
        core, _, pre = version.partition("-")
        major, minor, patch = core.split(".")
        environment = {
            "CARGO_PKG_NAME": package["name"],
            "CARGO_PKG_VERSION": version,
            "CARGO_PKG_VERSION_MAJOR": major,
            "CARGO_PKG_VERSION_MINOR": minor,
            "CARGO_PKG_VERSION_PATCH": patch,
            "CARGO_PKG_VERSION_PRE": pre,
            "CARGO_PKG_AUTHORS": ":".join(package.get("authors") or []),
            "CARGO_PKG_DESCRIPTION": package.get("description") or "",
            "CARGO_PKG_HOMEPAGE": package.get("homepage") or "",
            "CARGO_PKG_REPOSITORY": package.get("repository") or "",
            "CARGO_PKG_LICENSE": package.get("license") or "",
            "CARGO_PKG_LICENSE_FILE": package.get("license_file") or "",
            "CARGO_PKG_RUST_VERSION": package.get("rust_version") or "",
            "CARGO_PKG_README": package.get("readme") or "",
            "CARGO_CRATE_NAME": crate,
        }
        if member:
            environment["CARGO_PRIMARY_PACKAGE"] = "1"
        if out_files:
            out = os.path.join(stage, "out")
            os.makedirs(out, exist_ok=True)
            for name, text in out_files.items():
                with open(os.path.join(out, name), "w") as file:
                    file.write(text)
        return crate, flags, environment, bool(out_files)

    def externs(self, unit):
        """(extern name, unit index) of each library dependency."""
        return [
            (d["extern_crate_name"], d["index"])
            for d in unit["dependencies"]
            if "custom-build" not in self.graph["units"][d["index"]]["target"]["kind"]
        ]

    def macro_crates(self):
        """Both forms of each proc macro crate: (native library, metadata file, program digest), by unit index."""
        made = {}
        for index in self.order:
            unit = self.graph["units"][index]
            if "proc-macro" not in unit["target"]["kind"]:
                continue
            if pkg_name(unit) != "serde_derive":
                raise Refused(f"{pkg_name(unit)} is a proc macro crate this tool has no approval to load natively")
            made[index] = self.serde_derive(unit)
        return made

    def serde_derive(self, unit):
        wanted = {pkg_name(self.graph["units"][d["index"]]): sorted(self.graph["units"][d["index"]]["features"])
                  for d in unit["dependencies"]}
        libraries = next(p for p in self.metadata["packages"] if p["name"] == "rp-tree-macro-libraries")
        ours = {d["name"]: sorted(d["features"]) for d in libraries["dependencies"]}
        if ours != wanted:
            raise Refused(f"rp-tree-macro-libraries asks {ours}; serde_derive's libraries are built with {wanted}")
        version = pkg_version(unit)
        jobs = ["-j", "1"] if self.arguments.times else []
        processor = children_cpu_millis()
        started = time.monotonic()
        reference = cargo(self.workspace, ["build", "--release", "--locked", "-p", "rp-tree-macro-reference", *jobs,
                                           "--target-dir", os.path.join(self.work, "macro", "native"),
                                           "--message-format=json"])
        self.spent["macro_native_wall"] = int((time.monotonic() - started) * 1000)
        self.spent["macro_native_cpu"] = children_cpu_millis() - processor
        library = None
        for line in reference.splitlines():
            message = json.loads(line)
            if message.get("reason") == "compiler-artifact" and message["target"]["name"] == "serde_derive":
                library = message["filenames"][0]
        if not library:
            raise Refused("cargo built no native serde_derive library")
        shutil.copy2(library, os.path.join(self.work, "native", "deps"))
        native = os.path.join(self.work, "native", "deps", os.path.basename(library))
        if not self.both:
            return native, None, None
        environment = dict(os.environ)
        environment["WASM_RUSTC_MACRO_WORK"] = os.path.join(self.work, "macro", "pipeline")
        if self.arguments.times:
            environment["WASM_RUSTC_FRESH"] = "1"
        offset = self.run_log_offset()
        built, self.macro_millis, macro_cpu = timed([os.path.join(REPOSITORY, "tools", "pipeline-macro-program.sh"), "serde_derive",
                     unit["target"]["src_path"], unit["target"]["edition"], "--programs", self.programs,
                     "--libraries-of", self.workspace, "rp-tree-macro-libraries",
                     "--entry-extern", "proc_macro2", "--entry-extern", "quote", "--entry-extern", "syn",
                     "--env", f"CARGO_PKG_VERSION={version}", "--env", f"CARGO_PKG_VERSION_PATCH={version.split('.')[2]}"],
                    env=environment)
        self.spent["macro_pipeline_wall"], self.spent["macro_pipeline_cpu"] = self.macro_millis, macro_cpu
        self.macro_runs = self.runs_since(offset)
        self.add_runs(self.macro_runs)
        with open(os.path.join(self.work, "macro", "pipeline-macro-program.log"), "w") as log:
            log.write(built.stdout + built.stderr)
        found = re.search(r"^built macro-program=(\S+) .* metadata=(\S+)", built.stdout, re.M)
        if not found:
            raise Refused(f"the serde_derive macro program: {built.stdout[-1000:]}{built.stderr[-2000:]}")
        put = run([self.store_tool, "put", "--kind", "wasm_rustc.module.v1", found.group(1)])
        program = re.search(r"digest=([0-9a-f]{64})", put.stdout).group(1)
        return native, found.group(2), program

    def native_compile(self, index, unit, crate, flags, environment, stage, root, out_dir):
        directory = os.path.join(self.work, "native", crate)
        shutil.rmtree(directory, ignore_errors=True)
        os.makedirs(directory)
        command = [self.rustc, root, *flags, "--error-format=json", "--emit=dep-info,metadata,link",
                   "--out-dir", directory, "-L", "dependency=" + os.path.join(self.work, "native", "deps")]
        for name, dependency in self.externs(unit):
            command += ["--extern", f"{name}={self.native_rlibs[dependency]}"]
        variables = {"PATH": "/usr/bin:/bin", **environment}
        if out_dir:
            variables["OUT_DIR"] = os.path.join(stage, "out")
        finished, millis, processor = timed(command, cwd=stage, env=variables)
        with open(os.path.join(directory, "command"), "w") as file:
            file.write(shlex.join(f"{k}={v}" for k, v in variables.items()) + " " + shlex.join(command) + "\n")
        diagnostics = [line for line in finished.stderr.splitlines() if line.startswith("{")]
        other = [line for line in finished.stderr.splitlines() if not line.startswith("{")]
        kinds = unit["target"]["crate_types"]
        output = os.path.join(directory, f"{crate}.wasm" if "bin" in kinds else f"lib{crate}.rlib")
        compiled = finished.returncode == 0 and os.path.exists(output)
        if compiled and "bin" not in kinds:
            linked = os.path.join(self.work, "native", "deps", os.path.basename(output))
            shutil.copy2(output, linked)
            self.native_rlibs[index] = linked
        lines = self.source_lines(os.path.join(directory, f"{crate}.d"), stage)
        size = os.path.getsize(output) if compiled else 0
        return {"compiled": compiled, "diagnostics": diagnostics, "other": other, "millis": millis,
                "cpu_millis": processor, "lines": lines, "bytes": size, "output": output}

    def source_lines(self, dep_info, stage):
        """Lines of the source files the compiler read, from its dep-info."""
        if not os.path.exists(dep_info):
            return 0
        with open(dep_info) as file:
            first = file.readline()
        files = first.split(":", 1)[1].split() if ":" in first else []
        total = 0
        for path in files:
            path = path.replace("\\ ", " ")
            full = path if os.path.isabs(path) else os.path.join(stage, path)
            if full.endswith(".rs") and os.path.exists(full):
                with open(full, "rb") as file:
                    total += file.read().count(b"\n")
        return total

    def pipeline_compile(self, index, unit, crate, flags, environment, stage, root, out_dir):
        log = os.path.join(self.work, "pipeline", f"{crate}.log")
        diagnostics_file = os.path.join(self.work, "pipeline", f"{crate}.diagnostics")
        module = os.path.join(self.work, "pipeline", f"{crate}.wasm")
        for path in (diagnostics_file, module):
            if os.path.exists(path):
                os.remove(path)
        command = [self.pipe, "compile", "--programs", self.programs, "--source", stage, "--root", root,
                   "--libraries", self.libraries, "--store", self.store, "--fresh",
                   "--scratch", os.path.join(self.work, "pipeline", f"{crate}-scratch"),
                   "--out-diagnostics", diagnostics_file]
        for name, dependency in self.externs(unit):
            if dependency in self.metadata_digests:
                # The library set may hold another crate of the name (`std`'s own `memchr`, `hashbrown`).
                crate_name = self.graph["units"][dependency]["target"]["name"].replace("-", "_")
                command += ["--extern", f"{name}={crate_name}@{self.metadata_digests[dependency]}"]
            else:
                command += ["--extern", name]
            if dependency in self.macros:
                _, metadata, program = self.macros[dependency]
                command += ["--proc-macro", f"{pkg_name(self.graph['units'][dependency])}={metadata},{program}"]
        variables = dict(environment)
        if out_dir:
            variables["OUT_DIR"] = "/out"
        for name in sorted(variables):
            command += ["--env", f"{name}={variables[name]}"]
        if "bin" in unit["target"]["crate_types"]:
            command += ["--start-object", os.path.join(self.self_contained, "crt1-command.o"),
                        "--native-library", "c=" + os.path.join(self.self_contained, "libc.a"),
                        "--out-module", module]
        command += ["--", *flags]
        offset = self.run_log_offset()
        finished, millis, processor = timed(command)
        spent = self.runs_since(offset)
        self.add_runs(spent)
        with open(log, "w") as file:
            file.write(shlex.join(command) + "\n" + finished.stdout + finished.stderr)
        runs = [dict(re.findall(r"(\w+)=(\S+)", line)) for line in finished.stdout.splitlines()
                if line.startswith("ran ")]
        self.memory_from_run_log(runs)
        ends = [line for line in finished.stdout.splitlines() if not line.startswith(("ran ", "input ", "emit-elapsed "))]
        elapsed = re.search(r"^emit-elapsed millis=(\d+)", finished.stdout, re.M)
        end = ends[-1] if ends else f"no-crate-line exit={finished.returncode}"
        status = end.split(" ", 1)[0]
        packed = re.match(r"packed library-set=([0-9a-f]{64})", end)
        if packed:
            self.libraries = packed.group(1)
            analysed = [ran["result"] for ran in runs if ran.get("program") == "analyse"]
            shown = run([self.store_tool, "show", analysed[-1]]).stdout
            cited = re.search(r"^cites kind=wasm_rustc\.crate_metadata\.v1 digest=([0-9a-f]{64})", shown, re.M)
            if cited:
                self.metadata_digests[index] = cited.group(1)
        diagnostics = []
        if os.path.exists(diagnostics_file):
            with open(diagnostics_file) as file:
                diagnostics = [line for line in file.read().splitlines() if line.strip()]
        compiled = status in ("packed", "linked")
        return {"compiled": compiled, "status": status, "end": end, "runs": runs, "millis": millis,
                "emit_elapsed": int(elapsed.group(1)) if elapsed else None,
                "cpu_millis": processor, "spent": spent, "diagnostics": diagnostics, "module": module if status == "linked" else None,
                "object_bytes": self.object_bytes(runs) if compiled else 0}

    def run_log_offset(self):
        path = os.path.join(self.store, "runs.jsonl")
        return os.path.getsize(path) if os.path.exists(path) else 0

    def runs_since(self, offset):
        """What the runner's records after `offset` of the store's run log say: load time, how many loads compiled
        the program, and the wall time of the runs of each program."""
        spent = {"load": 0, "loads_compiled": 0, "analyse": 0, "emit": 0, "link": 0, "other_programs": 0}
        path = os.path.join(self.store, "runs.jsonl")
        if not os.path.exists(path):
            return spent
        with open(path) as lines:
            lines.seek(offset)
            for line in lines:
                if '"transition"' not in line:
                    continue
                record = json.loads(line)
                spent["load"] += int(record.get("load_millis", 0))
                spent["loads_compiled"] += 1 if record.get("compiled") else 0
                spent[self.roles.get(record["program"], "other_programs")] += int(record["wall_millis"])
        return spent

    def add_runs(self, spent):
        for key, value in spent.items():
            self.spent[key] = self.spent.get(key, 0) + value

    def memory_from_run_log(self, runs):
        """An `rp-pipe` from before `memory_bytes=` on its `ran` lines: the runner's log has it, by input."""
        wanted = {ran["input"]: ran for ran in runs if "memory_bytes" not in ran and ran.get("how") == "transition"}
        log = os.path.join(self.store, "runs.jsonl")
        if not wanted or not os.path.exists(log):
            return
        with open(log) as lines:
            for line in lines:
                if '"transition"' not in line:
                    continue
                record = json.loads(line)
                if record.get("input") in wanted:
                    wanted[record["input"]]["memory_bytes"] = str(record.get("memory_bytes", 0))

    def object_bytes(self, runs):
        total = 0
        for ran in runs:
            if ran.get("program") != "emit":
                continue
            shown = run([self.store_tool, "show", ran["result"]]).stdout
            for digest in re.findall(r"^cites kind=rp\.object\.v1 digest=([0-9a-f]{64})", shown, re.M):
                path = os.path.join(self.store, digest[:2], digest)
                total += os.path.getsize(path) if os.path.exists(path) else 0
        return total

    def normalised(self, lines, stage):
        """Each diagnostic as the comparison reads it: the copy's path and the library's host prefix mapped."""
        result = []
        for line in lines:
            item = json.loads(line)
            if item.get("$message_type", "diagnostic") != "diagnostic":
                continue
            text = json.dumps(item, sort_keys=True)
            text = text.replace(stage + "/", "").replace(self.library_prefix[0], self.library_prefix[1])
            item = json.loads(text)
            spans = [(s.get("file_name"), s.get("line_start"), s.get("column_start"), s.get("is_primary"))
                     for s in item.get("spans", [])]
            result.append({"level": item.get("level"), "code": (item.get("code") or {}).get("code"),
                           "message": item.get("message"), "spans": spans, "rendered": item.get("rendered")})
        return result

    def compare_crate(self, native, pipeline, stage):
        channels = []
        if native["compiled"] != pipeline["compiled"]:
            channels.append("compiled")
        left = self.normalised(native["diagnostics"], stage)
        right = self.normalised(pipeline["diagnostics"], stage)
        strip = lambda items: [{k: v for k, v in d.items() if k != "rendered"} for d in items]
        if strip(left) != strip(right):
            channels.append("diagnostics")
        elif left != right:
            channels.append("rendered")
        return channels

    def run_module(self, module, name, side):
        directory = os.path.join(self.work, "run", f"{name}-{side}")
        shutil.rmtree(directory, ignore_errors=True)
        os.makedirs(directory)
        command = [built_tool("wasm-rustc-run"), "exec", module]
        try:
            finished = subprocess.run(command, capture_output=True, cwd=directory, timeout=600)
            seen = (finished.returncode, finished.stdout, finished.stderr)
        except subprocess.TimeoutExpired:
            seen = ("timeout", b"", b"")
        for suffix, data in (("stdout", seen[1]), ("stderr", seen[2])):
            with open(os.path.join(self.work, "run", f"{name}-{side}.{suffix}"), "wb") as file:
                file.write(data)
        return seen

    def crate(self, index):
        unit = self.graph["units"][index]
        if "proc-macro" in unit["target"]["kind"]:
            self.native_rlibs[index] = self.macros[index][0]
            return
        stage, root = self.stage(unit)
        crate, flags, environment, out_dir = self.flags_and_environment(unit, stage)
        kind = "bin" if "bin" in unit["target"]["crate_types"] else "lib"
        self.tally["crates"] += 1
        blocked = [name for name, dependency in self.externs(unit) if dependency in self.failed]
        if blocked:
            self.failed.add(index)
            self.tally["not-compiled"] += 1
            print(f"not-compiled crate={crate} kind={kind} needs={','.join(blocked)}", flush=True)
            self.rows.append({"crate": crate, "package": f"{pkg_name(unit)}-{pkg_version(unit)}", "kind": kind})
            return
        native = self.native_compile(index, unit, crate, flags, environment, stage, root, out_dir)
        row = {"crate": crate, "package": f"{pkg_name(unit)}-{pkg_version(unit)}", "kind": kind,
               "lines": native["lines"], "native_millis": native["millis"], "native_cpu_millis": native["cpu_millis"],
               "native_bytes": native["bytes"]}
        self.spent["target_native_wall"] += native["millis"]
        self.spent["target_native_cpu"] += native["cpu_millis"]
        if not native["compiled"]:
            self.failed.add(index)
            self.native_failed.add(crate)
        if not self.both:
            status = "compiled" if native["compiled"] else "native-failed"
            print(f"{status} crate={crate} kind={kind} lines={native['lines']} native_millis={native['millis']} "
                  f"diagnostics={len(native['diagnostics'])}", flush=True)
            if not native["compiled"]:
                sys.stderr.write("\n".join(native["other"][-20:] + native["diagnostics"][-5:]) + "\n")
            if kind == "bin" and native["compiled"]:
                self.program(crate, native["output"], None)
            self.rows.append(row)
            return
        pipeline = self.pipeline_compile(index, unit, crate, flags, environment, stage, root, out_dir)
        if not pipeline["compiled"]:
            self.failed.add(index)
        runs = pipeline["runs"]
        analyse = [r for r in runs if r["program"] == "analyse"]
        emits = [int(r["wall_millis"]) for r in runs if r["program"] == "emit"]
        links = [int(r["wall_millis"]) for r in runs if r["program"] == "link"]
        row.update({
            "units": len(emits),
            "analyse_millis": sum(int(r["wall_millis"]) for r in analyse),
            "analyse_memory_bytes": max((int(r.get("memory_bytes", 0)) for r in analyse), default=0),
            "emit_millis_sum": sum(emits),
            "emit_millis_most": max(emits, default=0),
            "emit_millis_elapsed": pipeline["emit_elapsed"] if pipeline["emit_elapsed"] is not None else sum(emits),
            "emit_memory_bytes_most": max((int(r.get("memory_bytes", 0)) for r in runs if r["program"] == "emit"),
                                          default=0),
            "link_millis": sum(links),
            "object_bytes": pipeline["object_bytes"],
            "pipeline_millis": pipeline["millis"],
            "pipeline_cpu_millis": pipeline["cpu_millis"],
            "load_millis": pipeline["spent"]["load"],
            "loads_compiled": pipeline["spent"]["loads_compiled"],
            "pipeline_end": pipeline["status"],
        })
        row["rest_millis"] = (row["pipeline_millis"] - row["load_millis"] - row["analyse_millis"] - row["emit_millis_elapsed"]
                              - row["link_millis"])
        self.spent["target_pipeline_wall"] += pipeline["millis"]
        self.spent["target_pipeline_cpu"] += pipeline["cpu_millis"]
        self.rows.append(row)
        channels = self.compare_crate(native, pipeline, stage)
        facts = " ".join(f"{key}={row[key]}" for key in ("lines", "units", "analyse_millis", "analyse_memory_bytes",
                                                          "emit_millis_sum", "emit_millis_most", "link_millis",
                                                          "object_bytes", "native_millis"))
        if channels:
            self.tally["differing"] += 1
            print(f"differing crate={crate} kind={kind} channels={','.join(channels)} "
                  f"native={'compiled' if native['compiled'] else 'failed'} pipeline={pipeline['status']} {facts} "
                  f"log={os.path.join(self.work, 'pipeline', crate + '.log')}", flush=True)
        else:
            self.tally["same"] += 1
            print(f"same crate={crate} kind={kind} pipeline={pipeline['status']} "
                  f"diagnostics={len(pipeline['diagnostics'])} {facts}", flush=True)
        if kind == "bin" and native["compiled"] and pipeline["module"]:
            self.program(crate, native["output"], pipeline["module"])

    def program(self, name, native_module, pipeline_module):
        self.tally["programs"] += 1
        left = self.run_module(native_module, name, "native")
        if pipeline_module is None:
            print(f"ran program={name} side=native exit={left[0]} stdout_bytes={len(left[1])} "
                  f"stdout={os.path.join(self.work, 'run', name + '-native.stdout')}", flush=True)
            return
        right = self.run_module(pipeline_module, name, "pipeline")
        channels = [channel for channel, a, b in zip(("exit", "stdout", "stderr"), left, right) if a != b]
        if channels:
            print(f"differing program={name} channels={','.join(channels)} native_exit={left[0]} "
                  f"pipeline_exit={right[0]} run={os.path.join(self.work, 'run')}", flush=True)
        else:
            self.tally["programs-same"] += 1
            print(f"same program={name} exit={left[0]} stdout_bytes={len(left[1])} stderr_bytes={len(left[2])}",
                  flush=True)

    def table(self):
        columns = ["crate", "package", "kind", "lines", "units", "analyse_millis", "analyse_memory_bytes",
                   "emit_millis_sum", "emit_millis_most", "emit_millis_elapsed", "emit_memory_bytes_most", "link_millis", "object_bytes",
                   "pipeline_millis", "pipeline_cpu_millis", "load_millis", "loads_compiled", "rest_millis",
                   "pipeline_end", "native_millis", "native_cpu_millis", "native_bytes"]
        with open(os.path.join(self.work, "table.tsv"), "w") as file:
            file.write("\t".join(columns) + "\n")
            for row in self.rows:
                file.write("\t".join(str(row.get(column, "")) for column in columns) + "\n")

    def main(self):
        processor = children_cpu_millis() + int(sum(os.times()[:2]) * 1000)
        started = time.monotonic()
        registry = check_lock(self.workspace, self.version)
        print(f"locked registry-packages={registry} checked-against=upstream/rust-{self.version}/Cargo.lock",
              flush=True)
        self.graph = unit_graph(self.workspace, self.arguments.package)
        self.order = ordered(self.graph)
        if self.both:
            self.tools()
        flags = run([built_tool("rp-run"), "settings", "--command-flags"])
        if flags.returncode != 0:
            raise Refused(f"rp-run settings --command-flags: {flags.stderr}")
        self.wasmtime_flags = flags.stdout.split()
        self.macros = self.macro_crates()
        if self.both:
            print(f"macro serde_derive program={self.macros and next(iter(self.macros.values()))[2]} "
                  f"millis={getattr(self, 'macro_millis', 0)} "
                  + " ".join(f"{key}={value}" for key, value in getattr(self, "macro_runs", {}).items()), flush=True)
        for index in self.order:
            self.crate(index)
        self.table()
        if self.both:
            spent = self.spent
            rest = (spent["target_pipeline_wall"] + spent["macro_pipeline_wall"] - spent["load"] - spent["analyse"]
                    - spent["emit"] - spent["link"] - spent["other_programs"])
            driver_cpu = children_cpu_millis() + int(sum(os.times()[:2]) * 1000) - processor
            keys = ("target_pipeline_wall", "target_pipeline_cpu", "target_native_wall", "target_native_cpu",
                    "macro_pipeline_wall", "macro_pipeline_cpu", "macro_native_wall", "macro_native_cpu", "load",
                    "loads_compiled", "analyse", "emit", "link")
            print("times " + " ".join(f"{key}={spent[key]}" for key in keys) + f" rest={rest} "
                  f"driver_wall={int((time.monotonic() - started) * 1000)} driver_cpu={driver_cpu} "
                  f"cpus={os.cpu_count()} load_average={os.getloadavg()[0]:.1f}", flush=True)
        t = self.tally
        print(f"tree crates={t['crates']} same={t['same']} differing={t['differing']} "
              f"not-compiled={t['not-compiled']} programs={t['programs']} programs-same={t['programs-same']} "
              f"sides={self.arguments.sides} libraries={getattr(self, 'libraries', 'toolchain')} "
              f"table={os.path.join(self.work, 'table.tsv')}", flush=True)
        # A floor, so that a tree both sides fail alike is never green: every crate compiled natively, and every
        # bin target of the tree's members was run on both sides.
        members_bins = sum(1 for index in self.order if self.graph["units"][index]["pkg_id"] in self.members
                           and "bin" in self.graph["units"][index]["target"]["crate_types"])
        floor = not self.native_failed and t["programs"] == members_bins and t["programs"] > 0
        if not floor:
            print(f"refused floor native-failed={','.join(sorted(self.native_failed)) or 'none'} "
                  f"programs={t['programs']} bins={members_bins}", flush=True)
        whole = floor and t["same"] == t["crates"] and t["programs-same"] == t["programs"]
        return 0 if whole or not self.both else 1


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--work", required=True)
    parser.add_argument("--programs", required=True)
    parser.add_argument("--workspace", default=os.path.join(REPOSITORY, "corpus", "tree"))
    parser.add_argument("--libraries", default="")
    parser.add_argument("--sides", choices=["native", "both"], default="both")
    parser.add_argument("--times", action="store_true")
    parser.add_argument("--cold", action="store_true")
    parser.add_argument("--lints", choices=["warn", "own"], default="")
    parser.add_argument("--rustflags", default="")
    parser.add_argument("package", nargs="+")
    arguments = parser.parse_args()
    try:
        return Tree(arguments).main()
    except Refused as refused:
        print(f"refused {refused}", flush=True)
        return 2


if __name__ == "__main__":
    sys.exit(main())
