//! Blocks nothing branches to, unwrapped: the `block` and its `end` go and what was inside stays where it was.
//!
//! Such a block only falls through, so its contents run the same without it. The lowering leaves many (an empty
//! wrapper whose label no edge needed), and a splice adds some. Each costs its two or three bytes and no fuel.
//!
//! A branch that crosses an unwrapped block names its target one level nearer. Only `block` is unwrapped: a `loop`, an
//! `if` and the function's own frame stay. A body with an operator whose label this pass does not renumber
//! (exception handling, the reference branches) is written as it came; a `name` section that names labels, or any
//! debug information, keeps the whole module as it came, and so does a module that fails validation after the
//! rewrite.

use crate::Refusal;
use crate::body::{ControlKind, Template};
use crate::leb;
use crate::sections;
use std::ops::Range;
use wasmparser::BinaryReader;
use wasmparser::FunctionBody;
use wasmparser::Operator;
use wasmparser::Validator;
use wasmparser::WasmFeatures;

/// The `name` subsection that names labels by their place in a function.
const LABEL_NAMES: u8 = 3;

/// The module with every block nothing branches to unwrapped, or `None` when it has none.
pub fn unwrapped(module: &[u8]) -> Result<Option<Vec<u8>>, Refusal> {
    let mut written = Vec::new();
    let mut removed = 0;
    for section in sections::sections(module)? {
        let payload = match section.id {
            sections::CUSTOM => {
                no_label_names(section.payload)?;
                section.payload.to_vec()
            }
            sections::CODE => {
                let (code, blocks) = code(section.payload)?;
                removed += blocks;
                code
            }
            _ => section.payload.to_vec(),
        };
        written.push((section.id, payload));
    }
    if removed == 0 {
        return Ok(None);
    }

    let rewritten = sections::write_module(&written);
    Validator::new_with_features(WasmFeatures::default())
        .validate_all(&rewritten)
        .map_err(|error| Refusal::unsupported(format!("unwrapped module failed validation: {error}")))?;
    Ok(Some(rewritten))
}

/// Refuses debug information and a `name` section that names labels: both count what this pass removes.
pub(crate) fn no_label_names(payload: &[u8]) -> Result<(), Refusal> {
    let (name, contents) = sections::custom(payload)?;
    if name.starts_with(b".debug") {
        return Err(Refusal::DebugInformation);
    }
    if name != b"name" {
        return Ok(());
    }
    let names_labels =
        sections::names(contents)?.iter().any(|names| matches!(names, sections::Names::PerFunction(LABEL_NAMES, _)));
    match names_labels {
        true => Err(Refusal::unsupported("a name section that names labels")),
        false => Ok(()),
    }
}

/// The code section with each body's unwrapped blocks gone, and how many went.
fn code(payload: &[u8]) -> Result<(Vec<u8>, usize), Refusal> {
    let mut at = 0;
    let total = leb::read_index(payload, &mut at)?;
    let mut out = Vec::new();
    leb::write_unsigned(&mut out, u64::from(total));
    let mut removed = 0;
    let mut written = Vec::new();
    for _ in 0..total {
        let size = leb::read_index(payload, &mut at)? as usize;
        let body = payload.get(at..at + size).ok_or_else(|| Refusal::unsupported("a body runs past its section"))?;
        at += size;
        written.clear();
        removed += function_body(body, &mut written)?;
        leb::write_sized(&mut out, &written);
    }
    if at != payload.len() {
        return Err(Refusal::unsupported("bytes after the code section's bodies"));
    }
    Ok((out, removed))
}

