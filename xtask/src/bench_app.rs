use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs, thread};

use serde_json::{Value, json};

use crate::frame_times::{self, Action};

const BENCH_BOARDS: &str = "C:/kelvin-build/bench/boards";
const BOARDS: [&str; 3] = ["jetson-agx-thor-baseboard", "vme-wren", "pic_programmer"];
const QUICK_BOARD: &str = "pic_programmer";
const SIZE: &str = "1440x900";
const FPS: f64 = 120.0;
const STARTS: usize = 5;
const BUILDS: usize = 3;
const SCHEMATIC_RUNS: usize = 3;
const MEMORY_RUNS: usize = 3;
const MAX_SHEETS: usize = 64;
const REST: Duration = Duration::from_millis(1500);
const COMMAND: &str = "cargo build --profile perf -p kelvin-app --bin kelvin-app -p kelvin-render --example pcb_bench --example sch_snap && cargo xtask bench-app";
const USAGE: &str = "usage: cargo xtask bench-app [--launch] [--quick]";

struct Adapter {
    label: &'static str,
    pattern: &'static str,
    bar_ms: f64,
}

const ADAPTERS: [Adapter; 2] = [Adapter { label: "RTX 4070 Ti", pattern: "4070", bar_ms: 8.33 }, Adapter { label: "UHD 770", pattern: "UHD", bar_ms: 16.7 }];

struct Gesture {
    name: &'static str,
    action: Action,
    scene: Option<&'static str>,
}

const GESTURES: [Gesture; 6] = [
    Gesture { name: "pan", action: Action::Pan, scene: None },
    Gesture { name: "zoom step", action: Action::ZoomStep, scene: None },
    Gesture { name: "zoom to fit", action: Action::ZoomFit, scene: None },
    Gesture { name: "click (selection)", action: Action::Click, scene: None },
    Gesture { name: "drag of one footprint", action: Action::Drag, scene: Some("bench-drag") },
    Gesture { name: "window resize", action: Action::Resize, scene: None },
];

struct Row {
    measurement: String,
    board: String,
    adapter: String,
    unit: &'static str,
    samples: Vec<f64>,
    summary: Option<Figures>,
    bar: Option<f64>,
    note: String,
}

type Figures = (usize, f64, f64, f64);

struct Run {
    lines: Vec<(f64, String)>,
    working_set_mb: Option<f64>,
    success: bool,
    status: String,
}

struct Tools {
    app: PathBuf,
    pcb_bench: PathBuf,
    sch_snap: PathBuf,
}

