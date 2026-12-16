//! One instance of a macro program in the interpreter, run until it waits for its standard input or stops.
//!
//! A macro program is synchronous code that blocks in a read while it waits for an answer. Here that read is a
//! host function, and the interpreter can leave a call at a host function and be resumed there with the
//! function's result. So "the program blocks" is "the call is suspended, its whole state in the instance's
//! store", and no thread and no second stack is needed: an expansion nested inside the answer to a call is simply
//! another instance, started and finished while this one is suspended.

use wasmi::{Engine, Instance, Linker, Module, ResumableCall, ResumableCallHostTrap, Store, TrapCode, Val};

use crate::preview1::{Leave, WaitingRead, World};

/// The deepest chain of calls inside the program, and the most its values may take. Both are far above what the
/// program's own stack in its memory allows (1 MiB as the toolchain links it), so that the program's stack is
/// what a deep recursion runs out of, as it is under the runner, and never these.
const MAX_RECURSION_DEPTH: usize = 1 << 20;
const MAX_STACK_HEIGHT_BYTES: usize = 256 << 20;

/// An engine for macro programs.
pub fn engine() -> Engine {
    let mut config = wasmi::Config::default();
    config.set_max_recursion_depth(MAX_RECURSION_DEPTH).set_max_stack_height(MAX_STACK_HEIGHT_BYTES).consume_fuel(true);
    // simd128 and relaxed-simd on. relaxed-simd's proposal leaves some results to the implementation; wasmi_core is
    // patched (`patches/wasmi_core`) so that each relaxed instruction gives its deterministic profile's result, the
    // one the runner's Wasmtime gives with `relaxed_simd_deterministic`.
    config.wasm_simd(true).wasm_relaxed_simd(true);

    Engine::new(&config)
}

/// Where an instance stands between two runs of it.
enum Standing {
    /// `_start` has not been called.
    Fresh,
    /// It read standard input and nothing was there; the call can be resumed with the read's answer.
    Waiting(ResumableCallHostTrap, WaitingRead),
    /// It stopped, in the way [`Stopped`] says.
    Stopped(Stopped),
}

/// How a program stopped.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stopped {
    /// `_start` returned, or the program called `proc_exit`, with this status.
    Exited(u32),
    /// A trap, or an error of the interpreter.
    Trapped(String),
    /// It spent the fuel of one expansion, this many units, and was stopped.
    OutOfFuel(u64),
}

/// What running the instance further came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Ran {
    /// It ran, and waits for its standard input again.
    UntilItWaits,
    /// It has stopped; nothing more will be written.
    UntilItStopped,
    /// It waits for its standard input and nothing has been written to it: running it would change nothing.
    NotAtAll,
}

pub struct Running {
    store: Store<World>,
    instance: Instance,
    standing: Standing,
    fuel: u64,
}

impl Running {
    /// A fresh instance of `module` in `world`, not yet started, which may spend `fuel` units in all.
    pub fn new(linker: &Linker<World>, module: &Module, world: World, fuel: u64) -> Result<Self, String> {
        let mut store = Store::new(linker.engine(), world);
        store.set_fuel(fuel).map_err(|error| error.to_string())?;
        let instance = linker.instantiate_and_start(&mut store, module).map_err(|error| error.to_string())?;

        Ok(Running { store, instance, standing: Standing::Fresh, fuel })
    }

    /// The fuel the program has spent so far.
    pub fn fuel_spent(&self) -> u64 {
        self.fuel - self.store.get_fuel().unwrap_or(0)
    }

    /// How the program stopped, when it has.
    pub fn stopped(&self) -> Option<&Stopped> {
        match &self.standing {
            Standing::Stopped(stopped) => Some(stopped),
            Standing::Fresh | Standing::Waiting(..) => None,
        }
    }

