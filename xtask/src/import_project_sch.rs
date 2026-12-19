use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use kelvin_engine::core::project::project_op;
use kelvin_engine::core::Engine;
use kelvin_engine::import::altium::project_files::altium_project_documents;
use kelvin_engine::import::pads::common::{detect_pads_file_type, PadsFileKind};
use serde_json::{json, Value};

use crate::import_cadstar_sch::EXPECTED_ERRORS;
use crate::import_eagle::{kicad_resave, safe_name};
use crate::import_pads_sch::KICAD_REFUSES_ITS_OUTPUT;

fn root(name: &str) -> PathBuf {
    PathBuf::from(env::var(name).unwrap_or_else(|_| panic!("{name} is set in .cargo/local.toml")))
}

const KICAD_NORMALIZES_ON_LOAD: [&str; 2] = ["multislot_test.sch", "text_angle_test.sch"];

type Case = (&'static str, PathBuf, Option<String>);

fn corpus() -> Vec<Case> {
    let reference = root("KELVIN_REF");
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/import");
    let mut files: Vec<Case> = Vec::new();
    let mut altium = Vec::new();
    for dir in ["kicad/qa/data/eeschema/plugins/altium", "kicad/qa/data/pcbnew/plugins/altium"].map(|dir| reference.join(dir)).into_iter().chain([fixtures.join("altium")]) {
        altium_files(&dir, &mut altium);
    }
    files.extend(altium.into_iter().map(|(format, path)| (format, path, None)));
    for dir in [reference.join("kicad/qa/data/pcbnew/plugins/easyeda"), fixtures.join("easyeda")] {
        for path in fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()) {
            if kelvin_engine::import::easyeda::sch::can_read_schematic_file(&path) {
                files.push(("easyeda", path, None));
            }
        }
    }
    for path in fs::read_dir(reference.join("kicad/qa/data/pcbnew/plugins/easyedapro")).into_iter().flatten().flatten().map(|entry| entry.path()) {
        if !kelvin_engine::import::easyedapro::sch::can_read_schematic_file(&path) {
            continue;
        }
        for (id, _) in kelvin_engine::import::easyedapro::sch::schematic_choices(&path).unwrap_or_default() {
            files.push(("easyedapro", path.clone(), Some(id)));
        }
    }
    for (format, dir, pads) in [
        ("cadstar", reference.join("kicad/qa/data/eeschema/io/cadstar"), false),
        ("cadstar", fixtures.join("cadstar"), false),
        ("pads", reference.join("kicad/qa/data/eeschema/plugins/pads"), true),
        ("pads", fixtures.join("padslogic"), true),
    ] {
        for path in fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()) {
            let extension = path.extension().map(|ext| ext.to_string_lossy().to_lowercase()).unwrap_or_default();
            let wanted = if pads {
                ["asc", "txt"].contains(&extension.as_str()) && detect_pads_file_type(&path) == PadsFileKind::SchematicAscii
            } else {
                extension == "csa"
            };
            if wanted {
                files.push((format, path, None));
            }
        }
    }
    for dir in [reference.join("kicad/qa/data/eeschema/io/geda"), reference.join("kicad/qa/data/eeschema/io/geda/ayab")] {
        for path in fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()) {
            if kelvin_engine::import::geda::can_read_schematic_file(&path) {
                files.push(("geda", path, None));
            }
        }
    }
    files.sort();
    files
}

fn altium_files(dir: &Path, files: &mut Vec<(&'static str, PathBuf)>) {
    for path in fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            altium_files(&path, files);
        } else if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("schdoc")) {
            files.push(("altium", path));
        } else if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("prjpcb")) && !altium_project_documents(&path).schematics.is_empty() {
            files.push(("altium", path));
        }
    }
}

fn read_text(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default()
}

fn has_shared_identifiers(text: &str) -> bool {
    let mut seen = std::collections::BTreeSet::new();
    text.lines().filter(|line| line.trim_start().starts_with("(uuid \"")).any(|line| !seen.insert(line.trim().to_string()))
}