/// Folds constant `i32` comparisons and constant-condition `if` blocks (`i32.const 0/k; if ...`) in one single
/// linear pass over a function body. A live arm is replaced with `block <same blocktype> ... end` so all branch
/// depths inside it stay valid without renumbering, and `write_unwrapped` / `function_body` immediately unwraps the
/// `block` when nothing branches to it.
pub(crate) fn fold_const_ifs(body: &[u8]) -> Result<(Option<Vec<u8>>, usize), Refusal> {
    let reader = FunctionBody::new(BinaryReader::new(body, 0));
    let mut operators = reader.get_operators_reader()?;
    let code_start = position(operators.original_position())?;

    let mut ops: Vec<(usize, usize, FoldOp)> = Vec::new();
    let mut has_candidate = false;
    let mut const_run = 0u8;
    while !operators.eof() {
        let (op, start_u64) = operators.read_with_offset()?;
        let start = position(start_u64)?;
        let end = position(operators.original_position())?;
        let kind = match op {
            Operator::I32Const { value } => {
                const_run = const_run.saturating_add(1);
                FoldOp::I32Const(value)
            }
            Operator::I32Eqz => {
                if const_run >= 1 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Eqz
            }
            Operator::I32Eq => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::Eq)
            }
            Operator::I32Ne => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::Ne)
            }
            Operator::I32LtS => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::LtS)
            }
            Operator::I32LtU => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::LtU)
            }
            Operator::I32GtS => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::GtS)
            }
            Operator::I32GtU => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::GtU)
            }
            Operator::I32LeS => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::LeS)
            }
            Operator::I32LeU => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::LeU)
            }
            Operator::I32GeS => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::GeS)
            }
            Operator::I32GeU => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::GeU)
            }
            Operator::I32And => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::And)
            }
            Operator::I32Or => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::Or)
            }
            Operator::I32Xor => {
                if const_run >= 2 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::I32Cmp(CmpKind::Xor)
            }
            Operator::Block { .. } => {
                const_run = 0;
                FoldOp::Block
            }
            Operator::Loop { .. } => {
                const_run = 0;
                FoldOp::Loop
            }
            Operator::If { .. } => {
                if const_run >= 1 {
                    has_candidate = true;
                }
                const_run = 0;
                FoldOp::If
            }
            Operator::Else => {
                const_run = 0;
                FoldOp::Else
            }
            Operator::End => {
                const_run = 0;
                FoldOp::End
            }
            Operator::Try { .. } | Operator::TryTable { .. } | Operator::Delegate { .. } => {
                return Ok((None, 0));
            }
            _ => {
                const_run = 0;
                FoldOp::Other
            }
        };
        ops.push((start, end, kind));
    }

    if !has_candidate {
        return Ok((None, 0));
    }

    // Match every If with its optional Else index and End index.
    let mut stack: Vec<(usize, bool, Option<usize>)> = Vec::new();
    let mut if_match: Vec<Option<(Option<usize>, usize)>> = vec![None; ops.len()];
    for (idx, &(_, _, kind)) in ops.iter().enumerate() {
        match kind {
            FoldOp::Block | FoldOp::Loop => stack.push((idx, false, None)),
            FoldOp::If => stack.push((idx, true, None)),
            FoldOp::Else => {
                if let Some(top) = stack.last_mut() {
                    top.2 = Some(idx);
                }
            }
            FoldOp::End => {
                if let Some((open_idx, is_if, else_idx)) = stack.pop()
                    && is_if
                {
                    if_match[open_idx] = Some((else_idx, idx));
                }
            }
            _ => {}
        }
    }

    let mut out = Vec::with_capacity(body.len());
    out.extend_from_slice(&body[..code_start]);
    let mut pending_consts: Vec<(usize, i32)> = Vec::new();
    // When a folded `cond != 0` `if` had an `else`, reaching `else_idx` jumps straight to `end_idx` (emitting `end`).
    let mut skip_else_to_end: Vec<(usize, usize)> = Vec::new();
    let mut folded = 0usize;
    let mut i = 0usize;
    while i < ops.len() {
        if let Some(&(else_idx, end_idx)) = skip_else_to_end.last()
            && i == else_idx
        {
            skip_else_to_end.pop();
            pending_consts.clear();
            out.push(0x0b);
            i = end_idx + 1;
            continue;
        }

        let (start, end, kind) = ops[i];
        match kind {
            FoldOp::I32Const(val) => {
                let pos = out.len();
                out.extend_from_slice(&body[start..end]);
                pending_consts.push((pos, val));
                i += 1;
            }
            FoldOp::I32Eqz => {
                if let Some((pos, a)) = pending_consts.pop() {
                    let res = i32::from(a == 0);
                    out.truncate(pos);
                    out.push(0x41);
                    leb::write_signed(&mut out, i64::from(res));
                    pending_consts.push((pos, res));
                    folded += 1;
                } else {
                    pending_consts.clear();
                    out.extend_from_slice(&body[start..end]);
                }
                i += 1;
            }
            FoldOp::I32Cmp(cmp) => {
                if pending_consts.len() >= 2 {
                    let (_, b) = pending_consts.pop().expect("len >= 2");
                    let (pos, a) = pending_consts.pop().expect("len >= 1");
                    let res = cmp.eval(a, b);
                    out.truncate(pos);
                    out.push(0x41);
                    leb::write_signed(&mut out, i64::from(res));
                    pending_consts.push((pos, res));
                    folded += 1;
                } else {
                    pending_consts.clear();
                    out.extend_from_slice(&body[start..end]);
                }
                i += 1;
            }
            FoldOp::If => {
                if let Some((pos, cond)) = pending_consts.pop()
                    && let Some((else_idx, end_idx)) = if_match[i]
                {
                    let blocktype_bytes = &body[start + 1..end];
                    if cond == 0 && else_idx.is_none() && blocktype_bytes != [0x40] {
                        pending_consts.clear();
                        out.extend_from_slice(&body[start..end]);
                        i += 1;
                        continue;
                    }
                    out.truncate(pos);
                    pending_consts.clear();
                    if cond != 0 {
                        out.push(0x02);
                        out.extend_from_slice(blocktype_bytes);
                        if let Some(e) = else_idx {
                            skip_else_to_end.push((e, end_idx));
                        }
                        folded += 1;
                        i += 1;
                    } else if let Some(e) = else_idx {
                        out.push(0x02);
                        out.extend_from_slice(blocktype_bytes);
                        folded += 1;
                        i = e + 1;
                    } else {
                        folded += 1;
                        i = end_idx + 1;
                    }
                } else {
                    pending_consts.clear();
                    out.extend_from_slice(&body[start..end]);
                    i += 1;
                }
            }
            _ => {
                pending_consts.clear();
                out.extend_from_slice(&body[start..end]);
                i += 1;
            }
        }
    }

    if folded == 0 {
        return Ok((None, 0));
    }
    Ok((Some(out), folded))
}

