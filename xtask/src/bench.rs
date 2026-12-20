use std::collections::BTreeMap;
use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant, SystemTime};
use std::env;

use kelvin_engine::jobs::{RPT_SEVERITY_ERROR, RPT_SEVERITY_EXCLUSION, RPT_SEVERITY_WARNING};
use kelvin_engine::libeval::units::EdaUnits;
use kelvin_engine::pcb::connectivity::build_connectivity;
use kelvin_engine::pcb::drc::job::DrcBoard;
use kelvin_engine::pcb::drc::provider::RunOptions;
use kelvin_engine::pcb::drc::report::{effective_exclusions, resolve_exclusions, Providers, ReportContext};
use kelvin_engine::pcb::drc::run::run_tests;
use kelvin_engine::pcb::export::{BoardFile, DateTime};
use kelvin_engine::sch::eeschema_helpers::load_schematic;
use kelvin_engine::sch::erc::{self, settings::ErcSettings};
use kelvin_engine::sch::netlist::{new_design, Netlist};
use serde_json::{json, Value};

const PCB_BOARDS: [&str; 5] = ["jetson-agx-thor-baseboard", "vme-wren", "video", "kit-dev-coldfire-xilinx_5213", "pic_programmer"];
const SCH_ONLY_BOARDS: [&str; 1] = ["complex_hierarchy"];
const PHASE_SCRIPT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/bench/pcbnew_phases.py");
const BOARDS_HOME: &str = "C:/kelvin-build/bench/boards";
const COMMAND: &str = "TMP=C:/kelvin-build/tmp-bench TEMP=C:/kelvin-build/tmp-bench CARGO_TARGET_DIR=C:/kelvin-build/target-bench sh -c 'cargo build --profile perf -p kelvin-cli -p xtask && cargo xtask bench'";
const USAGE: &str = "usage: cargo xtask bench [--job <name part>] [--board <name part>] [--runs N] [--timeout SECONDS] [--reuse <scoreboard.json>] [--quiet-check]";
const SEVERITY_ALL: i32 = RPT_SEVERITY_ERROR | RPT_SEVERITY_WARNING | RPT_SEVERITY_EXCLUSION;

#[derive(Clone, Copy, PartialEq)]
enum Source {
    Start,
    Pcb,
    Sch,
}

struct Job {
    name: &'static str,
    source: Source,
    words: &'static [&'static str],
    on_copy: bool,
}

const JOBS: &[Job] = &[
    Job { name: "start (version)", source: Source::Start, words: &["version"], on_copy: false },
    Job { name: "pcb export gerbers", source: Source::Pcb, words: &["pcb", "export", "gerbers", "-o", "{out}/"], on_copy: false },
    Job { name: "pcb export drill", source: Source::Pcb, words: &["pcb", "export", "drill", "-o", "{out}/"], on_copy: false },
    Job { name: "pcb export svg", source: Source::Pcb, words: &["pcb", "export", "svg", "-l", "F.Cu,Edge.Cuts", "-o", "{out}/board.svg"], on_copy: false },
    Job { name: "pcb export pdf", source: Source::Pcb, words: &["pcb", "export", "pdf", "-l", "F.Cu,Edge.Cuts", "-o", "{out}/board.pdf"], on_copy: false },
    Job { name: "pcb export pos", source: Source::Pcb, words: &["pcb", "export", "pos", "-o", "{out}/board.pos"], on_copy: false },
    Job { name: "pcb export dxf", source: Source::Pcb, words: &["pcb", "export", "dxf", "-l", "F.Cu,Edge.Cuts", "-o", "{out}/board.dxf"], on_copy: false },
    Job { name: "pcb export step", source: Source::Pcb, words: &["pcb", "export", "step", "-o", "{out}/board.step"], on_copy: false },
    Job { name: "pcb export ipc2581", source: Source::Pcb, words: &["pcb", "export", "ipc2581", "-o", "{out}/board.xml"], on_copy: false },
    Job { name: "pcb export odb", source: Source::Pcb, words: &["pcb", "export", "odb", "-o", "{out}/board.zip"], on_copy: false },
    Job { name: "pcb drc", source: Source::Pcb, words: &["pcb", "drc", "--format", "json", "--severity-all", "-o", "{out}/drc.json"], on_copy: false },
    Job {
        name: "pcb drc --refill-zones",
        source: Source::Pcb,
        words: &["pcb", "drc", "--refill-zones", "--format", "json", "--severity-all", "-o", "{out}/drc.json"],
        on_copy: false,
    },
    Job { name: "pcb render", source: Source::Pcb, words: &["pcb", "render", "--width", "1600", "--height", "900", "-o", "{out}/render.png"], on_copy: false },
    Job { name: "pcb upgrade --force", source: Source::Pcb, words: &["pcb", "upgrade", "--force"], on_copy: true },
    Job { name: "sch export pdf", source: Source::Sch, words: &["sch", "export", "pdf", "-o", "{out}/sch.pdf"], on_copy: false },
    Job { name: "sch export svg", source: Source::Sch, words: &["sch", "export", "svg", "-o", "{out}/"], on_copy: false },
    Job { name: "sch export netlist", source: Source::Sch, words: &["sch", "export", "netlist", "-o", "{out}/sch.net"], on_copy: false },
    Job { name: "sch export bom", source: Source::Sch, words: &["sch", "export", "bom", "-o", "{out}/bom.csv"], on_copy: false },
    Job { name: "sch erc", source: Source::Sch, words: &["sch", "erc", "--format", "json", "--severity-all", "-o", "{out}/erc.json"], on_copy: false },
    Job { name: "sch upgrade (load only)", source: Source::Sch, words: &["sch", "upgrade"], on_copy: true },
    Job { name: "sch upgrade --force", source: Source::Sch, words: &["sch", "upgrade", "--force"], on_copy: true },
];

