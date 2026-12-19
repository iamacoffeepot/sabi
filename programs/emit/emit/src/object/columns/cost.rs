//! What a switch and the lookup that would replace it cost a run, counted in WebAssembly instructions as the
//! lowering writes them.
//!
//! The count is the yardstick the program runner's fuel uses, about one unit an instruction, and it is the same
//! on every machine. It says nothing of what an engine pays for an indirect jump it guesses wrong, which is why
//! a unit may allow a lookup some instructions more than the branch (`columns_extra`).
//!
//! **The branch.** A `br_table` reads its key and branches: two instructions. A ladder runs half its tests for
//! a key in the middle, each a read of the key, a constant, a compare and a branch. An arm that gives constants
//! then writes a constant and a `local.set` for each, and leaves with a `br`.
//!
//! **The lookup.** A test of the row is a read, a constant, a compare and a branch; a least key that is not zero
//! is a constant and a subtraction. Each column reads the row and ends in a `local.set`, with between them:
//! for a line a multiplication and an addition, each with its constant, where the step is not one and the first
//! row not zero; for a word the word, a shift, and a mask with its constant, and before them a shift of the row
//! with its constant where a field is wider than a bit; for a table the table's address, an addition and a
//! load, and the same shift of the row where an entry is wider than a byte.

use super::column::Column;
use super::switch::Switch;
use super::{Lane, Plan};

/// A read of a local and a `br_table`.
const TABLE_BRANCH: usize = 2;
/// A read of the key, a constant, a compare and a branch.
const TEST: usize = 4;
/// A constant and a `local.set` in an arm.
const ARM_CONSTANT: usize = 2;
/// The `br` an arm that holds code leaves with.
const ARM_LEAVES: usize = 1;
/// A constant and the operation that takes it.
const WITH_CONSTANT: usize = 2;
/// The read of the row and the `local.set` of what was looked up.
const COLUMN_ENDS: usize = 2;

/// The instructions a run of the switch takes for one key, and of the lookup `plan` in its place.
pub(super) fn of(switch: &Switch, plan: &Plan) -> (usize, usize) {
    let columns = plan.lanes.iter().filter_map(|lane| match lane {
        Lane::Passed(_) => None,
        Lane::Column(column, _) => Some(column),
    });
    let looked_up: usize = columns.clone().map(column).sum();
    let columns = columns.count();

    let is_ladder = !switch.rungs.is_empty();
    let branches = match is_ladder {
        false => TABLE_BRANCH,
        // A key in the middle of the ladder passes half the tests, rounded up.
        true => TEST * (switch.rungs.len() + 2) / 2,
    };
    let arm = match columns {
        0 => 0,
        columns => ARM_CONSTANT * columns + ARM_LEAVES,
    };

    let test = if plan.tests_range {
        TEST
    } else {
        0
    };
    let from_least_key = if switch.first_key != 0 {
        WITH_CONSTANT
    } else {
        0
    };
    (branches + arm, test + from_least_key + looked_up)
}

/// The instructions that look one column's row up.
fn column(column: &Column) -> usize {
    let between = match column {
        Column::Line { first, step } => {
            let steps = if *step != 1 {
                WITH_CONSTANT
            } else {
                0
            };
            let starts = if *first != 0 {
                WITH_CONSTANT
            } else {
                0
            };
            steps + starts
        }
        Column::Word { field_bits, .. } => {
            let scales = if *field_bits > 1 {
                WITH_CONSTANT
            } else {
                0
            };
            // The word, the shift, and the mask with its constant.
            scales + 2 + WITH_CONSTANT
        }
        Column::Table { entry_bytes, .. } => {
            let scales = if *entry_bytes > 1 {
                WITH_CONSTANT
            } else {
                0
            };
            // The table's address, the addition and the load.
            scales + 3
        }
    };
    COLUMN_ENDS + between
}