pub fn run(args: &[&str]) -> ExitCode {
    let launch_only = args.first() == Some(&"--launch");
    let quick = match args.strip_prefix(&["--launch"]).unwrap_or(args) {
        [] => false,
        ["--quick"] => true,
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    let busy = frame_times::build_processes();
    let Some(perf) = env::var_os("CARGO_TARGET_DIR").map(|dir| PathBuf::from(dir).join("perf")) else {
        eprintln!("bench-app: set CARGO_TARGET_DIR (lane rule 6)");
        return ExitCode::from(2);
    };
    let tools = Tools { app: perf.join("kelvin-app.exe"), pcb_bench: perf.join("examples/pcb_bench.exe"), sch_snap: perf.join("examples/sch_snap.exe") };
    for tool in [&tools.app, &tools.pcb_bench, &tools.sch_snap].into_iter().take(if launch_only { 1 } else { 3 }) {
        if !tool.is_file() {
            eprintln!("bench-app: {} is missing; build it first: {COMMAND}", tool.display());
            return ExitCode::from(2);
        }
    }
    let boards: Vec<&str> = if quick { vec![QUICK_BOARD] } else { BOARDS.to_vec() };
    let adapters: &[Adapter] = if quick { &ADAPTERS[..1] } else { &ADAPTERS };
    let work = env::temp_dir().join(if launch_only { "bench-app-launch" } else { "bench-app" });
    let projects = match prepare(&boards, &work) {
        Ok(projects) => projects,
        Err(error) => {
            eprintln!("bench-app: {error}");
            return ExitCode::from(1);
        }
    };
    if launch_only {
        return match measure_launch(&tools.app, adapters, &projects, &work, if quick { 1 } else { STARTS }) {
            Ok(samples) => {
                println!("{}", json!({"clock": "kelvin main", "engine_cache": "disabled", "os_cache": null, "samples": samples}));
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("bench-app --launch: {error}");
                ExitCode::FAILURE
            }
        };
    }
    let main_board = boards[0];
    let main_project = &projects[0];
    let mut rows = Vec::new();
    let mut evidence = Vec::new();
    let mut splits = Vec::new();
    let starts = if quick { 1 } else { STARTS };
    for adapter in adapters {
        rows.push(measure_start(&tools.app, adapter, starts, &work, &mut evidence));
        for (board, project) in boards.iter().zip(&projects) {
            let (row, split) = measure_open(&tools.app, adapter, board, project, starts, &work, &mut evidence);
            rows.push(row);
            rows.extend(split.iter().map(|(name, samples)| Row { measurement: format!("open: {name}"), board: board.to_string(), adapter: adapter.label.into(), unit: "ms", samples: samples.clone(), summary: None, bar: None, note: String::new() }));
            splits.push(json!({ "board": board, "adapter": adapter.label, "parts": split.iter().map(|(name, samples)| json!({ "part": name, "ms": samples })).collect::<Vec<_>>() }));
        }
    }
    for (board, project) in boards.iter().zip(&projects) {
        rows.extend(measure_scene_build(&tools.pcb_bench, &adapters[0], board, project, if quick { 1 } else { BUILDS }, &mut evidence));
    }
    rows.push(measure_schematic(&tools.sch_snap, main_board, main_project, if quick { 1 } else { SCHEMATIC_RUNS }, &work));
    for adapter in adapters {
        for gesture in &GESTURES {
            rows.extend(measure_gesture(&tools.app, adapter, gesture, main_board, main_project, &work, &mut evidence));
        }
    }
    for adapter in adapters {
        for (board, project) in boards.iter().zip(&projects) {
            rows.push(measure_memory(&tools.app, adapter, board, project, if quick { 1 } else { MEMORY_RUNS }, &mut evidence));
        }
    }
    let out = if quick { work.clone() } else { Path::new(env!("CARGO_MANIFEST_DIR")).join("../docs/speed") };
    match write_scoreboard(&out, &rows, &splits, &evidence, busy) {
        Ok(()) => {
            println!("bench-app: wrote {} and {}", out.join("scoreboard-app.md").display(), out.join("scoreboard-app.json").display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("bench-app: {error}");
            ExitCode::from(1)
        }
    }
}

fn prepare(boards: &[&str], work: &Path) -> Result<Vec<PathBuf>, String> {
    let reference = PathBuf::from(env::var("KELVIN_REF").map_err(|_| "KELVIN_REF is not set (.cargo/local.toml)")?).join("kicad/demos");
    let mut projects = Vec::new();
    for board in boards {
        let bench = Path::new(BENCH_BOARDS).join(board);
        if !bench.exists() {
            let partial = Path::new(BENCH_BOARDS).join(format!("{board}.partial-{}", std::process::id()));
            crate::fs_util::copy_tree(&reference.join(board), &partial).map_err(|error| error.to_string())?;
            if fs::rename(&partial, &bench).is_err() {
                let _ = fs::remove_dir_all(&partial);
            }
        }
        let copy = work.join("boards").join(board);
        let _ = fs::remove_dir_all(&copy);
        crate::fs_util::copy_tree(&bench, &copy).map_err(|error| error.to_string())?;
        let project = fs::read_dir(&copy)
            .map_err(|error| format!("cannot read {}: {error}", copy.display()))?
            .flatten()
            .map(|entry| entry.path())
            .find(|path| path.extension().is_some_and(|extension| extension == "kicad_pro"))
            .ok_or_else(|| format!("{} holds no project", copy.display()))?;
        projects.push(project);
    }
    Ok(projects)
}

fn launch(program: &Path, args: &[String], adapter: &Adapter, watch_memory: bool) -> Result<Run, String> {
    launch_run(program, args, adapter, watch_memory, None)
}

fn launch_run(program: &Path, args: &[String], adapter: &Adapter, watch_memory: bool, token: Option<&str>) -> Result<Run, String> {
    let started = Instant::now();
    let mut command = Command::new(program);
    if let Some(token) = token {
        command.env("KELVIN_BENCH_LAUNCH", token).env("KELVIN_OFFLINE", "1");
    } else {
        command.env_remove("KELVIN_BENCH_LAUNCH");
    }
    let mut child = command
        .args(args)
        .env("WGPU_ADAPTER_NAME", adapter.pattern)
        .env("RUNE_GPU_LOG", "1")
        .env_remove("KICAD_CONFIG_HOME")
        .env_remove("KICAD_CACHE_HOME")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("cannot start {}: {error}", program.display()))?;
    let (send, receive) = mpsc::channel();
    let streams: [Box<dyn Read + Send>; 2] = [Box::new(child.stdout.take().expect("piped")), Box::new(child.stderr.take().expect("piped"))];
    let readers: Vec<_> = streams
        .into_iter()
        .map(|stream| {
            let send = send.clone();
            thread::spawn(move || {
                for line in BufReader::new(stream).lines().map_while(Result::ok) {
                    let _ = send.send((started.elapsed().as_secs_f64() * 1000.0, line));
                }
            })
        })
        .collect();
    drop(send);
    let mut run = Run { lines: Vec::new(), working_set_mb: None, success: false, status: String::new() };
    for (at, line) in receive {
        if watch_memory && run.working_set_mb.is_none() && line.starts_with("kelvin: first full frame") {
            thread::sleep(REST);
            run.working_set_mb = working_set_mb(child.id());
            let _ = child.kill();
        }
        run.lines.push((at, line));
    }
    for reader in readers {
        let _ = reader.join();
    }
    let status = child.wait().map_err(|error| error.to_string())?;
    run.success = status.success();
    run.status = status.to_string();
    Ok(run)
}

fn working_set_mb(pid: u32) -> Option<f64> {
    let output = Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/FO", "CSV", "/NH"]).output().ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    let field = text.lines().next()?.rsplit("\",\"").next()?;
    let kilobytes: f64 = field.chars().filter(char::is_ascii_digit).collect::<String>().parse().ok()?;
    Some(kilobytes / 1024.0)
}

