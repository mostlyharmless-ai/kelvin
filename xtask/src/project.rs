use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use kelvin_engine::project::drawing_sheet::{DrawingSheet, SEXPR_WORKSHEET_FILE_VERSION};
use kelvin_engine::project::env_vars::stock_data_dir;
use kelvin_engine::project::library_table::LibraryTable;
use kelvin_engine::project::local_settings::LocalSettings;
use kelvin_engine::project::project_file::ProjectFile;
use kelvin_engine::project::{LibraryScope, Project};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    Project,
    LocalSettings,
    DrawingSheet,
    SymbolTable,
    FootprintTable,
    DesignBlockTable,
}

impl Kind {
    fn of(path: &Path) -> Option<Kind> {
        let name = path.file_name()?.to_str()?;
        match (name, path.extension().and_then(|e| e.to_str())) {
            ("sym-lib-table", _) => Some(Kind::SymbolTable),
            ("fp-lib-table", _) => Some(Kind::FootprintTable),
            ("design-block-lib-table", _) => Some(Kind::DesignBlockTable),
            (_, Some("kicad_pro")) => Some(Kind::Project),
            (_, Some("kicad_prl")) => Some(Kind::LocalSettings),
            (_, Some("kicad_wks")) => Some(Kind::DrawingSheet),
            _ => None,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Kind::Project => ".kicad_pro",
            Kind::LocalSettings => ".kicad_prl",
            Kind::DrawingSheet => ".kicad_wks",
            Kind::SymbolTable => "sym-lib-table",
            Kind::FootprintTable => "fp-lib-table",
            Kind::DesignBlockTable => "design-block-lib-table",
        }
    }
}

enum Outcome {
    Identical,
    OlderFormat(String),
    Different(String),
    Error(String),
}

fn roots() -> Vec<PathBuf> {
    let reference = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let mut roots = vec![reference.join("demos"), reference.join("qa/data")];
    roots.extend(stock_data_dir().map(|stock| stock.join("template")));
    roots
}

fn files_under(roots: &[PathBuf]) -> Vec<(Kind, PathBuf)> {
    let mut files = Vec::new();
    let mut pending: Vec<PathBuf> = roots.to_vec();
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())).flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if let Some(kind) = Kind::of(&path) {
                files.push((kind, path));
            }
        }
    }
    files.sort();
    files
}

fn first_difference(expected: &str, actual: &str) -> String {
    let mut ours = actual.lines();
    for (number, theirs) in expected.lines().enumerate() {
        let line = ours.next();
        if line != Some(theirs) {
            return format!("line {}: file {theirs:?}, written {:?}", number + 1, line.unwrap_or("<end>"));
        }
    }
    format!("written output has {} extra line(s)", ours.count())
}

fn classify(written: String, text: &str, older: Option<String>) -> Outcome {
    if written == text {
        return Outcome::Identical;
    }
    if text.contains("\r\n") && written == text.replace("\r\n", "\n") {
        return Outcome::OlderFormat("CRLF line endings".into());
    }
    match older {
        Some(reason) => Outcome::OlderFormat(reason),
        None => Outcome::Different(first_difference(text, &written)),
    }
}

fn rewrite(kind: Kind, text: &str) -> Result<(String, Option<String>), String> {
    match kind {
        Kind::Project => {
            let file = ProjectFile::parse(text).map_err(|e| e.to_string())?;
            let older = (!file.is_current_schema()).then(|| format!("schema version {:?}", file.schema_version()));
            Ok((file.write(), older))
        }
        Kind::LocalSettings => {
            let local = LocalSettings::parse(text).map_err(|e| e.to_string())?;
            let version = local.get("meta.version").and_then(|v| v.as_i64());
            let older = (version != Some(LOCAL_SETTINGS_SCHEMA_VERSION)).then(|| format!("schema version {version:?}"));
            Ok((local.write(), older))
        }
        Kind::DrawingSheet => {
            let sheet = DrawingSheet::parse(text).map_err(|e| e.to_string())?;
            let version = sheet.file_format_version_at_load;
            let older = (version != SEXPR_WORKSHEET_FILE_VERSION).then(|| format!("file version {version}"));
            Ok((sheet.write(), older))
        }
        Kind::SymbolTable | Kind::FootprintTable | Kind::DesignBlockTable => {
            let table = LibraryTable::parse(text).map_err(|e| e.to_string())?;
            let old_layout = text.contains("\")(") || text.contains("\n  (");
            let older = (table.version != Some(7) || old_layout)
                .then(|| if old_layout { "KiCad 6-9 row layout".to_string() } else { "no (version 7)".to_string() });
            Ok((table.write(), older))
        }
    }
}

