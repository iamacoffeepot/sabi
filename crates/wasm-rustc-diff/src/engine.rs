//! Runs a compiled corpus program inside embedded Wasmtime (`wasm_rustc_run::ProbeEngine`), under the
//! runner's exact deterministic engine settings.

use std::fs;
use std::path::Path;

use wasm_rustc_run::{ProbeEngine, ProbeOutcome};

use crate::observation::Outcome;

/// Bounds a program that never returns. A corpus program uses a few million units at most.
const FUEL_UNITS: u64 = 20_000_000_000;

pub struct Engine {
    inner: ProbeEngine,
}

impl Engine {
    pub fn prepare(_work: &Path) -> Result<Self, String> {
        let inner = ProbeEngine::new()?;
        Ok(Self { inner })
    }

    /// The outcome of calling `rp_main` in a fresh instance of `module`.
    pub fn run(&self, module: &Path) -> Result<Outcome, String> {
        let bytes = fs::read(module).map_err(|error| format!("cannot read {}: {error}", module.display()))?;
        match self.inner.run(&bytes, FUEL_UNITS)? {
            ProbeOutcome::Returned { value, buffer } => Ok(Outcome::Returned { value, buffer }),
            ProbeOutcome::Trapped { reason } => Ok(Outcome::Trapped { reason }),
        }
    }
}
