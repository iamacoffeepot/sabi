//! `wasm-rustc-run`: run one program on one input.
//!
//! ```text
//! wasm-rustc-run --program <digest> --input <digest> --result-kind <kind name>
//!        [--twice | --fresh] [--fuel <units>] [--memory-limit-bytes <bytes>]
//! ```
//!
//! `wasm-rustc-run admit <module.wasm>` puts a compiled WebAssembly program module into the store as a
//! `wasm_rustc.module.v1` artifact and prints `admitted program=<digest> bytes=<n>`.
//!
//! `wasm-rustc-run load --program <digest> [--fuel <units>] [--forget]` loads a program without running it and prints
//! `loaded from=compile|cache load_millis=<n>`: how long the engine took to compile the module, or to open the
//! compilation it kept. `--forget` removes the kept compilation first.
//!
//! `wasm-rustc-run settings` prints the engine's settings, one line each with the status first (`on setting=<name>`,
//! `size setting=<name> bytes=<n>`, `refused proposal=<name>`), and `wasm-rustc-run settings --command-flags` prints, one
//! word to a line, the flags that make the Wasmtime command of the same release run a module under those settings.
//! A proof that runs a module outside this runner takes its flags from here and from nowhere else.
//!
//! It prints one line, status first: `transition result=<digest> wall_millis=<n> memory_bytes=<n>`, `memoized result=<digest>`, or
//! `fault reason=<reason>` with the detail on standard error. The exit status is 0 for a result, 1 for a fault, and
//! 2 for a command line it does not understand.

#![allow(clippy::print_stdout, clippy::print_stderr, reason = "CLI binary prints to stdout/stderr")]

use std::env;
use std::fs;
use std::io::{self, Write};
use std::process::ExitCode;
use wasm_rustc_contracts::{Module, Tag};
use wasm_rustc_digest::Digest;
use wasm_rustc_run::{CommandEnd, Mode, Outcome, Request, command_flags, engine_settings, exec_command, load, run};
use wasm_rustc_store::Store;

/// The exit status of `exec` for a module that trapped: the Wasmtime command's, so that results recorded with it
/// (the frozen tests/ui run slice: `native-run=exit-134`) read the same.
const TRAPPED_STATUS: u8 = 134;

fn main() -> ExitCode {
    let arguments: Vec<String> = env::args().skip(1).collect();
    if arguments.first().is_some_and(|first| first == "admit") {
        return admit(&arguments[1..]);
    }

    if arguments.first().is_some_and(|first| first == "exec") {
        return exec(&arguments[1..]);
    }

    if arguments.first().is_some_and(|first| first == "load") {
        return loading(&arguments[1..]);
    }

    if arguments.first().is_some_and(|first| first == "settings") {
        return settings(&arguments[1..]);
    }

    let Some((request, mode)) = parse(&arguments) else {
        eprintln!(
            "usage: wasm-rustc-run --program <digest> --input <digest> --result-kind <kind> [--twice | --fresh] [--fuel <units>] [--memory-limit-bytes <bytes>]"
        );
        return ExitCode::from(2);
    };

    let store = Store::from_environment();
    match run(&store, &request, mode) {
        Outcome::Transition { result, wall_millis, memory_bytes } => {
            println!("transition result={result} wall_millis={wall_millis} memory_bytes={memory_bytes}");
            ExitCode::SUCCESS
        }
        Outcome::Memoized { result } => {
            println!("memoized result={result}");
            ExitCode::SUCCESS
        }
        Outcome::Fault(fault) => {
            println!("fault reason={}", fault.reason);
            eprintln!("wasm-rustc-run: {}", fault.detail);
            ExitCode::FAILURE
        }
    }
}

/// The request and mode a command line asks for: none when it is not one this tool understands.
fn parse(arguments: &[String]) -> Option<(Request, Mode)> {
    let mut program = None;
    let mut input = None;
    let mut result_kind = None;
    let mut fuel = None;
    let mut memory_limit_bytes = None;
    let mut mode = Mode::Remembered;

    let mut rest = arguments.iter().map(String::as_str);
    while let Some(flag) = rest.next() {
        match flag {
            "--program" => program = Some(Digest::from_hex(rest.next()?)?),
            "--input" => input = Some(Digest::from_hex(rest.next()?)?),
            "--result-kind" => result_kind = Some(listed_kind(rest.next()?)?),
            "--fuel" => fuel = Some(rest.next()?.parse().ok()?),
            "--memory-limit-bytes" => memory_limit_bytes = Some(rest.next()?.parse().ok()?),
            "--twice" if mode == Mode::Remembered => mode = Mode::Twice,
            "--fresh" if mode == Mode::Remembered => mode = Mode::Fresh,
            _ => return None,
        }
    }

    let request = Request { program: program?, input: input?, result_kind: result_kind?, fuel, memory_limit_bytes };
    Some((request, mode))
}

