use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs};

use kelvin_engine::core::{Call, Engine};
use kelvin_engine::sch::screen::SchItem;
use serde_json::{Value, json};

use crate::netlist::{first_difference, normalize};
use crate::plot::{Class, compare_file};

fn variants_oracle() -> PathBuf {
    crate::fs_util::oracle_dir("variants")
}

const SCHEMATICS: [&str; 5] = [
    "qa/data/eeschema/variants/variants.kicad_sch",
    "qa/data/eeschema/issue24217/issue24217.kicad_sch",
    "qa/data/eeschema/issue22938/issue22938.kicad_sch",
    "qa/data/cli/variants/variants.kicad_sch",
    "qa/data/pcbnew/variant_test/variant_test.kicad_sch",
];

const BOARDS: [&str; 2] = ["qa/data/eeschema/variants/variants.kicad_pcb", "qa/data/pcbnew/variant_test/variant_test.kicad_pcb"];

const NETLIST_FORMATS: [(&str, &str); 6] =
    [("kicadsexpr", "net"), ("kicadxml", "xml"), ("orcadpcb2", "net"), ("cadstar", "frp"), ("pads", "asc"), ("allegro", "txt")];

const UNKNOWN_VARIANT: &str = "NoSuchVariant";

const SCRIPTED: [&str; 3] =
    ["demos/complex_hierarchy/complex_hierarchy.kicad_pro", "demos/pic_programmer/pic_programmer.kicad_pro", "demos/ecc83/ecc83-pp.kicad_pro"];

