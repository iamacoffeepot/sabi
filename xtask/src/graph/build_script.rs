//! Compiles host `build.rs` dependencies and executes custom build scripts needed by target units,
//! capturing `--cfg`, `--check-cfg`, `cargo::rustc-env`, and `OUT_DIR` files.

use std::collections::{BTreeMap, BTreeSet};
use std::env::consts::{DLL_PREFIX, DLL_SUFFIX};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use sabi_digest::Digest;

use super::cargo::{
    CargoGraph, CargoUnit, HostRustc, PackageInfo, base_package_env, crate_ident, escape_cfg_value, run_capture,
};

#[derive(Debug, Clone, Default)]
pub struct BuildScriptOutput {
    pub cfgs: Vec<String>,
    pub check_cfgs: Vec<String>,
    pub env: BTreeMap<String, String>,
    pub out_dir: Option<PathBuf>,
}

/// Computes a deterministic, path-safe identifier for one Cargo unit.
pub fn unit_key(unit: &CargoUnit, pkg: &PackageInfo) -> String {
    let cname = crate_ident(&unit.target_name);
    let mut kinds = unit.crate_types.clone();
    kinds.sort();
    let mut feats = unit.features.clone();
    feats.sort();
    let ver = pkg.version.replace(['.', '-', '+'], "_");
    let mut sig = format!("{}|{cname}|{}|{}", unit.pkg_id, kinds.join("_"), feats.join(","));
    if unit.mode != "build" {
        let mut target_kinds = unit.target_kinds.clone();
        target_kinds.sort();
        sig.push('|');
        sig.push_str(&unit.mode);
        sig.push('|');
        sig.push_str(&target_kinds.join("_"));
    }
    if unit.profile.panic != "unwind" {
        // `cargo test` builds a library once for the tests, which unwind, and once for a program that aborts.
        sig.push_str("|panic=");
        sig.push_str(&unit.profile.panic);
    }
    let hash = Digest::of(sig.as_bytes()).to_string();
    if unit.is_test() {
        format!("{cname}_test_{ver}_{}", &hash[..8])
    } else {
        format!("{cname}_{ver}_{}", &hash[..8])
    }
}

/// Parses `cargo::` and legacy `cargo:` instructions emitted on a build script's stdout.
pub fn parse_build_script_stdout(stdout: &str, out_dir: Option<PathBuf>) -> BuildScriptOutput {
    let mut output = BuildScriptOutput { out_dir, ..BuildScriptOutput::default() };
    for line in stdout.lines() {
        let body = if let Some(rest) = line.strip_prefix("cargo::") {
            rest
        } else if let Some(rest) = line.strip_prefix("cargo:") {
            rest
        } else {
            continue;
        };
        if let Some(cfg) = body.strip_prefix("rustc-cfg=") {
            output.cfgs.push(cfg.to_string());
        } else if let Some(check_cfg) = body.strip_prefix("rustc-check-cfg=") {
            output.check_cfgs.push(check_cfg.to_string());
        } else if let Some(kv) = body.strip_prefix("rustc-env=")
            && let Some((key, value)) = kv.split_once('=')
        {
            output.env.insert(key.to_string(), value.to_string());
        }
    }
    output
}

struct Runner<'a> {
    graph: &'a CargoGraph,
    host: &'a HostRustc,
    target: &'a str,
    /// The level every target script is told in place of its profile's, when the command line gave one.
    opt_level: Option<&'a str>,
    bs_dir: PathBuf,
    deps_dir: PathBuf,
    host_compiled: BTreeMap<usize, PathBuf>,
    results: BTreeMap<usize, BuildScriptOutput>,
}

