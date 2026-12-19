//! How one column of a lookup is held: the constants a switch gives one parameter of the block where its arms
//! meet, a row for each key.
//!
//! In the order tried, the cheapest first:
//!
//! - **a line**: row `k` holds `first + step * k`, computed from the row with no table at all (a `match` that
//!   renumbers an enum);
//! - **a word**: every row fits a field of 1, 2, 4, 8, 16 or 32 bits and all the fields fit one 32-bit or 64-bit
//!   constant, which is shifted right by the row's field and masked: no memory is read (a `match` that answers
//!   yes or no, or picks among a few small numbers);
//! - **a table** of read-only bytes, a little-endian entry of 1, 2, 4 or 8 bytes a row, loaded at the row's
//!   offset.
//!
//! The entry width of a table is the narrowest that holds the column's greatest number, as in Rattle's `columns`
//! pass (`width_for` in `columns/src/search.rt`, Apache-2.0, Copyright 2026 Anthropic PBC).

use super::super::arms;
use cranelift_codegen::ir::{Type, types};

/// A column's rows, as written.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum Column {
    /// Row `k` holds `first + step * k`, wrapping at the type's width.
    Line { first: u64, step: u64 },
    /// Row `k` is the `field_bits` bits of `word` from bit `field_bits * k`. The word is of type `word_type`.
    Word { word: u64, word_type: Type, field_bits: u32 },
    /// Row `k` is the `entry_bytes` bytes of `bytes` from byte `entry_bytes * k`, the least significant first.
    Table { bytes: Vec<u8>, entry_bytes: u32 },
}

/// The column that holds `rows`, each a number of the integer type `ty` with no bit set above its width. A row
/// that is `None` is never read and may hold anything.
pub(super) fn of(rows: &[Option<u64>], ty: Type) -> Column {
    if let Some(line) = line(rows, ty) {
        return line;
    }
    let most = rows.iter().flatten().fold(0, |most, &row| most | row);
    if let Some(word) = word(rows, most) {
        return word;
    }

    let entry_bytes: u32 = match most {
        most if most > u64::from(u32::MAX) => 8,
        most if most > u64::from(u16::MAX) => 4,
        most if most > u64::from(u8::MAX) => 2,
        _ => 1,
    };
    let mut bytes = Vec::with_capacity(rows.len() * entry_bytes as usize);
    for row in rows {
        let entry = row.unwrap_or(0).to_le_bytes();
        bytes.extend_from_slice(&entry[..entry_bytes as usize]);
    }
    Column::Table { bytes, entry_bytes }
}

/// The line through every row that is read, when there is one and two neighbouring rows fix its step.
fn line(rows: &[Option<u64>], ty: Type) -> Option<Column> {
    let mask = arms::mask(ty);
    let neighbours = rows.windows(2).zip(0u64..).find_map(|(pair, place)| match pair {
        [Some(one), Some(next)] => Some((place, *one, *next)),
        _ => None,
    });
    let (place, one, next) = neighbours?;
    let step = next.wrapping_sub(one) & mask;
    let first = one.wrapping_sub(step.wrapping_mul(place)) & mask;

    let at = |row: u64| first.wrapping_add(step.wrapping_mul(row)) & mask;
    let on_the_line = rows.iter().zip(0u64..).all(|(row, place)| row.is_none_or(|row| row == at(place)));
    on_the_line.then_some(Column::Line { first, step })
}

/// The rows as fields of one constant, when they fit one. `most` has every bit set that some row has.
fn word(rows: &[Option<u64>], most: u64) -> Option<Column> {
    let needed_bits = (u64::BITS - most.leading_zeros()).max(1);
    let field_bits = needed_bits.next_power_of_two();
    let all_bits = u32::try_from(rows.len()).ok()?.checked_mul(field_bits)?;
    let word_type = match all_bits {
        bits if bits <= u32::BITS => types::I32,
        bits if bits <= u64::BITS => types::I64,
        _ => return None,
    };

    let mut word = 0;
    for (row, place) in rows.iter().zip(0u32..) {
        word |= row.unwrap_or(0) << (field_bits * place);
    }
    Some(Column::Word { word, word_type, field_bits })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn all(rows: &[u64]) -> Vec<Option<u64>> {
        rows.iter().copied().map(Some).collect()
    }

    /// Would catch a line fitted through rows it does not hold, and a step that does not wrap at the type's
    /// width: `255, 0, 1` is a line of step one in a byte.
    #[test]
    fn rows_on_a_line_need_no_table() {
        assert_eq!(of(&all(&[10, 13, 16, 19]), types::I32), Column::Line { first: 10, step: 3 });
        assert_eq!(of(&all(&[255, 0, 1]), types::I8), Column::Line { first: 255, step: 1 });
        assert_eq!(of(&[None, Some(7), Some(5), None, Some(1)], types::I8), Column::Line { first: 9, step: 254 });
        assert!(!matches!(of(&all(&[10, 13, 17]), types::I32), Column::Line { .. }));
    }

    /// Would catch a field too narrow for its greatest row, rows packed past the end of the word, and a row that
    /// is never read leaving bits in the word.
    #[test]
    fn small_rows_are_fields_of_one_word() {
        let yes_or_no = of(&all(&[1, 0, 0, 1, 1, 0]), types::I8);
        assert_eq!(yes_or_no, Column::Word { word: 0b011001, word_type: types::I32, field_bits: 1 });

        let small = of(&all(&[5, 0, 9, 2, 0, 0, 0, 0, 15]), types::I32);
        assert_eq!(small, Column::Word { word: 0xF_0000_2905, word_type: types::I64, field_bits: 4 });

        let with_a_gap = of(&[Some(3), None, Some(0), Some(2)], types::I32);
        assert_eq!(with_a_gap, Column::Word { word: 0b10_00_00_11, word_type: types::I32, field_bits: 2 });
    }

    /// Would catch an entry narrower than the column's greatest number, and bytes in another order than a
    /// little-endian load reads.
    #[test]
    fn rows_too_many_or_too_wide_for_a_word_are_a_table() {
        let bytes: Vec<u64> = vec![7, 200, 3, 0, 91, 17, 4, 4, 250];
        assert_eq!(
            of(&all(&bytes), types::I32),
            Column::Table { bytes: vec![7, 200, 3, 0, 91, 17, 4, 4, 250], entry_bytes: 1 }
        );

        let wide = of(&all(&[0x1234, 5, 0xABCD_EF01]), types::I64);
        let expected = vec![0x34, 0x12, 0, 0, 5, 0, 0, 0, 0x01, 0xEF, 0xCD, 0xAB];
        assert_eq!(wide, Column::Table { bytes: expected, entry_bytes: 4 });
    }
}