#[derive(Clone, Copy)]
enum FoldOp {
    I32Const(i32),
    I32Eqz,
    I32Cmp(CmpKind),
    Block,
    Loop,
    If,
    Else,
    End,
    Other,
}

#[derive(Clone, Copy)]
enum CmpKind {
    Eq,
    Ne,
    LtS,
    LtU,
    GtS,
    GtU,
    LeS,
    LeU,
    GeS,
    GeU,
    And,
    Or,
    Xor,
}

impl CmpKind {
    fn eval(self, a: i32, b: i32) -> i32 {
        match self {
            Self::Eq => i32::from(a == b),
            Self::Ne => i32::from(a != b),
            Self::LtS => i32::from(a < b),
            Self::LtU => i32::from(a.cast_unsigned() < b.cast_unsigned()),
            Self::GtS => i32::from(a > b),
            Self::GtU => i32::from(a.cast_unsigned() > b.cast_unsigned()),
            Self::LeS => i32::from(a <= b),
            Self::LeU => i32::from(a.cast_unsigned() <= b.cast_unsigned()),
            Self::GeS => i32::from(a >= b),
            Self::GeU => i32::from(a.cast_unsigned() >= b.cast_unsigned()),
            Self::And => a & b,
            Self::Or => a | b,
            Self::Xor => a ^ b,
        }
    }
}

/// What opened a frame of the control stack.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Opener {
    Function,
    Block,
    Loop,
    If,
}