#[derive(Clone, Copy)]
enum Output {
    Text,
    Dir(&'static str),
}

struct Case {
    name: String,
    args: Vec<String>,
    output: Output,
}

fn reference() -> PathBuf {
    PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set")).join("kicad")
}

fn slug(variant: &str) -> String {
    if variant.is_empty() { "default".to_string() } else { variant.replace(|c: char| !c.is_ascii_alphanumeric(), "_") }
}

fn work_copy(relative: &str) -> Result<PathBuf, String> {
    copy_into("work", relative)
}

fn copy_into(tree: &str, relative: &str) -> Result<PathBuf, String> {
    let source_dir = reference().join(relative).parent().expect("a corpus file has a directory").to_path_buf();
    let dir_name = Path::new(relative).parent().expect("a corpus file has a directory");
    let work_dir = variants_oracle().join(tree).join(dir_name);
    if !work_dir.join(".copied").exists() {
        fs::create_dir_all(&work_dir).map_err(|e| e.to_string())?;
        for entry in fs::read_dir(&source_dir).map_err(|e| e.to_string())?.flatten() {
            if entry.path().is_file() {
                let copy = work_dir.join(entry.file_name());
                fs::copy(entry.path(), &copy).map_err(|e| e.to_string())?;
                let mut permissions = fs::metadata(&copy).map_err(|e| e.to_string())?.permissions();
                #[allow(clippy::permissions_set_readonly_false)]
                permissions.set_readonly(false);
                fs::set_permissions(&copy, permissions).map_err(|e| e.to_string())?;
            }
        }
        fs::write(work_dir.join(".copied"), "").map_err(|e| e.to_string())?;
    }
    Ok(work_dir.join(Path::new(relative).file_name().expect("a corpus path names a file")))
}

fn scripted_copy(project: &str) -> Result<(PathBuf, PathBuf), String> {
    let project_file = copy_into("scripted", project)?;
    let marker = project_file.with_file_name(".scripted");
    if !marker.exists() {
        let mut engine = Engine::open(&project_file).map_err(|error| format!("{error:?}"))?;
        let calls = script(&engine);
        engine.apply_batch(&calls).map_err(|error| format!("{error:?}"))?;
        engine.save().map_err(|error| format!("{error:?}"))?;
        fs::write(&marker, serde_json::to_string_pretty(&calls.iter().map(|c| json!({ "command": c.command, "args": c.args })).collect::<Vec<_>>()).unwrap())
            .map_err(|e| e.to_string())?;
    }
    let engine = Engine::open(&project_file).map_err(|error| format!("{error:?}"))?;
    let schematic = engine.design().schematic.as_ref().map(|s| s.screens[s.top_levels[0].screen].file.clone()).ok_or("no schematic")?;
    let board = engine.design().board.as_ref().map(|(file, _)| file.clone()).ok_or("no board")?;
    Ok((schematic, board))
}

fn call(command: &str, args: Value) -> Call {
    Call { command: command.to_string(), args }
}

fn script(engine: &Engine) -> Vec<Call> {
    let design = engine.design();
    let mut calls = vec![
        call("variant.add", json!({ "editor": "schematic", "name": "Lite", "description": "Scripted lite build" })),
        call("variant.add", json!({ "editor": "schematic", "name": "Full" })),
        call("variant.add", json!({ "editor": "board", "name": "Lite", "description": "Scripted lite board" })),
    ];
    let schematic = design.schematic();
    let mut picks = Vec::new();
    for entry in &schematic.hierarchy {
        let symbols = schematic.screens[entry.screen].screen.items.iter().filter_map(|item| match item {
            SchItem::Symbol(symbol) if symbol.instance(&entry.path).is_some_and(|i| !i.reference.starts_with('#')) => Some(symbol.uuid),
            _ => None,
        });
        picks.extend(symbols.take(2).map(|uuid| (uuid.to_string(), entry.path.as_string())));
    }
    let lite: [(&str, Value); 4] = [
        ("attribute", json!({ "attribute": "dnp", "value": true })),
        ("attribute", json!({ "attribute": "exclude_from_bom", "value": true })),
        ("field", json!({ "field": "Value", "text": "LITE-VALUE" })),
        ("attribute", json!({ "attribute": "exclude_from_sim", "value": true })),
    ];
    let full: [(&str, Value); 3] = [
        ("field", json!({ "field": "Value", "text": "FULL ${VARIANT}" })),
        ("field", json!({ "field": "Footprint", "text": "Resistor_SMD:R_0603_1608Metric" })),
        ("attribute", json!({ "attribute": "exclude_from_board", "value": true })),
    ];
    for (variant, edits) in [("Lite", &lite[..]), ("Full", &full[..])] {
        for ((id, path), (kind, edit)) in picks.iter().zip(edits.iter()) {
            let mut args = edit.clone();
            args["id"] = json!(id);
            args["variant"] = json!(variant);
            args["sheet_path"] = json!(path);
            calls.push(call(if *kind == "field" { "variant.set_field" } else { "variant.set_attribute" }, args));
        }
    }
    if let Some((sheet, parent)) = schematic.hierarchy.iter().find_map(|entry| {
        schematic.screens[entry.screen].screen.items.iter().find_map(|item| match item {
            SchItem::Sheet(sheet) => Some((sheet.uuid, entry.path.as_string())),
            _ => None,
        })
    }) {
        calls.push(call("variant.set_attribute", json!({ "id": sheet.to_string(), "variant": "Lite", "attribute": "dnp", "value": true, "sheet_path": parent })));
    }
    let footprints: Vec<String> = design.pcb().footprints.iter().take(4).map(|fp| fp.uuid.to_string()).collect();
    let board_edits = [
        call("variant.set_attribute", json!({ "attribute": "dnp", "value": true })),
        call("variant.set_attribute", json!({ "attribute": "exclude_from_bom", "value": true })),
        call("variant.set_attribute", json!({ "attribute": "exclude_from_pos_files", "value": true })),
        call("variant.set_field", json!({ "field": "Value", "text": "LITE-FP" })),
    ];
    for (id, mut edit) in footprints.into_iter().zip(board_edits) {
        edit.args["id"] = json!(id);
        edit.args["variant"] = json!("Lite");
        calls.push(edit);
    }
    calls
}

fn variant_args(variants: &[&str]) -> Vec<String> {
    variants.iter().filter(|v| !v.is_empty()).flat_map(|v| ["--variant".to_string(), v.to_string()]).collect()
}

fn schematic_cases(variants: &[String]) -> Vec<Case> {
    let mut cases = Vec::new();
    for variant in variants {
        let selected = variant_args(&[variant]);
        for (format, extension) in NETLIST_FORMATS {
            let mut args = vec!["sch", "export", "netlist", "--format", format].into_iter().map(String::from).collect::<Vec<_>>();
            args.extend(selected.clone());
            args.extend(["-o".to_string(), format!("{{out}}/netlist.{extension}"), "{in}".to_string()]);
            cases.push(Case { name: format!("{}/netlist-{format}", slug(variant)), args, output: Output::Text });
        }
        let mut args: Vec<String> = ["sch", "export", "svg"].into_iter().map(String::from).collect();
        args.extend(selected.clone());
        args.extend(["-o".to_string(), "{out}".to_string(), "{in}".to_string()]);
        cases.push(Case { name: format!("{}/svg", slug(variant)), args, output: Output::Dir("svg") });
        let mut args: Vec<String> = ["sch", "export", "bom"].into_iter().map(String::from).collect();
        args.extend(selected);
        args.extend(["-o".to_string(), "{out}/bom.csv".to_string(), "{in}".to_string()]);
        cases.push(Case { name: format!("{}/bom", slug(variant)), args, output: Output::Text });
    }
    if let [first, second, ..] = variants.iter().filter(|v| !v.is_empty() && *v != UNKNOWN_VARIANT).collect::<Vec<_>>().as_slice() {
        let mut args: Vec<String> = ["sch", "export", "netlist"].into_iter().map(String::from).collect();
        args.extend(variant_args(&[first, second]));
        args.extend(["-o".to_string(), "{out}/netlist.net".to_string(), "{in}".to_string()]);
        cases.push(Case { name: "two-variants/netlist-without-placeholder".to_string(), args, output: Output::Text });
        let mut args: Vec<String> = ["sch", "export", "netlist"].into_iter().map(String::from).collect();
        args.extend(variant_args(&[first, second]));
        args.extend(["-o".to_string(), "{out}/netlist-${VARIANT}.net".to_string(), "{in}".to_string()]);
        cases.push(Case { name: "two-variants/netlist-placeholder".to_string(), args, output: Output::Dir("net") });
    }
    cases
}

fn board_cases(variants: &[String]) -> Vec<Case> {
    let mut cases = Vec::new();
    for variant in variants {
        let selected = variant_args(&[variant]);
        for (name, extra) in [("pos-ascii", vec!["--format", "ascii"]), ("pos-csv-exclude-dnp", vec!["--format", "csv", "--exclude-dnp"])] {
            let mut args: Vec<String> = ["pcb", "export", "pos", "--side", "both", "--units", "mm"].into_iter().map(String::from).collect();
            args.extend(extra.into_iter().map(String::from));
            args.extend(selected.clone());
            args.extend(["-o".to_string(), "{out}/board.pos".to_string(), "{in}".to_string()]);
            cases.push(Case { name: format!("{}/{name}", slug(variant)), args, output: Output::Text });
        }
        let mut args: Vec<String> = ["pcb", "export", "svg", "--layers", "F.Fab,F.SilkS", "--mode-single"].into_iter().map(String::from).collect();
        args.extend(selected);
        args.extend(["-o".to_string(), "{out}/board.svg".to_string(), "{in}".to_string()]);
        cases.push(Case { name: format!("{}/svg-fab", slug(variant)), args, output: Output::Dir("svg") });
    }
    cases
}

fn expand(args: &[String], input: &Path, out: &Path) -> Vec<String> {
    let (input, out) = (input.to_string_lossy().replace('\\', "/"), out.to_string_lossy().replace('\\', "/"));
    args.iter().map(|arg| arg.replace("{in}", &input).replace("{out}", &out)).collect()
}

fn oracle(case: &Case, input: &Path, dir: &Path) -> Result<Option<i32>, String> {
    let status_file = dir.join(".status");
    if let Ok(status) = fs::read_to_string(&status_file) {
        return Ok(status.trim().parse().ok());
    }
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let log = dir.parent().expect("a case directory has a parent").join(format!("{}.log", dir.file_name().unwrap().to_string_lossy()));
    let file = fs::File::create(&log).map_err(|e| e.to_string())?;
    let copy = file.try_clone().map_err(|e| e.to_string())?;
    let mut child = crate::kicad_cli::command()
        .args(expand(&case.args, input, dir))
        .stdin(Stdio::null())
        .stdout(file)
        .stderr(copy)
        .spawn()
        .map_err(|e| e.to_string())?;
    let started = Instant::now();
    let code = loop {
        if let Some(status) = child.try_wait().map_err(|e| e.to_string())? {
            break Some(status.code().unwrap_or(-1));
        }
        if started.elapsed() > Duration::from_secs(600) {
            let _ = child.kill();
            let _ = child.wait();
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    fs::write(&status_file, code.map_or("timeout".to_string(), |c| c.to_string())).map_err(|e| e.to_string())?;
    Ok(code)
}

fn outputs(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(at) = pending.pop() {
        for entry in fs::read_dir(&at).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if entry.file_name() != ".status" {
                found.push(path.strip_prefix(dir).unwrap().to_string_lossy().replace('\\', "/"));
            }
        }
    }
    found.sort();
    found
}

const ALLEGRO_DEVICES: &str = "devices/";

fn read_text(dir: &Path, name: &str) -> String {
    let text = fs::read(dir.join(name)).map(|b| String::from_utf8_lossy(&b).replace("\r\n", "\n")).unwrap_or_default();
    let text = normalize(&text.replace(kelvin_engine::pcb::export::BUILD_VERSION, "10.0.8"), dir);
    text.lines().map(|line| format!("{}\n", mask_design_paths(&mask_design_paths(line, ".kicad_sch"), ".kicad_pcb"))).collect()
}

fn mask_design_paths(line: &str, extension: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(at) = rest.find(extension) {
        let head = &rest[..at + extension.len()];
        let drive = head.char_indices().rev().find(|&(i, c)| c.is_ascii_alphabetic() && head[i + 1..].starts_with(':'));
        match drive {
            Some((i, _)) => {
                out.push_str(&head[..i]);
                out.push_str("<ROOT>/");
                out.push_str(head.rsplit(['/', '\\']).next().unwrap_or(head));
            }
            None => out.push_str(head),
        }
        rest = &rest[head.len()..];
    }
    out.push_str(rest);
    out
}

fn compare_outputs(case: &Case, ours: &Path, theirs: &Path) -> Result<(), String> {
    let listed = |dir: &Path| outputs(dir).into_iter().filter(|name| !name.starts_with(ALLEGRO_DEVICES)).collect::<Vec<_>>();
    let (our_files, their_files) = (listed(ours), listed(theirs));
    if our_files != their_files {
        return Err(format!("files: kicad {their_files:?}, kelvin {our_files:?}"));
    }
    for name in &their_files {
        let result = match case.output {
            Output::Dir("svg") if name.ends_with(".svg") => match compare_file(&ours.join(name), &theirs.join(name), "svg") {
                (Class::Equal, _) => None,
                (class, detail) => Some(format!("{class:?} {detail}")),
            },
            Output::Text | Output::Dir(_) => first_difference(&read_text(ours, name), &read_text(theirs, name)),
        };
        if let Some(reason) = result {
            return Err(format!("{name}: {reason}"));
        }
    }
    Ok(())
}

#[derive(Default)]
struct Tally {
    equal: usize,
    different: Vec<String>,
    kicad_failed: Vec<String>,
}

fn schematic_variants(input: &Path) -> Vec<String> {
    let mut names = vec![String::new()];
    if let Ok(loaded) = kelvin_engine::sch::eeschema_helpers::load_schematic(input) {
        names.extend(loaded.schematic.variants.names.iter().cloned());
    }
    names.push(UNKNOWN_VARIANT.to_string());
    names
}

fn board_variants(input: &Path) -> Vec<String> {
    let mut names = vec![String::new()];
    if let Some(board) = fs::read_to_string(input).ok().and_then(|text| kelvin_engine::pcb::parse_board(&text).ok()) {
        names.extend(board.variants.iter().map(|variant| variant.name.clone()));
    }
    names.push(UNKNOWN_VARIANT.to_string());
    names
}

pub fn compare(args: &[&str]) -> ExitCode {
    let filter = args.first().copied();
    let mut tally = Tally::default();
    let mut projects: Vec<(String, PathBuf, Vec<Case>)> = Vec::new();
    for (relative, schematic) in SCHEMATICS.iter().map(|r| (*r, true)).chain(BOARDS.iter().map(|r| (*r, false))) {
        if filter.is_some_and(|f| !relative.contains(f)) {
            continue;
        }
        match work_copy(relative) {
            Ok(input) => {
                let cases = if schematic { schematic_cases(&schematic_variants(&input)) } else { board_cases(&board_variants(&input)) };
                projects.push((relative.to_string(), input, cases));
            }
            Err(error) => println!("COPY {relative}: {error}"),
        }
    }
    for project in SCRIPTED.iter().filter(|project| filter.is_none_or(|f| project.contains(f) || f == "scripted")) {
        match scripted_copy(project) {
            Ok((schematic, board)) => {
                let label = |file: &Path| format!("scripted/{}", Path::new(project).with_file_name(file.file_name().unwrap()).to_string_lossy().replace('\\', "/"));
                projects.push((label(&schematic), schematic.clone(), schematic_cases(&schematic_variants(&schematic))));
                projects.push((label(&board), board.clone(), board_cases(&board_variants(&board))));
            }
            Err(error) => println!("SCRIPT {project}: {error}"),
        }
    }
    for (relative, input, cases) in &projects {
        let stem = Path::new(relative).with_extension("").to_string_lossy().replace('\\', "/");
        let kind = Path::new(relative).extension().unwrap().to_string_lossy().into_owned();
        println!("{relative}: {} cases", cases.len());
        for case in cases {
            let label = format!("{relative} {}", case.name);
            let theirs = variants_oracle().join("kicad").join(&stem).join(&kind).join(&case.name);
            let ours = variants_oracle().join("kelvin").join(&stem).join(&kind).join(&case.name);
            let code = match oracle(case, &input, &theirs) {
                Ok(Some(code)) => code,
                Ok(None) => {
                    tally.kicad_failed.push(format!("{label}: timed out"));
                    continue;
                }
                Err(error) => {
                    tally.kicad_failed.push(format!("{label}: {error}"));
                    continue;
                }
            };
            let _ = fs::remove_dir_all(&ours);
            fs::create_dir_all(&ours).expect("the output directory can be made");
            let mut argv = vec!["kelvin".to_string()];
            argv.extend(expand(&case.args, &input, &ours));
            let outcome = super::execute_in_reference(&argv).unwrap_or_else(|panic| std::panic::resume_unwind(panic));
            let result = if outcome.code != code {
                Err(format!("exit code: kicad {code}, kelvin {} {}", outcome.code, outcome.stderr.trim()))
            } else {
                compare_outputs(case, &ours, &theirs)
            };
            match result {
                Ok(()) => tally.equal += 1,
                Err(reason) => tally.different.push(format!("{label}: {reason}")),
            }
        }
    }
    for line in &tally.different {
        println!("  DIFF {line}");
    }
    for line in &tally.kicad_failed {
        println!("  KICAD {line}");
    }
    println!("variants: equal {}, different {}, kicad failed {}", tally.equal, tally.different.len(), tally.kicad_failed.len());
    if tally.different.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