fn gpu_name(run: &Run) -> String {
    run.lines.iter().find_map(|(_, line)| line.strip_prefix("rune: GPU \"")).and_then(|rest| rest.split('"').next()).unwrap_or("unknown").to_string()
}

fn adapter_matches(run: &Run, adapter: &Adapter, evidence: &mut Vec<String>) -> bool {
    let name = gpu_name(run);
    let found = name.contains(adapter.pattern);
    if !found {
        let lines: Vec<&str> = run.lines.iter().map(|(_, line)| line.as_str()).filter(|line| line.starts_with("rune:") && line.contains("GPU")).collect();
        let note = format!("{}: WGPU_ADAPTER_NAME={} gave {name:?}; the app's adapter lines: {lines:?}", adapter.label, adapter.pattern);
        if !evidence.contains(&note) {
            evidence.push(note);
        }
    }
    found
}

fn line_value(run: &Run, marker: &str, key: &str) -> Option<f64> {
    run.lines.iter().filter(|(_, line)| line.contains(marker)).find_map(|(_, line)| number_after(line, key))
}

fn number_after(line: &str, key: &str) -> Option<f64> {
    line.split(key).nth(1)?.split(|c: char| c.is_whitespace() || c == ',').next()?.trim_end_matches("ms").parse().ok()
}

fn first_pixels(run: &Run) -> Option<(f64, Value)> {
    run.lines.iter().find_map(|(at, line)| Some((*at, serde_json::from_str(line.strip_prefix("rune-first-pixels ")?).ok()?)))
}

fn snap_args(work: &Path, name: &str) -> Vec<String> {
    vec!["--size".into(), SIZE.into(), "--scale".into(), "1".into(), "--snap".into(), work.join(format!("{name}.png")).display().to_string(), "--first-pixels".into()]
}

fn unavailable(measurement: &str, board: &str, adapter: &Adapter, unit: &'static str, note: String) -> Row {
    Row { measurement: measurement.into(), board: board.into(), adapter: adapter.label.into(), unit, samples: Vec::new(), summary: None, bar: None, note }
}

fn measure_start(app: &Path, adapter: &Adapter, runs: usize, work: &Path, evidence: &mut Vec<String>) -> Row {
    let mut samples = Vec::new();
    let mut note = String::new();
    for _ in 0..runs {
        match launch(app, &snap_args(work, "start"), adapter, false) {
            Ok(run) if !adapter_matches(&run, adapter, evidence) => return unavailable("app start to first frame", "none", adapter, "ms", format!("adapter not offered: got {}", gpu_name(&run))),
            Ok(run) => match first_pixels(&run) {
                Some((at, _)) => samples.push(at),
                None => note = format!("no first-pixels line ({})", run.status),
            },
            Err(error) => note = error,
        }
    }
    println!("bench-app: start, {}: {samples:.0?} ms", adapter.label);
    Row { measurement: "app start to first frame".into(), board: "none".into(), adapter: adapter.label.into(), unit: "ms", samples, summary: None, bar: None, note }
}

