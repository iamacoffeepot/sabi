//! Stages crate source trees (including generated `OUT_DIR` files) and writes a pure, Cargo-free
//! `sabi.build_graph.v1` JSON document.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::Path;

use sabi_digest::Digest;

use super::build_script::{BuildScriptOutput, unit_key};
use super::cargo::{CargoGraph, HostRustc, base_package_env, crate_ident, escape_cfg_value};
use super::json::Value;
use super::proc_macro::BuiltProcMacro;

/// Virtual directory inside a crate's `SourceTree` where generated `build.rs` files live.
const STAGED_OUT_DIR_NAME: &str = "_sabi_out";

pub struct EmitOptions<'a> {
    pub target: &'a str,
    pub opt_level: &'a str,
    pub panic: Option<&'a str>,
    pub codegen_units: Option<u32>,
    /// `-C` and `-Z` flags for every crate, after the graph's own so that rustc and the link program take them
    /// over an earlier flag of the same name. A `-Z` flag is refused unless the crate may use unstable features,
    /// so any among them allows those for every crate.
    pub crate_flags: &'a [String],
    pub sysroot_libraries: Option<&'a str>,
    pub work_dir: &'a Path,
    pub out_dir: Option<&'a Path>,
}

fn copy_dir_filtered(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|error| format!("cannot create {}: {error}", dst.display()))?;
    let entries = fs::read_dir(src).map_err(|error| format!("cannot read {}: {error}", src.display()))?;
    for entry in entries {
        let entry = entry.map_err(|error| format!("reading {}: {error}", src.display()))?;
        let name = entry.file_name();
        if name == "target" || name == ".git" {
            continue;
        }
        let from = entry.path();
        let to = dst.join(&name);
        let file_type = entry.file_type().map_err(|error| format!("stat {}: {error}", from.display()))?;
        if file_type.is_dir() {
            copy_dir_filtered(&from, &to)?;
        } else if file_type.is_file() {
            fs::copy(&from, &to).map_err(|error| format!("copy {} to {}: {error}", from.display(), to.display()))?;
        } else if file_type.is_symlink() {
            let meta = fs::metadata(&from).map_err(|error| format!("stat symlink {}: {error}", from.display()))?;
            if meta.is_dir() {
                copy_dir_filtered(&from, &to)?;
            } else if meta.is_file() {
                fs::copy(&from, &to)
                    .map_err(|error| format!("copy {} to {}: {error}", from.display(), to.display()))?;
            }
        }
    }
    Ok(())
}

fn topo_target_units(graph: &CargoGraph, target: &str) -> Vec<usize> {
    fn visit(graph: &CargoGraph, target: &str, index: usize, seen: &mut BTreeSet<usize>, order: &mut Vec<usize>) {
        if seen.contains(&index) {
            return;
        }
        let unit = &graph.units[index];
        if unit.platform.as_deref() != Some(target) || unit.is_custom_build() || unit.is_doctest() {
            return;
        }
        seen.insert(index);
        for dep in &unit.dependencies {
            visit(graph, target, dep.index, seen, order);
        }
        order.push(index);
    }

    let mut seen = BTreeSet::new();
    let mut order = Vec::new();
    for &root in &graph.roots {
        visit(graph, target, root, &mut seen, &mut order);
    }
    order
}

/// Computes a checkout-independent identity for `-C metadata`: registry/git packages use Cargo's
/// `pkg_id` verbatim, while local path packages hash their workspace-relative manifest directory
/// plus package name and version so two checkouts of the same commit produce identical modules.
fn metadata_identity(unit: &super::cargo::CargoUnit, pkg: &super::cargo::PackageInfo, workspace_root: &Path) -> String {
    let base = if pkg.source.is_some() {
        unit.pkg_id.clone()
    } else {
        let manifest_dir = pkg.manifest_path.parent().unwrap_or_else(|| Path::new("."));
        let rel_dir =
            manifest_dir.strip_prefix(workspace_root).unwrap_or(manifest_dir).to_string_lossy().replace('\\', "/");
        format!("path:{rel_dir}#{}@{}", pkg.name, pkg.version)
    };
    if unit.mode == "build" {
        base
    } else {
        let mut target_kinds = unit.target_kinds.clone();
        target_kinds.sort();
        format!("{base}|{}|{}|{}", unit.mode, target_kinds.join("_"), unit.target_name)
    }
}

