//! Packs the real crates.io dependency tree from `corpus/tree/large` into a gzipped JSON bundle
//! (`build/web/assets/corpus-tree.json.gz`) for lazy loading in the pure-browser playground.
//!
//! Zero third-party sources are committed to git: this builder reads `corpus/tree/Cargo.lock` via
//! `cargo metadata --filter-platform wasm32-unknown-unknown --locked` and pairs it with the
//! audited build-script declarations in `corpus/tree/build-scripts.toml`.

use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use wasm_rustc_digest::Digest;

use crate::build_web::gzip_bytes;
use crate::graph::json::{self, Value};

const ROOT_PACKAGE: &str = "rp-tree-large";
const TARGET_TRIPLE: &str = "wasm32-unknown-unknown";

#[derive(Debug, Default, PartialEq, Eq)]
struct StatedBuildScript {
    cfgs: Vec<String>,
    check_cfgs: Vec<String>,
    out_dir: BTreeMap<String, String>,
}

#[derive(Debug)]
struct ResolvedPackage {
    id: String,
    name: String,
    version: String,
    edition: String,
    crate_name: String,
    manifest_dir: PathBuf,
    src_path: PathBuf,
    is_proc_macro: bool,
    has_build_script: bool,
    declared_features: Vec<String>,
    authors: Vec<String>,
    description: String,
    homepage: String,
    repository: String,
    license: String,
    license_file: String,
    rust_version: String,
    readme: String,
}

#[derive(Debug)]
struct ResolvedNode {
    features: Vec<String>,
    normal_deps: Vec<(String, String)>,
}

struct ResolvedMetadata {
    packages: BTreeMap<String, ResolvedPackage>,
    nodes: BTreeMap<String, ResolvedNode>,
    root_id: String,
}

/// Builds `build/web/assets/corpus-tree.json.gz` from `corpus/tree/Cargo.toml` and `build-scripts.toml`.
pub fn build(root: &Path) -> Result<PathBuf, String> {
    let assets_dir = root.join("build/web/assets");
    fs::create_dir_all(&assets_dir).map_err(|error| format!("cannot create {}: {error}", assets_dir.display()))?;
    let out_path = assets_dir.join("corpus-tree.json.gz");

    let manifest_path = root.join("corpus/tree/Cargo.toml");
    let build_scripts_path = root.join("corpus/tree/build-scripts.toml");
    let build_scripts_raw = fs::read_to_string(&build_scripts_path)
        .map_err(|error| format!("cannot read {}: {error}", build_scripts_path.display()))?;
    let stated = parse_build_scripts_toml(&build_scripts_raw)?;

    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let fetch_status = Command::new(&cargo)
        .current_dir(root)
        .args(["fetch", "--manifest-path"])
        .arg(&manifest_path)
        .arg("--locked")
        .status()
        .map_err(|error| format!("failed to run cargo fetch: {error}"))?;
    if !fetch_status.success() {
        return Err(format!("cargo fetch for corpus/tree failed with {fetch_status}"));
    }

    let meta_out = Command::new(&cargo)
        .current_dir(root)
        .args(["metadata", "--manifest-path"])
        .arg(&manifest_path)
        .args(["--format-version", "1", "--filter-platform", TARGET_TRIPLE, "--locked"])
        .output()
        .map_err(|error| format!("failed to run cargo metadata: {error}"))?;
    if !meta_out.status.success() {
        return Err(format!("cargo metadata failed: {}", String::from_utf8_lossy(&meta_out.stderr)));
    }
    let meta_text =
        String::from_utf8(meta_out.stdout).map_err(|error| format!("cargo metadata output is not UTF-8: {error}"))?;
    let meta_json = json::parse(&meta_text).map_err(|error| format!("cannot parse cargo metadata JSON: {error}"))?;

    let metadata = parse_metadata(&meta_json)?;
    let ordered_ids = collect_non_proc_macro_deps(&metadata.packages, &metadata.nodes, &metadata.root_id)?;

    let mut crate_entries = Vec::with_capacity(ordered_ids.len());
    let mut total_files = 0usize;
    let mut total_source_bytes = 0usize;

    for pkg_id in &ordered_ids {
        let (entry, file_count, source_bytes) = build_crate_entry(pkg_id, &metadata, &stated)?;
        total_files += file_count;
        total_source_bytes += source_bytes;
        crate_entries.push(entry);
    }

    let bundle = Value::Object(vec![
        ("schema".to_owned(), Value::Text("wasm_rustc.web_corpus.v1".to_owned())),
        ("source".to_owned(), Value::Text("corpus/tree/large".to_owned())),
        ("target".to_owned(), Value::Text(TARGET_TRIPLE.to_owned())),
        ("crate_count".to_owned(), Value::Number(crate_entries.len().to_string())),
        ("file_count".to_owned(), Value::Number(total_files.to_string())),
        ("crates".to_owned(), Value::List(crate_entries)),
    ]);

    let compact = bundle.to_compact_string();
    let gz = gzip_bytes(compact.as_bytes())?;
    fs::write(&out_path, &gz).map_err(|error| format!("cannot write {}: {error}", out_path.display()))?;

    let _ = writeln!(
        io::stdout(),
        "built web-corpus={} crates={} files={} source_bytes={} gzip_bytes={}",
        out_path.display(),
        ordered_ids.len(),
        total_files,
        total_source_bytes,
        gz.len()
    );
    Ok(out_path)
}

