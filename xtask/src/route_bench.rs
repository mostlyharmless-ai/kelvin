use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Instant;
use std::{env, fs};

use kelvin_engine::core::{Call, Engine};
use kelvin_engine::geom::shape_arc::ShapeArc;
use kelvin_engine::jobs::{RPT_SEVERITY_ERROR, RPT_SEVERITY_EXCLUSION, RPT_SEVERITY_WARNING};
use kelvin_engine::kiid::Kiid;
use kelvin_engine::libeval::units::EdaUnits;
use kelvin_engine::pcb::board::Board;
use kelvin_engine::pcb::drc::job::DrcBoard;
use kelvin_engine::pcb::drc::provider::RunOptions;
use kelvin_engine::pcb::drc::report::{Providers, effective_exclusions, resolve_exclusions};
use kelvin_engine::pcb::drc::run::run_tests;
use kelvin_engine::pcb::pad::PadAttrib;
use kelvin_engine::pcb::track::BoardTrack;
use kelvin_engine::router::pns_counters;
use serde_json::{Value, json};

pub struct Counting;

static ON: AtomicBool = AtomicBool::new(false);
static LIVE: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);
static TOTAL: AtomicU64 = AtomicU64::new(0);
static CALLS: AtomicU64 = AtomicU64::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if ON.load(Ordering::Relaxed) && !pointer.is_null() {
            grow(layout.size() as u64);
        }
        pointer
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc_zeroed(layout) };
        if ON.load(Ordering::Relaxed) && !pointer.is_null() {
            grow(layout.size() as u64);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        if ON.load(Ordering::Relaxed) {
            let size = layout.size() as u64;
            let _ = LIVE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |live| Some(live.saturating_sub(size)));
        }
    }

    unsafe fn realloc(&self, pointer: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let moved = unsafe { System.realloc(pointer, layout, new_size) };
        if ON.load(Ordering::Relaxed) && !moved.is_null() {
            let old = layout.size() as u64;
            let new = new_size as u64;
            if new >= old {
                grow(new - old);
            } else {
                let _ = LIVE.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |live| Some(live.saturating_sub(old - new)));
            }
            CALLS.fetch_add(1, Ordering::Relaxed);
        }
        moved
    }
}

fn grow(size: u64) {
    let live = LIVE.fetch_add(size, Ordering::Relaxed) + size;
    PEAK.fetch_max(live, Ordering::Relaxed);
    TOTAL.fetch_add(size, Ordering::Relaxed);
    CALLS.fetch_add(1, Ordering::Relaxed);
}

#[derive(Clone, Copy, Default)]
pub(crate) struct AllocMark {
    total: u64,
    calls: u64,
}

pub(crate) fn counting(on: bool) {
    ON.store(on, Ordering::Relaxed);
}

pub(crate) fn peak_bytes() -> u64 {
    PEAK.load(Ordering::Relaxed)
}

pub(crate) fn alloc_mark() -> AllocMark {
    AllocMark { total: TOTAL.load(Ordering::Relaxed), calls: CALLS.load(Ordering::Relaxed) }
}

pub(crate) fn alloc_since(mark: AllocMark) -> Value {
    let now = alloc_mark();
    json!({ "bytes": now.total - mark.total, "calls": now.calls - mark.calls })
}

pub(crate) fn peak_reset() {
    PEAK.store(LIVE.load(Ordering::Relaxed), Ordering::Relaxed);
}

