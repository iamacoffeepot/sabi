#!/usr/bin/env python3
"""Compile random programs with the pipeline and with native rustc, run both, and compare what they print.

usage: tools/fuzz.py --programs FILE --work DIR --first-seed N --count N [--jobs N]     (SABI_STORE names the store)

A seed always gives the same program, so a failure is made again with `--first-seed SEED --count 1`. Its source and both
modules stay in `DIR/<seed>`; those of a program that passes are deleted. The last line counts each verdict:

- same: both printed the same and ended the same way, a panic included.
- slow: both were stopped after EXEC_LIMIT_SECS.
- differs: they did not. This is a miscompilation, or a program that is not as defined as `Program` promises.
- no-module: the pipeline refused a program that native rustc compiles.
- bad-program: native rustc refused the program, which is a mistake in this generator.

The exit status is 1 when any program is in the last three.
"""

import argparse
import os
import random
import shutil
import subprocess
import sys
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

TARGET = "wasm32-wasip1"
COMPILE_LIMIT_SECS = 120
EXEC_LIMIT_SECS = 30
TIMED_OUT = "timed out"
FAILURES = ("differs", "no-module", "bad-program")

INTS = ["u8", "i8", "u16", "i16", "u32", "i32", "u64", "i64", "u128", "i128", "usize"]
BITS = dict(u8=8, i8=8, u16=16, i16=16, u32=32, i32=32, u64=64, i64=64, u128=128, i128=128, usize=32)
FIELDS = [("a", "u8"), ("b", "u32"), ("c", "u64"), ("d", "u16"), ("f", "u128"), ("g", "i8"), ("i", "i64"), ("j", "i32")]


