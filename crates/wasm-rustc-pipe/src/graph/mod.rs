//! A Cargo-free build graph (`wasm_rustc.build_graph.v1`): a DAG of crates compiled through the
//! pipeline in parallel, composing each crate's `LibrarySet` from its transitive dependencies.

mod json;
mod run;

pub use run::{GraphArguments, run_graph};

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use json::Value;

/// Schema tag expected in `build-graph.json`.
pub const SCHEMA_V1: &str = "wasm_rustc.build_graph.v1";

/// A parsed, validated crate DAG.
#[derive(Debug, Clone)]
pub struct BuildGraph {
    pub sysroot_libraries: Option<String>,
    pub start_objects: Vec<PathBuf>,
    pub native_libraries: Vec<(String, PathBuf)>,
    pub archives: Vec<(String, PathBuf)>,
    pub proc_macros: BTreeMap<String, ProcMacroSpec>,
    pub crates: Vec<CrateSpec>,
    #[cfg(test)]
    pub by_id: BTreeMap<String, usize>,
    /// Critical-path height of each crate (number of hops to the farthest downstream crate).
    pub priority: Vec<usize>,
    /// Direct dependents of each crate (indices into `crates`).
    pub dependents: Vec<Vec<usize>>,
    /// Direct dependencies of each crate as indices into `crates` (matching `deps` order).
    pub dep_indices: Vec<Vec<usize>>,
    /// All transitive dependencies of each crate in topological order (excluding itself).
    pub transitive_deps: Vec<Vec<usize>>,
}

#[derive(Debug, Clone)]
pub struct ProcMacroSpec {
    pub crate_name: String,
    pub metadata_path: PathBuf,
    pub program_digest: String,
}

#[derive(Debug, Clone)]
pub struct CrateSpec {
    pub id: String,
    pub crate_name: String,
    pub source_dir: PathBuf,
    pub root: String,
    pub flags: Vec<String>,
    pub env: Vec<(String, String)>,
    pub allow_unstable_features: bool,
    pub deps: Vec<CrateDep>,
    pub proc_macro_deps: Vec<ProcMacroDep>,
    pub out_module: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub struct CrateDep {
    pub extern_name: String,
    pub id: String,
}

#[derive(Debug, Clone)]
pub struct ProcMacroDep {
    pub extern_name: String,
    pub proc_macro_id: String,
}

fn resolve_path(base: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    }
}

fn req_str<'a>(obj: &'a Value, field: &str, context: &str) -> Result<&'a str, String> {
    obj.get(field).and_then(Value::as_str).ok_or_else(|| format!("{context}: missing string field `{field}`"))
}

fn opt_str_list(obj: &Value, field: &str, context: &str) -> Result<Vec<String>, String> {
    let Some(val) = obj.get(field) else {
        return Ok(Vec::new());
    };
    let list = val.as_list().ok_or_else(|| format!("{context}: `{field}` must be an array"))?;
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let text = item.as_str().ok_or_else(|| format!("{context}: every item of `{field}` must be a string"))?;
        out.push(text.to_string());
    }
    Ok(out)
}

fn opt_named_paths(obj: &Value, field: &str, base: &Path, context: &str) -> Result<Vec<(String, PathBuf)>, String> {
    let Some(val) = obj.get(field) else {
        return Ok(Vec::new());
    };
    let list = val.as_list().ok_or_else(|| format!("{context}: `{field}` must be an array"))?;
    let mut out = Vec::with_capacity(list.len());
    for item in list {
        let name = req_str(item, "name", context)?;
        let path = req_str(item, "path", context)?;
        out.push((name.to_string(), resolve_path(base, path)));
    }
    Ok(out)
}

fn parse_env(obj: &Value, context: &str) -> Result<Vec<(String, String)>, String> {
    let Some(val) = obj.get("env") else {
        return Ok(Vec::new());
    };
    if let Some(entries) = val.as_object() {
        let mut out = Vec::with_capacity(entries.len());
        for (key, value) in entries {
            let text = value.as_str().ok_or_else(|| format!("{context}: env `{key}` must be a string"))?;
            out.push((key.clone(), text.to_string()));
        }
        out.sort_by(|left, right| left.0.cmp(&right.0));
        return Ok(out);
    }
    if let Some(list) = val.as_list() {
        let mut out = Vec::with_capacity(list.len());
        for item in list {
            let pair = item.as_list().ok_or_else(|| format!("{context}: env entry must be [key, value]"))?;
            if pair.len() != 2 {
                return Err(format!("{context}: env entry must have 2 elements"));
            }
            let key = pair[0].as_str().ok_or_else(|| format!("{context}: env key must be a string"))?;
            let value = pair[1].as_str().ok_or_else(|| format!("{context}: env value must be a string"))?;
            out.push((key.to_string(), value.to_string()));
        }
        return Ok(out);
    }
    Err(format!("{context}: `env` must be an object or array of [key, value] pairs"))
}