const PCB_PHASES: [&str; 4] = ["board-load", "connectivity", "drc", "zone-fill"];
const SCH_PHASES: [&str; 2] = ["sch-load", "erc"];

struct Options {
    job: Option<String>,
    board: Option<String>,
    runs: usize,
    timeout: Duration,
    reuse: Option<PathBuf>,
    quiet_check: bool,
}

#[derive(Clone)]
enum Status {
    Ok,
    Exit(i32),
    Timeout,
    NoStart(String),
}

impl Status {
    fn text(&self) -> String {
        match self {
            Status::Ok => "ok".into(),
            Status::Exit(code) => format!("exit {code}"),
            Status::Timeout => "timeout".into(),
            Status::NoStart(reason) => format!("did not start: {reason}"),
        }
    }
}

struct Sample {
    seconds: f64,
    peak: Option<u64>,
    status: Status,
    stdout: String,
    counts: Value,
}

#[derive(Default)]
struct Side {
    runs: Vec<f64>,
    peak: Option<u64>,
    status: Option<Status>,
    counts: Value,
}

impl Side {
    fn add(&mut self, sample: &Sample) {
        if matches!(sample.status, Status::Ok) {
            self.runs.push(sample.seconds);
            self.peak = self.peak.max(sample.peak);
        }
        if !matches!(self.status, Some(Status::Timeout | Status::Exit(_) | Status::NoStart(_))) {
            self.status = Some(sample.status.clone());
        }
        self.counts = sample.counts.clone();
    }

    fn median(&self) -> Option<f64> {
        if !matches!(self.status, Some(Status::Ok)) || self.runs.is_empty() {
            return None;
        }
        let mut sorted = self.runs.clone();
        sorted.sort_by(f64::total_cmp);
        let mid = sorted.len() / 2;
        Some(sorted[mid].midpoint(sorted[(sorted.len() - 1) / 2]))
    }

    fn json(&self) -> Value {
        json!({
            "median_s": self.median(),
            "runs_s": self.runs,
            "peak_bytes": self.peak,
            "status": self.status.as_ref().map(Status::text),
            "counts": self.counts,
        })
    }
}

struct Row {
    job: String,
    board: String,
    kind: &'static str,
    kicad: Side,
    kelvin: Side,
    note: String,
    missing: Option<String>,
}

impl Row {
    fn new(job: &str, board: &str, kind: &'static str) -> Row {
        Row { job: job.to_string(), board: board.to_string(), kind, kicad: Side::default(), kelvin: Side::default(), note: String::new(), missing: None }
    }

    fn ratio(&self) -> Option<f64> {
        Some(self.kelvin.median()? / self.kicad.median()?).filter(|ratio| ratio.is_finite())
    }

    fn memory_ratio(&self) -> Option<f64> {
        (self.kind == "process").then_some(())?;
        Some(self.kelvin.peak? as f64 / self.kicad.peak? as f64).filter(|ratio| ratio.is_finite())
    }
}

fn run_order(run: usize) -> [bool; 2] {
    let kelvin_first = run > 0 && run % 2 == 0;
    [kelvin_first, !kelvin_first]
}

