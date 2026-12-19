use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs};

use kelvin_engine::core::{Call, DocId, Engine};
use kelvin_engine::pcb::board::Board;
use kelvin_engine::pcb::pad::PadAttrib;
use kelvin_engine::pcb::track::BoardTrack;
use serde_json::{Value, json};

const BOARDS: [&str; 10] = [
    "ecc83/ecc83-pp.kicad_pcb",
    "sonde xilinx/sonde xilinx.kicad_pcb",
    "video/video.kicad_pcb",
    "pic_programmer/pic_programmer.kicad_pcb",
    "interf_u/interf_u.kicad_pcb",
    "multichannel/multichannel_mixer.kicad_pcb",
    "stickhub/StickHub.kicad_pcb",
    "openair-max/One-Air-Max.kicad_pcb",
    "cm5_minima/CM5_MINIMA_3.kicad_pcb",
    "kit-dev-coldfire-xilinx_5213/kit-dev-coldfire-xilinx_5213.kicad_pcb",
];

const CLI_TIMEOUT: Duration = Duration::from_secs(1800);

struct Connection {
    net: String,
    from: [i64; 2],
    to: [i64; 2],
    layer: String,
    items: Vec<String>,
}

fn connections(board: &Board) -> Vec<Connection> {
    let mut out = Vec::new();
    for (code, name) in board.nets.iter().enumerate().skip(1) {
        let code = code as i32;
        let pads: Vec<_> = board
            .footprints
            .iter()
            .flat_map(|fp| fp.pads.iter())
            .filter(|pad| pad.net == code && pad.attribute != PadAttrib::Npth)
            .collect();
        let has_zone = board.zones.iter().chain(board.footprints.iter().flat_map(|fp| fp.zones.iter())).any(|z| z.net == code);
        let tracks: Vec<&BoardTrack> = board.tracks.iter().filter(|t| track_net(t) == code).collect();
        let Some(layer) = tracks.iter().find_map(|t| match t {
            BoardTrack::Track(track) => Some(track.layer),
            BoardTrack::Via(_) => None,
        }) else {
            continue;
        };
        if pads.len() != 2 || has_zone {
            continue;
        }
        let at = |pad: &kelvin_engine::pcb::pad::Pad| {
            let p = pad.shape_pos(layer);
            [i64::from(p.x), i64::from(p.y)]
        };
        out.push(Connection {
            net: name.clone(),
            from: at(pads[0]),
            to: at(pads[1]),
            layer: board.layer_name(layer),
            items: tracks.iter().map(|t| track_uuid(t)).collect(),
        });
    }
    out
}

fn track_net(track: &BoardTrack) -> i32 {
    match track {
        BoardTrack::Track(t) => t.net,
        BoardTrack::Via(v) => v.net,
    }
}

fn track_uuid(track: &BoardTrack) -> String {
    match track {
        BoardTrack::Track(t) => t.uuid.to_string(),
        BoardTrack::Via(v) => v.uuid.to_string(),
    }
}

struct Rng(u64);

impl Rng {
    fn next(&mut self, bound: usize) -> usize {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        (self.0.wrapping_mul(0x2545_f491_4f6c_dd1d) >> 33) as usize % bound
    }
}

pub(crate) fn copy_project(board: &Path, dir: &Path) -> PathBuf {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir).expect("create the trial directory");
    for ext in ["kicad_pcb", "kicad_pro", "kicad_prl", "kicad_dru"] {
        let file = board.with_extension(ext);
        if file.exists() {
            fs::copy(&file, dir.join(file.file_name().expect("a file name"))).expect("copy a project file");
        }
    }
    dir.join(board.file_name().expect("a board has a name"))
}

fn kicad_cli(args: &[&str], file: &Path) -> Result<(), String> {
    let mut command = crate::kicad_cli::command();
    command.args(args).arg(file).stdout(Stdio::null()).stderr(Stdio::null());
    crate::oracle_run::run_oracle(&mut command, CLI_TIMEOUT, &[0])
}

type DrcCounts = (BTreeMap<String, usize>, usize, usize);