    /// Runs the program until it next waits for its standard input, or stops.
    pub fn run(&mut self) -> Ran {
        let standing = std::mem::replace(&mut self.standing, Standing::Stopped(Stopped::Trapped("the interpreter was interrupted".to_string())));

        let called = match standing {
            Standing::Fresh => self.start(),
            Standing::Waiting(suspended, read) if self.store.data().input.is_empty() => {
                self.standing = Standing::Waiting(suspended, read);
                return Ran::NotAtAll;
            }
            Standing::Waiting(suspended, read) => self.resume(suspended, read),
            Standing::Stopped(stopped) => {
                self.standing = Standing::Stopped(stopped);
                return Ran::UntilItStopped;
            }
        };

        self.standing = match called {
            Ok(ResumableCall::Finished) => Standing::Stopped(Stopped::Exited(0)),
            Ok(ResumableCall::HostTrap(suspended)) => match suspended.host_error().downcast_ref::<Leave>().copied() {
                Some(Leave::Waiting(read)) => Standing::Waiting(suspended, read),
                Some(Leave::Exited(status)) => Standing::Stopped(Stopped::Exited(status)),
                None => Standing::Stopped(Stopped::Trapped(suspended.host_error().to_string())),
            },
            Ok(ResumableCall::OutOfFuel(_)) => Standing::Stopped(Stopped::OutOfFuel(self.fuel)),
            Err(error) => Standing::Stopped(Stopped::Trapped(trap_text(&error))),
        };

        match self.standing {
            Standing::Waiting(..) => Ran::UntilItWaits,
            Standing::Fresh | Standing::Stopped(_) => Ran::UntilItStopped,
        }
    }

    fn start(&mut self) -> Result<ResumableCall, wasmi::Error> {
        let start = self.instance.get_func(&self.store, "_start");
        let start = start.ok_or_else(|| wasmi::Error::new("the macro program exports no `_start`"))?;

        start.call_resumable(&mut self.store, &[], &mut [])
    }

    /// Answers the read the program was suspended in, now that there is something to read, and runs it on.
    fn resume(&mut self, suspended: ResumableCallHostTrap, read: WaitingRead) -> Result<ResumableCall, wasmi::Error> {
        let memory = self.instance.get_memory(&self.store, "memory");
        let memory = memory.ok_or_else(|| wasmi::Error::new("the macro program exports no memory"))?;

        let (bytes, world) = memory.data_and_store_mut(&mut self.store);
        let errno = read.answer(bytes, world);

        suspended.resume(&mut self.store, &[Val::I32(errno)], &mut [])
    }
}

/// A trap's text, as the runner's Wasmtime has it (`sabi_wasi::expansion`). wasmi writes the same words for every
/// trap but one, whose text ends in a stray number.
fn trap_text(error: &wasmi::Error) -> String {
    match error.as_trap_code() {
        Some(TrapCode::IndirectCallToNull) => "uninitialized element".to_string(),
        _ => error.to_string(),
    }
}

#[cfg(test)]
mod tests {
    /// How a program that traps is told. `crates/sabi-run/tests/macro_host.rs` has the same programs and texts for
    /// the other host.
    mod ends {
        use std::io;

        use sabi_wasi::expansion::EXPANSION_FUEL;
        use sabi_wasi::{Files, Wasi};
        use wasmi::Module;

        use super::super::{Running, Stopped, engine};
        use crate::pipes::Pipe;
        use crate::preview1::{self, World};

        /// A module with a memory, a table of one null function, and the exported `_start` of these instructions.
        fn start(code: &[u8]) -> Vec<u8> {
            let body = u8::try_from(code.len() + 2).expect("a short body");
            let mut bytes = b"\0asm\x01\0\0\0".to_vec();
            bytes.extend([1, 4, 1, 0x60, 0, 0, 3, 2, 1, 0, 4, 4, 1, 0x70, 0, 1, 5, 3, 1, 0, 1]);
            bytes.extend(b"\x07\x13\x02\x06memory\x02\0\x06_start\0\0");
            bytes.extend([10, body + 2, 1, body, 0]);
            bytes.extend(code);
            bytes.push(0x0b);
            bytes
        }

        fn stopped(code: &[u8]) -> Stopped {
            let engine = engine();
            let module = Module::new(&engine, &start(code)[..]).expect("the module written by hand is valid");
            let linker = preview1::linker(&engine).expect("preview 1 links");
            let input = Pipe::default();
            let wasi = Wasi::new(Files::new(), Box::new(input.clone()), Box::new(io::sink()), Box::new(io::sink()));
            let mut running =
                Running::new(&linker, &module, World { wasi, input }, EXPANSION_FUEL).expect("the module starts");
            running.run();
            running.stopped().expect("the program stopped").clone()
        }

        /// Catches a trap told in wasmi's words where Wasmtime has others: the diagnostic, and so the result of the
        /// same input, would depend on which of the two ran the macro.
        #[test]
        fn a_trap_is_told_as_the_runner_tells_it() {
            let cases: [(&[u8], &str); 6] = [
                (&[0x00], "wasm `unreachable` instruction executed"),
                (&[0x41, 1, 0x41, 0, 0x6d, 0x1a], "integer divide by zero"),
                (&[0x41, 0x7f, 0x28, 2, 0, 0x1a], "out of bounds memory access"),
                (&[0x41, 7, 0x11, 0, 0], "undefined element: out of bounds table access"),
                (&[0x41, 0, 0x11, 0, 0], "uninitialized element"),
                (&[0x10, 0], "call stack exhausted"),
            ];
            for (code, text) in cases {
                assert_eq!(stopped(code), Stopped::Trapped(text.to_string()));
            }
        }
    }

