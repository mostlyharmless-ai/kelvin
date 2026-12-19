use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs};

use kelvin_engine::pcb::{self, footprint::LibId};
use kelvin_engine::richio::text_mode;

use crate::oracle_run::{KICAD_BOARD_LOAD_CRASH_EXIT_CODE, KICAD_FOOTPRINT_UPGRADE_REFUSES_EXIT_CODE, run_child, run_oracle};

pub(crate) const CURRENT_VERSION: &str = "(version 20260206)";
const KICAD_CLI_TIMEOUT: Duration = Duration::from_secs(600);

#[derive(Clone, Copy)]
pub(crate) struct Oracle {
    pub(crate) command: fn() -> Command,
    pub(crate) limit: Duration,
}

pub(crate) const KICAD: Oracle = Oracle { command: crate::kicad_cli::command, limit: KICAD_CLI_TIMEOUT };

const REJECTED_PREFIX: &str = "exit code ";

pub(crate) enum OracleError {
    Rejected(String),
    Dead(String),
}

impl std::fmt::Display for OracleError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (OracleError::Rejected(text) | OracleError::Dead(text)) = self;
        f.write_str(text)
    }
}

pub(crate) enum Outcome {
    Identical,
    PointerOrder,
    Resaved,
    Rejected(String),
    Different(String),
    Error(String),
}

