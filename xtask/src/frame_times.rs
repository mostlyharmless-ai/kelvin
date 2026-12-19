use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::{env, fs};

use serde_json::Value;

const RUNS: usize = 3;
const FPS: f64 = 120.0;
const SIZE: &str = "1440x900";
const CLICK_WINDOW_MS: f64 = 150.0;
const ZOOM_WINDOW_MS: f64 = 400.0;
const PAN_TAIL_MS: f64 = 100.0;
const BOARD: &str = "kicad/demos/jetson-agx-thor-baseboard";
const PROJECT: &str = "jetson-agx-thor-baseboard.kicad_pro";
const USAGE: &str = "usage: cargo xtask frame-times <kelvin-app.exe> [--adapter NAME] [--runs N]";

#[derive(Clone, Copy)]
pub(crate) enum Action {
    Click,
    Pan,
    ZoomStep,
    Resize,
    ZoomFit,
    Drag,
}

struct Measure {
    name: &'static str,
    fixture: &'static str,
    action: Action,
}

const MEASURES: &[Measure] = &[
    Measure { name: "zoom step", fixture: "zoom.json", action: Action::ZoomStep },
    Measure { name: "pan", fixture: "pan.json", action: Action::Pan },
    Measure { name: "resize", fixture: "resize.json", action: Action::Resize },
    Measure { name: "zoom to fit", fixture: "fit.json", action: Action::ZoomFit },
    Measure { name: "click", fixture: "click.json", action: Action::Click },
];

pub(crate) struct Frame {
    pub(crate) t_ms: f64,
    pub(crate) cpu_ms: f64,
}

pub fn run(args: &[&str]) -> ExitCode {
    let Some((&app, rest)) = args.split_first() else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let mut adapter = "NVIDIA".to_string();
    let mut runs = RUNS;
    let mut i = 0;
    while i < rest.len() {
        match (rest[i], rest.get(i + 1)) {
            ("--adapter", Some(value)) => adapter = (*value).to_string(),
            ("--runs", Some(value)) => runs = value.parse().unwrap_or(RUNS),
            _ => {
                eprintln!("{USAGE}");
                return ExitCode::from(2);
            }
        }
        i += 2;
    }
    let source = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join(BOARD);
    let work = env::temp_dir().join("frame-times");
    let project = match copy_project(&source, &work.join("board")) {
        Ok(project) => project,
        Err(error) => {
            eprintln!("frame-times: {error}");
            return ExitCode::from(1);
        }
    };
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/frame-times");
    for measure in MEASURES {
        let script_path = fixtures.join(measure.fixture);
        let script: Vec<Value> = match fs::read_to_string(&script_path).ok().and_then(|text| serde_json::from_str(&text).ok()) {
            Some(script) => script,
            None => {
                eprintln!("frame-times: cannot read {}", script_path.display());
                return ExitCode::from(1);
            }
        };
        for run in 1..=runs {
            let busy = build_processes();
            let trace = work.join(format!("{}-{run}.jsonl", measure.fixture));
            let log = work.join(format!("{}-{run}.log", measure.fixture));
            match run_app(app, &project, &script_path, &script, &trace, &log, &adapter) {
                Ok(adapter_name) => {
                    let frames = read_frames(&trace);
                    let line = summarize(measure, &script, &frames);
                    println!("{}: run {run}: {line}; adapter {adapter_name}; cargo and rustc processes at the start {busy}", measure.name);
                }
                Err(error) => println!("{}: run {run}: {error}", measure.name),
            }
        }
    }
    ExitCode::SUCCESS
}

fn copy_project(source: &Path, destination: &Path) -> Result<PathBuf, String> {
    if destination.exists() {
        fs::remove_dir_all(destination).map_err(|error| format!("cannot clear {}: {error}", destination.display()))?;
    }
    fs::create_dir_all(destination).map_err(|error| format!("cannot create {}: {error}", destination.display()))?;
    for entry in fs::read_dir(source).map_err(|error| format!("cannot read {}: {error}", source.display()))? {
        let entry = entry.map_err(|error| error.to_string())?;
        if entry.path().is_file() {
            fs::copy(entry.path(), destination.join(entry.file_name())).map_err(|error| format!("cannot copy {}: {error}", entry.path().display()))?;
        }
    }
    Ok(destination.join(PROJECT))
}

