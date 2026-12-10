//! Constant folding for loads from unit-local read-only data before optimisation.
//!
//! `clif-to-wasm` rewrites read-only data loads to constants during lowering (`LowerConstLoads`), after every
//! Cranelift IR optimisation has already finished. That leaves `brif (iconst 8)` (`Layout::size != 0`),
//! `brif (iconst 796)` (static table lengths), and unsimplified arithmetic on constant fields in the lowered
//! WebAssembly.
//!
//! Running the same read-only byte lookup here, before `BoundsFoldEarly` and `MidEndEarly`, exposes those
//! constants to branch folding, arithmetic simplification, dead-code elimination, and downstream loop passes.
//! The safety predicate matches `clif-to-wasm`'s `read_only_bytes` exactly: only data defined in this unit
//! with non-preemptible linkage (`Local`, `Hidden`, or `Export`), not writable, not thread-local, where the
//! accessed range lies strictly inside the object and overlaps no relocation.

use super::symbols::{Declared, Symbols};
use crate::unit_ir::{DataContents, DataObject, Linkage, SymbolKind, UnitIr};
use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::ir::{
    self, Endianness, ExternalName, Function, GlobalValue, GlobalValueData, Inst, InstBuilder, InstructionData, Opcode,
    Type, Value, ValueDef, types,
};
use std::collections::BTreeMap;

/// The namespace `cranelift_module` gives a data symbol in a body (`DataId`).
const DATA_NAMESPACE: u32 = 1;

/// Maximum depth when walking `iadd` chains to find a base `symbol_value`.
const ADDRESS_CHAIN_LIMIT: usize = 16;

/// Unit-local read-only data objects keyed by their declared `DataId` index.
#[derive(Default)]
pub(super) struct ReadOnlyData<'a> {
    objects: BTreeMap<u32, &'a DataObject>,
}

impl<'a> ReadOnlyData<'a> {
    /// Collects every non-preemptible, non-writable, non-thread-local data object defined in `unit`.
    pub(super) fn from_unit(unit: &'a UnitIr, symbols: &Symbols<'_>) -> Self {
        let mut objects = BTreeMap::new();
        for object in &unit.data {
            if object.writable {
                continue;
            }
            let Some(symbol) = unit.symbols.get(object.symbol as usize) else {
                continue;
            };
            let kept = matches!(symbol.linkage, Linkage::Local | Linkage::Hidden | Linkage::Export);
            let plain_data = matches!(symbol.kind, SymbolKind::Data { thread_local: false });
            if !kept || !plain_data {
                continue;
            }
            if let Ok((_, Declared::Data { id })) = symbols.defined(object.symbol, "read-only data") {
                objects.insert(id.as_u32(), object);
            }
        }
        Self { objects }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.objects.is_empty()
    }

    /// Reads `width` little-endian bytes (`1..=8`) at `offset` from the data object `data_id`, returning `None`
    /// if out of bounds or overlapping any relocation of size `pointer_bytes`.
    fn read_bytes(&self, data_id: u32, offset: i64, width: u8, pointer_bytes: u32) -> Option<u64> {
        let object = *self.objects.get(&data_id)?;
        let start = usize::try_from(offset).ok()?;
        let end = start.checked_add(usize::from(width))?;
        if width == 0 || width > 8 {
            return None;
        }
        let size_bytes = match &object.contents {
            DataContents::Bytes { bytes } => bytes.len(),
            DataContents::Zeros { size_bytes } => usize::try_from(*size_bytes).ok()?,
        };
        if end > size_bytes {
            return None;
        }
        let overlaps_reloc = object.relocations.iter().any(|reloc| {
            let reloc_start = reloc.offset_bytes as usize;
            let reloc_end = reloc_start.saturating_add(pointer_bytes as usize);
            reloc_start < end && start < reloc_end
        });
        if overlaps_reloc {
            return None;
        }
        match &object.contents {
            DataContents::Zeros { .. } => Some(0),
            DataContents::Bytes { bytes } => {
                let mut buf = [0u8; 8];
                buf[..usize::from(width)].copy_from_slice(&bytes[start..end]);
                Some(u64::from_le_bytes(buf))
            }
        }
    }
}