pub fn run(args: &[&str]) -> ExitCode {
    let Some(options) = parse(args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let (kelvin, phases_program) = match perf_binaries() {
        Ok(found) => found,
        Err(message) => {
            eprintln!("bench: {message}");
            return ExitCode::FAILURE;
        }
    };
    let boards = Path::new(BOARDS_HOME);
    for name in PCB_BOARDS.iter().chain(&SCH_ONLY_BOARDS) {
        if let Err(message) = copy_board(name, boards) {
            eprintln!("bench: {message}");
            return ExitCode::FAILURE;
        }
    }
    let (mut reused, reused_date) = match options.reuse.as_deref().map(reused_rows).transpose() {
        Ok(found) => found.unwrap_or_default(),
        Err(message) => {
            eprintln!("bench: {message}");
            return ExitCode::FAILURE;
        }
    };
    let machine = machine();
    if options.quiet_check && !machine.others.is_empty() {
        eprintln!("bench: --quiet-check: other processes run: {}", machine.others.join(", "));
        return ExitCode::FAILURE;
    }
    let private = env::temp_dir().join(format!("bench-{}", std::process::id()));
    if let Err(error) = fs::create_dir(&private).map_err(|e| e.to_string()).and_then(|()| crate::kicad_cli::install_tables(&private.join("config"))) {
        eprintln!("bench: cannot stage matched stock library tables: {error}");
        return ExitCode::FAILURE;
    }
    let scratch = private.join("work");
    let mut rows = Vec::new();
    let started = Instant::now();
    for job in JOBS.iter().filter(|job| options.job.as_deref().is_none_or(|part| job.name.contains(part))) {
        for board in boards_of(job.source, &options) {
            if let Some(index) = reused.iter().position(|row| row.job == job.name && row.board == board.unwrap_or("-")) {
                rows.push(reused.swap_remove(index));
                continue;
            }
            let mut row = Row::new(job.name, board.unwrap_or("-"), "process");
            for run in 0..=options.runs {
                for kelvin_side in run_order(run) {
                    let side = if kelvin_side { &mut row.kelvin } else { &mut row.kicad };
                    if matches!(side.status, Some(Status::Timeout)) {
                        continue;
                    }
                    let program = if kelvin_side { Command::new(&kelvin) } else { crate::kicad_cli::command() };
                    let sample = run_job(program, job, board, boards, &scratch, options.timeout);
                    let label = if run == 0 { "warm-up | " } else { "" };
                    println!("{} | {} | {} | {label}{:.2} s | {}", job.name, board.unwrap_or("-"), if kelvin_side { "kelvin" } else { "kicad" }, sample.seconds, sample.status.text());
                    if run > 0 || matches!(sample.status, Status::Timeout) {
                        side.add(&sample);
                    }
                }
            }
            rows.push(row);
        }
    }
    if options.job.as_deref().is_none_or(|part| "phase".contains(part) || part.starts_with("phase")) {
        for board in PCB_BOARDS.iter().filter(|board| options.board.as_deref().is_none_or(|part| board.contains(part))) {
            rows.extend(pcb_phases(board, boards, &phases_program, &scratch, &options));
        }
        for board in PCB_BOARDS.iter().chain(&SCH_ONLY_BOARDS).filter(|board| options.board.as_deref().is_none_or(|part| board.contains(part))) {
            let derived = sch_phases(board, boards, &phases_program, &scratch, &options, &rows);
            rows.extend(derived);
        }
    }
    if let Err(error) = fs::remove_dir_all(&private) { eprintln!("bench: cannot remove {}: {error}", private.display()); }
    let cut = options.job.is_some() || options.board.is_some();
    let target = if cut { env::temp_dir() } else { Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/speed") };
    let _ = fs::create_dir_all(&target);
    let (markdown, value) = report(&mut rows, &machine, &options, started.elapsed(), &reused_date);
    let written = fs::write(target.join("scoreboard.md"), markdown).and_then(|_| fs::write(target.join("scoreboard.json"), serde_json::to_string_pretty(&value).expect("the scoreboard serialises")));
    match written {
        Ok(()) => {
            println!("bench: wrote {}", target.join("scoreboard.md").display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("bench: cannot write the scoreboard in {}: {error}", target.display());
            ExitCode::FAILURE
        }
    }
}

fn reused_rows(path: &Path) -> Result<(Vec<Row>, String), String> {
    let text = fs::read_to_string(path).map_err(|error| format!("cannot read {}: {error}", path.display()))?;
    let value: Value = serde_json::from_str(&text).map_err(|error| format!("{} is not a scoreboard: {error}", path.display()))?;
    let side = |side: &Value| Side {
        runs: side["runs_s"].as_array().map(|runs| runs.iter().filter_map(Value::as_f64).collect()).unwrap_or_default(),
        peak: side["peak_bytes"].as_u64(),
        status: side["status"].as_str().map(|text| match text {
            "ok" => Status::Ok,
            "timeout" => Status::Timeout,
            _ => text.strip_prefix("exit ").and_then(|code| code.parse().ok()).map_or_else(|| Status::NoStart(text.to_string()), Status::Exit),
        }),
        counts: side["counts"].clone(),
    };
    let rows = value["rows"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|row| row["kind"] == "process")
        .map(|row| Row {
            job: row["job"].as_str().unwrap_or_default().to_string(),
            board: row["board"].as_str().unwrap_or_default().to_string(),
            kind: "process",
            kicad: side(&row["kicad"]),
            kelvin: side(&row["kelvin"]),
            note: String::new(),
            missing: None,
        })
        .collect();
    Ok((rows, value["date"].as_str().unwrap_or("unknown").to_string()))
}

fn parse(args: &[&str]) -> Option<Options> {
    let mut options = Options { job: None, board: None, runs: 3, timeout: Duration::from_secs(600), reuse: None, quiet_check: false };
    let mut rest = args.iter();
    while let Some(&flag) = rest.next() {
        if flag == "--quiet-check" {
            options.quiet_check = true;
            continue;
        }
        let value = rest.next()?;
        match flag {
            "--job" => options.job = Some(value.to_string()),
            "--board" => options.board = Some(value.to_string()),
            "--runs" => options.runs = value.parse().ok().filter(|runs| *runs > 0)?,
            "--timeout" => options.timeout = Duration::from_secs(value.parse().ok()?),
            "--reuse" => options.reuse = Some(PathBuf::from(value)),
            _ => return None,
        }
    }
    Some(options)
}

fn boards_of(source: Source, options: &Options) -> Vec<Option<&'static str>> {
    let names: Vec<&'static str> = match source {
        Source::Start => return vec![None],
        Source::Pcb => PCB_BOARDS.to_vec(),
        Source::Sch => PCB_BOARDS.iter().chain(&SCH_ONLY_BOARDS).copied().collect(),
    };
    names.into_iter().filter(|name| options.board.as_deref().is_none_or(|part| name.contains(part))).map(Some).collect()
}

fn perf_binaries() -> Result<(PathBuf, PathBuf), String> {
    let own = env::current_exe().map_err(|error| format!("cannot find this program: {error}"))?;
    let target = own.parent().and_then(Path::parent).ok_or("this program is not in a cargo build directory")?;
    let perf = target.join("perf");
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let build = format!("build them first: CARGO_TARGET_DIR={} cargo build --profile perf -p kelvin-cli -p xtask", target.display());
    let cli_sources = ["crates/engine", "crates/render", "crates/api", "crates/ax", "crates/cli", "vendor", "Cargo.lock", "Cargo.toml"];
    let mut found = Vec::new();
    for (name, extra) in [("kelvin", &[][..]), ("xtask", &["xtask/src", "xtask/Cargo.toml"][..])] {
        let path = perf.join(format!("{name}{}", env::consts::EXE_SUFFIX));
        let built = fs::metadata(&path).and_then(|metadata| metadata.modified()).map_err(|_| format!("{} is absent; {build}", path.display()))?;
        let newest = cli_sources.iter().chain(extra).filter_map(|source| newest_source(&root.join(source))).max();
        if let Some((changed, source)) = newest.filter(|(changed, _)| *changed > built) {
            let age = changed.duration_since(built).unwrap_or_default().as_secs();
            return Err(format!("{} is older than {} ({age} s newer); {build}", path.display(), source.display()));
        }
        found.push(path);
    }
    let xtask = found.pop().expect("two binaries were found");
    Ok((found.pop().expect("two binaries were found"), xtask))
}

fn newest_source(path: &Path) -> Option<(SystemTime, PathBuf)> {
    let metadata = fs::symlink_metadata(path).ok()?;
    if !metadata.is_dir() {
        return Some((metadata.modified().ok()?, path.to_path_buf()));
    }
    if path.file_name().is_some_and(|name| name == "target" || name == ".git") {
        return None;
    }
    fs::read_dir(path).ok()?.flatten().filter_map(|entry| newest_source(&entry.path())).max()
}

fn copy_board(name: &str, boards: &Path) -> Result<(), String> {
    let target = boards.join(name);
    let done = target.join(".bench-copy-complete");
    if done.exists() {
        return Ok(());
    }
    let source = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos").join(name);
    println!("bench: copying {} to {}", source.display(), target.display());
    let _ = fs::remove_dir_all(&target);
    crate::cli_jobs::copy_tree(&source, &target).map_err(|error| format!("cannot copy {}: {error}", source.display()))?;
    fs::write(&done, "").map_err(|error| format!("cannot mark {}: {error}", target.display()))
}

fn run_job(mut program: Command, job: &Job, board: Option<&str>, boards: &Path, scratch: &Path, timeout: Duration) -> Sample {
    let _ = fs::remove_dir_all(scratch);
    let out = scratch.join("out");
    if let Err(error) = fs::create_dir_all(&out) {
        return failed_sample(format!("cannot make {}: {error}", out.display()));
    }
    let out_text = out.to_string_lossy().replace('\\', "/");
    program.args(job.words.iter().map(|word| word.replace("{out}", &out_text)));
    if let Some(name) = board {
        let extension = if job.source == Source::Pcb { "kicad_pcb" } else { "kicad_sch" };
        let mut directory = boards.join(name);
        if job.on_copy {
            let copy = scratch.join("project");
            if let Err(error) = crate::cli_jobs::copy_tree(&directory, &copy) {
                return failed_sample(format!("cannot copy the project: {error}"));
            }
            directory = copy;
        }
        program.arg(directory.join(format!("{name}.{extension}")));
    }
    let mut sample = measure(program, &out, scratch, timeout);
    sample.counts = output_counts(&out);
    sample
}

fn failed_sample(reason: String) -> Sample {
    Sample { seconds: 0.0, peak: None, status: Status::NoStart(reason), stdout: String::new(), counts: Value::Null }
}

fn measure(mut program: Command, directory: &Path, scratch: &Path, timeout: Duration) -> Sample {
    let temporary = scratch.join("tmp");
    let _ = fs::create_dir_all(&temporary);
    let log = scratch.join("stdout.txt");
    let (Ok(stdout), Ok(stderr)) = (File::create(&log), File::create(scratch.join("stderr.txt"))) else {
        return failed_sample("cannot create the log files".into());
    };
    program.env("KICAD_CONFIG_HOME", scratch.with_file_name("config")).env("KICAD_CACHE_HOME", scratch.with_file_name("cache"));
    program.current_dir(directory).env("TMP", &temporary).env("TEMP", &temporary).stdin(Stdio::null()).stdout(stdout).stderr(stderr);
    let started = Instant::now();
    let mut child = match program.spawn() {
        Ok(child) => child,
        Err(error) => return failed_sample(error.to_string()),
    };
    let ended = sys::wait(&mut child, timeout);
    let seconds = started.elapsed().as_secs_f64();
    let peak = sys::peak(&child);
    if !ended {
        let _ = child.kill();
        let _ = child.wait();
        return Sample { seconds, peak, status: Status::Timeout, stdout: String::new(), counts: Value::Null };
    }
    let status = match child.wait().map(|status| status.code()) {
        Ok(Some(0)) => Status::Ok,
        Ok(Some(code)) => Status::Exit(code),
        Ok(None) | Err(_) => Status::Exit(-1),
    };
    Sample { seconds, peak, status, stdout: fs::read_to_string(&log).unwrap_or_default(), counts: Value::Null }
}

fn output_counts(out: &Path) -> Value {
    let mut files = Vec::new();
    collect_files(out, &mut files);
    let bytes: u64 = files.iter().filter_map(|path| fs::metadata(path).ok()).map(|metadata| metadata.len()).sum();
    let mut counts = json!({ "files": files.len(), "bytes": bytes });
    let report = |name: &str| fs::read_to_string(out.join(name)).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let length = |value: &Value| value.as_array().map_or(0, Vec::len);
    if let Some(drc) = report("drc.json") {
        counts["violations"] = length(&drc["violations"]).into();
        counts["unconnected"] = length(&drc["unconnected_items"]).into();
        counts["parity"] = length(&drc["schematic_parity"]).into();
    }
    if let Some(erc) = report("erc.json") {
        let sheets = erc["sheets"].as_array().cloned().unwrap_or_default();
        counts["violations"] = sheets.iter().map(|sheet| length(&sheet["violations"])).sum::<usize>().into();
    }
    counts
}

fn collect_files(directory: &Path, files: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(directory).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, files);
        } else {
            files.push(path);
        }
    }
}

