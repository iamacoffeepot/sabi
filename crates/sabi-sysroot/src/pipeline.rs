//! Takes a crate the analyse program compiled through the emit program, one unit at a time, and
//! says what came out: an object, the refusals the emit program gave as its result, or a fault.

use crate::runner::Runner;
use sabi_contracts::{
    AnalyseInput, AnalyseOutcome, AnalyseResult, CrateMetadata, Digest, EmitOutcome, EmitResult, Kind, LinkDirectives,
    Object, Options, Ref, UnitIr, unframe,
};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

/// A crate as the analyse program left it in a run directory (`in/input`, `store/`, `out/`).
pub struct Analysed {
    pub metadata: CrateMetadata,
    /// Each unit as it was staged, still framed.
    pub units: Vec<Vec<u8>>,
    pub link: LinkDirectives,
    /// The libraries rustc links the crate with, as indexes into the set it was analysed against, in link order.
    pub linked_libraries: Vec<u32>,
    /// The object that names what the link must take from the libraries.
    pub symbols: Option<Object>,
    pub options: Options,
}

/// Reads the result of an analyse run. A crate that did not compile is an error here: there is
/// nothing to emit.
pub fn analysed(run: &Path) -> Result<Analysed, String> {
    let result: AnalyseResult = decoded(&run.join("out/result"))?;
    let AnalyseOutcome::Compiled { metadata, units, link, linked_libraries, symbols, .. } = result.outcome else {
        return Err(format!("{}: the crate did not compile", run.display()));
    };

    let staged = |digest: Digest| run.join("out/staged").join(digest.to_string());
    let units = units.iter().map(|unit| read(&staged(unit.digest()))).collect::<Result<_, _>>()?;
    let input: AnalyseInput = decoded(&run.join("in/input"))?;
    let options_name = input.options.digest().to_string();
    Ok(Analysed {
        metadata: decoded(&staged(metadata.digest()))?,
        units,
        link,
        linked_libraries,
        symbols: symbols.map(|object| decoded(&staged(object.digest()))).transpose()?,
        options: decoded(&run.join("store").join(&options_name[..2]).join(&options_name))?,
    })
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("{}: {error}", path.display()))
}

fn decoded<K: Kind>(path: &Path) -> Result<K, String> {
    unframe(&read(path)?).map_err(|error| format!("{}: {error}", path.display()))
}

/// One thing the emit program would not lower.
pub struct Refused {
    /// The function or data object, by its linker name: none when the whole unit was refused.
    pub symbol: Option<String>,
    pub message: String,
}

pub enum Emitted {
    Object(Ref<Object>),
    /// The emit program's own result: the unit holds something it cannot lower.
    Refused(Vec<Refused>),
    /// The run gave no result at all. The text is the runner's reason and the program's last words.
    Fault(String),
}

pub struct Unit {
    pub name: String,
    pub functions: usize,
    pub data: usize,
    pub emitted: Emitted,
}

/// Runs the emit program on one staged unit.
pub fn emit(runner: &Runner<'_>, emit_program: Digest, framed_unit: &[u8]) -> Result<Unit, String> {
    let unit: UnitIr = unframe(framed_unit).map_err(|error| format!("a staged unit: {error}"))?;
    let input = runner.store.put(framed_unit).map_err(|error| format!("the store: {error}"))?;

    let emitted = match runner.run(emit_program, input, EmitResult::NAME)? {
        Err(fault) => Emitted::Fault(fault),
        Ok(result) => {
            let result: EmitResult =
                runner.store.get_kind(Ref::new(result)).map_err(|error| format!("the store: {error}"))?;
            match result.outcome {
                EmitOutcome::Emitted { object } => Emitted::Object(object),
                EmitOutcome::Refused { refusals } => Emitted::Refused(
                    refusals
                        .into_iter()
                        .map(|refusal| Refused {
                            symbol: refusal
                                .symbol
                                .and_then(|index| unit.symbols.get(index as usize))
                                .map(|symbol| symbol.name.clone()),
                            message: refusal.message,
                        })
                        .collect(),
                ),
            }
        }
    };
    Ok(Unit { name: unit.name, functions: unit.functions.len(), data: unit.data.len(), emitted })
}

