use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs};

use kelvin_engine::jobs::Job;

use crate::model3d::{prepare, Models, BOARDS, MODEL_BOARDS, STEP_BOARDS};

const SIDES: [&str; 6] = ["top", "bottom", "left", "right", "front", "back"];

const PRESET_BOARDS: &[&str] = &["pic_programmer/pic_programmer.kicad_pcb", "microwave/microwave.kicad_pcb", "stickhub/StickHub.kicad_pcb"];

const PRESETS: [(&str, &[&str]); 3] = [("Blue mask", &[]), ("Bare copper", &[]), ("legacy colors", &["--use-board-stackup-colors"])];

const PRESET_COLOUR_TOLERANCE: f64 = 2.0;

const PRESET_SIDES: [&str; 2] = ["top", "bottom"];

const QUALITY_PICTURES: [(&str, &[&str]); 3] = [
    ("high-top", &["--quality", "high"]),
    ("high-bottom", &["--quality", "high", "--side", "bottom"]),
    ("high-iso", &["--quality", "high", "--perspective", "--rotate", "-45,0,45"]),
];

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Gate {
    Plain,
    Models,
    Step,
    Presets,
    Quality,
}

const FIXTURE_BOARDS: &[&str] = &["idf/idf.kicad_pcb", "idfboard/idfboard.kicad_pcb", "iges/iges.kicad_pcb", "items/items.kicad_pcb", "backdrill/backdrill.kicad_pcb", "machining/machining.kicad_pcb"];

const STEP_FIXTURES: &[&str] = &["coil/coil.kicad_pcb"];

const COVERAGE_TOLERANCE: f64 = 0.02;

const COVERAGE_ALPHA: u8 = 128;

const MODELS_COVERAGE_ALPHA: u8 = 1;

const TIMEOUT: Duration = Duration::from_secs(600);

const BENCH_FRAMES: usize = 120;

struct Picture {
    size: (usize, usize),
    rgba: Vec<u8>,
}

fn read_png(path: &Path) -> Option<Picture> {
    let mut decoder = png::Decoder::new(std::io::BufReader::new(fs::File::open(path).ok()?));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    (info.color_type == png::ColorType::Rgba).then_some(())?;
    buf.truncate(info.buffer_size());
    Some(Picture { size: (info.width as usize, info.height as usize), rgba: buf })
}

fn premultiplied(pixel: &[u8]) -> [f64; 4] {
    let alpha = f64::from(pixel[3]) / 255.0;
    [f64::from(pixel[0]) * alpha, f64::from(pixel[1]) * alpha, f64::from(pixel[2]) * alpha, f64::from(pixel[3])]
}

fn coverage(picture: &Picture, threshold: u8) -> Vec<bool> {
    picture.rgba.chunks_exact(4).map(|pixel| pixel[3] >= threshold).collect()
}

fn near(covered: &[bool], (width, height): (usize, usize)) -> Vec<bool> {
    (0..width * height)
        .map(|i| {
            let (x, y) = (i % width, i / width);
            (y.saturating_sub(1)..(y + 2).min(height)).any(|ny| (x.saturating_sub(1)..(x + 2).min(width)).any(|nx| covered[ny * width + nx]))
        })
        .collect()
}

fn difference(ours: &Picture, theirs: &Picture, threshold: u8) -> (f64, f64) {
    let (covered_ours, covered_theirs) = (coverage(ours, threshold), coverage(theirs, threshold));
    let (near_ours, near_theirs) = (near(&covered_ours, ours.size), near(&covered_theirs, theirs.size));
    let (mut either, mut one, mut sum) = (0usize, 0usize, 0.0);
    for (i, (a, b)) in ours.rgba.chunks_exact(4).zip(theirs.rgba.chunks_exact(4)).enumerate() {
        if !covered_ours[i] && !covered_theirs[i] {
            continue;
        }
        either += 1;
        if covered_ours[i] && !near_theirs[i] || covered_theirs[i] && !near_ours[i] {
            one += 1;
        }
        let (a, b) = (premultiplied(a), premultiplied(b));
        sum += (0..4).map(|c| (a[c] - b[c]).abs()).sum::<f64>() / 4.0;
    }
    if either == 0 {
        return (0.0, 0.0);
    }
    (one as f64 / either as f64, sum / either as f64)
}

