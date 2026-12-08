//! The pieces of a slot: the byte ranges that each become one variable.
//!
//! A slot the function reads and writes only as scalars is cut where its fields are. Each run of accesses that
//! overlap one another is one piece, as wide as the widest of them, which must contain the others; an access that
//! only moves bytes (a struct copied in chunks, a `memcpy`) says nothing about fields, so it cuts no piece, and the
//! bytes it moves that no field access touches become integer pieces of their own so that they still move.
//!
//! A word that arrives whole from memory and whose fields are only written is one piece, not its fields
//! ([`widen_words`]): which cutting is cheaper is the only question here, since `bits.rs` reads and writes any
//! cutting correctly.
//!
//! A slot with a 128-bit vector access keeps the stricter rule it had before fields were split: the vector's 16
//! bytes are one piece, and anything else inside them must be a view of it (`vector.rs`).

use super::Parts;
use super::vector::{VECTOR_BYTES, view_of};
use cranelift_codegen::ir::{Type, types};
use std::collections::{BTreeMap, BTreeSet};

/// The most pieces a slot is cut into: beyond this the block parameters cost more than the frame.
const PIECES: usize = 32;

/// The bytes of a word: the widest integer a piece can be.
const WORD_BYTES: i64 = 8;

/// The pieces of one slot: the type held at each offset. No two overlap.
pub(super) type Pieces = BTreeMap<i64, Type>;

/// What the function does with one slot.
#[derive(Default)]
pub(super) struct Uses {
    /// The offset and type of each access that reads or writes a field, in layout order.
    pub(super) fields: Vec<(i64, Type)>,
    /// The offset and type of each access that only moves bytes, in layout order.
    pub(super) moves: Vec<(i64, Type)>,
    /// The offset and byte count of each bulk copy to or from the slot.
    pub(super) bulk: Vec<(i64, i64)>,
    /// The bytes each load from the slot reads, a field's or a move's, as a range; and the like ranges of every
    /// slot these bytes are copied from or on to by a chunk or a bulk copy.
    pub(super) loads: BTreeSet<(i64, i64)>,
    /// The bytes that come into the slot from memory as they are, as a range: what a chunk loaded from outside the
    /// frame or from a slot that stays in memory, or a bulk copy from either, writes; and the like ranges of every
    /// slot these bytes are copied from or on to.
    pub(super) arrivals: BTreeSet<(i64, i64)>,
}

/// Cuts a slot into pieces, or nothing when its accesses overlap in a way the pass does not rewrite. Of `parts`,
/// `split` says whether fields that overlap may share a piece (without it they keep the slot), and `words` whether
/// a word that only moves whole is one piece.
pub(super) fn pieces(uses: &Uses, parts: Parts) -> Option<Pieces> {
    cut(uses, parts).ok()
}

/// Why a slot whose address stays inside the function is not cut into pieces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in super::super) enum Uncut {
    /// A 128-bit vector access in a slot that is also copied in bulk.
    VectorCopied,
    /// A 128-bit vector access beside an access that overlaps it and is no view of it.
    VectorView,
    /// Two fields that overlap with neither inside the other.
    Straddle,
    /// Fields that overlap, with the split-fields part off.
    SplitOff,
    /// A bulk copy that starts or ends inside a field.
    CopyCutsField,
    /// More than [`PIECES`] pieces.
    ManyPieces,
}

/// As [`pieces`], saying why when the slot is not cut.
pub(super) fn cut(uses: &Uses, parts: Parts) -> Result<Pieces, Uncut> {
    let wide = |&(_, ty): &(i64, Type)| ty.is_vector();
    let vector = uses.fields.iter().chain(&uses.moves).any(wide);
    let pieces = if vector {
        vector_pieces(uses)?
    } else {
        scalar_pieces(uses, parts)?
    };
    if pieces.len() > PIECES {
        return Err(Uncut::ManyPieces);
    }
    Ok(pieces)
}

