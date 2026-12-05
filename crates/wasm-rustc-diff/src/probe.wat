;; Calls a corpus program's exports and prints what it observed, so one engine run reads the return
;; value and the output buffer of one instance. The program is preloaded under the name `t`:
;;   wasmtime run --preload t=<program.wasm> probe.wat
;; Prints `ret=<16 hex digits>` and `out=<two hex digits per byte>`, each on its own line.
;; Memory: 0..8 the write vector, 8..12 the written count, 16..32 the digits, 64..4096 the text.
(module
  (import "wasi_snapshot_preview1" "fd_write" (func $fd_write (param i32 i32 i32 i32) (result i32)))
  (import "t" "rp_main" (func $rp_main (result i64)))
  (import "t" "rp_out_len" (func $rp_out_len (result i32)))
  (import "t" "rp_out_byte" (func $rp_out_byte (param i32) (result i32)))
  (memory (export "memory") 1)
  (data (i32.const 16) "0123456789abcdef")
  (global $cursor (mut i32) (i32.const 64))

  (func $flush
    (i32.store (i32.const 0) (i32.const 64))
    (i32.store (i32.const 4) (i32.sub (global.get $cursor) (i32.const 64)))
    (drop (call $fd_write (i32.const 1) (i32.const 0) (i32.const 1) (i32.const 8)))
    (global.set $cursor (i32.const 64)))

  (func $put (param $byte i32)
    (i32.store8 (global.get $cursor) (local.get $byte))
    (global.set $cursor (i32.add (global.get $cursor) (i32.const 1)))
    (if (i32.ge_u (global.get $cursor) (i32.const 4096)) (then (call $flush))))

  (func $put_digit (param $value i32)
    (call $put (i32.load8_u (i32.add (i32.const 16) (i32.and (local.get $value) (i32.const 15))))))

  (func (export "_start")
    (local $returned i64)
    (local $shift i64)
    (local $length i32)
    (local $index i32)
    (local $byte i32)
    (local.set $returned (call $rp_main))
    (call $put (i32.const 114))
    (call $put (i32.const 101))
    (call $put (i32.const 116))
    (call $put (i32.const 61))
    (local.set $shift (i64.const 64))
    (loop $digits
      (local.set $shift (i64.sub (local.get $shift) (i64.const 4)))
      (call $put_digit (i32.wrap_i64 (i64.shr_u (local.get $returned) (local.get $shift))))
      (br_if $digits (i64.ne (local.get $shift) (i64.const 0))))
    (call $put (i32.const 10))
    (call $put (i32.const 111))
    (call $put (i32.const 117))
    (call $put (i32.const 116))
    (call $put (i32.const 61))
    (local.set $length (call $rp_out_len))
    (block $done
      (loop $bytes
        (br_if $done (i32.ge_u (local.get $index) (local.get $length)))
        (local.set $byte (call $rp_out_byte (local.get $index)))
        (call $put_digit (i32.shr_u (local.get $byte) (i32.const 4)))
        (call $put_digit (local.get $byte))
        (local.set $index (i32.add (local.get $index) (i32.const 1)))
        (br $bytes)))
    (call $put (i32.const 10))
    (call $flush)))
