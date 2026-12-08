//! A 128-bit vector piece and the views of it: another vector type at its start is a cast, a scalar at a multiple of
//! its own size is a lane.

use super::View;
use cranelift_codegen::cursor::FuncCursor;
use cranelift_codegen::ir::{
    Endianness, Function, InstBuilder, InstructionData, MemFlagsData, Opcode, Type, Value, ValueDef,
};

/// The bytes of a vector piece.
pub(super) const VECTOR_BYTES: i64 = 16;

/// The most `insertlane`s a chain is followed through: as many as a 128-bit vector has lanes.
const LANE_WALK: usize = 16;

/// How an access of `ty` at `at` bytes into a vector piece of type `vector` sees it: the whole piece at its start,
/// a cast for another vector type there, or a lane for a scalar at a multiple of its own size. Nothing for any other
/// access, which overlaps the piece.
pub(super) fn view_of(vector: Type, at: i64, ty: Type) -> Option<View> {
    let bytes = i64::from(ty.bytes());
    if ty.is_vector() {
        let at_start = at == 0;
        let view = if ty == vector {
            View::Whole
        } else {
            View::Cast
        };
        return at_start.then_some(view);
    }
    let aligned = at % bytes == 0;
    let lanes = ty.by(u32::try_from(VECTOR_BYTES / bytes).ok()?)?;
    let index = u8::try_from(at / bytes).ok()?;
    aligned.then_some(View::Lane { lanes, index })
}

/// The value as `ty`: itself, the value a `bitcast` made it from when that has the type, or a little-endian `bitcast`
/// of its bytes written at the cursor.
pub(super) fn cast(cursor: &mut FuncCursor<'_>, ty: Type, value: Value) -> Value {
    let value = cursor.func.dfg.resolve_aliases(value);
    if cursor.func.dfg.value_type(value) == ty {
        return value;
    }
    let origin = cast_operand(cursor.func, value).filter(|&origin| cursor.func.dfg.value_type(origin) == ty);
    if let Some(origin) = origin {
        return origin;
    }
    cursor.ins().bitcast(ty, MemFlagsData::new().with_endianness(Endianness::Little), value)
}

/// Lane `index` of a vector value: what the outermost `insertlane` of that lane in the chain that makes the value
/// wrote, or an `extractlane` written at the cursor from below the chain's writes of other lanes.
pub(super) fn read_lane(cursor: &mut FuncCursor<'_>, held: Value, index: u8) -> Value {
    let mut at = held;
    for _ in 0..LANE_WALK {
        let Some((base, lane, written)) = insertion(cursor.func, at) else {
            break;
        };
        if written == index {
            return lane;
        }
        at = base;
    }
    cursor.ins().extractlane(at, index)
}

/// The vector a chain of `insertlane`s that ends in `value` copies whole: when its outermost writes of the lanes cover
/// every lane, and each is that lane of one vector read with `extractlane`, that vector, as the value's type.
pub(super) fn copied_whole(func: &Function, value: Value) -> Option<Value> {
    let ty = func.dfg.value_type(value);
    let mut covered: u32 = 0;
    let mut source: Option<(Value, Value)> = None;
    let mut at = value;
    for _ in 0..LANE_WALK {
        let (base, lane, index) = insertion(func, at)?;
        let bit = 1u32 << index;
        let outermost = covered & bit == 0;
        if outermost {
            let (from, from_index) = extraction(func, lane)?;
            let origin = uncast(func, from);
            let same_lane = from_index == index && func.dfg.value_type(from) == ty;
            let same_source = source.is_none_or(|(known, _)| known == origin);
            let copies = same_lane && same_source;
            if !copies {
                return None;
            }
            source = Some((origin, from));
            covered |= bit;
        }
        let whole = covered.count_ones() == ty.lane_count();
        if whole {
            return source.map(|(_, from)| from);
        }
        at = base;
    }
    None
}

/// The operand of the `bitcast` that makes the value, when one that keeps the little-endian order of the bytes does.
pub(super) fn cast_operand(func: &Function, value: Value) -> Option<Value> {
    let ValueDef::Result(inst, _) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    let InstructionData::LoadNoOffset { opcode: Opcode::Bitcast, arg, .. } = func.dfg.insts[inst] else {
        return None;
    };
    let little_endian = func.dfg.insts[inst]
        .memflags_data(&func.dfg)
        .is_none_or(|flags| flags.explicit_endianness() != Some(Endianness::Big));
    little_endian.then(|| func.dfg.resolve_aliases(arg))
}

/// The value under any `bitcast`s.
pub(super) fn uncast(func: &Function, value: Value) -> Value {
    let mut value = func.dfg.resolve_aliases(value);
    while let Some(operand) = cast_operand(func, value) {
        value = operand;
    }
    value
}

/// The vector, lane value and lane of the `insertlane` that makes the value, when one does.
pub(super) fn insertion(func: &Function, value: Value) -> Option<(Value, Value, u8)> {
    let ValueDef::Result(inst, _) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    let InstructionData::TernaryImm8 { opcode: Opcode::Insertlane, args: [base, lane], imm } = func.dfg.insts[inst]
    else {
        return None;
    };
    Some((func.dfg.resolve_aliases(base), func.dfg.resolve_aliases(lane), imm))
}

/// The vector and lane of the `extractlane` that makes the value, when one does.
pub(super) fn extraction(func: &Function, value: Value) -> Option<(Value, u8)> {
    let ValueDef::Result(inst, _) = func.dfg.value_def(func.dfg.resolve_aliases(value)) else {
        return None;
    };
    let InstructionData::BinaryImm8 { opcode: Opcode::Extractlane, arg, imm } = func.dfg.insts[inst] else {
        return None;
    };
    Some((func.dfg.resolve_aliases(arg), imm))
}