type Split = Vec<(&'static str, Vec<f64>)>;

fn measure_open(app: &Path, adapter: &Adapter, board: &str, project: &Path, runs: usize, work: &Path, evidence: &mut Vec<String>) -> (Row, Split) {
    let mut samples = Vec::new();
    let names = ["engine open (parse and load)", "connectivity (own thread)", "schematic scene build", "board scene build (Pcb::new)", "GPU upload", "first frame CPU", "first frame GPU and readback", "GPU init"];
    let mut split: Split = names.iter().map(|name| (*name, Vec::new())).collect();
    let mut note = String::new();
    for _ in 0..runs {
        let mut args = vec![project.display().to_string()];
        args.extend(snap_args(work, board));
        let run = match launch(app, &args, adapter, false) {
            Ok(run) => run,
            Err(error) => {
                note = error;
                continue;
            }
        };
        if !adapter_matches(&run, adapter, evidence) {
            return (unavailable("open board to first frame", board, adapter, "ms", format!("adapter not offered: got {}", gpu_name(&run))), Vec::new());
        }
        let Some((at, marker)) = first_pixels(&run) else {
            note = format!("no first-pixels line ({})", run.status);
            continue;
        };
        samples.push(at);
        let upload = line_value(&run, "kelvin: first full frame", "board upload ");
        let frame_cpu = marker["frame_cpu_ms"].as_f64();
        let values = [
            line_value(&run, " opened: engine ", "engine "),
            line_value(&run, "kelvin: connectivity", "connectivity "),
            line_value(&run, " opened: engine ", "first sheet scene "),
            line_value(&run, " opened: engine ", "board scene "),
            upload,
            frame_cpu.map(|cpu| cpu - upload.unwrap_or(0.0)),
            marker["readback_ms"].as_f64(),
            marker["gpu_init_ms"].as_f64(),
        ];
        for ((_, list), value) in split.iter_mut().zip(values) {
            if let Some(value) = value {
                list.push(value);
            }
        }
    }
    println!("bench-app: open {board}, {}: {samples:.0?} ms", adapter.label);
    split.retain(|(_, list)| !list.is_empty());
    (Row { measurement: "open board to first frame".into(), board: board.into(), adapter: adapter.label.into(), unit: "ms", samples, summary: None, bar: None, note }, split)
}

fn measure_scene_build(pcb_bench: &Path, adapter: &Adapter, board: &str, project: &Path, runs: usize, evidence: &mut Vec<String>) -> Vec<Row> {
    let pcb = project.with_extension("kicad_pcb");
    let (mut builds, mut parses, mut connectivity) = (Vec::new(), Vec::new(), Vec::new());
    let mut note = String::new();
    for _ in 0..runs {
        let args = vec![pcb.display().to_string(), "--frames".into(), "3".into()];
        let run = match launch(pcb_bench, &args, adapter, false) {
            Ok(run) => run,
            Err(error) => {
                note = error;
                continue;
            }
        };
        if let Some((_, line)) = run.lines.iter().find(|(_, line)| line.starts_with("adapters: ")) {
            let line = format!("wgpu adapter list of a session-0 process (pcb_bench): {}", line.trim_start_matches("adapters: "));
            if !evidence.contains(&line) {
                evidence.push(line);
            }
        }
        let Some((_, line)) = run.lines.iter().find(|(_, line)| line.starts_with("parse ")) else {
            note = format!("no result line ({})", run.status);
            continue;
        };
        parses.extend(number_after(line, "parse "));
        connectivity.extend(number_after(line, "connectivity "));
        let pair = line.split("build ").nth(1).unwrap_or("");
        builds.extend(pair.split(" ms").next().unwrap_or("").split(" / ").filter_map(|value| value.trim().parse::<f64>().ok()));
    }
    println!("bench-app: scene build {board}: {builds:.0?} ms");
    let row = |measurement: &str, samples: Vec<f64>| Row { measurement: measurement.into(), board: board.into(), adapter: "CPU".into(), unit: "ms", samples, summary: None, bar: None, note: note.clone() };
    vec![row("scene build (BoardScene::build)", builds), row("board parse (file read and parse_board)", parses), row("connectivity build", connectivity)]
}

fn measure_schematic(sch_snap: &Path, board: &str, project: &Path, runs: usize, work: &Path) -> Row {
    let root = project.with_extension("kicad_sch");
    let mut samples = Vec::new();
    let mut largest = (0.0, 0usize);
    let out = work.join("sheet.png").display().to_string();
    for _ in 0..runs {
        for page in 1..=MAX_SHEETS {
            let args = [root.display().to_string(), page.to_string(), SIZE.into(), "1".into(), out.clone(), "--time".into()];
            let Ok(output) = Command::new(sch_snap).args(&args).stdin(Stdio::null()).output() else { break };
            let text = String::from_utf8_lossy(&output.stdout);
            let Some(line) = text.lines().find(|line| line.contains(" primitives build ")) else { break };
            let (Some(ms), Some(primitives)) = (number_after(line, "build "), line.split(" items ").nth(1).and_then(|rest| rest.split(' ').next()).and_then(|n| n.parse::<f64>().ok())) else { break };
            samples.push(ms);
            if primitives > largest.0 {
                largest = (primitives, page);
            }
        }
    }
    println!("bench-app: schematic scene build {board}: {} sheets, {samples:.1?} ms", samples.len() / runs.max(1));
    Row {
        measurement: "schematic scene build (each sheet)".into(),
        board: board.into(),
        adapter: "CPU".into(),
        unit: "ms",
        samples,
        summary: None,
        bar: None,
        note: format!("largest sheet: page {}, {} primitives", largest.1, largest.0),
    }
}

fn gesture_script(action: Action) -> Vec<Value> {
    let mut script = Vec::new();
    match action {
        Action::Pan => {
            for i in 0..6_u32 {
                let sign = if i % 2 == 0 { -1.0 } else { 1.0 };
                script.push(json!({ "t": 0.5 + f64::from(i) * 0.7, "type": "drag", "x": 720, "y": 450, "dx": 300.0 * sign, "dy": 160.0 * sign, "dur": 0.5, "button": "middle" }));
            }
        }
        Action::ZoomStep => {
            for i in 0..12_u32 {
                let dy = if (i / 3) % 2 == 0 { 60 } else { -60 };
                script.push(json!({ "t": 0.6 + f64::from(i) * 0.4, "type": "wheel", "x": 700, "y": 420, "dx": 0, "dy": dy, "precise": false }));
            }
        }
        Action::ZoomFit => {
            for cycle in 0..5_u32 {
                let t = 0.6 + f64::from(cycle) * 1.2;
                for step in 0..3_u32 {
                    script.push(json!({ "t": t + f64::from(step) * 0.1, "type": "wheel", "x": 700, "y": 420, "dx": 0, "dy": 60, "precise": false }));
                }
                script.push(json!({ "t": t + 0.6, "type": "key", "name": "!", "shift": true, "code": "1" }));
            }
        }
        Action::Click => {
            for i in 0..15_u32 {
                let (column, row) = (f64::from(i % 5), f64::from(i / 5));
                script.push(json!({ "t": 0.6 + f64::from(i) * 0.7, "type": "click", "x": 480.0 + column * 120.0, "y": 300.0 + row * 140.0 }));
            }
        }
        Action::Drag => {
            for k in 0..300_u32 {
                let angle = f64::from(k) / 300.0 * std::f64::consts::TAU;
                script.push(json!({ "t": 0.5 + f64::from(k) / FPS, "type": "move", "x": 720.0 + 150.0 * angle.cos(), "y": 450.0 + 150.0 * angle.sin() }));
            }
        }
        Action::Resize => {
            for i in 0..6_u32 {
                let sign = if i % 2 == 0 { -1 } else { 1 };
                script.push(json!({ "t": 0.6 + f64::from(i) * 0.8, "type": "resize", "dw": 300 * sign, "dh": 150 * sign, "dur": 0.5 }));
            }
        }
    }
    script
}

fn gpu_stats(run: &Run, name: &str) -> Option<Figures> {
    let line = run.lines.iter().find_map(|(_, line)| line.strip_prefix(&format!("canvas: {name}: ")))?;
    Some((number_after(line, "n=")? as usize, number_after(line, "p50=")?, number_after(line, "p95=")?, number_after(line, "max=")?))
}

fn measure_gesture(app: &Path, adapter: &Adapter, gesture: &Gesture, board: &str, project: &Path, work: &Path, evidence: &mut Vec<String>) -> Vec<Row> {
    let script = gesture_script(gesture.action);
    let slug: String = gesture.name.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let script_path = work.join(format!("{slug}.json"));
    let trace = work.join(format!("{slug}-{}.jsonl", adapter.pattern));
    let _ = fs::remove_file(&trace);
    if let Err(error) = fs::write(&script_path, serde_json::to_string_pretty(&script).expect("a script is JSON")) {
        return vec![unavailable(&format!("{} frame CPU", gesture.name), board, adapter, "ms", error.to_string())];
    }
    let last = script.iter().filter_map(|event| event["t"].as_f64()).fold(0.0, f64::max);
    let frames = ((last + 1.0) * FPS).ceil() as u64;
    let mut args = vec![project.display().to_string(), "--size".into(), SIZE.into(), "--scale".into(), "1".into(), "--fps".into(), FPS.to_string(), "--frames".into(), frames.to_string()];
    args.extend(["--script".into(), script_path.display().to_string(), "--trace".into(), trace.display().to_string()]);
    if let Some(scene) = gesture.scene {
        args.extend(["--scene".into(), scene.into()]);
    }
    let cpu = format!("{} frame CPU", gesture.name);
    let gpu = format!("{} canvas GPU (whole run)", gesture.name);
    let run = match launch(app, &args, adapter, false) {
        Ok(run) => run,
        Err(error) => return vec![unavailable(&cpu, board, adapter, "ms", error)],
    };
    if !adapter_matches(&run, adapter, evidence) {
        return vec![unavailable(&cpu, board, adapter, "ms", format!("adapter not offered: got {}", gpu_name(&run)))];
    }
    if !run.success {
        return vec![unavailable(&cpu, board, adapter, "ms", format!("the app exited with {}", run.status))];
    }
    let spans = frame_times::windows(gesture.action, &script);
    let waits = headless_waits(&run);
    let mut frames = frame_times::read_frames(&trace);
    for &(at, waited) in &waits {
        if let Some(frame) = frames.iter_mut().find(|frame| frame.t_ms >= at - 0.5) {
            frame.cpu_ms = (frame.cpu_ms - waited).max(0.0);
        }
    }
    let samples: Vec<f64> = frames.iter().filter(|frame| spans.iter().any(|(from, to)| frame.t_ms >= *from && frame.t_ms <= *to)).map(|frame| frame.cpu_ms).collect();
    println!("bench-app: {} on {}: {} frames", gesture.name, adapter.label, samples.len());
    let note = match waits.iter().map(|&(_, waited)| waited).reduce(f64::max) {
        Some(longest) => format!("{} headless waits for the pick thread taken out of their frames, longest {longest:.1} ms", waits.len()),
        None => String::new(),
    };
    let mut rows = vec![Row { measurement: cpu, board: board.into(), adapter: adapter.label.into(), unit: "ms", samples, summary: None, bar: Some(adapter.bar_ms), note }];
    if let (Some(scene), Some(ui)) = (gpu_stats(&run, "scene gpu"), gpu_stats(&run, "ui+composite gpu")) {
        rows.push(Row {
            measurement: gpu,
            board: board.into(),
            adapter: adapter.label.into(),
            unit: "ms",
            samples: Vec::new(),
            summary: Some((scene.0.min(ui.0), scene.1 + ui.1, scene.2 + ui.2, scene.3 + ui.3)),
            bar: Some(adapter.bar_ms),
            note: format!("scene p50 {:.2} p95 {:.2} max {:.2}; ui+composite p50 {:.2} p95 {:.2} max {:.2}; summed per column", scene.1, scene.2, scene.3, ui.1, ui.2, ui.3),
        });
    }
    rows
}

fn headless_waits(run: &Run) -> Vec<(f64, f64)> {
    run.lines
        .iter()
        .filter_map(|(_, line)| {
            let rest = line.strip_prefix("kelvin: headless pick wait ")?;
            let (waited, at) = rest.split_once(" ms at ")?;
            Some((at.strip_suffix(" ms")?.parse().ok()?, waited.parse().ok()?))
        })
        .collect()
}

fn measure_memory(app: &Path, adapter: &Adapter, board: &str, project: &Path, runs: usize, evidence: &mut Vec<String>) -> Row {
    let mut samples = Vec::new();
    let mut note = String::new();
    for _ in 0..runs {
        let args = vec![project.display().to_string(), "--size".into(), SIZE.into(), "--scale".into(), "1".into(), "--realtime".into(), "--fps".into(), "30".into(), "--frames".into(), "3600".into()];
        match launch(app, &args, adapter, true) {
            Ok(run) if !adapter_matches(&run, adapter, evidence) => return unavailable("memory at rest (working set)", board, adapter, "MB", format!("adapter not offered: got {}", gpu_name(&run))),
            Ok(run) => match run.working_set_mb {
                Some(mb) => samples.push(mb),
                None => note = format!("no working set read ({})", run.status),
            },
            Err(error) => note = error,
        }
    }
    println!("bench-app: memory {board}, {}: {samples:.0?} MB", adapter.label);
    Row { measurement: "memory at rest (working set)".into(), board: board.into(), adapter: adapter.label.into(), unit: "MB", samples, summary: None, bar: None, note }
}

fn figures(row: &Row) -> Option<Figures> {
    if row.samples.is_empty() {
        return row.summary;
    }
    let mut sorted = row.samples.clone();
    sorted.sort_by(f64::total_cmp);
    Some((sorted.len(), frame_times::percentile(&sorted, 50.0), frame_times::percentile(&sorted, 95.0), sorted[sorted.len() - 1]))
}

fn verdict(row: &Row) -> &'static str {
    match (row.bar, figures(row)) {
        (_, None) => "not measured",
        (None, Some(_)) => "",
        (Some(bar), Some((_, _, p95, max))) if p95 <= bar && max <= bar => "pass",
        (Some(bar), Some((_, _, p95, _))) if p95 <= bar => "fail (max)",
        _ => "fail",
    }
}

