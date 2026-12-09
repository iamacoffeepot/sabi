//! Workspace automation CLI (`cargo xtask ...`).

mod build;
mod build_analyse;
mod build_sysroot;
mod build_web;
mod build_web_corpus;
mod check;
mod command;
mod fetch;
mod graph;
mod prepare;
mod prepare_rust;
mod provenance;
mod toml_lite;
mod ui;
mod upstream_locks;
mod upstreams;
mod verify;
mod verify_repro;
mod wasm_inspect;

use std::env;
use std::io::{self, Write};
use std::process::ExitCode;

use build::BuildTarget;
use check::CheckStep;
use graph::GraphArgs;
use prepare::PrepareTarget;
use ui::UiRun;
use verify::VerifyTarget;

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Build(BuildTarget),
    Check(Vec<CheckStep>),
    Fetch(Option<String>),
    Graph(Box<GraphArgs>),
    Prepare(PrepareTarget),
    RecordCorpus,
    RecordUi(UiRun),
    RecordUpstreamLocks,
    Verify(VerifyTarget),
    Help,
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    match parse_args(&args) {
        Ok(Action::Help) => {
            write_usage();
            ExitCode::SUCCESS
        }
        Ok(action) => {
            if let Err(error) = dispatch(action) {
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

fn dispatch(action: Action) -> Result<(), String> {
    match action {
        Action::Build(target) => build::run(target),
        Action::Check(steps) => check::run(&steps),
        Action::Fetch(only) => fetch::run(only.as_deref()),
        Action::Graph(args) => graph::run(&args),
        Action::Prepare(target) => prepare::run(target),
        Action::RecordCorpus => verify::record_corpus(),
        Action::RecordUi(run) => ui::record(&run),
        Action::RecordUpstreamLocks => upstream_locks::record(&command::workspace_root()?),
        Action::Verify(target) => verify::run(target),
        Action::Help => Ok(()),
    }
}

fn parse_args(args: &[String]) -> Result<Action, String> {
    let Some((first, rest)) = args.split_first() else {
        return Ok(Action::Help);
    };

    match first.as_str() {
        "-h" | "--help" | "help" => Ok(Action::Help),
        "build" => {
            if rest.len() > 1 {
                return Err("`build` takes at most one target (`sysroot`, `emit`, `link`, `analyse`, `web`, `web-corpus`, or `all`)"
                    .to_owned());
            }
            let target = BuildTarget::parse(rest.first().map(String::as_str))?;
            Ok(Action::Build(target))
        }
        "check" => {
            let steps = check::parse_steps(rest)?;
            Ok(Action::Check(steps))
        }
        "graph" => Ok(Action::Graph(Box::new(GraphArgs::parse(rest)?))),
        "fetch" => {
            if rest.len() > 1 {
                return Err("`fetch` takes at most one upstream name".to_owned());
            }
            Ok(Action::Fetch(rest.first().cloned()))
        }
        "prepare" => {
            if rest.len() > 1 {
                return Err("`prepare` takes at most one target (`emit`, `link`, `rust`, or `all`)".to_owned());
            }
            let target = PrepareTarget::parse(rest.first().map(String::as_str))?;
            Ok(Action::Prepare(target))
        }
        "record" => match rest {
            [arg] if arg == "corpus" => Ok(Action::RecordCorpus),
            [arg, rest @ ..] if arg == "ui" => Ok(Action::RecordUi(UiRun::parse(rest, true)?)),
            [arg] if arg == "upstream-locks" => Ok(Action::RecordUpstreamLocks),
            _ => Err("`record` expects `corpus`, `ui` or `upstream-locks` (`cargo xtask record corpus`, \
                 `cargo xtask record ui run-pass`, `cargo xtask record upstream-locks`)"
                .to_owned()),
        },
        "verify" => Ok(Action::Verify(VerifyTarget::parse(rest)?)),
        other => Err(format!("unknown subcommand `{other}`")),
    }
}

fn write_usage() {
    let _ = writeln!(
        io::stdout(),
        "Usage:\n  \
         cargo xtask check [fmt | clippy | deny | provenance | locks | test]...\n  \
         cargo xtask fetch [rust | clif-to-wasm | wild]\n  \
         cargo xtask prepare [emit | link | rust | all]\n  \
         cargo xtask build [sysroot | emit | link | analyse | web | web-corpus | all]\n  \
         cargo xtask verify [browser-surface | corpus | tree | speed | repro [--full] | all]\n  \
         cargo xtask verify digest-identity --old ROOT\n  \
         cargo xtask verify ui [front-end | run-pass] [--count N | --all | --shard K/N | --list FILE] [--jobs N] [--programs FILE]\n  \
         cargo xtask record corpus\n  \
         cargo xtask record ui [front-end | run-pass] [--jobs N]\n  \
         cargo xtask record upstream-locks\n  \
         cargo xtask graph --manifest-path FILE --work DIR [--build] [--tests | --test NAME] [--jobs N] [--fresh] [-C FLAG]... [-Z FLAG]... \
         [cargo flags...]"
    );
}

#[cfg(test)]
mod tests {
    use super::{Action, BuildTarget, CheckStep, PrepareTarget, VerifyTarget, parse_args};

    fn strings(items: &[&str]) -> Vec<String> {
        items.iter().map(|item| (*item).to_owned()).collect()
    }

    #[test]
    fn bare_check_selects_all_steps_in_order() {
        let parsed = parse_args(&strings(&["check"]));
        assert_eq!(
            parsed,
            Ok(Action::Check(vec![
                CheckStep::Fmt,
                CheckStep::Clippy,
                CheckStep::Deny,
                CheckStep::Provenance,
                CheckStep::Locks,
                CheckStep::Test,
            ]))
        );
    }

    #[test]
    fn named_commands_parse() {
        assert_eq!(
            parse_args(&strings(&["check", "fmt", "provenance"])),
            Ok(Action::Check(vec![CheckStep::Fmt, CheckStep::Provenance]))
        );
        assert_eq!(parse_args(&strings(&["fetch"])), Ok(Action::Fetch(None)));
        assert_eq!(parse_args(&strings(&["fetch", "wild"])), Ok(Action::Fetch(Some("wild".to_owned()))));
        assert_eq!(parse_args(&strings(&["prepare", "rust"])), Ok(Action::Prepare(PrepareTarget::Rust)));
        assert_eq!(parse_args(&strings(&["build", "analyse"])), Ok(Action::Build(BuildTarget::Analyse)));
        assert_eq!(parse_args(&strings(&["build", "sysroot"])), Ok(Action::Build(BuildTarget::Sysroot)));
        assert_eq!(parse_args(&strings(&["verify", "corpus"])), Ok(Action::Verify(VerifyTarget::Corpus)));
        assert_eq!(
            parse_args(&strings(&["verify", "browser-surface"])),
            Ok(Action::Verify(VerifyTarget::BrowserSurface))
        );
        assert_eq!(parse_args(&strings(&["verify", "repro", "--full"])), Ok(Action::Verify(VerifyTarget::ReproFull)));
        assert_eq!(parse_args(&strings(&["record", "corpus"])), Ok(Action::RecordCorpus));
        assert_eq!(parse_args(&strings(&["record", "upstream-locks"])), Ok(Action::RecordUpstreamLocks));
        assert!(matches!(
            parse_args(&strings(&["graph", "--manifest-path", "Cargo.toml", "--work", "out"])),
            Ok(Action::Graph(_))
        ));
    }

    #[test]
    fn unknown_subcommand_and_step_return_errors() {
        assert!(parse_args(&strings(&["nope"])).is_err());
        assert!(parse_args(&strings(&["check", "nope"])).is_err());
        assert!(parse_args(&strings(&["prepare", "nope"])).is_err());
        assert!(parse_args(&strings(&["build", "nope"])).is_err());
        assert!(parse_args(&strings(&["verify", "nope"])).is_err());
        assert!(parse_args(&strings(&["record", "nope"])).is_err());
    }
}