const SMALL: [&str; 2] = ["ecc83/ecc83-pp.kicad_pcb", "pic_programmer/pic_programmer.kicad_pcb"];
const MEDIUM: [&str; 2] = ["multichannel/multichannel_mixer.kicad_pcb", "cm5_minima/CM5_MINIMA_3.kicad_pcb"];
const PAIRS: [&str; 1] = ["stickhub/StickHub.kicad_pcb"];
const PAIR_NETS: [&str; 2] = ["/D+", "/D-"];
const JETSON: [&str; 1] = ["jetson-agx-thor-baseboard/jetson-agx-thor-baseboard.kicad_pcb"];
const DDR4: [&str; 1] = ["vme-wren/vme-wren.kicad_pcb"];
const PARTIAL: [&str; 11] = [
    "ecc83/ecc83-pp.kicad_pcb",
    "ecc83/ecc83-pp_v2.kicad_pcb",
    "pic_programmer/pic_programmer.kicad_pcb",
    "complex_hierarchy/complex_hierarchy.kicad_pcb",
    "stickhub/StickHub.kicad_pcb",
    "multichannel/multichannel_mixer.kicad_pcb",
    "royalblue54L_feather/RoyalBlue54L-Feather.kicad_pcb",
    "openair-max/One-Air-Max.kicad_pcb",
    "kit-dev-coldfire-xilinx_5213/kit-dev-coldfire-xilinx_5213.kicad_pcb",
    "interf_u/interf_u.kicad_pcb",
    "cm5_minima/CM5_MINIMA_3.kicad_pcb",
];
const OPENAIR: [&str; 1] = ["openair-max/One-Air-Max.kicad_pcb"];
pub(crate) const DDR4_NETS: [&str; 9] = ["/DDR4-PS.DQ0", "/DDR4-PS.DQ1", "/DDR4-PS.DQ2", "/DDR4-PS.DQ3", "/DDR4-PS.DQ4", "/DDR4-PS.DQ5", "/DDR4-PS.DQ6", "/DDR4-PS.DQ7", "/DDR4-PS.DM0"];

fn boards_of(set: &str) -> Vec<(&'static str, &'static str)> {
    let list: Vec<(&str, &str)> = [("small", SMALL.as_slice()), ("medium", MEDIUM.as_slice()), ("jetson", JETSON.as_slice()), ("pairs", PAIRS.as_slice()), ("ddr4", DDR4.as_slice()), ("partial", PARTIAL.as_slice()), ("openair", OPENAIR.as_slice())]
        .into_iter()
        .filter(|(name, _)| (set == "all" && !matches!(*name, "partial" | "openair")) || set == *name)
        .flat_map(|(name, boards)| boards.iter().map(move |board| (name, *board)))
        .collect();
    list
}

struct Options {
    set: String,
    board: Option<String>,
    nets: usize,
    seed: u64,
    mode: String,
    out: Option<PathBuf>,
    steps: bool,
    drc: bool,
    router: String,
    fresh: bool,
    vias: bool,
    shove: bool,
    pairs: bool,
    explain: bool,
    field: bool,
    variants: bool,
    keep: Option<PathBuf>,
    via_cost: i64,
    kicad_drc: bool,
}

fn parse(args: &[&str]) -> Result<Options, String> {
    let mut options = Options { set: "small".into(), board: None, nets: 8, seed: 1, mode: "walkaround".into(), out: None, steps: false, drc: true, router: "today".into(), fresh: false, vias: true, shove: false, pairs: false, explain: false, field: true, variants: true, keep: None, via_cost: 30_000_000, kicad_drc: false };
    let mut iter = args.iter();
    while let Some(arg) = iter.next() {
        let mut value = |name: &str| iter.next().map(|v| v.to_string()).ok_or_else(|| format!("{name} needs a value"));
        match *arg {
            "--set" => options.set = value("--set")?,
            "--board" => options.board = Some(value("--board")?),
            "--nets" => options.nets = value("--nets")?.parse().map_err(|_| "--nets is a number".to_string())?,
            "--seed" => options.seed = value("--seed")?.parse().map_err(|_| "--seed is a number".to_string())?,
            "--mode" => options.mode = value("--mode")?,
            "--out" => options.out = Some(PathBuf::from(value("--out")?)),
            "--router" => options.router = value("--router")?,
            "--steps" => options.steps = true,
            "--no-drc" => options.drc = false,
            "--kicad-drc" => options.kicad_drc = true,
            "--fresh" => options.fresh = true,
            "--no-vias" => options.vias = false,
            "--shove" => options.shove = true,
            "--no-field" => options.field = false,
            "--via-cost" => options.via_cost = value("--via-cost")?.parse().map_err(|_| "--via-cost is a length in nanometres".to_string())?,
            "--keep" => options.keep = Some(PathBuf::from(value("--keep")?)),
            "--no-variants" => options.variants = false,
            "--pairs" => options.pairs = true,
            "--explain" => options.explain = true,
            other => return Err(format!("unknown option {other}")),
        }
    }
    Ok(options)
}

fn fnv(name: &str, seed: u64) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for byte in name.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100_0000_01b3);
    }
    hash
}

pub(crate) fn track_net(track: &BoardTrack) -> i32 {
    track.net()
}