fn build_crate_entry(
    pkg_id: &str,
    metadata: &ResolvedMetadata,
    stated: &BTreeMap<(String, String), StatedBuildScript>,
) -> Result<(Value, usize, usize), String> {
    let pkg = metadata.packages.get(pkg_id).ok_or_else(|| format!("missing package `{pkg_id}`"))?;
    let node = metadata.nodes.get(pkg_id).ok_or_else(|| format!("missing resolve node `{pkg_id}`"))?;

    let mut skipped_proc_macro_names = BTreeSet::new();
    let mut deps_json = Vec::new();
    for (extern_name, dep_pkg_id) in &node.normal_deps {
        let Some(dep_pkg) = metadata.packages.get(dep_pkg_id) else {
            continue;
        };
        if dep_pkg.is_proc_macro {
            skipped_proc_macro_names.insert(dep_pkg.name.clone());
            continue;
        }
        deps_json.push(Value::Object(vec![
            ("id".to_owned(), Value::Text(dep_pkg.crate_name.clone())),
            ("extern_name".to_owned(), Value::Text(extern_name.clone())),
        ]));
    }

    let mut cfgs = Vec::new();
    for feature in &node.features {
        if skipped_proc_macro_names.contains(feature)
            || (skipped_proc_macro_names.contains("serde_derive") && feature == "derive")
        {
            continue;
        }
        cfgs.push(format!("feature=\"{}\"", escape_cfg_value(feature)));
    }

    let mut check_cfgs = vec!["cfg(docsrs,test)".to_owned()];
    let mut declared_sorted = pkg.declared_features.clone();
    declared_sorted.sort();
    let declared_values =
        declared_sorted.iter().map(|name| format!("\"{}\"", escape_cfg_value(name))).collect::<Vec<_>>().join(", ");
    check_cfgs.push(format!("cfg(feature, values({declared_values}))"));

    let mut files = collect_crate_sources(&pkg.manifest_dir)?;
    let mut env_vars = cargo_pkg_env(pkg);

    if pkg.has_build_script {
        let key = (pkg.name.clone(), pkg.version.clone());
        let entry = stated.get(&key).ok_or_else(|| {
            format!("{} {} has a build script and build-scripts.toml states nothing for it", pkg.name, pkg.version)
        })?;
        cfgs.extend(entry.cfgs.iter().cloned());
        check_cfgs.extend(entry.check_cfgs.iter().cloned());
        if !entry.out_dir.is_empty() {
            env_vars.insert("OUT_DIR".to_owned(), "/out".to_owned());
            for (name, content) in &entry.out_dir {
                files.insert(format!("out/{name}"), content.clone());
            }
        }
    }

    let file_count = files.len();
    let source_bytes = files.values().map(String::len).sum::<usize>();
    let root_rel = pkg
        .src_path
        .strip_prefix(&pkg.manifest_dir)
        .map_err(|_| format!("target src {} outside {}", pkg.src_path.display(), pkg.manifest_dir.display()))?
        .to_string_lossy()
        .replace('\\', "/");

    let metadata_tag = Digest::of(pkg.id.as_bytes()).to_string();
    let metadata_short = metadata_tag[..16].to_owned();
    let files_json = files.into_iter().map(|(path, content)| (path, Value::Text(content))).collect::<Vec<_>>();
    let env_json =
        env_vars.into_iter().map(|(name, value)| Value::List(vec![Value::Text(name), Value::Text(value)])).collect();

    let value = Value::Object(vec![
        ("id".to_owned(), Value::Text(pkg.crate_name.clone())),
        ("name".to_owned(), Value::Text(pkg.crate_name.clone())),
        ("package".to_owned(), Value::Text(pkg.name.clone())),
        ("version".to_owned(), Value::Text(pkg.version.clone())),
        ("edition".to_owned(), Value::Text(pkg.edition.clone())),
        ("kind".to_owned(), Value::Text("lib".to_owned())),
        ("root".to_owned(), Value::Text(root_rel)),
        ("deps".to_owned(), Value::List(deps_json)),
        ("cfgs".to_owned(), Value::List(cfgs.into_iter().map(Value::Text).collect())),
        ("check_cfgs".to_owned(), Value::List(check_cfgs.into_iter().map(Value::Text).collect())),
        ("env".to_owned(), Value::List(env_json)),
        ("codegen_metadata".to_owned(), Value::Text(metadata_short)),
        ("cap_lints_allow".to_owned(), Value::Bool(true)),
        ("files".to_owned(), Value::Object(files_json)),
    ]);
    Ok((value, file_count, source_bytes))
}

