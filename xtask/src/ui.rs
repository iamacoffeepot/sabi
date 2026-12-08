//! rustc's own `tests/ui` against the programs (`cargo xtask verify ui`, `cargo xtask record ui`).
//!
//! The tests are the pinned `rust` upstream's `tests/ui` (`upstreams.toml`, fetched by `cargo xtask fetch rust`),
//! and native rustc must be the same release. `crates/sabi-ui` plans each case, runs both sides and compares;
//! this module prepares the programs, runs a slice into `build/verify/ui/<version>/<run>/`, and then either joins
//! the run with the committed record in `corpus/ui/results/<version>/` (verify, read-only) or writes the record
//! (record).
//!
//! Gating: with no record of the slice committed, `verify ui` reports what it found and does not fail on a
//! difference. Once `corpus/ui/results/<version>/<slice>-all.*` is committed it fails on a regression against it:
//! an equal case that now differs, a compared case now skipped, a recorded case with no row, a runner error. Either
//! way it fails when the run's rows are not one for every listed case.

use std::env;
use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write};
use std::num::NonZero;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::Instant;

use crate::build::rustc_stdout;
use crate::command::workspace_root;
use crate::upstreams::{self, Upstream};
use crate::verify::{build_host_tools, prepare_programs_file, run_checked};

/// Which tests a run takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slice {
    /// Tests upstream checks and never builds, for `wasm32-unknown-unknown`, decided by analyse alone.
    FrontEnd,
    /// `run-pass` tests, built for `wasm32-wasip1` by the whole graph and both modules run.
    RunPass,
}

impl Slice {
    fn word(self) -> &'static str {
        match self {
            Self::FrontEnd => "front-end",
            Self::RunPass => "run-pass",
        }
    }

    fn target(self) -> &'static str {
        match self {
            Self::FrontEnd => "wasm32-unknown-unknown",
            Self::RunPass => "wasm32-wasip1",
        }
    }
}

/// Which test files of the slice a run takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Selection {
    /// This many, chosen evenly across the top-level directories of `tests/ui`.
    Count(usize),
    /// Every file of the slice: the run whose record is committed.
    All,
    /// One 1-indexed round-robin shard (`1 <= index <= total`) of `--all`.
    Shard { index: usize, total: usize },
    /// The files named in a file, one path relative to `tests/ui` per line.
    List(PathBuf),
}

/// Which programs a run puts the tests to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Programs {
    /// The built programs and the target's library set, admitted and packed by the run.
    Built,
    /// A programs file given with `--programs FILE`, used as it is (its modules and library set already in the
    /// store): how `verify ui` is shown to fail against a side broken on purpose. `record ui` refuses it.
    Given(PathBuf),
}

/// One run of the suite.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UiRun {
    pub slice: Slice,
    pub selection: Selection,
    pub jobs: usize,
    pub programs: Programs,
}

/// How many cases run at once when `--jobs` is not given.
const USUAL_JOBS: usize = 8;
/// How many test files `verify ui` takes when neither `--count`, `--all` nor `--list` is given.
const USUAL_COUNT: usize = 500;

