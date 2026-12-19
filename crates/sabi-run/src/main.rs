//! `sabi-run`: run one program on one input.
//!
//! ```text
//! sabi-run --program <digest> --input <digest> --result-kind <kind name>
//!        [--twice | --fresh] [--fuel <units>] [--memory-limit-bytes <bytes>]
//! ```
//!
//! `sabi-run admit <module.wasm>` puts a compiled WebAssembly program module into the store as a
//! `sabi.module.v1` artifact and prints `admitted program=<digest> bytes=<n>`.
//!
//! `sabi-run load --program <digest> [--fuel <units>] [--forget]` loads a program without running it and prints
//! `loaded from=compile|cache load_millis=<n>`: how long the engine took to compile the module, or to open the
//! compilation it kept. `--forget` removes the kept compilation first.
//!
//! `sabi-run fuel [--stdin <file>] [--stdout <file>] <module.wasm> [--] [args...]` runs a command module with its
//! fuel counted and prints one line, the ending first: `exited status=<n> fuel=<n> stdout_bytes=<n> stderr_bytes=<n>`
//! or `trapped fuel=<n> ...` (the trap's reason on standard error). `--stdout` keeps what the module wrote.
//!
//! `sabi-run profile [--stdin <file>] [--out <file>] [--link-profile <file>] <module.wasm> [--] [args...]` counts
//! that fuel by function and writes one tab-separated line per function to `--out`, most fuel first: fuel, entries,
//! instructions, body bytes, index, name. `--link-profile` receives the entries as the one word the link program
//! reads, so that the next build of the program takes its hot calls into their callers and leaves its cold ones
//! (`-C llvm-args=link.profile=<word>`; measure a module built with `-C llvm-args=link.inline=off`, in which every
//! function still has its own count). One of the two files must be asked for. It prints `exact fuel=<n> counted=<n> functions=<n>` when the counts add up to the run's fuel
//! and the counting run wrote what the plain run wrote, and `inexact ...` when they do not.
//!
//! `sabi-run settings` prints the engine's settings, one line each with the status first (`on setting=<name>`,
//! `size setting=<name> bytes=<n>`, `refused proposal=<name>`), and `sabi-run settings --command-flags` prints, one
//! word to a line, the flags that make the Wasmtime command of the same release run a module under those settings.
//! A proof that runs a module outside this runner takes its flags from here and from nowhere else.
//!
//! It prints one line, status first: `transition result=<digest> wall_millis=<n> memory_bytes=<n>`, `memoized result=<digest>`, or
//! `fault reason=<reason>` with the detail on standard error. The exit status is 0 for a result, 1 for a fault, and
//! 2 for a command line it does not understand.

#![allow(clippy::print_stdout, clippy::print_stderr, reason = "CLI binary prints to stdout/stderr")]

use sabi_contracts::{Module, Tag};
use sabi_digest::Digest;
use sabi_run::{
    CommandEnd, Mode, Outcome, Request, Window, command_flags, engine_settings, exec_command, link_profile, load,
    measure_command, profile_command, run, time_command,
};
use sabi_store::Store;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, BufRead, Write};
use std::process::ExitCode;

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

    if arguments.first().is_some_and(|first| first == "fuel") {
        return fuel(&arguments[1..]);
    }

    if arguments.first().is_some_and(|first| first == "profile") {
        return profiling(&arguments[1..]);
    }

    if arguments.first().is_some_and(|first| first == "key") {
        return keying();
    }

    if arguments.first().is_some_and(|first| first == "time") {
        return timing(&arguments[1..]);
    }

    if arguments.first().is_some_and(|first| first == "load") {
        return loading(&arguments[1..]);
    }

    if arguments.first().is_some_and(|first| first == "settings") {
        return settings(&arguments[1..]);
    }

    let Some((request, mode)) = parse(&arguments) else {
        eprintln!(
            "usage: sabi-run --program <digest> --input <digest> --result-kind <kind> [--twice | --fresh] [--fuel <units>] [--memory-limit-bytes <bytes>]"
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
            eprintln!("sabi-run: {}", fault.detail);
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
    if sabi_contracts::kind_name(tag).is_some() {
        return Some(tag);
    }

    eprintln!("sabi-run: `{name}` is not a kind of these contracts (`sabi-store kinds` lists them)");
    None
}

/// `sabi-run load`: how long the engine takes to come by a program's compiled form.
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
        eprintln!("usage: sabi-run load --program <digest> [--fuel <units>] [--forget]");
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
            eprintln!("sabi-run: {}", fault.detail);
            ExitCode::FAILURE
        }
    }
}