fn check(kind: Kind, text: &str) -> Outcome {
    let (written, older) = match rewrite(kind, text) {
        Ok(result) => result,
        Err(error) => return Outcome::Error(error),
    };
    let mut comparable = written.clone();
    let mut generator_note = None;
    if kind == Kind::DrawingSheet && older.is_none() {
        let generator = text.split("(generator_version \"").nth(1).and_then(|rest| rest.split('"').next()).unwrap_or("");
        comparable = written.replacen("(generator_version \"10.0\")", &format!("(generator_version \"{generator}\")"), 1);
        let same_body = comparable.trim_end_matches('\n') == text.trim_end_matches('\n');
        generator_note = (same_body && written != text).then(|| {
            let missing_newline = if comparable == text { "" } else { " and the final newline" };
            format!("identical except generator_version \"{generator}\"{missing_newline}")
        });
    }
    let outcome = match generator_note {
        Some(reason) => Outcome::OlderFormat(reason),
        None => classify(comparable, text, older),
    };
    if matches!(outcome, Outcome::OlderFormat(_)) && rewrite(kind, &written).map(|(again, _)| again).as_deref() != Ok(written.as_str()) {
        return Outcome::Different("the written output does not re-read to itself".into());
    }
    outcome
}

const LOCAL_SETTINGS_SCHEMA_VERSION: i64 = 3;

pub fn roundtrip() -> ExitCode {
    let files = files_under(&roots());
    let mut tallies: BTreeMap<Kind, [usize; 4]> = BTreeMap::new();
    let mut older_reasons: BTreeMap<(Kind, String), usize> = BTreeMap::new();
    let mut problems = Vec::new();
    let mut older_files = Vec::new();
    for (kind, path) in &files {
        let Ok(bytes) = fs::read(path) else {
            problems.push(format!("ERROR {}: unreadable", path.display()));
            continue;
        };
        let Ok(text) = String::from_utf8(bytes) else {
            problems.push(format!("ERROR {}: not UTF-8", path.display()));
            continue;
        };
        let tally = tallies.entry(*kind).or_default();
        match check(*kind, &text) {
            Outcome::Identical => tally[0] += 1,
            Outcome::OlderFormat(reason) => {
                tally[1] += 1;
                older_files.push(format!("OLDER {}: {reason}", path.display()));
                *older_reasons.entry((*kind, reason)).or_default() += 1;
            }
            Outcome::Different(reason) => {
                tally[2] += 1;
                problems.push(format!("DIFFERENT {}: {reason}", path.display()));
            }
            Outcome::Error(reason) => {
                tally[3] += 1;
                problems.push(format!("ERROR {}: {reason}", path.display()));
            }
        }
    }

    println!("project-roundtrip: {} files", files.len());
    let mut totals = [0; 4];
    for (kind, tally) in &tallies {
        println!("{:<14} identical {:>4}  older-format {:>4}  different {:>4}  error {:>4}", kind.label(), tally[0], tally[1], tally[2], tally[3]);
        for (slot, total) in totals.iter_mut().enumerate() {
            *total += tally[slot];
        }
    }
    println!("{:<14} identical {:>4}  older-format {:>4}  different {:>4}  error {:>4}", "total", totals[0], totals[1], totals[2], totals[3]);
    for ((kind, reason), count) in &older_reasons {
        println!("older-format {} x{count}: {reason}", kind.label());
    }
    for file in older_files.iter().filter(|line| line.contains(".kicad_pro")) {
        println!("{file}");
    }
    for problem in &problems {
        println!("{problem}");
    }

    let opened = open_projects(&files);
    if totals[2] == 0 && totals[3] == 0 && opened { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn open_projects(files: &[(Kind, PathBuf)]) -> bool {
    let mut failed = Vec::new();
    let (mut projects, mut opened, mut with_board, mut with_schematic, mut with_neither, mut local_settings) = (0, 0, 0, 0, 0, 0);
    let (mut project_rows, mut missing) = (0, Vec::new());
    let mut global_rows = None;
    for (_, path) in files.iter().filter(|(kind, _)| *kind == Kind::Project) {
        projects += 1;
        match Project::open(path) {
            Ok(project) => {
                opened += 1;
                let board = project.board_file.is_some();
                let schematic = !project.root_schematics.is_empty();
                with_board += usize::from(board);
                with_schematic += usize::from(schematic);
                with_neither += usize::from(!board && !schematic);
                local_settings += usize::from(project.local_settings.is_some());
                let libraries: Vec<_> = project.symbol_libraries().into_iter().chain(project.footprint_libraries()).collect();
                global_rows.get_or_insert_with(|| {
                    let global: Vec<_> = libraries.iter().filter(|l| l.scope == LibraryScope::Global).collect();
                    (global.len(), global.iter().filter(|l| !l.exists && !l.disabled).count())
                });
                for library in libraries.iter().filter(|l| l.scope == LibraryScope::Project) {
                    project_rows += 1;
                    if !library.exists && !library.disabled {
                        missing.push(format!("{}: {} -> {}", path.display(), library.nickname, library.path.display()));
                    }
                }
            }
            Err(error) => failed.push(format!("OPEN FAILED {error}")),
        }
    }
    println!("project-open: {opened}/{projects} opened, {} failed", failed.len());
    println!("  board file found {with_board}, root schematic found {with_schematic}, neither found {with_neither}, .kicad_prl found {local_settings}");
    let (global, global_missing) = global_rows.unwrap_or_default();
    println!("  global library rows {global} (missing on disk {global_missing}); project-scope rows {project_rows} (missing on disk {})", missing.len());
    for line in &failed {
        println!("{line}");
    }
    for line in &missing {
        println!("  MISSING {line}");
    }
    failed.is_empty()
}