/// The pieces of a slot with a vector access: each vector's 16 bytes, and every other access as a piece of its own
/// unless it lies in a vector as a view of it. Every access counts as a field, and a bulk copy keeps the slot.
fn vector_pieces(uses: &Uses) -> Result<Pieces, Uncut> {
    if !uses.bulk.is_empty() {
        return Err(Uncut::VectorCopied);
    }
    let mut all: Vec<(i64, Type)> = uses.fields.iter().chain(&uses.moves).copied().collect();
    // Layout order is lost by the split into fields and moves; offset order is as good a rule and is fixed.
    all.sort_by_key(|&(offset, ty)| (offset, ty.bits()));
    let mut vectors = Pieces::new();
    for &(offset, ty) in &all {
        if ty.is_vector() {
            vectors.entry(offset).or_insert(ty);
        }
    }
    let mut pieces = vectors.clone();
    for &(offset, ty) in &all {
        let within = vectors.range(..=offset).next_back().filter(|&(&start, _)| offset < start + VECTOR_BYTES);
        match within {
            Some((&start, &vector)) => {
                view_of(vector, offset - start, ty).ok_or(Uncut::VectorView)?;
            }
            None => {
                let known = pieces.insert(offset, ty);
                let same_type = known.is_none_or(|known| known == ty);
                if !same_type {
                    return Err(Uncut::VectorView);
                }
            }
        }
    }
    let mut end = 0;
    for (&offset, ty) in &pieces {
        if offset < end {
            return Err(Uncut::VectorView);
        }
        end = offset + i64::from(ty.bytes());
    }
    Ok(pieces)
}

/// The pieces of a slot accessed only as scalars.
fn scalar_pieces(uses: &Uses, parts: Parts) -> Result<Pieces, Uncut> {
    // Widest first among the accesses that start at one offset, so the first of a run is its whole extent.
    let mut fields = uses.fields.clone();
    fields.sort_by_key(|&(offset, ty)| (offset, std::cmp::Reverse(ty.bytes())));
    let mut pieces = Pieces::new();
    let mut start = 0;
    let mut end = i64::MIN;
    for (offset, ty) in fields {
        let access_end = offset + i64::from(ty.bytes());
        if offset >= end {
            start = offset;
            end = access_end;
            pieces.insert(start, ty);
            continue;
        }
        if access_end > end {
            return Err(Uncut::Straddle);
        }
        // Another view of the piece: a narrower field inside it, or another type at its width. It is held as an
        // integer, which every view can be cut from.
        let same = offset == start && pieces[&start] == ty;
        if same {
            continue;
        }
        if !parts.split {
            return Err(Uncut::SplitOff);
        }
        pieces.insert(start, pieces[&start].as_int());
    }

    // A field written into a word is a write of part of a piece, which only split fields rewrite.
    let widens = parts.words && parts.split;
    if widens {
        widen_words(&mut pieces, uses);
    }

    // A bulk copy moves whole pieces: one that starts or ends inside a field keeps the slot.
    for &(offset, bytes) in &uses.bulk {
        for edge in [offset, offset + bytes] {
            let before = pieces.range(..edge).next_back();
            let cuts = before.is_some_and(|(&at, ty)| edge < at + i64::from(ty.bytes()));
            if cuts {
                return Err(Uncut::CopyCutsField);
            }
        }
    }

    // The bytes that are moved and that no field covers: integer pieces, cut wherever a move starts or ends.
    let moved = uses.moves.iter().map(|&(offset, ty)| (offset, i64::from(ty.bytes()))).chain(uses.bulk.iter().copied());
    let mut ranges: Vec<(i64, i64)> = moved.map(|(offset, bytes)| (offset, offset + bytes)).collect();
    ranges.sort_unstable();
    let edges: BTreeSet<i64> = ranges.iter().flat_map(|&(from, to)| [from, to]).collect();
    let mut fillers = Vec::new();
    let mut done = i64::MIN;
    for (from, to) in ranges {
        let mut at = from.max(done);
        while at < to {
            let field = pieces.range(..=at).next_back().filter(|&(&start, ty)| at < start + i64::from(ty.bytes()));
            if let Some((&start, ty)) = field {
                at = start + i64::from(ty.bytes());
                continue;
            }
            let next_field = pieces.range(at..).next().map_or(to, |(&start, _)| start);
            let next_edge = edges.range(at + 1..).next().copied().unwrap_or(to);
            let stop = to.min(next_field).min(next_edge);
            while at < stop {
                let bytes = filler_bytes(at, stop - at);
                fillers.push((at, int_of(bytes)));
                at += bytes;
            }
        }
        done = done.max(to);
    }
    pieces.extend(fillers);
    Ok(pieces)
}