/// `sabi-run settings`: the engine's settings, for a proof that runs a module some other way and must match them.
fn settings(arguments: &[String]) -> ExitCode {
    let lines = match arguments {
        [] => engine_settings(),
        [flag] if flag == "--command-flags" => Ok(command_flags()),
        _ => {
            eprintln!("usage: sabi-run settings [--command-flags]");
            return ExitCode::from(2);
        }
    };

    match lines {
        Ok(lines) => {
            println!("{}", lines.join("\n"));
            ExitCode::SUCCESS
        }
        Err(fault) => {
            eprintln!("sabi-run: fault reason={} {}", fault.reason, fault.detail);
            ExitCode::FAILURE
        }
    }
}

/// `sabi-run admit <module.wasm>`: puts a compiled WebAssembly module into the store.
fn admit(arguments: &[String]) -> ExitCode {
    let [path] = arguments else {
        eprintln!("usage: sabi-run admit <module.wasm>");
        return ExitCode::from(2);
    };
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) => {
            eprintln!("sabi-run: {path}: {error}");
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
            eprintln!("sabi-run: store: {error}");
            ExitCode::FAILURE
        }
    }
}

/// `sabi-run exec [--env NAME=VALUE]... <module.wasm> [--] [args...]`: runs a compiled `wasm32-wasip1` command
/// module with only the variables `--env` gives (a name given twice keeps the last value). Its standard output and
/// error are written as it wrote them, a trap's included; a trap then adds one last line to standard error,
/// `sabi-run: trapped reason=<trap code>`, and exits 134, the status the Wasmtime command gives a trap.
fn exec(arguments: &[String]) -> ExitCode {
    let usage = "usage: sabi-run exec [--env NAME=VALUE]... <module.wasm> [--] [args...]";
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
            eprintln!("sabi-run: {path}: {error}");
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
                    eprintln!("sabi-run: trapped reason={reason}");
                    ExitCode::from(TRAPPED_STATUS)
                }
            }
        }
        Err(error) => {
            eprintln!("sabi-run: {error}");
            ExitCode::FAILURE
        }
    }
}

/// What `fuel` and `profile` take: their flags, then the module and its arguments.
struct Measuring {
    input: Vec<u8>,
    stdout_path: Option<String>,
    out_path: Option<String>,
    link_profile_path: Option<String>,
    watched: Vec<String>,
    runs: usize,
    perf: PerfFifos,
    module: Vec<u8>,
    guest_args: Vec<String>,
}

/// `time`'s outside counter: none, or the control and acknowledgement fifos of a `perf stat --control ... -D -1`.
enum PerfFifos {
    Absent,
    Given { control: String, ack: String },
}