impl UiRun {
    /// Parses `[front-end|run-pass] [--count N | --all | --shard K/N | --list FILE] [--jobs N] [--programs FILE]`. `record`
    /// defaults to `--all`.
    pub fn parse(args: &[String], record: bool) -> Result<Self, String> {
        let usual_selection = if record {
            Selection::All
        } else {
            Selection::Count(USUAL_COUNT)
        };
        let mut run =
            Self { slice: Slice::FrontEnd, selection: usual_selection, jobs: USUAL_JOBS, programs: Programs::Built };
        let mut words = args.iter();
        while let Some(word) = words.next() {
            let mut value = |flag: &str| words.next().cloned().ok_or_else(|| format!("`{flag}` needs a value"));
            match word.as_str() {
                "front-end" => run.slice = Slice::FrontEnd,
                "run-pass" => run.slice = Slice::RunPass,
                "--all" => run.selection = Selection::All,
                "--count" => {
                    let count = value("--count")?.parse().map_err(|_| "`--count` takes a number".to_owned())?;
                    run.selection = Selection::Count(count);
                }
                "--shard" => {
                    let (index, total) = parse_shard(&value("--shard")?)?;
                    run.selection = Selection::Shard { index, total };
                }
                "--list" => run.selection = Selection::List(PathBuf::from(value("--list")?)),
                "--jobs" => run.jobs = value("--jobs")?.parse().map_err(|_| "`--jobs` takes a number".to_owned())?,
                "--programs" => run.programs = Programs::Given(PathBuf::from(value("--programs")?)),
                other => {
                    return Err(format!(
                        "unknown `ui` argument `{other}` (expected front-end, run-pass, --count N, --all, --shard K/N, \
                         --list FILE, --jobs N, --programs FILE)"
                    ));
                }
            }
        }
        Ok(run)
    }

    /// The name of the run's files: `<slice>-all` for every file, `<slice>-<count>` or `<slice>-list` otherwise.
    fn name(&self) -> String {
        let slice = self.slice.word();
        match &self.selection {
            Selection::All => format!("{slice}-all"),
            Selection::Count(count) => format!("{slice}-{count}"),
            Selection::Shard { index, total } => format!("{slice}-shard-{index}-of-{total}"),
            Selection::List(_) => format!("{slice}-list"),
        }
    }
}

/// What a run left behind.
struct Ran {
    /// `build/verify/ui/<version>/<run name>/`.
    work: PathBuf,
    name: String,
    list: PathBuf,
    /// The kept form of the run, in `<work>/kept/`.
    kept: PathBuf,
    version: String,
    rows_whole: bool,
}

/// `cargo xtask verify ui ...`: runs the slice and joins it with the committed record (read-only).
pub fn verify(run: &UiRun) -> Result<(), String> {
    let root = workspace_root()?;
    let ran = run_slice(&root, run)?;
    let record = root.join("corpus/ui/results").join(&ran.version);
    let recorded_name = format!("{}-all", run.slice.word());
    let recorded = record.join(format!("{recorded_name}.same.tsv")).is_file();
    if !recorded {
        let _ = writeln!(
            io::stdout(),
            "unrecorded slice={recorded_name}: no record in {}, so this run reports and does not gate (`cargo xtask record ui {}`)",
            record.display(),
            run.slice.word()
        );
        return rows_verdict(&ran);
    }

    let joined = ran.work.join(format!("{}.join.md", ran.name));
    let output = Command::new(ui_tool(&root))
        .args(["join", "--slice", &recorded_name, "--after-slice", &ran.name, "--before"])
        .arg(&record)
        .arg("--after")
        .arg(&ran.kept)
        .arg("--list")
        .arg(&ran.list)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("sabi-ui join: {error}"))?;
    if !output.status.success() {
        return Err(format!("sabi-ui join exited with {}", output.status));
    }
    fs::write(&joined, &output.stdout).map_err(|error| format!("{}: {error}", joined.display()))?;
    let text = String::from_utf8_lossy(&output.stdout);
    let _ = write!(io::stdout(), "{text}");
    rows_verdict(&ran)?;
    let regressions = text
        .lines()
        .rev()
        .find_map(|line| line.strip_prefix("joined regressions="))
        .and_then(|count| count.trim().parse::<usize>().ok())
        .ok_or_else(|| "sabi-ui join printed no `joined regressions=` line".to_owned())?;
    if regressions > 0 {
        return Err(format!(
            "{regressions} cases regressed against {} (the join is in {})",
            record.display(),
            joined.display()
        ));
    }
    Ok(())
}