/// The tag of a kind named on the command line: none, with the reason on standard error, for a name these contracts
/// do not list, which a script written before a kind was renamed would pass.
fn listed_kind(name: &str) -> Option<Tag> {
    let tag = Tag::of_name(name);
    if wasm_rustc_contracts::kind_name(tag).is_some() {
        return Some(tag);
    }

    eprintln!("wasm-rustc-run: `{name}` is not a kind of these contracts (`wasm-rustc-store kinds` lists them)");
    None
}

/// `wasm-rustc-run load`: how long the engine takes to come by a program's compiled form.
fn loading(arguments: &[String]) -> ExitCode {
    let mut program = None;
    let mut fuel = None;
    let mut forget = false;
    let mut understood = true;

    let mut rest = arguments.iter().map(String::as_str);
    while let Some(flag) = rest.next() {
        match flag {
            "--program" => program = rest.next().and_then(Digest::from_hex),
            "--fuel" => fuel = rest.next().and_then(|units| units.parse().ok()),
            "--forget" => forget = true,
            _ => understood = false,
        }
    }
    let Some(program) = program.filter(|_| understood) else {
        eprintln!("usage: wasm-rustc-run load --program <digest> [--fuel <units>] [--forget]");
        return ExitCode::from(2);
    };

    match load(&Store::from_environment(), program, fuel, forget) {
        Ok(loaded) => {
            let from = if loaded.compiled {
                "compile"
            } else {
                "cache"
            };
            println!("loaded from={from} load_millis={}", loaded.millis);
            ExitCode::SUCCESS
        }
        Err(fault) => {
            println!("fault reason={}", fault.reason);
            eprintln!("wasm-rustc-run: {}", fault.detail);
            ExitCode::FAILURE
        }
    }
}

/// `wasm-rustc-run settings`: the engine's settings, for a proof that runs a module some other way and must match them.
fn settings(arguments: &[String]) -> ExitCode {
    let lines = match arguments {
        [] => engine_settings(),
        [flag] if flag == "--command-flags" => Ok(command_flags()),
        _ => {
            eprintln!("usage: wasm-rustc-run settings [--command-flags]");
            return ExitCode::from(2);
        }
    };

    match lines {
        Ok(lines) => {
            println!("{}", lines.join("\n"));
            ExitCode::SUCCESS
        }
        Err(fault) => {
            eprintln!("wasm-rustc-run: fault reason={} {}", fault.reason, fault.detail);
            ExitCode::FAILURE
        }
    }
}

/// `wasm-rustc-run admit <module.wasm>`: puts a compiled WebAssembly module into the store.
fn admit(arguments: &[String]) -> ExitCode {
    let [path] = arguments else {
        eprintln!("usage: wasm-rustc-run admit <module.wasm>");
        return ExitCode::from(2);
    };
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("wasm-rustc-run: {path}: {error}");
            return ExitCode::FAILURE;
        }
    };
    let len = bytes.len();
    let store = Store::from_environment();
    match store.put_kind(&Module(bytes)) {
        Ok(reference) => {
            println!("admitted program={} bytes={len}", reference.digest());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("wasm-rustc-run: store: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `wasm-rustc-run exec [--env NAME=VALUE]... <module.wasm> [--] [args...]`: runs a compiled `wasm32-wasip1` command
/// module with only the variables `--env` gives (a name given twice keeps the last value). Its standard output and
/// error are written as it wrote them, a trap's included; a trap then adds one last line to standard error,
/// `wasm-rustc-run: trapped reason=<trap code>`, and exits 134, the status the Wasmtime command gives a trap.
fn exec(arguments: &[String]) -> ExitCode {
    let usage = "usage: wasm-rustc-run exec [--env NAME=VALUE]... <module.wasm> [--] [args...]";
    let mut environment: Vec<(String, String)> = Vec::new();
    let mut rest = arguments;
    while let [flag, value, after @ ..] = rest
        && flag == "--env"
    {
        let Some((name, value)) = value.split_once('=') else {
            eprintln!("{usage}");
            return ExitCode::from(2);
        };
        environment.retain(|(given, _)| given != name);
        environment.push((name.to_owned(), value.to_owned()));
        rest = after;
    }
    let Some((path, rest)) = rest.split_first() else {
        eprintln!("{usage}");
        return ExitCode::from(2);
    };
    let guest_args = rest.strip_prefix(&["--".to_owned()]).unwrap_or(rest);
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("wasm-rustc-run: {path}: {error}");
            return ExitCode::FAILURE;
        }
    };
    match exec_command(&bytes, guest_args, &environment, None) {
        Ok(outcome) => {
            let _ = io::stdout().write_all(&outcome.stdout);
            let _ = io::stderr().write_all(&outcome.stderr);
            match outcome.end {
                CommandEnd::Exited(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
                CommandEnd::Trapped { reason } => {
                    eprintln!("wasm-rustc-run: trapped reason={reason}");
                    ExitCode::from(TRAPPED_STATUS)
                }
            }
        }
        Err(error) => {
            eprintln!("wasm-rustc-run: {error}");
            ExitCode::FAILURE
        }
    }
}