fn measuring(arguments: &[String]) -> Result<Measuring, String> {
    let mut input = Vec::new();
    let mut stdout_path = None;
    let mut out_path = None;
    let mut link_profile_path = None;
    let mut watched = Vec::new();
    let mut runs = 5;
    let mut perf_control = None;
    let mut perf_ack = None;
    let mut rest = arguments;
    while let [flag, value, after @ ..] = rest
        && flag.starts_with("--")
        && flag != "--"
    {
        match flag.as_str() {
            "--stdin" => input = fs::read(value).map_err(|error| format!("{value}: {error}"))?,
            "--stdout" => stdout_path = Some(value.clone()),
            "--out" => out_path = Some(value.clone()),
            "--link-profile" => link_profile_path = Some(value.clone()),
            "--watch" => watched.push(value.clone()),
            "--runs" => runs = value.parse().ok().filter(|count| *count > 0).ok_or("--runs takes a count above 0")?,
            "--perf-control" => perf_control = Some(value.clone()),
            "--perf-ack" => perf_ack = Some(value.clone()),
            _ => return Err(format!("unknown flag {flag}")),
        }
        rest = after;
    }
    let (path, rest) = rest.split_first().ok_or("no module given")?;
    let module = fs::read(path).map_err(|error| format!("{path}: {error}"))?;
    let guest_args = rest.strip_prefix(&["--".to_owned()]).unwrap_or(rest).to_vec();
    let perf = match (perf_control, perf_ack) {
        (None, None) => PerfFifos::Absent,
        (Some(control), Some(ack)) => PerfFifos::Given { control, ack },
        _ => return Err("--perf-control and --perf-ack go together".to_owned()),
    };
    Ok(Measuring { input, stdout_path, out_path, link_profile_path, watched, runs, perf, module, guest_args })
}