pub(crate) fn track_length(track: &BoardTrack) -> f64 {
    match track {
        BoardTrack::Track(t) => match t.mid {
            Some(mid) => ShapeArc::new(t.start, mid, t.end, t.width).length(),
            None => {
                let d = t.end - t.start;
                ((d.x as f64).powi(2) + (d.y as f64).powi(2)).sqrt()
            }
        },
        BoardTrack::Via(_) => 0.0,
    }
}

#[derive(Default, Clone, Copy)]
struct Reference {
    length: f64,
    vias: usize,
    segments: usize,
}

fn reference_of(board: &Board, nets: &BTreeSet<i32>) -> BTreeMap<i32, Reference> {
    let mut out: BTreeMap<i32, Reference> = nets.iter().map(|net| (*net, Reference::default())).collect();
    for track in &board.tracks {
        let Some(entry) = out.get_mut(&track_net(track)) else { continue };
        match track {
            BoardTrack::Track(_) => {
                entry.segments += 1;
                entry.length += track_length(track);
            }
            BoardTrack::Via(_) => entry.vias += 1,
        }
    }
    out
}

fn track_line(track: &BoardTrack) -> String {
    match track {
        BoardTrack::Track(t) => format!("T {} {} {} {} {:?} {:?} {:?}", t.net, t.layer.0, t.width, t.locked, t.start, t.mid, t.end),
        BoardTrack::Via(v) => format!("V {} {:?} {:?} {:?} {:?}", v.net, v.pos, v.via_type, v.padstack.drill.start, v.padstack.drill.end),
    }
}

struct Existing {
    copper: BTreeMap<Kiid, BoardTrack>,
    groups: BTreeMap<Kiid, Vec<Kiid>>,
}

fn existing(board: &Board) -> Existing {
    Existing {
        copper: board.tracks.iter().map(|track| (track.uuid(), track.clone())).collect(),
        groups: board.groups.iter().map(|group| (group.uuid, group.members.clone())).collect(),
    }
}

fn existing_changed(before: &Existing, after: &Existing, nets: &BTreeSet<i32>, board: &Board) -> (usize, Value) {
    use kelvin_engine::pcb::pad::ZoneLayerOverride;
    let mut overrides = 0;
    let mut serialized = 0;
    let layers = board.enabled_layers.cu_stack();
    for (uuid, track) in &before.copper {
        let (BoardTrack::Via(old), Some(BoardTrack::Via(new))) = (track, after.copper.get(uuid)) else { continue };
        if old.zone_layer_overrides == new.zone_layer_overrides {
            continue;
        }
        let mut normalized = old.clone();
        normalized.zone_layer_overrides = new.zone_layer_overrides.clone();
        if &normalized == new {
            overrides += 1;
            let flashed = Some(ZoneLayerOverride::ForceFlashed);
            if old.padstack.remove_unconnected() && layers.iter().any(|&layer| {
                (old.zone_layer_overrides.get(layer) == flashed) != (new.zone_layer_overrides.get(layer) == flashed)
            }) {
                serialized += 1;
            }
        }
    }
    let changed = before.copper.iter().filter(|(uuid, track)| after.copper.get(*uuid) != Some(*track)).count();
    let strangers = after.copper.iter().filter(|(uuid, track)| !before.copper.contains_key(*uuid) && !nets.contains(&track_net(track))).count();
    let regrouped = before.groups.iter().filter(|(uuid, members)| after.groups.get(*uuid) != Some(*members)).count();
    (changed + strangers + regrouped, json!({
        "changed_or_removed":changed, "unrelated_additions":strangers, "regrouped":regrouped,
        "via_override_only":overrides, "saved_via_override_changes":serialized
    }))
}

pub(crate) fn result_hash(board: &Board) -> String {
    let mut lines: Vec<String> = board.tracks.iter().map(track_line).collect();
    lines.sort();
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    for line in &lines {
        for byte in line.bytes().chain(std::iter::once(b'\n')) {
            hash ^= u64::from(byte);
            hash = hash.wrapping_mul(0x100_0000_01b3);
        }
    }
    format!("{hash:016x}")
}