fn drc(board: &Path) -> Result<DrcCounts, String> {
    let out = board.with_extension("drc.json");
    let _ = fs::remove_file(&out);
    let output = out.to_string_lossy().to_string();
    let args = ["pcb", "drc", "--format", "json", "--severity-all", "--refill-zones", "--output", output.as_str()];
    kicad_cli(&args, board)?;
    drc_counts(&out).ok_or_else(|| format!("the report {} is missing or cut", out.display()))
}

fn drc_counts(report: &Path) -> Option<DrcCounts> {
    let report: Value = serde_json::from_str(&fs::read_to_string(report).ok()?).ok()?;
    let mut types = BTreeMap::new();
    for violation in report["violations"].as_array()? {
        *types.entry(violation["type"].as_str().unwrap_or_default().to_string()).or_insert(0) += 1;
    }
    let unconnected = report["unconnected_items"].as_array()?;
    let split = |item: &Value| {
        let ids: Vec<_> = item["items"].as_array().map_or(Vec::new(), |items| items.iter().map(|i| i["uuid"].as_str().unwrap_or_default()).collect());
        ids.len() == 2 && ids[0] == ids[1] && item["items"][0]["description"].as_str().is_some_and(|d| d.starts_with("Zone"))
    };
    let splits = unconnected.iter().filter(|item| split(item)).count();
    Some((types, unconnected.len() - splits, splits))
}

fn added(before: &BTreeMap<String, usize>, after: &BTreeMap<String, usize>) -> Vec<String> {
    after.iter().filter(|(ty, n)| **n > before.get(*ty).copied().unwrap_or(0)).map(|(ty, n)| format!("{ty} +{}", n - before.get(ty).copied().unwrap_or(0))).collect()
}

enum Trial {
    Completed { millis: u128, pour_splits: usize },
    Failed(String),
    Broken(String),
}

fn trial(source: &Path, dir: &Path, connection: &Connection, before: &DrcCounts) -> Trial {
    let board = copy_project(source, dir);
    let mut engine = match Engine::open(&board) {
        Ok(engine) => engine,
        Err(e) => return Trial::Broken(format!("open: {e}")),
    };
    let delete = Call { command: "item.delete".into(), args: json!({ "ids": connection.items }) };
    if let Err(e) = engine.apply_batch(&[delete]) {
        return Trial::Broken(format!("delete: {e}"));
    }
    let unrouted = engine.design().render(DocId::Board);
    let args = json!({ "from": connection.from, "to": connection.to, "net": connection.net, "layer": connection.layer, "mode": "shove" });
    let started = Instant::now();
    let applied = engine.apply_batch(&[Call { command: "board.route".into(), args }]);
    let millis = started.elapsed().as_millis();
    if let Err(e) = applied {
        return Trial::Failed(e.error.to_string());
    }
    let routed = engine.design().render(DocId::Board);
    engine.undo();
    if engine.design().render(DocId::Board) != unrouted {
        return Trial::Broken("undo does not give back the unrouted board".into());
    }
    engine.redo();
    if engine.design().render(DocId::Board) != routed {
        return Trial::Broken("redo does not give back the routed board".into());
    }
    if let Err(e) = engine.save() {
        return Trial::Broken(format!("save: {e}"));
    }

    let mut problems = Vec::new();
    let mut pour_splits = 0;
    let upgraded = copy_project(&board, &dir.join("upgrade"));
    if let Err(reason) = kicad_cli(&["pcb", "upgrade", "--force"], &upgraded) {
        problems.push(format!("kicad-cli pcb upgrade failed: {reason}"));
    } else if lf(&upgraded).is_none() || lf(&upgraded) != lf(&board) {
        problems.push("kicad-cli pcb upgrade --force changes the saved file".to_string());
    }
    match drc(&board) {
        Ok(after) => {
            problems.extend(added(&before.0, &after.0).into_iter().map(|added| format!("added {added}")));
            if after.1 > before.1 {
                problems.push(format!("added unconnected +{}", after.1 - before.1));
            }
            pour_splits = after.2.saturating_sub(before.2);
        }
        Err(reason) => problems.push(format!("kicad-cli pcb drc failed: {reason}")),
    }
    if problems.is_empty() { Trial::Completed { millis, pour_splits } } else { Trial::Broken(problems.join(", ")) }
}