fn write_comparison(ours: &Picture, theirs: &Picture, path: &Path) {
    let (width, height) = ours.size;
    let on_grey = |pixel: &[u8]| -> [u8; 3] {
        let alpha = u32::from(pixel[3]);
        [0, 1, 2].map(|c| ((u32::from(pixel[c]) * alpha + 128 * (255 - alpha)) / 255) as u8)
    };
    let rgb: Vec<u8> = ours.rgba.chunks_exact(4).chain(theirs.rgba.chunks_exact(4)).flat_map(on_grey).collect();
    let file = fs::File::create(path).expect("create the comparison picture");
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), width as u32, (height * 2) as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("comparison PNG header");
    writer.write_image_data(&rgb).expect("comparison PNG data");
}

fn library_models(board: &Path, models_dir: &Path) -> (usize, usize) {
    let text = fs::read_to_string(board).expect("read the board");
    let names: Vec<&str> = text
        .match_indices("(model \"${KICAD")
        .filter_map(|(at, found)| text[at + found.len()..].split('"').next())
        .filter_map(|name| name.split_once("_3DMODEL_DIR}/").map(|(_, path)| path))
        .collect();
    let absent = names.iter().filter(|path| !models_dir.join(Path::new(path).with_extension("step")).exists()).count();
    (names.len(), absent)
}

fn summary_numbers(line: &str, label: &str) -> Option<Vec<f64>> {
    let rest = line.strip_prefix(label)?;
    Some(rest.split([' ', ',']).filter_map(|word| word.parse().ok()).collect())
}