fn last_json(stdout: &str) -> Option<Value> {
    stdout.lines().rev().find_map(|line| serde_json::from_str::<Value>(line.trim()).ok().filter(Value::is_object))
}

fn phase_rows(board: &str, names: &[&str], kind: &'static str) -> BTreeMap<String, Row> {
    names.iter().map(|name| (name.to_string(), Row::new(&format!("phase {name}"), board, kind))).collect()
}

fn add_phases(rows: &mut BTreeMap<String, Row>, sample: &Sample, kelvin_side: bool) {
    let values = last_json(&sample.stdout);
    let counts = values.as_ref().map(|values| Value::Object(values.as_object().expect("an object").iter().filter(|(_, v)| v.is_u64()).map(|(k, v)| (k.clone(), v.clone())).collect()));
    for (name, row) in rows.iter_mut() {
        let seconds = values.as_ref().and_then(|values| values[name.as_str()].as_f64());
        let status = match (&sample.status, seconds) {
            (Status::Ok, None) => Status::NoStart("the phase printed no time".into()),
            (status, _) => status.clone(),
        };
        let phase = Sample { seconds: seconds.unwrap_or(sample.seconds), peak: sample.peak, status, stdout: String::new(), counts: counts.clone().unwrap_or(Value::Null) };
        if kelvin_side { row.kelvin.add(&phase) } else { row.kicad.add(&phase) }
    }
}

