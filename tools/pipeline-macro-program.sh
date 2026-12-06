#!/usr/bin/env bash
# Build a proc-macro crate as a standalone wasm32-wasip1 program purely through wasm-rustc-pipe.
set -euo pipefail

usage() {
  echo "usage: tools/pipeline-macro-program.sh <crate> <root.rs> <edition> [--programs FILE] [--work DIR] [--libraries-of WORKSPACE PACKAGE]... [--entry-extern CRATE]... [--env NAME=VALUE]... [--panic abort|unwind] [--source-dir DIR] [--rustc-arg WORD]... [--link-object FILE]..." >&2
  exit 2
}

[ $# -ge 3 ] || usage
crate=$1
root_source=$(readlink -f "$2")
edition=$3
shift 3

repo_root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
pipe="$repo_root/target/release/wasm-rustc-pipe"
store_tool="$repo_root/target/release/wasm-rustc-store"
sysroot_tool="$repo_root/target/release/wasm-rustc-sysroot"
export WASM_RUSTC_PIPE="$pipe"

programs=""
work="${WASM_RUSTC_MACRO_WORK:-$repo_root/build/verify/macro/$crate}"
guest_panic="${WASM_RUSTC_MACRO_PANIC:-unwind}"
library_groups=()
entry_externs=()
environment=()
source_dir=""
rustc_arguments=()
link_objects=()

while [ $# -gt 0 ]; do
  case "$1" in
    --programs) programs=$(readlink -f "$2"); shift 2 ;;
    --work) work=$2; shift 2 ;;
    --panic) guest_panic=$2; shift 2 ;;
    --libraries-of) library_groups+=("$(readlink -f "$2")" "$3"); shift 3 ;;
    --entry-extern) entry_externs+=("$2"); shift 2 ;;
    --env) environment+=(--env "$2"); shift 2 ;;
    --source-dir) source_dir=$(readlink -f "$2"); shift 2 ;;
    --rustc-arg) rustc_arguments+=("$2"); shift 2 ;;
    --link-object) link_objects+=(--start-object "$(readlink -f "$2")"); shift 2 ;;
    *) usage ;;
  esac
done

[ -n "$programs" ] || { echo "pipeline-macro-program.sh: --programs is required" >&2; exit 2; }
[ -n "${WASM_RUSTC_STORE:-}" ] || { echo "pipeline-macro-program.sh: WASM_RUSTC_STORE is required" >&2; exit 2; }

wasm_target="wasm32-wasip1"
host_sysroot=$(rustc --print sysroot)
commit=$(rustc -vV | sed -n 's/^commit-hash: //p')
source_root="$host_sysroot/lib/rustlib/src/rust/library"

if [ "$guest_panic" = "unwind" ]; then
  target_libs="$repo_root/build/sysroots/wasm32-wasip1-compiler/lib/rustlib/$wasm_target/lib"
  [ -d "$target_libs" ] || { echo "missing unwinding sysroot at $target_libs (run cargo xtask build sysroot)" >&2; exit 1; }
else
  target_libs="$host_sysroot/lib/rustlib/$wasm_target/lib"
fi

rm -rf "$work"
mkdir -p "$work/objects" "$work/entry/src"

packed=$("$sysroot_tool" "$target_libs" --source "$source_root" "rustc/$commit/library")
libraries=$(sed -n 's/.*library_set=\([0-9a-f]\{64\}\).*/\1/p' <<<"$packed")
[ -n "$libraries" ] || { echo "failed to pack macro library set" >&2; exit 1; }

stop() {
  cat "${2%.log}.diagnostics" >&2 2>/dev/null || true
  echo "failed crate=$crate step=$1 log=$2"
  exit 1
}

crates() {
  local name=$1 ws=$2 pkg=$3
  shift 3
  local log="$work/crates-$name.log"
  if ! env "$@" "$repo_root/tools/pipeline-crates.py" \
      --programs "$programs" --libraries "$libraries" --work "$work/$name" \
      --panic "$guest_panic" --workspace "$ws" --package "$pkg" >"$log" 2>&1; then
    cat "$log" >&2
    stop "libraries-of-$pkg" "$log"
  fi
  cat "$log" >&2
  libraries=$(sed -n 's/^libraries library-set=\([0-9a-f]*\) .*/\1/p' "$log")
  [ -n "$libraries" ] || stop "libraries-of-$pkg" "$log"
}

