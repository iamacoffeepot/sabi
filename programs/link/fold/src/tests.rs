use super::*;

const TYPES: [u8; 4] = [0x01, 0x60, 0x00, 0x00];
const TABLE: [u8; 4] = [0x01, 0x70, 0x00, 0x05];
const NOTHING: [u8; 3] = [0x00, 0x01, 0x0b];

pub(crate) fn sized(content: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    leb::write_sized(&mut out, content);
    out
}

pub(crate) fn counted(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![items.len() as u8];
    out.extend(items.concat());
    out
}

pub(crate) fn export(name: &str, function: u8) -> Vec<u8> {
    [sized(name.as_bytes()), vec![0x00, function]].concat()
}

pub(crate) fn names(entries: &[(u8, &str)]) -> Vec<u8> {
    let map = counted(
        &entries.iter().map(|(function, name)| [vec![*function], sized(name.as_bytes())].concat()).collect::<Vec<_>>(),
    );
    [sized(b"name"), vec![0x01], sized(&map)].concat()
}

/// Function 0 is exported and calls 1 to 4, the first call's index padded to five bytes. Functions 1 to 4 have one
/// body. Function 2 fills the table's slot 0; functions 3 and 4 are exported as `three` and `four`, and `exports`
/// adds more.
fn module_with(exports: &[Vec<u8>], extra: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let caller = sized(&[0x00, 0x10, 0x81, 0x80, 0x80, 0x80, 0x00, 0x10, 0x02, 0x10, 0x03, 0x10, 0x04, 0x0b]);
    let bodies = [caller, sized(&NOTHING), sized(&NOTHING), sized(&NOTHING), sized(&NOTHING)];
    let mut listed = vec![export("main", 0), export("three", 3), export("four", 4)];
    listed.extend_from_slice(exports);
    let mut parts = vec![
        (1, TYPES.to_vec()),
        (3, vec![0x05, 0x00, 0x00, 0x00, 0x00, 0x00]),
        (4, TABLE.to_vec()),
        (7, counted(&listed)),
        (9, vec![0x01, 0x00, 0x41, 0x00, 0x0b, 0x01, 0x02]),
        (10, counted(&bodies)),
        (0, names(&[(0, "main"), (1, "one"), (2, "two"), (3, "three"), (4, "four")])),
    ];
    parts.extend_from_slice(extra);
    sections::write_module(&parts)
}

// A function pointer is a table slot. Function 2 fills slot 0 and folds into 3: slot 0 stays slot 0 and now holds
// 3, so a pointer to it compares as before and a call through it runs the same code. Functions 3 and 4 are exported:
// their identity is seen by the host, so they stay apart although their code is equal; the tree has no program that
// compares function pointers, so only this test sees a fold that merges them.
#[test]
fn exported_functions_stay_apart_and_table_slots_keep_their_place() {
    let Folded::Rewritten { module, report } = fold(&module_with(&[], &[])) else {
        panic!("the pass refused a module it reads");
    };

    let caller = sized(&[0x00, 0x10, 0x01, 0x10, 0x01, 0x10, 0x01, 0x10, 0x02, 0x0b]);
    let bodies = [caller, sized(&NOTHING), sized(&NOTHING)];
    let expected = sections::write_module(&[
        (1, TYPES.to_vec()),
        (3, vec![0x03, 0x00, 0x00, 0x00]),
        (4, TABLE.to_vec()),
        (7, counted(&[export("main", 0), export("three", 1), export("four", 2)])),
        (9, vec![0x01, 0x00, 0x41, 0x00, 0x0b, 0x01, 0x01]),
        (10, counted(&bodies)),
        (0, names(&[(0, "main"), (1, "three"), (2, "four")])),
    ]);
    assert_eq!(module, expected);
    assert_eq!((report.functions_removed, report.compacted_code_bytes), (2, 4));
    assert!(wasmparser::Validator::new().validate_all(&module).is_ok());
}

/// The functions removed and what the table's one slot holds after the fold.
fn removed_and_slot(module: &[u8], switches: Switches) -> (usize, Option<Vec<u32>>) {
    let Folded::Rewritten { module, report } = fold_with(module, switches) else {
        panic!("the pass refused a module it reads");
    };
    let element = sections::sections(&module)
        .unwrap()
        .into_iter()
        .find(|section| section.id == sections::ELEMENT)
        .map(|section| sections::elements(section.payload).unwrap().remove(0).functions);
    (report.functions_removed, element)
}

// When the table is exported, the host can read a slot and compare what it holds, so the function in it is kept as
// itself: function 2 stays, and only 1 folds, into 2, the lowest member kept as itself.
#[test]
fn a_function_in_an_exported_table_is_kept_as_itself() {
    let table_export = [sized(b"table"), vec![0x01, 0x00]].concat();

    let outcome = removed_and_slot(&module_with(&[table_export], &[]), Switches::default());

    assert_eq!(outcome, (1, Some(vec![1])));
}

// A build measures what folding table slots is worth by linking with `fold_slots` off: the function in the slot is
// then kept as itself, as when the table is exported.
#[test]
fn with_slots_not_folding_a_function_in_a_slot_is_kept_as_itself() {
    let off = Switches::read([(Switch::FoldSlots.name(), "off")]).unwrap();

    let outcome = removed_and_slot(&module_with(&[], &[]), off);

    assert_eq!(outcome, (1, Some(vec![1])));
}

// The tree compiles without debug information, so nothing there shows a pass that moved code under DWARF.
#[test]
fn a_module_with_dwarf_is_left_as_it_came() {
    let debug_info = [sized(b".debug_info"), vec![0x00]].concat();

    let folded = fold(&module_with(&[], &[(0, debug_info)]));

    assert!(matches!(folded, Folded::Kept(Refusal::DebugInformation)));
}

// A build measures what the fold is worth by linking with it off. If the switch were not honoured there, or took
// the shorter numbers away with the fold, that measure would be of something else.
#[test]
fn with_the_fold_off_every_function_is_kept_and_the_numbers_are_still_shortened() {
    let off = Switches::read([(Switch::Fold.name(), "off")]).unwrap();

    let Folded::Rewritten { module, report } = fold_with(&module_with(&[], &[]), off) else {
        panic!("the pass refused a module it reads");
    };

    assert_eq!((report.functions_removed, report.compacted_code_bytes), (0, 4));
    assert!(wasmparser::Validator::new().validate_all(&module).is_ok());
}