fn timed_out(rows: &BTreeMap<String, Row>, kelvin_side: bool) -> bool {
    rows.values().any(|row| matches!((if kelvin_side { &row.kelvin } else { &row.kicad }).status, Some(Status::Timeout)))
}

fn pcb_phases(board: &str, boards: &Path, phases_program: &Path, scratch: &Path, options: &Options) -> Vec<Row> {
    let path = boards.join(board).join(format!("{board}.kicad_pcb"));
    let mut rows = phase_rows(board, &PCB_PHASES, "phase");
    for run in 0..=options.runs {
        let label = if run == 0 { "warm-up | " } else { "" };
        for kelvin_side in run_order(run) {
            if timed_out(&rows, kelvin_side) {
                continue;
            }
            let _ = fs::remove_dir_all(scratch);
            let _ = fs::create_dir_all(scratch.join("out"));
            let program = if kelvin_side {
                let mut kelvin = Command::new(phases_program);
                kelvin.args(["bench-phases", "pcb"]).arg(&path).arg(scratch.join("out").join("drc.rpt"));
                kelvin
            } else {
                let (interpreter, environment) = crate::kicad_cli::python();
                let mut python = Command::new(interpreter);
                python.arg("-I").arg(PHASE_SCRIPT).arg(&path).envs(environment);
                python
            };
            let sample = measure(program, &scratch.join("out"), scratch, options.timeout);
            println!("phases | {board} | {} | {label}{:.2} s | {}", if kelvin_side { "kelvin" } else { "kicad" }, sample.seconds, sample.status.text());
            if run > 0 || matches!(sample.status, Status::Timeout) {
                add_phases(&mut rows, &sample, kelvin_side);
            }
        }
    }
    if let Some(row) = rows.get_mut("drc") {
        row.kind = "derived";
        row.kicad = Side::default();
        row.note = "KiCad: `pcb drc` process time minus `start (version)` minus the Python `LoadBoard` time; `pcbnew.WriteDRCReport` asserts in `Pgm()` outside the GUI".into();
    }
    rows.into_values().collect()
}

fn sch_phases(board: &str, boards: &Path, phases_program: &Path, scratch: &Path, options: &Options, done: &[Row]) -> Vec<Row> {
    let path = boards.join(board).join(format!("{board}.kicad_sch"));
    let mut rows = phase_rows(board, &SCH_PHASES, "derived");
    for run in 0..=options.runs {
        if timed_out(&rows, true) {
            break;
        }
        let _ = fs::remove_dir_all(scratch);
        let _ = fs::create_dir_all(scratch.join("out"));
        let mut kelvin = Command::new(phases_program);
        kelvin.args(["bench-phases", "sch"]).arg(&path);
        let sample = measure(kelvin, &scratch.join("out"), scratch, options.timeout);
        println!("phases | {board} | kelvin | {}{:.2} s | {}", if run == 0 { "warm-up | " } else { "" }, sample.seconds, sample.status.text());
        if run > 0 || matches!(sample.status, Status::Timeout) {
            add_phases(&mut rows, &sample, true);
        }
    }
    let median = |job: &str, board: &str| done.iter().find(|row| row.job == job && row.board == board).and_then(|row| row.kicad.median());
    let start = median("start (version)", "-");
    let load = median("sch upgrade (load only)", board);
    let erc = median("sch erc", board);
    if let Some(row) = rows.get_mut("sch-load") {
        row.note = "KiCad: `sch upgrade` without `--force` (load and connection graph, no save) minus `start (version)`; Kelvin: load plus connection graph".into();
        derive(row, &[("`sch upgrade`", load), ("`start (version)`", start)]);
    }
    if let Some(row) = rows.get_mut("erc") {
        row.note = "KiCad: `sch erc` minus `sch upgrade` without `--force`; Kelvin: the ERC tests after the connection graph".into();
        derive(row, &[("`sch erc`", erc), ("`sch upgrade`", load)]);
    }
    rows.into_values().collect()
}