fn pick_nets(board: &Board, count: usize, seed: u64) -> BTreeSet<i32> {
    let mut candidates: Vec<(u64, i32)> = Vec::new();
    for (code, name) in board.nets.iter().enumerate().skip(1) {
        let code = code as i32;
        let pads = board.footprints.iter().flat_map(|fp| fp.pads.iter()).filter(|pad| pad.net == code && pad.attribute != PadAttrib::Npth).count();
        let zoned = board.zones.iter().chain(board.footprints.iter().flat_map(|fp| fp.zones.iter())).any(|z| z.net == code);
        let routed = board.tracks.iter().filter(|t| track_net(t) == code).any(|t| matches!(t, BoardTrack::Track(_)));
        if (2..=8).contains(&pads) && !zoned && routed {
            candidates.push((fnv(name, seed), code));
        }
    }
    candidates.sort();
    candidates.into_iter().take(count).map(|(_, code)| code).collect()
}

struct DrcCounts {
    markers: BTreeMap<String, usize>,
    unconnected: usize,
}

fn drc_counts(path: &Path) -> Result<DrcCounts, String> {
    let mut drc = DrcBoard::load(path)?;
    drc.refill_zones();
    drc.rebuild_connectivity();
    let expr = drc.expr_board();
    let engine = drc.engine(&expr);
    let exclusions = effective_exclusions(&expr);
    let options = RunOptions { units: EdaUnits::Mm, report_all_track_errors: false, test_footprints: false };
    let mut violations = run_tests(&engine, &expr, &drc.state, options, None);
    resolve_exclusions(&mut violations, &exclusions);
    let providers = Providers::new(&violations, &drc.design, RPT_SEVERITY_ERROR | RPT_SEVERITY_WARNING | RPT_SEVERITY_EXCLUSION);
    let mut markers = BTreeMap::new();
    for index in &providers.markers {
        *markers.entry(format!("{:?}", violations[*index].code)).or_insert(0) += 1;
    }
    Ok(DrcCounts { markers, unconnected: providers.ratsnest.len() })
}

fn added(before: &BTreeMap<String, usize>, after: &BTreeMap<String, usize>) -> BTreeMap<String, usize> {
    after.iter().filter(|(code, n)| **n > before.get(*code).copied().unwrap_or(0)).map(|(code, n)| (code.clone(), n - before.get(code).copied().unwrap_or(0))).collect()
}

struct Edge {
    net: i32,
    source: Kiid,
    target: Kiid,
    at: [i64; 2],
}

fn edges_of(engine: &Engine, nets: &BTreeSet<i32>) -> Vec<Edge> {
    let design = engine.design();
    let board = design.pcb();
    let Some(connectivity) = design.connectivity() else { return Vec::new() };
    connectivity
        .unconnected_edges()
        .into_iter()
        .filter(|edge| nets.contains(&edge.net))
        .map(|edge| Edge { net: edge.net, source: board.item_uuid(edge.source), target: board.item_uuid(edge.target), at: [i64::from(edge.source_pos.x), i64::from(edge.source_pos.y)] })
        .collect()
}

pub(crate) fn percentile(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    sorted[(((sorted.len() - 1) as f64) * p).round() as usize]
}

fn counts_json() -> Value {
    Value::Object(pns_counters::snapshot().into_iter().map(|(name, n)| (name.to_string(), json!(n))).collect())
}

fn route_auto(engine: &mut Engine, nets: &BTreeSet<i32>, options: &Options) -> (Vec<Value>, usize) {
    let names: Vec<String> = nets.iter().map(|code| engine.design().pcb().nets[*code as usize].clone()).collect();
    pns_counters::reset();
    let mark = alloc_mark();
    let started = Instant::now();
    let args = json!({ "nets": names, "vias": options.vias, "shove": options.shove, "pairs": options.pairs, "explain": options.explain, "field": options.field, "variants": options.variants, "via_cost": options.via_cost, "timing": true });
    let result = engine.apply_batch(&[Call { command: "board.autoroute".into(), args }]);
    let seconds = started.elapsed().as_secs_f64();
    match result {
        Ok(applied) => {
            let output = &applied.output[0];
            let routed = output["routed"].as_u64().unwrap_or(0) as usize;
            let failed = output["failed"].as_array().map_or(0, Vec::len);
            let record = json!({ "seconds": seconds, "routed": routed, "failed": failed, "vias_placed": output["vias"], "passes": output["passes"], "field": output["field"], "floor": output["floor"], "timing": output["timing"], "failures": output["failed"], "counts": counts_json(), "alloc": alloc_since(mark) });
            (vec![record], routed)
        }
        Err(e) => (vec![json!({ "error": e.error.to_string(), "seconds": seconds })], 0),
    }
}