fn parse_metadata(meta: &Value) -> Result<ResolvedMetadata, String> {
    let (packages, root_id) = parse_packages(meta)?;
    let nodes = parse_resolve_nodes(meta)?;
    Ok(ResolvedMetadata { packages, nodes, root_id })
}

fn parse_packages(meta: &Value) -> Result<(BTreeMap<String, ResolvedPackage>, String), String> {
    let packages_list = meta
        .get("packages")
        .and_then(Value::as_list)
        .ok_or_else(|| "cargo metadata missing `packages` array".to_owned())?;

    let mut packages = BTreeMap::new();
    let mut root_id = None;

    for pkg_val in packages_list {
        let id = req_str(pkg_val, "id")?.to_owned();
        let name = req_str(pkg_val, "name")?.to_owned();
        let version = req_str(pkg_val, "version")?.to_owned();
        let edition = req_str(pkg_val, "edition")?.to_owned();
        let manifest_path = PathBuf::from(req_str(pkg_val, "manifest_path")?);
        let manifest_dir = manifest_path
            .parent()
            .ok_or_else(|| format!("manifest path has no parent: {}", manifest_path.display()))?
            .to_path_buf();

        let targets = pkg_val
            .get("targets")
            .and_then(Value::as_list)
            .ok_or_else(|| format!("package `{name}` missing `targets`"))?;

        let mut is_proc_macro = false;
        let mut has_build_script = false;
        let mut lib_target: Option<(String, PathBuf, String)> = None;

        for target in targets {
            let kinds: Vec<&str> = target
                .get("kind")
                .and_then(Value::as_list)
                .map_or_default(|items| items.iter().filter_map(Value::as_str).collect());
            if kinds.contains(&"custom-build") {
                has_build_script = true;
            }
            if kinds.contains(&"proc-macro") {
                is_proc_macro = true;
            }
            if kinds.contains(&"lib") || kinds.contains(&"rlib") {
                let target_name = req_str(target, "name")?.replace('-', "_");
                let src_path = PathBuf::from(req_str(target, "src_path")?);
                let target_edition = target.get("edition").and_then(Value::as_str).unwrap_or(&edition).to_owned();
                lib_target = Some((target_name, src_path, target_edition));
            }
        }

        if name == ROOT_PACKAGE {
            root_id = Some(id.clone());
        }

        let (crate_name, src_path, effective_edition) =
            lib_target.unwrap_or_else(|| (name.replace('-', "_"), manifest_dir.join("src/lib.rs"), edition.clone()));

        let declared_features = pkg_val
            .get("features")
            .and_then(Value::as_object)
            .map_or_default(|entries| entries.iter().map(|(key, _)| key.clone()).collect());

        let authors = pkg_val
            .get("authors")
            .and_then(Value::as_list)
            .map_or_default(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect());

        packages.insert(
            id.clone(),
            ResolvedPackage {
                id,
                name,
                version,
                edition: effective_edition,
                crate_name,
                manifest_dir,
                src_path,
                is_proc_macro,
                has_build_script,
                declared_features,
                authors,
                description: opt_str(pkg_val, "description"),
                homepage: opt_str(pkg_val, "homepage"),
                repository: opt_str(pkg_val, "repository"),
                license: opt_str(pkg_val, "license"),
                license_file: opt_str(pkg_val, "license_file"),
                rust_version: opt_str(pkg_val, "rust_version"),
                readme: opt_str(pkg_val, "readme"),
            },
        );
    }

    let root_id = root_id.ok_or_else(|| format!("root package `{ROOT_PACKAGE}` not found in corpus/tree"))?;
    Ok((packages, root_id))
}