fn derive(row: &mut Row, terms: &[(&str, Option<f64>)]) {
    let Some(values) = terms.iter().map(|(_, value)| *value).collect::<Option<Vec<f64>>>() else { return };
    let value = values[0] - values[1..].iter().sum::<f64>();
    if value > 0.0 {
        row.kicad.runs = vec![value];
        row.kicad.status = Some(Status::Ok);
    } else {
        let sources: Vec<String> = terms.iter().zip(&values).map(|((name, _), value)| format!("{name} {value:.2} s")).collect();
        row.missing = Some(format!("{} on {}: {} gives {value:.2} s", row.job, row.board, sources.join(" minus ")));
    }
}

fn derive_drc(rows: &mut [Row]) {
    let median = |rows: &[Row], job: &str, board: &str| rows.iter().find(|row| row.job == job && row.board == board).and_then(|row| row.kicad.median());
    for index in 0..rows.len() {
        if rows[index].job != "phase drc" {
            continue;
        }
        let board = rows[index].board.clone();
        let terms = [("`pcb drc`", median(rows, "pcb drc", &board)), ("`start (version)`", median(rows, "start (version)", "-")), ("`LoadBoard`", median(rows, "phase board-load", &board))];
        derive(&mut rows[index], &terms);
    }
}

pub fn phases(args: &[&str]) -> ExitCode {
    let result = match args {
        ["pcb", board, report] => pcb_phase_times(Path::new(board), Path::new(report)),
        ["sch", schematic] => sch_phase_times(Path::new(schematic)),
        _ => Err("usage: xtask bench-phases pcb <board> <report> | sch <schematic>".to_string()),
    };
    match result {
        Ok(value) => {
            println!("{value}");
            ExitCode::SUCCESS
        }
        Err(message) => {
            eprintln!("bench-phases: {message}");
            ExitCode::FAILURE
        }
    }
}

fn pcb_phase_times(path: &Path, report: &Path) -> Result<Value, String> {
    let started = Instant::now();
    let mut drc = DrcBoard::load(path)?;
    let load = started.elapsed().as_secs_f64();
    let started = Instant::now();
    drc.connectivity = build_connectivity(&mut drc.board);
    let connectivity = started.elapsed().as_secs_f64();
    let started = Instant::now();
    drc.rebuild_connectivity();
    let (violations, unconnected) = {
        let expr = drc.expr_board();
        let engine = drc.engine(&expr);
        let exclusions = effective_exclusions(&expr);
        let options = RunOptions { units: EdaUnits::Mm, report_all_track_errors: false, test_footprints: false };
        let mut violations = run_tests(&engine, &expr, &drc.state, options, None);
        resolve_exclusions(&mut violations, &exclusions);
        let providers = Providers::new(&violations, &drc.design, SEVERITY_ALL);
        let board_file = BoardFile::new(path);
        let context = ReportContext::new(&expr, EdaUnits::Mm, drc.state.board_uuid, board_file.full_name(), DateTime::now().iso8601());
        fs::write(report, context.text_report(&violations, &providers, SEVERITY_ALL)).map_err(|error| format!("cannot write the DRC report: {error}"))?;
        (providers.markers.len(), providers.ratsnest.len())
    };
    let drc_seconds = started.elapsed().as_secs_f64();
    let started = Instant::now();
    drc.refill_zones();
    let fill = started.elapsed().as_secs_f64();
    let outlines: Vec<usize> = drc.board.zones.iter().map(|zone| zone.fills.values().map(|fill| fill.outlines.len()).sum()).collect();
    Ok(json!({
        "board-load": load,
        "connectivity": connectivity,
        "drc": drc_seconds,
        "zone-fill": fill,
        "footprints": drc.board.footprints.len(),
        "tracks": drc.board.tracks.len(),
        "zones": drc.board.zones.len(),
        "filled zones": outlines.iter().filter(|count| **count > 0).count(),
        "fill outlines": outlines.iter().sum::<usize>(),
        "drc violations": violations,
        "drc unconnected": unconnected,
    }))
}

fn sch_phase_times(path: &Path) -> Result<Value, String> {
    let started = Instant::now();
    let loaded = load_schematic(path).map_err(|error| error.to_string())?;
    let design = new_design(&loaded);
    let mut netlist = Netlist::new(&loaded, &design);
    let load = started.elapsed().as_secs_f64();
    let started = Instant::now();
    let settings = ErcSettings::from_project(loaded.project.as_ref());
    let markers = erc::run(&mut netlist, &settings);
    let erc_seconds = started.elapsed().as_secs_f64();
    Ok(json!({ "sch-load": load, "erc": erc_seconds, "erc markers": markers.len() }))
}

struct Machine {
    cpu: String,
    logical: usize,
    compilers: String,
    others: Vec<String>,
    head: String,
    dev: String,
}

fn text_of(program: &str, args: &[&str]) -> String {
    Command::new(program).args(args).output().map(|output| String::from_utf8_lossy(&output.stdout).into_owned()).unwrap_or_default()
}

fn machine() -> Machine {
    let cpu = text_of("reg", &["query", r"HKLM\HARDWARE\DESCRIPTION\System\CentralProcessor\0", "/v", "ProcessorNameString"])
        .lines()
        .find_map(|line| line.split_once("REG_SZ").map(|(_, name)| name.trim().to_string()))
        .unwrap_or_else(|| "unknown".into());
    let tasks = text_of("tasklist", &["/FO", "CSV", "/NH"]);
    let names: Vec<String> = tasks.lines().filter_map(|line| line.strip_prefix('"')?.split('"').next()).map(str::to_ascii_lowercase).collect();
    let count = |name: &str| names.iter().filter(|other| *other == name).count();
    let kelvins = names.iter().filter(|name| name.starts_with("kelvin")).count();
    let own_cargo = usize::from(env::var_os("CARGO").is_some());
    let others: Vec<String> = [("rustc.exe", count("rustc.exe")), ("cargo.exe", count("cargo.exe").saturating_sub(own_cargo)), ("kelvin*.exe", kelvins)]
        .into_iter()
        .filter(|(_, count)| *count > 0)
        .map(|(name, count)| format!("{count} {name}"))
        .collect();
    Machine {
        cpu,
        logical: std::thread::available_parallelism().map_or(0, |count| count.get()),
        compilers: format!("{} rustc.exe, {} cargo.exe ({own_cargo} of them runs this bench), {kelvins} kelvin*.exe", count("rustc.exe"), count("cargo.exe")),
        others,
        head: text_of("git", &["rev-parse", "--short", "HEAD"]).trim().to_string(),
        dev: text_of("git", &["rev-parse", "--short", "main"]).trim().to_string(),
    }
}

