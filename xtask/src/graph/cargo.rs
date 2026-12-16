//! Queries Cargo (`cargo build --unit-graph` and `cargo metadata`) and `rustc` without compiling any
//! target crate through Cargo.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::json::{self, Value};
use super::profile::Profile;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphMode {
    Build,
    Test,
}

#[derive(Debug, Clone)]
pub struct PackageInfo {
    pub name: String,
    pub version: String,
    pub source: Option<String>,
    pub manifest_path: PathBuf,
    pub authors: Vec<String>,
    pub description: String,
    pub homepage: String,
    pub repository: String,
    pub license: String,
    pub license_file: String,
    pub rust_version: String,
    pub readme: String,
    pub links: Option<String>,
    pub features: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct UnitDep {
    pub index: usize,
    pub extern_crate_name: String,
}

#[derive(Debug, Clone)]
pub struct CargoUnit {
    pub pkg_id: String,
    pub target_name: String,
    pub target_kinds: Vec<String>,
    pub crate_types: Vec<String>,
    pub edition: String,
    pub src_path: PathBuf,
    pub platform: Option<String>,
    pub mode: String,
    pub features: Vec<String>,
    pub profile: Profile,
    pub dependencies: Vec<UnitDep>,
}

impl CargoUnit {
    pub fn is_custom_build(&self) -> bool {
        self.target_kinds.iter().any(|kind| kind == "custom-build")
    }

    pub fn is_proc_macro(&self) -> bool {
        self.target_kinds.iter().any(|kind| kind == "proc-macro")
    }

    pub fn is_bin(&self) -> bool {
        self.crate_types.iter().any(|kind| kind == "bin")
    }

    pub fn is_test(&self) -> bool {
        self.mode == "test"
    }

    pub fn is_doctest(&self) -> bool {
        self.mode == "doctest"
    }