/// What one run of the pass rewrote.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(super) struct Rewritten {
    pub(super) loads: usize,
}

impl Rewritten {
    pub(super) const fn any(self) -> bool {
        self.loads > 0
    }
}

enum Replacement {
    Scalar { inst: Inst, ty: Type, bits: u64 },
    Wide128 { inst: Inst, low: u64, high: u64 },
}

/// Replaces eligible loads from unit-local read-only data with constant instructions.
pub(super) fn fold(func: &mut Function, data: &ReadOnlyData<'_>, pointer_type: Type) -> Rewritten {
    if data.is_empty() {
        return Rewritten::default();
    }
    let pointer_bytes = pointer_type.bytes();
    let mut replacements = Vec::new();
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            if let Some(rep) = match_load(func, data, inst, pointer_bytes) {
                replacements.push(rep);
            }
        }
    }
    let count = replacements.len();
    for rep in replacements {
        match rep {
            Replacement::Scalar { inst, ty, bits } => {
                let old_res = func.dfg.first_result(inst);
                let new_val = {
                    let mut cursor = FuncCursor::new(func).at_inst(inst);
                    match ty {
                        types::F32 => cursor.ins().f32const(ir::immediates::Ieee32::with_bits(bits as u32)),
                        types::F64 => cursor.ins().f64const(ir::immediates::Ieee64::with_bits(bits)),
                        _ => cursor.ins().iconst(ty, bits as i64),
                    }
                };
                func.dfg.clear_results(inst);
                func.dfg.change_to_alias(old_res, new_val);
                func.layout.remove_inst(inst);
            }
            Replacement::Wide128 { inst, low, high } => {
                let old_res = func.dfg.first_result(inst);
                let new_val = {
                    let mut cursor = FuncCursor::new(func).at_inst(inst);
                    let low_val = cursor.ins().iconst(types::I64, low as i64);
                    let high_val = cursor.ins().iconst(types::I64, high as i64);
                    cursor.ins().iconcat(low_val, high_val)
                };
                func.dfg.clear_results(inst);
                func.dfg.change_to_alias(old_res, new_val);
                func.layout.remove_inst(inst);
            }
        }
    }
    Rewritten { loads: count }
}

fn match_load(func: &Function, data: &ReadOnlyData<'_>, inst: Inst, pointer_bytes: u32) -> Option<Replacement> {
    let InstructionData::Load { opcode, arg, flags, offset } = func.dfg.insts[inst] else {
        return None;
    };
    if func.dfg.mem_flags[flags].explicit_endianness() == Some(Endianness::Big) {
        return None;
    }
    let ty = func.dfg.value_type(func.dfg.first_result(inst));
    let (gv, added) = symbol_of(func, arg)?;
    let GlobalValueData::Symbol { ref name, offset: base, tls, .. } = func.global_values[gv] else {
        return None;
    };
    if tls {
        return None;
    }
    let ExternalName::User(name_ref) = *name else {
        return None;
    };
    let user_name = &func.params.user_named_funcs()[name_ref];
    if user_name.namespace != DATA_NAMESPACE {
        return None;
    }
    let at = base.bits().checked_add(added)?.checked_add(i64::from(offset))?;

    if opcode == Opcode::Load && ty == types::I128 {
        let low = data.read_bytes(user_name.index, at, 8, pointer_bytes)?;
        let high = data.read_bytes(user_name.index, at.checked_add(8)?, 8, pointer_bytes)?;
        return Some(Replacement::Wide128 { inst, low, high });
    }

    let (width, signed) = access(opcode, ty)?;
    let raw = data.read_bytes(user_name.index, at, width, pointer_bytes)?;
    let extended = extend(raw, width, signed);
    let bits = match ty {
        types::F32 | types::F64 => extended,
        _ => {
            let mask = if ty.bits() >= 64 {
                u64::MAX
            } else {
                (1u64 << ty.bits()) - 1
            };
            extended & mask
        }
    };
    Some(Replacement::Scalar { inst, ty, bits })
}

