use std::collections::{BTreeSet, HashSet};
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use kelvin_engine::core::{DocId, Engine};
use kelvin_engine::pcb;
use serde_json::Value;

use crate::pcb::{CURRENT_VERSION, KICAD, OracleError, mask_new_uuids, same_but_pointer_order, upgraded_with, uuids};
use crate::oracle_run::run_child;

const SAVE_SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/pcbnew/save_board_project.py");
const PYTHON_LIMIT: Duration = Duration::from_secs(600);
const PROJECT_FILES: [&str; 2] = ["kicad_pro", "kicad_prl"];

#[derive(Default)]
struct Tally {
    same: [usize; 2],
    different: [Vec<(String, String)>; 2],
    rejected: usize,
    errors: Vec<(String, String)>,
    kept: usize,
    lost: Vec<(String, String)>,
    created: usize,
    skipped: usize,
    project_same: [usize; 2],
    project_different: Vec<(String, String)>,
    project_no_oracle: Vec<(String, String)>,
}

struct Checked {
    with_project: bool,
    text: Result<(), String>,
    legacy: Option<Result<(), String>>,
    created: bool,
    projects: Result<Vec<(usize, Result<(), String>)>, String>,
}

pub fn run(filter: Option<&str>) -> ExitCode {
    let oracle_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("upgrade/pcb-io");
    let work_root = env::temp_dir().join(format!("kelvin-pcb-open-save-{}", std::process::id()));
    let mut tally = Tally::default();
    for path in super::corpus(&["kicad_pcb"]) {
        let relative = path.strip_prefix(crate::fs_util::kicad_ref()).unwrap_or(&path).to_path_buf();
        let display = relative.to_string_lossy().replace('\\', "/");
        if filter.is_some_and(|f| !display.contains(f)) {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else {
            tally.errors.push((display, "unreadable".into()));
            continue;
        };
        let source = String::from_utf8_lossy(&bytes).replace("\r\n", "\n");
        if source.contains(CURRENT_VERSION) || !source.trim_start().starts_with("(kicad_pcb") {
            tally.skipped += 1;
            continue;
        }
        let work = work_root.join(&relative);
        match check(&path, &relative, &source, &work, &oracle_root) {
            Ok(None) => tally.rejected += 1,
            Ok(Some(checked)) => {
                let kind = usize::from(!checked.with_project);
                match checked.text {
                    Ok(()) => tally.same[kind] += 1,
                    Err(reason) => tally.different[kind].push((display.clone(), reason)),
                }
                tally.created += usize::from(checked.created);
                match checked.legacy {
                    None => {}
                    Some(Ok(())) => tally.kept += 1,
                    Some(Err(reason)) => tally.lost.push((display.clone(), reason)),
                }
                match checked.projects {
                    Ok(files) => {
                        for (kind, compared) in files {
                            match compared {
                                Ok(()) => tally.project_same[kind] += 1,
                                Err(reason) => tally.project_different.push((format!("{display} .{}", PROJECT_FILES[kind]), reason)),
                            }
                        }
                    }
                    Err(reason) => tally.project_no_oracle.push((display, reason)),
                }
            }
            Err(reason) => tally.errors.push((display, reason)),
        }
        let _ = fs::remove_dir_all(work.parent().unwrap_or(&work));
    }
    let _ = fs::remove_dir_all(&work_root);
    report(&tally)
}

fn report(tally: &Tally) -> ExitCode {
    let total = tally.same.iter().sum::<usize>() + tally.different.iter().map(Vec::len).sum::<usize>();
    println!("boards older than KiCad 10 opened and saved: {total} (KiCad 10 boards skipped: {}, rejected by kicad-cli and Kelvin: {})", tally.skipped, tally.rejected);
    for (kind, name) in ["boards with their own project file", "boards without a project file"].iter().enumerate() {
        println!("{name}: the saved board equals kicad-cli pcb upgrade (bytes, line ends included): {}, different: {}", tally.same[kind], tally.different[kind].len());
    }
    println!(
        "boards with legacy settings: kept in the project file: {}, lost: {}; project files created for boards without one: {}; errors: {}",
        tally.kept,
        tally.lost.len(),
        tally.created,
        tally.errors.len()
    );
    for (kind, label) in ["DIFF with-project", "DIFF no-project"].iter().enumerate() {
        for (path, reason) in &tally.different[kind] {
            println!("{label} {path}: {reason}");
        }
    }
    println!(
        "project files against KiCad's Python LoadBoard + SaveBoard (bytes): .kicad_pro equal {}, .kicad_prl equal {}, different {}; boards without that oracle: {}",
        tally.project_same[0],
        tally.project_same[1],
        tally.project_different.len(),
        tally.project_no_oracle.len()
    );
    for (path, reason) in &tally.lost {
        println!("LOST {path}: {reason}");
    }
    for (path, reason) in &tally.project_different {
        println!("PROJECT {path}: {reason}");
    }
    for (path, reason) in &tally.project_no_oracle {
        println!("NO PROJECT ORACLE {path}: {reason}");
    }
    for (path, reason) in &tally.errors {
        println!("ERROR {path}: {reason}");
    }
    let clean = tally.lost.is_empty() && tally.errors.is_empty() && tally.different.iter().all(Vec::is_empty) && tally.project_different.is_empty();
    if clean { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

const COPIED: [&str; 5] = ["kicad_pcb", "kicad_pro", "kicad_prl", "kicad_dru", "pro"];

fn python_saved(path: &Path, relative: &Path, oracle_root: &Path) -> Result<[Option<Vec<u8>>; 2], String> {
    let folder = oracle_root.with_file_name("pcb-io-python").join(relative.with_extension(""));
    let done = folder.with_extension("done");
    let board = folder.join(path.file_name().ok_or("a board has a name")?);
    match fs::read_to_string(&done) {
        Ok(verdict) if verdict.is_empty() => {}
        Ok(verdict) => return Err(verdict),
        Err(_) => {
            let _ = fs::remove_dir_all(&folder);
            fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
            for extension in COPIED.iter().filter(|extension| path.with_extension(extension).is_file()) {
                let to = board.with_extension(extension);
                fs::copy(path.with_extension(extension), &to).map_err(|error| error.to_string())?;
                crate::sch::make_writable(&to)?;
            }
            let (interpreter, environment) = crate::kicad_cli::python();
            let mut command = Command::new(&interpreter);
            command.arg("-I").arg(SAVE_SCRIPT).arg(&board).envs(environment).stdout(Stdio::null()).stderr(Stdio::null());
            let verdict = match run_child(&mut command, PYTHON_LIMIT) {
                Ok(0) => String::new(),
                Ok(code) => format!("KiCad's Python ended with exit code {code}"),
                Err(reason) => format!("KiCad's Python: {reason}"),
            };
            fs::write(&done, &verdict).map_err(|error| error.to_string())?;
            if !verdict.is_empty() {
                return Err(verdict);
            }
        }
    }
    Ok(PROJECT_FILES.map(|extension| fs::read(board.with_extension(extension)).ok()))
}

fn first_difference(want: &[u8], got: &[u8]) -> String {
    let (want, got) = (String::from_utf8_lossy(want), String::from_utf8_lossy(got));
    let (want_lines, got_lines): (Vec<&str>, Vec<&str>) = (want.split('\n').collect(), got.split('\n').collect());
    let line = want_lines.iter().zip(&got_lines).position(|(a, b)| a != b).unwrap_or(want_lines.len().min(got_lines.len()));
    let shown = |lines: &[&str]| lines.get(line).map_or("<end>".to_string(), |l| format!("{l:?}"));
    format!("line {}: want {} got {}", line + 1, shown(&want_lines), shown(&got_lines))
}

fn compare_projects(work: &Path, oracle: [Option<Vec<u8>>; 2]) -> Vec<(usize, Result<(), String>)> {
    let mut compared = Vec::new();
    for (kind, want) in oracle.into_iter().enumerate() {
        let got = fs::read(work.with_extension(PROJECT_FILES[kind])).ok();
        let verdict = match (&want, &got) {
            (None, None) => continue,
            (Some(want), Some(got)) if want == got => Ok(()),
            (Some(want), Some(got)) => Err(first_difference(want, got)),
            (Some(_), None) => Err("KiCad writes the file, Kelvin does not".to_string()),
            (None, Some(_)) => Err("Kelvin writes the file, KiCad does not".to_string()),
        };
        compared.push((kind, verdict));
    }
    compared
}

fn copy_with_project(path: &Path, work: &Path) -> Result<bool, String> {
    fs::create_dir_all(work.parent().ok_or("a board has a folder")?).map_err(|error| error.to_string())?;
    for extension in COPIED {
        let from = path.with_extension(extension);
        if from.is_file() {
            let to = work.with_extension(extension);
            fs::copy(&from, &to).map_err(|error| error.to_string())?;
            crate::sch::make_writable(&to)?;
        }
    }
    Ok(path.with_extension("kicad_pro").is_file())
}

fn legacy_names(board: &pcb::board::Board) -> Option<(BTreeSet<String>, usize)> {
    let legacy = &board.legacy;
    let loaded = legacy.design_settings_loaded || !legacy.net_classes.is_empty();
    loaded.then(|| (legacy.net_classes.iter().map(|class| class.name.clone()).collect(), legacy.track_widths.len()))
}

fn legacy_kept(project: &Path, names: &BTreeSet<String>, track_widths: usize) -> Result<(), String> {
    let text = fs::read_to_string(project).map_err(|_| "legacy settings and no project file to keep them in".to_string())?;
    let saved: Value = serde_json::from_str(&text).map_err(|error| error.to_string())?;
    let classes: BTreeSet<String> = saved["net_settings"]["classes"].as_array().into_iter().flatten().filter_map(|class| class["name"].as_str().map(str::to_string)).collect();
    let missing: Vec<&String> = names.difference(&classes).collect();
    if !missing.is_empty() {
        return Err(format!("the project file lost the net classes {missing:?}"));
    }
    let widths = saved["board"]["design_settings"]["track_widths"].as_array().map_or(0, Vec::len);
    if widths != track_widths {
        return Err(format!("the project file has {widths} track widths, the board {track_widths}"));
    }
    Ok(())
}

fn check(path: &Path, relative: &Path, source: &str, work: &Path, oracle_root: &Path) -> Result<Option<Checked>, String> {
    let Ok(board) = pcb::parse_board(source) else { return Ok(None) };
    let expected = match upgraded_with(path, relative, oracle_root, true, KICAD) {
        Ok(expected) => expected,
        Err(OracleError::Rejected(_)) => return Ok(None),
        Err(OracleError::Dead(reason)) => return Err(format!("kicad-cli: {reason}")),
    };
    let with_project = copy_with_project(path, work).map_err(|error| format!("copy: {error}"))?;
    let mut engine = Engine::open(work).map_err(|error| format!("open: {error}"))?;
    engine.mark_unsaved(DocId::Board);
    let written = engine.save().map_err(|error| format!("save: {error}"))?;
    let saved = String::from_utf8_lossy(&fs::read(work).map_err(|error| format!("the saved board: {error}"))?).into_owned();
    let known: HashSet<&str> = uuids(source).collect();
    let (want, got) = (mask_new_uuids(&expected, &known), mask_new_uuids(&saved, &known));
    let text = if want == got || (want.matches("\r\n").count() == got.matches("\r\n").count() && same_but_pointer_order(&want, &got)) {
        Ok(())
    } else {
        let (want_lines, got_lines): (Vec<&str>, Vec<&str>) = (want.split('\n').collect(), got.split('\n').collect());
        let line = want_lines.iter().zip(&got_lines).position(|(a, b)| a != b).unwrap_or(want_lines.len().min(got_lines.len()));
        let shown = |lines: &[&str]| lines.get(line).map_or("<end>".to_string(), |l| format!("{l:?}"));
        Err(format!("line {}: want {} got {}", line + 1, shown(&want_lines), shown(&got_lines)))
    };
    let project = work.with_extension("kicad_pro");
    let created = !with_project && written.contains(&project);
    let legacy = legacy_names(&board).map(|(names, track_widths)| legacy_kept(&project, &names, track_widths));
    let projects = python_saved(path, relative, oracle_root).map(|oracle| compare_projects(work, oracle));
    Ok(Some(Checked { with_project, text, legacy, created, projects }))
}
