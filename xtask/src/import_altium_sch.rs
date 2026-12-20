use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use kelvin_engine::import::altium::ascii_parser::AltiumAsciiParser;
use kelvin_engine::import::altium::binary_parser::{AltiumBinaryParser, AltiumCompoundFile};
use kelvin_engine::import::altium::parser_sch::{record, AschBus};
use kelvin_engine::import::altium::props_utils::{read_int, Props};
use kelvin_engine::import::altium::sch_file::load_schematic_file;
use kelvin_engine::import::altium::sch_lib::check_file_header;
use kelvin_engine::import::common::wx_log::WxLog;
use kelvin_engine::sch::field::FieldId;
use kelvin_engine::sch::hierarchy::Schematic;
use kelvin_engine::sch::screen::SchItem;
use kelvin_engine::sch::{parse_schematic, write_screen, SymbolLib, GENERATOR_VERSION, SEXPR_SYMBOL_LIB_FILE_VERSION};

use crate::import_cadstar_sch::export_pdf;
use crate::import_eagle::{check_import, safe_name, ItemCounts};

const CORPUS_DIRS: &[&str] = &["kicad/qa/data/eeschema/plugins/altium", "kicad/qa/data/pcbnew/plugins/altium"];

fn collect(dir: &Path, files: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect(&path, files);
        } else if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("schdoc")) {
            files.push(path);
        }
    }
}

fn corpus() -> Vec<PathBuf> {
    let reference = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml"));
    let mut files = Vec::new();
    for dir in CORPUS_DIRS {
        collect(&reference.join(dir), &mut files);
    }
    collect(&Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/import/altium"), &mut files);
    files.sort();
    files
}

pub fn run(args: &[&str]) -> ExitCode {
    match args {
        ["sch", rest @ ..] if rest.len() <= 1 => sch_compare(rest.first().copied(), false),
        ["sch-pdf", rest @ ..] if rest.len() <= 1 => sch_compare(rest.first().copied(), true),
        _ => {
            eprintln!("usage: cargo xtask import-altium (sch | sch-pdf) [filter]");
            ExitCode::FAILURE
        }
    }
}

fn source_records(file: &Path) -> Result<Vec<Props>, String> {
    let bytes = fs::read(file).map_err(|error| error.to_string())?;
    let mut records = Vec::new();
    if bytes.starts_with(&[0xD0, 0xCF, 0x11, 0xE0]) {
        let compound = AltiumCompoundFile::open(file).map_err(|error| error.0)?;
        let entry = compound.find_stream(&["FileHeader"]).map_err(|error| error.0)?.ok_or("no FileHeader")?;
        let mut reader = AltiumBinaryParser::from_stream(&compound, &entry).map_err(|error| error.0)?;
        reader.read_properties();
        while reader.get_remaining_bytes() > 0 {
            records.push(reader.read_properties());
        }
    } else {
        let mut reader = AltiumAsciiParser::new(&bytes);
        while reader.can_read() {
            let props = reader.read_properties();
            if props.contains_key("RECORD") {
                records.push(props);
            }
        }
    }
    Ok(records)
}

fn source_counts(file: &Path) -> Result<ItemCounts, String> {
    let mut counts = [0; 4];
    for props in source_records(file)? {
        match read_int(&props, "RECORD", -1) {
            record::COMPONENT | record::POWER_PORT => counts[0] += 1,
            record::WIRE | record::BUS => counts[1] += AschBus::new(&props).points.len().saturating_sub(1),
            record::JUNCTION => counts[2] += 1,
            record::NET_LABEL | record::PORT => counts[3] += 1,
            _ => {}
        }
    }
    Ok(counts)
}

const MANDATORY: [&str; 5] = ["Reference", "Value", "Footprint", "Datasheet", "Description"];

fn merge_aliased_fields(schematic: &mut Schematic) -> usize {
    let mut aliased = 0;
    for index in 0..schematic.screens.len() {
        let count = schematic.screens[index]
            .screen
            .items
            .iter()
            .filter_map(|item| if let SchItem::Symbol(symbol) = item { Some(symbol) } else { None })
            .flat_map(|symbol| &symbol.fields)
            .filter(|field| field.id == FieldId::User && MANDATORY.iter().any(|name| name.eq_ignore_ascii_case(&field.name)))
            .count();
        if count == 0 {
            continue;
        }
        aliased += count;
        let text = write_screen(&schematic.screens[index].screen, &schematic.save_context(index));
        schematic.screens[index].screen = parse_schematic(&text).expect("Kelvin reads the page that it writes").into();
    }
    aliased
}

fn find_source(directory: &Path, page: &str) -> Option<PathBuf> {
    let stem = Path::new(page).file_stem()?.to_string_lossy().to_lowercase();
    fs::read_dir(directory).ok()?.flatten().map(|entry| entry.path()).find(|path| {
        path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("schdoc"))
            && path.file_stem().is_some_and(|name| name.to_string_lossy().to_lowercase() == stem)
    })
}

fn sch_compare(filter: Option<&str>, pdf: bool) -> ExitCode {
    let (mut passed, mut refused, mut failed) = (0, 0, 0);
    for file in corpus() {
        let name = file.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        if filter.is_some_and(|f| !name.contains(f)) {
            continue;
        }
        if !check_file_header(&file) {
            refused += 1;
            println!("{name}: not an Altium schematic");
            continue;
        }
        let key = format!("{}-{}", file.parent().and_then(|p| p.file_name()).and_then(|n| n.to_str()).unwrap_or_default(), name);
        let private = crate::fs_util::oracle_dir("import-altium-sch").join(safe_name(&key));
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
        let aliased_fields = merge_aliased_fields(&mut imported.schematic);
        let mut problems = Vec::new();
        let counts = check_import(&imported.schematic, "altium_import", &library, &private, &mut problems);
        let directory = file.parent().unwrap_or(Path::new(""));
        for (index, ours) in counts.iter().enumerate() {
            let page = imported.schematic.screens[index].file.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            let source = if index == 0 { Some(file.clone()) } else { find_source(directory, &page) };
            let theirs = match source {
                Some(source) => match source_counts(&source) {
                    Ok(counts) => counts,
                    Err(error) => {
                        problems.push(format!("source counts of {page}: {error}"));
                        continue;
                    }
                },
                None => [0; 4],
            };
            if ours[0] != theirs[0] || ours[1] < theirs[1] || ours[2] != theirs[2] || ours[3] < theirs[3] {
                problems.push(format!("page {page}: items {ours:?}, source {theirs:?}"));
            }
        }
        if pdf {
            let root_page = imported.schematic.screens[0].file.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            problems.extend(export_pdf(&private, &root_page));
        }
        if problems.is_empty() {
            passed += 1;
            println!(
                "{name}: pass; pages {}, items {counts:?}, wire width {:?}, bus width {:?}, aliased fields {aliased_fields}, log lines {}",
                counts.len(),
                imported.min_wire_width,
                imported.min_bus_width,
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
    println!("import-altium sch: {passed} pass, {refused} not an Altium schematic, {failed} failed");
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