pub(crate) fn build_processes() -> usize {
    let listing = Command::new("tasklist").output().ok().map(|output| String::from_utf8_lossy(&output.stdout).to_lowercase()).unwrap_or_default();
    listing.lines().filter(|line| line.starts_with("cargo.exe") || line.starts_with("rustc.exe")).count()
}

fn run_app(app: &str, project: &Path, script_path: &Path, script: &[Value], trace: &Path, log: &Path, adapter: &str) -> Result<String, String> {
    let last = script.iter().filter_map(|event| event["t"].as_f64()).fold(0.0, f64::max);
    let frames = ((last + 1.0) * FPS).ceil() as u64;
    let scratch = env::temp_dir();
    let output = Command::new(app)
        .arg(project)
        .args(["--size", SIZE, "--scale", "1", "--fps", &FPS.to_string(), "--frames", &frames.to_string()])
        .arg("--script")
        .arg(script_path)
        .arg("--trace")
        .arg(trace)
        .env("WGPU_ADAPTER_NAME", adapter)
        .env("TMP", &scratch)
        .env("TEMP", &scratch)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot start {app}: {error}"))?;
    let text = String::from_utf8_lossy(&output.stderr).into_owned() + &String::from_utf8_lossy(&output.stdout);
    fs::write(log, &text).map_err(|error| format!("cannot write {}: {error}", log.display()))?;
    if !output.status.success() {
        return Err(format!("the app exited with {}", output.status));
    }
    let name = text.lines().find_map(|line| line.strip_prefix("rune: GPU \"")).and_then(|rest| rest.split('"').next()).unwrap_or("unknown");
    let gpu = text.lines().find_map(|line| line.strip_prefix("canvas: scene gpu: ")).and_then(|rest| Some((field(rest, "p50=")?, field(rest, "p95=")?)));
    Ok(match gpu {
        Some((p50, p95)) => format!("{name}, scene GPU over the run p50 {p50} ms, p95 {p95} ms"),
        None => name.to_string(),
    })
}

fn field<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let from = text.find(key)? + key.len();
    text[from..].split_whitespace().next()
}

pub(crate) fn read_frames(trace: &Path) -> Vec<Frame> {
    let text = fs::read_to_string(trace).unwrap_or_default();
    text.lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|row| Some(Frame { t_ms: row["t"].as_f64()?, cpu_ms: row["quality"]["cpu_ms"].as_f64()? }))
        .collect()
}

pub(crate) fn windows(action: Action, script: &[Value]) -> Vec<(f64, f64)> {
    script
        .iter()
        .filter_map(|event| {
            let start = event["t"].as_f64()? * 1000.0;
            match (action, event["type"].as_str()?) {
                (Action::Click, "click") => Some((start, start + CLICK_WINDOW_MS)),
                (Action::ZoomStep, "wheel") => Some((start, start + ZOOM_WINDOW_MS)),
                (Action::Resize, "resize") => Some((start, start + event["dur"].as_f64().unwrap_or(0.3) * 1000.0 + PAN_TAIL_MS)),
                (Action::ZoomFit, "key") => Some((start, start + ZOOM_WINDOW_MS)),
                (Action::Drag, "move") => Some((start, start + 1000.0 / FPS)),
                (Action::Pan, "drag") => Some((start, start + event["dur"].as_f64().unwrap_or(0.0) * 1000.0 + PAN_TAIL_MS)),
                _ => None,
            }
        })
        .collect()
}

pub(crate) fn percentile(sorted: &[f64], p: f64) -> f64 {
    sorted[((p / 100.0) * (sorted.len() - 1) as f64).round() as usize]
}

fn summarize(measure: &Measure, script: &[Value], frames: &[Frame]) -> String {
    let spans = windows(measure.action, script);
    let mut costs: Vec<f64> = frames.iter().filter(|frame| spans.iter().any(|(from, to)| frame.t_ms >= *from && frame.t_ms <= *to)).map(|frame| frame.cpu_ms).collect();
    if costs.is_empty() {
        return "no frame in the windows of the action".to_string();
    }
    costs.sort_by(f64::total_cmp);
    format!("{} frames, frame CPU p50 {:.1} ms, p95 {:.1} ms, max {:.1} ms", costs.len(), percentile(&costs, 50.0), percentile(&costs, 95.0), costs[costs.len() - 1])
}
