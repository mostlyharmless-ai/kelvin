use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs};

use kelvin_engine::geom::util::ki_round;
use kelvin_engine::geom::V2;
use kelvin_engine::pcb::board::Board;
use kelvin_engine::pcb::board_connected_item::ItemRef;
use kelvin_engine::pcb::connectivity::{build_connectivity, ConnectivityData};
use kelvin_engine::pcb::layer::Lset;
use kelvin_engine::pcb::track::BoardTrack;
use kelvin_engine::pcb::{self};
use serde_json::Value;

const EXTENDED_ERROR_LIMIT: usize = 499;

pub(super) type Point = (i64, i64);
pub(super) type Anchors = HashMap<String, Vec<Point>>;

pub(super) struct Theirs {
    pub pos: Point,
    pub uuid: String,
}

pub(super) struct Ours {
    pub pos: Point,
    pub uuid: String,
    pub anchor: Point,
}

struct Report {
    shown: String,
    has_fills: bool,
    expected: usize,
    differences: Vec<String>,
    ties: usize,
}

pub fn compare(filter: Option<&str>) -> ExitCode {
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let oracle_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("drc");
    let (mut reports, mut missing, mut errors) = (Vec::new(), 0, Vec::new());
    for path in super::corpus(&["kicad_pcb"]) {
        let relative = path.strip_prefix(&ref_root).expect("corpus files are under the reference root");
        let shown = relative.to_string_lossy().replace('\\', "/");
        if filter.is_some_and(|f| !shown.contains(f)) {
            continue;
        }
        let Ok(oracle) = fs::read_to_string(oracle_root.join(relative).with_extension("json")) else {
            missing += 1;
            continue;
        };
        let oracle: Value = serde_json::from_str(&oracle).expect("kicad-cli writes valid JSON");
        let source = match fs::read_to_string(&path) {
            Ok(source) => source,
            Err(e) => {
                errors.push(format!("{shown}: {e}"));
                continue;
            }
        };
        let mut board = match pcb::parse_board(&source) {
            Ok(board) => board,
            Err(e) => {
                errors.push(format!("{shown}: {e}"));
                continue;
            }
        };
        let started = Instant::now();
        let (ours, anchors) = unconnected(&mut board, &oracle);
        let elapsed = started.elapsed();
        if filter.is_some() {
            println!("{shown}: {} edges in {:.2} s", ours.len(), elapsed.as_secs_f64());
        }
        let expected = expected_edges(&oracle);
        let has_fills = board.zones.iter().any(|z| z.fills.values().any(|f| !f.outlines.is_empty()));
        let (differences, ties) = differences(&expected, &ours, &anchors);
        reports.push(Report { shown, has_fills, expected: expected.len(), differences, ties });
    }
    for zones in [false, true] {
        let group: Vec<&Report> = reports.iter().filter(|r| r.has_fills == zones).collect();
        let different: Vec<&&Report> = group.iter().filter(|r| !r.differences.is_empty()).collect();
        let label = if zones { "boards with zone fills" } else { "boards without zone fills" };
        let edges: usize = group.iter().map(|r| r.expected).sum();
        let ties: usize = group.iter().map(|r| r.ties).sum();
        println!(
            "{label}: equal {}, different {} ({edges} expected edges, {ties} co-located ties)",
            group.len() - different.len(),
            different.len()
        );
        for report in different {
            println!("DIFF {} ({} expected, {} differences)", report.shown, report.expected, report.differences.len());
            for line in report.differences.iter().take(3) {
                println!("    {line}");
            }
        }
    }
    println!("no oracle: {missing}, errors: {}", errors.len());
    for e in &errors {
        println!("ERROR {e}");
    }
    let all_equal = reports.iter().all(|r| r.differences.is_empty()) && errors.is_empty();
    if all_equal { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

pub(crate) fn ignored(oracle: &Value) -> bool {
    oracle["ignored_checks"].as_array().is_some_and(|checks| checks.iter().any(|c| c["key"] == "unconnected_items"))
}

fn unconnected(board: &mut Board, oracle: &Value) -> (Vec<(Ours, Ours)>, Anchors) {
    build_connectivity(board);
    let data = ConnectivityData::build(board);
    let (edges, anchors) = edges_of(board, &data);
    if ignored(oracle) {
        return (Vec::new(), anchors);
    }
    (edges, anchors)
}

pub(crate) fn edges_of(board: &Board, data: &ConnectivityData) -> (Vec<(Ours, Ours)>, Anchors) {
    let anchors = anchors(board, data);
    let end = |board: &Board, item: ItemRef, anchor: V2| {
        let pos = board.item_position(item);
        Ours { pos: (pos.x as i64, pos.y as i64), uuid: board.item_uuid(item).to_string(), anchor: (anchor.x as i64, anchor.y as i64) }
    };
    let edges = data
        .unconnected_edges()
        .into_iter()
        .take(EXTENDED_ERROR_LIMIT)
        .map(|e| (end(board, e.source, e.source_pos), end(board, e.target, e.target_pos)))
        .collect();
    (edges, anchors)
}

pub(super) fn anchors(board: &Board, data: &ConnectivityData) -> Anchors {
    let mut anchors: Anchors = HashMap::new();
    for item in data.algo.list.items.iter().filter(|i| i.valid()) {
        let entry = anchors.entry(board.item_uuid(item.parent).to_string()).or_default();
        entry.extend(item.anchors().iter().map(|&a| {
            let p = data.algo.list.anchors[a].pos;
            (p.x as i64, p.y as i64)
        }));
    }
    anchors
}

pub(crate) fn expected_edges(oracle: &Value) -> Vec<(Theirs, Theirs)> {
    let end = |item: &Value| {
        let nm = |v: &Value| (v.as_f64().expect("a coordinate") * 1e6).round() as i64;
        Theirs { pos: (nm(&item["pos"]["x"]), nm(&item["pos"]["y"])), uuid: item["uuid"].as_str().unwrap_or_default().to_string() }
    };
    oracle["unconnected_items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| {
            let items = v["items"].as_array().expect("an unconnected item names two items");
            (end(&items[0]), end(&items[1]))
        })
        .collect()
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Match {
    Exact,
    Tie,
}

pub(super) fn end_match(theirs: &Theirs, ours: &Ours, anchors: &Anchors) -> Option<Match> {
    if theirs.uuid == ours.uuid && theirs.pos == ours.pos {
        return Some(Match::Exact);
    }
    match anchors.get(&theirs.uuid) {
        Some(points) if points.contains(&ours.anchor) => Some(Match::Tie),
        None if theirs.pos == ours.pos => Some(Match::Exact),
        _ => None,
    }
}

pub(crate) fn differences(expected: &[(Theirs, Theirs)], ours: &[(Ours, Ours)], anchors: &Anchors) -> (Vec<String>, usize) {
    matched_differences(expected, ours, anchors, false)
}

pub(crate) fn differences_either_way(expected: &[(Theirs, Theirs)], ours: &[(Ours, Ours)], anchors: &Anchors) -> (Vec<String>, usize) {
    matched_differences(expected, ours, anchors, true)
}

fn matched_differences(expected: &[(Theirs, Theirs)], ours: &[(Ours, Ours)], anchors: &Anchors, either_way: bool) -> (Vec<String>, usize) {
    let mut used = vec![false; ours.len()];
    let mut unmatched: Vec<&(Theirs, Theirs)> = expected.iter().collect();
    let mut ties = 0;
    let edge_match = |t: &(Theirs, Theirs), o: &(Ours, Ours)| {
        let forward = || Some(end_match(&t.0, &o.0, anchors)?.max(end_match(&t.1, &o.1, anchors)?));
        let backward = || Some(end_match(&t.0, &o.1, anchors)?.max(end_match(&t.1, &o.0, anchors)?));
        if either_way { forward().into_iter().chain(backward()).min() } else { forward() }
    };
    for wanted in [Match::Exact, Match::Tie] {
        unmatched.retain(|t| match (0..ours.len()).find(|&j| !used[j] && edge_match(t, &ours[j]) == Some(wanted)) {
            Some(j) => {
                used[j] = true;
                ties += usize::from(wanted == Match::Tie);
                false
            }
            None => true,
        });
    }
    let mut out: Vec<String> = unmatched
        .iter()
        .map(|t| format!("only kicad: {} ({}, {}) - {} ({}, {})", t.0.uuid, t.0.pos.0, t.0.pos.1, t.1.uuid, t.1.pos.0, t.1.pos.1))
        .collect();
    out.extend(ours.iter().zip(&used).filter(|(_, u)| !**u).map(|(o, _)| {
        format!("only ours: {} ({}, {}) - {} ({}, {})", o.0.uuid, o.0.pos.0, o.0.pos.1, o.1.uuid, o.1.pos.0, o.1.pos.1)
    }));
    (out, ties)
}

const D356_TIMEOUT: Duration = Duration::from_secs(900);

const D356_REFUSED: [&str; 3] = [
    "qa/data/eeschema/issue24201/issue24201.kicad_pcb",
    "qa/data/eeschema/issue24201_label/issue24201.kicad_pcb",
    "qa/data/pcbnew/plugins/fakeboard.kicad_pcb",
];

pub fn ipc356_compare(filter: Option<&str>) -> ExitCode {
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let oracle_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("connectivity");
    let (mut equal, mut different, mut records, mut kicad_failed, mut refused, mut errors) = (0, Vec::new(), 0, Vec::new(), Vec::new(), Vec::new());
    for path in super::corpus(&["kicad_pcb"]) {
        let relative = path.strip_prefix(&ref_root).expect("corpus files are under the reference root");
        let shown = relative.to_string_lossy().replace('\\', "/");
        if filter.is_some_and(|f| !shown.contains(f)) {
            continue;
        }
        let theirs = match d356_oracle(&path, &oracle_root.join(relative)) {
            Ok(text) => d356_records(&text),
            Err(e) => {
                if D356_REFUSED.contains(&shown.as_str()) {
                    refused.push(format!("{shown}: {e}"));
                } else {
                    kicad_failed.push(format!("{shown}: {e}"));
                }
                continue;
            }
        };
        let mut board = match fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|s| pcb::parse_board(&s).map_err(|e| e.to_string())) {
            Ok(board) => board,
            Err(e) => {
                errors.push(format!("{shown}: {e}"));
                continue;
            }
        };
        build_connectivity(&mut board);
        let ours = our_d356_records(&board);
        records += theirs.len();
        let count = theirs.len();
        let diff = multiset_difference(theirs, ours);
        println!("{shown}: {count} kicad records, {} differences", diff.len());
        if diff.is_empty() {
            equal += 1;
        } else {
            different.push((shown, diff));
        }
    }
    println!(
        "ipc-d-356: equal {equal}, different {} ({records} kicad records), kicad-cli failed {}, refused by KiCad as expected {}, errors {}",
        different.len(),
        kicad_failed.len(),
        refused.len(),
        errors.len()
    );
    for (shown, diff) in &different {
        println!("DIFF {shown} ({} differences)", diff.len());
        for line in diff.iter().take(3) {
            println!("    {line}");
        }
    }
    for e in &kicad_failed {
        println!("KICAD-FAILED {e}");
    }
    for e in &refused {
        println!("REFUSED BY KICAD (as expected) {e}");
    }
    for e in &errors {
        println!("ERROR {e}");
    }
    if different.is_empty() && errors.is_empty() && kicad_failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn d356_oracle(board: &std::path::Path, copy: &std::path::Path) -> Result<Vec<u8>, String> {
    let (out, fail) = (copy.with_extension("d356"), copy.with_extension("d356.fail"));
    if let Ok(text) = fs::read(&out) {
        return Ok(text);
    }
    if let Ok(failure) = fs::read_to_string(&fail) {
        return Err(failure);
    }
    let dir = copy.parent().expect("a board has a directory");
    fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    let files: Vec<PathBuf> =
        std::iter::once(board.to_path_buf()).chain(["kicad_pro", "kicad_prl", "kicad_dru"].map(|e| board.with_extension(e)).into_iter().filter(|p| p.exists())).collect();
    for file in &files {
        fs::copy(file, dir.join(file.file_name().expect("a file name"))).map_err(|e| e.to_string())?;
    }
    let mut command = crate::kicad_cli::command();
    command.args(["pcb", "export", "ipcd356", "--output"]).arg(&out).arg(copy).stdout(Stdio::null()).stderr(Stdio::null());
    let ended = run_d356(&mut command, D356_TIMEOUT, &out);
    for file in &files {
        let _ = fs::remove_file(dir.join(file.file_name().expect("a file name")));
    }
    match ended.and_then(|()| fs::read(&out).map_err(|e| e.to_string())) {
        Ok(text) => Ok(text),
        Err(failure) => {
            let _ = fs::remove_file(&out);
            let _ = fs::write(&fail, &failure);
            Err(failure)
        }
    }
}

fn run_d356(command: &mut std::process::Command, limit: std::time::Duration, out: &std::path::Path) -> Result<(), String> {
    let _ = fs::remove_file(out);
    crate::oracle_run::run_oracle(command, limit, &[0])?;
    crate::oracle_run::non_empty_output(out)
}

fn d356_records(text: &[u8]) -> Vec<String> {
    text.split(|&b| b == b'\n')
        .filter(|l| l.len() >= 57 && [b"317", b"327", b"307", b"367"].iter().any(|t| l.starts_with(*t)))
        .map(|l| format!("{}{}", String::from_utf8_lossy(&l[3..32]), String::from_utf8_lossy(&l[41..57])))
        .collect()
}

fn printf_field(text: &str, width: usize) -> String {
    let mut bytes = text.as_bytes()[..text.len().min(width)].to_vec();
    bytes.resize(width, b' ');
    String::from_utf8_lossy(&bytes).into_owned()
}

fn sanitize_d356_name(name: &str, upper: bool) -> String {
    name.chars()
        .map(|c| match c {
            c if c as u32 > 126 || !c.is_ascii_graphic() => '?',
            c if upper => c.to_ascii_uppercase(),
            c => c,
        })
        .collect()
}

fn d356_signal_names(names: &BTreeSet<String>) -> HashMap<String, String> {
    const NC: &str = "N/C";
    let mut canon_count: BTreeMap<String, usize> = BTreeMap::new();
    for name in names {
        *canon_count.entry(sanitize_d356_name(name, true)).or_default() += 1;
    }
    let mut taken: BTreeSet<String> = canon_count.keys().cloned().chain([NC.to_string()]).collect();
    let mut signals = HashMap::new();
    let mut alias_index = 0;
    let digits = b"0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZ";
    let alias = |index: usize| -> String {
        std::iter::once('M').chain([36 * 36 * 36, 36 * 36, 36, 1].map(|div| digits[(index / div) % 36] as char)).collect()
    };
    for name in names {
        let candidate = sanitize_d356_name(name, true);
        if candidate.chars().count() <= 14 && candidate != NC && canon_count[&candidate] == 1 {
            signals.insert(name.clone(), candidate);
        }
    }
    for name in names {
        if signals.contains_key(name) {
            continue;
        }
        let mut canon = alias(alias_index);
        alias_index += 1;
        while !taken.insert(canon.clone()) {
            canon = alias(alias_index);
            alias_index += 1;
        }
        signals.insert(name.clone(), canon);
    }
    signals
}

fn our_d356_records(board: &Board) -> Vec<String> {
    let net_name = |net: i32| usize::try_from(net).ok().and_then(|n| board.nets.get(n)).cloned().unwrap_or_default();
    let mut raw: Vec<(String, &str, &str, V2)> = Vec::new();
    for track in &board.tracks {
        if let BoardTrack::Via(via) = track {
            raw.push((net_name(via.net), "VIA", "", via.pos));
        }
    }
    for footprint in &board.footprints {
        for pad in footprint.pads.iter().filter(|p| p.padstack.layer_set.and(Lset::all_cu()).any()) {
            raw.push((net_name(pad.net), footprint.reference(), pad.number.as_str(), pad.pos));
        }
    }
    let names: BTreeSet<String> = raw.iter().filter(|r| !r.0.is_empty()).map(|r| r.0.clone()).collect();
    let signals = d356_signal_names(&names);
    let origin = board.design.aux_origin;
    let iu_to_d356 = |iu: i32| ki_round(iu as f64 / 2540.0).clamp(-999_999, 999_999);
    raw.iter()
        .map(|(net, refdes, pin, pos)| {
            let signal = if net.is_empty() { "N/C" } else { signals[net].as_str() };
            let (dash, midpoint) = if pin.is_empty() { (' ', 'M') } else { ('-', ' ') };
            format!(
                "{}   {}{dash}{}{midpoint}X{:+07}Y{:+07}",
                printf_field(signal, 14),
                printf_field(refdes, 6),
                printf_field(pin, 4),
                iu_to_d356(pos.x - origin.x),
                iu_to_d356(origin.y - pos.y)
            )
        })
        .collect()
}

fn multiset_difference(mut theirs: Vec<String>, mut ours: Vec<String>) -> Vec<String> {
    theirs.sort();
    ours.sort();
    let (mut i, mut j, mut out) = (0, 0, Vec::new());
    while i < theirs.len() || j < ours.len() {
        match (theirs.get(i), ours.get(j)) {
            (Some(t), Some(o)) if t == o => (i, j) = (i + 1, j + 1),
            (Some(t), Some(o)) if t > o => {
                out.push(format!("only ours:  {o}"));
                j += 1;
            }
            (Some(t), _) => {
                out.push(format!("only kicad: {t}"));
                i += 1;
            }
            (None, Some(o)) => {
                out.push(format!("only ours:  {o}"));
                j += 1;
            }
            (None, None) => unreachable!("the loop runs while one side has records"),
        }
    }
    out
}


pub fn digest(args: &[&str]) -> ExitCode {
    let [out, boards @ ..] = args else {
        eprintln!("usage: xtask connectivity-digest <out-dir> <board.kicad_pcb>...");
        return ExitCode::FAILURE;
    };
    let out = PathBuf::from(out);
    if let Err(e) = fs::create_dir_all(&out) {
        eprintln!("{}: {e}", out.display());
        return ExitCode::FAILURE;
    }
    let mut failed = false;
    for board_path in boards {
        let path = PathBuf::from(board_path);
        let mut board = match fs::read_to_string(&path).map_err(|e| e.to_string()).and_then(|s| pcb::parse_board(&s).map_err(|e| e.to_string())) {
            Ok(board) => board,
            Err(e) => {
                println!("ERROR {}: {e}", path.display());
                failed = true;
                continue;
            }
        };
        let mut text = String::new();
        let started = Instant::now();
        let mut first = build_connectivity(&mut board);
        let seconds = started.elapsed().as_secs_f64();
        connectivity_text(&mut text, &mut board, &mut first);
        let started = Instant::now();
        let mut second = build_connectivity(&mut board);
        let second_seconds = started.elapsed().as_secs_f64();
        connectivity_text(&mut text, &mut board, &mut second);
        let hash = text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
        let name = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        if let Err(e) = fs::write(out.join(format!("{name}.txt")), &text) {
            println!("ERROR {}: {e}", path.display());
            failed = true;
        }
        println!("{hash:016x} {seconds:.3} s {second_seconds:.3} s {name}");
    }
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

fn connectivity_text(text: &mut String, board: &mut Board, data: &mut ConnectivityData) {
    use std::fmt::Write;
    let list = &data.algo.list;
    for &id in &list.order {
        let item = &list.items[id];
        let connected: Vec<ItemRef> = item.connected_items().iter().map(|&c| list.items[c].parent).collect();
        let anchors: Vec<(V2, i32, Option<u64>)> = item.anchors().iter().map(|&a| (list.anchors[a].pos, list.anchors[a].tag, list.anchors[a].cluster)).collect();
        let island = item.zone.as_ref().map(|z| z.subpoly_index);
        let _ = writeln!(text, "item {id} {:?} t{} l{} n{} v{} board-net {} island {island:?} connected {connected:?} anchors {anchors:?}", item.parent, item.kicad_type, item.layer(), item.net(), item.valid(), board.item_net(item.parent));
    }
    for (label, clusters) in [("conn", &data.algo.conn_clusters), ("rats", &data.algo.ratsnest_clusters)] {
        for cluster in clusters {
            let _ = writeln!(text, "{label} {} net {} orphan {} conflict {} items {:?}", cluster.serial, cluster.origin_net(), cluster.is_orphaned(), cluster.is_conflicting(), cluster.items());
        }
    }
    let _ = writeln!(text, "net-changes {:?}", data.algo.net_changes);
    for net in 0..data.net_count() as i32 {
        let _ = writeln!(text, "net {net} nodes {}", data.node_count(net));
    }
    for edge in data.unconnected_edges() {
        let _ = writeln!(text, "edge {edge:?}");
    }
    let mut map = BTreeMap::new();
    for (index, zone) in board.zones.iter().enumerate() {
        if !zone.is_rule_area && zone.teardrop_type == kelvin_engine::pcb::zone::TeardropType::None {
            let layers: &mut BTreeMap<_, _> = map.entry(index as u32).or_default();
            for layer in zone.layers.seq() {
                layers.insert(layer, Default::default());
            }
        }
    }
    data.fill_isolated_islands_map(board, &mut map);
    let _ = writeln!(text, "islands {map:?}");
    let _ = writeln!(text, "edges after islands {}", data.unconnected_edges().len());
}

pub fn engine_open_time(file: &str) -> ExitCode {
    let started = Instant::now();
    match kelvin_engine::core::Engine::open(std::path::Path::new(file)) {
        Ok(engine) => {
            println!("engine open {:.1} ms", started.elapsed().as_secs_f64() * 1000.0);
            drop(engine);
            ExitCode::SUCCESS
        }
        Err(e) => {
            println!("ERROR {file}: {e}");
            ExitCode::FAILURE
        }
    }
}