/// `cargo xtask record ui ...`: runs the slice and writes its kept form and table into `corpus/ui/results/<version>/`.
pub fn record(run: &UiRun) -> Result<(), String> {
    let root = workspace_root()?;
    if run.selection != Selection::All {
        return Err("`record ui` keeps only a whole slice (`--all`), the run `verify ui` gates against".to_owned());
    }
    if run.programs != Programs::Built {
        return Err("`record ui` records only the built programs, never a given `--programs` file".to_owned());
    }
    let ran = run_slice(&root, run)?;
    let out = root.join("corpus/ui/results").join(&ran.version);
    run_checked(
        Command::new(ui_tool(&root))
            .args(["keep", "--slice", &ran.name, "--out"])
            .arg(&out)
            .arg("--results")
            .arg(ran.work.join(format!("{}.results", ran.name))),
        "sabi-ui keep",
    )?;
    let table = format!("{}.table.md", ran.name);
    fs::copy(ran.work.join(&table), out.join(&table)).map_err(|error| format!("copying {table}: {error}"))?;
    rows_verdict(&ran)
}

fn rows_verdict(ran: &Ran) -> Result<(), String> {
    if ran.rows_whole {
        Ok(())
    } else {
        Err(format!(
            "the run's rows are not one for every listed case (see {}.rows)",
            ran.work.join(&ran.name).display()
        ))
    }
}

fn ui_tool(root: &Path) -> PathBuf {
    root.join("target/release/sabi-ui")
}

/// The pinned `rust` upstream's directory name, and its release, which native rustc must be.
fn pinned_rust(root: &Path) -> Result<(String, String), String> {
    let upstreams = upstreams::load(root)?;
    let Some(Upstream::Git(rust)) = upstreams.get("rust") else {
        return Err("upstreams.toml has no git entry `rust`".to_owned());
    };
    let release = rust.tag.clone().ok_or("upstreams.toml [rust] has no tag")?;
    Ok((rust.dir.clone(), release))
}

/// What every run of a slice needs before its first case.
struct Prepared {
    /// The pinned `rust` upstream's `tests/ui`.
    tests: PathBuf,
    /// The pinned release, which native rustc is.
    version: String,
    store: PathBuf,
    /// `build/verify/programs-<target>.txt`, every program in it loaded.
    programs: PathBuf,
    runner: PathBuf,
    ui: PathBuf,
}

/// Builds the tools, checks native rustc against the pin, and admits and loads the programs.
fn prepare(root: &Path, slice: Slice, given: &Programs) -> Result<Prepared, String> {
    build_host_tools(root)?;
    let cargo = env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    run_checked(
        Command::new(cargo).current_dir(root).args(["build", "--release", "-p", "sabi-ui"]),
        "cargo build sabi-ui",
    )?;

    let (directory, version) = pinned_rust(root)?;
    let native_version = rustc_stdout(&["--version"])?;
    let native_matches = native_version.split_whitespace().nth(1) == Some(version.as_str());
    if !native_matches {
        return Err(format!("native rustc is `{native_version}`, not the pinned {version}"));
    }
    let tests = upstreams::upstream_root(root).join(&directory).join("tests/ui");
    if !tests.is_dir() {
        return Err(format!("missing {} (run `cargo xtask fetch rust`)", tests.display()));
    }

    let store = root.join("build/store");
    fs::create_dir_all(&store).map_err(|error| format!("cannot create {}: {error}", store.display()))?;
    let programs = match given {
        Programs::Built => prepare_programs_file(root, &store, &root.join("build/verify"), slice.target())?,
        Programs::Given(path) => path.clone(),
    };
    let runner = root.join("target/release/sabi-run");
    // Each program is loaded alone before any case runs: the runner compiles a module on its first use, which
    // every case at once would otherwise start.
    for line in fs::read_to_string(&programs).map_err(|error| format!("{}: {error}", programs.display()))?.lines() {
        let Some((name, digest)) = line.split_once('=') else {
            continue;
        };
        if !["analyse", "emit", "link"].contains(&name) {
            continue;
        }
        run_checked(
            Command::new(&runner).env("SABI_STORE", &store).args(["load", "--program", digest]),
            &format!("sabi-run load {name}"),
        )?;
    }
    Ok(Prepared { tests, version, store, programs, runner, ui: ui_tool(root) })
}

