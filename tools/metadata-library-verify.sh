#!/usr/bin/env bash
# The checked-library case (corpus/metadata-library): what `cargo check` does with a dependency. A library is checked
# with `--emit=metadata` (native rustc writes its `.rmeta`; the pipeline packs its metadata alone), then each other
# crate is compiled against it: `checked` and `wrong` are checked (one compiles with a warning, one names a field the
# library does not have), `linked` and `generic` are built (native rustc refuses both: `linked` because the library
# has no `.rlib`, `generic` because a check writes no MIR for the library's generic function). Each crate must end the
# same way on both sides (compiled or refused) with the same diagnostics, line for line.
#
# usage: tools/metadata-library-verify.sh <programs file> <work dir>     (WASM_RUSTC_STORE names the store)
set -euo pipefail

programs=$(readlink -f "$1")
work=$2
repo_root=$(cd "$(dirname "$(readlink -f "$0")")/.." && pwd)
case_dir="$repo_root/corpus/metadata-library"
pipe="$repo_root/target/release/wasm-rustc-pipe"
wasm_target=wasm32-wasip1
self_contained="$(rustc --print sysroot)/lib/rustlib/$wasm_target/lib/self-contained"
common=(--edition 2024 --target "$wasm_target" --error-format=json)

rm -rf "$work"
mkdir -p "$work/native" "$work/pipeline"
work=$(readlink -f "$work")
cp -r "$case_dir" "$work/src"

# Every crate is compiled from one directory, as cargo compiles a workspace, so a diagnostic that quotes the
# library's source finds it on both sides: the pipeline serves the library's source tree, and native rustc reads
# `library/lib.rs` from its working directory.
#
# One crate on both sides: `compile <directory> <crate name> <root> <crate type> <emit or ""> <libraries or "">`,
# the last the digest of the set the pipeline compiles against (natively, the checked library's `.rmeta`). Writes
# `<side>/<directory>.outcome` (compiled or refused) and `<side>/<directory>.diagnostics` (one JSON line each), and
# the pipeline's last line to `pipeline/<directory>.line`.
compile() {
  local crate=$1 crate_name=$2 root=$3 crate_type=$4 emit=$5 libraries=$6
  local flags=(--crate-name "$crate_name" --crate-type "$crate_type" "${common[@]}")
  [ -z "$emit" ] || flags+=("--emit=$emit")

  local native_externs=() pipeline_externs=()
  if [ -n "$libraries" ]; then
    native_externs=(--extern "rp_checked=$work/native/librp_checked.rmeta")
    pipeline_externs=(--libraries "$libraries" --extern rp_checked)
  fi
  local status=0
  (cd "$work/src" && rustc "${flags[@]}" "${native_externs[@]}" "$crate/$root" --out-dir "$work/native/out-$crate" \
    2>"$work/native/$crate.stderr") || status=$?
  [ "$status" = 0 ] && echo compiled >"$work/native/$crate.outcome" || echo refused >"$work/native/$crate.outcome"
  grep '^{' "$work/native/$crate.stderr" >"$work/native/$crate.diagnostics" || true
  [ ! -f "$work/native/out-$crate/lib$crate_name.rmeta" ] || cp "$work/native/out-$crate/lib$crate_name.rmeta" "$work/native/"

  "$pipe" compile --programs "$programs" --source "$work/src" --root "$crate/$root" --fresh "${pipeline_externs[@]}" \
    --start-object "$self_contained/crt1-command.o" --native-library "c=$self_contained/libc.a" \
    --out-diagnostics "$work/pipeline/$crate.diagnostics" -- "${flags[@]}" >"$work/pipeline/$crate.log" 2>&1 || true
  local line
  line=$(tail -1 "$work/pipeline/$crate.log")
  echo "$line" >"$work/pipeline/$crate.line"
  case "${line%% *}" in
    linked | packed | analysed | emitted) echo compiled >"$work/pipeline/$crate.outcome" ;;
    analyse-failed | link-failed | pack-failed) echo refused >"$work/pipeline/$crate.outcome" ;;
    *) echo "fault: $line" >"$work/pipeline/$crate.outcome" ;;
  esac
}

status=0
same() {
  local crate=$1
  if cmp -s "$work/native/$crate.outcome" "$work/pipeline/$crate.outcome" &&
    cmp -s "$work/native/$crate.diagnostics" "$work/pipeline/$crate.diagnostics"; then
    echo "metadata-library same crate=$crate outcome=$(cat "$work/native/$crate.outcome") diagnostics=$(wc -l <"$work/native/$crate.diagnostics")"
  else
    echo "metadata-library DIFFERS crate=$crate native=$(cat "$work/native/$crate.outcome") pipeline=$(cat "$work/pipeline/$crate.outcome")"
    echo "  pipeline: $(cat "$work/pipeline/$crate.line")"
    diff "$work/native/$crate.diagnostics" "$work/pipeline/$crate.diagnostics" | cut -c1-300 | head -8 || true
    status=1
  fi
}

compile library rp_checked lib.rs lib metadata ""
same library
packed=$(sed -n 's/^packed library-set=\([0-9a-f]*\) objects=0 code=metadata .*/\1/p' "$work/pipeline/library.line")
if [ ! -f "$work/native/librp_checked.rmeta" ] || [ -z "$packed" ]; then
  echo "metadata-library FAIL crate=library: the checked library is not a library on both sides" \
    "(native rmeta: $(ls "$work/native"/librp_checked.rmeta 2>/dev/null || echo none); pipeline: $(cat "$work/pipeline/library.line"))"
  exit 1
fi

compile checked rp_checked_user main.rs bin metadata "$packed"
same checked
compile wrong rp_wrong main.rs bin metadata "$packed"
same wrong
compile linked rp_linked main.rs bin "" "$packed"
same linked
compile generic rp_generic main.rs bin "" "$packed"
same generic

[ "$status" = 0 ] && echo "metadata-library pass crates=5 library-set=$packed" || echo "metadata-library FAIL"
exit $status