impl Runner<'_> {
    fn ensure_host_unit(&mut self, index: usize) -> Result<PathBuf, String> {
        if let Some(existing) = self.host_compiled.get(&index) {
            return Ok(existing.clone());
        }
        let unit = self.graph.units[index].clone();
        let pkg =
            self.graph.packages.get(&unit.pkg_id).ok_or_else(|| format!("missing package `{}`", unit.pkg_id))?.clone();
        let cname = crate_ident(&unit.target_name);

        let mut ext_args = Vec::new();
        let mut bs_out: Option<BuildScriptOutput> = None;
        for dep in &unit.dependencies {
            let dep_unit = &self.graph.units[dep.index];
            if dep_unit.mode == "run-custom-build" {
                bs_out = Some(self.run_script_unit(dep.index)?);
            } else {
                let artifact = self.ensure_host_unit(dep.index)?;
                ext_args.push("--extern".to_string());
                ext_args.push(format!("{}={}", dep.extern_crate_name, artifact.display()));
            }
        }

        let key = unit_key(&unit, &pkg);
        let out_dir = self.bs_dir.join(&key);
        fs::create_dir_all(&out_dir).map_err(|error| format!("cannot create {}: {error}", out_dir.display()))?;
        let is_bin = unit.is_bin();
        let out_path = if is_bin {
            out_dir.join(&cname)
        } else if unit.is_proc_macro() {
            out_dir.join(format!("{DLL_PREFIX}{cname}_{key}{DLL_SUFFIX}"))
        } else {
            out_dir.join(format!("lib{cname}_{key}.rlib"))
        };

        let manifest_dir = pkg.manifest_path.parent().unwrap_or_else(|| Path::new("."));
        let mut cmd = Command::new(&self.host.rustc);
        cmd.current_dir(manifest_dir)
            .arg(&unit.src_path)
            .args(["--crate-name", &cname, "--edition", &unit.edition])
            .args(["-C", &format!("metadata={key}"), "-C", &format!("extra-filename=-{key}")])
            .args(["-L", &format!("dependency={}", self.deps_dir.display())])
            .args(["--cap-lints", "allow"])
            .arg("-o")
            .arg(&out_path);
        for kind in &unit.crate_types {
            cmd.args(["--crate-type", kind]);
        }
        if unit.is_proc_macro() {
            cmd.args(["--extern", "proc_macro"]);
        }
        for feat in &unit.features {
            cmd.args(["--cfg", &format!("feature=\"{}\"", escape_cfg_value(feat))]);
        }
        cmd.args(&ext_args);

        let is_member = self.graph.workspace_members.contains(&unit.pkg_id);
        for (key, value) in base_package_env(&pkg, &cname, is_member) {
            cmd.env(key, value);
        }
        cmd.env("CARGO_MANIFEST_DIR", manifest_dir);
        if let Some(script_out) = bs_out {
            for cfg in &script_out.cfgs {
                cmd.args(["--cfg", cfg]);
            }
            for check_cfg in &script_out.check_cfgs {
                cmd.args(["--check-cfg", check_cfg]);
            }
            for (key, value) in &script_out.env {
                cmd.env(key, value);
            }
            if let Some(dir) = &script_out.out_dir {
                cmd.env("OUT_DIR", dir);
            }
        }

        run_capture(&mut cmd, &format!("rustc host build-script unit {cname}"))?;
        if !is_bin && let Some(file_name) = out_path.file_name() {
            let dst = self.deps_dir.join(file_name);
            fs::copy(&out_path, &dst).map_err(|error| format!("cannot copy {}: {error}", dst.display()))?;
        }
        self.host_compiled.insert(index, out_path.clone());
        Ok(out_path)
    }

    fn run_script_unit(&mut self, run_index: usize) -> Result<BuildScriptOutput, String> {
        if let Some(existing) = self.results.get(&run_index) {
            return Ok(existing.clone());
        }
        let unit = self.graph.units[run_index].clone();
        let pkg =
            self.graph.packages.get(&unit.pkg_id).ok_or_else(|| format!("missing package `{}`", unit.pkg_id))?.clone();
        let compile_dep = unit
            .dependencies
            .iter()
            .find(|dep| self.graph.units[dep.index].mode == "build")
            .ok_or_else(|| format!("run-custom-build for `{}` has no build unit", pkg.name))?
            .index;
        let exe = self.ensure_host_unit(compile_dep)?;

        let key = unit_key(&unit, &pkg);
        let out_dir = self.bs_dir.join(format!("out-{key}"));
        if out_dir.exists() {
            fs::remove_dir_all(&out_dir).map_err(|error| format!("cannot clear {}: {error}", out_dir.display()))?;
        }
        fs::create_dir_all(&out_dir).map_err(|error| format!("cannot create {}: {error}", out_dir.display()))?;

        let is_target_script = unit.platform.as_deref() == Some(self.target);
        let manifest_dir = pkg.manifest_path.parent().unwrap_or_else(|| Path::new("."));
        let is_member = self.graph.workspace_members.contains(&unit.pkg_id);

        let mut cmd = Command::new(&exe);
        cmd.current_dir(manifest_dir);
        for (env_key, env_val) in base_package_env(&pkg, &crate_ident(&pkg.name), is_member) {
            cmd.env(env_key, env_val);
        }
        cmd.env("CARGO_MANIFEST_DIR", manifest_dir)
            .env("CARGO_MANIFEST_PATH", &pkg.manifest_path)
            .env("OUT_DIR", &out_dir)
            .env("HOST", &self.host.host_triple)
            .env(
                "TARGET",
                if is_target_script {
                    self.target
                } else {
                    &self.host.host_triple
                },
            )
            .env(
                "OPT_LEVEL",
                match self.opt_level {
                    Some(level) if is_target_script => level,
                    _ => &unit.profile.opt_level,
                },
            )
            .env("DEBUG", (unit.profile.debug_info != "0").to_string())
            .env(
                "PROFILE",
                if is_target_script {
                    "release"
                } else {
                    "debug"
                },
            )
            .env("NUM_JOBS", "1")
            .env("RUSTC", &self.host.rustc)
            .env("CARGO", &self.host.cargo);

        for feat in &unit.features {
            let key_name = format!("CARGO_FEATURE_{}", feat.to_ascii_uppercase().replace('-', "_"));
            cmd.env(key_name, "1");
        }
        let script_cfgs = if is_target_script {
            &self.host.target_cfgs
        } else {
            &self.host.host_cfgs
        };
        for (cfg_key, values) in script_cfgs {
            let env_name = format!("CARGO_CFG_{}", cfg_key.to_ascii_uppercase().replace('-', "_"));
            cmd.env(env_name, values.join(","));
        }
        if let Some(links) = &pkg.links {
            cmd.env("CARGO_MANIFEST_LINKS", links);
        }

        let stdout = run_capture(&mut cmd, &format!("build.rs for {}@{}", pkg.name, pkg.version))?;
        let has_files = fs::read_dir(&out_dir)
            .map_err(|error| format!("cannot read {}: {error}", out_dir.display()))?
            .next()
            .is_some();
        let parsed = parse_build_script_stdout(
            &stdout,
            if has_files {
                Some(out_dir)
            } else {
                None
            },
        );
        let _ = writeln!(
            io::stdout(),
            "build-script pkg={}@{} cfgs={} check_cfgs={} env={} out_files={has_files}",
            pkg.name,
            pkg.version,
            parsed.cfgs.len(),
            parsed.check_cfgs.len(),
            parsed.env.len()
        );
        self.results.insert(run_index, parsed.clone());
        Ok(parsed)
    }
}

