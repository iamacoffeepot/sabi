//! The Cargo profile of one unit, as `cargo build --unit-graph` resolves it, and the rustc flags it stands for.

use super::json::Value;

/// The settings of a unit's profile that change what rustc is told.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Profile {
    pub opt_level: String,
    pub debug_info: String,
    pub debug_assertions: bool,
    pub overflow_checks: bool,
    pub panic: String,
    /// None when no profile sets it: rustc then chooses the number itself.
    pub codegen_units: Option<u32>,
    pub strip: String,
    pub lto: String,
}

/// The settings a `cargo xtask graph` command line gives for every crate in place of the profile's. Each is None
/// when its flag was not given.
#[derive(Debug, Clone, Copy, Default)]
pub struct ProfileOverrides<'a> {
    pub opt_level: Option<&'a str>,
    pub panic: Option<&'a str>,
    pub codegen_units: Option<u32>,
}

impl Profile {
    /// Reads the `profile` object of a unit.
    pub fn parse(profile: &Value) -> Result<Self, String> {
        let field = |name: &str| profile.get(name).ok_or_else(|| format!("unit profile missing `{name}`"));
        let text = |name: &str| {
            let value = field(name)?.as_str().ok_or_else(|| format!("unit profile `{name}` is not text"))?;
            Ok::<_, String>(value.to_owned())
        };
        let switch = |name: &str| match field(name)? {
            Value::Bool(on) => Ok(*on),
            other => Err(format!("unit profile `{name}` is not true or false: {}", other.to_compact_string())),
        };

        let debug_info = match field("debuginfo")? {
            Value::Number(level) => level.clone(),
            Value::Text(name) => name.clone(),
            other => return Err(format!("unit profile `debuginfo` is unknown: {}", other.to_compact_string())),
        };
        let codegen_units = match field("codegen_units")? {
            Value::Null => None,
            Value::Number(units) => {
                Some(units.parse().map_err(|_| format!("unit profile `codegen_units` is unknown: {units}"))?)
            }
            other => return Err(format!("unit profile `codegen_units` is unknown: {}", other.to_compact_string())),
        };

        // `{"resolved": {"Named": "debuginfo"}}`, or `{"deferred": "None"}` when nothing is stripped.
        let strip = field("strip")?;
        let strip = ["resolved", "deferred"]
            .iter()
            .find_map(|state| strip.get(state)?.get("Named")?.as_str())
            .unwrap_or("none")
            .to_owned();

        Ok(Self {
            opt_level: text("opt_level")?,
            debug_info,
            debug_assertions: switch("debug_assertions")?,
            overflow_checks: switch("overflow_checks")?,
            panic: text("panic")?,
            codegen_units,
            strip,
            lto: text("lto")?,
        })
    }

    /// Whether the profile asks for optimization across crates, which the Cranelift backend refuses.
    pub fn asks_for_lto(&self) -> bool {
        matches!(self.lto.as_str(), "true" | "fat" | "thin")
    }

    /// The `-C` flags Cargo gives rustc for this profile, each as its two words. A flag whose value is already
    /// rustc's own default is left out, as Cargo leaves it out.
    pub fn flags(&self, overrides: ProfileOverrides<'_>) -> Vec<String> {
        let opt_level = overrides.opt_level.unwrap_or(&self.opt_level);
        let mut settings = vec![format!("opt-level={opt_level}"), "embed-bitcode=no".to_owned()];

        if self.debug_info != "0" {
            settings.push(format!("debuginfo={}", self.debug_info));
        }
        if self.strip != "none" {
            settings.push(format!("strip={}", self.strip));
        }

        // rustc turns both checks on at `opt-level=0` and off above it, and overflow checks follow debug assertions.
        let checks_by_default = opt_level == "0";
        if self.debug_assertions != checks_by_default {
            settings.push(format!("debug-assertions={}", on_or_off(self.debug_assertions)));
        }
        if self.overflow_checks != self.debug_assertions {
            settings.push(format!("overflow-checks={}", on_or_off(self.overflow_checks)));
        }

        // `unwind` is what a profile says when it sets nothing, and Cargo then leaves the choice to the target.
        match overrides.panic {
            Some(panic) => settings.push(format!("panic={panic}")),
            None if self.panic != "unwind" => settings.push(format!("panic={}", self.panic)),
            None => {}
        }
        if let Some(units) = overrides.codegen_units.or(self.codegen_units) {
            settings.push(format!("codegen-units={units}"));
        }

        settings.into_iter().flat_map(|setting| ["-C".to_owned(), setting]).collect()
    }
}

