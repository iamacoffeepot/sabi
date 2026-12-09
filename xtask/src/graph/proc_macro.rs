//! Builds `proc-macro` crates in the Cargo unit graph into WASI macro programs via
//! `tools/pipeline-macro-program.sh` and stores each module in the store.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use sabi_contracts::Module;
use sabi_store::Store;

use super::cargo::{CargoGraph, base_package_env, crate_ident, escape_cfg_value, run_capture};
use super::json::quote_str;

#[derive(Debug, Clone)]
pub struct BuiltProcMacro {
    pub id: String,
    pub crate_name: String,
    pub metadata_path: PathBuf,
    pub program_digest: String,
}

fn parse_macro_output(stdout: &str) -> Option<(PathBuf, PathBuf)> {
    for line in stdout.lines() {
        let Some(rest) = line.strip_prefix("built macro-program=") else {
            continue;
        };
        let mut program_path = None;
        let mut metadata_path = None;
        for (index, word) in rest.split_whitespace().enumerate() {
            if index == 0 {
                program_path = Some(PathBuf::from(word));
            } else if let Some(path) = word.strip_prefix("metadata=") {
                metadata_path = Some(PathBuf::from(path));
            }
        }
        if let (Some(prog), Some(meta)) = (program_path, metadata_path) {
            return Some((prog, meta));
        }
    }
    None
}

fn reachable_proc_macros(graph: &CargoGraph) -> BTreeSet<usize> {
    let mut found = BTreeSet::new();
    let mut visited = BTreeSet::new();
    let mut stack = graph.roots.clone();
    while let Some(idx) = stack.pop() {
        if !visited.insert(idx) {
            continue;
        }
        let unit = &graph.units[idx];
        if unit.is_custom_build() || unit.is_doctest() {
            continue;
        }
        if unit.is_proc_macro() {
            found.insert(idx);
            continue;
        }
        for dep in &unit.dependencies {
            stack.push(dep.index);
        }
    }
    found
}

/// Builds every proc-macro unit in `graph` into a standalone WASI macro program and admits it to `store`.
pub fn build_proc_macros(
    graph: &CargoGraph,
    work_dir: &Path,
    repo_root: &Path,
    programs_file: &Path,
    store: &Store,
    toolchain: Option<&str>,
) -> Result<BTreeMap<usize, BuiltProcMacro>, String> {
    let macro_script = repo_root.join("tools/pipeline-macro-program.sh");
    let mut built = BTreeMap::new();

    for index in reachable_proc_macros(graph) {
        let unit = &graph.units[index];
        if !macro_script.is_file() {
            return Err(format!("missing proc-macro builder script {}", macro_script.display()));
        }
        let pkg = graph.packages.get(&unit.pkg_id).ok_or_else(|| format!("missing package `{}`", unit.pkg_id))?;
        let cname = crate_ident(&unit.target_name);
        let pm_work = work_dir.join("macros").join(&cname);
        let libs_ws = pm_work.join("libs-ws");
        let libs_src = libs_ws.join("src");
        fs::create_dir_all(&libs_src).map_err(|error| format!("cannot create {}: {error}", libs_src.display()))?;
        fs::write(libs_src.join("lib.rs"), "")
            .map_err(|error| format!("cannot write {}/lib.rs: {error}", libs_src.display()))?;

        let mut dep_lines = Vec::new();
        let mut entry_externs = Vec::new();
        for dep in &unit.dependencies {
            let dep_unit = &graph.units[dep.index];
            if dep_unit.is_custom_build() {
                continue;
            }
            let dep_pkg = graph
                .packages
                .get(&dep_unit.pkg_id)
                .ok_or_else(|| format!("missing proc-macro dep `{}`", dep_unit.pkg_id))?;
            let feats: Vec<String> = dep_unit.features.iter().map(|feat| quote_str(feat)).collect();
            let feats_list = format!("[{}]", feats.join(", "));
            if dep_pkg.source.as_deref().is_some_and(|src| src.starts_with("registry+")) {
                dep_lines.push(format!(
                    "{} = {{ version = \"={}\", default-features = false, features = {feats_list} }}",
                    dep_pkg.name, dep_pkg.version
                ));
            } else {
                let dep_dir = dep_pkg.manifest_path.parent().unwrap_or_else(|| Path::new("."));
                dep_lines.push(format!(
                    "{} = {{ path = {}, default-features = false, features = {feats_list} }}",
                    dep_pkg.name,
                    quote_str(&dep_dir.display().to_string())
                ));
            }
            entry_externs.push(dep.extern_crate_name.clone());
        }

        let manifest = format!(
            "[package]\nname = \"pm-libs-{cname}\"\nversion = \"0.0.0\"\nedition = \"2021\"\n\n[workspace]\n\n[dependencies]\n{}\n",
            dep_lines.join("\n")
        );
        fs::write(libs_ws.join("Cargo.toml"), manifest)
            .map_err(|error| format!("cannot write {}/Cargo.toml: {error}", libs_ws.display()))?;

        let ws_lock = graph.workspace_root.join("Cargo.lock");
        if ws_lock.is_file() {
            let _ = fs::copy(&ws_lock, libs_ws.join("Cargo.lock"));
        }

        let mut cmd = Command::new(&macro_script);
        cmd.env("SABI_STORE", store.root())
            .env("SABI_MACRO_WORK", pm_work.join("build"))
            .arg(&cname)
            .arg(&unit.src_path)
            .arg(&unit.edition)
            .arg("--programs")
            .arg(programs_file)
            .arg("--libraries-of")
            .arg(&libs_ws)
            .arg(format!("pm-libs-{cname}"));
        if let Some(tc) = toolchain {
            cmd.env("RUSTUP_TOOLCHAIN", tc);
        }
        for ext in &entry_externs {
            cmd.args(["--entry-extern", ext]);
        }
        for (key, value) in base_package_env(pkg, &cname, false) {
            cmd.args(["--env", &format!("{key}={value}")]);
        }
        for feat in &unit.features {
            cmd.args(["--rustc-arg", "--cfg", "--rustc-arg", &format!("feature=\"{}\"", escape_cfg_value(feat))]);
        }

        let started = Instant::now();
        let stdout = run_capture(&mut cmd, &format!("pipeline-macro-program.sh for {}@{}", pkg.name, pkg.version))?;
        let wall_millis = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let (program_path, metadata_path) = parse_macro_output(&stdout).ok_or_else(|| {
            format!("pipeline-macro-program.sh for `{cname}` produced no `built macro-program=` line")
        })?;
        let module_bytes =
            fs::read(&program_path).map_err(|error| format!("cannot read {}: {error}", program_path.display()))?;
        let program_ref = store.put_kind(&Module(module_bytes)).map_err(|error| error.to_string())?;
        let program_digest = program_ref.digest().to_string();
        let id = format!("{}@{}", pkg.name, pkg.version);
        let _ = writeln!(
            io::stdout(),
            "proc-macro id={id} crate={cname} program={program_digest} wall_millis={wall_millis}"
        );
        built.insert(index, BuiltProcMacro { id, crate_name: cname, metadata_path, program_digest });
    }

    Ok(built)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_macro_builder_output_line() {
        let stdout = "noise\nbuilt macro-program=/work/p.wasm bytes=123 metadata=/work/p.rmeta\n";
        let (prog, meta) = parse_macro_output(stdout).expect("parsed");
        assert_eq!(prog, PathBuf::from("/work/p.wasm"));
        assert_eq!(meta, PathBuf::from("/work/p.rmeta"));
    }
}