fn seconds(value: Option<f64>, side: &Side) -> String {
    match (value, &side.status) {
        (Some(value), _) if value < 0.01 => format!("{:.2} ms", value * 1000.0),
        (Some(value), _) => format!("{value:.2} s"),
        (None, Some(status)) if !matches!(status, Status::Ok) => status.text(),
        _ => "n/a".into(),
    }
}

fn megabytes(bytes: Option<u64>) -> String {
    bytes.map_or("n/a".into(), |bytes| format!("{:.0} MiB", bytes as f64 / 1_048_576.0))
}

fn report(rows: &mut Vec<Row>, machine: &Machine, options: &Options, elapsed: Duration, reused_date: &str) -> (String, Value) {
    derive_drc(rows);
    rows.sort_by(|a, b| match (a.ratio(), b.ratio()) {
        (Some(a), Some(b)) => b.total_cmp(&a),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => a.job.cmp(&b.job).then(a.board.cmp(&b.board)),
    });
    let date = DateTime::now().iso8601();
    let mut md = String::new();
    md.push_str("# Speed scoreboard\n\n");
    md.push_str(&format!("- Date: {date} (UTC)\n"));
    let main = if machine.dev.is_empty() { String::new() } else { format!(", `main` `{}`", machine.dev) };
    md.push_str(&format!("- Source: HEAD `{}`{main}\n", machine.head));
    md.push_str(&format!("- Machine: {}, {} logical processors\n", machine.cpu, machine.logical));
    md.push_str(&format!("- Compiler processes at the start: {}\n", machine.compilers));
    md.push_str(&format!("- Runs per job and side: {}, median wall time; timeout {} s; whole run took {:.1} min\n", options.runs, options.timeout.as_secs(), elapsed.as_secs_f64() / 60.0));
    if options.job.is_some() || options.board.is_some() {
        md.push_str(&format!("- Cut: job `{}`, board `{}`\n", options.job.as_deref().unwrap_or("all"), options.board.as_deref().unwrap_or("all")));
    }
    if let Some(path) = &options.reuse {
        md.push_str(&format!("- The `process` rows come from the run of {reused_date} (`{}`); this run measured the other rows\n", path.display()));
    }
    let quiet = if options.quiet_check { " --quiet-check" } else { "" };
    let command = COMMAND.replace("xtask bench", &format!("xtask bench --runs {} --timeout {}{quiet}", options.runs, options.timeout.as_secs()));
    md.push_str(&format!("- To repeat the complete suite: `{command}`\n"));
    md.push_str("- Measured pairs start with KiCad on odd runs and Kelvin on even runs. An even number of successful runs uses the mean of the two middle times.\n");
    md.push_str("- Both programs used private settings with the same stock symbol and footprint tables.\n");
    md.push_str("- Kelvin: `perf` profile. KiCad: 10.0.8 `kicad-cli`, and KiCad's Python for the `phase` rows. Boards: copies on drive C.\n");
    md.push_str("- Kind: `process` = whole process (start, load, work, write) on both sides; `phase` = in-process timers on both sides; `derived` = KiCad's time is a difference of process times (see the notes).\n");
    md.push_str("- Each job and side runs once as a warm-up before the timed runs; the warm-up is not counted. A side whose warm-up times out has no timed runs and is marked as a timeout.\n");
    md.push_str("- Ratio = Kelvin / KiCad; under 1.0 means Kelvin is faster. Peak memory: peak working set of each side's process (`phase` rows: KiCad's Python process and Kelvin's xtask). Memory ratio = Kelvin / KiCad, for `process` rows.\n\n");
    md.push_str("| Job | Board | Kind | KiCad | Kelvin | Ratio | KiCad peak memory | Kelvin peak memory | Memory ratio |\n| --- | --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |\n");
    let ratio_text = |ratio: Option<f64>| ratio.map_or("n/a".into(), |ratio| format!("{ratio:.2}"));
    for row in rows.iter() {
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {} |\n",
            row.job,
            row.board,
            row.kind,
            seconds(row.kicad.median(), &row.kicad),
            seconds(row.kelvin.median(), &row.kelvin),
            ratio_text(row.ratio()),
            megabytes(row.kicad.peak),
            megabytes(row.kelvin.peak),
            ratio_text(row.memory_ratio())
        ));
    }
    md.push_str("\n## Five worst ratios\n\n");
    for row in rows.iter().filter(|row| row.ratio().is_some()).take(5) {
        md.push_str(&format!("1. {} on {}: {:.2} (KiCad {}, Kelvin {})\n", row.job, row.board, row.ratio().unwrap_or(0.0), seconds(row.kicad.median(), &row.kicad), seconds(row.kelvin.median(), &row.kelvin)));
    }
    let mut slowest: Vec<&Row> = rows.iter().filter(|row| row.kelvin.median().is_some()).collect();
    slowest.sort_by(|a, b| b.kelvin.median().unwrap_or(0.0).total_cmp(&a.kelvin.median().unwrap_or(0.0)));
    md.push_str("\n## Five largest Kelvin times\n\n");
    for row in slowest.iter().take(5) {
        md.push_str(&format!("1. {} on {}: {} (KiCad {})\n", row.job, row.board, seconds(row.kelvin.median(), &row.kelvin), seconds(row.kicad.median(), &row.kicad)));
    }
    md.push_str("\n## Work checks\n\nRows where the two sides report different output counts (files, report items, zones, fill outlines):\n\n");
    let mut differ = 0;
    for row in rows.iter() {
        let (Some(kicad), Some(kelvin)) = (row.kicad.counts.as_object(), row.kelvin.counts.as_object()) else { continue };
        let different: Vec<String> = kicad
            .iter()
            .filter(|(key, _)| *key != "bytes")
            .filter_map(|(key, value)| kelvin.get(key).filter(|other| *other != value).map(|other| format!("{key}: KiCad {value}, Kelvin {other}")))
            .collect();
        if !different.is_empty() {
            differ += 1;
            md.push_str(&format!("- {} on {}: {}\n", row.job, row.board, different.join("; ")));
        }
    }
    if differ == 0 {
        md.push_str("- none\n");
    }
    let notes: Vec<&Row> = rows.iter().filter(|row| !row.note.is_empty()).collect();
    if !notes.is_empty() {
        md.push_str("\n## Notes on derived rows\n\n");
        let mut seen = std::collections::BTreeSet::new();
        for row in notes {
            if seen.insert(&row.job) {
                md.push_str(&format!("- {}: {}\n", row.job, row.note));
            }
        }
        for missing in rows.iter().filter_map(|row| row.missing.as_ref()) {
            md.push_str(&format!("- {missing}: zero or less, so the row has no KiCad time\n"));
        }
    }
    let value = json!({
        "date": date,
        "head": machine.head,
        "dev": machine.dev,
        "cpu": machine.cpu,
        "logical_processors": machine.logical,
        "compilers_at_start": machine.compilers,
        "runs": options.runs,
        "timeout_s": options.timeout.as_secs(),
        "command": command,
        "quiet_check": options.quiet_check,
        "first_per_measured_pair": (1..=options.runs).map(|run| if run_order(run)[0] { "kelvin" } else { "kicad" }).collect::<Vec<_>>(),
        "rows": rows.iter().map(|row| json!({
            "job": row.job,
            "board": row.board,
            "kind": row.kind,
            "ratio": row.ratio(),
            "memory_ratio": row.memory_ratio(),
            "kicad": row.kicad.json(),
            "kelvin": row.kelvin.json(),
            "note": row.note,
            "missing": row.missing,
        })).collect::<Vec<_>>(),
    });
    (md, value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paired_timings_use_both_middle_samples_and_both_starting_positions() {
        let mut side = Side { runs: vec![5.0, 8.0, 2.0, 1.0], status: Some(Status::Ok), ..Side::default() };
        assert_eq!(side.median(), Some(3.5));
        side.runs.pop();
        assert_eq!(side.median(), Some(5.0));
        side.status = Some(Status::Timeout);
        assert_eq!(side.median(), None);
        for pairs in 1..=10 {
            let first = (1..=2 * pairs).filter(|&run| run_order(run)[0]).count();
            assert_eq!(first, pairs);
            assert!((1..=2 * pairs).all(|run| run_order(run)[0] != run_order(run)[1]));
        }
    }
}

