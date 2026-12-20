use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, ExitCode, Stdio};
use std::sync::Arc;
use std::time::Duration;
use std::{env, fs};

use kelvin_api::plugin::{PluginActionScope, PluginManager};
use kelvin_engine::core::Engine;

use crate::cli_jobs::kelvin_binary;
use crate::design_blocks::copy_project;
use crate::netlist::run_captured;

const KIPY_VERSION: &str = "0.8.0";
const REQUIREMENTS_FILE: &str = "fixtures/kipy/requirements.txt";
const REQUIREMENTS: &str = include_str!("../fixtures/kipy/requirements.txt");
const WX_REQUIREMENTS_FILE: &str = "fixtures/kipy/requirements-wx.txt";
const WX_REQUIREMENTS: &str = include_str!("../fixtures/kipy/requirements-wx.txt");
const CALLS: &str = include_str!("kipy_calls.py");
const PLUGIN: &str = include_str!("kipy_plugin.py");
const PLUGIN_ACTION: &str = "org.kelvin.gate.report";
pub(crate) const BOARDS: &[&str] = &["demos/interf_u/interf_u.kicad_pcb", "demos/pic_programmer/pic_programmer.kicad_pcb"];
const INSTALL_LIMIT: Duration = Duration::from_secs(600);
const RUN_LIMIT: Duration = Duration::from_secs(600);

#[derive(Default)]
struct Tally {
    calls: usize,
    passed: usize,
    known: usize,
    failed: usize,
    sent: BTreeSet<String>,
}

struct Server {
    child: Child,
    socket: String,
    token: String,
    _stdout: BufReader<ChildStdout>,
}