/// Makes one integer piece of each word that arrives whole from memory and that nothing narrower is loaded from.
///
/// A word is the eight bytes of a chunk some access moves, or eight bytes at a multiple of eight inside a bulk copy.
/// On some path it comes from memory as it is ([`Uses::arrivals`]), and its fields are only written, here and in
/// every slot its bytes are copied to or from ([`Uses::loads`]), so no instruction needs one of them as a value: as
/// one piece the word is loaded, carried and stored as the one value it is, where field pieces would be cut out of
/// the chunk that comes in and stored one by one wherever the word goes. The price is on the other paths: a field
/// written into the word is an insert. A word that never arrives whole keeps its fields, since joining them only
/// to store the word costs more than storing each. A word that an access or a bulk copy overlaps without lying
/// inside it or covering it stays as it is cut, so no bulk copy ends inside the new piece.
fn widen_words(pieces: &mut Pieces, uses: &Uses) {
    let span = |&(offset, ty): &(i64, Type)| (offset, offset + i64::from(ty.bytes()));
    let accesses: Vec<(i64, i64)> = uses.fields.iter().chain(&uses.moves).map(span).collect();
    let copies: Vec<(i64, i64)> = uses.bulk.iter().map(|&(offset, bytes)| (offset, offset + bytes)).collect();

    let chunks = uses.moves.iter().map(span).filter(|&(from, to)| to - from == WORD_BYTES).map(|(from, _)| from);
    let aligned = |offset: &i64| offset % WORD_BYTES == 0;
    let copied = copies.iter().flat_map(|&(from, to)| (from..=to - WORD_BYTES).filter(aligned));
    let words: BTreeSet<i64> = chunks.chain(copied).collect();

    for word in words {
        let end = word + WORD_BYTES;
        let overlapping = |&&(from, to): &&(i64, i64)| from < end && to > word;
        let accesses_inside = accesses.iter().filter(overlapping).all(|&(from, to)| from >= word && to <= end);
        let copies_cover = copies.iter().filter(overlapping).all(|&(from, to)| from <= word && to >= end);
        let loads_whole = uses.loads.iter().filter(overlapping).all(|&(from, to)| from == word && to == end);
        let arrives = uses.arrivals.iter().any(|&(from, to)| from <= word && to >= end);
        let moves_whole = arrives && accesses_inside && copies_cover && loads_whole;
        if !moves_whole {
            continue;
        }

        // Every field that overlaps the word lies inside it, so its pieces are the ones that start in it.
        let under: Vec<(i64, Type)> = pieces.range(word..end).map(|(&offset, &ty)| (offset, ty)).collect();
        let one_piece = under.len() == 1 && i64::from(under[0].1.bytes()) == WORD_BYTES;
        if one_piece {
            continue;
        }
        for (offset, _) in under {
            pieces.remove(&offset);
        }
        pieces.insert(word, types::I64);
    }
}

/// The size of the widest integer that starts at `at` aligned to its own size and fits in `room` bytes.
fn filler_bytes(at: i64, room: i64) -> i64 {
    let fits = |&bytes: &i64| at % bytes == 0 && bytes <= room;
    [8, 4, 2, 1].into_iter().find(fits).expect("one byte fits any room")
}