fn route_today(engine: &mut Engine, nets: &BTreeSet<i32>, mode: &str, fresh: bool) -> (Vec<Value>, usize) {
    let mut tried: BTreeSet<(i32, Kiid, Kiid)> = BTreeSet::new();
    let mut records = Vec::new();
    let mut routed_total = 0;
    loop {
        let edges = edges_of(engine, nets);
        let Some(edge) = edges.into_iter().find(|edge| !tried.contains(&(edge.net, edge.source, edge.target))) else { break };
        tried.insert((edge.net, edge.source, edge.target));
        let args = json!({ "items": [edge.source.to_string()], "at": edge.at, "layer": "F.Cu", "mode": mode });
        pns_counters::reset();
        let mark = alloc_mark();
        let started = Instant::now();
        let result = engine.apply_batch(&[Call { command: "board.autoroute_selected".into(), args }]);
        let seconds = started.elapsed().as_secs_f64();
        if fresh {
            engine.retire_route_tool();
        }
        let (routed, failed) = match &result {
            Ok(applied) => (applied.output[0]["routed"].as_u64().unwrap_or(0) as usize, applied.output[0]["failed"].as_array().map_or(0, Vec::len)),
            Err(e) => {
                records.push(json!({ "net": edge.net, "error": e.error.to_string(), "seconds": seconds }));
                continue;
            }
        };
        routed_total += routed;
        records.push(json!({ "net": edge.net, "seconds": seconds, "routed": routed, "failed": failed, "counts": counts_json(), "alloc": alloc_since(mark) }));
    }
    (records, routed_total)
}

