//! Workspace automation CLI (`cargo xtask ...`).

mod check;
mod command;

use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

use check::CheckStep;

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Check(Vec<CheckStep>),
    Help,
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match parse_args(&args) {
        Ok(Action::Help) => {
            write_usage();
            ExitCode::SUCCESS
        }
        Ok(Action::Check(steps)) => {
            if let Err(error) = check::run(&steps) {
                let _ = writeln!(io::stderr(), "xtask error: {error}");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
        Err(message) => {
            let _ = writeln!(io::stderr(), "xtask error: {message}");
            write_usage();
            ExitCode::FAILURE
        }
    }
}

fn parse_args(args: &[String]) -> Result<Action, String> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(Action::Help);
    };

    match first.as_str() {
        "-h" | "--help" | "help" => Ok(Action::Help),
        "check" => {
            let steps = check::parse_steps(rest)?;
            Ok(Action::Check(steps))
        }
        other => Err(format!("unknown subcommand `{other}`")),
    }
}

fn write_usage() {
    let _ = writeln!(io::stdout(), "Usage:\n  cargo xtask check [fmt | clippy | deny | test]...");
}

#[cfg(test)]
mod tests {
    use super::{Action, CheckStep, parse_args};

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn bare_check_selects_all_steps_in_order() {
        let parsed = parse_args(&strings(&["check"]));
        assert_eq!(
            parsed,
            Ok(Action::Check(vec![CheckStep::Fmt, CheckStep::Clippy, CheckStep::Deny, CheckStep::Test,]))
        );
    }

    #[test]
    fn named_check_steps_preserve_selection() {
        let parsed = parse_args(&strings(&["check", "fmt", "test"]));
        assert_eq!(parsed, Ok(Action::Check(vec![CheckStep::Fmt, CheckStep::Test])));
    }

    #[test]
    fn unknown_subcommand_and_step_return_errors() {
        assert!(parse_args(&strings(&["nope"])).is_err());
        assert!(parse_args(&strings(&["check", "nope"])).is_err());
    }
}