pub fn pcb_roundtrip(filter: Option<&str>) -> ExitCode {
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let oracle_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("upgrade/pcb-io");
    let (mut identical, mut resaved, mut rejected, mut different, mut errors) = (0, Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut pointer_order = Vec::new();
    let mut seen = 0;
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/pcb");
    let filters: Vec<&str> = filter.map_or_else(Vec::new, |f| f.split(',').collect());
    let stock_only = !filters.is_empty() && filters.iter().all(|f| f.starts_with("stock/"));
    let mut files = if stock_only { Vec::new() } else { super::corpus(&["kicad_pcb", "kicad_mod"]) };
    files.extend(fs::read_dir(&fixtures).into_iter().flatten().flatten().map(|entry| entry.path()));
    let libraries = env::var("KELVIN_PCB_LIBRARIES").ok().map(PathBuf::from);
    if let Some(root) = &libraries {
        files.extend(footprint_files(root));
    }
    for path in files {
        let relative = match path.strip_prefix(&ref_root) {
            Ok(relative) => relative.to_path_buf(),
            Err(_) => match libraries.as_ref().and_then(|root| path.strip_prefix(root).ok()) {
                Some(inside) => PathBuf::from("stock").join(inside),
                None => PathBuf::from("fixtures").join(path.file_name().expect("a file name")),
            },
        };
        let shown = relative.to_string_lossy().replace('\\', "/");
        if !filters.is_empty() && !filters.iter().any(|f| shown.contains(f)) {
            continue;
        }
        seen += 1;
        if seen % 500 == 0 {
            eprintln!("{seen} files, at {shown}");
        }
        match check(&path, &relative, &oracle_root) {
            Outcome::Identical => identical += 1,
            Outcome::PointerOrder => {
                identical += 1;
                pointer_order.push(shown);
            }
            Outcome::Resaved => resaved.push(shown),
            Outcome::Rejected(reason) => rejected.push((shown, reason)),
            Outcome::Different(reason) => different.push((shown, reason)),
            Outcome::Error(reason) => errors.push((shown, reason)),
        }
    }
    println!(
        "identical: {identical} (of which {} up to the order that KiCad takes from heap addresses), identical to the kicad-cli re-save only: {}, rejected by both: {}, different: {}, error: {}",
        pointer_order.len(),
        resaved.len(),
        rejected.len(),
        different.len(),
        errors.len()
    );
    for path in &pointer_order {
        println!("POINTER-ORDER {path}");
    }
    for path in &resaved {
        println!("RESAVED {path}");
    }
    for (path, reason) in &rejected {
        println!("REJECTED {path}: {reason}");
    }
    for (path, reason) in &different {
        println!("DIFF {path}: {reason}");
    }
    for (path, reason) in &errors {
        println!("ERROR {path}: {reason}");
    }
    if different.is_empty() && errors.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

pub(crate) fn check(path: &Path, relative: &Path, oracle_root: &Path) -> Outcome {
    check_with(path, relative, oracle_root, KICAD)
}

pub(crate) fn check_with(path: &Path, relative: &Path, oracle_root: &Path, oracle: Oracle) -> Outcome {
    let source = match fs::read(path) {
        Ok(bytes) => String::from_utf8_lossy(&bytes).replace("\r\n", "\n"),
        Err(e) => return Outcome::Error(e.to_string()),
    };
    let is_board = path.extension().is_some_and(|e| e == "kicad_pcb");
    let current = source.contains(CURRENT_VERSION) && source.contains("(generator_version \"10.0\")");
    let expected = if current {
        text_mode(&source).into_owned()
    } else {
        match upgraded_with(path, relative, oracle_root, is_board, oracle) {
            Ok(text) => text,
            Err(OracleError::Dead(e)) => return Outcome::Error(format!("kicad-cli gave no verdict: {e}")),
            Err(OracleError::Rejected(e)) => {
                let ours = if is_board { pcb::parse_board(&source).err() } else { pcb::parse_footprint(&source).err() };
                return match ours {
                    Some(ours) => Outcome::Rejected(format!("kicad-cli: {e}; ours: {ours}")),
                    None => Outcome::Error(format!("kicad-cli rejects the file ({e}), but our reader accepts it")),
                };
            }
        }
    };
    let started = Instant::now();
    let written = if is_board {
        match pcb::parse_board(&source) {
            Ok(mut board) => {
                let parsed = started.elapsed();
                pcb::connectivity::build_connectivity(&mut board);
                let connected = started.elapsed();
                let text = pcb::write_board(&board);
                if source.len() > 10_000_000 {
                    let (built, written) = (connected - parsed, started.elapsed() - connected);
                    println!("TIME {}: parse {parsed:?}, connectivity {built:?}, write {written:?}", relative.display());
                }
                text
            }
            Err(e) => return Outcome::Error(e.to_string()),
        }
    } else {
        match pcb::parse_footprint(&source) {
            Ok(mut footprint) => {
                let stem = path.file_stem().expect("a file name").to_string_lossy().into_owned();
                footprint.fpid = LibId { library: String::new(), item: stem };
                pcb::write_footprint(&footprint)
            }
            Err(e) => return Outcome::Error(e.to_string()),
        }
    };
    let written = text_mode(&written).into_owned();
    let known: HashSet<&str> = uuids(&source).collect();
    let (mut expected, written) = (mask_new_uuids(&expected, &known), mask_new_uuids(&written, &known));
    if expected == written {
        return Outcome::Identical;
    }
    if current && env::var_os("KELVIN_PCB_NO_ORACLE").is_none() {
        if let Ok(resave) = upgraded_with(path, relative, oracle_root, is_board, oracle) {
            expected = mask_new_uuids(&resave, &known);
            if expected == written {
                return Outcome::Resaved;
            }
        }
    }
    if is_board && expected.matches("\r\n").count() == written.matches("\r\n").count() && same_but_pointer_order(&expected, &written) {
        return Outcome::PointerOrder;
    }
    if let Ok(dir) = env::var("KELVIN_PCB_DIFF_DIR") {
        let name = relative.to_string_lossy().replace(['\\', '/'], "__");
        let _ = fs::create_dir_all(&dir);
        let _ = fs::write(Path::new(&dir).join(format!("{name}.want")), &expected);
        let _ = fs::write(Path::new(&dir).join(format!("{name}.got")), &written);
    }
    let (want_lines, got_lines): (Vec<&str>, Vec<&str>) = (expected.split('\n').collect(), written.split('\n').collect());
    let line = want_lines.iter().zip(&got_lines).position(|(a, b)| a != b).unwrap_or(want_lines.len().min(got_lines.len()));
    let shown = |lines: &[&str]| lines.get(line).map_or("<end>".to_string(), |l| format!("{l:?}"));
    Outcome::Different(format!("line {}: want {} got {}", line + 1, shown(&want_lines), shown(&got_lines)))
}

fn footprint_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![root.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).into_iter().flatten().flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|e| e == "kicad_mod") {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

pub(crate) fn same_but_pointer_order(expected: &str, written: &str) -> bool {
    let blocks = |text: &str| -> Vec<String> {
        let mut blocks: Vec<String> = Vec::new();
        for line in text.split_inclusive('\n') {
            if line.starts_with("\t(") || blocks.is_empty() {
                blocks.push(String::new());
            }
            blocks.last_mut().expect("a block was pushed").push_str(line);
        }
        blocks
    };
    let (want, got) = (blocks(expected), blocks(written));
    if want.len() != got.len() {
        return false;
    }
    let reordered = |block: &String| ["\t(footprint ", "\t(zone", "\t(segment", "\t(via", "\t(arc"].iter().any(|kind| block.starts_with(kind));
    for (a, b) in want.iter().zip(&got) {
        if a != b && !(reordered(a) && reordered(b)) {
            return false;
        }
    }
    let (mut want, mut got) = (want, got);
    want.sort();
    got.sort();
    want == got
}

pub(crate) fn uuids(text: &str) -> impl Iterator<Item = &str> {
    text.match_indices("(uuid \"").map(move |(at, m)| {
        let rest = &text[at + m.len()..];
        &rest[..rest.find('"').unwrap_or(0)]
    })
}

pub(crate) fn mask_new_uuids(text: &str, known: &HashSet<&str>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find("(uuid \"") {
        let start = at + "(uuid \"".len();
        let end = start + rest[start..].find('"').unwrap_or(0);
        out.push_str(&rest[..start]);
        let id = &rest[start..end];
        if known.contains(id) || id.starts_with("00000000-0000-0000-0000-") {
            out.push_str(id);
        } else {
            out.push('*');
        }
        rest = &rest[end..];
    }
    out.push_str(rest);
    out
}

pub(crate) fn upgraded(path: &Path, relative: &Path, oracle_root: &Path, is_board: bool) -> Result<String, String> {
    upgraded_with(path, relative, oracle_root, is_board, KICAD).map_err(|e| e.to_string())
}

pub(crate) fn upgraded_with(path: &Path, relative: &Path, oracle_root: &Path, is_board: bool, oracle: Oracle) -> Result<String, OracleError> {
    if is_board {
        let copy = oracle_root.join(relative);
        let mut files = vec![path.to_path_buf()];
        files.extend(["kicad_pro", "kicad_prl", "kicad_dru"].map(|e| path.with_extension(e)).into_iter().filter(|p| p.exists()));
        run_cached(&suffixed(&copy, ".done"), &files, copy.parent().expect("a parent directory"), oracle, KICAD_BOARD_LOAD_CRASH_EXIT_CODE, |cli| {
            cli.args(["pcb", "upgrade", "--force"]).arg(&copy);
        })?;
        return read_upgraded(&copy);
    }
    let name = path.file_name().expect("a file name");
    let source_library = path.parent().expect("a library directory");
    let library = oracle_root.join(relative.parent().expect("a library directory"));
    let footprints: Vec<PathBuf> = fs::read_dir(source_library)
        .map_err(|e| OracleError::Dead(e.to_string()))?
        .flatten()
        .map(|entry| entry.path())
        .filter(|p| p.extension().is_some_and(|e| e == "kicad_mod"))
        .collect();
    let whole = upgrade_library(&library, &footprints, oracle);
    let saved = suffixed(&library, ".out").join(name);
    if whole.is_ok() && saved.exists() {
        return read_upgraded(&saved);
    }
    let single = suffixed(&library, ".one").join(path.file_stem().expect("a file name"));
    upgrade_library(&single, &[path.to_path_buf()], oracle)?;
    read_upgraded(&suffixed(&single, ".out").join(name))
}

fn read_upgraded(path: &Path) -> Result<String, OracleError> {
    let text = read(path).map_err(OracleError::Dead)?;
    if text.contains(CURRENT_VERSION) {
        Ok(text)
    } else {
        Err(OracleError::Dead(format!("{} was not rewritten in the current format", path.display())))
    }
}

fn upgrade_library(library: &Path, footprints: &[PathBuf], oracle: Oracle) -> Result<(), OracleError> {
    let out = suffixed(library, ".out");
    run_cached(&suffixed(library, ".done"), footprints, library, oracle, KICAD_FOOTPRINT_UPGRADE_REFUSES_EXIT_CODE, |cli| {
        let _ = fs::remove_dir_all(&out);
        cli.args(["fp", "upgrade", "--force", "--output"]).arg(&out).arg(library);
    })
}

fn run_cached(done: &Path, files: &[PathBuf], into: &Path, oracle: Oracle, refusal: i32, args: impl FnOnce(&mut Command)) -> Result<(), OracleError> {
    if let Ok(cached) = fs::read_to_string(done) {
        if cached.is_empty() {
            return Ok(());
        }
        if cached == format!("{REJECTED_PREFIX}{refusal}") {
            return Err(OracleError::Rejected(cached));
        }
    }
    let dead = |e: std::io::Error| OracleError::Dead(e.to_string());
    fs::create_dir_all(into).map_err(dead)?;
    for file in files {
        fs::copy(file, into.join(file.file_name().expect("a file name"))).map_err(dead)?;
    }
    let mut command = (oracle.command)();
    args(&mut command);
    match run_child(command.stdout(Stdio::null()).stderr(Stdio::null()), oracle.limit) {
        Ok(0) => {
            fs::write(done, "").map_err(dead)?;
            Ok(())
        }
        Ok(code) if code == refusal => {
            let verdict = format!("{REJECTED_PREFIX}{code}");
            fs::write(done, &verdict).map_err(dead)?;
            Err(OracleError::Rejected(verdict))
        }
        Ok(code) => Err(OracleError::Dead(format!("ended with exit code {code}, the gate expects 0, or {refusal} for a file that KiCad refuses"))),
        Err(reason) => Err(OracleError::Dead(reason)),
    }
}

pub(crate) fn run_silently(mut command: Command, limit: Duration, what: &str) -> Result<(), String> {
    run_oracle(command.stdout(Stdio::null()).stderr(Stdio::null()), limit, &[0]).map_err(|reason| format!("{what} {reason}"))
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut text = path.as_os_str().to_owned();
    text.push(suffix);
    PathBuf::from(text)
}

fn read(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::time::Duration;

    use super::*;

    fn script(name: &str, code: Option<i32>) -> Command {
        let folder = env::temp_dir().join("kelvin-gate-test-scripts");
        fs::create_dir_all(&folder).unwrap();
        let (extension, body) = match (cfg!(windows), code) {
            (true, Some(code)) => ("cmd", format!("@exit /b {code}
")),
            (true, None) => ("cmd", "@ping -n 30 127.0.0.1 >nul
".to_string()),
            (false, Some(code)) => ("sh", format!("exit {code}
")),
            (false, None) => ("sh", "sleep 30
".to_string()),
        };
        let path = folder.join(format!("{name}.{extension}"));
        static ONE_WRITER: std::sync::Mutex<()> = std::sync::Mutex::new(());
        let _one_writer = ONE_WRITER.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if fs::read_to_string(&path).ok().as_deref() != Some(body.as_str()) {
            fs::write(&path, body).unwrap();
        }
        let mut command = if cfg!(windows) { Command::new("cmd") } else { Command::new("sh") };
        command.arg(if cfg!(windows) { "/C" } else { "-c" }).arg(if cfg!(windows) { path.display().to_string() } else { format!("sh {}", path.display()) });
        command
    }

    pub(crate) fn dies_with_code_7() -> Command {
        script("exit7", Some(7))
    }

    pub(crate) fn dies_with_code_0() -> Command {
        script("exit0", Some(0))
    }

    pub(crate) fn crashes_like_kicad_on_a_board_that_does_not_load() -> Command {
        script("crash", Some(KICAD_BOARD_LOAD_CRASH_EXIT_CODE))
    }

    pub(crate) fn never_ends() -> Command {
        script("hang", None)
    }

    pub(crate) fn ends(command: fn() -> Command) -> Oracle {
        Oracle { command, limit: Duration::from_secs(60) }
    }

    pub(crate) fn early(command: fn() -> Command) -> Oracle {
        Oracle { command, limit: Duration::from_millis(700) }
    }

    fn old_board(folder: &Path) -> PathBuf {
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/pcb/footprint_text_box.kicad_pcb");
        let path = folder.join("old.kicad_pcb");
        fs::write(&path, fs::read_to_string(source).unwrap().replace("(version 20241229)", "(version 20240108)")).unwrap();
        path
    }

    fn unreadable_board(folder: &Path) -> PathBuf {
        let path = folder.join("unreadable.kicad_pcb");
        fs::write(&path, "(kicad_pcb (version 20240108) (generator \"x\") (bogus").unwrap();
        path
    }

    fn verdict(path: &Path, folder: &Path, oracle: Oracle) -> Outcome {
        static RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let fresh = folder.join(format!("oracle-{}", RUNS.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        check_with(path, &Path::new("test").join(path.file_name().unwrap()), &fresh, oracle)
    }

    #[test]
    fn an_oracle_that_does_not_reach_its_end_is_an_error_and_only_the_load_crash_of_kicad_is_a_rejection() {
        let folder = crate::oracle_run::fakes::scratch("roundtrip");
        let (readable, unreadable) = (old_board(&folder), unreadable_board(&folder));
        let Outcome::Error(reason) = verdict(&unreadable, &folder, early(never_ends)) else { panic!("a stopped oracle is no verdict") };
        assert!(reason.contains("time limit"), "{reason}");
        let Outcome::Error(reason) = verdict(&unreadable, &folder, ends(dies_with_code_7)) else { panic!("an unexpected exit code is no verdict") };
        assert!(reason.contains("exit code 7"), "{reason}");
        let Outcome::Error(reason) = verdict(&readable, &folder, ends(dies_with_code_0)) else { panic!("an oracle that wrote nothing is no verdict") };
        assert!(reason.contains("not rewritten"), "{reason}");
        let Outcome::Error(reason) = verdict(&readable, &folder, early(never_ends)) else { panic!("a stopped oracle is no verdict") };
        assert!(reason.contains("time limit"), "{reason}");
        assert!(matches!(verdict(&unreadable, &folder, ends(crashes_like_kicad_on_a_board_that_does_not_load)), Outcome::Rejected(_)), "KiCad and Kelvin both refuse the board");
        let Outcome::Error(reason) = verdict(&readable, &folder, ends(crashes_like_kicad_on_a_board_that_does_not_load)) else { panic!("KiCad refuses a board that Kelvin reads") };
        assert!(reason.contains("our reader accepts it"), "{reason}");
        let _ = fs::remove_dir_all(&folder);
    }
}
