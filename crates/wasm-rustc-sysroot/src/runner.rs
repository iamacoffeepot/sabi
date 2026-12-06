//! Runs a program of the graph on an input through team harness's `wasm-rustc-run`, as a process.

use std::fs;
use std::path::Path;
use std::process::Command;
use wasm_rustc_contracts::Digest;
use wasm_rustc_store::Store;

pub struct Runner<'a> {
    pub store: &'a Store,
    /// The `wasm-rustc-run` binary.
    pub binary: &'a Path,
}

impl Runner<'_> {
    /// The result's digest, or the fault as text: the runner's reason, then what the program
    /// wrote to standard error, which the runner keeps beside the store's run log.
    ///
    /// # Errors
    ///
    /// When the runner cannot be started or prints a line that is neither a result nor a fault.
    pub fn run(&self, program: Digest, input: Digest, result_kind: &str) -> Result<Result<Digest, String>, String> {
        self.run_with(program, input, result_kind, &[])
    }

    /// As [`Runner::run`], but the program runs even when the store remembers a result for this
    /// input: for a run whose time is measured.
    ///
    /// # Errors
    ///
    /// As [`Runner::run`].
    pub fn run_fresh(
        &self,
        program: Digest,
        input: Digest,
        result_kind: &str,
    ) -> Result<Result<Digest, String>, String> {
        self.run_with(program, input, result_kind, &["--fresh"])
    }

    fn run_with(
        &self,
        program: Digest,
        input: Digest,
        result_kind: &str,
        more: &[&str],
    ) -> Result<Result<Digest, String>, String> {
        let output = Command::new(self.binary)
            .env("WASM_RUSTC_STORE", self.store.root())
            .args(["--program", &program.to_string(), "--input", &input.to_string(), "--result-kind", result_kind])
            .args(more)
            .output()
            .map_err(|error| format!("{}: {error}", self.binary.display()))?;
        let printed = String::from_utf8_lossy(&output.stdout);
        let line = printed.lines().next().unwrap_or_default();

        if let Some(result) = result_of(line) {
            return Ok(Ok(result));
        }
        if !line.starts_with("fault ") {
            let said = String::from_utf8_lossy(&output.stderr);
            return Err(format!("{} printed `{line}`: {said}", self.binary.display()));
        }

        let kept = self.store.root().join(".output").join(format!("{program}-{input}.stderr"));
        let last_words = fs::read_to_string(kept).unwrap_or_default();
        Ok(Err(format!("{line}: {}", last_words.trim())))
    }
}

/// The digest in `transition result=<digest> ...` or `memoized result=<digest>`.
fn result_of(line: &str) -> Option<Digest> {
    let mut words = line.split(' ');
    let status = words.next()?;
    if status != "transition" && status != "memoized" {
        return None;
    }
    words.find_map(|word| word.strip_prefix("result=")).and_then(Digest::from_hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Catches reading a fault line, or a line with a result of another length, as a result.
    #[test]
    fn only_a_transition_or_a_memoized_line_names_a_result() {
        let digest = "ab".repeat(32);
        assert_eq!(
            result_of(&format!("transition result={digest} wall_millis=3")).map(|found| found.to_string()),
            Some(digest.clone())
        );
        assert_eq!(
            result_of(&format!("memoized result={digest}")).map(|found| found.to_string()),
            Some(digest.clone())
        );
        assert!(result_of("fault reason=Failed").is_none());
        assert!(result_of(&format!("fault result={digest}")).is_none());
        assert!(result_of("transition result=abcd").is_none());
    }
}