#[cfg(windows)]
mod sys {
    use std::ffi::c_void;
    use std::os::windows::io::AsRawHandle;
    use std::process::Child;
    use std::time::Duration;

    #[repr(C)]
    #[derive(Default)]
    struct ProcessMemoryCounters {
        cb: u32,
        page_fault_count: u32,
        peak_working_set_size: usize,
        working_set_size: usize,
        quota_peak_paged_pool_usage: usize,
        quota_paged_pool_usage: usize,
        quota_peak_non_paged_pool_usage: usize,
        quota_non_paged_pool_usage: usize,
        pagefile_usage: usize,
        peak_pagefile_usage: usize,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn WaitForSingleObject(handle: *mut c_void, milliseconds: u32) -> u32;
        fn K32GetProcessMemoryInfo(process: *mut c_void, counters: *mut ProcessMemoryCounters, size: u32) -> i32;
    }

    const WAIT_OBJECT_0: u32 = 0;

    pub fn wait(child: &mut Child, limit: Duration) -> bool {
        let milliseconds = u32::try_from(limit.as_millis()).unwrap_or(u32::MAX - 1);
        unsafe { WaitForSingleObject(child.as_raw_handle(), milliseconds) == WAIT_OBJECT_0 }
    }

    pub fn peak(child: &Child) -> Option<u64> {
        let mut counters = ProcessMemoryCounters { cb: size_of::<ProcessMemoryCounters>() as u32, ..Default::default() };
        let read = unsafe { K32GetProcessMemoryInfo(child.as_raw_handle(), &mut counters, counters.cb) };
        (read != 0).then_some(counters.peak_working_set_size as u64)
    }
}

#[cfg(not(windows))]
mod sys {
    use std::process::Child;
    use std::time::{Duration, Instant};

    pub fn wait(child: &mut Child, limit: Duration) -> bool {
        let started = Instant::now();
        while started.elapsed() < limit {
            if child.try_wait().ok().flatten().is_some() {
                return true;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }

    pub fn peak(_child: &Child) -> Option<u64> {
        None
    }
}