/// Writes the run's test files to `list`: the given list, or `sabi-ui select`'s choice.
fn write_list(prepared: &Prepared, run: &UiRun, list: &Path) -> Result<(), String> {
    let count = match &run.selection {
        Selection::List(path) => {
            fs::copy(path, list).map_err(|error| format!("--list {}: {error}", path.display()))?;
            return Ok(());
        }
        Selection::Count(count) => *count,
        Selection::All | Selection::Shard { .. } => usize::MAX,
    };
    let output = Command::new(&prepared.ui)
        .args(["select", "--slice", run.slice.word(), "--count", &count.to_string(), "--tests"])
        .arg(&prepared.tests)
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("sabi-ui select: {error}"))?;
    if !output.status.success() {
        return Err(format!("sabi-ui select exited with {}", output.status));
    }
    if let Selection::Shard { index, total } = run.selection {
        let all_text =
            String::from_utf8(output.stdout).map_err(|error| format!("sabi-ui select output not UTF-8: {error}"))?;
        let sharded = select_shard_lines(&all_text, index, total);
        return fs::write(list, sharded).map_err(|error| format!("{}: {error}", list.display()));
    }
    fs::write(list, &output.stdout).map_err(|error| format!("{}: {error}", list.display()))
}

fn parse_shard(raw: &str) -> Result<(usize, usize), String> {
    let Some((index_text, total_text)) = raw.split_once('/') else {
        return Err(format!("`--shard` expects `K/N` (1-indexed), got `{raw}`"));
    };
    let index: usize = index_text.parse().map_err(|_| format!("invalid shard index in `{raw}`"))?;
    let total: usize = total_text.parse().map_err(|_| format!("invalid shard total in `{raw}`"))?;
    if total == 0 || index == 0 || index > total {
        return Err(format!("`--shard` requires `1 <= K <= N`, got `{raw}`"));
    }
    Ok((index, total))
}