fn lf(path: &Path) -> Option<String> {
    fs::read_to_string(path).map(|text| text.replace("\r\n", "\n")).ok()
}

fn base(source: &Path, dir: &Path) -> Result<PathBuf, String> {
    let board = dir.join(source.file_name().expect("a board has a name"));
    if board.exists() {
        return Ok(board);
    }
    let copy = copy_project(source, dir);
    kicad_cli(&["pcb", "upgrade", "--force"], &copy).map(|()| copy)
}

pub fn route_oracle(args: &[&str]) -> ExitCode {
    let seed: u64 = args.first().and_then(|s| s.parse().ok()).unwrap_or(1);
    let count: usize = args.get(1).and_then(|s| s.parse().ok()).unwrap_or(1);
    let demos = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos");
    let root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("router-board");
    let mut rng = Rng(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1);
    let (mut attempted, mut completed, mut failed, mut broken, mut split_pours) = (0, 0, Vec::new(), Vec::new(), 0);
    let mut oracle_failed: Vec<String> = Vec::new();

    for name in BOARDS {
        let demo = demos.join(name);
        let stem = demo.file_stem().expect("a board has a name").to_string_lossy().replace(' ', "_");
        let source = match base(&demo, &root.join(&stem).join("base")) {
            Ok(source) => source,
            Err(reason) => {
                println!("ORACLE FAILED {name}: the upgrade of the original board failed: {reason}");
                oracle_failed.push(name.to_string());
                continue;
            }
        };
        let before_dir = root.join(&stem).join("before");
        let before_report = before_dir.join(source.file_name().expect("a board has a name")).with_extension("drc.json");
        let before = drc_counts(&before_report).map_or_else(|| drc(&copy_project(&source, &before_dir)), Ok);
        let before = match before {
            Ok(before) => before,
            Err(reason) => {
                println!("ORACLE FAILED {name}: the check of the original board failed: {reason}");
                oracle_failed.push(name.to_string());
                continue;
            }
        };
        let board = match kelvin_engine::pcb::parse_board(&fs::read_to_string(&source).expect("read the board")) {
            Ok(board) => board,
            Err(e) => {
                println!("{name}: {e}");
                continue;
            }
        };
        let candidates = connections(&board);
        if candidates.is_empty() {
            println!("{name}: no two-pad connection");
            continue;
        }
        for k in 0..count {
            let connection = &candidates[rng.next(candidates.len())];
            let dir = root.join(&stem).join(format!("trial-{seed}-{k}"));
            attempted += 1;
            let label = format!("{name} net {:?} ({} items, {} candidates)", connection.net, connection.items.len(), candidates.len());
            match trial(&source, &dir, connection, &before) {
                Trial::Completed { millis, pour_splits } => {
                    completed += 1;
                    split_pours += pour_splits;
                    println!("completed {label} in {millis} ms, pour splits {pour_splits}");
                    let _ = fs::remove_dir_all(&dir);
                }
                Trial::Failed(reason) => {
                    println!("failed    {label}: {reason}");
                    failed.push(format!("{label}: {reason}"));
                }
                Trial::Broken(reason) => {
                    println!("BROKEN    {label}: {reason}");
                    broken.push(format!("{label}: {reason}"));
                }
            }
        }
    }

    println!("attempted {attempted}, completed {completed}, failed {}, broken (added violation, undo, save or upgrade) {}, oracle failed (the oracle did not end with exit code 0 or left no whole report) {}, pour splits (a zone of the board cut into islands by the new copper, which KiCad's refill reports as a missing connection of the zone with itself) {split_pours}", failed.len(), broken.len(), oracle_failed.len());
    for line in failed.iter().take(10) {
        println!("  failure: {line}");
    }
    if broken.is_empty() && oracle_failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

#[cfg(test)]
mod tests {
}