/// `sabi-run fuel`: one run with its fuel counted.
fn fuel(arguments: &[String]) -> ExitCode {
    let usage = "usage: sabi-run fuel [--stdin <file>] [--stdout <file>] <module.wasm> [--] [args...]";
    let given = match measuring(arguments) {
        Ok(given) => given,
        Err(error) => {
            eprintln!("sabi-run: {error}\n{usage}");
            return ExitCode::from(2);
        }
    };
    let measured = match measure_command(&given.module, &given.guest_args, given.input) {
        Ok(measured) => measured,
        Err(error) => {
            eprintln!("sabi-run: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(path) = &given.stdout_path
        && let Err(error) = fs::write(path, &measured.outcome.stdout)
    {
        eprintln!("sabi-run: {path}: {error}");
        return ExitCode::FAILURE;
    }
    let outcome = &measured.outcome;
    let streams = format!("stdout_bytes={} stderr_bytes={}", outcome.stdout.len(), outcome.stderr.len());
    match &outcome.end {
        CommandEnd::Exited(code) => println!("exited status={code} fuel={} {streams}", measured.fuel),
        CommandEnd::Trapped { reason } => {
            println!("trapped fuel={} {streams}", measured.fuel);
            eprintln!("sabi-run: trapped reason={reason}");
        }
    }
    ExitCode::SUCCESS
}

/// `sabi-run key`: for each symbol name on standard input, one a line, the key a limited switch
/// (`emit.<name>=below:<N>`) compares it by: the first four bytes of the name's digest, big-endian, as 8 hex digits,
/// then the name.
fn keying() -> ExitCode {
    let mut out = io::stdout().lock();
    for line in io::stdin().lock().lines() {
        let Ok(name) = line else {
            eprintln!("sabi-run: standard input is not lines of text");
            return ExitCode::FAILURE;
        };
        let hex = Digest::of(name.as_bytes()).hex();
        let key = String::from_utf8_lossy(&hex[..8]);
        if writeln!(out, "{key} {name}").is_err() {
            return ExitCode::FAILURE;
        }
    }
    ExitCode::SUCCESS
}

/// `sabi-run time`: runs without fuel, each `_start` call's processor time; the least and the middle one.
fn timing(arguments: &[String]) -> ExitCode {
    let usage = "usage: sabi-run time [--stdin <file>] [--stdout <file>] [--runs N] \
                 [--perf-control <fifo> --perf-ack <fifo>] <module.wasm> [--] [args...]";
    let given = match measuring(arguments) {
        Ok(given) => given,
        Err(error) => {
            eprintln!("sabi-run: {error}\n{usage}");
            return ExitCode::from(2);
        }
    };
    let window = match &given.perf {
        PerfFifos::Absent => Ok(Window::Unmarked),
        PerfFifos::Given { control, ack } => Window::perf(control, ack),
    };
    let window = match window {
        Ok(window) => window,
        Err(error) => {
            eprintln!("sabi-run: {error}");
            return ExitCode::FAILURE;
        }
    };
    let timed = match time_command(&given.module, &given.guest_args, &given.input, given.runs, window) {
        Ok(timed) => timed,
        Err(error) => {
            eprintln!("sabi-run: {error}");
            return ExitCode::FAILURE;
        }
    };
    if let Some(path) = &given.stdout_path
        && let Err(error) = fs::write(path, &timed.outcome.stdout)
    {
        eprintln!("sabi-run: {path}: {error}");
        return ExitCode::FAILURE;
    }

    let mut sorted = timed.cpu_nanos.clone();
    sorted.sort_unstable();
    let least = sorted.first().copied().unwrap_or_default();
    let middle = sorted.get(sorted.len() / 2).copied().unwrap_or_default();
    let all = timed.cpu_nanos.iter().map(u64::to_string).collect::<Vec<_>>().join(",");
    let same_runs = if timed.same_runs {
        "yes"
    } else {
        "no"
    };
    let report = format!("cpu_nanos_min={least} cpu_nanos_median={middle} cpu_nanos={all} same_runs={same_runs}");
    match &timed.outcome.end {
        CommandEnd::Exited(code) => println!("exited status={code} {report}"),
        CommandEnd::Trapped { reason } => {
            println!("trapped {report}");
            eprintln!("sabi-run: trapped reason={reason}");
        }
    }
    ExitCode::SUCCESS
}

/// `sabi-run profile`: one run's fuel by function.
fn profiling(arguments: &[String]) -> ExitCode {
    let usage = "usage: sabi-run profile [--stdin <file>] [--watch <function name>]... [--out <file>] \
                 [--link-profile <file>] <module.wasm> [--] [args...]";
    let given = match measuring(arguments) {
        Ok(given) => given,
        Err(error) => {
            eprintln!("sabi-run: {error}\n{usage}");
            return ExitCode::from(2);
        }
    };
    if given.out_path.is_none() && given.link_profile_path.is_none() {
        eprintln!("{usage}");
        return ExitCode::from(2);
    }
    let profiled = match profile_command(&given.module, &given.guest_args, &given.input, &given.watched) {
        Ok(profiled) => profiled,
        Err(error) => {
            eprintln!("sabi-run: {error}");
            return ExitCode::FAILURE;
        }
    };

    // The word lists the functions in index order, as the profiler counted them.
    if let Some(path) = &given.link_profile_path
        && let Err(error) = fs::write(path, link_profile(&profiled.functions) + "\n")
    {
        eprintln!("sabi-run: {path}: {error}");
        return ExitCode::FAILURE;
    }

    let mut functions = profiled.functions;
    functions.sort_by(|left, right| right.fuel.cmp(&left.fuel).then(left.function.index.cmp(&right.function.index)));
    let mut table = String::new();
    for counted in &functions {
        let function = &counted.function;
        let _ = writeln!(
            table,
            "{}\t{}\t{}\t{}\t{}\t{}\t{}",
            counted.fuel,
            counted.calls,
            function.operators,
            function.body_bytes,
            function.index,
            function.name,
            counted.watched_calls
        );
    }
    if let Some(path) = &given.out_path
        && let Err(error) = fs::write(path, table)
    {
        eprintln!("sabi-run: {path}: {error}");
        return ExitCode::FAILURE;
    }

    let counted: u64 = functions.iter().map(|counted| counted.fuel).sum();
    let fuel = profiled.measured.fuel;
    let exact = counted == fuel && profiled.same_run;
    let status = if exact {
        "exact"
    } else {
        "inexact"
    };
    let same_run = if profiled.same_run {
        "yes"
    } else {
        "no"
    };
    println!("{status} fuel={fuel} counted={counted} functions={} same_run={same_run}", functions.len());
    ExitCode::SUCCESS
}