fn test_output_filename(unit: &super::cargo::CargoUnit, pkg: &super::cargo::PackageInfo) -> String {
    let pkg_ident = crate_ident(&pkg.name);
    let target_ident = crate_ident(&unit.target_name);
    if unit.target_kinds.iter().any(|kind| kind == "test") {
        format!("{pkg_ident}-{target_ident}.test.wasm")
    } else if unit.target_kinds.iter().any(|kind| kind == "bin") {
        if pkg_ident == target_ident {
            format!("{target_ident}-bin.test.wasm")
        } else {
            format!("{pkg_ident}-{target_ident}-bin.test.wasm")
        }
    } else {
        format!("{target_ident}.test.wasm")
    }
}

fn relative_root(src_dir: &Path, src_path: &Path) -> Result<String, String> {
    let real_dir = fs::canonicalize(src_dir).unwrap_or_else(|_| src_dir.to_path_buf());
    let real_file = fs::canonicalize(src_path).unwrap_or_else(|_| src_path.to_path_buf());
    let rel = real_file
        .strip_prefix(&real_dir)
        .map_err(|_| format!("{} is not inside {}", real_file.display(), real_dir.display()))?;
    Ok(rel.to_string_lossy().replace('\\', "/"))
}

/// Builds the JSON `Value` for `sabi.build_graph.v1` and stages crate source directories.
#[allow(clippy::too_many_lines, reason = "straight-line JSON assembly over Cargo units")]
pub fn build_graph_json(
    graph: &CargoGraph,
    host: &HostRustc,
    bs_results: &BTreeMap<usize, BuildScriptOutput>,
    pm_results: &BTreeMap<usize, BuiltProcMacro>,
    opts: &EmitOptions<'_>,
) -> Result<(Value, usize), String> {
    let order = topo_target_units(graph, opts.target);
    let mut idx_to_key: BTreeMap<usize, String> = BTreeMap::new();
    let mut crate_values = Vec::with_capacity(order.len());

    let self_contained = host.sysroot.join("lib/rustlib").join(opts.target).join("lib/self-contained");
    let crt1 = self_contained.join("crt1-command.o");
    let libc = self_contained.join("libc.a");
    let start_objects: Vec<Value> = if crt1.is_file() {
        vec![Value::Text(crt1.display().to_string())]
    } else {
        Vec::new()
    };
    let native_libraries: Vec<Value> = if libc.is_file() {
        vec![Value::Object(vec![
            ("name".to_string(), Value::Text("c".to_string())),
            ("path".to_string(), Value::Text(libc.display().to_string())),
        ])]
    } else {
        Vec::new()
    };

    let allows_unstable = opts.crate_flags.iter().any(|word| word == "-Z");
    let stage_root = opts.work_dir.join("stage");
    fs::create_dir_all(&stage_root).map_err(|error| format!("cannot create {}: {error}", stage_root.display()))?;

    for &index in &order {
        let unit = &graph.units[index];
        let pkg = graph.packages.get(&unit.pkg_id).ok_or_else(|| format!("missing package `{}`", unit.pkg_id))?;
        let cname = crate_ident(&unit.target_name);
        let bs_dep =
            unit.dependencies.iter().find(|dep| graph.units[dep.index].mode == "run-custom-build").map(|dep| dep.index);
        let bs_out = bs_dep.and_then(|dep_idx| bs_results.get(&dep_idx));

        let key = unit_key(unit, pkg);
        let src_dir = pkg.manifest_path.parent().unwrap_or_else(|| Path::new("."));
        let root = relative_root(src_dir, &unit.src_path)?;

        let staged = stage_root.join(&key);
        let has_out = if let Some(out_dir) = bs_out.and_then(|out| out.out_dir.as_deref()) {
            if staged.exists() {
                fs::remove_dir_all(&staged).map_err(|error| format!("cannot clear {}: {error}", staged.display()))?;
            }
            copy_dir_filtered(src_dir, &staged)?;
            copy_dir_filtered(out_dir, &staged.join(STAGED_OUT_DIR_NAME))?;
            true
        } else {
            if !staged.is_dir() {
                copy_dir_filtered(src_dir, &staged)?;
            }
            false
        };
        let source_dir = staged;
        idx_to_key.insert(index, key.clone());

        let mut flags = vec!["--crate-name".to_string(), cname.clone(), "--edition".to_string(), unit.edition.clone()];
        if unit.is_test() {
            flags.push("--test".to_string());
        } else {
            for kind in &unit.crate_types {
                flags.push("--crate-type".to_string());
                flags.push(kind.clone());
            }
        }
        flags.extend([
            "-C".to_string(),
            format!("opt-level={}", opts.opt_level),
            "-C".to_string(),
            "embed-bitcode=no".to_string(),
            "-C".to_string(),
            "strip=debuginfo".to_string(),
        ]);
        if let Some(panic) = opts.panic {
            flags.push("-C".to_string());
            flags.push(format!("panic={panic}"));
        }
        if let Some(cgus) = opts.codegen_units {
            flags.push("-C".to_string());
            flags.push(format!("codegen-units={cgus}"));
        }
        flags.extend(opts.crate_flags.iter().cloned());
        let meta_id = metadata_identity(unit, pkg, &graph.workspace_root);
        let meta_hash = Digest::of(meta_id.as_bytes()).to_string();
        flags.push("-C".to_string());
        flags.push(format!("metadata={}", &meta_hash[..16]));

        for feat in &unit.features {
            flags.push("--cfg".to_string());
            flags.push(format!("feature=\"{}\"", escape_cfg_value(feat)));
        }
        flags.push("--check-cfg".to_string());
        flags.push("cfg(docsrs,test)".to_string());
        let declared_features: Vec<String> =
            pkg.features.iter().map(|feat| format!("\"{}\"", escape_cfg_value(feat))).collect();
        flags.push("--check-cfg".to_string());
        flags.push(format!("cfg(feature, values({}))", declared_features.join(", ")));

        if let Some(script_out) = bs_out {
            for cfg in &script_out.cfgs {
                flags.push("--cfg".to_string());
                flags.push(cfg.clone());
            }
            for check_cfg in &script_out.check_cfgs {
                flags.push("--check-cfg".to_string());
                flags.push(check_cfg.clone());
            }
        }
        let is_member = graph.workspace_members.contains(&unit.pkg_id);
        if !is_member {
            flags.push("--cap-lints".to_string());
            flags.push("allow".to_string());
        }
        flags.push("--target".to_string());
        flags.push(opts.target.to_string());

        let mut env_map = base_package_env(pkg, &cname, is_member);
        let staged_out_virtual = format!("/{STAGED_OUT_DIR_NAME}");
        if let Some(script_out) = bs_out {
            let host_out = script_out.out_dir.as_deref().map(|dir| dir.to_string_lossy().into_owned());
            for (env_key, env_val) in &script_out.env {
                let value = host_out.as_deref().map_or_else(
                    || env_val.clone(),
                    |prefix| rewrite_out_dir_prefix(env_val, prefix, &staged_out_virtual),
                );
                env_map.insert(env_key.clone(), value);
            }
        }
        if has_out {
            env_map.insert("OUT_DIR".to_string(), staged_out_virtual);
        }

        let mut deps_json = Vec::new();
        let mut pm_deps_json = Vec::new();
        for dep in &unit.dependencies {
            let dep_unit = &graph.units[dep.index];
            if dep_unit.is_custom_build() {
                continue;
            }
            if let Some(pm) = pm_results.get(&dep.index) {
                pm_deps_json.push(Value::Object(vec![
                    ("extern_name".to_string(), Value::Text(dep.extern_crate_name.clone())),
                    ("proc_macro_id".to_string(), Value::Text(pm.id.clone())),
                ]));
            } else if let Some(dep_key) = idx_to_key.get(&dep.index) {
                deps_json.push(Value::Object(vec![
                    ("extern_name".to_string(), Value::Text(dep.extern_crate_name.clone())),
                    ("id".to_string(), Value::Text(dep_key.clone())),
                ]));
            }
        }

        let mut entry = vec![
            ("id".to_string(), Value::Text(key)),
            ("crate_name".to_string(), Value::Text(cname.clone())),
            ("source_dir".to_string(), Value::Text(source_dir.display().to_string())),
            ("root".to_string(), Value::Text(root)),
            ("flags".to_string(), Value::List(flags.into_iter().map(Value::Text).collect())),
            ("env".to_string(), Value::Object(env_map.into_iter().map(|(k, v)| (k, Value::Text(v))).collect())),
            ("allow_unstable_features".to_string(), Value::Bool(allows_unstable)),
            ("deps".to_string(), Value::List(deps_json)),
            ("proc_macro_deps".to_string(), Value::List(pm_deps_json)),
        ];
        if let Some(dir) = opts.out_dir {
            if unit.is_test() {
                let out_wasm = dir.join(test_output_filename(unit, pkg));
                entry.push(("out_module".to_string(), Value::Text(out_wasm.display().to_string())));
            } else if unit.is_bin() {
                let out_wasm = dir.join(format!("{cname}.wasm"));
                entry.push(("out_module".to_string(), Value::Text(out_wasm.display().to_string())));
            }
        }
        crate_values.push(Value::Object(entry));
    }

    let proc_macros_json: Vec<Value> = pm_results
        .values()
        .map(|pm| {
            Value::Object(vec![
                ("id".to_string(), Value::Text(pm.id.clone())),
                ("crate_name".to_string(), Value::Text(pm.crate_name.clone())),
                ("metadata_path".to_string(), Value::Text(pm.metadata_path.display().to_string())),
                ("program_digest".to_string(), Value::Text(pm.program_digest.clone())),
            ])
        })
        .collect();

    let mut root_fields = vec![
        ("schema".to_string(), Value::Text("sabi.build_graph.v1".to_string())),
        ("target".to_string(), Value::Text(opts.target.to_string())),
    ];
    if let Some(libs) = opts.sysroot_libraries {
        root_fields.push(("sysroot_libraries".to_string(), Value::Text(libs.to_string())));
    }
    root_fields.push(("start_objects".to_string(), Value::List(start_objects)));
    root_fields.push(("native_libraries".to_string(), Value::List(native_libraries.clone())));
    root_fields.push(("archives".to_string(), Value::List(native_libraries)));
    root_fields.push(("proc_macros".to_string(), Value::List(proc_macros_json)));
    root_fields.push(("crates".to_string(), Value::List(crate_values)));

    Ok((Value::Object(root_fields), order.len()))
}