fn has_aliased_fields(text: &str) -> bool {
    const MANDATORY: [&str; 5] = ["Reference", "Value", "Footprint", "Datasheet", "Description"];
    text.lines().filter_map(|line| line.trim_start().strip_prefix("(property \"")).filter_map(|rest| rest.split('"').next()).any(|name| {
        !MANDATORY.contains(&name) && MANDATORY.iter().any(|mandatory| mandatory.eq_ignore_ascii_case(name))
    })
}

fn into_args(project: &Path, format: &str, input: &Path, sch_id: Option<&str>) -> Value {
    let mut args = json!({ "project": project, "format": format, "input": input });
    if let Some(id) = sch_id {
        args["sch_id"] = json!(id);
    }
    args
}

fn lines(value: &Value) -> Vec<&str> {
    value.as_array().into_iter().flatten().filter_map(Value::as_str).collect()
}

pub fn run(args: &[&str]) -> ExitCode {
    let filter = match args {
        [] => None,
        [filter] => Some(*filter),
        _ => {
            eprintln!("usage: cargo xtask import-project-sch [filter]");
            return ExitCode::FAILURE;
        }
    };
    let work = root("KELVIN_ORACLE").join(format!("import-project-sch-{}", std::process::id()));
    let (mut passed, mut refused, mut failed) = (0, 0, 0);
    for (format, input, sch_id) in corpus() {
        let file_name = input.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
        let name = match &sch_id {
            Some(id) => format!("{file_name}#{id}"),
            None => file_name,
        };
        if filter.is_some_and(|f| !name.contains(f)) {
            continue;
        }
        let private = work.join(safe_name(&format!("{format}-{name}")));
        let _ = fs::remove_dir_all(&private);
        let project_file = private.join("imported").join("project.kicad_pro");
        let mut args = json!({ "format": format, "input": input, "path": project_file, "create_folder": false });
        if let Some(id) = &sch_id {
            args["sch_id"] = json!(id);
        }
        let imported = if format == "geda" {
            project_op("project.new", &json!({ "path": project_file, "create_folder": false }))
                .and_then(|_| project_op("project.import_schematic", &into_args(&project_file, format, &input, None)))
        } else {
            project_op("project.import", &args)
        };
        let result = match imported {
            Ok(result) => result,
            Err(error) => {
                if EXPECTED_ERRORS.iter().any(|(file, _)| *file == name) {
                    refused += 1;
                    println!("{name}: refused as KiCad's loader refuses it: {error}");
                } else {
                    failed += 1;
                    println!("{name}: FAIL: the import fails: {error}");
                }
                continue;
            }
        };
        let mut problems = Vec::new();
        let mut shared = 0;
        let harness_sheets = lines(&result["log"]).iter().any(|line| line.contains("signal harness"));
        let refuses_own_page = KICAD_REFUSES_ITS_OUTPUT.contains(&name.as_str());
        let pages: Vec<PathBuf> = lines(&result["schematics"]).into_iter().map(PathBuf::from).collect();
        if !refuses_own_page && !KICAD_NORMALIZES_ON_LOAD.contains(&name.as_str()) {
            let resave = private.join("kicad-resave");
            for (index, page) in pages.iter().enumerate() {
                let page_name = page.file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
                let text = read_text(page);
                if has_shared_identifiers(&text) || has_aliased_fields(&text) {
                    shared += 1;
                    continue;
                }
                let expected: String = text.lines().filter(|line| *line != "\t(embedded_fonts no)").map(|line| format!("{line}\n")).collect();
                let dir = resave.join(format!("sch-{index}"));
                fs::create_dir_all(&dir).expect("create a private directory");
                fs::write(dir.join("project.kicad_pro"), "{}\n").expect("write the project file");
                problems.extend(kicad_resave("sch", &dir, &page_name, &text, &expected));
            }
        }
        if let Some(library) = result["symbol_library"].as_str() {
            let text = read_text(Path::new(library));
            let file = Path::new(library).file_name().and_then(|n| n.to_str()).unwrap_or_default().to_string();
            problems.extend(kicad_resave("sym", &private.join("kicad-resave").join("sym"), &file, &text, &text));
        }
        if !read_text(&project_file).contains("top_level_sheets") {
            problems.push("the project file has no top_level_sheets".to_string());
        }
        let names_empty_sheet = |file: &Path| read_text(file).contains("\"page_layout_descr_file\": \"empty.kicad_wks\"");
        if names_empty_sheet(&project_file) || project_file.with_file_name("empty.kicad_wks").exists() {
            problems.push("the import writes the empty drawing sheet, which KiCad writes at the next save".to_string());
        }
        match Engine::open(&project_file) {
            Ok(mut engine) => {
                problems.extend(engine.load_errors().into_iter().filter(|error| !refuses_own_page && !(harness_sheets && error.contains("cannot find the file"))).map(|error| format!("Kelvin opens the project with an error: {error}")));
                engine.use_empty_drawing_sheet();
                match engine.save() {
                    Ok(_) if names_empty_sheet(&project_file) && read_text(&project_file.with_file_name("empty.kicad_wks")) == kelvin_engine::project::drawing_sheet::EMPTY_DRAWING_SHEET => {}
                    Ok(_) => problems.push("the save after the import does not write the project key and the empty drawing sheet".to_string()),
                    Err(error) => problems.push(format!("the save after the import fails: {error}")),
                }
            }
            Err(error) => problems.push(format!("Kelvin cannot open the project: {error}")),
        }
        if result["log_text"].as_str() != Some(lines(&result["log"]).join("\n").as_str()) {
            problems.push("log_text is not the log lines joined".to_string());
        }

        let open = private.join("open").join("open.kicad_pro");
        match project_op("project.new", &json!({ "path": open, "create_folder": false })) {
            Err(error) => problems.push(format!("project.new fails: {error}")),
            Ok(_) => match project_op("project.import_schematic", &into_args(&open, format, &input, sch_id.as_deref())) {
                Err(error) => problems.push(format!("project.import_schematic fails: {error}")),
                Ok(into) => {
                    let without_relink = |value: &Value| {
                        lines(value)
                            .into_iter()
                            .filter(|line| !line.contains("imported footprint assignment(s) to library") && !line.contains("not found; substituting") && !line.starts_with("Error loading PCB"))
                            .count()
                    };
                    if lines(&into["schematics"]).len() != pages.len() || without_relink(&into["log"]) != without_relink(&result["log"]) {
                        problems.push(format!(
                            "the import into the project writes {} pages and {} log lines, the project import {} and {}",
                            lines(&into["schematics"]).len(),
                            without_relink(&into["log"]),
                            pages.len(),
                            without_relink(&result["log"])
                        ));                    }
                    match Engine::open(&open) {
                        Ok(engine) => problems.extend(engine.load_errors().into_iter().filter(|error| !refuses_own_page && !(harness_sheets && error.contains("cannot find the file"))).map(|error| format!("Kelvin opens the open project with an error: {error}"))),
                        Err(error) => problems.push(format!("Kelvin cannot open the open project: {error}")),
                    }
                    let first = into["schematics"][0].as_str().unwrap_or_default();
                    let is_project = input.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("prjpcb"));
                    if !is_project && Path::new(first).file_name().and_then(|n| n.to_str()) != Some("open.kicad_sch") {
                        problems.push(format!("the root page is {first}, not open.kicad_sch"));
                    }
                }
            },
        }

        if problems.is_empty() {
            passed += 1;
            println!(
                "{name}: pass; pages {}, library {}, log lines {}, pages with shared identifiers {shared}",
                pages.len(),
                result["symbol_library"].as_str().is_some(),
                lines(&result["log"]).len()
            );
        } else {
            failed += 1;
            println!("{name}: FAIL");
            for problem in problems {
                println!("  {problem}");
            }
        }
    }
    let _ = fs::remove_dir_all(&work);
    println!("import-project-sch: {passed} pass, {refused} refused as KiCad refuses, {failed} failed");
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
