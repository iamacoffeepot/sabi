//! What one side observed of one program, and its text form in a reference file.

use std::fmt::Write;

#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Outcome {
    /// The compiler reported an error and produced no module.
    CompileFailed,
    /// The compiler finished without an error and nothing was run: all that is observed of a plain
    /// source file (`wasm-rustc-diff file`), which has no `rp_main` to call.
    Compiled,
    /// `rp_main` returned; `buffer` is what the program wrote through `support.rs`.
    Returned { value: u64, buffer: Vec<u8> },
    /// `rp_main` trapped. The reason is the engine's wording, kept for people and never compared.
    Trapped { reason: String },
}

impl Outcome {
    pub fn word(&self) -> &'static str {
        match self {
            Self::CompileFailed => "compile-failed",
            Self::Compiled => "compiled",
            Self::Returned { .. } => "returned",
            Self::Trapped { .. } => "trapped",
        }
    }
}

#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Observation {
    pub outcome: Outcome,
    /// The compiler's diagnostics: each line as rustc writes it under `--error-format=json`.
    pub diagnostics: Vec<String>,
    pub printed: Printed,
}

/// What the compiler printed beside its diagnostics, over every session of the program in order: standard
/// output (what `--print`, `--version`, `--explain` and `--help` write) and the text on standard error that
/// is not a diagnostic line. Natively the second is every line of standard error that is not JSON; in the
/// pipeline it is analyse's `standard_error`, which holds only such text.
#[derive(Clone, PartialEq, Eq, Debug, Default)]
pub struct Printed {
    pub standard_output: Vec<u8>,
    pub standard_error: Vec<u8>,
}

/// What a program's compiler sessions said, gathered as each ends; the program's outcome completes it.
#[derive(Default)]
pub struct Said {
    pub diagnostics: Vec<String>,
    pub printed: Printed,
}

impl Said {
    pub fn ends(self, outcome: Outcome) -> Observation {
        Observation { outcome, diagnostics: self.diagnostics, printed: self.printed }
    }
}

/// What stands in both sides' diagnostics for an error the linker itself reported.
///
/// Native rustc's is "linking with `rust-lld` failed" with notes that hold the linker's command line
/// (the output path, and with more objects a temporary directory of a random name) and the linker's own
/// words; the link program writes an error of its own wording. Neither text can equal the other, and
/// native's is not even the same on two machines. So each such line becomes this one on both sides: that
/// there was a link error, where it stands among the diagnostics, and the session's last lines are
/// compared, and its text is not (`link-error-text` in the not-compared list).
pub const LINK_ERROR: &str = r#"{"$message_type":"diagnostic","message":"<an error from the linker: its text is not compared>","level":"error"}"#;

/// Whether a line of native rustc's diagnostics is its report of a linker that failed
/// (`LinkingFailed`, "linking with `{linker}` failed: {status}", in `rustc_codegen_ssa`).
pub fn is_native_link_error(line: &str) -> bool {
    let message = line.strip_prefix(r#"{"$message_type":"diagnostic","message":"linking with `"#);
    message.is_some_and(|rest| rest.split_once('"').is_some_and(|(text, _)| text.contains("` failed: ")))
}

/// Whether a diagnostic line is an error (as opposed to a warning or a note of its own).
pub fn is_error_level(line: &str) -> bool {
    line.contains(r#""level":"error""#) && !line.contains(r#""level":"warning""#)
}

pub fn to_hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").expect("writing to a string cannot fail");
    }
    text
}

pub fn from_hex(text: &str) -> Result<Vec<u8>, String> {
    if !text.len().is_multiple_of(2) || !text.is_ascii() {
        return Err(format!("`{text}` is not pairs of hex digits"));
    }
    (0..text.len() / 2)
        .map(|index| {
            u8::from_str_radix(&text[index * 2..index * 2 + 2], 16)
                .map_err(|_| format!("`{text}` is not pairs of hex digits"))
        })
        .collect()
}

impl Observation {
    /// The reference file: `key=value` lines for the outcome, the two printed streams in hex, then
    /// `diagnostics=<count>` and that many lines.
    pub fn to_text(&self) -> String {
        let mut text = format!("outcome={}\n", self.outcome.word());
        match &self.outcome {
            Outcome::CompileFailed | Outcome::Compiled => {}
            Outcome::Returned { value, buffer } => {
                let _ = writeln!(text, "ret={value:016x}\nout={}", to_hex(buffer));
            }
            Outcome::Trapped { reason } => {
                let _ = writeln!(text, "trap={reason}");
            }
        }
        let _ = writeln!(text, "standard-output={}", to_hex(&self.printed.standard_output));
        let _ = writeln!(text, "standard-error={}", to_hex(&self.printed.standard_error));
        let _ = writeln!(text, "diagnostics={}", self.diagnostics.len());
        for line in &self.diagnostics {
            text.push_str(line);
            text.push('\n');
        }
        text
    }