impl Server {
    fn start(kelvin: &Path, board: &Path, socket: &Path) -> Result<Server, String> {
        let mut child = Command::new(kelvin)
            .args(["api", "serve"])
            .arg(board)
            .arg("--socket")
            .arg(socket)
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| format!("{}: {error}", kelvin.display()))?;
        let mut stdout = BufReader::new(child.stdout.take().ok_or("the server has no stdout")?);
        let mut value = |name: &str| -> Result<String, String> {
            let mut line = String::new();
            stdout.read_line(&mut line).map_err(|error| error.to_string())?;
            line.trim().strip_prefix(&format!("{name}=")).map(str::to_string).ok_or_else(|| format!("kelvin api serve did not print {name}: {line:?}"))
        };
        let (socket, token) = match (value("KICAD_API_SOCKET"), value("KICAD_API_TOKEN")) {
            (Ok(socket), Ok(token)) => (socket, token),
            (Err(error), _) | (_, Err(error)) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
        };
        Ok(Server { child, socket, token, _stdout: stdout })
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

pub(crate) fn work_root() -> PathBuf {
    PathBuf::from(env::var("TMP").unwrap_or_else(|_| env::temp_dir().to_string_lossy().into_owned()))
}

fn system_python() -> Result<PathBuf, String> {
    if let Some(path) = env::var_os("KELVIN_PYTHON") {
        return Ok(PathBuf::from(path));
    }
    let name = if cfg!(windows) { "python.exe" } else { "python3" };
    env::split_paths(&env::var_os("PATH").unwrap_or_default())
        .filter(|directory| !directory.to_string_lossy().contains("WindowsApps"))
        .map(|directory| directory.join(name))
        .find(|path| path.is_file())
        .ok_or_else(|| "no Python 3 on the path: install it or set KELVIN_PYTHON to the interpreter".to_string())
}

pub(crate) fn clean_path(interpreter: &Path) -> OsString {
    if !cfg!(windows) {
        return env::var_os("PATH").unwrap_or_default();
    }
    let root = PathBuf::from(env::var_os("SystemRoot").unwrap_or_else(|| "C:\\Windows".into()));
    let directories = [interpreter.parent().map(Path::to_path_buf).unwrap_or_default(), root.join("System32"), root];
    env::join_paths(directories).unwrap_or_default()
}

fn interpreter_of(venv: &Path) -> PathBuf {
    if cfg!(windows) { venv.join("Scripts/python.exe") } else { venv.join("bin/python") }
}

fn run_python(interpreter: &Path, arguments: &[&str], log: &Path, limit: Duration) -> Result<String, String> {
    let mut command = Command::new(interpreter);
    command.args(arguments).env("PATH", clean_path(interpreter));
    match run_captured(&mut command, log, limit) {
        Some((true, output)) => Ok(output),
        Some((false, output)) => Err(format!("{} {}: {}", interpreter.display(), arguments.join(" "), output.trim())),
        None => Err(format!("{} {} did not finish in {} s", interpreter.display(), arguments.join(" "), limit.as_secs())),
    }
}

fn pinned_packages(requirements: &'static str) -> Vec<&'static str> {
    requirements.lines().filter_map(|line| line.split_whitespace().next()).collect()
}

pub(crate) fn kipy_python(work: &Path) -> Result<PathBuf, String> {
    pinned_python(work, "KELVIN_KIPY_VENV", "kipy-venv", REQUIREMENTS_FILE, REQUIREMENTS)
}

pub(crate) fn wx_python(work: &Path) -> Result<PathBuf, String> {
    pinned_python(work, "KELVIN_PLUGIN_VENV", "plugin-venv", WX_REQUIREMENTS_FILE, WX_REQUIREMENTS)
}

fn pinned_python(work: &Path, variable: &str, default_venv_under_data: &str, requirements_file: &str, requirements_text: &'static str) -> Result<PathBuf, String> {
    let venv = env::var_os(variable).map_or_else(|| crate::fs_util::data_dir(default_venv_under_data), PathBuf::from);
    let interpreter = interpreter_of(&venv);
    let log = work.join("python.log");
    let pins = pinned_packages(requirements_text);
    let check = "import sys, importlib.metadata as m; sys.exit(0 if all(m.version(p.split('==')[0]) == p.split('==')[1] for p in sys.argv[1:]) else 1)";
    let mut check_arguments = vec!["-c", check];
    check_arguments.extend(&pins);
    if interpreter.is_file() && run_python(&interpreter, &check_arguments, &log, INSTALL_LIMIT).is_ok() {
        return Ok(interpreter);
    }
    if env::var("KELVIN_OFFLINE").is_ok_and(|value| value == "1") {
        return Err(format!("the pinned packages of {requirements_file} are missing or differ in {}, and KELVIN_OFFLINE=1 forbids the install from PyPI (rule 30 g): install them once with KELVIN_OFFLINE=0, or name the copy with {variable}", venv.display()));
    }
    let system = system_python()?;
    println!("creating {} and installing the {} pinned packages of {} from PyPI", venv.display(), pins.len(), requirements_file);
    let _ = fs::remove_dir_all(&venv);
    run_python(&system, &["-m", "venv", &venv.to_string_lossy()], &log, INSTALL_LIMIT)?;
    let requirements = Path::new(env!("CARGO_MANIFEST_DIR")).join(requirements_file);
    let requirements = requirements.to_string_lossy();
    run_python(&interpreter, &["-m", "pip", "install", "--disable-pip-version-check", "--require-hashes", "--no-deps", "-r", &requirements], &log, INSTALL_LIMIT)?;
    Ok(interpreter)
}

fn run_board(kelvin: &Path, interpreter: &Path, work: &Path, source: &Path, tally: &mut Tally) -> Result<(), String> {
    let stem = source.file_stem().ok_or("a corpus file has a name")?.to_string_lossy().into_owned();
    let folder = work.join(&stem);
    let board = copy_project(source, &folder)?;
    let socket = work.join(format!("{stem}.sock"));
    let server = Server::start(kelvin, &board, &PathBuf::from(socket.to_string_lossy().replace('\\', "/")))?;
    let script = work.join("kipy_calls.py");
    fs::write(&script, CALLS).map_err(|error| error.to_string())?;
    let save_as = folder.join("saved-copy.kicad_pcb");
    let mut command = Command::new(interpreter);
    command
        .args(["-I"])
        .arg(&script)
        .arg(&board)
        .arg(&save_as)
        .env("KICAD_API_SOCKET", &server.socket)
        .env("KICAD_API_TOKEN", &server.token)
        .env("PATH", clean_path(interpreter));
    let (_, output) = run_captured(&mut command, &work.join(format!("{stem}.log")), RUN_LIMIT).ok_or_else(|| format!("{stem}: the call list did not finish in {} s", RUN_LIMIT.as_secs()))?;
    let mut summarised = false;
    for line in output.lines() {
        if let Some(rest) = line.strip_prefix("SUMMARY ") {
            let numbers: Vec<usize> = rest.split_whitespace().filter_map(|word| word.parse().ok()).collect();
            if let [calls, passed, known, failed] = numbers[..] {
                tally.calls += calls;
                tally.passed += passed;
                tally.known += known;
                tally.failed += failed;
                summarised = true;
            }
            println!("{stem}: {rest}");
        } else if let Some(names) = line.strip_prefix("SENT ") {
            tally.sent.extend(names.split_whitespace().map(str::to_string));
        } else if !line.starts_with("PASS ") {
            println!("{stem}: {line}");
        }
    }
    if summarised { Ok(()) } else { Err(format!("{stem}: the call list printed no summary")) }
}

fn plugin_round_trip(kelvin: &Path, interpreter: &Path, work: &Path) -> Result<String, String> {
    let board = copy_project(&crate::fs_util::kicad_ref().join(BOARDS[0]), &work.join("plugin-board"))?;
    let socket = work.join("plugin.sock");
    let server = Server::start(kelvin, &board, &PathBuf::from(socket.to_string_lossy().replace('\\', "/")))?;
    let folder = work.join("plugins/org.kelvin.gate");
    fs::create_dir_all(&folder).map_err(|error| error.to_string())?;
    let script = folder.join("report.py");
    fs::write(&script, PLUGIN).map_err(|error| error.to_string())?;
    let result = folder.join("result.txt");
    let (entry, text) = if cfg!(windows) {
        ("run.cmd", format!("@echo off\r\n\"{}\" -I \"{}\" %1\r\n", interpreter.display(), script.display()))
    } else {
        ("run.sh", format!("#!/bin/sh\n\"{}\" -I \"{}\" \"$1\"\n", interpreter.display(), script.display()))
    };
    let entry_path = folder.join(entry);
    fs::write(&entry_path, text).map_err(|error| error.to_string())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&entry_path, fs::Permissions::from_mode(0o755)).map_err(|error| error.to_string())?;
    }
    let manifest = serde_json::json!({
        "identifier": "org.kelvin.gate",
        "name": "Kelvin gate",
        "description": "Reports the board that the server holds",
        "runtime": { "type": "exec" },
        "actions": [{
            "identifier": "report",
            "name": "Report the board",
            "description": "Writes the board name and the pad count",
            "entrypoint": entry,
            "scopes": ["pcb"],
            "args": [result.to_string_lossy().replace('\\', "/")]
        }]
    });
    fs::write(folder.join("plugin.json"), manifest.to_string()).map_err(|error| error.to_string())?;
    let schema = crate::fs_util::kicad_ref().join("api/schemas/api.v1.schema.json");
    let mut manager = PluginManager::new(&schema, interpreter, &work.join("environments")).map_err(|error| format!("{}: {error:?}", schema.display()))?;
    let messages = manager.reload_plugins(&[work.join("plugins")]);
    if !messages.is_empty() {
        return Err(format!("the manager reported on the plugin: {messages:?}"));
    }
    let names: Vec<String> = manager.get_actions_for_scope(PluginActionScope::Pcb).iter().map(|action| format!("{} ({})", action.identifier, action.name)).collect();
    if names != [format!("{PLUGIN_ACTION} (Report the board)")] {
        return Err(format!("the actions of the pcb scope are {names:?}"));
    }
    let reported = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&reported);
    let handle = manager
        .invoke_action(PLUGIN_ACTION, &server.socket, &server.token, Arc::new(move |message| sink.lock().expect("the lock is free").push(message)))
        .ok_or("the manager did not start the action")?;
    handle.join().map_err(|_| "the watcher of the action panicked".to_string())?;
    let written = fs::read_to_string(&result).map_err(|error| format!("the plugin wrote no result ({error}); messages {:?}", reported.lock().expect("the lock is free")))?;
    let board_name = board.file_name().expect("a board has a name").to_string_lossy().into_owned();
    if !written.trim().starts_with(&format!("board={board_name} pads=")) || written.trim().ends_with("pads=0") {
        return Err(format!("the plugin wrote {written:?}"));
    }
    Ok(format!("{PLUGIN_ACTION} listed for the pcb scope, started by the manager with the socket and the token, and wrote {}", written.trim()))
}