/// One operator of a body: where its bytes are, and what it does to the control stack.
enum Step {
    Open(Opener),
    /// `else`: the `if`'s frame goes on.
    Else,
    End,
    /// `br`, `br_if` (the operator's own byte) or `br_table`, with where the depths it names are in the body's list
    /// of depths.
    Branch(u8, Range<usize>, BranchKind),
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BranchKind {
    /// `br` or `br_if`: one depth.
    Single,
    /// `br_table`: every depth but the last, then the default.
    Table,
}

/// Writes one body with its unwrapped blocks gone and returns how many went. A body with an operator whose label
/// this pass does not renumber is written as it came.
fn function_body(body: &[u8], out: &mut Vec<u8>) -> Result<usize, Refusal> {
    const BR: u8 = 0x0c;
    const BR_IF: u8 = 0x0d;
    const BR_TABLE: u8 = 0x0e;

    let reader = FunctionBody::new(BinaryReader::new(body, 0));
    let mut operators = reader.get_operators_reader()?;
    let start = position(operators.original_position())?;
    let mut steps = Vec::new();
    // Every depth the body's branches name, in order; a branch step holds its range.
    let mut depths = Vec::new();
    while !operators.eof() {
        let (operator, offset) = operators.read_with_offset()?;
        let step = match operator {
            Operator::Block { .. } => Step::Open(Opener::Block),
            Operator::Loop { .. } => Step::Open(Opener::Loop),
            Operator::If { .. } => Step::Open(Opener::If),
            Operator::Else => Step::Else,
            Operator::End => Step::End,
            Operator::Br { relative_depth } => {
                depths.push(relative_depth);
                Step::Branch(BR, depths.len() - 1..depths.len(), BranchKind::Single)
            }
            Operator::BrIf { relative_depth } => {
                depths.push(relative_depth);
                Step::Branch(BR_IF, depths.len() - 1..depths.len(), BranchKind::Single)
            }
            Operator::BrTable { targets } => {
                let first = depths.len();
                for depth in targets.targets() {
                    depths.push(depth?);
                }
                depths.push(targets.default());
                Step::Branch(BR_TABLE, first..depths.len(), BranchKind::Table)
            }
            Operator::Try { .. }
            | Operator::TryTable { .. }
            | Operator::Delegate { .. }
            | Operator::Rethrow { .. }
            | Operator::BrOnNull { .. }
            | Operator::BrOnNonNull { .. }
            | Operator::BrOnCast { .. }
            | Operator::BrOnCastFail { .. } => {
                out.extend_from_slice(body);
                return Ok(0);
            }
            _ => Step::Other,
        };
        steps.push((position(offset)?, step));
    }

    let unwrapped = untargeted_blocks(&steps, &depths)?;
    let removed = unwrapped.iter().filter(|&&gone| gone).count() / 2;
    if removed == 0 {
        out.extend_from_slice(body);
        return Ok(0);
    }

    out.extend_from_slice(&body[..start]);
    // Each frame open at a step: whether its block is unwrapped.
    let mut frames = vec![false];
    for (index, (offset, step)) in steps.iter().enumerate() {
        let end = steps.get(index + 1).map_or(body.len(), |(next, _)| *next);
        let bytes = &body[*offset..end];
        match step {
            Step::Open(_) => frames.push(unwrapped[index]),
            Step::End => {
                frames.pop();
            }
            Step::Branch(opcode, named, kind) => {
                out.push(*opcode);
                if *kind == BranchKind::Table {
                    leb::write_unsigned(out, (named.len() - 1) as u64);
                }
                for &depth in &depths[named.clone()] {
                    leb::write_unsigned(out, u64::from(nearer(&frames, depth)));
                }
                continue;
            }
            Step::Else | Step::Other => {}
        }
        if !unwrapped[index] {
            out.extend_from_slice(bytes);
        }
    }
    Ok(removed)
}

/// Writes a carried body with each block nothing branches to unwrapped, the bytes [`function_body`] writes for the
/// same body read from the written module, and returns how many went. The walk that made the template recorded its
/// control instructions and which blocks go (`Template::control`), so the body is not read again.
pub(crate) fn write_unwrapped(template: &Template, renumbered: &[u32], out: &mut Vec<u8>) -> usize {
    const BR_TABLE: u8 = 0x0e;

    let mut cursor = Cursor { template, renumbered, from: 0, cut: 0 };
    // Each frame open: whether its block is unwrapped.
    let mut frames = vec![false];
    let mut removed = 0;
    for control in &template.control {
        cursor.write_to(control.from, out);
        match &control.kind {
            ControlKind::Block | ControlKind::Frame => frames.push(control.gone),
            ControlKind::End => {
                frames.pop();
            }
            ControlKind::Else => {}
            ControlKind::Branch(opcode, depth) => {
                out.push(*opcode);
                leb::write_unsigned(out, u64::from(nearer(&frames, *depth)));
                cursor.skip_to(control.to);
                continue;
            }
            ControlKind::Table(depths) => {
                out.push(BR_TABLE);
                leb::write_unsigned(out, (depths.len() - 1) as u64);
                for depth in depths {
                    leb::write_unsigned(out, u64::from(nearer(&frames, *depth)));
                }
                cursor.skip_to(control.to);
                continue;
            }
        }
        match control.gone {
            true => {
                removed += usize::from(matches!(control.kind, ControlKind::End));
                cursor.skip_to(control.to);
            }
            false => cursor.write_to(control.to, out),
        }
    }
    cursor.write_to(template.bytes.len(), out);
    removed
}

/// Where a template is written up to, and the next of its function indices.
struct Cursor<'t> {
    template: &'t Template,
    renumbered: &'t [u32],
    from: usize,
    cut: usize,
}