fn run_board(options: &Options, set: &str, name: &str, root: &Path, scratch: &Path) -> Result<Value, String> {
    let source = root.join("kicad/demos").join(name);
    let stem = source.file_stem().expect("a board has a name").to_string_lossy().replace(' ', "_");
    let dir = scratch.join(&stem);
    let board_path = crate::router::copy_project(&source, &dir.join("trial"));
    let original_path = crate::router::copy_project(&source, &dir.join("original"));

    let before = if options.drc { Some(drc_counts(&original_path)?) } else { None };

    ON.store(true, Ordering::Relaxed);
    peak_reset();
    let opened = Instant::now();
    let mut engine = Engine::open(&board_path).map_err(|e| format!("open: {e}"))?;
    let open_seconds = opened.elapsed().as_secs_f64();
    let live_after_open = LIVE.load(Ordering::Relaxed);

    let named: Option<&[&str]> = match set {
        "pairs" => Some(&PAIR_NETS),
        "ddr4" => Some(&DDR4_NETS),
        _ => None,
    };
    let nets: BTreeSet<i32> = if let Some(named) = named {
        named.iter().filter_map(|name| engine.design().pcb().find_net_by_name(name)).collect()
    } else {
        pick_nets(engine.design().pcb(), options.nets, options.seed)
    };
    if nets.is_empty() {
        return Err("no routed net of two to eight pads without a zone".into());
    }
    let reference = reference_of(engine.design().pcb(), &nets);
    let mut seen: BTreeMap<i32, usize> = BTreeMap::new();
    let ids: Vec<String> = engine
        .design()
        .pcb()
        .tracks
        .iter()
        .filter(|t| nets.contains(&track_net(t)))
        .filter(|t| {
            let index = seen.entry(track_net(t)).or_insert(0);
            *index += 1;
            set != "partial" || *index % 7 == 4
        })
        .map(|t| t.uuid().to_string())
        .collect();
    engine.apply_batch(&[Call { command: "item.delete".into(), args: json!({ "ids": ids }) }]).map_err(|e| format!("delete: {}", e.error))?;
    let edges_before = edges_of(&engine, &nets);
    let connections = edges_before.len();
    let was = existing(engine.design().pcb());
    let names: Vec<String> = nets.iter().map(|code| engine.design().pcb().nets[*code as usize].clone()).collect();

    if options.steps {
        let record = step_record(&mut engine, &edges_before, &options.mode)?;
        ON.store(false, Ordering::Relaxed);
        return Ok(json!({ "bench": "route-steps", "set": set, "board": name, "mode": options.mode, "open_seconds": open_seconds, "steps": record }));
    }

    peak_reset();
    let mark = alloc_mark();
    pns_counters::reset();
    let started = Instant::now();
    let (records, _) = match options.router.as_str() {
        "today" => route_today(&mut engine, &nets, &options.mode, options.fresh),
        "auto" => route_auto(&mut engine, &nets, &options),
        other => return Err(format!("unknown router {other}")),
    };
    let seconds_total = started.elapsed().as_secs_f64();
    let routing_alloc = alloc_since(mark);
    let peak = PEAK.load(Ordering::Relaxed);
    ON.store(false, Ordering::Relaxed);

    let remaining = edges_of(&engine, &nets);
    let done = engine.design().pcb();
    let routed_now = reference_of(done, &nets);
    let hash = result_hash(done);
    let (moved, changes) = existing_changed(&was, &existing(done), &nets, done);
    let skew = if set == "pairs" { pair_skew(done, &nets) } else { Value::Null };
    let complete: BTreeSet<i32> = nets.iter().copied().filter(|net| !remaining.iter().any(|e| e.net == *net)).collect();
    let (mut length, mut vias, mut segments) = (0.0, 0, 0);
    let (mut length_done, mut length_ref_done) = (0.0, 0.0);
    for (net, got) in &routed_now {
        length += got.length;
        vias += got.vias;
        segments += got.segments;
        if complete.contains(net) {
            length_done += got.length;
            length_ref_done += reference[net].length;
        }
    }
    let designer_length: f64 = reference.values().map(|r| r.length).sum();
    let designer_vias: usize = reference.values().map(|r| r.vias).sum();

    let mut times: Vec<f64> = records.iter().filter_map(|r| r["seconds"].as_f64()).collect();
    times.sort_by(|a, b| a.partial_cmp(b).expect("times are numbers"));
    let mean = if times.is_empty() { 0.0 } else { times.iter().sum::<f64>() / times.len() as f64 };
    let mut counts_total: BTreeMap<String, u64> = BTreeMap::new();
    for record in &records {
        if let Some(map) = record["counts"].as_object() {
            for (key, value) in map {
                *counts_total.entry(key.clone()).or_insert(0) += value.as_u64().unwrap_or(0);
            }
        }
    }

    let drc = match before {
        Some(before) => {
            engine.save().map_err(|e| format!("save: {e}"))?;
            let after = drc_counts(&board_path)?;
            let new = added(&before.markers, &after.markers);
            let rules: BTreeMap<&str, usize> = ["LengthOutOfRange", "SkewOutOfRange", "DiffPairGapOutOfRange", "DiffPairUncoupledLengthTooLong", "ViaCountOutOfRange"].into_iter().map(|code| (code, new.get(code).copied().unwrap_or(0))).collect();
            let other_nets_cut = after.unconnected.saturating_sub(before.unconnected + remaining.len());
            json!({ "before": before.markers.values().sum::<usize>(), "after": after.markers.values().sum::<usize>(), "added": new.values().sum::<usize>(), "added_types": new, "rules": rules, "other_nets_cut": other_nets_cut, "unconnected_before": before.unconnected, "unconnected_after": after.unconnected })
        }
        None => Value::Null,
    };

    let kicad = if options.kicad_drc {
        engine.save().map_err(|e| format!("save: {e}"))?;
        let (designer, routed) = (kicad_drc(&original_path, &dir.join("designer.json"))?, kicad_drc(&board_path, &dir.join("routed.json"))?);
        let new = added(&designer, &routed);
        json!({ "designer": designer, "routed": routed, "added_types": new })
    } else {
        Value::Null
    };

    if let Some(keep) = &options.keep {
        engine.save().map_err(|e| format!("save: {e}"))?;
        crate::router::copy_project(&board_path, &keep.join(&stem).join("routed"));
        crate::router::copy_project(&original_path, &keep.join(&stem).join("designer"));
    }

    let failed: Vec<Value> = records.iter().filter(|r| r["failed"].as_u64().unwrap_or(0) > 0 || r.get("error").is_some()).cloned().collect();
    Ok(json!({
        "bench": "route",
        "set": set,
        "board": name,
        "router": options.router,
        "mode": options.mode,
        "seed": options.seed,
        "nets": names,
        "open_seconds": open_seconds,
        "live_bytes_after_open": live_after_open,
        "connections": connections,
        "connections_left": remaining.len(),
        "completion": if connections == 0 { 1.0 } else { 1.0 - remaining.len() as f64 / connections as f64 },
        "nets_complete": complete.len(),
        "nets_total": nets.len(),
        "calls": records.len(),
        "seconds_total": seconds_total,
        "ms_per_connection": if connections == 0 { 0.0 } else { seconds_total * 1000.0 / connections as f64 },
        "seconds_per_connection": { "mean": mean, "median": percentile(&times, 0.5), "p95": percentile(&times, 0.95), "max": times.last().copied().unwrap_or(0.0) },
        "counts": counts_total,
        "alloc": routing_alloc,
        "peak_live_bytes": peak,
        "result_hash": hash,
        "existing_changed": moved,
        "existing_change_detail": changes,
        "segments": segments,
        "vias": vias,
        "designer_vias": designer_vias,
        "length_nm": length,
        "designer_length_nm": designer_length,
        "pair_skew_nm": skew,
        "length_ratio_complete_nets": if length_ref_done > 0.0 { length_done / length_ref_done } else { 0.0 },
        "drc": drc,
        "kicad_drc": kicad,
        "failed": failed.iter().take(8).collect::<Vec<_>>(),
        "per_connection": records,
    }))
}