    pub fn from_text(text: &str) -> Result<Self, String> {
        let mut lines = text.lines();
        let mut field = |key: &str| -> Result<String, String> {
            let line = lines.next().ok_or_else(|| format!("ends before `{key}=`"))?;
            let value = line.strip_prefix(key).and_then(|rest| rest.strip_prefix('='));
            value.map(str::to_string).ok_or_else(|| format!("expected `{key}=`, found `{line}`"))
        };

        let outcome = match field("outcome")?.as_str() {
            "compile-failed" => Outcome::CompileFailed,
            "compiled" => Outcome::Compiled,
            "returned" => {
                let value = u64::from_str_radix(&field("ret")?, 16).map_err(|error| format!("ret: {error}"))?;
                Outcome::Returned { value, buffer: from_hex(&field("out")?)? }
            }
            "trapped" => Outcome::Trapped { reason: field("trap")? },
            other => return Err(format!("unknown outcome `{other}`")),
        };
        let printed = Printed {
            standard_output: from_hex(&field("standard-output")?)?,
            standard_error: from_hex(&field("standard-error")?)?,
        };
        let count: usize = field("diagnostics")?.parse().map_err(|error| format!("diagnostics: {error}"))?;
        let diagnostics: Vec<String> = lines.map(str::to_string).collect();
        if diagnostics.len() != count {
            return Err(format!("says diagnostics={count} but holds {} lines", diagnostics.len()));
        }
        Ok(Self { outcome, diagnostics, printed })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches a reference file that does not read back as what was recorded, for each outcome.
    #[test]
    fn text_form_reads_back() {
        let observations = [
            Observation {
                outcome: Outcome::CompileFailed,
                diagnostics: vec!["{\"a\":1}".into(), "{\"b\":\"x=y\"}".into()],
                printed: Printed::default(),
            },
            Observation {
                outcome: Outcome::Compiled,
                diagnostics: vec!["{\"w\":1}".into()],
                printed: Printed {
                    standard_output: b"wasm32-unknown-unknown\n".to_vec(),
                    standard_error: b"note: not json\n".to_vec(),
                },
            },
            Observation {
                outcome: Outcome::Returned { value: u64::MAX - 1, buffer: vec![0, 0xff, 0x10] },
                diagnostics: vec![],
                printed: Printed::default(),
            },
            Observation {
                outcome: Outcome::Returned { value: 0, buffer: vec![] },
                diagnostics: vec!["{}".into()],
                printed: Printed::default(),
            },
            Observation {
                outcome: Outcome::Trapped { reason: "wasm `unreachable` instruction executed".into() },
                diagnostics: vec![],
                printed: Printed::default(),
            },
        ];
        for observation in observations {
            assert_eq!(Observation::from_text(&observation.to_text()), Ok(observation));
        }
    }

    /// Catches the link error rule taking an ordinary error for the linker's, or missing the linker's.
    #[test]
    fn only_the_linkers_failure_is_a_link_error() {
        let linker = r#"{"$message_type":"diagnostic","message":"linking with `rust-lld` failed: exit status: 1","code":null,"level":"error","spans":[],"children":[]}"#;
        let ordinary = r#"{"$message_type":"diagnostic","message":"mismatched types","code":{"code":"E0308"},"level":"error","spans":[]}"#;
        let quoting = r#"{"$message_type":"diagnostic","message":"cannot find value `linking with `x` failed: ` in this scope","level":"error"}"#;
        assert!(is_native_link_error(linker));
        assert!(!is_native_link_error(ordinary));
        assert!(!is_native_link_error(quoting));
        assert!(is_error_level(LINK_ERROR));
    }

    /// Catches a truncated reference file being read as a shorter, valid one.
    #[test]
    fn missing_diagnostic_line_is_refused() {
        let text = "outcome=compile-failed\nstandard-output=\nstandard-error=\ndiagnostics=2\n{}\n";
        assert!(Observation::from_text(text).is_err());
    }
}
