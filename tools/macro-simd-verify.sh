#!/usr/bin/env bash
# The simd128 proc macro case (corpus/macro-simd): `rp_simd_macro` built as a macro program by the pipeline alone
# (tools/pipeline-macro-program.sh), whose expansion runs simd128 code in the in-guest interpreter (the macro's
# `core::arch::wasm32` lanes, and the sysroot's vector code it calls) and relaxed SIMD code (`relaxed.rs`, an object
# native rustc compiles with relaxed-simd and the macro program links), and natively as the proc macro library native
# rustc loads. The user program is compiled by each side against
# its own macro and run in Wasmtime; standard output and exit status must be equal.
#
# usage: tools/macro-simd-verify.sh <programs file> <work dir>     (WASM_RUSTC_STORE names the store)
set -euo pipefail

programs=$(readlink -f "$1")
work=$2
repo_root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
case_dir="$repo_root/corpus/macro-simd"
pipe="$repo_root/target/release/wasm-rustc-pipe"
store_tool="$repo_root/target/release/wasm-rustc-store"
run_tool="$repo_root/target/release/wasm-rustc-run"
wasm_target=wasm32-wasip1
self_contained="$(rustc --print sysroot)/lib/rustlib/$wasm_target/lib/self-contained"

rm -rf "$work"
mkdir -p "$work/native" "$work/user"
work=$(readlink -f "$work")
cp "$case_dir/user/main.rs" "$work/user/main.rs"

# Native: the proc macro for the host, the user program for the target.
rustc --crate-name rp_simd_macro --crate-type proc-macro --edition 2021 -C opt-level=2 \
  "$case_dir/macro/lib.rs" --out-dir "$work/native"
(cd "$work/user" && rustc --crate-name rp_simd_user --crate-type bin --edition 2021 --target "$wasm_target" \
  -C opt-level=2 --extern "rp_simd_macro=$(ls "$work"/native/librp_simd_macro*.so)" main.rs -o "$work/native/user.wasm")

# Pipeline: the relaxed SIMD object, the macro program that links it, then the user program against it.
rustc --crate-name rp_simd_relaxed --crate-type lib --emit obj --edition 2021 --target "$wasm_target" -C opt-level=2 \
  -C codegen-units=1 -C target-feature=+simd128,+relaxed-simd "$case_dir/macro/relaxed.rs" -o "$work/relaxed.o"
built=$(WASM_RUSTC_MACRO_WORK="$work/macro" "$repo_root/tools/pipeline-macro-program.sh" rp_simd_macro \
  "$case_dir/macro/lib.rs" 2021 --programs "$programs" --link-object "$work/relaxed.o" 2>"$work/macro-program.log")
macro_program=$(sed -n 's/^built macro-program=\(\S*\) .*/\1/p' <<<"$built")
metadata=$(sed -n 's/^built macro-program=.* metadata=\(\S*\).*/\1/p' <<<"$built")
if [ -z "$macro_program" ] || [ -z "$metadata" ]; then
  echo "macro-simd FAIL step=macro-program $built"
  tail -5 "$work/macro-program.log"
  exit 1
fi
program=$("$store_tool" put --kind wasm_rustc.module.v1 "$macro_program" | sed -n 's/.*digest=\([0-9a-f]\{64\}\).*/\1/p')

"$pipe" compile --programs "$programs" --source "$work/user" --root main.rs --fresh \
  --extern rp_simd_macro --proc-macro "rp_simd_macro=$metadata,$program" \
  --start-object "$self_contained/crt1-command.o" --native-library "c=$self_contained/libc.a" \
  --out-module "$work/pipeline-user.wasm" --out-diagnostics "$work/pipeline-user.diagnostics" \
  -- --crate-name rp_simd_user --crate-type bin --edition 2021 --target "$wasm_target" -C opt-level=2 \
  >"$work/pipeline-user.log" 2>&1 || true
if [ ! -s "$work/pipeline-user.wasm" ]; then
  echo "macro-simd FAIL step=user-program"
  grep -v -e '^ran ' -e '^input ' "$work/pipeline-user.log" | tail -5
  cat "$work/pipeline-user.diagnostics" 2>/dev/null | tail -5
  exit 1
fi

# Each module runs under the runner's engine settings, as the tree's programs do.
status=0
for side in native pipeline; do
  module="$work/native/user.wasm"
  [ "$side" = native ] || module="$work/pipeline-user.wasm"
  set +e
  "$run_tool" exec "$module" >"$work/$side.out" 2>"$work/$side.err"
  echo "exit=$?" >>"$work/$side.out"
  set -e
done
cat "$work/native.out"
if cmp -s "$work/native.out" "$work/pipeline.out"; then
  echo "macro-simd same program=$program"
else
  echo "macro-simd DIFFERS"
  diff "$work/native.out" "$work/pipeline.out" || true
  status=1
fi
exit $status
