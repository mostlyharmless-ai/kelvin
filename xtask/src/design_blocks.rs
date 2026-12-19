use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};
use std::{env, fs};

use kelvin_engine::core::{Call, Engine};
use serde_json::{Value, json};

use crate::oracle_run::run_logged;
use crate::netlist::first_difference;
use crate::sch::make_writable;
use crate::sch_edit::upgrade_view;

const BOARDS: &[&str] = &[
    "demos/pic_programmer/pic_programmer.kicad_pcb",
    "demos/video/video.kicad_pcb",
    "demos/kit-dev-coldfire-xilinx_5213/kit-dev-coldfire-xilinx_5213.kicad_pcb",
    "demos/ecc83/ecc83-pp.kicad_pcb",
    "demos/interf_u/interf_u.kicad_pcb",
    "demos/multichannel/multichannel_mixer.kicad_pcb",
    "demos/stickhub/StickHub.kicad_pcb",
    "demos/cm5_minima/CM5_MINIMA_3.kicad_pcb",
    "demos/microwave/microwave.kicad_pcb",
];

const SELECTIONS: &[&str] = &["footprints", "tracks", "drawings", "zones", "groups", "all"];

const SHEETS: &[&str] = &[
    "demos/interf_u/interf_u.kicad_sch",
    "demos/ecc83/ecc83-pp.kicad_sch",
    "demos/sonde xilinx/sonde xilinx.kicad_sch",
    "demos/stickhub/StickHub.kicad_sch",
];

const ORACLE: &str = include_str!("design_blocks_oracle.py");

#[derive(Default)]
struct Tally {
    equal: usize,
    different: usize,
    failed: usize,
    skipped: usize,
}

impl Tally {
    fn compare(&mut self, case: &str, kelvin: &str, kicad: &str) {
        match first_difference(kelvin, kicad) {
            None => self.equal += 1,
            Some(difference) => {
                self.different += 1;
                println!("DIFFERENT {case}: {difference}");
            }
        }
    }

    fn fail(&mut self, case: &str, error: String) {
        self.failed += 1;
        println!("FAILED {case}: {error}");
    }
}

pub(crate) fn copy_project(source: &Path, dir: &Path) -> Result<PathBuf, String> {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let folder = source.parent().ok_or("a corpus file has a folder")?;
    let other = if source.extension().is_some_and(|extension| extension == "kicad_pcb") { "kicad_sch" } else { "kicad_pcb" };
    for entry in fs::read_dir(folder).map_err(|error| error.to_string())?.flatten() {
        let path = entry.path();
        if path.is_file() && path.extension().is_none_or(|extension| extension != other) {
            let copy = dir.join(entry.file_name());
            fs::copy(&path, &copy).map_err(|error| format!("{}: {error}", path.display()))?;
            make_writable(&copy)?;
        }
    }
    let stem = source.file_stem().ok_or("a corpus file has a name")?.to_string_lossy().into_owned();
    let pro = dir.join(format!("{stem}.kicad_pro"));
    if !pro.exists() {
        fs::write(&pro, "{}\n").map_err(|error| error.to_string())?;
    }
    Ok(dir.join(source.file_name().ok_or("a corpus file has a name")?))
}

fn open_with_library(file: &Path) -> Result<Engine, String> {
    let mut engine = Engine::open(&file.with_extension("kicad_pro")).map_err(|error| error.to_string())?;
    apply(&mut engine, "design_block.create_library", json!({ "path": "Blocks.kicad_blocks", "description": "gate" }))?;
    Ok(engine)
}

fn apply(engine: &mut Engine, command: &str, args: Value) -> Result<(), String> {
    engine.apply_batch(&[Call { command: command.to_string(), args }]).map(drop).map_err(|error| format!("{command}: {error}"))
}

fn block_file(project: &Path, name: &str, extension: &str) -> PathBuf {
    project.parent().expect("a project file has a folder").join("Blocks.kicad_blocks").join(format!("{name}.kicad_block")).join(format!("{name}.{extension}"))
}

fn read(path: &Path) -> Result<String, String> {
    fs::read_to_string(path).map(|text| text.replace("\r\n", "\n")).map_err(|error| format!("{}: {error}", path.display()))
}

fn kicad_cli(args: &[&str], file: &Path) -> Result<(), String> {
    let mut command = crate::kicad_cli::command();
    command.args(args).arg(file);
    run_oracle(&mut command, file, CLI_LIMIT).map(drop)
}

const CLI_LIMIT: Duration = Duration::from_secs(600);

fn run_oracle(command: &mut Command, file: &Path, limit: Duration) -> Result<String, String> {
    let output = run_logged(command, &file.with_extension("log"), limit).map_err(|reason| format!("the kicad oracle {reason}"))?;
    if fs::metadata(file).is_ok_and(|meta| meta.len() > 0) { Ok(output) } else { Err(format!("the kicad oracle ended with exit code 0 and left {} missing or empty", file.display())) }
}

fn kicad_python() -> Result<PathBuf, String> {
    Ok(crate::kicad_cli::python_program())
}

fn mask_new_ids(text: &str, source_ids: &BTreeSet<String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    for (at, id) in quoted_ids(text) {
        if at >= copied && !source_ids.contains(id) {
            out.push_str(&text[copied..at]);
            out.push_str("<new>");
            copied = at + id.len();
        }
    }
    out.push_str(&text[copied..]);
    out
}

