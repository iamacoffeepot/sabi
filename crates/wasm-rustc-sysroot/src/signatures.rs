//! Checks that the units of a set of crates agree on every function they share: a symbol one
//! unit imports must have the signature the unit that defines it gave it. Within one unit the
//! lowering refuses a second signature for a name; across units nothing looks, and the link
//! would join a caller and a callee that disagree about arguments and results.
//!
//! Two units disagree when the name has two WASM signatures. The emit program gives a Cranelift
//! signature its WASM form by a fixed rule ([`lowered`]), under which a 128-bit result returned
//! as a value and one returned through a pointer are the same; those are counted apart, as
//! names whose text differs only: they link and run, but the two texts cannot share one unit.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;
use wasm_rustc_contracts::{Linkage, SymbolKind, UnitIr};

/// Where one signature of a name was seen.
#[derive(Default)]
struct Seen {
    defined_in: BTreeSet<String>,
    imported_in: BTreeSet<String>,
}

/// Every signature each shared function name has, over the units given so far: by name, then
/// by WASM form, then by Cranelift text.
#[derive(Default)]
pub struct Signatures {
    by_name: BTreeMap<String, BTreeMap<String, BTreeMap<String, Seen>>>,
}

/// A Cranelift signature (`(i128, i128) -> i128 system_v`) as the WASM signature the emit
/// program gives it. The rule is team emit's (clif-to-wasm's `src/legalize_abi.rs`, the C
/// convention for WASM; stated in `teams/emit/inbox/sysroot-compiler-builtins-and-alloc-pushed.md`):
/// count each result as WASM values, `i128` and `f128` as two; results that count more than one
/// become a first pointer parameter and the function returns nothing; an `i128` or `f128`
/// parameter is two `i64`; `i8` and `i16` travel as `i32`.
pub fn lowered(signature: &str) -> String {
    let inside = signature.split_once('(').map_or("", |(_, rest)| rest);
    let (parameters, after) = inside.split_once(')').unwrap_or((inside, ""));
    // What follows the results is the calling convention, one word.
    let results = after
        .trim()
        .strip_prefix("->")
        .map_or("", |rest| rest.trim().rsplit_once(' ').map_or(rest, |(results, _)| results));

    let types = |list: &str| -> Vec<String> {
        let words = list.split(',').filter_map(|item| item.split_whitespace().next());
        words.map(str::to_owned).collect()
    };
    let wide = |name: &str| name == "i128" || name == "f128";
    let values = |names: &[String]| -> Vec<String> {
        let mut values = Vec::new();
        for name in names {
            match name.as_str() {
                name if wide(name) => values.extend(["i64".to_owned(), "i64".to_owned()]),
                "i8" | "i16" => values.push("i32".to_owned()),
                other => values.push(other.to_owned()),
            }
        }
        values
    };

    let result_types = types(results);
    let mut parameter_values = values(&types(parameters));
    let mut result_values = values(&result_types);
    if result_values.len() > 1 {
        parameter_values.insert(0, "i32".to_owned());
        result_values.clear();
    }
    format!("({}) -> ({})", parameter_values.join(", "), result_values.join(", "))
}

impl Signatures {
    /// Takes one unit's function symbols. A local symbol is the unit's own business: two units
    /// may each have one of the same name.
    pub fn take(&mut self, crate_name: &str, unit: &UnitIr) {
        for symbol in &unit.symbols {
            let SymbolKind::Function { signature, .. } = &symbol.kind else {
                continue;
            };
            if symbol.linkage == Linkage::Local {
                continue;
            }

            let forms = self.by_name.entry(symbol.name.clone()).or_default();
            let seen = forms.entry(lowered(signature)).or_default().entry(signature.clone()).or_default();
            let place = format!("{crate_name}:{}", unit.name);
            if symbol.linkage == Linkage::Import {
                seen.imported_in.insert(place);
            } else {
                seen.defined_in.insert(place);
            }
        }
    }

    /// How many function names were seen.
    pub fn names(&self) -> usize {
        self.by_name.len()
    }

    /// The names with more than one WASM signature, one tab-separated row per Cranelift text of
    /// each: name, WASM form, text, units that define it so, units that import it so.
    pub fn conflicts(&self) -> (usize, String) {
        self.rows(|forms| forms.len() > 1)
    }

    /// The names with one WASM signature written as more than one Cranelift text, rows as
    /// [`Signatures::conflicts`].
    pub fn text_only(&self) -> (usize, String) {
        self.rows(|forms| forms.len() == 1 && forms.values().all(|texts| texts.len() > 1))
    }

