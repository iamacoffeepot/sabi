//! The run log: `<store>/runs.jsonl`, one JSON object per line, appended under a lock. It stands in for the journal
//! of the owner's runtime, and its events take their names from there.
//!
//! The runner writes the log and never reads it back. What a later run needs from an earlier one, the result of a
//! pair and the answer of a task, is kept where it is found by name ([`crate::remembered`]), so a run costs the
//! same however long the log has grown.

use crate::parts::{Entry, Instances, Parts};
use crate::task::Dependency;
use crate::{Fault, Ran, Request, Start};
use std::fmt::Write as _;
use std::fs::{self, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};
use wasm_rustc_digest::Digest;
use wasm_rustc_store::Store;

/// The run log of one store.
pub struct RunLog {
    root: PathBuf,
}

impl RunLog {
    /// The run log beside `store`'s artifacts.
    #[must_use]
    pub fn of(store: &Store) -> Self {
        Self { root: store.root().to_path_buf() }
    }

    fn path(&self) -> PathBuf {
        self.root.join("runs.jsonl")
    }

    /// The files that keep the standard output and error of a run of this pair, emptied and opened to append, so
    /// that a second handle on one of them (a macro session's standard error) never overwrites the first's bytes.
    pub(crate) fn output_files(&self, request: &Request) -> io::Result<(fs::File, fs::File)> {
        let name = format!("{}-{}", request.program, request.input);
        let directory = self.root.join(".output");
        fs::create_dir_all(&directory)?;
        let emptied = |suffix: &str| {
            let path = directory.join(format!("{name}.{suffix}"));
            fs::File::create(&path)?;
            OpenOptions::new().append(true).open(path)
        };
        Ok((emptied("stdout")?, emptied("stderr")?))
    }

    fn append(&self, line: &str) -> io::Result<()> {
        fs::create_dir_all(&self.root)?;
        let mut file = OpenOptions::new().create(true).read(true).append(true).open(self.path())?;

        // One writer at a time, so two runners never interleave the bytes of two lines.
        file.lock()?;
        let written = write_line(&mut file, line);
        file.unlock()?;
        written
    }

