use std::path::PathBuf;
use std::process::{Command, ExitCode};
use std::time::Duration;
use std::{env, fs};

use crate::cli_jobs::kelvin_binary;
use crate::kicad_cli;
use crate::kipy::{kipy_python, work_root};
use crate::oracle_run::{child_process_line, run_child};

const RUN_LIMIT: Duration = Duration::from_secs(4 * 60 * 60);
const SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/pcbnew/compare.py");
const HELPERS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/pcbnew/helpers.py");
const FONT_BOARD: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/pcbnew/fonts.kicad_pcb");
const PLUGIN_LIST: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/pcbnew/plugins.txt");
const BOARDS: &[&str] = &[
    "demos/interf_u/interf_u.kicad_pcb",
    "demos/pic_programmer/pic_programmer.kicad_pcb",
    "demos/stickhub/StickHub.kicad_pcb",
    "demos/openair-max/One-Air-Max.kicad_pcb",
];

struct Options {
    cache: Option<PathBuf>,
    calls: Option<&'static str>,
    boards: Vec<PathBuf>,
}

fn options(arguments: &[&str]) -> Result<Options, String> {
    let mut parsed = Options { cache: None, calls: None, boards: Vec::new() };
    let mut remaining = arguments.iter();
    while let Some(argument) = remaining.next() {
        match *argument {
            "--cache" => parsed.cache = Some(PathBuf::from(remaining.next().ok_or("--cache needs a folder")?)),
            "--plugins" => parsed.calls = Some("plugin_calls.py"),
            "--read" => parsed.calls = Some("read_calls.py"),
            "--extra" => parsed.calls = Some("extra_only.py"),
            "--pyapi2" => parsed.calls = Some("pyapi2_only.py"),
            "--step" => parsed.calls = Some("pyapi_step_only.py"),
            "--pyapi-read" => parsed.calls = Some("pyapi_read_only.py"),
            "--notes-b" => parsed.calls = Some("pyapi_notes_b_only.py"),
            "--font" => parsed.calls = Some("pyapi_font_only.py"),
            board => parsed.boards.push(PathBuf::from(board)),
        }
    }
    if parsed.boards.is_empty() && parsed.calls == Some("pyapi_font_only.py") {
        parsed.boards = vec![PathBuf::from(FONT_BOARD), crate::fs_util::kicad_ref().join("qa/data/pcbnew/issue22475/issue22475.kicad_pcb")];
    }
    if parsed.boards.is_empty() {
        parsed.boards = BOARDS.iter().map(|board| crate::fs_util::kicad_ref().join(board)).collect();
    }
    Ok(parsed)
}

pub fn gate(arguments: &[&str]) -> ExitCode {
    let work = work_root().join(format!("pcbnew-compare-{}", std::process::id()));
    let result = (|| {
        let options = options(arguments)?;
        fs::create_dir_all(&work).map_err(|error| error.to_string())?;
        let kelvin = kelvin_binary()?;
        let interpreter = kipy_python(&work)?;
        let (oracle, environment) = kicad_cli::python();
        let mut command = Command::new(&interpreter);
        command.arg("-I").arg(SCRIPT);
        if let Some(calls) = options.calls {
            command.arg("--calls").arg(calls);
        }
        command.arg(&kelvin).arg(&oracle).args(&options.boards).envs(environment).env("TMP", &work).env("TEMP", &work);
        if options.calls == Some("plugin_calls.py") {
            let folder = env::var_os("KELVIN_PLUGIN_FIXTURES").map_or_else(|| crate::fs_util::data_dir("plugin-fixtures"), PathBuf::from);
            let list = fs::read_to_string(PLUGIN_LIST).map_err(|error| format!("{PLUGIN_LIST}: {error}"))?;
            for line in list.lines().filter(|line| !line.starts_with('#')) {
                let mut fields = line.split_whitespace();
                let (Some(identifier), Some(version)) = (fields.next(), fields.next()) else { continue };
                let extracted = folder.join(format!("x-{identifier}-{version}"));
                if !extracted.is_dir() {
                    return Err(format!("{} is missing: extract the zip named in {PLUGIN_LIST} (identifier {identifier}, version {version}) there", extracted.display()));
                }
            }
            command.env("KELVIN_PLUGIN_FIXTURES", &folder);
        }
        match &options.cache {
            Some(folder) => command.env("KELVIN_PCBNEW_ORACLE_CACHE", folder),
            None => command.env_remove("KELVIN_PCBNEW_ORACLE_CACHE"),
        };
        if let Some(path) = env::var_os("PATH") {
            command.env("PATH", path);
        }
        let code = run_child(&mut command, RUN_LIMIT).map_err(|reason| format!("{}: {reason}", interpreter.display()))?;
        println!("{}", child_process_line());
        Ok::<bool, String>(code == 0)
    })();
    let _ = fs::remove_dir_all(&work);
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("pcbnew-compare: {message}");
            ExitCode::FAILURE
        }
    }
}

pub fn helpers() -> ExitCode {
    let work = work_root().join(format!("pcbnew-helpers-{}", std::process::id()));
    let result = (|| {
        fs::create_dir_all(&work).map_err(|error| error.to_string())?;
        let interpreter = kipy_python(&work)?;
        let (oracle, environment) = kicad_cli::python();
        let mut command = Command::new(&interpreter);
        command.arg("-I").arg(HELPERS).arg(&oracle).envs(environment).env("TMP", &work).env("TEMP", &work);
        let code = run_child(&mut command, RUN_LIMIT).map_err(|reason| format!("{}: {reason}", interpreter.display()))?;
        Ok::<bool, String>(code == 0)
    })();
    let _ = fs::remove_dir_all(&work);
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("pcbnew-helpers: {message}");
            ExitCode::FAILURE
        }
    }
}