    /// The interpreter makes the canonical NaN wherever analyse runs (wasmi's `deterministic` feature).
    mod nan {
        use wasmi::{Linker, Module, Store};

        use super::super::engine;

        const LOCAL_GET: u8 = 0x20;
        const END: u8 = 0x0b;
        const SIMD: u8 = 0xfd;
        const F32_SQRT: u8 = 0x91;
        const F32_ADD: u8 = 0x92;
        const F64_ADD: u8 = 0xa0;
        const I32_FROM_F32_BITS: u8 = 0xbc;
        const I64_FROM_F64_BITS: u8 = 0xbd;
        const F32_FROM_I32_BITS: u8 = 0xbe;
        const F64_FROM_I64_BITS: u8 = 0xbf;
        const F32X4_SPLAT: u8 = 0x13;
        const F64X2_SPLAT: u8 = 0x14;
        const F32X4_EXTRACT_LANE: u8 = 0x1f;
        const F64X2_EXTRACT_LANE: u8 = 0x21;
        /// After `SIMD`, as the two bytes of their LEB128 opcodes.
        const F32X4_SQRT: [u8; 2] = [0xe3, 0x01];
        const F32X4_ADD: [u8; 2] = [0xe4, 0x01];
        const F64X2_ADD: [u8; 2] = [0xf0, 0x01];

        /// The module's three function types, each float carried in and out as its bits.
        const F32_BINARY: u8 = 0;
        const F64_BINARY: u8 = 1;
        const F32_UNARY: u8 = 2;
        const TYPES: [u8; 18] = [3, 0x60, 2, 0x7f, 0x7f, 1, 0x7f, 0x60, 2, 0x7e, 0x7e, 1, 0x7e, 0x60, 1, 0x7f, 1, 0x7f];

        /// NaNs that are not the canonical one: a signalling NaN with a payload, and a negative quiet NaN with another.
        const F32_NANS: (u32, u32) = (0x7fa0_0001, 0xffc1_2345);
        const F64_NANS: (u64, u64) = (0x7ff4_0000_0000_0001, 0xfff8_1234_5678_9abc);
        const F32_CANONICAL: u32 = 0x7fc0_0000;
        const F64_CANONICAL: u64 = 0x7ff8_0000_0000_0000;

        /// One function of the test module: its export name, its type, and its instructions.
        struct Function {
            name: &'static str,
            type_index: u8,
            code: Vec<u8>,
        }

        /// The binary module of `functions`, each exported under its name. Every count and size is below 128, so each
        /// is one byte of LEB128.
        fn module_bytes(functions: &[Function]) -> Vec<u8> {
            let count = u8::try_from(functions.len()).expect("a few functions");
            let mut declared = vec![count];
            let mut exports = vec![count];
            let mut code = vec![count];
            for (index, function) in (0u8..).zip(functions) {
                declared.push(function.type_index);

                exports.push(u8::try_from(function.name.len()).expect("a short name"));
                exports.extend(function.name.bytes());
                exports.extend([0x00, index]);

                code.push(u8::try_from(function.code.len() + 2).expect("a short body"));
                code.push(0);
                code.extend(&function.code);
                code.push(END);
            }

            let mut bytes = b"\0asm\x01\0\0\0".to_vec();
            for (id, section) in [(1u8, TYPES.to_vec()), (3, declared), (7, exports), (10, code)] {
                assert!(section.len() < 0x80, "section {id} fits one byte of LEB128");
                bytes.extend([id, section.len() as u8]);
                bytes.extend(section);
            }
            bytes
        }

        /// `op` applied to the float in each parameter (one or two), as scalars: `[from_bits, op, to_bits]`.
        fn scalar(arity: u8, from_bits: u8, op: &[u8], to_bits: u8) -> Vec<u8> {
            let mut code: Vec<u8> = (0..arity).flat_map(|local| [LOCAL_GET, local, from_bits]).collect();
            code.extend(op);
            code.push(to_bits);
            code
        }