fn parse_resolve_nodes(meta: &Value) -> Result<BTreeMap<String, ResolvedNode>, String> {
    let resolve_nodes = meta
        .get("resolve")
        .and_then(|val| val.get("nodes"))
        .and_then(Value::as_list)
        .ok_or_else(|| "cargo metadata missing `resolve.nodes`".to_owned())?;

    let mut nodes = BTreeMap::new();
    for node_val in resolve_nodes {
        let id = req_str(node_val, "id")?.to_owned();
        let features = node_val
            .get("features")
            .and_then(Value::as_list)
            .map_or_default(|items| items.iter().filter_map(Value::as_str).map(str::to_owned).collect());
        let mut normal_deps = Vec::new();
        if let Some(deps) = node_val.get("deps").and_then(Value::as_list) {
            for dep in deps {
                let is_normal = dep.get("dep_kinds").and_then(Value::as_list).is_some_and(|kinds| {
                    kinds.iter().any(|dk| match dk.get("kind") {
                        None | Some(Value::Null) => true,
                        Some(Value::Text(text)) => text == "normal",
                        _ => false,
                    })
                });
                if is_normal {
                    let extern_name = req_str(dep, "name")?.to_owned();
                    let dep_pkg = req_str(dep, "pkg")?.to_owned();
                    normal_deps.push((extern_name, dep_pkg));
                }
            }
        }
        nodes.insert(id, ResolvedNode { features, normal_deps });
    }
    Ok(nodes)
}

fn collect_non_proc_macro_deps(
    packages: &BTreeMap<String, ResolvedPackage>,
    nodes: &BTreeMap<String, ResolvedNode>,
    root_id: &str,
) -> Result<Vec<String>, String> {
    let mut reachable = BTreeSet::new();
    let mut stack = vec![root_id.to_owned()];
    while let Some(current) = stack.pop() {
        let Some(node) = nodes.get(&current) else {
            continue;
        };
        for (_, dep_id) in &node.normal_deps {
            let Some(dep_pkg) = packages.get(dep_id) else {
                continue;
            };
            if dep_pkg.is_proc_macro {
                continue;
            }
            if reachable.insert(dep_id.clone()) {
                stack.push(dep_id.clone());
            }
        }
    }

    // Kahn topological sort with deterministic name ordering.
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    let mut dependents: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for id in &reachable {
        in_degree.entry(id.clone()).or_insert(0);
        if let Some(node) = nodes.get(id) {
            let mut unique_deps = BTreeSet::new();
            for (_, dep_id) in &node.normal_deps {
                if reachable.contains(dep_id) && unique_deps.insert(dep_id.clone()) {
                    *in_degree.entry(id.clone()).or_insert(0) += 1;
                    dependents.entry(dep_id.clone()).or_default().push(id.clone());
                }
            }
        }
    }

    let mut ordered = Vec::with_capacity(reachable.len());
    while ordered.len() < reachable.len() {
        let mut ready: Vec<String> = in_degree.iter().filter(|&(_, &deg)| deg == 0).map(|(id, _)| id.clone()).collect();
        if ready.is_empty() {
            return Err("cycle detected in corpus/tree dependency graph".to_owned());
        }
        ready.sort_by(|left, right| {
            let left_name = packages.get(left).map_or("", |pkg| pkg.name.as_str());
            let right_name = packages.get(right).map_or("", |pkg| pkg.name.as_str());
            left_name.cmp(right_name)
        });
        for id in ready {
            in_degree.remove(&id);
            ordered.push(id.clone());
            if let Some(children) = dependents.get(&id) {
                for child in children {
                    if let Some(deg) = in_degree.get_mut(child) {
                        *deg = deg.saturating_sub(1);
                    }
                }
            }
        }
    }
    Ok(ordered)
}

