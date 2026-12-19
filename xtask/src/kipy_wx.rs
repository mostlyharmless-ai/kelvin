use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;
use std::{env, fs};

use crate::cli_jobs::{copy_tree, kelvin_binary};
use crate::design_blocks::copy_project;
use crate::kipy::{clean_path, work_root, wx_python};
use crate::netlist::run_captured;

const PLUGIN_LIST: &str = include_str!("../fixtures/pcbnew/plugins.txt");
const SCRIPT: &str = include_str!("../fixtures/kipy/wx_plugins.py");
const BOARD: &str = "demos/pic_programmer/pic_programmer.kicad_pcb";
const RUN_LIMIT: Duration = Duration::from_secs(300);

const PLUGINS: &[(&str, &str)] = &[
    ("Fabrication Toolkit", "KiCadToJLCForm"),
    ("Place Footprints", "InitialDialog"),
    ("Replicate layout", "MessageDialog"),
    ("Round tracks", "RoundTracks"),
    ("Generate Interactive HTML BOM", "SettingsDialog"),
];

fn package_folder() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/api/python")
}

fn install_plugins(work: &Path) -> Result<PathBuf, String> {
    let fixtures = env::var_os("KELVIN_PLUGIN_FIXTURES").map_or_else(|| crate::fs_util::data_dir("plugin-fixtures"), PathBuf::from);
    let thirdparty = work.join("3rdparty");
    for line in PLUGIN_LIST.lines().filter(|line| !line.starts_with('#')) {
        let mut fields = line.split_whitespace();
        let (Some(identifier), Some(version)) = (fields.next(), fields.next()) else { continue };
        let extracted = fixtures.join(format!("x-{identifier}-{version}/plugins"));
        if !extracted.is_dir() {
            return Err(format!("{} is missing: extract the zip named in fixtures/pcbnew/plugins.txt (identifier {identifier}, version {version}) there", extracted.display()));
        }
        copy_tree(&extracted, &thirdparty.join(identifier.replace(['.', '-'], "_"))).map_err(|error| format!("{identifier}: {error}"))?;
    }
    Ok(thirdparty)
}

fn listed_names(interpreter: &Path, thirdparty: &Path, work: &Path) -> Result<Vec<String>, String> {
    let mut command = Command::new(interpreter);
    command
        .env("PATH", clean_path(interpreter))
        .args(["-m", "pcbnew._runner", "list", "--thirdparty"])
        .arg(thirdparty)
        .env("PYTHONPATH", package_folder())
        .env("TMP", work)
        .env("TEMP", work);
    let (ok, output) = run_captured(&mut command, &work.join("list.log"), RUN_LIMIT).ok_or("the list did not finish")?;
    let last = output.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or_default();
    let entries: Vec<serde_json::Value> = serde_json::from_str(last).map_err(|error| format!("the list is not JSON ({error}, exit ok {ok}): {}", output.trim()))?;
    Ok(entries.iter().map(|entry| entry["name"].as_str().unwrap_or_default().to_string()).collect())
}

fn run_plugin(interpreter: &Path, kelvin: &Path, thirdparty: &Path, board: &Path, work: &Path, index: usize, name: &str, window: &str) -> Result<String, String> {
    let script = work.join("wx_plugins.py");
    fs::write(&script, SCRIPT).map_err(|error| error.to_string())?;
    let report = work.join(format!("report-{index}.json"));
    let mut command = Command::new(interpreter);
    command
        .arg("-I")
        .arg(&script)
        .arg(package_folder())
        .arg(thirdparty)
        .arg(index.to_string())
        .arg(board)
        .arg(&report)
        .env("KELVIN_BINARY", kelvin)
        .env("PATH", clean_path(interpreter))
        .env("TMP", work)
        .env("TEMP", work);
    let (_, output) = run_captured(&mut command, &work.join(format!("run-{index}.log")), RUN_LIMIT).ok_or_else(|| format!("{name}: did not finish in {} s", RUN_LIMIT.as_secs()))?;
    let text = fs::read_to_string(&report).map_err(|_| format!("{name}: no report: {}", output.lines().rev().take(8).collect::<Vec<_>>().join(" | ")))?;
    let report: serde_json::Value = serde_json::from_str(&text).map_err(|error| format!("{name}: {error}"))?;
    let windows: Vec<&str> = report["windows"].as_array().map(|list| list.iter().filter_map(|item| item.as_str()).collect()).unwrap_or_default();
    let footprints = fs::read_to_string(board).map_err(|error| error.to_string())?.matches("\n\t(footprint ").count();
    let venv = interpreter.parent().and_then(Path::parent).map(|folder| folder.to_string_lossy().replace('\\', "/").to_lowercase()).unwrap_or_default();
    let wx = report["wx"].as_str().unwrap_or_default();
    let kipy = report["kipy"].as_str().unwrap_or_default();
    let version = report["kicad_version"].as_str().unwrap_or_default();
    let checks = [
        (report["exit_code"] == 0, "the runner returned an error".to_string()),
        (wx.starts_with("4.3.2 msw"), format!("wx is {wx:?}")),
        (kipy.replace('\\', "/").to_lowercase().starts_with(&venv), format!("kipy is {kipy:?}, outside {venv}")),
        (!version.is_empty(), "the server gave no version".to_string()),
        (report["footprints"].as_u64() == Some(footprints as u64) && footprints > 0, format!("the plugin read {} footprints over the socket, the file has {footprints}", report["footprints"])),
        (windows.contains(&window), format!("the plugin built {windows:?}, not {window}")),
    ];
    match checks.iter().find(|(passed, _)| !passed) {
        Some((_, message)) => Err(format!("{name}: {message}")),
        None => Ok(format!("{name}: wx {wx}, kipy, server {version}, {footprints} footprints read over the socket, built {windows:?}")),
    }
}

pub fn gate() -> ExitCode {
    let work = work_root().join(format!("kipy-wx-{}", std::process::id()));
    let result = (|| {
        fs::create_dir_all(&work).map_err(|error| error.to_string())?;
        let kelvin = kelvin_binary()?;
        let interpreter = wx_python(&work)?;
        let thirdparty = install_plugins(&work)?;
        let names = listed_names(&interpreter, &thirdparty, &work)?;
        let mut failed = 0;
        for (expected, _) in PLUGINS {
            if !names.iter().any(|name| name == expected) {
                println!("list: FAIL {expected} is not in {names:?}");
                failed += 1;
            }
        }
        println!("list: {names:?}");
        for (name, window) in PLUGINS {
            let Some(index) = names.iter().position(|listed| listed == name) else { continue };
            let board = copy_project(&crate::fs_util::kicad_ref().join(BOARD), &work.join(format!("board-{index}")))?;
            match run_plugin(&interpreter, &kelvin, &thirdparty, &board, &work, index, name, window) {
                Ok(message) => println!("{message}"),
                Err(message) => {
                    failed += 1;
                    println!("FAIL {message}");
                }
            }
        }
        Ok::<usize, String>(failed)
    })();
    let _ = fs::remove_dir_all(&work);
    match result {
        Ok(0) => {
            println!("kipy-wx gate: {} plugins listed and run headless with wx and kipy, 0 failed", PLUGINS.len());
            ExitCode::SUCCESS
        }
        Ok(failed) => {
            println!("kipy-wx gate: {failed} failed");
            ExitCode::FAILURE
        }
        Err(message) => {
            eprintln!("kipy-wx gate: {message}");
            ExitCode::FAILURE
        }
    }
}