const CORPUS_BOARD_LIMIT: u64 = 4_000_000;

fn meets_the_call_list(board: &Path) -> bool {
    if fs::metadata(board).map_or(true, |meta| meta.len() > CORPUS_BOARD_LIMIT) {
        return false;
    }
    let Ok(engine) = Engine::open(board) else { return false };
    let Some((_, board)) = &engine.design().board else { return false };
    board.nets.len() > 1 && board.tracks.len() > 1 && board.footprints.iter().any(|footprint| !footprint.pads.is_empty())
}

fn handled_requests(folder: &Path, names: &mut BTreeSet<String>) -> std::io::Result<()> {
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        if path.is_dir() {
            handled_requests(&path, names)?;
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            for line in fs::read_to_string(&path)?.lines() {
                let Some((name, rest)) = line.trim().strip_prefix('"').and_then(|line| line.split_once('"')) else { continue };
                if name.starts_with("kiapi.") && rest.trim_start().starts_with(['=', '|']) && !name.contains(".Kelvin") {
                    names.insert(name.to_string());
                }
            }
        }
    }
    Ok(())
}

fn coverage(sent: &BTreeSet<String>) -> Result<String, String> {
    let mut handled = BTreeSet::new();
    let sources = Path::new(env!("CARGO_MANIFEST_DIR")).join("../crates/api/src");
    handled_requests(&sources, &mut handled).map_err(|error| format!("{}: {error}", sources.display()))?;
    let missing: Vec<&str> = handled.difference(sent).map(String::as_str).collect();
    Ok(format!("{} of {} handled KiCad requests sent by kicad-python; not sent: {}", handled.len() - missing.len(), handled.len(), if missing.is_empty() { "none".to_string() } else { missing.join(" ") }))
}