impl Cursor<'_> {
    /// Writes the template's bytes from where the cursor stands to `to`, each function index in its place.
    fn write_to(&mut self, to: usize, out: &mut Vec<u8>) {
        while let Some(cut) = self.template.cuts.get(self.cut) {
            if cut.at > to {
                break;
            }
            out.extend_from_slice(&self.template.bytes[self.from..cut.at]);
            leb::write_unsigned(out, u64::from(self.renumbered[cut.function as usize]));
            self.from = cut.at;
            self.cut += 1;
        }
        out.extend_from_slice(&self.template.bytes[self.from..to]);
        self.from = to;
    }

    /// Moves the cursor to `to` without writing: the bytes up to it go (no function index is among them).
    fn skip_to(&mut self, to: usize) {
        self.from = to;
    }
}

/// A reader's offset into the body as an index of its bytes.
fn position(offset: u64) -> Result<usize, Refusal> {
    usize::try_from(offset).map_err(|_| Refusal::unsupported("an offset past the address space"))
}

/// For each step, whether it is the `block` or the `end` of a block nothing branches to.
fn untargeted_blocks(steps: &[(usize, Step)], depths: &[u32]) -> Result<Vec<bool>, Refusal> {
    let mut unwrapped = vec![false; steps.len()];
    // Each open frame: what opened it, the step that did, and whether a branch names it.
    let mut frames: Vec<(Opener, usize, bool)> = vec![(Opener::Function, 0, true)];
    for (index, (_, step)) in steps.iter().enumerate() {
        match step {
            Step::Open(opener) => frames.push((*opener, index, false)),
            Step::Branch(_, named, _) => {
                for &depth in &depths[named.clone()] {
                    let place = frames
                        .len()
                        .checked_sub(1 + depth as usize)
                        .ok_or_else(|| Refusal::unsupported("a branch past the function's frame"))?;
                    frames[place].2 = true;
                }
            }
            Step::End => {
                let (opener, opened, targeted) =
                    frames.pop().ok_or_else(|| Refusal::unsupported("an end with no frame open"))?;
                let only_falls_through = opener == Opener::Block && !targeted;
                if only_falls_through {
                    unwrapped[opened] = true;
                    unwrapped[index] = true;
                }
            }
            Step::Else | Step::Other => {}
        }
    }
    Ok(unwrapped)
}