    pub(crate) fn transition(&self, request: &Request, ran: &Ran) -> io::Result<()> {
        let (program, input) = (request.program, request.input);
        let Ran { result, wall_millis, memory_bytes, load, start, entry } = ran;
        let (load_millis, compiled) = (load.millis, load.compiled);
        // A run started from a library-set snapshot names the set; a fresh run says nothing more than it did.
        let snapshot = match start {
            Start::Fresh => String::new(),
            Start::Snapshot(set) => format!(r#""snapshot":"{set}","#),
        };
        // A run taken in parts names its pauses; a whole run says nothing more than it did.
        let pauses = match entry {
            Entry::Whole => String::new(),
            Entry::InParts(Parts { pauses, instances, .. }) => {
                let numbers: Vec<String> = pauses.iter().map(ToString::to_string).collect();
                let instances = match instances {
                    Instances::Same => "",
                    Instances::Fresh => r#""instances":"fresh","#,
                };
                format!(r#""pauses":[{}],{instances}"#, numbers.join(","))
            }
        };
        self.append(&format!(
            r#"{{"event":"transition","program":"{program}","input":"{input}","result":"{result}","wall_millis":{wall_millis},"memory_bytes":{memory_bytes},"load_millis":{load_millis},"compiled":{compiled},{snapshot}{pauses}"at":"{}"}}"#,
            now()
        ))
    }

    pub(crate) fn memoized(&self, request: &Request, result: Digest) -> io::Result<()> {
        let (program, input) = (request.program, request.input);
        self.append(&format!(
            r#"{{"event":"memoized","program":"{program}","input":"{input}","result":"{result}","at":"{}"}}"#,
            now()
        ))
    }

    /// A task answered: `task`, given to the program of `request` paused at `pause`, answered `answer`, which is
    /// remembered under `key` and depended on `dependencies`.
    pub(crate) fn task(
        &self,
        request: &Request,
        pause: i32,
        task: Digest,
        key: Digest,
        answer: Digest,
        dependencies: &[Dependency],
    ) -> io::Result<()> {
        let (program, input) = (request.program, request.input);
        let listed: Vec<String> = dependencies
            .iter()
            .map(|dependency| format!(r#"{{"name":"{}","digest":"{}"}}"#, dependency.name, dependency.digest))
            .collect();
        let dependencies = listed.join(",");
        self.append(&format!(
            r#"{{"event":"task","key":"{key}","answer":"{answer}","program":"{program}","input":"{input}","pause":{pause},"task":"{task}","dependencies":[{dependencies}],"at":"{}"}}"#,
            now()
        ))
    }

    /// The `units` of the run of `request` were lowered by tasks, one unit a task, and the run was handed them.
    /// It waited `tasks_millis` for its tasks in all: keeping the program, and naming and lowering the units.
    pub(crate) fn units_by_tasks(&self, request: &Request, units: usize, tasks_millis: u64) -> io::Result<()> {
        let (program, input) = (request.program, request.input);
        self.append(&format!(
            r#"{{"event":"units-by-tasks","program":"{program}","input":"{input}","units":{units},"tasks_millis":{tasks_millis},"at":"{}"}}"#,
            now()
        ))
    }

    /// A task that has no answer: its instance stopped with `fault`.
    pub(crate) fn task_fault(
        &self,
        request: &Request,
        pause: i32,
        task: Digest,
        key: Digest,
        fault: &Fault,
    ) -> io::Result<()> {
        let (program, input, reason) = (request.program, request.input, fault.reason);
        let detail = json_text(&fault.detail);
        self.append(&format!(
            r#"{{"event":"task-fault","key":"{key}","program":"{program}","input":"{input}","pause":{pause},"task":"{task}","reason":"{reason}","detail":{detail},"at":"{}"}}"#,
            now()
        ))
    }

    /// A run from the snapshot of `set` that reached a bound, `fault`, and is run again fresh: the event that comes
    /// before the fresh run's own.
    pub(crate) fn retried(&self, request: &Request, set: Digest, fault: &Fault) -> io::Result<()> {
        let (program, input, reason) = (request.program, request.input, fault.reason);
        self.append(&format!(
            r#"{{"event":"retried","program":"{program}","input":"{input}","snapshot":"{set}","reason":"{reason}","at":"{}"}}"#,
            now()
        ))
    }

    /// A run whose result cannot be taken for a whole run's (it took something its tasks worked out and its
    /// compilation failed, or its program said so) and is run again whole: the event that comes before the whole
    /// run's own.
    pub(crate) fn whole_again(&self, request: &Request) -> io::Result<()> {
        let (program, input) = (request.program, request.input);
        self.append(&format!(r#"{{"event":"whole-again","program":"{program}","input":"{input}","at":"{}"}}"#, now()))
    }

    pub(crate) fn fault(&self, request: &Request, fault: &Fault, wall_millis: u64) -> io::Result<()> {
        let (program, input, reason) = (request.program, request.input, fault.reason);
        let detail = json_text(&fault.detail);
        // Only a program that ran has a size: a program that died for want of memory says here how far it had grown.
        let memory = fault.memory_bytes.map_or_else(String::new, |bytes| format!(r#""memory_bytes":{bytes},"#));
        self.append(&format!(
            r#"{{"event":"fault","program":"{program}","input":"{input}","reason":"{reason}","detail":{detail},"wall_millis":{wall_millis},{memory}"at":"{}"}}"#,
            now()
        ))
    }
}

/// Writes `line` at the end of the log as a line of its own. A write the disk cut short leaves a line without its
/// end, and the next line would be joined to it; so a log that does not end in a line break gets one first.
fn write_line(file: &mut fs::File, line: &str) -> io::Result<()> {
    let mut last = *b"\n";
    if file.metadata()?.len() > 0 {
        file.seek(SeekFrom::End(-1))?;
        file.read_exact(&mut last)?;
    }

    let lead = if last == *b"\n" {
        ""
    } else {
        "\n"
    };
    file.write_all(format!("{lead}{line}\n").as_bytes())
}

/// `text` as a JSON string, quotes included.
#[must_use]
pub fn json_text(text: &str) -> String {
    let mut out = String::from("\"");
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            control if u32::from(control) < 0x20 => {
                let _ = write!(out, "\\u{:04x}", u32::from(control));
            }
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

/// The time now as `YYYY-MM-DDTHH:MM:SSZ`. It is written for the experiment's timings and read by no program.
fn now() -> String {
    let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |since| since.as_secs());
    timestamp(since_epoch)
}

/// Seconds since the Unix epoch as a UTC date and time, by the usual days-to-civil-date arithmetic.
fn timestamp(since_epoch_secs: u64) -> String {
    let days = since_epoch_secs / 86_400;
    let in_day = since_epoch_secs % 86_400;

    // Days are counted from 0000-03-01, so that a leap day is the last day of its year.
    let shifted = days + 719_468;
    let era = shifted / 146_097;
    let day_of_era = shifted % 146_097;
    let year_of_era = (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);

    let (hour, minute, second) = (in_day / 3_600, in_day % 3_600 / 60, in_day % 60);
    format!("{year:04}-{month:02}-{day:02}T{hour:02}:{minute:02}:{second:02}Z")
}

#[cfg(test)]
#[allow(clippy::unwrap_used, reason = "test assertions")]
mod tests {
    use super::{RunLog, json_text, timestamp};
    use std::env;
    use std::fs;
    use std::path::PathBuf;
    use wasm_rustc_digest::Digest;

    /// An empty directory for one test's log, under the build's own directory and never the system's.
    fn scratch(name: &str) -> PathBuf {
        let target = env::var_os("CARGO_TARGET_DIR")
            .map_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target"), PathBuf::from);
        let directory = target.join("wasm-rustc-run-log-tests").join(name);
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir_all(&directory).unwrap();
        directory
    }

    fn transition_line(program: Digest, input: Digest, result: Digest) -> String {
        format!(
            r#"{{"event":"transition","program":"{program}","input":"{input}","result":"{result}","wall_millis":1,"load_millis":1,"compiled":true,"at":"2026-12-05T00:00:00Z"}}"#
        )
    }

    #[test]
    fn a_line_written_after_a_cut_one_stands_alone() {
        // Catches an append joining its line to one the disk cut short: whoever reads the log by lines would lose
        // the new event with the cut one.
        let (program, input, result) = (Digest::of(b"program"), Digest::of(b"input"), Digest::of(b"result"));
        let log = RunLog { root: scratch("cut") };
        fs::write(log.path(), r#"{"event":"transition","program":"0000","inp"#).unwrap();
        let line = transition_line(program, input, result);
        log.append(&line).unwrap();

        let written = fs::read_to_string(log.path()).unwrap();
        assert_eq!(written.lines().nth(1), Some(line.as_str()));
        assert_eq!(written.lines().count(), 2);
    }

    #[test]
    fn a_timestamp_is_the_civil_date() {
        // Catches an off-by-one around a leap day or a year's end in the hand-written date arithmetic.
        assert_eq!(timestamp(0), "1970-01-01T00:00:00Z");
        assert_eq!(timestamp(951_782_399), "2000-02-28T23:59:59Z");
        assert_eq!(timestamp(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(timestamp(1_796_428_800), "2026-12-05T00:00:00Z");
        assert_eq!(timestamp(1_798_761_599), "2026-12-31T23:59:59Z");
    }

    #[test]
    fn a_detail_cannot_break_a_log_line() {
        // Catches a fault detail with a quote or a line break splitting one log line into two, or forging a field.
        let detail = "said \"x\"\nthen\t\\ stopped\u{1}";
        assert_eq!(json_text(detail), r#""said \"x\"\nthen\t\\ stopped\u0001""#);
        assert_eq!(json_text(r#"","result":"forged"#), r#""\",\"result\":\"forged""#);
    }
}