pub(crate) fn kicad_drc_report(board: &Path, report: &Path, limit: std::time::Duration) -> Result<Value, String> {
    let mut command = crate::kicad_cli::command();
    command.args(["pcb", "drc", "--format", "json", "--severity-all", "--refill-zones", "--output"]).arg(report).arg(board);
    command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    crate::oracle_run::run_oracle(&mut command, limit, &[0]).and_then(|()| crate::oracle_run::json_output(report))?;
    let text = fs::read_to_string(report).map_err(|e| e.to_string())?;
    serde_json::from_str(&text).map_err(|e| e.to_string())
}

fn kicad_drc(board: &Path, report: &Path) -> Result<BTreeMap<String, usize>, String> {
    let found = kicad_drc_report(board, report, std::time::Duration::from_secs(900))?;
    let mut counts = BTreeMap::new();
    for list in ["violations", "unconnected_items"] {
        for item in found[list].as_array().into_iter().flatten() {
            *counts.entry(item["type"].as_str().unwrap_or("unknown").to_string()).or_insert(0) += 1;
        }
    }
    Ok(counts)
}

fn pair_skew(board: &Board, nets: &BTreeSet<i32>) -> Value {
    let lengths: Vec<f64> = nets.iter().map(|net| reference_of(board, &BTreeSet::from([*net])).get(net).map_or(0.0, |r| r.length)).collect();
    match lengths.as_slice() {
        [a, b] => json!((a - b).abs()),
        _ => Value::Null,
    }
}