fn collect_crate_sources(manifest_dir: &Path) -> Result<BTreeMap<String, String>, String> {
    let mut files = BTreeMap::new();
    let src_dir = manifest_dir.join("src");
    if src_dir.is_dir() {
        collect_rs_files(manifest_dir, &src_dir, &mut files)?;
    }
    let readme = manifest_dir.join("README.md");
    if readme.is_file() {
        let text = fs::read_to_string(&readme).map_err(|error| format!("cannot read {}: {error}", readme.display()))?;
        files.insert("README.md".to_owned(), text);
    }
    Ok(files)
}

fn collect_rs_files(base: &Path, dir: &Path, out: &mut BTreeMap<String, String>) -> Result<(), String> {
    let mut entries: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|error| format!("cannot read {}: {error}", dir.display()))?
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .collect();
    entries.sort();

    for path in entries {
        if path.is_dir() {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if matches!(name, "tests" | "benches" | "examples" | "target" | ".git") {
                continue;
            }
            collect_rs_files(base, &path, out)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            let rel = path
                .strip_prefix(base)
                .map_err(|_| format!("path {} outside {}", path.display(), base.display()))?
                .to_string_lossy()
                .replace('\\', "/");
            let text = fs::read_to_string(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
            out.insert(rel, text);
        }
    }
    Ok(())
}

fn cargo_pkg_env(pkg: &ResolvedPackage) -> BTreeMap<String, String> {
    let (core, pre) = pkg.version.split_once('-').unwrap_or((pkg.version.as_str(), ""));
    let mut parts = core.split('.');
    let major = parts.next().unwrap_or("0");
    let minor = parts.next().unwrap_or("0");
    let patch = parts.next().unwrap_or("0");

    let mut env_vars = BTreeMap::new();
    env_vars.insert("CARGO_PKG_NAME".to_owned(), pkg.name.clone());
    env_vars.insert("CARGO_PKG_VERSION".to_owned(), pkg.version.clone());
    env_vars.insert("CARGO_PKG_VERSION_MAJOR".to_owned(), major.to_owned());
    env_vars.insert("CARGO_PKG_VERSION_MINOR".to_owned(), minor.to_owned());
    env_vars.insert("CARGO_PKG_VERSION_PATCH".to_owned(), patch.to_owned());
    env_vars.insert("CARGO_PKG_VERSION_PRE".to_owned(), pre.to_owned());
    env_vars.insert("CARGO_PKG_AUTHORS".to_owned(), pkg.authors.join(":"));
    env_vars.insert("CARGO_PKG_DESCRIPTION".to_owned(), pkg.description.clone());
    env_vars.insert("CARGO_PKG_HOMEPAGE".to_owned(), pkg.homepage.clone());
    env_vars.insert("CARGO_PKG_REPOSITORY".to_owned(), pkg.repository.clone());
    env_vars.insert("CARGO_PKG_LICENSE".to_owned(), pkg.license.clone());
    env_vars.insert("CARGO_PKG_LICENSE_FILE".to_owned(), pkg.license_file.clone());
    env_vars.insert("CARGO_PKG_RUST_VERSION".to_owned(), pkg.rust_version.clone());
    env_vars.insert("CARGO_PKG_README".to_owned(), pkg.readme.clone());
    env_vars.insert("CARGO_CRATE_NAME".to_owned(), pkg.crate_name.clone());
    env_vars
}

fn escape_cfg_value(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn req_str<'a>(value: &'a Value, key: &str) -> Result<&'a str, String> {
    value.get(key).and_then(Value::as_str).ok_or_else(|| format!("missing string field `{key}` in cargo metadata"))
}

fn opt_str(value: &Value, key: &str) -> String {
    value.get(key).and_then(Value::as_str).unwrap_or("").to_owned()
}

