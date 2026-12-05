//! Cranelift's shared settings from the unit's `flags`.

use super::EmitError;
use cranelift_codegen::settings::{self, Configurable, Flags};

/// Builds the shared flags: Cranelift's defaults, then each of the unit's settings by name.
pub(super) fn flags(settings: &[(String, String)]) -> Result<Flags, EmitError> {
    let mut builder = settings::builder();
    for (name, value) in settings {
        builder.set(name, value).map_err(|error| EmitError::Setting {
            name: name.clone(),
            value: value.clone(),
            reason: error.to_string(),
        })?;
    }
    Ok(Flags::new(builder))
}