impl BuildGraph {
    /// Parses and validates a `wasm_rustc.build_graph.v1` JSON document.
    ///
    /// Relative paths in the document are resolved against `base_dir`.
    #[allow(clippy::too_many_lines, reason = "validates JSON schema, DAG acyclicity, and transitive deps in one pass")]
    pub fn parse(text: &str, base_dir: &Path) -> Result<Self, String> {
        let root = json::parse(text).map_err(|error| error.to_string())?;
        let schema = req_str(&root, "schema", "graph")?;
        if schema != SCHEMA_V1 {
            return Err(format!("unsupported build graph schema `{schema}` (expected `{SCHEMA_V1}`)"));
        }
        let _target = req_str(&root, "target", "graph")?;
        let sysroot_libraries = root
            .get("sysroot_libraries")
            .filter(|&val| *val != Value::Null)
            .map(|val| {
                val.as_str()
                    .map(ToString::to_string)
                    .ok_or_else(|| "graph: `sysroot_libraries` must be a string".to_string())
            })
            .transpose()?;

        let start_objects = opt_str_list(&root, "start_objects", "graph")?
            .into_iter()
            .map(|raw| resolve_path(base_dir, &raw))
            .collect();
        let native_libraries = opt_named_paths(&root, "native_libraries", base_dir, "graph")?;
        let archives = opt_named_paths(&root, "archives", base_dir, "graph")?;

        let mut proc_macros = BTreeMap::new();
        if let Some(val) = root.get("proc_macros") {
            let list = val.as_list().ok_or("graph: `proc_macros` must be an array")?;
            for item in list {
                let id = req_str(item, "id", "proc_macro")?.to_string();
                let crate_name = req_str(item, "crate_name", &id)?.to_string();
                let metadata_path = resolve_path(base_dir, req_str(item, "metadata_path", &id)?);
                let program_digest = req_str(item, "program_digest", &id)?.to_string();
                if proc_macros.contains_key(&id) {
                    return Err(format!("graph: duplicate proc_macro id `{id}`"));
                }
                proc_macros.insert(id, ProcMacroSpec { crate_name, metadata_path, program_digest });
            }
        }

        let raw_crates = root.get("crates").and_then(Value::as_list).ok_or("graph: missing array field `crates`")?;

        let mut crates = Vec::with_capacity(raw_crates.len());
        let mut by_id = BTreeMap::new();
        for (index, item) in raw_crates.iter().enumerate() {
            let id = req_str(item, "id", &format!("crates[{index}]"))?.to_string();
            let context = format!("crate `{id}`");
            if by_id.contains_key(&id) {
                return Err(format!("graph: duplicate crate id `{id}`"));
            }
            let crate_name = req_str(item, "crate_name", &context)?.to_string();
            let source_dir = resolve_path(base_dir, req_str(item, "source_dir", &context)?);
            let root_file = req_str(item, "root", &context)?.to_string();
            let flags = opt_str_list(item, "flags", &context)?;
            let env = parse_env(item, &context)?;
            let allow_unstable_features = item
                .get("allow_unstable_features")
                .map(|val| {
                    val.as_bool().ok_or_else(|| format!("{context}: `allow_unstable_features` must be a boolean"))
                })
                .transpose()?
                .unwrap_or(false);
            let out_module = item
                .get("out_module")
                .filter(|&val| *val != Value::Null)
                .map(|val| {
                    val.as_str()
                        .map(|raw| resolve_path(base_dir, raw))
                        .ok_or_else(|| format!("{context}: `out_module` must be a string"))
                })
                .transpose()?;

            let mut deps = Vec::new();
            let dep_field = item.get("deps").or_else(|| item.get("externs"));
            if let Some(val) = dep_field {
                let list = val.as_list().ok_or_else(|| format!("{context}: `deps` must be an array"))?;
                for dep in list {
                    let extern_name = req_str(dep, "extern_name", &context)?.to_string();
                    let dep_id = dep
                        .get("id")
                        .or_else(|| dep.get("dep_id"))
                        .and_then(Value::as_str)
                        .ok_or_else(|| format!("{context}: dep missing string field `id`"))?
                        .to_string();
                    deps.push(CrateDep { extern_name, id: dep_id });
                }
            }

            let mut proc_macro_deps = Vec::new();
            if let Some(val) = item.get("proc_macro_deps") {
                let list = val.as_list().ok_or_else(|| format!("{context}: `proc_macro_deps` must be an array"))?;
                for dep in list {
                    let extern_name = req_str(dep, "extern_name", &context)?.to_string();
                    let proc_macro_id = req_str(dep, "proc_macro_id", &context)?.to_string();
                    if !proc_macros.contains_key(&proc_macro_id) {
                        return Err(format!("{context}: unknown proc_macro_id `{proc_macro_id}`"));
                    }
                    proc_macro_deps.push(ProcMacroDep { extern_name, proc_macro_id });
                }
            }

            by_id.insert(id.clone(), index);
            crates.push(CrateSpec {
                id,
                crate_name,
                source_dir,
                root: root_file,
                flags,
                env,
                allow_unstable_features,
                deps,
                proc_macro_deps,
                out_module,
            });
        }

        let count = crates.len();
        let mut dep_indices = vec![Vec::new(); count];
        let mut dependents = vec![Vec::new(); count];
        for (index, spec) in crates.iter().enumerate() {
            let mut seen_deps = BTreeSet::new();
            for dep in &spec.deps {
                let &target_idx = by_id
                    .get(&dep.id)
                    .ok_or_else(|| format!("crate `{}`: unknown dependency id `{}`", spec.id, dep.id))?;
                if target_idx == index {
                    return Err(format!("crate `{}`: depends on itself", spec.id));
                }
                dep_indices[index].push(target_idx);
                if seen_deps.insert(target_idx) {
                    dependents[target_idx].push(index);
                }
            }
        }

        // Kahn topological sort to reject cycles and produce a deterministic order.
        let mut indegree = vec![0usize; count];
        for (index, deps) in dep_indices.iter().enumerate() {
            let unique: BTreeSet<usize> = deps.iter().copied().collect();
            indegree[index] = unique.len();
        }
        let mut ready: BTreeSet<usize> = (0..count).filter(|&idx| indegree[idx] == 0).collect();
        let mut topo_order = Vec::with_capacity(count);
        while let Some(idx) = ready.pop_first() {
            topo_order.push(idx);
            for &dependent in &dependents[idx] {
                indegree[dependent] -= 1;
                if indegree[dependent] == 0 {
                    ready.insert(dependent);
                }
            }
        }
        if topo_order.len() != count {
            return Err("graph: dependency cycle detected".to_string());
        }

        // Critical-path height: longest path to any downstream sink (so roots of deep chains run first).
        let mut priority = vec![0usize; count];
        for &idx in topo_order.iter().rev() {
            let max_child = dependents[idx].iter().map(|&child| priority[child] + 1).max().unwrap_or(0);
            priority[idx] = max_child;
        }

        // Transitive dependencies in topological order for exact hermetic LibrarySet assembly.
        let mut topo_pos = vec![0usize; count];
        for (pos, &idx) in topo_order.iter().enumerate() {
            topo_pos[idx] = pos;
        }
        let mut transitive_deps: Vec<Vec<usize>> = vec![Vec::new(); count];
        for &idx in &topo_order {
            let mut set = BTreeSet::new();
            for &dep in &dep_indices[idx] {
                set.insert((topo_pos[dep], dep));
                for &anc in &transitive_deps[dep] {
                    set.insert((topo_pos[anc], anc));
                }
            }
            transitive_deps[idx] = set.into_iter().map(|(_, dep)| dep).collect();
        }

        Ok(Self {
            sysroot_libraries,
            start_objects,
            native_libraries,
            archives,
            proc_macros,
            crates,
            #[cfg(test)]
            by_id,
            priority,
            dependents,
            dep_indices,
            transitive_deps,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_dag_order_and_priority() {
        let doc = r#"{
            "schema": "wasm_rustc.build_graph.v1",
            "target": "wasm32-wasip1",
            "crates": [
                {"id": "app", "crate_name": "app", "source_dir": "app", "root": "src/main.rs", "deps": [{"extern_name": "mid", "id": "mid"}]},
                {"id": "mid", "crate_name": "mid", "source_dir": "mid", "root": "src/lib.rs", "deps": [{"extern_name": "leaf", "id": "leaf"}]},
                {"id": "leaf", "crate_name": "leaf", "source_dir": "leaf", "root": "src/lib.rs"},
                {"id": "solo", "crate_name": "solo", "source_dir": "solo", "root": "src/lib.rs"}
            ]
        }"#;
        let graph = BuildGraph::parse(doc, Path::new("/tmp")).expect("valid graph");
        let leaf = graph.by_id["leaf"];
        let mid = graph.by_id["mid"];
        let app = graph.by_id["app"];
        let solo = graph.by_id["solo"];
        assert_eq!(graph.priority[leaf], 2);
        assert_eq!(graph.priority[mid], 1);
        assert_eq!(graph.priority[app], 0);
        assert_eq!(graph.priority[solo], 0);
        assert_eq!(graph.transitive_deps[app], vec![leaf, mid]);
    }

    #[test]
    fn rejects_cycle_and_unknown_dep() {
        let cyclic = r#"{
            "schema": "wasm_rustc.build_graph.v1",
            "target": "wasm32-wasip1",
            "crates": [
                {"id": "a", "crate_name": "a", "source_dir": "a", "root": "lib.rs", "deps": [{"extern_name": "b", "id": "b"}]},
                {"id": "b", "crate_name": "b", "source_dir": "b", "root": "lib.rs", "deps": [{"extern_name": "a", "id": "a"}]}
            ]
        }"#;
        assert!(BuildGraph::parse(cyclic, Path::new("/tmp")).is_err());

        let missing = r#"{
            "schema": "wasm_rustc.build_graph.v1",
            "target": "wasm32-wasip1",
            "crates": [
                {"id": "a", "crate_name": "a", "source_dir": "a", "root": "lib.rs", "deps": [{"extern_name": "ghost", "id": "ghost"}]}
            ]
        }"#;
        assert!(BuildGraph::parse(missing, Path::new("/tmp")).is_err());
    }
}
