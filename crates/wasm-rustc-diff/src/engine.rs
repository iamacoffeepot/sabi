//! Runs a compiled corpus program inside Wasmtime, through the probe, and reads what it did.
//!
//! A compiled test program is never run natively. The probe (`probe.wat`) imports the program's three
//! exports, so one engine run observes the return value and the buffer of one instance.
//!
//! It runs the experiment's Wasmtime (`$RP/bin/wasmtime`) with the program runner's own settings
//! (`wasm-rustc-run settings --command-flags`, from the `wasm-rustc-run` built beside this binary), as every other place that runs a
//! compiled program does, so a program the runner would refuse or run differently cannot pass here.

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::observation::{Outcome, from_hex};

const PROBE_TEXT: &str = include_str!("probe.wat");

/// Bounds a program that never returns. A corpus program uses a few million units at most.
const FUEL_UNITS: u64 = 20_000_000_000;

pub struct Engine {
    probe: PathBuf,
    wasmtime: PathBuf,
    /// The runner's settings as Wasmtime command-line words (`wasm-rustc-run settings --command-flags`).
    settings: Vec<String>,
}

impl Engine {
    pub fn prepare(work: &Path) -> Result<Self, String> {
        let probe = work.join("probe.wat");
        fs::write(&probe, PROBE_TEXT).map_err(|error| format!("cannot write {}: {error}", probe.display()))?;
        // The experiment's layout, read by the tool and never by a program.
        let experiment =
            env::var_os("RP").ok_or("RP is not set: source $RP/bin/env.sh (wasm-rustc-diff runs $RP/bin/wasmtime)")?;
        let wasmtime = Path::new(&experiment).join("bin").join("wasmtime");
        let this_binary = env::current_exe().map_err(|error| format!("cannot find this binary: {error}"))?;
        let runner = this_binary.with_file_name("wasm-rustc-run");
        let asked = Command::new(&runner).args(["settings", "--command-flags"]).output().map_err(|error| {
            format!("cannot start {} (build wasm-rustc-run into the same target directory): {error}", runner.display())
        })?;
        if !asked.status.success() {
            let complaint = String::from_utf8_lossy(&asked.stderr);
            return Err(format!("{} settings --command-flags failed: {}", runner.display(), complaint.trim()));
        }
        let settings = String::from_utf8_lossy(&asked.stdout).split_whitespace().map(str::to_string).collect();
        Ok(Self { probe, wasmtime, settings })
    }

    /// The outcome of calling `rp_main` in a fresh instance of `module`.
    pub fn run(&self, module: &Path) -> Result<Outcome, String> {
        let mut preload = OsString::from("t=");
        preload.push(module);
        let output = Command::new(&self.wasmtime)
            .arg("run")
            .args(&self.settings)
            .args(["-W", &format!("fuel={FUEL_UNITS}")])
            .arg("--preload")
            .arg(preload)
            .arg(&self.probe)
            .output()
            .map_err(|error| format!("cannot start wasmtime: {error}"))?;

        let printed = String::from_utf8_lossy(&output.stdout);
        let complaint = String::from_utf8_lossy(&output.stderr);
        if output.status.success() {
            return returned(&printed);
        }
        if complaint.contains("all fuel consumed") {
            return Err(format!("ran out of fuel after {FUEL_UNITS} units; a corpus program must end"));
        }
        match complaint.lines().find_map(|line| line.split_once("wasm trap: ")) {
            Some((_, reason)) => Ok(Outcome::Trapped { reason: reason.trim().to_string() }),
            None => Err(format!("wasmtime failed without a trap: {}", complaint.trim())),
        }
    }
}

/// Reads the probe's two lines: `ret=<16 hex digits>` and `out=<hex bytes>`.
fn returned(printed: &str) -> Result<Outcome, String> {
    let mut lines = printed.lines();
    let value = lines.next().and_then(|line| line.strip_prefix("ret="));
    let buffer = lines.next().and_then(|line| line.strip_prefix("out="));
    let (Some(value), Some(buffer)) = (value, buffer) else {
        return Err(format!("the probe printed something else than `ret=` and `out=` lines: {printed}"));
    };
    let value = u64::from_str_radix(value, 16).map_err(|error| format!("the probe's ret is not hex: {error}"))?;
    Ok(Outcome::Returned { value, buffer: from_hex(buffer)? })
}