fn symbol_of(func: &Function, mut value: Value) -> Option<(GlobalValue, i64)> {
    let mut offset = 0i64;
    for _ in 0..ADDRESS_CHAIN_LIMIT {
        let ValueDef::Result(inst, 0) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
            return None;
        };
        match func.dfg.insts[inst] {
            InstructionData::UnaryGlobalValue { opcode: Opcode::SymbolValue, global_value } => {
                return Some((global_value, offset));
            }
            InstructionData::Binary { opcode: Opcode::Iadd, args: [a, b] } => {
                let (base, constant_offset) = match (constant(func, a), constant(func, b)) {
                    (_, Some(k)) => (a, k),
                    (Some(k), None) => (b, k),
                    (None, None) => return None,
                };
                value = base;
                offset = offset.checked_add(constant_offset)?;
            }
            _ => return None,
        }
    }
    None
}

fn constant(func: &Function, value: Value) -> Option<i64> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm { opcode: Opcode::Iconst, imm } => Some(imm.bits()),
        _ => None,
    }
}

fn access(opcode: Opcode, ty: Type) -> Option<(u8, bool)> {
    let scalar = matches!(ty, types::I8 | types::I16 | types::I32 | types::I64 | types::F32 | types::F64);
    if !scalar {
        return None;
    }
    let read = match opcode {
        Opcode::Load => (u8::try_from(ty.bytes()).ok()?, false),
        Opcode::Uload8 => (1, false),
        Opcode::Sload8 => (1, true),
        Opcode::Uload16 => (2, false),
        Opcode::Sload16 => (2, true),
        Opcode::Uload32 => (4, false),
        Opcode::Sload32 => (4, true),
        _ => return None,
    };
    Some(read)
}

fn extend(read: u64, width: u8, signed: bool) -> u64 {
    if width >= 8 || !signed {
        return read;
    }
    let shift = 64 - 8 * u32::from(width);
    (((read << shift) as i64) >> shift) as u64
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::unit_ir::DataRelocation;

    fn make_rodata<'a>(id: u32, object: &'a DataObject) -> ReadOnlyData<'a> {
        let mut objects = BTreeMap::new();
        objects.insert(id, object);
        ReadOnlyData { objects }
    }

    #[test]
    fn folds_scalar_and_skips_relocated_bytes() {
        let obj = DataObject {
            symbol: 0,
            writable: false,
            align_bytes: 4,
            section: None,
            used: false,
            contents: DataContents::Bytes { bytes: vec![8, 0, 0, 0, 4, 0, 0, 0, 0xfe, 0xff, 0, 0, 1, 2, 3, 4] },
            relocations: vec![DataRelocation { offset_bytes: 12, symbol: 1, addend: 0 }],
        };
        let ro = make_rodata(0, &obj);
        let text = "function u0:0() -> i32 system_v {
            gv0 = symbol u1:0
        block0:
            v0 = symbol_value.i32 gv0
            v1 = load.i32 notrap aligned v0
            v2 = load.i32 notrap aligned v0+4
            v3 = sload8.i32 notrap v0+8
            v4 = load.i32 notrap aligned v0+12
            v5 = iadd v1, v2
            v6 = iadd v5, v3
            v7 = iadd v6, v4
            return v7
        }";
        let mut func = cranelift_reader::parse_functions(text).unwrap().pop().unwrap();
        let rewritten = fold(&mut func, &ro, types::I32);
        assert_eq!(rewritten.loads, 3);
        let ir = func.display().to_string();
        assert!(ir.contains("iconst.i32 8"), "ir:\n{ir}");
        assert!(ir.contains("iconst.i32 4"), "ir:\n{ir}");
        assert!(ir.contains("iconst.i32 -2"), "ir:\n{ir}");
        assert!(ir.contains("load.i32 notrap aligned v0+12"), "relocated load must stay:\n{ir}");
    }
}