fn compare_each(command: &str, boards: &[&str]) -> ExitCode {
    let exe = env::current_exe().expect("the path of the xtask binary");
    let (mut totals, mut failed_boards) = ([0.0f64; 6], Vec::new());
    for relative in boards {
        let output = Command::new(&exe).args([command, relative]).stderr(Stdio::inherit()).output().expect("start a child compare");
        let text = String::from_utf8_lossy(&output.stdout);
        print!("{text}");
        let mut summarised = false;
        for line in text.lines() {
            if let Some(n) = summary_numbers(line, "render3d-compare: ").filter(|n| n.len() == 5) {
                (totals[0], totals[1], totals[2], totals[3]) = (totals[0] + n[0], totals[1] + n[1], totals[2].max(n[3]), totals[3] + n[4]);
                summarised = true;
            }
            if let Some(n) = summary_numbers(line, "library models dropped: ").filter(|n| n.len() == 2) {
                (totals[4], totals[5]) = (totals[4] + n[0], totals[5] + n[1]);
            }
        }
        if !summarised || !output.status.success() {
            failed_boards.push(*relative);
        }
    }
    println!(
        "{command}, one process per board: {} pictures, {} within {:.0} % coverage, largest colour difference {:.1}, {} failed",
        totals[0],
        totals[1],
        COVERAGE_TOLERANCE * 100.0,
        totals[2],
        totals[3]
    );
    if command.ends_with("models") {
        println!("library models dropped: {}, {} of them without a STEP file in the partial KiCad install", totals[4], totals[5]);
    }
    for board in &failed_boards {
        println!("FAIL {board}");
    }
    if failed_boards.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn copy_fixture(board: &Path, work: &Path) -> PathBuf {
    let copy = work.join(board.file_name().expect("a board has a name"));
    if !copy.exists() {
        fs::create_dir_all(work).expect("create the work directory");
        for entry in fs::read_dir(board.parent().expect("a board has a directory")).expect("list the fixture directory") {
            let path = entry.expect("a fixture file").path();
            fs::copy(&path, work.join(path.file_name().expect("a file has a name"))).expect("copy a fixture file");
        }
    }
    copy
}

fn with_preset_settings(oracle: &Path, args: &[&str]) -> Option<ExitCode> {
    let config = oracle.join("config");
    if env::var_os("KICAD_CONFIG_HOME").is_some_and(|home| Path::new(&home) == config) {
        return None;
    }
    let version = config.join("10.0");
    let _ = fs::remove_dir_all(version.join("colors"));
    fs::create_dir_all(&version).expect("create the settings directory");
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/render3d/presets/3d_viewer.json");
    fs::copy(fixture, version.join("3d_viewer.json")).expect("copy the presets fixture");
    let exe = env::current_exe().expect("the path of the xtask binary");
    let status = Command::new(exe).args(args).env("KICAD_CONFIG_HOME", &config).status().expect("start the gate with the settings directory");
    Some(if status.success() { ExitCode::SUCCESS } else { ExitCode::FAILURE })
}

fn pictures_of(gate: Gate) -> Vec<(String, Vec<&'static str>)> {
    match gate {
        Gate::Plain | Gate::Models | Gate::Step => SIDES.iter().map(|&side| (side.to_owned(), vec!["--side", side])).collect(),
        Gate::Quality => QUALITY_PICTURES.iter().map(|&(name, options)| (name.to_owned(), options.to_vec())).collect(),
        Gate::Presets => PRESETS
            .iter()
            .flat_map(|&(preset, flags)| {
                PRESET_SIDES.iter().map(move |&side| {
                    let name = format!("{}-{side}", preset.replace(' ', "-"));
                    (name, [&["--side", side, "--preset", preset][..], flags].concat())
                })
            })
            .collect(),
    }
}

pub fn compare(gate: Gate, filter: Option<&str>) -> ExitCode {
    let (command, directory, boards, kind) = match gate {
        Gate::Models => ("render3d-compare-models", "3d-render-models", [MODEL_BOARDS, FIXTURE_BOARDS].concat(), Models::Project),
        Gate::Step => ("render3d-compare-step", "3d-render-step", [STEP_BOARDS, STEP_FIXTURES].concat(), Models::Library),
        Gate::Plain => ("render3d-compare", "3d-render", BOARDS.to_vec(), Models::None),
        Gate::Presets => ("render3d-compare-presets", "3d-render-presets", PRESET_BOARDS.to_vec(), Models::None),
        Gate::Quality => ("render3d-compare-quality", "3d-render-quality", [MODEL_BOARDS, FIXTURE_BOARDS].concat(), Models::Project),
    };
    let models = matches!(gate, Gate::Models | Gate::Step | Gate::Quality);
    let dropping = matches!(gate, Gate::Models | Gate::Quality);
    let oracle = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join(directory);
    if gate == Gate::Presets {
        let args: Vec<&str> = [command].into_iter().chain(filter).collect();
        if let Some(code) = with_preset_settings(&oracle, &args) {
            return code;
        }
    }
    let Some(filter) = filter else { return compare_each(command, &boards) };
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/render3d");
    let demos = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos");
    let models_dir = crate::kicad_cli::install().join("share/kicad/3dmodels");
    let (mut pictures, mut largest, mut failed) = (0, 0.0f64, Vec::new());
    let (mut dropped, mut absent) = (0, 0);
    for relative in boards.iter().filter(|b| b.contains(filter)) {
        let fixture = FIXTURE_BOARDS.contains(relative) || STEP_FIXTURES.contains(relative);
        let board = if fixture { fixtures.join(relative) } else { demos.join(relative) };
        let stem = board.file_stem().expect("a board has a name").to_string_lossy().into_owned();
        let work = oracle.join(&stem);
        let copy = if fixture { copy_fixture(&board, &work) } else { prepare(&board, &work, kind, &demos) };
        if dropping {
            let (board_dropped, board_absent) = library_models(&board, &models_dir);
            println!("{stem}: {board_dropped} library models dropped, {board_absent} of them without a STEP file in the install");
            (dropped, absent) = (dropped + board_dropped, absent + board_absent);
        }
        for (side, options) in pictures_of(gate) {
            pictures += 1;
            let name = format!("{stem} {side}");
            let expected_path = work.join(format!("kicad-{side}.png"));
            if !crate::oracle_run::stored(&expected_path) {
                let started = Instant::now();
                let mut command = crate::kicad_cli::command();
                command.args(["pcb", "render"]).args(&options).arg("-o").arg(&expected_path).arg(&copy);
                let produced = crate::oracle_run::produce(&mut command, TIMEOUT, &expected_path).map_err(|error| format!("{name}: {error}"));
                println!("{name}: kicad-cli {} in {:.1} s", if produced.is_ok() { "ended with exit code 0" } else { "failed" }, started.elapsed().as_secs_f64());
                if let Err(error) = produced {
                    failed.push(error);
                    continue;
                }
            }
            let actual_path = work.join(format!("kelvin-{side}.png"));
            let _ = fs::remove_file(&actual_path);
            let started = Instant::now();
            let argv: Vec<String> = ["kelvin", "pcb", "render"]
                .into_iter()
                .chain(options.iter().copied())
                .chain(["-o"])
                .map(|s| s.to_string())
                .chain([actual_path.to_string_lossy().into_owned(), copy.to_string_lossy().into_owned()])
                .collect();
            let outcome = kelvin_ax::cli::execute(&argv);
            let seconds = started.elapsed().as_secs_f64();
            let (Some(theirs), Some(ours)) = (read_png(&expected_path), read_png(&actual_path)) else {
                failed.push(format!("{name}: an output is missing (Kelvin exit {}: {}{})", outcome.code, outcome.stdout, outcome.stderr));
                continue;
            };
            if ours.size != theirs.size {
                failed.push(format!("{name}: Kelvin {:?} pixels, kicad-cli {:?}", ours.size, theirs.size));
                continue;
            }
            write_comparison(&ours, &theirs, &work.join(format!("compare-{side}.png")));
            let (coverage, colour) = difference(&ours, &theirs, if models { MODELS_COVERAGE_ALPHA } else { COVERAGE_ALPHA });
            largest = largest.max(colour);
            println!("{name}: coverage differs in {:.2} %, colour difference {colour:.1} (Kelvin {seconds:.1} s)", coverage * 100.0);
            if coverage > COVERAGE_TOLERANCE {
                failed.push(format!("{name}: coverage differs in {:.2} %", coverage * 100.0));
            }
            if gate == Gate::Presets && colour > PRESET_COLOUR_TOLERANCE {
                failed.push(format!("{name}: colour differs by {colour:.1}"));
            }
        }
    }
    println!(
        "render3d-compare: {pictures} pictures, {} within {:.0} % coverage, largest colour difference {largest:.1}, {} failed",
        pictures - failed.len(),
        COVERAGE_TOLERANCE * 100.0,
        failed.len()
    );
    if dropping {
        println!("library models dropped: {dropped}, {absent} of them without a STEP file in the partial KiCad install");
    }
    for failure in &failed {
        println!("FAIL {failure}");
    }
    if failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

pub fn bench(board: Option<&str>) -> ExitCode {
    let demos = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos");
    let board = board.map_or_else(|| demos.join("jetson-agx-thor-baseboard/jetson-agx-thor-baseboard.kicad_pcb"), PathBuf::from);
    let argv: Vec<String> = ["kelvin", "pcb", "render", "-o", "bench.png"].iter().map(|s| s.to_string()).chain([board.to_string_lossy().into_owned()]).collect();
    let job = match kelvin_ax::cli::job_from_argv(&argv) {
        Ok(Job::PcbRender(job)) => job,
        Ok(_) => unreachable!("pcb render makes a render job"),
        Err(failure) => {
            eprintln!("render3d-bench: {}", failure.message.unwrap_or_default());
            return ExitCode::FAILURE;
        }
    };
    let times = match kelvin_ax::cli::pcb_render::frame_times(&job, BENCH_FRAMES, std::f32::consts::TAU / BENCH_FRAMES as f32) {
        Ok(times) => times,
        Err(messages) => {
            eprintln!("render3d-bench: {messages}");
            return ExitCode::FAILURE;
        }
    };
    let mut frames = times.frames.clone();
    frames.sort();
    let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
    let mean = frames.iter().map(|frame| ms(*frame)).sum::<f64>() / frames.len() as f64;
    println!(
        "render3d-bench {}: {} triangles, load {:.1} s; {} frames of {}x{}: median {:.2} ms, mean {mean:.2} ms, 95th percentile {:.2} ms, slowest {:.2} ms",
        board.file_stem().expect("a board has a name").to_string_lossy(),
        times.triangles,
        times.load.as_secs_f64(),
        frames.len(),
        job.width,
        job.height,
        ms(frames[frames.len() / 2]),
        ms(frames[frames.len() * 95 / 100]),
        ms(frames[frames.len() - 1]),
    );
    ExitCode::SUCCESS
}

