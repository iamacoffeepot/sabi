//! What a unit's `flags` ask for: Cranelift's shared settings, and this program's own switches.

use super::EmitError;
use super::switches::{self, Switches};
use cranelift_codegen::settings::{self, Configurable, Flags};

/// A unit's flags, read.
pub(super) struct Settings {
    /// Cranelift's defaults, then each shared setting the unit names: what the passes and the mid-end run under.
    pub(super) shared: Flags,
    /// The same with no optimisation level: what the lowering's module is made with. The module runs the mid-end
    /// on every function it is given when its flags have a level, and here the mid-end runs as steps of
    /// `pipeline.rs`, each with a switch and a place in the order, so the module is asked for none.
    pub(super) lowering: Flags,
    /// The passes the unit turns off.
    pub(super) switches: Switches,
}

/// Reads a unit's flags. A shared setting Cranelift does not have, or a setting of this program's that it does not
/// have, refuses the unit.
pub(super) fn read(flags: &[(String, String)]) -> Result<Settings, EmitError> {
    let told = switches::tell(flags)?;

    let mut builder = settings::builder();
    for (name, value) in told.shared {
        builder.set(name, value).map_err(|error| EmitError::Setting {
            name: name.to_owned(),
            value: value.to_owned(),
            reason: error.to_string(),
        })?;
    }
    let shared = Flags::new(builder.clone());
    builder.set("opt_level", "none").map_err(|error| EmitError::Setting {
        name: "opt_level".to_owned(),
        value: "none".to_owned(),
        reason: error.to_string(),
    })?;
    Ok(Settings { shared, lowering: Flags::new(builder), switches: told.switches })
}