class Program:
    """One random program. Everything it does is defined: arithmetic wraps, an index is in bounds or the program panics,
    and raw reads and writes stay inside one array. So two correct compilers give the same output.

    A scope is a dict: `vars` and `muts` are (name, type) pairs, `arrs` are (name, element type, length), `structs` are
    names of values of type `S`, and `ret` is the function's return type."""

    def __init__(self, seed):
        self.rng = random.Random(seed)
        self.panicky = self.rng.random() < 0.15
        self.funcs = []  # (name, [param types], return type)
        self.depth = 0
        self.loop = 0
        self.n = 0

    def fresh(self, p):
        self.n += 1
        return f"{p}{self.n}"

    def lit(self, t):
        """A constant of type `t`, most often one at an edge: 0, a power of two, the least or greatest value."""
        b = BITS[t]
        rng = self.rng
        k = rng.random()
        signed = t[0] == "i"
        if k < 0.45:
            v = rng.choice([0, 1, 2, 3, 7, 8, 15, 16, 31, 32, 63, 64, 127, 128, 255, 256])
        elif k < 0.75:
            v = rng.choice([(1 << b) - 1, (1 << (b - 1)) - 1, 1 << (b - 1), (1 << (b - 1)) + 1, 1 << (b // 2), (1 << (b // 2)) - 1, (1 << b) - 2])
        else:
            v = rng.getrandbits(b)
        v &= (1 << b) - 1
        if signed and v >> (b - 1):
            v -= 1 << b
            return f"({v}{t})" if v != -(1 << (b - 1)) else f"{t}::MIN"
        return f"{v}{t}"

    def atom(self, t, sc):
        """A value that is at hand: a variable, a field, an element or a constant, cast when its type differs."""
        rng = self.rng
        same = [v for v, vt in sc["vars"] if vt == t]
        k = rng.random()
        if same and k < 0.5:
            return rng.choice(same)
        if k < 0.62 and sc["vars"]:
            v, vt = rng.choice(sc["vars"])
            return f"({v} as {t})"
        if k < 0.72:
            f, ft = rng.choice(FIELDS)
            s = rng.choice(sc["structs"])
            return f"({s}.{f} as {t})"
        if k < 0.86:
            a, at, n = rng.choice(sc["arrs"])
            return f"({a}[{self.index(n, sc)}] as {t})"
        if k < 0.9:
            return f"(TAB{rng.randrange(3)}[{self.index(16, sc)}] as {t})"
        return self.lit(t)

    def index(self, n, sc):
        """An index for an array of length `n`, kept in bounds in one of the ways programs do it. A panicky program may miss."""
        rng = self.rng
        idx = [v for v, vt in sc["vars"] if vt == "usize"]
        e = rng.choice(idx) if idx and rng.random() < 0.75 else self.expr("usize", sc, 2)
        if rng.random() < 0.15:
            return str(rng.randrange(n))
        if self.panicky and rng.random() < 0.06:
            return f"({e}) & {rng.choice([n, n + 1, 2 * n, 63])}"
        if n & (n - 1) == 0 and rng.random() < 0.6:
            return f"({e}) & {n - 1}"
        if rng.random() < 0.2 and idx:
            return f"{rng.choice(idx)}.min({n - 1})"
        return f"({e}) % {n}"

    def expr(self, t, sc, d=0):
        """An expression of type `t`, `d` levels deep."""
        rng = self.rng
        if d >= 4 or rng.random() < 0.2 + 0.12 * d:
            return self.atom(t, sc)
        x = lambda tt=t: self.expr(tt, sc, d + 1)
        k = rng.random()
        b = BITS[t]
        if k < 0.30:
            return f"({x()}).wrapping_{rng.choice(['add', 'sub', 'mul'])}({x()})"
        if k < 0.45:
            return f"(({x()}) {rng.choice(['&', '|', '^'])} ({x()}))"
        if k < 0.55:
            return f"({x()}).wrapping_{rng.choice(['shl', 'shr'])}({x('u32')})"
        if k < 0.60:
            return f"(({x()}) {rng.choice(['<<', '>>'])} {rng.randrange(b)})"
        if k < 0.65:
            return f"({x()}).wrapping_{rng.choice(['div', 'rem'])}(({x()}) | 1)"
        if k < 0.69:
            return f"({x()}).rotate_{rng.choice(['left', 'right'])}({x('u32')} & 127)"
        if k < 0.73:
            return f"(({x()}).{rng.choice(['count_ones', 'leading_zeros', 'trailing_zeros'])}() as {t})"
        if k < 0.81:
            return f"(if {self.cond(sc, d + 1)} {{ {x()} }} else {{ {x()} }})"
        if k < 0.90:
            o = rng.choice(INTS)
            return f"(({x(o)}) as {t})"
        if k < 0.94:
            m = rng.choice(["min", "max", "saturating_add", "saturating_sub"])
            return f"({x()}).{m}({x()})"
        if k < 0.97:
            o = rng.choice(["checked_add", "checked_sub", "checked_mul"])
            return f"({x()}).{o}({x()}).unwrap_or({x()})"
        return f"({x()}).{rng.choice(['swap_bytes', 'reverse_bits'])}()"

    def cond(self, sc, d=0):
        rng = self.rng
        t = rng.choice(INTS)
        c = f"({self.expr(t, sc, d + 1)} {rng.choice(['<', '<=', '>', '>=', '==', '!='])} {self.expr(t, sc, d + 1)})"
        if rng.random() < 0.2:
            c = f"({c} {rng.choice(['&&', '||'])} {self.cond(sc, d + 2)})"
        return c

    def stmts(self, sc, n, ind):
        sc = dict(vars=list(sc["vars"]), muts=list(sc["muts"]), arrs=sc["arrs"], structs=sc["structs"], ret=sc["ret"])
        out = []
        for _ in range(n):
            out.append(self.stmt(sc, ind))
        return "\n".join(out)

    def stmt(self, sc, ind):
        rng = self.rng
        p = "    " * ind
        k = rng.random()
        if k < 0.12:
            t = rng.choice(INTS)
            v = self.fresh("v")
            e = self.expr(t, sc)
            sc["vars"].append((v, t))
            sc["muts"].append((v, t))
            return f"{p}let mut {v}: {t} = {e};"
        if k < 0.28 and sc["muts"]:
            v, t = rng.choice(sc["muts"])
            return f"{p}{v} = {self.expr(t, sc)};"
        if k < 0.42:
            a, t, n = rng.choice(sc["arrs"])
            i = self.index(n, sc)
            if rng.random() < 0.5:
                return f"{p}{{ let q = {i}; {a}[q] = ({a}[q]).wrapping_{rng.choice(['add', 'sub', 'mul'])}({self.expr(t, sc)}); }}"
            return f"{p}{{ let q = {i}; {a}[q] = {self.expr(t, sc)}; }}"
        if k < 0.50:
            s = rng.choice(sc["structs"])
            if len(sc["structs"]) > 1 and rng.random() < 0.2:
                return f"{p}{{ let o = {'*s' if rng.random() < 0.5 else 't'}; {'*s' if s == 's' else 't'} = o; }}"
            f, t = rng.choice(FIELDS)
            return f"{p}{s}.{f} = {self.expr(t, sc)};"
        if k < 0.56:
            return self.bulk(sc, p)
        if k < 0.63:
            return self.bytes(sc, p)
        if self.depth >= 3:
            return f"{p}acc = acc.rotate_left(5) ^ ({self.expr('u64', sc)});"
        if k < 0.75:
            self.depth += 1
            c = self.cond(sc)
            a = self.stmts(sc, rng.randrange(1, 4), ind + 1)
            s = f"{p}if {c} {{\n{a}\n{p}}}"
            if rng.random() < 0.5:
                s += f" else {{\n{self.stmts(sc, rng.randrange(1, 3), ind + 1)}\n{p}}}"
            self.depth -= 1
            return s
        if k < 0.80:
            self.depth += 1
            m = rng.choice([3, 7])
            arms = "".join(f"{p}    {i} => {{\n{self.stmts(sc, rng.randrange(1, 3), ind + 2)}\n{p}    }}\n" for i in range(rng.randrange(2, m + 1)))
            s = f"{p}match ({self.expr('u32', sc)}) & {m} {{\n{arms}{p}    _ => {{}}\n{p}}}"
            self.depth -= 1
            return s
        if k < 0.93 and self.loop < 2:
            return self.loops(sc, ind)
        if self.loop and rng.random() < 0.6:
            return f"{p}if {self.cond(sc)} {{ {rng.choice(['break', 'continue'])}; }}"
        if self.funcs and self.loop < 2:
            name, ps, rt = rng.choice(self.funcs)
            args = ", ".join(self.expr(t, sc, 2) for t in ps)
            a = [x for x in sc["arrs"] if x[1] == "u32" and x[2] == 8]
            s = rng.choice(sc["structs"])
            return f"{p}acc = acc.rotate_left(9) ^ ({name}({args}, {self.ref(rng.choice(a)[0])}, {self.ref(s)}) as u64);"
        if rng.random() < 0.1:
            return f"{p}if {self.cond(sc)} {{ return {self.expr(sc['ret'], sc)}; }}"
        return f"{p}acc = acc.wrapping_mul(31) ^ ({self.expr('u64', sc)});"

    def ref(self, name):
        return f"&mut *{name}" if name in ("m", "s") else f"&mut {name}"

    def loops(self, sc, ind):
        """A loop in one of four forms: constant bounds, computed bounds, over a copied array, or a counted `while`."""
        rng = self.rng
        p = "    " * ind
        self.depth += 1
        self.loop += 1
        i = self.fresh("i")
        inner = dict(sc, vars=sc["vars"] + [(i, "usize")])
        k = rng.random()
        n = rng.randrange(1, 5)
        if k < 0.35:
            lo, hi = rng.randrange(0, 4), rng.randrange(0, 18)
            head = f"for {i} in {lo}usize..{hi}usize"
            s = f"{p}{head} {{\n{self.stmts(inner, n, ind + 1)}\n{p}}}"
        elif k < 0.65:
            hi = f"(({self.expr('usize', sc, 2)}) & 31)"
            rev = rng.random() < 0.25
            rng = f"({rng.randrange(0, 3)}..{hi})" + (".rev()" if rev else "") + (f".step_by({rng.randrange(1, 4)})" if rng.random() < 0.25 else "")
            s = f"{p}for {i} in {rng} {{\n{self.stmts(inner, n, ind + 1)}\n{p}}}"
        elif k < 0.85:
            a, t, m = rng.choice(sc["arrs"])
            v = self.fresh("e")
            inner2 = dict(inner, vars=inner["vars"] + [(v, t)])
            s = f"{p}for ({i}, {v}) in {a}.clone().into_iter().enumerate() {{\n{self.stmts(inner2, n, ind + 1)}\n{p}}}"
        else:
            step = rng.choice([1, 2, 3, 5])
            t = rng.choice(["u32", "usize", "u8", "i32"])
            c = self.fresh("w")
            g = self.fresh("g")
            inner2 = dict(inner, vars=sc["vars"] + [(c, t)])
            s = (f"{p}let mut {c}: {t} = {self.expr(t, sc, 2)}; let mut {g} = 0u32;\n"
                 f"{p}while {g} < {rng.randrange(1, 24)} && {c} != {self.lit(t)} {{\n{p}    {g} += 1; {c} = {c}.wrapping_add({step});\n"
                 f"{self.stmts(inner2, n, ind + 1)}\n{p}}}")
        self.loop -= 1
        self.depth -= 1
        return s

    def bulk(self, sc, p):
        """A slice method over part of an array."""
        rng = self.rng
        a, t, n = rng.choice(sc["arrs"])
        k = rng.randrange(7)
        u = lambda m: f"(({self.expr('usize', sc, 2)}) % {m})"
        if k == 0:
            return f"{p}{{ let x = {u(n + 1)}; let y = {self.expr(t, sc, 1)}; {a}[x..].fill(y); }}"
        if k == 1:
            return f"{p}{{ let x = {u(n + 1)}; let y = {u(n + 1)}; let k = (n_min({n} - x, {n} - y)).min({u(n + 1)}); {a}.copy_within(x..x + k, y); }}"
        if k == 2:
            return f"{p}{{ let x = {u(n)}; let y = {u(n)}; {a}.swap(x, y); }}"
        if k == 3:
            return f"{p}{{ let x = {u(n + 1)}; {a}[..x].reverse(); }}"
        if k == 4:
            return f"{p}acc ^= {a}.iter().fold({self.lit('u64')}, |h, &x| h.wrapping_mul(0x100000001b3) ^ (x as u64));"
        if k == 5:
            return f"{p}{{ let x = {u(n + 1)}; let z = {self.expr(t, sc, 1)}; for q in {a}[x..].iter_mut() {{ *q = q.wrapping_add(z); }} }}"
        return f"{p}{{ let x = {u(n)}; let y = {u(n)} % ({n} - x); {a}[x..].rotate_left(y); }}"

    def bytes(self, sc, p):
        """Reads and writes of one width over memory of another, inside the array."""
        rng = self.rng
        a, t, n = rng.choice(sc["arrs"])
        size = BITS[t] // 8 * n
        w = rng.choice([x for x in INTS if BITS[x] // 8 <= size])
        at = f"(({self.expr('usize', sc, 2)}) % {size - BITS[w] // 8 + 1})" if rng.random() < 0.6 else str(rng.randrange(size - BITS[w] // 8 + 1))
        if rng.random() < 0.5 or not sc["muts"]:
            return f"{p}{{ let z = {self.expr(w, sc, 1)}; let at = {at}; unsafe {{ {a}.as_mut_ptr().cast::<u8>().add(at).cast::<{w}>().write_unaligned(z) }} }}"
        v, vt = rng.choice(sc["muts"])
        return f"{p}{v} = unsafe {{ {a}.as_ptr().cast::<u8>().add({at}).cast::<{w}>().read_unaligned() }} as {vt};"

    def func(self):
        """A function of four to eleven statements over its own arrays, a borrowed array and a borrowed struct."""
        rng = self.rng
        name = f"f{len(self.funcs)}"
        ps = [rng.choice(INTS) for _ in range(rng.randrange(1, 5))]
        rt = rng.choice(INTS)
        names = [f"p{i}" for i in range(len(ps))]
        arrs = [("m", "u32", 8)]
        decl = []
        for _ in range(rng.randrange(1, 4)):
            t, n = rng.choice(INTS), rng.choice([2, 3, 4, 7, 8, 16, 33])
            a = self.fresh("a")
            arrs.append((a, t, n))
            x = rng.choice(names)
            decl.append(f"    let mut {a}: [{t}; {n}] = [{x} as {t}; {n}];" if rng.random() < 0.5 else
                        f"    let mut {a}: [{t}; {n}] = core::array::from_fn(|i| (i as {t}).wrapping_mul({x} as {t}));")
        decl.append("    let mut t = *s;")
        sc = dict(vars=list(zip(names, ps)) + [("acc", "u64")], muts=[], arrs=arrs, structs=["s", "t"], ret=rt)
        body = self.stmts(sc, rng.randrange(4, 12), 1)
        tail = "\n".join(f"    for x in {a} {{ acc = acc.wrapping_mul(0x100000001b3) ^ (x as u64); }}" for a, _, _ in arrs[1:])
        # m is a reference to an array
        tail += "\n    for x in m.iter() { acc = acc.wrapping_mul(0x100000001b3) ^ (*x as u64); }\n    acc ^= t.hash() ^ s.hash();"
        attr = rng.choice(["#[inline(never)]", "#[inline]", "#[inline(always)]", ""])
        args = ", ".join(f"{n}: {t}" for n, t in zip(names, ps))
        text = (f"{attr}\nfn {name}({args}, m: &mut [u32; 8], s: &mut S) -> {rt} {{\n    let mut acc: u64 = 0xcbf29ce484222325;\n"
                + "\n".join(decl) + f"\n{body}\n{tail}\n    (acc ^ (acc >> 32)) as {rt}\n}}\n")
        self.funcs.append((name, ps, rt))
        return text

    def text(self):
        rng = self.rng
        fs = "\n".join(self.func() for _ in range(rng.randrange(2, 7)))
        tabs = "\n".join(f"static TAB{i}: [{t}; 16] = [{', '.join(self.lit(t) for _ in range(16))}];" for i, t in enumerate(rng.choice(INTS) for _ in range(3)))
        calls = ""
        for name, ps, _ in self.funcs:
            args = ", ".join(f"g.next() as {t}" for t in ps)
            calls += f"        let x = {name}({args}, &mut m, &mut s); println!(\"{name} {{round}} {{x}} {{:x}}\", s.hash());\n"
        repr_ = rng.choice(["", "#[repr(C)]", "#[repr(C, packed(4))]"])
        # a packed struct's fields may only be read by value, which is all this program does
        h = " ".join(f"h = h.wrapping_mul(0x100000001b3) ^ ({{ self.{f} }} as u64) ^ ((({{ self.{f} }} as u128) >> 64) as u64);" for f, _ in FIELDS)
        fields = ", ".join(f"{f}: {t}" for f, t in FIELDS)
        init = ", ".join(f"{f}: g.next() as {t}" for f, t in FIELDS)
        return f"""#![allow(warnings, arithmetic_overflow, unconditional_panic)]
use std::hint::black_box;
{repr_}
#[derive(Clone, Copy)]
struct S {{ {fields} }}
impl S {{ fn hash(&self) -> u64 {{ let mut h = 14695981039346656037u64; {h} h }} }}
fn n_min(a: usize, b: usize) -> usize {{ if a < b {{ a }} else {{ b }} }}
struct G(u64);
impl G {{ fn next(&mut self) -> u128 {{
    let mut o = 0u128;
    for _ in 0..2 {{ self.0 ^= self.0 << 13; self.0 ^= self.0 >> 7; self.0 ^= self.0 << 17; o = o << 64 | self.0 as u128; }}
    match self.0 & 7 {{ 0 => 0, 1 => u128::MAX, 2 => o & 0xff, 3 => 1u128 << (self.0 >> 8 & 127), _ => o }}
}} }}
{tabs}
{fs}
fn main() {{
    let mut g = G(black_box({rng.getrandbits(63) | 1}));
    let mut m: [u32; 8] = core::array::from_fn(|_| g.next() as u32);
    let mut s = S {{ {init} }};
    for round in 0..{rng.randrange(3, 12)} {{
{calls}    }}
    println!("{{m:?}}");
}}
"""


class Run:
    """How one command ended."""

    def __init__(self, command, cwd=None, limit_secs=COMPILE_LIMIT_SECS):
        try:
            ended = subprocess.run(command, cwd=cwd, capture_output=True, timeout=limit_secs)
            self.status, self.stdout, self.stderr = ended.returncode, ended.stdout, ended.stderr
        except subprocess.TimeoutExpired as stopped:
            self.status, self.stdout, self.stderr = TIMED_OUT, stopped.stdout or b"", stopped.stderr or b""

    def tail(self):
        return (self.stdout + self.stderr).decode(errors="replace")[-600:]

    def same_as(self, other):
        if (self.status, self.stdout) != (other.status, other.stdout):
            return False
        if self.status == 0:
            return self.stderr == other.stderr
        # After a panic's own lines comes the engine's backtrace, which names functions as each compiler laid them out.
        return self.stderr.splitlines()[:3] == other.stderr.splitlines()[:3]


class Fuzzer:
    def __init__(self, programs, work):
        root = Path(__file__).resolve().parent.parent
        self.pipe = root / "target/release/sabi-pipe"
        self.runner = root / "target/release/sabi-run"
        self.programs = programs.resolve()
        self.work = work.resolve()
        sysroot = subprocess.run(["rustc", "--print", "sysroot"], capture_output=True, text=True, check=True).stdout.strip()
        self.self_contained = Path(sysroot) / "lib/rustlib" / TARGET / "lib/self-contained"

    def check(self, seed):
        """The verdict on the program of `seed`, and what to print about a failure."""
        directory = self.work / str(seed)
        shutil.rmtree(directory, ignore_errors=True)
        source = directory / "src"
        source.mkdir(parents=True)
        (source / "main.rs").write_text(Program(seed).text())

        verdict, detail = self.compare(seed, directory, source)
        if verdict not in FAILURES:
            shutil.rmtree(directory, ignore_errors=True)
        return seed, verdict, detail

    def compare(self, seed, directory, source):
        rng = random.Random(seed ^ 0x5AB1)
        level = rng.choice(["3", "3", "2", "1", "s", "z"])
        units = rng.choice([1, 1, 4])
        flags = ["--crate-name", "fuzzed", "--crate-type", "bin", "--edition=2024", "--target", TARGET]
        # The link program's own passes run only on a module without debug information.
        flags += ["-C", f"opt-level={level}", "-C", f"codegen-units={units}", "-C", "strip=debuginfo", "-C", "panic=abort"]

        # Native rustc compiles without optimization, so that a difference is the pipeline's and not LLVM's optimizer's.
        native = directory / "native.wasm"
        unoptimized = ["-C", "opt-level=0", "-C", "debug-assertions=off"]
        built = Run(["rustc", *flags, *unoptimized, "main.rs", "-o", str(native)], cwd=source)
        if built.status != 0:
            return "bad-program", built.tail()

        module = directory / "pipeline.wasm"
        built = Run([
            self.pipe, "compile", "--programs", self.programs, "--source", source, "--root", "main.rs",
            "--start-object", self.self_contained / "crt1-command.o",
            "--native-library", f"c={self.self_contained / 'libc.a'}",
            "--out-module", module, "--", *flags,
        ])
        if not module.is_file():
            return "no-module", built.tail()

        left, right = (Run([self.runner, "exec", path], limit_secs=EXEC_LIMIT_SECS) for path in (native, module))
        if left.status == TIMED_OUT and right.status == TIMED_OUT:
            return "slow", ""
        if left.same_as(right):
            return "same", ""
        return "differs", f"opt-level={level} codegen-units={units} native={left.status} pipeline={right.status}"


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("--programs", type=Path, required=True)
    parser.add_argument("--work", type=Path, required=True)
    parser.add_argument("--first-seed", type=int, required=True)
    parser.add_argument("--count", type=int, required=True)
    parser.add_argument("--jobs", type=int, default=os.cpu_count())
    arguments = parser.parse_args()

    fuzzer = Fuzzer(arguments.programs, arguments.work)
    seeds = range(arguments.first_seed, arguments.first_seed + arguments.count)
    verdicts = Counter()
    started = time.monotonic()
    with ThreadPoolExecutor(arguments.jobs) as pool:
        for seed, verdict, detail in pool.map(fuzzer.check, seeds):
            verdicts[verdict] += 1
            if verdict in FAILURES:
                print(f"{verdict} seed={seed} {detail}", flush=True)

    counts = " ".join(f"{verdict}={verdicts[verdict]}" for verdict in ("same", "slow", *FAILURES))
    secs = time.monotonic() - started
    print(f"fuzzed programs={arguments.count} first_seed={arguments.first_seed} {counts} secs={secs:.0f}")
    return 1 if any(verdicts[verdict] for verdict in FAILURES) else 0


if __name__ == "__main__":
    sys.exit(main())
