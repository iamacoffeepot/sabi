//! Compares two observations of one program. Behaviour is compared, never the module's bytes.

use crate::observation::{Observation, Outcome, Printed, to_hex};

/// The channels a difference can be in. `COMPARED` and `NOT_COMPARED` are printed with every result.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub enum Channel {
    /// Compiled or not, and returned or trapped.
    Outcome,
    /// The value `rp_main` returned.
    Return,
    /// The bytes the program wrote to its output buffer.
    Buffer,
    /// The compiler's diagnostics, as whole JSON lines of text.
    Diagnostics,
    /// What the compiler printed beside its diagnostics (`Printed`): both streams, byte for byte.
    Printed,
}

pub const COMPARED: &str = "outcome,return,buffer,diagnostics,printed";
pub const NOT_COMPARED: &str =
    "module-bytes,trap-reason,panic-message,output-before-a-trap,nan-payload,timing,link-error-text";

/// The same two lists for a plain source file (`wasm-rustc-diff file`), which is compiled and never run.
pub const COMPARED_OF_A_PLAIN_FILE: &str = "outcome,diagnostics,printed";
pub const NOT_COMPARED_OF_A_PLAIN_FILE: &str = "run-behaviour,module-bytes,timing,link-error-text";

impl Channel {
    pub fn word(self) -> &'static str {
        match self {
            Self::Outcome => "outcome",
            Self::Return => "return",
            Self::Buffer => "buffer",
            Self::Diagnostics => "diagnostics",
            Self::Printed => "printed",
        }
    }

    pub fn from_word(word: &str) -> Option<Self> {
        [Self::Outcome, Self::Return, Self::Buffer, Self::Diagnostics, Self::Printed]
            .into_iter()
            .find(|channel| channel.word() == word)
    }
}

pub struct Difference {
    pub channel: Channel,
    /// What differs, for a person: both values, or where the first difference is.
    pub detail: String,
}

const EXCERPT_CHARS: usize = 240;

fn excerpt(text: &str) -> String {
    let mut short: String = text.chars().take(EXCERPT_CHARS).collect();
    if short.len() < text.len() {
        short.push_str("...");
    }
    short
}

fn buffer_detail(left: &[u8], right: &[u8]) -> String {
    let first = left.iter().zip(right).position(|(a, b)| a != b).unwrap_or_else(|| left.len().min(right.len()));
    let from = first.saturating_sub(4);
    let show = |bytes: &[u8]| to_hex(&bytes[from.min(bytes.len())..bytes.len().min(first + 12)]);
    format!(
        "left_bytes={} right_bytes={} first_difference_at={first} left_there={} right_there={}",
        left.len(),
        right.len(),
        show(left),
        show(right)
    )
}

fn diagnostics_detail(left: &[String], right: &[String]) -> String {
    let first = left.iter().zip(right).position(|(a, b)| a != b).unwrap_or_else(|| left.len().min(right.len()));
    let line = |lines: &[String]| lines.get(first).map_or_else(|| "<no line>".to_string(), |text| excerpt(text));
    format!(
        "left_lines={} right_lines={} first_difference_at_line={}\n    left:  {}\n    right: {}",
        left.len(),
        right.len(),
        first + 1,
        line(left),
        line(right)
    )
}

/// Which printed stream differs first, and where, as `buffer_detail` says it.
fn printed_detail(left: &Printed, right: &Printed) -> String {
    if left.standard_output != right.standard_output {
        let detail = buffer_detail(&left.standard_output, &right.standard_output);
        return format!("stream=standard-output {detail}");
    }
    let detail = buffer_detail(&left.standard_error, &right.standard_error);
    format!("stream=standard-error {detail}")
}