/// Compiles and runs all custom build scripts required by target units in `graph`.
pub fn run_needed_build_scripts(
    graph: &CargoGraph,
    host: &HostRustc,
    target: &str,
    opt_level: Option<&str>,
    work_dir: &Path,
) -> Result<BTreeMap<usize, BuildScriptOutput>, String> {
    let bs_dir = work_dir.join("build-scripts");
    let deps_dir = bs_dir.join("deps");
    fs::create_dir_all(&deps_dir).map_err(|error| format!("cannot create {}: {error}", deps_dir.display()))?;

    let mut needed = BTreeSet::new();
    for unit in &graph.units {
        if unit.is_built_for(target) {
            for dep in &unit.dependencies {
                if graph.units[dep.index].mode == "run-custom-build" {
                    needed.insert(dep.index);
                }
            }
        }
    }

    let mut runner = Runner {
        graph,
        host,
        target,
        opt_level,
        bs_dir,
        deps_dir,
        host_compiled: BTreeMap::new(),
        results: BTreeMap::new(),
    };
    for run_index in needed {
        runner.run_script_unit(run_index)?;
    }
    Ok(runner.results)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_new_and_legacy_cargo_directives() {
        let stdout = "\
cargo::rustc-cfg=has_std\n\
cargo:rustc-cfg=feature=\"extra\"\n\
cargo::rustc-check-cfg=cfg(has_std)\n\
cargo::rustc-env=FOO=bar=baz\n\
cargo:rerun-if-changed=build.rs\n\
plain log line\n";
        let out = parse_build_script_stdout(stdout, None);
        assert_eq!(out.cfgs, vec!["has_std", "feature=\"extra\""]);
        assert_eq!(out.check_cfgs, vec!["cfg(has_std)"]);
        assert_eq!(out.env.get("FOO").map(String::as_str), Some("bar=baz"));
    }
}