fn step_record(engine: &mut Engine, edges: &[Edge], mode: &str) -> Result<Value, String> {
    let Some(first) = edges.first() else { return Err("no connection to route".into()) };
    let board = engine.design().pcb();
    let net = board.nets[first.net as usize].clone();
    let Some(edge) = engine.design().connectivity().and_then(|c| c.unconnected_edges().into_iter().find(|e| e.net == first.net)) else { return Err("the net has no edge".into()) };
    let (from, to) = (edge.source_pos, edge.target_pos);
    let at = |p: kelvin_engine::geom::V2| json!([i64::from(p.x), i64::from(p.y)]);

    let mut timed = |engine: &mut Engine, name: &str, args: Value| -> Result<(f64, Value, Value), String> {
        pns_counters::reset();
        let mark = alloc_mark();
        let started = Instant::now();
        engine.route_step(name, &args).map_err(|e| format!("{name}: {e}"))?;
        Ok((started.elapsed().as_secs_f64(), counts_json(), alloc_since(mark)))
    };

    let (cold_start, cold_counts, cold_alloc) = timed(engine, "route.start", json!({ "at": at(from), "net": net, "layer": "F.Cu", "mode": mode }))?;
    let count = 40;
    let mut steps = Vec::new();
    let mut step_counts: Vec<Value> = Vec::new();
    for k in 1..=count {
        let t = k as f64 / count as f64;
        let x = from.x as f64 + (to.x - from.x) as f64 * t;
        let y = from.y as f64 + (to.y - from.y) as f64 * t + if k % 2 == 0 { 300_000.0 } else { -300_000.0 };
        let (seconds, counts, _) = timed(engine, "route.move", json!({ "at": [x as i64, y as i64] }))?;
        steps.push(seconds);
        if k == count / 2 {
            step_counts.push(counts);
        }
    }
    let (cancel, _, _) = timed(engine, "route.cancel", json!({}))?;
    let (warm_start, warm_counts, _) = timed(engine, "route.start", json!({ "at": at(from), "net": net, "layer": "F.Cu", "mode": mode }))?;
    let finished = timed(engine, "route.attempt_finish", json!({})).ok();
    let _ = timed(engine, "route.cancel", json!({}));
    let next = engine.design().connectivity().and_then(|c| c.unconnected_edges().into_iter().find(|e| e.source_pos != from && e.net != first.net));
    let after_commit = match next {
        Some(next) => {
            let name = engine.design().pcb().nets[next.net as usize].clone();
            let started = timed(engine, "route.start", json!({ "at": at(next.source_pos), "net": name, "layer": "F.Cu", "mode": mode })).ok();
            let _ = timed(engine, "route.cancel", json!({}));
            started
        }
        None => None,
    };

    steps.sort_by(|a, b| a.partial_cmp(b).expect("times are numbers"));
    Ok(json!({
        "net": net,
        "start_cold_ms": cold_start * 1000.0,
        "start_cold_counts": cold_counts,
        "start_cold_alloc": cold_alloc,
        "start_again_ms": warm_start * 1000.0,
        "start_again_counts": warm_counts,
        "cancel_ms": cancel * 1000.0,
        "finish_ms": finished.as_ref().map(|(seconds, ..)| seconds * 1000.0),
        "finish_counts": finished.as_ref().map(|(_, counts, _)| counts.clone()),
        "start_after_commit_ms": after_commit.as_ref().map(|(seconds, ..)| seconds * 1000.0),
        "start_after_commit_counts": after_commit.as_ref().map(|(_, counts, _)| counts.clone()),
        "step_ms": { "min": steps[0] * 1000.0, "median": percentile(&steps, 0.5) * 1000.0, "p95": percentile(&steps, 0.95) * 1000.0, "max": steps[steps.len() - 1] * 1000.0 },
        "step_counts_one_step": step_counts,
    }))
}

pub fn run(args: &[&str]) -> ExitCode {
    if matches!(args.first(), Some(&("whole" | "partial" | "synthetic" | "check" | "record" | "check-ledger" | "compare" | "child" | "contract" | "intent-truth" | "window" | "--probe"))) {
        return crate::router_bench::run(args);
    }
    let options = match parse(args) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("route-bench: {message}\nusage: route-bench [--set small|medium|jetson|pairs|ddr4|partial|openair|all] [--board SUBSTRING] [--nets N] [--seed S] [--mode walkaround|shove] [--router today|auto] [--no-vias] [--shove] [--pairs] [--explain] [--steps] [--fresh] [--no-drc] [--kicad-drc] [--out FILE]");
            return ExitCode::FAILURE;
        }
    };
    let root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml"));
    let scratch = env::temp_dir().join("route-bench");
    let boards: Vec<(&str, &str)> = boards_of(&options.set).into_iter().filter(|(_, board)| options.board.as_ref().is_none_or(|filter| board.contains(filter.as_str()))).collect();
    if boards.is_empty() {
        eprintln!("route-bench: no board in the set {:?}", options.set);
        return ExitCode::FAILURE;
    }
    let mut lines = Vec::new();
    let mut failed = false;
    for (set, name) in boards {
        match run_board(&options, set, name, &root, &scratch) {
            Ok(record) => {
                let line = record.to_string();
                println!("{line}");
                lines.push(line);
            }
            Err(message) => {
                eprintln!("route-bench {name}: {message}");
                failed = true;
            }
        }
        let _ = fs::remove_dir_all(scratch.join(Path::new(name).file_stem().map(|s| s.to_string_lossy().replace(' ', "_")).unwrap_or_default()));
    }
    if let Some(out) = &options.out {
        fs::write(out, lines.join("\n") + "\n").expect("write the bench record");
    }
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

