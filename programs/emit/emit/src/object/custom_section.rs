//! Data that asks for a section of its own (`#[link_section]`), on a target whose objects are WASM.
//!
//! A WASM object has no named data sections of the kind an ELF object has. What rustc's LLVM backend does for such
//! an item, and what tools that read these sections rely on, is to keep the item as ordinary data and also write its
//! bytes into a WASM custom section of that name; the linker joins the same-named custom sections of every object.
//! The pinned lowering refuses data with a section, so the unit's data is defined without one and the custom
//! sections are appended here to the finished object, which is our own code on top of it.
//!
//! `.init_array` is the exception: it is a list of functions to call at start, which the linker wants as entries of
//! the object's `linking` section (`initialisers.rs`), and no custom section is written for it.

use super::leb;

/// The custom sections of one object: each name once, in the order first asked for, with the bytes of every data
/// object that asked for it, in the unit's data order.
#[derive(Default)]
pub(super) struct CustomSections {
    sections: Vec<(String, Vec<u8>)>,
}

impl CustomSections {
    pub(super) fn add(&mut self, name: &str, bytes: &[u8]) {
        match self.sections.iter_mut().find(|(existing, _)| existing == name) {
            Some((_, contents)) => contents.extend_from_slice(bytes),
            None => self.sections.push((name.to_owned(), bytes.to_vec())),
        }
    }

    /// Appends each section to a finished object. A custom section may stand anywhere in a module, so the end is as
    /// good a place as any, and nothing already written moves.
    pub(super) fn append_to(&self, object: &mut Vec<u8>) {
        const CUSTOM_SECTION_ID: u8 = 0;
        for (name, contents) in &self.sections {
            let mut body = Vec::with_capacity(name.len() + contents.len() + 5);
            leb::unsigned(&mut body, name.len() as u64);
            body.extend_from_slice(name.as_bytes());
            body.extend_from_slice(contents);

            object.push(CUSTOM_SECTION_ID);
            leb::unsigned(object, body.len() as u64);
            object.extend_from_slice(&body);
        }
    }
}