        /// `op` applied to vectors with every lane the float in each parameter, and lane 0 of the result returned.
        fn lanes(arity: u8, from_bits: u8, splat: u8, op: [u8; 2], extract: u8, to_bits: u8) -> Vec<u8> {
            let mut code: Vec<u8> = (0..arity).flat_map(|local| [LOCAL_GET, local, from_bits, SIMD, splat]).collect();
            code.extend([SIMD, op[0], op[1], SIMD, extract, 0, to_bits]);
            code
        }

        /// Would catch: wasmi built without its `deterministic` feature, which leaves a NaN's bits to the engine analyse
        /// runs in. x86, as the test runs, and a browser keep an operand's payload; only an engine that canonicalises
        /// NaNs itself, as the runner does, would hide it. `sqrt` of a NaN takes another path in wasmi (it quiets the
        /// operand with integer instructions), which no engine's canonicalisation reaches.
        #[test]
        fn a_float_instruction_that_makes_a_nan_from_nans_makes_the_canonical_nan() {
            let functions = [
                Function {
                    name: "f32.add",
                    type_index: F32_BINARY,
                    code: scalar(2, F32_FROM_I32_BITS, &[F32_ADD], I32_FROM_F32_BITS),
                },
                Function {
                    name: "f32.sqrt",
                    type_index: F32_UNARY,
                    code: scalar(1, F32_FROM_I32_BITS, &[F32_SQRT], I32_FROM_F32_BITS),
                },
                Function {
                    name: "f64.add",
                    type_index: F64_BINARY,
                    code: scalar(2, F64_FROM_I64_BITS, &[F64_ADD], I64_FROM_F64_BITS),
                },
                Function {
                    name: "f32x4.add",
                    type_index: F32_BINARY,
                    code: lanes(2, F32_FROM_I32_BITS, F32X4_SPLAT, F32X4_ADD, F32X4_EXTRACT_LANE, I32_FROM_F32_BITS),
                },
                Function {
                    name: "f32x4.sqrt",
                    type_index: F32_UNARY,
                    code: lanes(1, F32_FROM_I32_BITS, F32X4_SPLAT, F32X4_SQRT, F32X4_EXTRACT_LANE, I32_FROM_F32_BITS),
                },
                Function {
                    name: "f64x2.add",
                    type_index: F64_BINARY,
                    code: lanes(2, F64_FROM_I64_BITS, F64X2_SPLAT, F64X2_ADD, F64X2_EXTRACT_LANE, I64_FROM_F64_BITS),
                },
            ];
            let engine = engine();
            let module =
                Module::new(&engine, &module_bytes(&functions)[..]).expect("the module written by hand is valid");
            let mut store = Store::new(&engine, ());
            store.set_fuel(1_000).expect("the engine counts fuel");
            let instance =
                Linker::<()>::new(&engine).instantiate_and_start(&mut store, &module).expect("the module starts");

            let (f32_lhs, f32_rhs) = (F32_NANS.0.cast_signed(), F32_NANS.1.cast_signed());
            let (f64_lhs, f64_rhs) = (F64_NANS.0.cast_signed(), F64_NANS.1.cast_signed());
            let mut made = Vec::new();
            for name in ["f32.add", "f32x4.add"] {
                let function = instance.get_typed_func::<(i32, i32), i32>(&store, name).expect("an f32 binary export");
                let bits = function.call(&mut store, (f32_lhs, f32_rhs)).expect("it runs").cast_unsigned();
                made.push((name, format!("{bits:#x}")));
            }
            for name in ["f32.sqrt", "f32x4.sqrt"] {
                let function = instance.get_typed_func::<i32, i32>(&store, name).expect("an f32 unary export");
                let bits = function.call(&mut store, f32_lhs).expect("it runs").cast_unsigned();
                made.push((name, format!("{bits:#x}")));
            }
            for name in ["f64.add", "f64x2.add"] {
                let function = instance.get_typed_func::<(i64, i64), i64>(&store, name).expect("an f64 binary export");
                let bits = function.call(&mut store, (f64_lhs, f64_rhs)).expect("it runs").cast_unsigned();
                made.push((name, format!("{bits:#x}")));
            }

            let canonical = |name: &str| {
                if name.starts_with("f32") {
                    format!("{F32_CANONICAL:#x}")
                } else {
                    format!("{F64_CANONICAL:#x}")
                }
            };
            let expected: Vec<(&str, String)> = made.iter().map(|(name, _)| (*name, canonical(name))).collect();
            assert_eq!(made, expected);
        }
    }

    /// The relaxed dot product with add gives the deterministic profile's result (the local wasmi_core patch).
    mod relaxed_dot {
        use wasmi::{Linker, Module, Store};

        use super::super::engine;

