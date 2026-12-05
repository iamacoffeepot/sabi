//! How the `linker_messages` lint stands for one link.
//!
//! Native rustc reports what the linker printed on a link that succeeded as one diagnostic of the lint
//! `linker_messages`, at the level the lint has at the crate root. Analyse works that level out with rustc's own
//! reading (the lint flags, the crate's attributes, `--cap-lints`, the `warnings` group) and states it, with the
//! children rustc gives the diagnostic, in `LinkDirectives.linker_lints`. The link program keeps no level rule of
//! its own.

use wasm_rustc_contracts::LinkerLint;
use wasm_rustc_contracts::LintLevel;

use crate::diagnostics::Note;

const LINT: &str = "linker_messages";

/// Whether and how the linker's messages are reported.
pub struct LinkerMessages {
    level: LintLevel,
    /// The children rustc gives a diagnostic of this lint, in its order.
    pub notes: Vec<Note>,
}

impl LinkerMessages {
    /// The level and notes analyse stated for `linker_messages`. A stated `Expect` hides the messages as `Allow`
    /// does. An input that states no level for the lint is refused: analyse states one for every crate it compiles
    /// (team analyse-lower, main e80d90b).
    pub fn of(stated: &[LinkerLint]) -> Result<Self, String> {
        let lint = stated
            .iter()
            .find(|lint| lint.name == LINT)
            .ok_or_else(|| format!("the input states no level for `{LINT}` (`LinkDirectives.linker_lints`)"))?;
        let level = match lint.level {
            LintLevel::Expect => LintLevel::Allow,
            level => level,
        };
        let notes = lint.notes.iter().map(|note| Note::given(note)).collect::<Result<_, _>>()?;
        Ok(Self { level, notes })
    }

    /// Nothing is reported.
    pub fn is_hidden(&self) -> bool {
        matches!(self.level, LintLevel::Allow | LintLevel::Expect)
    }

    /// The messages are an error, and the compilation fails though the linker did not.
    pub fn is_error(&self) -> bool {
        matches!(self.level, LintLevel::Deny | LintLevel::Forbid)
    }
}
