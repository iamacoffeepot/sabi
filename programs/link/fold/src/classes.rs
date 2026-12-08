//! Which functions are the same: bodies equal once their callees are cut out, of the same type, whose callees are
//! the same in turn. This is the coarsest such partition, reached by refinement from "equal bodies" (as lld's
//! `--icf` does), so two functions that call each other fold with two others that do the same.

use crate::body::Template;
use std::collections::HashMap;

/// A defined function as the partition sees it.
pub struct Candidate<'a> {
    pub type_index: u32,
    pub template: &'a Template,
    /// Its identity can be seen besides through a table slot (exported, the start function, `ref.func`): it is kept
    /// as itself, and only functions that are not kept as themselves fold into it.
    pub kept_as_itself: bool,
}

/// The partition found.
pub struct Partition {
    /// For each defined function, the defined function it folds into, which is itself when it is kept. A function
    /// kept as itself is always kept. Any other folds into the lowest-indexed member of its class kept as itself,
    /// or into the lowest-indexed member when no member is.
    pub survivors: Vec<usize>,
    /// How many times the partition was refined before it stopped changing.
    pub rounds: usize,
}

/// Partitions the defined functions. `imported` functions come first in the index space; each is its own class.
///
/// Functions kept as themselves take part in the classes like any other: two of them in one class have the same
/// code, so a call to either does the same. Only the choice of survivors keeps them apart.
pub fn partition(imported: usize, functions: &[Candidate<'_>]) -> Partition {
    let (mut classes, mut count) = first_classes(imported, functions);
    let mut rounds = 0;
    loop {
        rounds += 1;
        let (refined, refined_count) = refine(imported, functions, &classes);
        let stable = refined_count == count;
        classes = refined;
        count = refined_count;
        if stable {
            break;
        }
    }

    let class_of = |index: usize| classes[imported + index];
    let mut first_kept = HashMap::new();
    let kept = functions.iter().enumerate().filter(|(_, function)| function.kept_as_itself);
    for (index, _) in kept {
        first_kept.entry(class_of(index)).or_insert(index);
    }
    let mut first_member = HashMap::new();
    let survivors = functions.iter().enumerate().map(|(index, function)| {
        let class = class_of(index);
        match (function.kept_as_itself, first_kept.get(&class)) {
            (true, _) => index,
            (false, Some(kept)) => *kept,
            (false, None) => *first_member.entry(class).or_insert(index),
        }
    });
    Partition { survivors: survivors.collect(), rounds }
}

/// What a body looks like with its callees cut out.
#[derive(PartialEq, Eq, Hash)]
struct Shape<'a> {
    type_index: u32,
    bytes: &'a [u8],
    cuts: Vec<usize>,
}

/// Class numbers for every function: imports keep their index, defined functions are numbered by shape in index
/// order. Returns the classes and how many defined functions' classes there are.
fn first_classes(imported: usize, functions: &[Candidate<'_>]) -> (Vec<u32>, usize) {
    let mut numbers = HashMap::new();
    let mut classes: Vec<u32> = (0..imported as u32).collect();
    for function in functions {
        let shape = Shape {
            type_index: function.type_index,
            bytes: &function.template.bytes,
            cuts: function.template.cut_positions(),
        };
        let next = (imported + numbers.len()) as u32;
        classes.push(*numbers.entry(shape).or_insert(next));
    }
    (classes, numbers.len())
}

/// Splits each class by the classes of its members' callees.
fn refine(imported: usize, functions: &[Candidate<'_>], classes: &[u32]) -> (Vec<u32>, usize) {
    let mut numbers = HashMap::new();
    let mut refined: Vec<u32> = (0..imported as u32).collect();
    for (index, function) in functions.iter().enumerate() {
        let callees: Vec<u32> = function.template.cuts.iter().map(|cut| classes[cut.function as usize]).collect();
        let next = (imported + numbers.len()) as u32;
        refined.push(*numbers.entry((classes[imported + index], callees)).or_insert(next));
    }
    (refined, numbers.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::body::Cut;
    use crate::body::Reference;

    fn calling(bytes: &[u8], callees: &[u32]) -> Template {
        // Every cut sits at the end of the bytes given: the shape is the same whatever the callees.
        let cuts = callees.iter().map(|&function| Cut { at: bytes.len(), function, reference: Reference::Call });
        Template { bytes: bytes.to_vec(), cuts: cuts.collect(), indirect: Vec::new(), writes_table: false, control: Vec::new() }
    }

    fn candidates(templates: &[Template]) -> Vec<Candidate<'_>> {
        templates.iter().map(|template| Candidate { type_index: 0, template, kept_as_itself: false }).collect()
    }

    // Two pairs of functions that call each other are one class only if the congruence is taken from the top (all
    // equal shapes the same, then split). Taken from the bottom (equal once the callees are known equal), a cycle
    // never settles and nothing in it folds. A difference two calls down must still keep the callers apart.
    #[test]
    fn mutual_recursion_folds_and_a_difference_below_splits() {
        // Functions 0 and 1 are two imports; defined function `d` is function `d + 2`. Every body has one shape.
        let call = [0x10];
        let templates = [
            // 2 and 3 call each other; so do 4 and 5: one class, kept as the first.
            calling(&call, &[3]),
            calling(&call, &[2]),
            calling(&call, &[5]),
            calling(&call, &[4]),
            // 6 calls 8, which calls import 0; 7 calls 9, which calls import 1. No two of them are the same.
            calling(&call, &[8]),
            calling(&call, &[9]),
            calling(&call, &[0]),
            calling(&call, &[1]),
        ];

        let partition = partition(2, &candidates(&templates));

        assert_eq!(partition.survivors, [0, 0, 0, 0, 4, 5, 6, 7]);
    }
}