pub fn gate(corpus: bool) -> ExitCode {
    let work = work_root().join(format!("kipy-{}", std::process::id()));
    let result = (|| {
        fs::create_dir_all(&work).map_err(|error| error.to_string())?;
        let kelvin = kelvin_binary()?;
        let interpreter = kipy_python(&work)?;
        let mut tally = Tally::default();
        for source in BOARDS {
            run_board(&kelvin, &interpreter, &work, &crate::fs_util::kicad_ref().join(source), &mut tally)?;
        }
        if corpus {
            let (eligible, other): (Vec<PathBuf>, Vec<PathBuf>) = crate::corpus(&["kicad_pcb"]).into_iter().partition(|board| meets_the_call_list(board));
            println!("corpus: {} boards meet the call list, {} do not (over {CORPUS_BOARD_LIMIT} bytes, unreadable, or without nets, two tracks or a pad)", eligible.len(), other.len());
            for board in eligible {
                if let Err(message) = run_board(&kelvin, &interpreter, &work, &board, &mut tally) {
                    tally.calls += 1;
                    tally.failed += 1;
                    println!("{}: FAIL {message}", board.display());
                }
            }
        }
        println!("{}", coverage(&tally.sent)?);
        tally.calls += 1;
        match plugin_round_trip(&kelvin, &interpreter, &work) {
            Ok(message) => {
                tally.passed += 1;
                println!("plugin manager: {message}");
            }
            Err(message) => {
                tally.failed += 1;
                println!("plugin manager: FAIL {message}");
            }
        }
        Ok::<Tally, String>(tally)
    })();
    let _ = fs::remove_dir_all(&work);
    match result {
        Ok(tally) => {
            println!("kipy gate: {} calls, {} passed, {} known, {} failed (kicad-python {KIPY_VERSION}, {} boards)", tally.calls, tally.passed, tally.known, tally.failed, if corpus { "the two fixed and the eligible corpus".to_string() } else { BOARDS.len().to_string() });
            if tally.failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
        }
        Err(message) => {
            eprintln!("kipy gate: {message}");
            ExitCode::FAILURE
        }
    }
}