const fn on_or_off(on: bool) -> &'static str {
    if on {
        "on"
    } else {
        "off"
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::graph::json;

    /// `[profile.release]` as Cargo resolves it when the manifest says nothing.
    const RELEASE: &str = r#"{"name": "release", "opt_level": "3", "lto": "false", "codegen_backend": null,
        "codegen_units": null, "debuginfo": 0, "split_debuginfo": null, "debug_assertions": false,
        "overflow_checks": false, "rpath": false, "incremental": false, "panic": "unwind",
        "strip": {"resolved": {"Named": "debuginfo"}}}"#;

    pub fn release() -> Profile {
        Profile::parse(&json::parse(RELEASE).expect("json")).expect("profile")
    }

    fn settings(profile: &Profile, overrides: ProfileOverrides<'_>) -> Vec<String> {
        profile.flags(overrides).into_iter().filter(|word| word != "-C").collect()
    }

    /// Catches a setting of `[profile.release]` that never reaches rustc: the program then builds and gives another
    /// answer than Cargo's, as `overflow-checks = true` did.
    #[test]
    fn every_setting_a_manifest_makes_reaches_rustc() {
        let text = r#"{"name": "release", "opt_level": "s", "lto": "thin", "codegen_backend": null,
            "codegen_units": 1, "debuginfo": "line-tables-only", "split_debuginfo": null, "debug_assertions": false,
            "overflow_checks": true, "rpath": false, "incremental": false, "panic": "abort",
            "strip": {"deferred": "None"}}"#;
        let profile = Profile::parse(&json::parse(text).expect("json")).expect("profile");

        assert_eq!(
            settings(&profile, ProfileOverrides::default()),
            [
                "opt-level=s",
                "embed-bitcode=no",
                "debuginfo=line-tables-only",
                "overflow-checks=on",
                "panic=abort",
                "codegen-units=1",
            ]
        );
        assert!(profile.asks_for_lto());
    }

    /// Catches a default build given flags that Cargo does not give: every stored result would be made again.
    #[test]
    fn a_manifest_that_sets_nothing_adds_no_flags() {
        assert_eq!(
            settings(&release(), ProfileOverrides::default()),
            ["opt-level=3", "embed-bitcode=no", "strip=debuginfo"]
        );
        assert!(!release().asks_for_lto());
    }

    /// Catches `--opt-level 0` turning on checks that the profile leaves off, since rustc's own default follows the
    /// level and not the profile.
    #[test]
    fn an_override_keeps_the_checks_of_the_profile() {
        let overrides = ProfileOverrides { opt_level: Some("0"), panic: Some("abort"), codegen_units: Some(4) };
        assert_eq!(
            settings(&release(), overrides),
            [
                "opt-level=0",
                "embed-bitcode=no",
                "strip=debuginfo",
                "debug-assertions=off",
                "panic=abort",
                "codegen-units=4",
            ]
        );
    }

    #[test]
    fn debug_assertions_bring_overflow_checks_unless_the_profile_says_no() {
        let both = Profile { debug_assertions: true, overflow_checks: true, ..release() };
        assert!(both.flags(ProfileOverrides::default()).contains(&"debug-assertions=on".to_owned()));
        assert!(!both.flags(ProfileOverrides::default()).iter().any(|word| word.starts_with("overflow-checks")));

        let one = Profile { debug_assertions: true, ..release() };
        assert!(one.flags(ProfileOverrides::default()).contains(&"overflow-checks=off".to_owned()));
    }
}
