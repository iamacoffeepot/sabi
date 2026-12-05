//! Functions to call at start: data in an `.init_array` section (`#[used] #[link_section = ".init_array"]`, which
//! is how the `ctor` crate and rustc's own test of it register a function to run before `main`).
//!
//! On an ELF target such data is a list of function addresses that the C runtime walks. A WASM object says the same
//! thing in its `linking` section instead, as `WASM_INIT_FUNCS` entries (the tool conventions' `Linking.md`): a
//! priority and the symbol of a function. The linker calls them, lowest priority first, from the
//! `__wasm_call_ctors` it writes, which `crt1-command.o` calls before `main` and which wraps every export of a
//! module that has no such call. LLVM's object writer reads `.init_array` data that way
//! (`WasmObjectWriter::writeOneObject`), and so do we.
//!
//! The data object itself is still defined as ordinary data, its words the functions' table indexes. LLVM leaves
//! it out of the object; keeping it costs one word and one table slot per function and changes nothing a program
//! can observe, since nothing reads an `.init_array` symbol.
//!
//! The pinned lowering has an entry point for this (`ObjectBuilder::init_function`) that its `Module`
//! implementation does not reach, and it writes the subsection before the symbol table, where LLVM's object reader
//! refuses it (an entry names a symbol, which must already have been read). So the subsection is added here, to the
//! finished object, after the symbol table, which is our own code on top of the lowering.

use super::EmitError;
use super::leb;
use super::sections;
use super::symbols::{Declared, Symbols};
use crate::unit_ir::{DataContents, DataObject};

/// The section name prefix that means "functions to call at start".
pub(super) const PREFIX: &str = ".init_array";

/// The priority of an entry whose section names none, which is also the highest a section can name.
const DEFAULT_PRIORITY: u32 = 65535;

/// The `linking` subsection that lists functions to call at start.
const INIT_FUNCS: u8 = 6;

/// One function to call at start.
struct Initialiser {
    priority: u32,
    /// The function's linking name, which is how the object's symbol table names it.
    function: String,
}

/// Every function the unit's `.init_array` data names, in the unit's data order and, within one data object, in
/// the order of the words that name them.
#[derive(Default)]
pub(super) struct Initialisers {
    entries: Vec<Initialiser>,
}

impl Initialisers {
    /// Lists the functions one `.init_array` data object names. Each word of the data is a function's address
    /// and nothing else, as LLVM requires: bytes that are not zero, an address of data, or an addend are refused.
    pub(super) fn list(&mut self, section: &str, object: &DataObject, symbols: &Symbols<'_>) -> Result<(), String> {
        let priority = priority(section).ok_or_else(|| {
            format!("section `{section}` names no priority from 0 to {DEFAULT_PRIORITY} after `{PREFIX}.`")
        })?;
        let symbolic_only = match &object.contents {
            DataContents::Zeros { .. } => true,
            DataContents::Bytes { bytes } => bytes.iter().all(|&byte| byte == 0),
        };
        if !symbolic_only {
            return Err(format!("data in section `{section}` holds bytes other than function addresses"));
        }
        for relocation in &object.relocations {
            let (target_name, target) = symbols
                .get(relocation.symbol, || format!("an entry of `{section}`"))
                .map_err(|error| error.to_string())?;
            let Declared::Function { .. } = target else {
                return Err(format!("an entry of `{section}` is the address of data `{target_name}`, not of a function"));
            };
            let has_addend = relocation.addend != 0;
            if has_addend {
                return Err(format!("an entry of `{section}` adds {} to function `{target_name}`", relocation.addend));
            }
            self.entries.push(Initialiser { priority, function: target_name.to_owned() });
        }
        Ok(())
    }

    /// The object with its `linking` section listing these functions, or the object unchanged when there are none.
    pub(super) fn add_to(&self, object: Vec<u8>) -> Result<Vec<u8>, EmitError> {
        if self.entries.is_empty() {
            return Ok(object);
        }
        let unreadable = |what: &str| EmitError::Initialisers { reason: format!("the lowering's object has no readable {what}") };
        let (header, mut sections) = sections::split(&object).ok_or_else(|| unreadable("section list"))?;
        let linking = sections
            .iter()
            .position(|section| section.custom_name() == Some("linking"))
            .ok_or_else(|| unreadable("`linking` section"))?;
        let table = sections::symbol_table(&sections[linking].payload).ok_or_else(|| unreadable("symbol table"))?;

        let mut subsection = Vec::new();
        leb::unsigned(&mut subsection, self.entries.len() as u64);
        for entry in &self.entries {
            let symbol = table.functions.get(&entry.function).ok_or_else(|| EmitError::Initialisers {
                reason: format!("function `{}` has no symbol of its own name in the object", entry.function),
            })?;
            leb::unsigned(&mut subsection, u64::from(entry.priority));
            leb::unsigned(&mut subsection, u64::from(*symbol));
        }
        sections[linking].payload = sections::with_subsection_after_symbol_table(&sections[linking].payload, INIT_FUNCS, &subsection)
            .ok_or_else(|| unreadable("`linking` section without a list of functions to call at start"))?;
        Ok(sections::join(header, &sections))
    }
}

/// The priority a section name gives its entries: none after the prefix is the default, and `.init_array.<n>` is
/// `n`, as LLVM reads it (decimal, at most 65535). `None` for any other name that begins with the prefix.
fn priority(section: &str) -> Option<u32> {
    let rest = section.strip_prefix(PREFIX)?;
    if rest.is_empty() {
        return Some(DEFAULT_PRIORITY);
    }
    let digits = rest.strip_prefix('.')?;
    let all_digits = !digits.is_empty() && digits.bytes().all(|byte| byte.is_ascii_digit());
    if !all_digits {
        return None;
    }
    let priority = digits.parse::<u32>().ok()?;
    let in_range = priority <= DEFAULT_PRIORITY;
    in_range.then_some(priority)
}

#[cfg(test)]
mod tests {
    use super::priority;

    /// A section name read as the wrong priority reorders constructors against those of other objects (the
    /// linker sorts every object's entries by it), which no single-object test would show.
    #[test]
    fn a_section_name_gives_the_priority_llvm_reads_from_it() {
        assert_eq!(priority(".init_array"), Some(65535));
        assert_eq!(priority(".init_array.101"), Some(101));
        assert_eq!(priority(".init_array.00099"), Some(99));
        assert_eq!(priority(".init_array.65536"), None);
        assert_eq!(priority(".init_array101"), None);
        assert_eq!(priority(".init_array."), None);
        assert_eq!(priority(".init_array.+5"), None);
    }
}