/// Rewrites host `OUT_DIR` paths emitted through `cargo:rustc-env=...` (such as `ISLE_DIR`) to the
/// staged virtual path inside the crate's `SourceTree`.
fn rewrite_out_dir_prefix(value: &str, host_prefix: &str, virtual_prefix: &str) -> String {
    let trimmed_prefix = host_prefix.trim_end_matches(['/', '\\']);
    if value == host_prefix || value == trimmed_prefix {
        return virtual_prefix.to_string();
    }
    if let Some(rest) = value.strip_prefix(trimmed_prefix)
        && (rest.starts_with('/') || rest.starts_with('\\'))
    {
        return format!("{virtual_prefix}{}", rest.replace('\\', "/"));
    }
    value.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::graph::cargo::{CargoUnit, PackageInfo};
    use std::path::PathBuf;

    fn dummy_unit(pkg_id: &str) -> CargoUnit {
        CargoUnit {
            pkg_id: pkg_id.to_owned(),
            target_name: "demo".to_owned(),
            target_kinds: vec!["bin".to_owned()],
            crate_types: vec!["bin".to_owned()],
            edition: "2024".to_owned(),
            src_path: PathBuf::from("/tmp/a/app/src/main.rs"),
            platform: None,
            mode: "build".to_owned(),
            features: Vec::new(),
            dependencies: Vec::new(),
        }
    }

    fn dummy_pkg(manifest: &str, source: Option<&str>) -> PackageInfo {
        PackageInfo {
            name: "demo".to_owned(),
            version: "0.1.0".to_owned(),
            source: source.map(str::to_owned),
            manifest_path: PathBuf::from(manifest),
            authors: Vec::new(),
            description: String::new(),
            homepage: String::new(),
            repository: String::new(),
            license: String::new(),
            license_file: String::new(),
            rust_version: String::new(),
            readme: String::new(),
            links: None,
            features: Vec::new(),
        }
    }

    #[test]
    fn path_package_metadata_identity_is_checkout_independent() {
        let unit_a = dummy_unit("path+file:///tmp/checkout-a/crates/app#demo@0.1.0");
        let pkg_a = dummy_pkg("/tmp/checkout-a/crates/app/Cargo.toml", None);
        let unit_b = dummy_unit("path+file:///var/other-path/crates/app#demo@0.1.0");
        let pkg_b = dummy_pkg("/var/other-path/crates/app/Cargo.toml", None);

        let id_a = metadata_identity(&unit_a, &pkg_a, Path::new("/tmp/checkout-a"));
        let id_b = metadata_identity(&unit_b, &pkg_b, Path::new("/var/other-path"));
        assert_eq!(id_a, "path:crates/app#demo@0.1.0");
        assert_eq!(id_a, id_b);

        let reg_unit = dummy_unit("registry+https://github.com/rust-lang/crates.io-index#memchr@2.8.0");
        let reg_pkg =
            dummy_pkg("/cargo/memchr-2.8.0/Cargo.toml", Some("registry+https://github.com/rust-lang/crates.io-index"));
        assert_eq!(metadata_identity(&reg_unit, &reg_pkg, Path::new("/tmp/checkout-a")), reg_unit.pkg_id);
    }

    #[test]
    fn test_units_have_distinct_keys_metadata_and_output_names() {
        let mut pkg = dummy_pkg("/tmp/ws/crates/my-crate/Cargo.toml", None);
        pkg.name = "my-crate".to_owned();

        let mut lib_build = dummy_unit("path+file:///tmp/ws/crates/my-crate#my-crate@0.1.0");
        lib_build.target_name = "my_crate".to_owned();
        lib_build.target_kinds = vec!["lib".to_owned()];
        lib_build.crate_types = vec!["lib".to_owned()];

        let mut lib_test = lib_build.clone();
        lib_test.mode = "test".to_owned();

        let mut bin_test = lib_test.clone();
        bin_test.target_name = "my-crate".to_owned();
        bin_test.target_kinds = vec!["bin".to_owned()];
        bin_test.crate_types = vec!["bin".to_owned()];

        let mut int_test = lib_test.clone();
        int_test.target_name = "smoke".to_owned();
        int_test.target_kinds = vec!["test".to_owned()];
        int_test.crate_types = vec!["bin".to_owned()];

        assert_ne!(unit_key(&lib_build, &pkg), unit_key(&lib_test, &pkg));
        assert_ne!(unit_key(&lib_test, &pkg), unit_key(&bin_test, &pkg));
        assert_ne!(unit_key(&lib_test, &pkg), unit_key(&int_test, &pkg));
        assert_ne!(
            metadata_identity(&lib_build, &pkg, Path::new("/tmp/ws")),
            metadata_identity(&lib_test, &pkg, Path::new("/tmp/ws"))
        );

        assert_eq!(test_output_filename(&lib_test, &pkg), "my_crate.test.wasm");
        assert_eq!(test_output_filename(&bin_test, &pkg), "my_crate-bin.test.wasm");
        assert_eq!(test_output_filename(&int_test, &pkg), "my_crate-smoke.test.wasm");
    }

    #[test]
    fn rewrites_host_out_dir_env_values_to_virtual_path() {
        let host = "/tmp/work/build-scripts/out-foo";
        assert_eq!(rewrite_out_dir_prefix(host, host, "/_sabi_out"), "/_sabi_out");
        assert_eq!(
            rewrite_out_dir_prefix("/tmp/work/build-scripts/out-foo/isle_numerics.rs", host, "/_sabi_out"),
            "/_sabi_out/isle_numerics.rs"
        );
        assert_eq!(
            rewrite_out_dir_prefix("/tmp/work/build-scripts/out-foobar/x.rs", host, "/_sabi_out"),
            "/tmp/work/build-scripts/out-foobar/x.rs"
        );
        assert_eq!(rewrite_out_dir_prefix("plain-value", host, "/_sabi_out"), "plain-value");
    }
}