/// The integer type of a count of bytes that is 1, 2, 4 or 8.
pub(super) fn int_of(bytes: i64) -> Type {
    match bytes {
        1 => types::I8,
        2 => types::I16,
        4 => types::I32,
        8 => types::I64,
        _ => unreachable!("a piece is 1, 2, 4 or 8 bytes"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn span(&(offset, ty): &(i64, Type)) -> (i64, i64) {
        (offset, offset + i64::from(ty.bytes()))
    }

    /// The pieces of a slot whose every access is a load: the cutting before words were kept whole, since a word
    /// that is loaded from in parts is never kept whole.
    fn cut(fields: &[(i64, Type)], moves: &[(i64, Type)], bulk: &[(i64, i64)]) -> Option<Vec<(i64, Type)>> {
        let loads = fields.iter().chain(moves).map(span).collect();
        let arrivals = BTreeSet::new();
        let uses = Uses { fields: fields.to_vec(), moves: moves.to_vec(), bulk: bulk.to_vec(), loads, arrivals };
        pieces(&uses, Parts::ALL).map(|pieces| pieces.into_iter().collect())
    }

    /// The pieces of a 16-byte slot that arrives whole from memory on some path, whose fields are all stores and
    /// whose moves are all loads, but for the extra `loads`.
    fn cut_written(
        fields: &[(i64, Type)],
        moves: &[(i64, Type)],
        bulk: &[(i64, i64)],
        loads: &[(i64, Type)],
        parts: Parts,
    ) -> Vec<(i64, Type)> {
        let loads = moves.iter().chain(loads).map(span).collect();
        let arrivals = BTreeSet::from([(0, 16)]);
        let uses = Uses { fields: fields.to_vec(), moves: moves.to_vec(), bulk: bulk.to_vec(), loads, arrivals };
        pieces(&uses, parts).unwrap().into_iter().collect()
    }

    /// Would catch a word that arrives whole and whose fields are only written still cut into them (the chunk that
    /// comes in is then cut and the chunk out stored field by field), and its neighbours kept whole: a word a field
    /// is read from, a word a narrower move is loaded from, a word that never arrives whole (the first cutting test
    /// above), and any of them with the part off.
    #[test]
    fn a_word_that_is_only_written_in_fields_and_moved_whole_is_one_piece() {
        let tag_and_payload: &[(i64, Type)] = &[(0, types::I8), (4, types::I32), (8, types::I32), (12, types::I32)];
        let chunks: &[(i64, Type)] = &[(0, types::I64), (8, types::I64)];
        let words = vec![(0, types::I64), (8, types::I64)];
        assert_eq!(cut_written(tag_and_payload, chunks, &[], &[], Parts::ALL), words);
        assert_eq!(cut_written(tag_and_payload, &[], &[(0, 16)], &[], Parts::ALL), words);

        let tag_read = cut_written(tag_and_payload, chunks, &[], &[(0, types::I8)], Parts::ALL);
        let cut_at_the_tag = vec![(0, types::I8), (1, types::I8), (2, types::I16), (4, types::I32), (8, types::I64)];
        assert_eq!(tag_read, cut_at_the_tag);

        let half_moved_out: &[(i64, Type)] = &[(0, types::I64), (8, types::I64), (12, types::I32)];
        let second_word_cut = vec![(0, types::I64), (8, types::I32), (12, types::I32)];
        assert_eq!(cut_written(tag_and_payload, half_moved_out, &[], &[], Parts::ALL), second_word_cut);

        let without_words = Parts { words: false, ..Parts::ALL };
        let fillers =
            vec![(0, types::I8), (1, types::I8), (2, types::I16), (4, types::I32), (8, types::I32), (12, types::I32)];
        assert_eq!(cut_written(tag_and_payload, chunks, &[], &[], without_words), fillers);
    }

    /// The unsound neighbour: a bulk copy that ends inside a word must still find a piece edge there, and a chunk
    /// that lies across two words must not make either of them one piece over its edge.
    #[test]
    fn a_word_a_copy_ends_in_or_a_chunk_lies_across_is_not_made_one_piece() {
        let halves: &[(i64, Type)] = &[(0, types::I32), (4, types::I32)];
        let copy_of_the_first_half = cut_written(halves, &[(0, types::I64)], &[(0, 4)], &[], Parts::ALL);
        assert_eq!(copy_of_the_first_half, vec![(0, types::I32), (4, types::I32)]);

        let quarters: &[(i64, Type)] = &[(0, types::I32), (4, types::I32), (8, types::I32), (12, types::I32)];
        let across = cut_written(quarters, &[(4, types::I64)], &[(0, 16)], &[], Parts::ALL);
        assert_eq!(across, vec![(0, types::I32), (4, types::I64), (12, types::I32)]);
    }

    /// Would catch a chunked copy widening the tag's piece, or the moved bytes no field covers left without one.
    #[test]
    fn a_copy_in_wide_chunks_cuts_no_field_and_fills_the_bytes_between() {
        let enum_with_a_tag = cut(&[(0, types::I8), (8, types::I64)], &[(0, types::I64), (8, types::I64)], &[]);
        let expected = vec![(0, types::I8), (1, types::I8), (2, types::I16), (4, types::I32), (8, types::I64)];
        assert_eq!(enum_with_a_tag, Some(expected));
    }

    /// Would catch a float field read as an integer keeping its float piece, which a cut cannot be taken from.
    #[test]
    fn a_field_seen_at_two_widths_is_one_integer_piece() {
        assert_eq!(cut(&[(4, types::I8), (4, types::F32)], &[], &[]), Some(vec![(4, types::I32)]));
        assert_eq!(cut(&[(0, types::F64), (0, types::F64)], &[], &[]), Some(vec![(0, types::F64)]));
    }

    /// The unsound neighbours: fields that overlap without one containing the other, and a bulk copy that ends inside
    /// a field, have no piece that both sides could be cut from whole.
    #[test]
    fn staggered_fields_and_a_bulk_copy_through_a_field_keep_the_slot() {
        assert_eq!(cut(&[(0, types::I32), (2, types::I32)], &[], &[]), None);
        assert_eq!(cut(&[(0, types::I64)], &[], &[(4, 8)]), None);
        assert_eq!(cut(&[(0, types::I64)], &[], &[(0, 12)]), Some(vec![(0, types::I64), (8, types::I32)]));
    }

    /// Would catch a vector slot taking the scalar rules: a chunk across two lanes must keep the slot.
    #[test]
    fn a_vector_slot_keeps_the_lane_rule() {
        assert_eq!(cut(&[(0, types::I8X16)], &[(4, types::I64)], &[]), None);
        assert_eq!(cut(&[(0, types::I8X16), (8, types::I64)], &[], &[]), Some(vec![(0, types::I8X16)]));
    }
}
