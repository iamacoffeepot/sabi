use super::*;

const TYPES: [u8; 4] = [0x01, 0x60, 0x00, 0x00];
const TABLE: [u8; 4] = [0x01, 0x70, 0x00, 0x05];
const NOTHING: [u8; 3] = [0x00, 0x01, 0x0b];

fn sized(content: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    leb::write_sized(&mut out, content);
    out
}

fn counted(items: &[Vec<u8>]) -> Vec<u8> {
    let mut out = vec![items.len() as u8];
    out.extend(items.concat());
    out
}

fn export(name: &str, function: u8) -> Vec<u8> {
    [sized(name.as_bytes()), vec![0x00, function]].concat()
}

fn names(entries: &[(u8, &str)]) -> Vec<u8> {
    let map = counted(
        &entries.iter().map(|(function, name)| [vec![*function], sized(name.as_bytes())].concat()).collect::<Vec<_>>(),
    );
    [sized(b"name"), vec![0x01], sized(&map)].concat()
}

/// Function 0 is exported and calls 1 to 4, the first call's index padded to five bytes. Functions 1 to 4 have one
/// body: 2 is in the table and 4 is exported, so only 3 may fold, into 1.
fn module_with(extra: &[(u8, Vec<u8>)]) -> Vec<u8> {
    let caller = sized(&[0x00, 0x10, 0x81, 0x80, 0x80, 0x80, 0x00, 0x10, 0x02, 0x10, 0x03, 0x10, 0x04, 0x0b]);
    let bodies = [caller, sized(&NOTHING), sized(&NOTHING), sized(&NOTHING), sized(&NOTHING)];
    let mut parts = vec![
        (1, TYPES.to_vec()),
        (3, vec![0x05, 0x00, 0x00, 0x00, 0x00, 0x00]),
        (4, TABLE.to_vec()),
        (7, counted(&[export("main", 0), export("kept", 4)])),
        (9, vec![0x01, 0x00, 0x41, 0x00, 0x0b, 0x01, 0x02]),
        (10, counted(&bodies)),
        (0, names(&[(0, "main"), (1, "one"), (2, "two"), (3, "three"), (4, "kept")])),
    ];
    parts.extend_from_slice(extra);
    sections::write_module(&parts)
}

// A function in a table or exported is the same code as another, and folding it would change a pointer or an
// export: the tree has no program that compares function pointers, so only this test sees it.
#[test]
fn address_taken_and_exported_functions_are_never_folded() {
    let Folded::Rewritten { module, report } = fold(&module_with(&[])) else {
        panic!("the pass refused a module it reads");
    };

    let caller = sized(&[0x00, 0x10, 0x01, 0x10, 0x02, 0x10, 0x01, 0x10, 0x03, 0x0b]);
    let bodies = [caller, sized(&NOTHING), sized(&NOTHING), sized(&NOTHING)];
    let expected = sections::write_module(&[
        (1, TYPES.to_vec()),
        (3, vec![0x04, 0x00, 0x00, 0x00, 0x00]),
        (4, TABLE.to_vec()),
        (7, counted(&[export("main", 0), export("kept", 3)])),
        (9, vec![0x01, 0x00, 0x41, 0x00, 0x0b, 0x01, 0x02]),
        (10, counted(&bodies)),
        (0, names(&[(0, "main"), (1, "one"), (2, "two"), (3, "kept")])),
    ]);
    assert_eq!(module, expected);
    assert_eq!((report.functions_removed, report.compacted_code_bytes), (1, 4));
    assert!(wasmparser::Validator::new().validate_all(&module).is_ok());
}

// The tree compiles without debug information, so nothing there shows a pass that moved code under DWARF.
#[test]
fn a_module_with_dwarf_is_left_as_it_came() {
    let debug_info = [sized(b".debug_info"), vec![0x00]].concat();

    let folded = fold(&module_with(&[(0, debug_info)]));

    assert!(matches!(folded, Folded::Kept(Refusal::DebugInformation)));
}