pub fn compare(left: &Observation, right: &Observation) -> Vec<Difference> {
    let mut differences = Vec::new();
    match (&left.outcome, &right.outcome) {
        (
            Outcome::Returned { value: left_value, buffer: left_buffer },
            Outcome::Returned { value: right_value, buffer: right_buffer },
        ) => {
            if left_value != right_value {
                differences.push(Difference {
                    channel: Channel::Return,
                    detail: format!("left={left_value:016x} right={right_value:016x}"),
                });
            }
            if left_buffer != right_buffer {
                differences
                    .push(Difference { channel: Channel::Buffer, detail: buffer_detail(left_buffer, right_buffer) });
            }
        }
        (Outcome::Trapped { .. }, Outcome::Trapped { .. })
        | (Outcome::CompileFailed, Outcome::CompileFailed)
        | (Outcome::Compiled, Outcome::Compiled) => {}
        (left_outcome, right_outcome) => {
            differences.push(Difference {
                channel: Channel::Outcome,
                detail: format!("left={} right={}", left_outcome.word(), right_outcome.word()),
            });
        }
    }
    if left.diagnostics != right.diagnostics {
        differences.push(Difference {
            channel: Channel::Diagnostics,
            detail: diagnostics_detail(&left.diagnostics, &right.diagnostics),
        });
    }
    if left.printed != right.printed {
        differences
            .push(Difference { channel: Channel::Printed, detail: printed_detail(&left.printed, &right.printed) });
    }
    differences
}

/// Both sides trapped but the engine worded it differently: reported, never counted.
pub fn trap_reason_note(left: &Observation, right: &Observation) -> Option<String> {
    match (&left.outcome, &right.outcome) {
        (Outcome::Trapped { reason: left_reason }, Outcome::Trapped { reason: right_reason })
            if left_reason != right_reason =>
        {
            Some(format!("left=`{left_reason}` right=`{right_reason}`"))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn returned(value: u64, buffer: &[u8]) -> Observation {
        Observation {
            outcome: Outcome::Returned { value, buffer: buffer.to_vec() },
            diagnostics: vec![],
            printed: Printed::default(),
        }
    }

    fn channels(left: &Observation, right: &Observation) -> Vec<Channel> {
        compare(left, right).iter().map(|difference| difference.channel).collect()
    }

    /// Catches a comparison that looks at only one of the two things a returning program reports.
    #[test]
    fn return_and_buffer_are_separate_channels() {
        assert_eq!(channels(&returned(1, b"ab"), &returned(1, b"ab")), []);
        assert_eq!(channels(&returned(1, b"ab"), &returned(2, b"ab")), [Channel::Return]);
        assert_eq!(channels(&returned(1, b"ab"), &returned(1, b"ac")), [Channel::Buffer]);
        assert_eq!(channels(&returned(1, b"ab"), &returned(1, b"abc")), [Channel::Buffer]);
        assert_eq!(channels(&returned(1, b"ab"), &returned(2, b"")), [Channel::Return, Channel::Buffer]);
    }

    /// Catches a trap being taken for a return of some default value, and trap wording being compared.
    #[test]
    fn a_trap_differs_from_a_return_but_not_from_another_trap() {
        let trapped = |reason: &str| Observation {
            outcome: Outcome::Trapped { reason: reason.into() },
            diagnostics: vec![],
            printed: Printed::default(),
        };
        assert_eq!(channels(&trapped("unreachable"), &returned(0, b"")), [Channel::Outcome]);
        assert_eq!(channels(&trapped("unreachable"), &trapped("integer divide by zero")), []);
        assert!(trap_reason_note(&trapped("unreachable"), &trapped("integer divide by zero")).is_some());
    }

    /// Catches diagnostics being ignored when the run behaviour agrees (a lost or changed warning).
    #[test]
    fn diagnostics_differ_on_their_own() {
        let mut warned = returned(1, b"");
        warned.diagnostics.push("{\"level\":\"warning\"}".into());
        assert_eq!(channels(&warned, &returned(1, b"")), [Channel::Diagnostics]);
    }

    /// Catches printed text being ignored, or read as a diagnostic: a `--print` answer or a stray line
    /// on standard error that differs is a difference of its own channel, in either stream.
    #[test]
    fn printed_text_differs_on_its_own() {
        let mut printed = returned(1, b"");
        printed.printed.standard_output = b"wasm32-unknown-unknown\n".to_vec();
        assert_eq!(channels(&printed, &returned(1, b"")), [Channel::Printed]);
        let mut complained = returned(1, b"");
        complained.printed.standard_error = b"a line\n".to_vec();
        assert_eq!(channels(&returned(1, b""), &complained), [Channel::Printed]);
    }
}