/// What a crate's units came to, as counts and as two files a person or a script can read.
pub struct Tally {
    pub units: usize,
    pub functions: usize,
    pub data: usize,
    pub objects: Vec<Ref<Object>>,
    pub refused_units: usize,
    pub faulted_units: usize,
    pub refusals: usize,
}

/// Writes `<report>/units` (unit, functions, data objects, `emitted|refused|fault`, refusals) and
/// `<report>/refusals` (unit, symbol or `-`, message), both tab-separated, one line per row.
pub fn tally(units: &[Unit], report: &Path) -> Result<Tally, String> {
    let mut tally = Tally {
        units: units.len(),
        functions: 0,
        data: 0,
        objects: Vec::new(),
        refused_units: 0,
        faulted_units: 0,
        refusals: 0,
    };
    let mut unit_lines = String::new();
    let mut refusal_lines = String::new();

    for unit in units {
        tally.functions += unit.functions;
        tally.data += unit.data;
        let (status, refusals): (&str, Vec<(&str, &str)>) = match &unit.emitted {
            Emitted::Object(object) => {
                tally.objects.push(*object);
                ("emitted", Vec::new())
            }
            Emitted::Refused(refused) => {
                tally.refused_units += 1;
                let rows =
                    refused.iter().map(|refusal| (refusal.symbol.as_deref().unwrap_or("-"), refusal.message.as_str()));
                ("refused", rows.collect())
            }
            Emitted::Fault(fault) => {
                tally.faulted_units += 1;
                ("fault", vec![("-", fault.as_str())])
            }
        };

        tally.refusals += refusals.len();
        let _ = writeln!(unit_lines, "{}\t{}\t{}\t{status}\t{}", unit.name, unit.functions, unit.data, refusals.len());
        for (symbol, message) in refusals {
            let _ = writeln!(refusal_lines, "{}\t{symbol}\t{}", unit.name, one_line(message));
        }
    }

    write(&report.join("units"), &unit_lines)?;
    write(&report.join("refusals"), &refusal_lines)?;
    Ok(tally)
}

/// A message as one line of a tab-separated file.
fn one_line(message: &str) -> String {
    message.split_whitespace().collect::<Vec<_>>().join(" ")
}

pub fn write(path: &PathBuf, text: &str) -> Result<(), String> {
    fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new(".")))
        .map_err(|error| format!("{}: {error}", path.display()))?;
    fs::write(path, text).map_err(|error| format!("{}: {error}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    /// Catches a report that drops a row or splits one: a fault's text has line breaks, and a
    /// script counts refusals by lines.
    #[test]
    fn every_refusal_and_fault_is_one_line_of_the_report() {
        let report = env::current_exe().expect("test setup").parent().expect("test setup").join("scratch-tally");
        let _ = fs::remove_dir_all(&report);
        let refused = vec![
            Refused { symbol: Some("first".to_owned()), message: "try_call".to_owned() },
            Refused { symbol: None, message: "data in a custom section".to_owned() },
        ];
        let units = [
            Unit { name: "a".to_owned(), functions: 3, data: 1, emitted: Emitted::Refused(refused) },
            Unit {
                name: "b".to_owned(),
                functions: 2,
                data: 0,
                emitted: Emitted::Fault("Failed\nthe program\texited".to_owned()),
            },
        ];

        let tally = tally(&units, &report).expect("test setup");

        assert_eq!((tally.units, tally.functions, tally.data, tally.refusals), (2, 5, 1, 3));
        assert_eq!((tally.refused_units, tally.faulted_units, tally.objects.len()), (1, 1, 0));
        let refusals = fs::read_to_string(report.join("refusals")).expect("test setup");
        assert_eq!(refusals, "a\tfirst\ttry_call\na\t-\tdata in a custom section\nb\t-\tFailed the program exited\n");
        let unit_rows = fs::read_to_string(report.join("units")).expect("test setup");
        assert_eq!(unit_rows, "a\t3\t1\trefused\t2\nb\t2\t0\tfault\t1\n");
    }
}
