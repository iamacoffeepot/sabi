//! The host's way in: every function the host can call is reached through a wrapper that traps when an exception
//! is still on its way after the call, so that an exception nothing in the module catches ends the run as a fault.
//!
//! An engine with exception handling fails a call that an exception leaves. Without the wrappers, the rewritten
//! module would leave such a call by an ordinary return with the exception's global still set, and the host would
//! take the run as finished. The wrappers come after the module's own functions, so no index moves; the module's
//! own calls (and its tables) still reach the function itself, whose caller looks after the call as before.

use wasmparser::ExternalKind;

use super::leb::{unsigned, write_unsigned};
use super::{BLOCK_EMPTY, OP_CALL, OP_END, OP_GLOBAL_GET, OP_IF, OP_LOCAL_GET, OP_UNREACHABLE, Read, count};

/// The functions the host can call that the module defines, each with the wrapper that stands in for it.
pub(super) struct Entries {
    /// The function each wrapper calls, in the order the wrappers are written.
    wrapped: Vec<u32>,
    /// The index of the first wrapper: the first after the module's own functions.
    first: u32,
}

impl Entries {
    pub(super) fn of(read: &Read<'_>) -> Self {
        let exported = read.exports.iter().filter(|export| export.kind == ExternalKind::Func).map(|export| export.index);

        let mut wrapped = Vec::new();
        for function in exported.chain(read.start) {
            // An imported function is the host's own, and the host throws nothing.
            let defined = function >= read.imported_functions;
            if defined && !wrapped.contains(&function) {
                wrapped.push(function);
            }
        }

        Entries { wrapped, first: read.function_types.len() as u32 }
    }

    pub(super) fn len(&self) -> usize {
        self.wrapped.len()
    }

    /// What the host reaches in place of `function`: its wrapper, or the function itself when it has none.
    fn standing_in_for(&self, function: u32) -> u32 {
        match self.wrapped.iter().position(|wrapped| *wrapped == function) {
            Some(index) => self.first + index as u32,
            None => function,
        }
    }

    /// The function section: the module's own entries, then each wrapper's type, which is its function's.
    pub(super) fn functions(&self, read: &Read<'_>, content: &[u8]) -> Result<Vec<u8>, String> {
        let (functions, count_length) = unsigned(content, 0)?;

        let mut section = Vec::with_capacity(content.len() + 2 * self.wrapped.len());
        write_unsigned(&mut section, functions + count(self.wrapped.len())?);
        section.extend_from_slice(&content[count_length..]);
        for function in &self.wrapped {
            write_unsigned(&mut section, read.function_types[*function as usize]);
        }

        Ok(section)
    }

    /// The export section, each exported function the module defines replaced by its wrapper.
    pub(super) fn exports(&self, read: &Read<'_>) -> Result<Vec<u8>, String> {
        let mut section = Vec::new();
        write_unsigned(&mut section, count(read.exports.len())?);
        for export in &read.exports {
            let (kind, index) = match export.kind {
                ExternalKind::Func => (0x00, self.standing_in_for(export.index)),
                ExternalKind::Table => (0x01, export.index),
                ExternalKind::Memory => (0x02, export.index),
                ExternalKind::Global => (0x03, export.index),
                ExternalKind::Tag => return Err("it exports its exception tag".to_string()),
            };

            write_unsigned(&mut section, count(export.name.len())?);
            section.extend_from_slice(export.name.as_bytes());
            section.push(kind);
            write_unsigned(&mut section, index);
        }

        Ok(section)
    }

    /// The start section, naming the start function's wrapper.
    pub(super) fn start(&self, content: &[u8]) -> Result<Vec<u8>, String> {
        let (function, _) = unsigned(content, 0)?;

        let mut section = Vec::new();
        write_unsigned(&mut section, self.standing_in_for(function));

        Ok(section)
    }

    /// The wrappers' bodies: pass the parameters on, call the function, trap when an exception is on its way.
    pub(super) fn bodies(&self, read: &Read<'_>) -> Result<Vec<Vec<u8>>, String> {
        let mut bodies = Vec::with_capacity(self.wrapped.len());
        for function in &self.wrapped {
            let parameters = count(read.function_type(*function)?.params().len())?;

            // No locals of its own.
            let mut body = vec![0x00];
            for parameter in 0..parameters {
                body.push(OP_LOCAL_GET);
                write_unsigned(&mut body, parameter);
            }
            body.push(OP_CALL);
            write_unsigned(&mut body, *function);
            body.push(OP_GLOBAL_GET);
            write_unsigned(&mut body, read.pending());
            body.extend_from_slice(&[OP_IF, BLOCK_EMPTY, OP_UNREACHABLE, OP_END, OP_END]);

            bodies.push(body);
        }

        Ok(bodies)
    }
}