fn git(args: &[&str]) -> String {
    Command::new("git").args(args).output().map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string()).unwrap_or_default()
}

fn today() -> String {
    let days = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |elapsed| elapsed.as_secs() / 86_400) as i64;
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let day_of_era = z - era * 146_097;
    let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_index = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_index + 2) / 5 + 1;
    let month = if month_index < 10 { month_index + 3 } else { month_index - 9 };
    let year = year_of_era + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

fn write_scoreboard(out: &Path, rows: &[Row], splits: &[Value], evidence: &[String], busy: usize) -> Result<(), String> {
    fs::create_dir_all(out).map_err(|error| format!("cannot create {}: {error}", out.display()))?;
    let (date, dev, head) = (today(), git(&["rev-parse", "--short", "main"]), git(&["rev-parse", "--short", "HEAD"]));
    let mut md = format!(
        "# Scoreboard: the app\n\nDate {date}. `main` at `{dev}`, measured from `{head}`. Profile `perf`. Command:\n\n```\n{COMMAND}\n```\n\n`cargo` and `rustc` processes at the start: {busy}.\n\n| Measurement | Board | Adapter | n | p50 | p95 | max | Unit | Bar | Result | Note |\n| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |\n"
    );
    let mut table = Vec::new();
    for row in rows {
        let figures = figures(row);
        let cell = |value: Option<f64>| value.map_or("".to_string(), |value| format!("{value:.1}"));
        let bar = row.bar.map_or("".to_string(), |bar| format!("{bar}"));
        md.push_str(&format!(
            "| {} | {} | {} | {} | {} | {} | {} | {} | {bar} | {} | {} |\n",
            row.measurement,
            row.board,
            row.adapter,
            figures.map_or(0, |f| f.0),
            cell(figures.map(|f| f.1)),
            cell(figures.map(|f| f.2)),
            cell(figures.map(|f| f.3)),
            row.unit,
            verdict(row),
            row.note
        ));
        table.push(json!({
            "measurement": row.measurement, "board": row.board, "adapter": row.adapter, "unit": row.unit,
            "samples": row.samples, "n": figures.map(|f| f.0), "p50": figures.map(|f| f.1), "p95": figures.map(|f| f.2), "max": figures.map(|f| f.3),
            "bar": row.bar, "result": verdict(row), "note": row.note,
        }));
    }
    md.push_str("\nGPU rows: the canvas GPU timer over the whole run of the gesture (scene pass plus UI and composite), from the app's `canvas:` summary lines; n is the count of GPU timer readings over the run. Each figure of a GPU row is the sum of that figure of the scene pass and of the UI and composite pass: an approximation of the frame's GPU time, and an upper bound for p95 and max.\n");
    if !evidence.is_empty() {
        md.push_str("\nAdapters:\n\n");
        for line in evidence {
            md.push_str(&format!("- {line}\n"));
        }
    }
    let json = json!({ "date": date, "dev": dev, "head": head, "command": COMMAND, "build_processes_at_start": busy, "rows": table, "open_split": splits, "adapters": evidence });
    fs::write(out.join("scoreboard-app.md"), md).map_err(|error| error.to_string())?;
    fs::write(out.join("scoreboard-app.json"), serde_json::to_string_pretty(&json).expect("JSON")).map_err(|error| error.to_string())?;
    Ok(())
}

