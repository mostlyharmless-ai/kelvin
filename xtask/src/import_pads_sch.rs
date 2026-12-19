use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use kelvin_engine::import::common::wx_log::WxLog;
use kelvin_engine::import::pads::sch_io::can_read_schematic_file;
use kelvin_engine::import::pads::sch_load::load_schematic_file;
use kelvin_engine::import::pads::sch_parser::PadsSchParser;
use kelvin_engine::sch::hierarchy::Schematic;
use kelvin_engine::sch::{parse_schematic, write_screen, SymbolLib, GENERATOR_VERSION, SEXPR_SYMBOL_LIB_FILE_VERSION};

use crate::import_cadstar_sch::export_pdf;
use crate::import_eagle::{check_import, safe_name, ItemCounts};

const CORPUS_DIR: &str = "kicad/qa/data/eeschema/plugins/pads";
const LIBRARY_NAME: &str = "pads_import";

pub const KICAD_REFUSES_ITS_OUTPUT: &[&str] = &["issue23420_codepage_schematic.txt"];

fn corpus() -> Vec<PathBuf> {
    let reference = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join(CORPUS_DIR);
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/import/padslogic");
    let mut files: Vec<PathBuf> = [reference, fixtures]
        .iter()
        .filter_map(|dir| fs::read_dir(dir).ok())
        .flat_map(|entries| entries.flatten().map(|entry| entry.path()))
        .filter(|path| path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("txt") || ext.eq_ignore_ascii_case("asc")))
        .collect();
    files.sort();
    files
}

pub fn run(args: &[&str]) -> ExitCode {
    match args {
        ["sch", rest @ ..] if rest.len() <= 1 => sch_compare(rest.first().copied(), false),
        ["sch-pdf", rest @ ..] if rest.len() <= 1 => sch_compare(rest.first().copied(), true),
        _ => {
            eprintln!("usage: cargo xtask import-pads (sch | sch-pdf) [filter]");
            ExitCode::FAILURE
        }
    }
}

fn source_counts(file: &Path) -> Result<Vec<(ItemCounts, bool)>, String> {
    let mut parser = PadsSchParser::new();
    if !parser.parse(file) {
        return Err("the parser fails".to_string());
    }
    let mut sheet_numbers = parser.get_sheet_numbers();
    if sheet_numbers.is_empty() {
        sheet_numbers.insert(1);
    }
    let mut pages = Vec::new();
    if sheet_numbers.len() > 1 {
        pages.push(([0; 4], true));
    }
    for sheet in sheet_numbers {
        let symbols = parser.get_parts_on_sheet(sheet).iter().filter(|part| parser.get_symbol_def(&part.symbol_name).is_some()).count();
        let lines: usize = parser
            .get_signals_on_sheet(sheet)
            .iter()
            .flat_map(|signal| &signal.wires)
            .map(|wire| wire.vertices.windows(2).filter(|pair| round(pair[0].x) != round(pair[1].x) || round(pair[0].y) != round(pair[1].y)).count())
            .sum();
        let junctions = parser.tied_dots.iter().filter(|dot| dot.sheet_number == sheet).count();
        pages.push(([symbols, lines, junctions, 0], false));
    }
    Ok(pages)
}

fn round(value: f64) -> i64 {
    value.round() as i64
}

fn renumber_shared_identifiers(schematic: &mut Schematic) -> usize {
    let mut shared = 0;
    for index in 0..schematic.screens.len() {
        let mut seen = std::collections::BTreeSet::new();
        let duplicates = schematic.screens[index].screen.items.iter().filter(|item| !seen.insert(item.uuid())).count();
        if duplicates == 0 {
            continue;
        }
        shared += duplicates;
        let text = write_screen(&schematic.screens[index].screen, &schematic.save_context(index));
        schematic.screens[index].screen = parse_schematic(&text).expect("Kelvin reads the page that it writes").into();
    }
    shared
}

fn sch_compare(filter: Option<&str>, pdf: bool) -> ExitCode {
    let (mut passed, mut refused, mut failed) = (0, 0, 0);
    for file in corpus() {
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        if filter.is_some_and(|f| !name.contains(f)) {
            continue;
        }
        if !can_read_schematic_file(&file) {
            refused += 1;
            println!("{name}: not a PADS Logic file");
            continue;
        }
        let private = crate::fs_util::oracle_dir("import-pads-sch").join(safe_name(&name));
        let _ = fs::remove_dir_all(&private);
        let stem = file.file_stem().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        let mut log = WxLog::default();
        let mut imported = match load_schematic_file(&file, &private, &stem, &mut log) {
            Ok(imported) => imported,
            Err(error) => {
                failed += 1;
                println!("{name}: FAIL: the import fails: {error}");
                continue;
            }
        };
        let library = SymbolLib {
            version: SEXPR_SYMBOL_LIB_FILE_VERSION,
            generator_version: GENERATOR_VERSION.to_string(),
            symbols: Vec::new(),
        };
        let shared_identifiers = renumber_shared_identifiers(&mut imported.schematic);
        let mut problems = Vec::new();
        let counts = check_import(&imported.schematic, LIBRARY_NAME, &library, &private, &mut problems);
        match source_counts(&file) {
            Ok(pages) if pages.len() == counts.len() => {
                for (index, (ours, (theirs, root))) in counts.iter().zip(&pages).enumerate() {
                    let sheet_symbols = if *root { imported.schematic.screens[index].screen.sheets().count() } else { 0 };
                    if ours[0] < theirs[0] || ours[1] != theirs[1] || ours[2] != theirs[2] || (*root && sheet_symbols == 0) {
                        problems.push(format!("page {}: items {ours:?}, source {theirs:?}, sheet symbols {sheet_symbols}", index + 1));
                    }
                }
            }
            Ok(pages) => problems.push(format!("{} pages, the source gives {}", counts.len(), pages.len())),
            Err(error) => problems.push(format!("source counts: {error}")),
        }
        let refuses = KICAD_REFUSES_ITS_OUTPUT.contains(&name.as_str());
        if refuses {
            let refused = |problem: &String| problem.starts_with("KiCad did not re-save") || (problem.starts_with("kicad-cli upgrade of ") && problem.contains("ended with exit code 3"));
            let expected = |problem: &String| problem.contains("contains an invalid character") || refused(problem);
            if !problems.is_empty() && problems.iter().all(expected) && problems.iter().any(refused) {
                problems.clear();
            } else {
                problems.push("KiCad reads the page that its importer writes, or the refusals differ".to_string());
            }
        }
        if pdf && !refuses {
            let root_page = imported.schematic.screens[0].file.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            problems.extend(export_pdf(&private, &root_page));
        }
        if problems.is_empty() {
            passed += 1;
            println!(
                "{name}: pass; pages {}, items {counts:?}, subpart separator {:?}, shared identifiers {shared_identifiers}, log lines {}, KiCad refuses its own page {refuses}",
                counts.len(),
                imported.subpart_id_separator,
                log.lines.len()
            );
        } else {
            failed += 1;
            println!("{name}: FAIL");
            for problem in problems {
                println!("  {problem}");
            }
        }
    }
    println!("import-pads sch: {passed} pass, {refused} not a PADS Logic file, {failed} failed");
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