/// Parses `corpus/tree/build-scripts.toml` (`[pkg."ver"]` and `[pkg."ver".out_dir]` tables).
fn parse_build_scripts_toml(source: &str) -> Result<BTreeMap<(String, String), StatedBuildScript>, String> {
    let mut entries: BTreeMap<(String, String), StatedBuildScript> = BTreeMap::new();
    let mut current: Option<((String, String), bool)> = None;
    let bytes = source.as_bytes();
    let mut at = 0usize;

    while at < bytes.len() {
        skip_ws_and_comments(bytes, &mut at);
        if at >= bytes.len() {
            break;
        }
        if bytes[at] == b'[' {
            at += 1;
            let start = at;
            while at < bytes.len() && bytes[at] != b']' {
                at += 1;
            }
            if at >= bytes.len() {
                return Err("unterminated table header in build-scripts.toml".to_owned());
            }
            let header = source[start..at].trim();
            at += 1;
            current = Some(parse_table_header(header)?);
            if let Some((ref key, _)) = current {
                entries.entry(key.clone()).or_default();
            }
            continue;
        }

        let key = parse_toml_key(source, &mut at)?;
        skip_spaces(bytes, &mut at);
        if at >= bytes.len() || bytes[at] != b'=' {
            return Err(format!("expected `=` after key `{key}` in build-scripts.toml"));
        }
        at += 1;
        skip_spaces(bytes, &mut at);

        let Some((ref pkg_key, is_out_dir)) = current else {
            return Err(format!("key `{key}` outside table in build-scripts.toml"));
        };
        let entry = entries.entry(pkg_key.clone()).or_default();

        if bytes.get(at) == Some(&b'[') {
            let list = parse_toml_string_list(source, &mut at)?;
            if !is_out_dir {
                match key.as_str() {
                    "cfg" => entry.cfgs = list,
                    "check_cfg" => entry.check_cfgs = list,
                    _ => {}
                }
            }
        } else {
            let text = parse_toml_string(source, &mut at)?;
            if is_out_dir {
                entry.out_dir.insert(key, text);
            }
        }
    }

    Ok(entries)
}

fn parse_table_header(header: &str) -> Result<((String, String), bool), String> {
    let mut parts = Vec::new();
    let mut rest = header.trim();
    while !rest.is_empty() {
        if let Some(after_quote) = rest.strip_prefix('"') {
            let end = after_quote
                .find('"')
                .ok_or_else(|| format!("unterminated quoted segment in table header `{header}`"))?;
            parts.push(after_quote[..end].to_owned());
            rest = after_quote[end + 1..].trim_start();
            if let Some(stripped) = rest.strip_prefix('.') {
                rest = stripped.trim_start();
            }
        } else {
            let end = rest.find('.').unwrap_or(rest.len());
            parts.push(rest[..end].trim().to_owned());
            rest = if end < rest.len() {
                rest[end + 1..].trim_start()
            } else {
                ""
            };
        }
    }
    match parts.as_slice() {
        [name, version] => Ok(((name.clone(), version.clone()), false)),
        [name, version, sub] if sub == "out_dir" => Ok(((name.clone(), version.clone()), true)),
        _ => Err(format!("unsupported table header `[{header}]` in build-scripts.toml")),
    }
}

fn skip_spaces(bytes: &[u8], at: &mut usize) {
    while *at < bytes.len() && matches!(bytes[*at], b' ' | b'\t') {
        *at += 1;
    }
}

fn skip_ws_and_comments(bytes: &[u8], at: &mut usize) {
    loop {
        while *at < bytes.len() && bytes[*at].is_ascii_whitespace() {
            *at += 1;
        }
        if bytes.get(*at) == Some(&b'#') {
            while *at < bytes.len() && bytes[*at] != b'\n' {
                *at += 1;
            }
        } else {
            break;
        }
    }
}

fn parse_toml_key(source: &str, at: &mut usize) -> Result<String, String> {
    let bytes = source.as_bytes();
    if bytes.get(*at) == Some(&b'"') {
        parse_toml_string(source, at)
    } else {
        let start = *at;
        while *at < bytes.len() && !matches!(bytes[*at], b'=' | b' ' | b'\t' | b'\r' | b'\n') {
            *at += 1;
        }
        Ok(source[start..*at].to_owned())
    }
}

fn parse_toml_string_list(source: &str, at: &mut usize) -> Result<Vec<String>, String> {
    let bytes = source.as_bytes();
    if bytes.get(*at) != Some(&b'[') {
        return Err("expected `[` for string list".to_owned());
    }
    *at += 1;
    let mut items = Vec::new();
    loop {
        skip_ws_and_comments(bytes, at);
        if bytes.get(*at) == Some(&b']') {
            *at += 1;
            return Ok(items);
        }
        items.push(parse_toml_string(source, at)?);
        skip_ws_and_comments(bytes, at);
        if bytes.get(*at) == Some(&b',') {
            *at += 1;
        }
    }
}