    fn rows(&self, wanted: impl Fn(&BTreeMap<String, BTreeMap<String, Seen>>) -> bool) -> (usize, String) {
        let mut names = 0;
        let mut rows = String::new();
        for (name, forms) in self.by_name.iter().filter(|(_, forms)| wanted(forms)) {
            names += 1;
            for (form, texts) in forms {
                for (text, seen) in texts {
                    let list = |places: &BTreeSet<String>| places.iter().cloned().collect::<Vec<_>>().join(",");
                    let _ = writeln!(
                        rows,
                        "{name}\t{form}\t{text}\t{}\t{}",
                        list(&seen.defined_in),
                        list(&seen.imported_in)
                    );
                }
            }
        }
        (names, rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wasm_rustc_contracts::Symbol;

    fn unit(name: &str, symbols: &[(&str, Linkage, &str)]) -> UnitIr {
        let symbols = symbols
            .iter()
            .map(|(name, linkage, signature)| Symbol {
                name: (*name).to_owned(),
                linkage: *linkage,
                kind: SymbolKind::Function { signature: (*signature).to_owned(), import: None },
            })
            .collect();
        UnitIr {
            name: name.to_owned(),
            target: "wasm32-unknown-unknown".to_owned(),
            cranelift_version: String::new(),
            flags: BTreeMap::new(),
            symbols,
            functions: Vec::new(),
            data: Vec::new(),
            source_files: Vec::new(),
            source_locations: Vec::new(),
            debug: None,
        }
    }

    /// Catches the failure this exists for: a call lowered with one result type (`i64`, the
    /// host's word) to a comparison routine defined with another (`i32`), in two units, which
    /// no single unit's lowering can see and which links to an invalid module.
    #[test]
    fn an_import_that_disagrees_with_the_definition_in_another_unit_is_a_conflict() {
        let mut signatures = Signatures::default();
        signatures
            .take("compiler_builtins", &unit("cgu.0", &[("__gttf2", Linkage::Export, "(f128, f128) -> i32 system_v")]));
        signatures.take("program", &unit("cgu.3", &[("__gttf2", Linkage::Import, "(f128, f128) -> i64 system_v")]));
        signatures.take("core", &unit("cgu.4", &[("memcpy", Linkage::Import, "(i32, i32, i32) -> i32 system_v")]));

        let (names, rows) = signatures.conflicts();
        assert_eq!((signatures.names(), names), (2, 1));
        assert_eq!(
            rows,
            "__gttf2\t(i64, i64, i64, i64) -> (i32)\t(f128, f128) -> i32 system_v\tcompiler_builtins:cgu.0\t\n\
             __gttf2\t(i64, i64, i64, i64) -> (i64)\t(f128, f128) -> i64 system_v\t\tprogram:cgu.3\n"
        );
        assert_eq!(signatures.text_only().0, 0);
    }

    /// Catches calling a 128-bit result returned as a value and the same result returned
    /// through a pointer a disagreement: emit gives both one WASM signature, and they link and
    /// run. They are still reported, apart, because one unit cannot hold both texts.
    #[test]
    fn a_wide_result_as_a_value_and_through_a_pointer_differ_in_text_only() {
        let mut signatures = Signatures::default();
        signatures.take(
            "compiler_builtins",
            &unit("cgu.3", &[("__udivti3", Linkage::Export, "(i32 sret, i128, i128) system_v")]),
        );
        signatures.take("core", &unit("cgu.3", &[("__udivti3", Linkage::Import, "(i128, i128) -> i128 system_v")]));

        assert_eq!(signatures.conflicts().0, 0);
        assert_eq!(signatures.text_only().0, 1);
    }

    /// Catches a rule that drifts from emit's: each line is a case team emit stated.
    #[test]
    fn the_wasm_form_follows_emits_rule() {
        assert_eq!(lowered("(i128, i128) -> i128 system_v"), "(i32, i64, i64, i64, i64) -> ()");
        assert_eq!(lowered("(i32 sret, i128, i128) system_v"), "(i32, i64, i64, i64, i64) -> ()");
        assert_eq!(lowered("(f128, f128) -> f128 system_v"), "(i32, i64, i64, i64, i64) -> ()");
        assert_eq!(lowered("(i64, i64) -> i64, i8 system_v"), "(i32, i64, i64) -> ()");
        assert_eq!(lowered("(i8 uext, i16) -> i64 system_v"), "(i32, i32) -> (i64)");
        assert_eq!(lowered("() system_v"), "() -> ()");
    }

    /// Catches counting two units' private helpers of one name as a disagreement.
    #[test]
    fn local_symbols_of_one_name_in_two_units_are_not_compared() {
        let mut signatures = Signatures::default();
        signatures.take("core", &unit("cgu.0", &[("helper", Linkage::Local, "(i32) system_v")]));
        signatures.take("core", &unit("cgu.1", &[("helper", Linkage::Local, "(i64) system_v")]));

        assert_eq!(signatures.conflicts().0, 0);
    }
}