fn select_shard_lines(all_text: &str, index: usize, total: usize) -> String {
    let mut lines: Vec<&str> = all_text.lines().filter(|line| !line.is_empty()).collect();
    lines.sort_unstable();
    let mut out = String::new();
    for (position, line) in lines.into_iter().enumerate() {
        if position % total == index - 1 {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}

/// The `sabi-ui run` command of a slice: native rustc's sysroot and library source, the programs and tools,
/// the host paths its result lines name by placeholders, the macro tool when the unwinding sysroot is built, and for
/// the run slice what every link of the target takes.
fn run_command(root: &Path, prepared: &Prepared, run: &UiRun, work: &Path, list: &Path) -> Result<Command, String> {
    let sysroot = PathBuf::from(rustc_stdout(&["--print", "sysroot"])?);
    let commit = rustc_stdout(&["-vV"])?
        .lines()
        .find_map(|line| line.strip_prefix("commit-hash: ").map(str::to_owned))
        .ok_or("rustc -vV printed no commit-hash")?;
    let source_on_host = sysroot.join("lib/rustlib/src/rust");
    if !source_on_host.join("library").is_dir() {
        return Err(format!("the toolchain has no library source at {} (rust-src)", source_on_host.display()));
    }

    let mut command = Command::new(&prepared.ui);
    command
        .arg("run")
        .args(["--slice", run.slice.word(), "--jobs", &run.jobs.to_string(), "--tests"])
        .arg(&prepared.tests)
        .arg("--list")
        .arg(list)
        .arg("--work")
        .arg(work)
        .arg("--rustc")
        .arg(sysroot.join("bin/rustc"))
        .arg("--library-source-on-host")
        .arg(&source_on_host)
        .args(["--library-source-recorded", &format!("/rustc/{commit}")])
        .arg("--pipe")
        .arg(root.join("target/release/sabi-pipe"))
        .arg("--runner")
        .arg(&prepared.runner)
        .arg("--store")
        .arg(&prepared.store)
        .arg("--programs")
        .arg(&prepared.programs)
        .arg("--root")
        .arg(root)
        .arg("--sysroot")
        .arg(&sysroot)
        .arg("--upstream")
        .arg(upstreams::upstream_root(root));
    // A proc macro auxiliary is built with `tools/pipeline-macro-program.sh`, which links against the unwinding
    // sysroot of `cargo xtask build sysroot`; without that sysroot such a case is a skip.
    let unwinding_sysroot = root.join("build/sysroots/wasm32-wasip1-compiler");
    if unwinding_sysroot.is_dir() {
        command.arg("--macro-program").arg(root.join("tools/pipeline-macro-program.sh"));
    }
    if run.slice == Slice::RunPass {
        let self_contained = sysroot.join("lib/rustlib").join(run.slice.target()).join("lib/self-contained");
        let start = self_contained.join("crt1-command.o").display().to_string();
        let c_library = self_contained.join("libc.a").display().to_string();
        let words = format!("--start-object {start} --archive c={c_library} --native-library c={c_library}");
        command.args(["--link-arguments", &words]);
    }
    Ok(command)
}

/// How long a run took and how busy the host was around it, for the table's header.
struct Took {
    seconds: u64,
    load_before: String,
    load_after: String,
}

/// Writes `<name>.table.md`: a header saying what ran, against which programs and on how busy a host, then
/// `sabi-ui table`'s counts by cause.
fn write_table(
    root: &Path,
    prepared: &Prepared,
    run: &UiRun,
    work: &Path,
    took: &Took,
    rows: &str,
) -> Result<(), String> {
    let name = run.name();
    let results = work.join(format!("{name}.results"));
    let table = Command::new(&prepared.ui)
        .arg("table")
        .arg("--results")
        .arg(&results)
        .arg("--causes")
        .arg(root.join("corpus/ui/causes.tsv"))
        .stderr(Stdio::inherit())
        .output()
        .map_err(|error| format!("sabi-ui table: {error}"))?;
    if !table.status.success() {
        return Err(format!("sabi-ui table exited with {}", table.status));
    }
    let list = work.join(format!("{name}.list"));
    let listed = fs::read_to_string(&list).map_err(|error| format!("{}: {error}", list.display()))?.lines().count();
    let programs = fs::read_to_string(&prepared.programs)
        .map_err(|error| format!("{}: {error}", prepared.programs.display()))?
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    let chosen = match run.selection {
        Selection::All => "every file of the slice",
        Selection::Count(_) => "chosen evenly across its top-level directories",
        Selection::Shard { .. } => "a round-robin shard of every file of the slice",
        Selection::List(_) => "a given list",
    };
    let threads = thread::available_parallelism().map_or(0, NonZero::get);
    let Took { seconds, load_before, load_after } = took;
    let version = &prepared.version;
    let target = run.slice.target();
    let mut text = format!("# tests/ui, {name}, Rust {version}\n\n");
    let _ = write!(
        text,
        "Native rustc {version} against the programs, both run now with the same flags for `{target}`; {listed} test \
         files of the pinned `rust` upstream's `tests/ui` ({chosen}).\n\n\
         The programs, by the digest of each module, and the library set: {programs}.\n\n\
         Took {seconds} seconds with {} cases at once on {threads} threads; load average {load_before} before and \
         {load_after} after. Rows: {rows}.\n\n",
        run.jobs,
    );
    text.push_str(&String::from_utf8_lossy(&table.stdout));
    let table_path = work.join(format!("{name}.table.md"));
    fs::write(&table_path, text).map_err(|error| format!("{}: {error}", table_path.display()))
}

/// Runs one slice and keeps it; returns where.
fn run_slice(root: &Path, run: &UiRun) -> Result<Ran, String> {
    let prepared = prepare(root, run.slice, &run.programs)?;
    let name = run.name();
    let work = root.join("build/verify/ui").join(&prepared.version).join(&name);
    fs::create_dir_all(&work).map_err(|error| format!("cannot create {}: {error}", work.display()))?;
    let list = work.join(format!("{name}.list"));
    write_list(&prepared, run, &list)?;

    let results = work.join(format!("{name}.results"));
    let results_file = fs::File::create(&results).map_err(|error| format!("{}: {error}", results.display()))?;
    let mut command = run_command(root, &prepared, run, &work, &list)?;
    let _ = writeln!(io::stdout(), "==> tests/ui slice={name} into {}", work.display());
    let load_before = load_average();
    let started = Instant::now();
    run_checked(command.stdout(results_file), "sabi-ui run")?;
    let took = Took { seconds: started.elapsed().as_secs(), load_before, load_after: load_average() };

    let rows = Command::new(&prepared.ui)
        .arg("rows")
        .arg("--list")
        .arg(&list)
        .arg("--results")
        .arg(&results)
        .output()
        .map_err(|error| format!("sabi-ui rows: {error}"))?;
    let rows_path = work.join(format!("{name}.rows"));
    fs::write(&rows_path, &rows.stdout).map_err(|error| format!("{}: {error}", rows_path.display()))?;
    let rows_text = String::from_utf8_lossy(&rows.stdout);
    let rows_line = rows_text.lines().next().unwrap_or("rows printed nothing");
    let _ = writeln!(io::stdout(), "{rows_line}");
    write_table(root, &prepared, run, &work, &took, rows_line)?;

    let kept = work.join("kept");
    run_checked(
        Command::new(&prepared.ui).args(["keep", "--slice", &name, "--out"]).arg(&kept).arg("--results").arg(&results),
        "sabi-ui keep",
    )?;
    let rows_whole = rows.status.success();
    Ok(Ran { work, name, list, kept, version: prepared.version, rows_whole })
}

/// The first three fields of `/proc/loadavg`, or `unknown` where there is none.
fn load_average() -> String {
    fs::read_to_string("/proc/loadavg")
        .map_or_else(|_| "unknown".to_owned(), |text| text.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
}

#[cfg(test)]
mod tests {
    use super::{Selection, Slice, UiRun, parse_shard, select_shard_lines};

    #[test]
    fn parses_and_validates_shard_spec() {
        assert_eq!(parse_shard("1/6"), Ok((1, 6)));
        assert_eq!(parse_shard("6/6"), Ok((6, 6)));
        assert!(parse_shard("0/6").is_err());
        assert!(parse_shard("7/6").is_err());
        assert!(parse_shard("1/0").is_err());
        assert!(parse_shard("bad").is_err());

        let args = ["run-pass", "--shard", "2/8", "--jobs", "4"].map(str::to_owned);
        let parsed = UiRun::parse(&args, false).expect("valid shard args");
        assert_eq!(parsed.slice, Slice::RunPass);
        assert_eq!(parsed.selection, Selection::Shard { index: 2, total: 8 });
        assert_eq!(parsed.jobs, 4);
        assert_eq!(parsed.name(), "run-pass-shard-2-of-8");
    }

    #[test]
    fn round_robin_shards_partition_every_line_once() {
        let input = "z.rs\na.rs\nm.rs\nb.rs\nc.rs\nd.rs\ne.rs\n";
        let mut combined = Vec::new();
        for index in 1..=3 {
            let shard = select_shard_lines(input, index, 3);
            combined.extend(shard.lines().map(str::to_owned));
        }
        combined.sort();
        assert_eq!(combined, vec!["a.rs", "b.rs", "c.rs", "d.rs", "e.rs", "m.rs", "z.rs"]);
    }
}