    /// Whether the pipeline compiles this unit for `target`, rather than the host running or skipping it.
    pub fn is_built_for(&self, target: &str) -> bool {
        self.platform.as_deref() == Some(target) && !self.is_custom_build() && !self.is_doctest()
    }
}

#[derive(Debug, Clone)]
pub struct CargoGraph {
    pub units: Vec<CargoUnit>,
    pub roots: Vec<usize>,
    pub packages: BTreeMap<String, PackageInfo>,
    pub workspace_members: BTreeSet<String>,
    pub workspace_root: PathBuf,
}

#[derive(Debug, Clone)]
pub struct HostRustc {
    pub rustc: PathBuf,
    pub cargo: PathBuf,
    pub host_triple: String,
    pub sysroot: PathBuf,
    pub host_cfgs: BTreeMap<String, Vec<String>>,
    pub target_cfgs: BTreeMap<String, Vec<String>>,
}

/// Runs a subprocess and returns stdout on success, or an error with trailing stderr on failure.
pub fn run_capture(command: &mut Command, label: &str) -> Result<String, String> {
    let output = command.output().map_err(|error| format!("failed to run {label}: {error}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = stderr.chars().rev().take(3000).collect::<String>().chars().rev().collect::<String>();
        return Err(format!("{label} failed ({}):\n{tail}", output.status));
    }
    String::from_utf8(output.stdout).map_err(|error| format!("{label} wrote non-UTF-8 stdout: {error}"))
}

/// Resolves the host `rustc` binary (preferring an explicit `--rustc`, `RUSTC`, or `rustc` on `PATH`),
/// its host triple, sysroot, and `--print=cfg --target <target>`.
pub fn inspect_host_rustc(rustc_override: Option<&Path>, target: &str) -> Result<HostRustc, String> {
    let rustc = rustc_override
        .map(Path::to_path_buf)
        .or_else(|| env::var_os("RUSTC").map(PathBuf::from))
        .unwrap_or_else(|| PathBuf::from("rustc"));
    let cargo = env::var_os("CARGO").map_or_else(|| PathBuf::from("cargo"), PathBuf::from);

    let vv = run_capture(Command::new(&rustc).arg("-vV"), "rustc -vV")?;
    let host_triple = vv
        .lines()
        .find_map(|line| line.strip_prefix("host: "))
        .map(str::trim)
        .filter(|host| !host.is_empty())
        .ok_or("`rustc -vV` did not report a `host:` triple")?
        .to_string();

    let sysroot =
        PathBuf::from(run_capture(Command::new(&rustc).args(["--print", "sysroot"]), "rustc --print sysroot")?.trim());

    let host_cfgs_raw =
        run_capture(Command::new(&rustc).args(["--print=cfg", "--target", &host_triple]), "rustc --print=cfg (host)")?;
    let target_cfgs_raw =
        run_capture(Command::new(&rustc).args(["--print=cfg", "--target", target]), "rustc --print=cfg")?;
    let host_cfgs = parse_print_cfg(&host_cfgs_raw);
    let target_cfgs = parse_print_cfg(&target_cfgs_raw);

    Ok(HostRustc { rustc, cargo, host_triple, sysroot, host_cfgs, target_cfgs })
}

fn parse_print_cfg(raw: &str) -> BTreeMap<String, Vec<String>> {
    let mut cfgs: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Some((key, value)) = trimmed.split_once('=') {
            let unquoted = value.trim_matches('"').to_string();
            cfgs.entry(key.to_string()).or_default().push(unquoted);
        } else {
            cfgs.entry(trimmed.to_string()).or_default();
        }
    }
    cfgs
}

/// Runs `cargo build --unit-graph` (or `cargo test --no-run --unit-graph` for [`GraphMode::Test`])
/// and `cargo metadata` for `manifest_path`.
pub fn load_cargo_graph(
    host: &HostRustc,
    manifest_path: &Path,
    target: &str,
    mode: GraphMode,
    cargo_args: &[String],
) -> Result<CargoGraph, String> {
    let mut ug_cmd = Command::new(&host.cargo);
    ug_cmd.env("RUSTC_BOOTSTRAP", "1").env("RUSTC", &host.rustc);
    let label = match mode {
        GraphMode::Test => {
            ug_cmd.args(["test", "--no-run"]);
            "cargo test --no-run --unit-graph"
        }
        GraphMode::Build => {
            ug_cmd.arg("build");
            "cargo build --unit-graph"
        }
    };
    ug_cmd
        .args(["--unit-graph", "-Z", "unstable-options", "--release", "--target", target, "--manifest-path"])
        .arg(manifest_path)
        .args(cargo_args);
    let ug_text = run_capture(&mut ug_cmd, label)?;
    let ug_val = json::parse(&ug_text).map_err(|error| format!("cargo unit-graph: {error}"))?;

    let mut meta_cmd = Command::new(&host.cargo);
    meta_cmd
        .env_remove("RUSTC_BOOTSTRAP")
        .env("RUSTC", &host.rustc)
        .args(["metadata", "--format-version", "1", "--manifest-path"])
        .arg(manifest_path);
    let meta_text = run_capture(&mut meta_cmd, "cargo metadata")?;
    let meta_val = json::parse(&meta_text).map_err(|error| format!("cargo metadata: {error}"))?;

    parse_cargo_graph(&ug_val, &meta_val)
}

fn str_list(val: &Value, field: &str) -> Vec<String> {
    val.get(field)
        .and_then(Value::as_list)
        .map_or_default(|items| items.iter().filter_map(|item| item.as_str().map(ToString::to_string)).collect())
}

fn opt_str(val: &Value, field: &str) -> String {
    val.get(field).and_then(Value::as_str).unwrap_or_default().to_string()
}

pub fn parse_cargo_graph(ug_val: &Value, meta_val: &Value) -> Result<CargoGraph, String> {
    let workspace_root = PathBuf::from(
        meta_val.get("workspace_root").and_then(Value::as_str).ok_or("cargo metadata missing `workspace_root`")?,
    );

    let workspace_members: BTreeSet<String> = meta_val
        .get("workspace_members")
        .and_then(Value::as_list)
        .ok_or("cargo metadata missing `workspace_members`")?
        .iter()
        .filter_map(|item| item.as_str().map(ToString::to_string))
        .collect();

    let mut packages = BTreeMap::new();
    let raw_pkgs = meta_val.get("packages").and_then(Value::as_list).ok_or("cargo metadata missing `packages`")?;
    for pkg in raw_pkgs {
        let id = pkg.get("id").and_then(Value::as_str).ok_or("package missing `id`")?.to_string();
        let name = pkg.get("name").and_then(Value::as_str).ok_or("package missing `name`")?.to_string();
        let version = pkg.get("version").and_then(Value::as_str).ok_or("package missing `version`")?.to_string();
        let manifest_path =
            PathBuf::from(pkg.get("manifest_path").and_then(Value::as_str).ok_or("package missing `manifest_path`")?);
        let source = pkg.get("source").and_then(Value::as_str).map(ToString::to_string);
        let links = pkg.get("links").and_then(Value::as_str).map(ToString::to_string);
        let mut features: Vec<String> = pkg
            .get("features")
            .and_then(Value::as_object)
            .map_or_default(|entries| entries.iter().map(|(key, _)| key.clone()).collect());
        features.sort();
        packages.insert(
            id,
            PackageInfo {
                name,
                version,
                source,
                manifest_path,
                authors: str_list(pkg, "authors"),
                description: opt_str(pkg, "description"),
                homepage: opt_str(pkg, "homepage"),
                repository: opt_str(pkg, "repository"),
                license: opt_str(pkg, "license"),
                license_file: opt_str(pkg, "license_file"),
                rust_version: opt_str(pkg, "rust_version"),
                readme: opt_str(pkg, "readme"),
                links,
                features,
            },
        );
    }

    let raw_units = ug_val.get("units").and_then(Value::as_list).ok_or("unit-graph missing `units`")?;
    let mut units = Vec::with_capacity(raw_units.len());
    for unit in raw_units {
        let pkg_id = unit.get("pkg_id").and_then(Value::as_str).ok_or("unit missing `pkg_id`")?.to_string();
        let target = unit.get("target").ok_or("unit missing `target`")?;
        let target_name = target.get("name").and_then(Value::as_str).ok_or("target missing `name`")?.to_string();
        let edition = target.get("edition").and_then(Value::as_str).unwrap_or("2021").to_string();
        let src_path =
            PathBuf::from(target.get("src_path").and_then(Value::as_str).ok_or("target missing `src_path`")?);
        let platform = unit.get("platform").and_then(Value::as_str).map(ToString::to_string);
        let mode = unit.get("mode").and_then(Value::as_str).unwrap_or("build").to_string();
        let profile = Profile::parse(unit.get("profile").ok_or("unit missing `profile`")?)?;
        let mut dependencies = Vec::new();
        if let Some(deps) = unit.get("dependencies").and_then(Value::as_list) {
            for dep in deps {
                let index = dep.get("index").and_then(Value::as_usize).ok_or("unit dep missing `index`")?;
                let extern_crate_name =
                    dep.get("extern_crate_name").and_then(Value::as_str).unwrap_or_default().to_string();
                dependencies.push(UnitDep { index, extern_crate_name });
            }
        }
        units.push(CargoUnit {
            pkg_id,
            target_name,
            target_kinds: str_list(target, "kind"),
            crate_types: str_list(target, "crate_types"),
            edition,
            src_path,
            platform,
            mode,
            features: str_list(unit, "features"),
            profile,
            dependencies,
        });
    }

    let roots = ug_val
        .get("roots")
        .and_then(Value::as_list)
        .ok_or("unit-graph missing `roots`")?
        .iter()
        .filter_map(Value::as_usize)
        .collect();

    Ok(CargoGraph { units, roots, packages, workspace_members, workspace_root })
}

/// Converts a Cargo package/target name into a valid Rust crate identifier.
pub fn crate_ident(name: &str) -> String {
    name.replace('-', "_")
}

/// Escapes a feature value for `--cfg feature="..."`.
pub fn escape_cfg_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Builds the standard `CARGO_PKG_*` and `CARGO_CRATE_NAME` compile-time environment variables.
pub fn base_package_env(pkg: &PackageInfo, crate_name: &str, is_member: bool) -> BTreeMap<String, String> {
    let (core, pre) = pkg.version.split_once('-').unwrap_or((&pkg.version, ""));
    let mut parts = core.split('.');
    let major = parts.next().unwrap_or("0");
    let minor = parts.next().unwrap_or("0");
    let patch = parts.next().unwrap_or("0");

    let mut env_map = BTreeMap::new();
    env_map.insert("CARGO_PKG_NAME".to_string(), pkg.name.clone());
    env_map.insert("CARGO_PKG_VERSION".to_string(), pkg.version.clone());
    env_map.insert("CARGO_PKG_VERSION_MAJOR".to_string(), major.to_string());
    env_map.insert("CARGO_PKG_VERSION_MINOR".to_string(), minor.to_string());
    env_map.insert("CARGO_PKG_VERSION_PATCH".to_string(), patch.to_string());
    env_map.insert("CARGO_PKG_VERSION_PRE".to_string(), pre.to_string());
    env_map.insert("CARGO_PKG_AUTHORS".to_string(), pkg.authors.join(":"));
    env_map.insert("CARGO_PKG_DESCRIPTION".to_string(), pkg.description.clone());
    env_map.insert("CARGO_PKG_HOMEPAGE".to_string(), pkg.homepage.clone());
    env_map.insert("CARGO_PKG_REPOSITORY".to_string(), pkg.repository.clone());
    env_map.insert("CARGO_PKG_LICENSE".to_string(), pkg.license.clone());
    env_map.insert("CARGO_PKG_LICENSE_FILE".to_string(), pkg.license_file.clone());
    env_map.insert("CARGO_PKG_RUST_VERSION".to_string(), pkg.rust_version.clone());
    env_map.insert("CARGO_PKG_README".to_string(), pkg.readme.clone());
    env_map.insert("CARGO_CRATE_NAME".to_string(), crate_name.to_string());
    if is_member {
        env_map.insert("CARGO_PRIMARY_PACKAGE".to_string(), "1".to_string());
    }
    env_map
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_prerelease_semver_into_cargo_pkg_env() {
        let pkg = PackageInfo {
            name: "my-crate".to_string(),
            version: "1.2.3-rc.1".to_string(),
            source: None,
            manifest_path: PathBuf::from("/tmp/Cargo.toml"),
            authors: vec!["a".to_string(), "b".to_string()],
            description: "hello\nworld".to_string(),
            homepage: String::new(),
            repository: String::new(),
            license: "MIT".to_string(),
            license_file: String::new(),
            rust_version: "1.80".to_string(),
            readme: String::new(),
            links: None,
            features: vec!["default".to_string()],
        };
        let vars = base_package_env(&pkg, "my_crate", true);
        assert_eq!(vars["CARGO_PKG_VERSION_MAJOR"], "1");
        assert_eq!(vars["CARGO_PKG_VERSION_MINOR"], "2");
        assert_eq!(vars["CARGO_PKG_VERSION_PATCH"], "3");
        assert_eq!(vars["CARGO_PKG_VERSION_PRE"], "rc.1");
        assert_eq!(vars["CARGO_PKG_AUTHORS"], "a:b");
        assert_eq!(vars["CARGO_PRIMARY_PACKAGE"], "1");
    }

    #[test]
    fn parses_print_cfg_flags_and_values() {
        let cfgs = parse_print_cfg("unix\ntarget_arch=\"x86_64\"\ntarget_feature=\"sse\"\ntarget_feature=\"sse2\"\n");
        assert!(cfgs.contains_key("unix"));
        assert_eq!(cfgs["target_arch"], vec!["x86_64"]);
        assert_eq!(cfgs["target_feature"], vec!["sse", "sse2"]);
    }
}