fn measure_launch(app: &Path, adapters: &[Adapter], projects: &[PathBuf], work: &Path, starts: usize) -> Result<Vec<Value>, String> {
    let mut samples = Vec::new();
    for adapter in adapters {
        for project in projects {
            let mut args = vec![project.display().to_string()];
            args.extend(snap_args(work, "launch"));
            args.extend(["--frames".into(), "2".into()]);
            let expected = project.canonicalize().map_err(|error| error.to_string())?;
            let board = project.with_extension("kicad_pcb").canonicalize().map_err(|error| error.to_string())?;
            for attempt in 1..=starts {
                let token = format!("{}-{}", std::process::id(), samples.len());
                let run = launch_run(app, &args, adapter, false, Some(&token))?;
                let mut sample = launch_sample(&run, adapter, &expected, &board, &token)
                    .map_err(|error| format!("{} on {}, attempt {attempt}: {error}", project.display(), adapter.label))?;
                sample["attempt"] = json!(attempt);
                samples.push(sample);
            }
        }
    }
    Ok(samples)
}

fn launch_sample(run: &Run, adapter: &Adapter, project: &Path, board: &Path, token: &str) -> Result<Value, String> {
    if !run.success {
        return Err(format!("app exited with {}", run.status));
    }
    let unique = |prefix: &str| {
        let mut lines = run.lines.iter().filter_map(|(_, line)| line.strip_prefix(prefix));
        let line = lines.next().ok_or_else(|| format!("missing {prefix}"))?;
        if lines.next().is_some() {
            return Err(format!("duplicate {prefix}"));
        }
        Ok(line)
    };
    let gpu = unique("rune: GPU \"")?.split_once('"').ok_or("malformed GPU name")?.0;
    let model = gpu.replace("(R)", "").replace(" Graphics", "");
    if !model.ends_with(adapter.label) {
        return Err(format!("expected {}, got {gpu}", adapter.label));
    }
    let pixels: Value = serde_json::from_str(unique("rune-first-pixels ")?).map_err(|error| error.to_string())?;
    if pixels["pixel_bytes"].as_u64() != Some(1440 * 900 * 4) {
        return Err("missing or wrong-sized first readback".into());
    }
    let readback = pixels["headless_ms"].as_f64().filter(|ms| ms.is_finite() && *ms > 0.0).ok_or("invalid first readback time")?;
    let marker = unique("kelvin-launch ").map_err(|error| {
        let reason = run.lines.iter().find(|(_, line)| line.starts_with("kelvin: launch probe")).map(|(_, line)| line.as_str()).unwrap_or("no probe diagnostic");
        format!("{error} ({reason})")
    })?;
    let mut sample: Value = serde_json::from_str(marker).map_err(|error| error.to_string())?;
    if sample["run"] != token || sample["project"] != project.to_str().ok_or("invalid project path")?
        || sample["board"] != board.to_str().ok_or("invalid board path")?
        || sample["footprint"].as_str().is_none_or(str::is_empty)
        || !matches!(sample["pick"].as_str(), Some("primary" | "alternate"))
    {
        return Err("wrong launch, project, board or pick target".into());
    }
    let mut previous = 0.0;
    for key in ["frame_encoded_ms", "useful_frame_by_ms", "first_pick_ms", "editable_by_ms"] {
        let time = sample[key].as_f64().ok_or_else(|| format!("missing or invalid {key}"))?;
        if !time.is_finite() || time <= 0.0 || time < previous {
            return Err(format!("impossible {key}"));
        }
        previous = time;
    }
    if readback > sample["useful_frame_by_ms"].as_f64().ok_or("missing useful frame")? {
        return Err("readback duration exceeds time since app start".into());
    }
    sample["rune_headless_to_readback_ms"] = json!(readback);
    sample["gpu"] = json!(gpu);
    Ok(sample)
}
