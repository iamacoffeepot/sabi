//! The target features the session is told for a WASM target: what `cfg(target_feature = ...)` and
//! `--print cfg` are made from.
//!
//! Upstream's Cranelift backend answers with a hand-written list for x86_64 and aarch64 and with nothing for
//! every other architecture, so for a WASM target a crate saw no feature at all where native rustc gives six
//! for the default CPU. The LLVM path asks LLVM which features the target CPU has
//! (`rustc_codegen_llvm/src/llvm_util.rs`, `target_config`) and hands that to the shared
//! `internal_target_features`, which adds `-C target-feature` and the implied features. We have no LLVM to ask,
//! so the CPUs are a table here, and the rest is the same shared function.

use rustc_codegen_ssa::target_features::internal_target_features;
use rustc_codegen_ssa::TargetConfig;
use crate::backend::BackendSession;

/// The features LLVM gives each WASM CPU, by their Rust names.
///
/// Taken from native rustc of the version in hand, which is the reference:
/// `RUSTC_BOOTSTRAP=1 rustc --print cfg --target wasm32-unknown-unknown -C target-cpu=<cpu>` (the variable
/// makes it print the unstable names too). A CPU LLVM does not know gets a warning and no feature there, and
/// no feature here.
const CPU_FEATURES: &[(&str, &[&str])] = &[
    ("mvp", &[]),
    ("generic", &["bulk-memory", "multivalue", "mutable-globals", "nontrapping-fptoint", "reference-types", "sign-ext"]),
    ("lime1", &["extended-const", "multivalue", "mutable-globals", "nontrapping-fptoint", "sign-ext"]),
    (
        "bleeding-edge",
        &[
            "atomics",
            "bulk-memory",
            "exception-handling",
            "extended-const",
            "gc",
            "multivalue",
            "mutable-globals",
            "nontrapping-fptoint",
            "reference-types",
            "relaxed-simd",
            "sign-ext",
            "simd128",
            "tail-call",
        ],
    ),
];

/// Sets the features of a WASM target in `config`; any other target keeps upstream's answer.
pub fn follow_wasm_target(sess: &BackendSession, config: &mut TargetConfig) {
    if !sess.target.is_like_wasm {
        return;
    }

    let cpu = sess.opts.cg.target_cpu.as_deref().unwrap_or(sess.target.cpu.as_ref());
    let spec_features: &str = sess.target.features.as_ref();
    config.internal_target_features = internal_target_features::<0>(
        sess,
        |_feature| Default::default(),
        |feature| base_has_feature(cpu, spec_features, feature),
    );
}

/// Whether the target has `feature` before `-C target-feature` is applied: the target's own feature list
/// (`+name` and `-name`, as `wasm32-wasip1-threads` turns `atomics` on) decides first, then the CPU.
fn base_has_feature(cpu: &str, spec_features: &str, feature: &str) -> bool {
    let set_by_target = spec_features.split(',').rev().find_map(|flag| {
        let enabled = flag.starts_with('+');
        let disabled = flag.starts_with('-');
        let names_feature = (enabled || disabled) && &flag[1..] == feature;
        names_feature.then_some(enabled)
    });
    let of_cpu = CPU_FEATURES.iter().find(|(name, _)| *name == cpu).map_or(&[][..], |(_, features)| *features);
    set_by_target.unwrap_or_else(|| of_cpu.contains(&feature))
}

#[cfg(test)]
mod tests {
    use super::base_has_feature;

    /// Would catch a target's own list being ignored: `wasm32-wasip1-threads` has `atomics` on the default CPU,
    /// which the CPU's row does not give.
    #[test]
    fn the_targets_own_list_adds_to_the_cpu_and_takes_from_it() {
        let threads = "+atomics,+bulk-memory,+mutable-globals";
        assert!(base_has_feature("generic", threads, "atomics"));
        assert!(!base_has_feature("generic", "", "atomics"));
        assert!(!base_has_feature("generic", "-sign-ext", "sign-ext"));
        assert!(base_has_feature("generic", "-sign-ext", "multivalue"));
    }

    /// Would catch an unknown CPU being read as the default one: LLVM ignores it and gives no feature.
    #[test]
    fn a_cpu_that_is_not_in_the_table_has_no_feature() {
        assert!(!base_has_feature("nonsense", "", "bulk-memory"));
        assert!(base_has_feature("nonsense", "+bulk-memory", "bulk-memory"));
        assert!(!base_has_feature("mvp", "", "sign-ext"));
    }
}