fn quoted_ids(text: &str) -> impl Iterator<Item = (usize, &str)> {
    text.match_indices('"').filter_map(|(at, _)| {
        let id = text.get(at + 1..at + 37).filter(|id| is_id(id))?;
        text[at + 37..].starts_with('"').then_some((at + 1, id))
    })
}

fn is_id(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(at, c)| if matches!(at, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

fn ids_of(text: &str) -> BTreeSet<String> {
    quoted_ids(text).map(|(_, id)| id.to_string()).collect()
}

fn board_case(rel: &str, root: &Path, tally: &mut Tally) -> Result<(), String> {
    let source = crate::fs_util::kicad_ref().join(rel);
    let stem = source.file_stem().expect("a board has a name").to_string_lossy().into_owned();
    let board = copy_project(&source, &root.join("kelvin").join(&stem).join("board"))?;
    let mut engine = open_with_library(&board)?;
    apply(&mut engine, "design_block.save_board", json!({ "library": "Blocks", "name": "board" }))?;
    let kelvin = read(&block_file(&board, "board", "kicad_pcb"))?;
    let expected = copy_project(&source, &root.join("kicad").join(&stem).join("board"))?;
    kicad_cli(&["pcb", "upgrade", "--force"], &expected)?;
    tally.compare(&format!("{stem} board"), &kelvin, &read(&expected)?);
    Ok(())
}

fn selection_case(rel: &str, selection: &str, root: &Path, tally: &mut Tally) -> Result<(), String> {
    let source = crate::fs_util::kicad_ref().join(rel);
    let stem = source.file_stem().expect("a board has a name").to_string_lossy().into_owned();
    let kicad_dir = root.join("kicad").join(&stem).join(selection);
    let copy = copy_project(&source, &kicad_dir)?;
    let script = root.join("design_blocks_oracle.py");
    fs::write(&script, ORACLE).map_err(|error| error.to_string())?;
    let out = kicad_dir.join("block.kicad_pcb");
    let mut command = Command::new(kicad_python()?);
    command.arg(&script).arg(&copy).arg(selection).arg(&out);
    let output = run_logged(&mut command, &kicad_dir.join("oracle.log"), CLI_LIMIT).map_err(|reason| format!("the pcbnew oracle {reason}"))?;
    let ids: Vec<&str> = output.lines().map(str::trim).filter(|line| is_id(line)).collect();
    if ids.is_empty() {
        tally.skipped += 1;
        return Ok(());
    }
    let board = copy_project(&source, &root.join("kelvin").join(&stem).join(selection))?;
    let mut engine = open_with_library(&board)?;
    apply(&mut engine, "design_block.save_selection", json!({ "ids": ids, "library": "Blocks", "name": selection }))?;
    let source_ids = ids_of(&fs::read_to_string(&source).map_err(|error| error.to_string())?);
    let kelvin = mask_new_ids(&read(&block_file(&board, selection, "kicad_pcb"))?, &source_ids);
    let kicad = mask_new_ids(&read(&out)?, &source_ids);
    tally.compare(&format!("{stem} {selection}"), &kelvin, &kicad);
    Ok(())
}

fn sheet_case(rel: &str, root: &Path, tally: &mut Tally) -> Result<(), String> {
    let source = crate::fs_util::kicad_ref().join(rel);
    let stem = source.file_stem().expect("a schematic has a name").to_string_lossy().into_owned();
    let schematic = copy_project(&source, &root.join("kelvin").join(&stem).join("sheet"))?;
    let mut engine = open_with_library(&schematic)?;
    let summary = engine.query("summary", &json!({})).map_err(|error| error.to_string())?;
    let sheet = summary["sheets"][0]["path"].as_str().ok_or("the schematic has no sheet")?.to_string();
    apply(&mut engine, "design_block.save_sheet", json!({ "sheet": sheet, "library": "Blocks", "name": "sheet" }))?;
    let kelvin = read(&block_file(&schematic, "sheet", "kicad_sch"))?;
    let expected = copy_project(&source, &root.join("kicad").join(&stem).join("sheet"))?;
    kicad_cli(&["sch", "upgrade", "--force"], &expected)?;
    tally.compare(&format!("{stem} sheet"), &upgrade_view(&kelvin), &read(&expected)?);
    Ok(())
}

pub fn gate() -> ExitCode {
    let root = env::var_os("KELVIN_DESIGN_BLOCKS").map_or_else(|| crate::fs_util::data_dir("design-blocks/gate"), PathBuf::from);
    let started = Instant::now();
    let mut tally = Tally::default();
    for rel in BOARDS {
        if let Err(error) = board_case(rel, &root, &mut tally) {
            tally.fail(&format!("{rel} board"), error);
        }
        for selection in SELECTIONS {
            if let Err(error) = selection_case(rel, selection, &root, &mut tally) {
                tally.fail(&format!("{rel} {selection}"), error);
            }
        }
    }
    for rel in SHEETS {
        if let Err(error) = sheet_case(rel, &root, &mut tally) {
            tally.fail(&format!("{rel} sheet"), error);
        }
    }
    println!(
        "design-blocks: equal {}, different {}, failed {}, empty selections {}, {:.0} s",
        tally.equal,
        tally.different,
        tally.failed,
        tally.skipped,
        started.elapsed().as_secs_f64()
    );
    println!("{}", crate::oracle_run::child_process_line());
    if tally.different == 0 && tally.failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

