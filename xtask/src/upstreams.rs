//! Typed view over `upstreams.toml`.

use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

use crate::toml_lite::{self, Value};

#[derive(Debug, Clone)]
pub enum Upstream {
    Git(GitUpstream),
    Crate(CrateUpstream),
}

#[derive(Debug, Clone)]
pub struct GitUpstream {
    pub name: String,
    pub url: String,
    pub tag: Option<String>,
    pub commit: String,
    pub dir: String,
}

#[derive(Debug, Clone)]
pub struct CrateUpstream {
    pub name: String,
    pub package: String,
    pub version: String,
    pub checksum: String,
}

/// Loads all entries from `<root>/upstreams.toml`.
pub fn load(root: &Path) -> Result<BTreeMap<String, Upstream>, String> {
    let path = root.join("upstreams.toml");
    let text = fs::read_to_string(&path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let sections = toml_lite::parse(&text).map_err(|error| format!("{}: {error}", path.display()))?;

    let mut out = BTreeMap::new();
    for (name, table) in sections {
        if name.is_empty() {
            continue;
        }
        let kind = required_str(&name, &table, "kind")?;
        let upstream = match kind {
            "git" => Upstream::Git(GitUpstream {
                name: name.clone(),
                url: required_str(&name, &table, "url")?.to_owned(),
                tag: table.get("tag").and_then(Value::as_str).map(ToOwned::to_owned),
                commit: required_str(&name, &table, "commit")?.to_owned(),
                dir: required_str(&name, &table, "dir")?.to_owned(),
            }),
            "crate" => Upstream::Crate(CrateUpstream {
                name: name.clone(),
                package: required_str(&name, &table, "package")?.to_owned(),
                version: required_str(&name, &table, "version")?.to_owned(),
                checksum: required_str(&name, &table, "checksum")?.to_owned(),
            }),
            other => return Err(format!("upstreams.toml [{name}]: unknown kind `{other}`")),
        };
        out.insert(name, upstream);
    }
    Ok(out)
}

/// Resolves the directory where upstream git checkouts live (`WASM_RUSTC_UPSTREAM`, defaulting to `<root>/upstream`).
pub fn upstream_root(root: &Path) -> PathBuf {
    env::var_os("WASM_RUSTC_UPSTREAM").map_or_else(|| root.join("upstream"), PathBuf::from)
}

fn required_str<'a>(section: &str, table: &'a BTreeMap<String, Value>, key: &str) -> Result<&'a str, String> {
    table
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("upstreams.toml [{section}]: missing string key `{key}`"))
}