for ((at = 0; at < ${#library_groups[@]}; at += 2)); do
  crates "libraries-$((at / 2))" "${library_groups[at]}" "${library_groups[at + 1]}" -u RUSTC_BOOTSTRAP
done
crates guest "$repo_root/programs/macro/guest" wasm-rustc-macro-guest RUSTC_BOOTSTRAP=1

# The source tree is the root's directory (its parent when that is `src/`) unless `--source-dir` names one that
# holds the root: a tests/ui auxiliary is compiled from the test's directory as `auxiliary/<file>.rs`, as native
# rustc compiles it, so that a span the macro makes names the same file on both sides.
if [ -z "$source_dir" ]; then
  source_dir=$(dirname "$root_source")
  [ "$(basename "$source_dir")" != src ] || source_dir=$(dirname "$source_dir")
fi
case "$root_source" in
  "$source_dir"/*) ;;
  *) echo "pipeline-macro-program.sh: $root_source is not inside --source-dir $source_dir" >&2; exit 2 ;;
esac

macro_externs=(--extern proc_macro)
for name in "${entry_externs[@]}"; do
  macro_externs+=(--extern "$name")
done

log="$work/macro-crate.log"
"$pipe" compile --programs "$programs" --source "$source_dir" --root "${root_source#"$source_dir"/}" \
  --libraries "$libraries" "${macro_externs[@]}" "${environment[@]}" --allow-unstable-features \
  --scratch "$work/macro-crate" --out-diagnostics "$work/macro-crate.diagnostics" -- \
  --crate-name "$crate" --crate-type proc-macro --edition "$edition" \
  --target "$wasm_target" -C "panic=$guest_panic" -C opt-level=2 --cap-lints allow -Z wasm-proc-macros \
  ${rustc_arguments[@]+"${rustc_arguments[@]}"} \
  >"$log" 2>&1 || true
grep -c '^emitted objects=' "$log" >/dev/null || stop macro-crate "$log"

analysed=$(sed -n 's/^ran program=analyse .* result=\([0-9a-f]*\) .*/\1/p' "$log")
shown=$("$store_tool" show "${analysed%%$'\n'*}")
metadata=$(sed -n 's/^cites kind=wasm_rustc.crate_metadata.v1 digest=//p' <<<"$shown")
[ -n "$metadata" ] || stop macro-crate-metadata "$log"
"$store_tool" get "$metadata" --payload >"$work/$crate.rmeta"

start_objects=()
while read -r unit result; do
  object=$("$store_tool" show "$result" | sed -n 's/^cites kind=wasm_rustc.object.v1 digest=//p')
  [ -n "$object" ] || stop macro-crate-object "$log"
  "$store_tool" get "$unit" --payload >"$work/unit"
  if head -c 256 "$work/unit" | grep -a -c -e '-cgu\.[0-9]' >/dev/null; then
    "$store_tool" get "$object" --payload >"$work/objects/$object.o"
    start_objects+=(--start-object "$work/objects/$object.o")
  fi
done < <(sed -n 's/^ran program=emit .* input=\([0-9a-f]*\) result=\([0-9a-f]*\) .*/\1 \2/p' "$log")
[ "${#start_objects[@]}" -gt 0 ] || stop macro-crate-no-code "$log"

table_symbol=$(cat "$work"/objects/*.o | grep -a -o '__rustc_proc_macro_decls_[0-9a-f]*__' | head -n 1)
[ -n "$table_symbol" ]

{
  cat <<ENTRY
#![allow(internal_features)]
#![feature(proc_macro_internals)]

extern crate proc_macro;
ENTRY
  for name in "${entry_externs[@]}"; do
    echo "extern crate $name;"
  done
  cat <<ENTRY

use proc_macro::bridge::client::Client;

unsafe extern "Rust" {
    #[link_name = "$table_symbol"]
    static DECLARATIONS: &'static [Client];
}

fn main() {
    wasm_rustc_macro_guest::run(unsafe { DECLARATIONS })
}
ENTRY
} >"$work/entry/src/main.rs"

self_contained="$host_sysroot/lib/rustlib/$wasm_target/lib/self-contained"
entry_options=(--extern proc_macro --extern wasm_rustc_macro_guest)
[ "$guest_panic" != unwind ] || entry_options+=(--native-library "unwind=$self_contained/libunwind.a")
for name in "${entry_externs[@]}"; do
  entry_options+=(--extern "$name")
done

log="$work/entry.log"
"$pipe" compile --programs "$programs" --source "$work/entry" --root src/main.rs --libraries "$libraries" \
  "${entry_options[@]}" --allow-unstable-features --scratch "$work/entry-run" \
  --start-object "$self_contained/crt1-command.o" "${start_objects[@]}" ${link_objects[@]+"${link_objects[@]}"} \
  --native-library "c=$self_contained/libc.a" \
  --out-module "$work/$crate.wasm" --out-diagnostics "$work/entry.diagnostics" -- \
  --crate-name "${crate}_program" --crate-type bin --edition 2024 \
  --target "$wasm_target" -C "panic=$guest_panic" -C opt-level=2 >"$log" 2>&1 || true
grep -c '^linked module=' "$log" >/dev/null || stop entry "$log"
[ -s "$work/$crate.wasm" ] || stop entry-module "$log"

echo "built macro-program=$work/$crate.wasm crate=$crate macro_objects=$((${#start_objects[@]} / 2)) library-set=$libraries metadata=$work/$crate.rmeta"