fn parse_toml_string(source: &str, at: &mut usize) -> Result<String, String> {
    let rest = &source[*at..];
    if let Some(after_open) = rest.strip_prefix("\"\"\"") {
        *at += 3;
        let mut content = after_open;
        if let Some(stripped) = content.strip_prefix("\r\n") {
            content = stripped;
            *at += 2;
        } else if let Some(stripped) = content.strip_prefix('\n') {
            content = stripped;
            *at += 1;
        }
        let mut out = String::new();
        let bytes = content.as_bytes();
        let mut idx = 0usize;
        while idx < bytes.len() {
            if bytes[idx..].starts_with(b"\"\"\"") {
                *at += idx + 3;
                return Ok(out);
            }
            if bytes[idx] == b'\\' {
                idx += 1;
                if idx < bytes.len() && matches!(bytes[idx], b'\n' | b'\r' | b' ' | b'\t') {
                    while idx < bytes.len() && bytes[idx].is_ascii_whitespace() {
                        idx += 1;
                    }
                    continue;
                }
                if idx < bytes.len() {
                    out.push(unescape_toml_byte(bytes[idx])?);
                    idx += 1;
                }
            } else {
                let ch = content[idx..].chars().next().ok_or_else(|| "invalid UTF-8".to_owned())?;
                out.push(ch);
                idx += ch.len_utf8();
            }
        }
        Err("unterminated multiline string in build-scripts.toml".to_owned())
    } else if let Some(after_open) = rest.strip_prefix('"') {
        *at += 1;
        let mut out = String::new();
        let bytes = after_open.as_bytes();
        let mut idx = 0usize;
        while idx < bytes.len() {
            if bytes[idx] == b'"' {
                *at += idx + 1;
                return Ok(out);
            }
            if bytes[idx] == b'\\' {
                idx += 1;
                if idx >= bytes.len() {
                    return Err("trailing backslash in string".to_owned());
                }
                out.push(unescape_toml_byte(bytes[idx])?);
                idx += 1;
            } else {
                let ch = after_open[idx..].chars().next().ok_or_else(|| "invalid UTF-8".to_owned())?;
                out.push(ch);
                idx += ch.len_utf8();
            }
        }
        Err("unterminated quoted string in build-scripts.toml".to_owned())
    } else if let Some(after_open) = rest.strip_prefix('\'') {
        *at += 1;
        let end =
            after_open.find('\'').ok_or_else(|| "unterminated literal string in build-scripts.toml".to_owned())?;
        *at += end + 1;
        Ok(after_open[..end].to_owned())
    } else {
        Err(format!("expected string at `{}`", &rest[..rest.len().min(24)]))
    }
}

fn unescape_toml_byte(byte: u8) -> Result<char, String> {
    match byte {
        b'"' => Ok('"'),
        b'\\' => Ok('\\'),
        b'n' => Ok('\n'),
        b'r' => Ok('\r'),
        b't' => Ok('\t'),
        other => Err(format!("unsupported escape `\\{}` in build-scripts.toml", other as char)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_corpus_build_scripts_toml() {
        let sample = r##"
[serde."1.0.228"]
read = """line one \
line two"""
cfg = ["if_docsrs_then_no_serde_core"]
check_cfg = [
  'cfg(feature, values("result"))',
  "cfg(if_docsrs_then_no_serde_core)",
]

[serde."1.0.228".out_dir]
"private.rs" = """#[doc(hidden)]
pub mod __private228 {}
"""
"##;
        let parsed = parse_build_scripts_toml(sample).expect("parse build-scripts.toml");
        let entry = parsed.get(&("serde".to_owned(), "1.0.228".to_owned())).expect("serde entry");
        assert_eq!(entry.cfgs, vec!["if_docsrs_then_no_serde_core"]);
        assert_eq!(entry.check_cfgs, vec!["cfg(feature, values(\"result\"))", "cfg(if_docsrs_then_no_serde_core)"]);
        assert_eq!(
            entry.out_dir.get("private.rs").map(String::as_str),
            Some("#[doc(hidden)]\npub mod __private228 {}\n")
        );
    }
}