/// A branch's depth once the unwrapped blocks it crosses are gone. Its target is never one of them.
fn nearer(frames: &[bool], depth: u32) -> u32 {
    let crossed = &frames[frames.len() - depth as usize..];
    let gone = crossed.iter().filter(|&&unwrapped| unwrapped).count() as u32;
    depth - gone
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sized(content: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        leb::write_sized(&mut out, content);
        out
    }

    /// A module of one exported function of type `() -> ()` (or `() -> i32` when `returns`) with `body` (locals
    /// included).
    fn module(body: &[u8], returns: bool) -> Vec<u8> {
        let types = match returns {
            true => vec![0x01, 0x60, 0x00, 0x01, 0x7f],
            false => vec![0x01, 0x60, 0x00, 0x00],
        };
        sections::write_module(&[
            (1, types),
            (3, vec![0x01, 0x00]),
            (7, [vec![0x01], sized(b"f"), vec![0x00, 0x00]].concat()),
            (10, [vec![0x01], sized(body)].concat()),
        ])
    }

    fn body_of(module: &[u8]) -> Vec<u8> {
        let code = sections::sections(module).unwrap().into_iter().find(|section| section.id == sections::CODE);
        let payload = code.unwrap().payload;
        let mut at = 1;
        let size = leb::read_index(payload, &mut at).unwrap() as usize;
        payload[at..at + size].to_vec()
    }

    /// Catches a branch left naming its old depth after a block it crosses is unwrapped: it would leave a
    /// different block, or the function.
    #[test]
    fn a_branch_across_an_unwrapped_block_names_its_target_one_level_nearer() {
        // block; block; br 1; end; end; end
        let before = module(&[0x00, 0x02, 0x40, 0x02, 0x40, 0x0c, 0x01, 0x0b, 0x0b, 0x0b], false);

        let after = unwrapped(&before).unwrap().expect("the inner block is unwrapped");

        // block; br 0; end; end
        assert_eq!(body_of(&after), [0x00, 0x02, 0x40, 0x0c, 0x00, 0x0b, 0x0b]);
    }

    /// Catches a `br_table` whose depths are not all renumbered, or whose count is lost.
    #[test]
    fn every_depth_of_a_table_is_renumbered() {
        // block; block; block; i32.const 0; br_table [0, 2] 2; end; end; end; end
        let before = module(
            &[
                0x00, 0x02, 0x40, 0x02, 0x40, 0x02, 0x40, 0x41, 0x00, 0x0e, 0x02, 0x00, 0x02, 0x02, 0x0b, 0x0b, 0x0b,
                0x0b,
            ],
            false,
        );

        let after = unwrapped(&before).unwrap().expect("the middle block is unwrapped");

        // block; block; i32.const 0; br_table [0, 1] 1; end; end; end
        assert_eq!(
            body_of(&after),
            [0x00, 0x02, 0x40, 0x02, 0x40, 0x41, 0x00, 0x0e, 0x02, 0x00, 0x01, 0x01, 0x0b, 0x0b, 0x0b]
        );
    }

    /// Catches a block with a result unwrapped wrongly: its value must stay on the stack for what follows.
    #[test]
    fn a_block_with_a_result_leaves_its_value_where_it_was() {
        // block (result i32); i32.const 7; end; end
        let before = module(&[0x00, 0x02, 0x7f, 0x41, 0x07, 0x0b, 0x0b], true);

        let after = unwrapped(&before).unwrap().expect("the block is unwrapped");

        assert_eq!(body_of(&after), [0x00, 0x41, 0x07, 0x0b]);
    }

    /// The unsound neighbours: a block a branch names, a loop nothing branches to, and an `if`, all stay.
    #[test]
    fn a_named_block_a_loop_and_an_if_stay() {
        // block; br 0; end; loop; end; i32.const 1; if; end; end
        let before =
            module(&[0x00, 0x02, 0x40, 0x0c, 0x00, 0x0b, 0x03, 0x40, 0x0b, 0x41, 0x01, 0x04, 0x40, 0x0b, 0x0b], false);

        assert!(unwrapped(&before).unwrap().is_none());
    }

    /// Catches label names left counting blocks that are gone.
    #[test]
    fn a_name_section_that_names_labels_keeps_the_module() {
        let labels = [sized(b"name"), vec![LABEL_NAMES], sized(&[0x00])].concat();
        let mut parts = sections::sections(&module(&[0x00, 0x02, 0x40, 0x0b, 0x0b], false))
            .unwrap()
            .iter()
            .map(|section| (section.id, section.payload.to_vec()))
            .collect::<Vec<_>>();
        parts.push((sections::CUSTOM, labels));

        assert!(unwrapped(&sections::write_module(&parts)).is_err());
    }

    #[test]
    fn fold_const_ifs_collapses_nested_and_compared_branches() {
        // i32.const 8; i32.const 8; i32.eq; if (result i32) { i32.const 0; if { nop } end; i32.const 7 } else { i32.const 9 } end; end
        let body = [
            0x00, // 0 locals
            0x41, 0x08, // i32.const 8
            0x41, 0x08, // i32.const 8
            0x46, // i32.eq
            0x04, 0x7f, // if (result i32)
            0x41, 0x00, // i32.const 0
            0x04, 0x40, // if (empty)
            0x01, // nop
            0x0b, // end inner if
            0x41, 0x07, // i32.const 7
            0x05, // else
            0x41, 0x09, // i32.const 9
            0x0b, // end outer if
            0x0b, // end func
        ];
        let (folded, count) = fold_const_ifs(&body).unwrap();
        assert_eq!(count, 3);
        let folded = folded.expect("folded body");
        let after = unwrapped(&module(&folded, true)).unwrap().expect("block unwrapped");
        assert_eq!(body_of(&after), [0x00, 0x41, 0x07, 0x0b]);
    }
}
