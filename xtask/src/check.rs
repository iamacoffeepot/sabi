//! Implementation of `cargo xtask check`.

use std::io::{self, Write};
use std::path::Path;

use crate::command::{self, workspace_root};
use crate::provenance;
use crate::upstream_locks;

/// Individual verification gates run by `cargo xtask check`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CheckStep {
    Fmt,
    Clippy,
    Deny,
    Provenance,
    Locks,
    Test,
}

impl CheckStep {
    const ALL: [Self; 6] = [Self::Fmt, Self::Clippy, Self::Deny, Self::Provenance, Self::Locks, Self::Test];

    fn parse(name: &str) -> Result<Self, String> {
        match name {
            "fmt" => Ok(Self::Fmt),
            "clippy" => Ok(Self::Clippy),
            "deny" => Ok(Self::Deny),
            "provenance" => Ok(Self::Provenance),
            "locks" => Ok(Self::Locks),
            "test" => Ok(Self::Test),
            other => Err(format!("unknown check step `{other}`")),
        }
    }

    const fn label(self) -> &'static str {
        match self {
            Self::Fmt => "fmt",
            Self::Clippy => "clippy",
            Self::Deny => "deny",
            Self::Provenance => "provenance",
            Self::Locks => "locks",
            Self::Test => "test",
        }
    }
}

pub fn parse_steps(args: &[String]) -> Result<Vec<CheckStep>, String> {
    if args.is_empty() {
        return Ok(CheckStep::ALL.to_vec());
    }

    args.iter().map(|arg| CheckStep::parse(arg)).collect()
}

pub fn run(steps: &[CheckStep]) -> Result<(), String> {
    let root = workspace_root()?;
    for &step in steps {
        let _ = writeln!(io::stdout(), "==> check {}", step.label());
        run_step(&root, step)?;
    }
    Ok(())
}

fn run_step(root: &Path, step: CheckStep) -> Result<(), String> {
    match step {
        CheckStep::Fmt => command::run_cargo(root, &["fmt", "--all", "--", "--check"]),
        CheckStep::Clippy => command::run_cargo(
            root,
            &["clippy", "--workspace", "--all-targets", "--all-features", "--", "-D", "warnings"],
        ),
        CheckStep::Deny => command::run_cargo(root, &["deny", "check"]),
        CheckStep::Provenance => provenance::check(root),
        CheckStep::Locks => upstream_locks::check(root),
        CheckStep::Test => run_tests(root),
    }
}

fn run_tests(root: &Path) -> Result<(), String> {
    if command::cargo_subcommand_available(root, "nextest") {
        command::run_cargo(root, &["nextest", "run", "--workspace", "--all-features", "--no-tests=warn"])?;
        if root.join("crates").is_dir() {
            command::run_cargo(root, &["test", "--workspace", "--all-features", "--doc"])?;
        }
        Ok(())
    } else {
        command::run_cargo(root, &["test", "--workspace", "--all-features"])
    }
}