        const SIMD: u8 = 0xfd;
        const V128: u8 = 0x7b;
        const I32: u8 = 0x7f;
        const LOCAL_GET: u8 = 0x20;
        const LOCAL_SET: u8 = 0x21;
        const END: u8 = 0x0b;
        /// After `SIMD`, as their LEB128 opcodes.
        const V128_CONST: u8 = 0x0c;
        const I8X16_SPLAT: u8 = 0x0f;
        const I32X4_EXTRACT_LANE: u8 = 0x1b;
        const I32X4_RELAXED_DOT_I8X16_I7X16_ADD_S: [u8; 2] = [0x93, 0x02];

        /// `[i32] -> [i32 i32 i32 i32]`, the one function type.
        const TYPES: [u8; 9] = [1, 0x60, 1, I32, 4, I32, I32, I32, I32];
        const EXPORTS: [u8; 16] = [2, 6, b'f', b'o', b'l', b'd', b'e', b'd', 0x00, 0, 3, b'r', b'u', b'n', 0x00, 1];

        /// A body that leaves `i32x4.relaxed_dot_i8x16_i7x16_add_s(a, b, 0)` in local 1 and returns its four lanes.
        fn dot_body(operands: &[u8]) -> Vec<u8> {
            let mut code = vec![1, 1, V128];
            code.extend(operands);
            code.extend([SIMD, V128_CONST]);
            code.extend([0; 16]);
            code.push(SIMD);
            code.extend(I32X4_RELAXED_DOT_I8X16_I7X16_ADD_S);
            code.extend([LOCAL_SET, 1]);
            for lane in 0..4 {
                code.extend([LOCAL_GET, 1, SIMD, I32X4_EXTRACT_LANE, lane]);
            }
            code.push(END);
            let mut body = leb128(code.len());
            body.extend(code);
            body
        }

        /// `value` as unsigned LEB128.
        fn leb128(mut value: usize) -> Vec<u8> {
            let mut bytes = Vec::new();
            loop {
                let low = u8::try_from(value & 0x7f).expect("seven bits");
                value >>= 7;
                if value == 0 {
                    bytes.push(low);
                    return bytes;
                }
                bytes.push(low | 0x80);
            }
        }

        /// Two exports of the dot product of every byte -128 by every byte -128: `folded` with constant operands, which
        /// wasmi computes when it translates the function, and `run` with operands splatted from its argument, which it
        /// computes when the instruction runs.
        fn dot_module() -> Vec<u8> {
            let mut constants = Vec::new();
            for _ in 0..2 {
                constants.extend([SIMD, V128_CONST]);
                constants.extend([0x80; 16]);
            }
            let splatted = [LOCAL_GET, 0, SIMD, I8X16_SPLAT, LOCAL_GET, 0, SIMD, I8X16_SPLAT];
            let mut bodies = vec![2];
            bodies.extend(dot_body(&constants));
            bodies.extend(dot_body(&splatted));

            let section = |id: u8, content: &[u8]| {
                let mut bytes = vec![id];
                bytes.extend(leb128(content.len()));
                bytes.extend(content);
                bytes
            };
            let mut bytes = b"\0asm\x01\0\0\0".to_vec();
            bytes.extend(section(1, &TYPES));
            bytes.extend(section(3, &[2, 0, 0]));
            bytes.extend(section(7, &EXPORTS));
            bytes.extend(section(10, &bodies));
            bytes
        }

        /// Every byte -128 by every byte -128, plus zero. The deterministic profile, and Wasmtime with it, sums the four
        /// products of 16384 in each lane exactly: 65536. Summing each pair in 16 bits first, as wasmi 2.0.5 does
        /// unpatched, wraps each pair to -32768 and gives -65536 a lane.
        #[test]
        fn the_relaxed_dot_product_with_add_sums_each_lane_exactly() {
            let engine = engine();
            let module = Module::new(&engine, &dot_module()[..]).expect("relaxed SIMD is allowed");
            let mut store = Store::new(&engine, ());
            store.set_fuel(1_000).expect("the engine counts fuel");
            let instance =
                Linker::<()>::new(&engine).instantiate_and_start(&mut store, &module).expect("the module starts");

            let mut lanes = Vec::new();
            for name in ["folded", "run"] {
                let dot = instance.get_typed_func::<i32, (i32, i32, i32, i32)>(&store, name).expect("the export");
                lanes.push((name, dot.call(&mut store, -128).expect("it runs")));
            }
            assert_eq!(lanes, [("folded", (65536, 65536, 65536, 65536)), ("run", (65536, 65536, 65536, 65536))]);
        }
    }
}
