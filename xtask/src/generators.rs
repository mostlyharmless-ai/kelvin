use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use std::{env, fs};

use kelvin_engine::core::{Call, Engine};
use kelvin_engine::kiid::Kiid;
use kelvin_engine::pcb::board::Board;
use kelvin_engine::pcb::generator::{Generator, MinOptMax, TuningMode, TuningPattern};
use kelvin_engine::pcb::track::BoardTrack;
use kelvin_engine::project::project_file::ProjectFile;
use kelvin_engine::router::pns_item::{BoardItemKind, BoardItemRef, ItemId, ARC_T, SEGMENT_T};
use kelvin_engine::router::pns_kicad_iface::{net_code, net_handle, BoardRules, KicadIface};
use kelvin_engine::router::pns_meander_placer_base::pad_to_die;
use kelvin_engine::router::pns_node::World;
use kelvin_engine::router::pns_router::{Router, RouterIface};
use kelvin_engine::router::pns_routing_settings::RoutingSettings;
use kelvin_engine::router::pns_topology::Topology;
use serde_json::json;

fn boards(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut paths: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    paths.sort();
    for path in paths {
        if path.is_dir() {
            boards(&path, found);
        } else if path.extension().is_some_and(|e| e == "kicad_pcb") && fs::read_to_string(&path).is_ok_and(|text| text.contains("(generated")) {
            found.push(path);
        }
    }
}

type Counts = BTreeMap<String, usize>;

fn gcd(a: i64, b: i64) -> i64 {
    if b == 0 { a.abs() } else { gcd(b, a % b) }
}

fn tracks<'a>(items: impl Iterator<Item = &'a BoardTrack>, join: bool, nets: &[String]) -> Counts {
    let net_name = |code: i32| if nets.is_empty() { code.to_string() } else { usize::try_from(code).ok().and_then(|i| nets.get(i)).cloned().unwrap_or_default() };
    let mut counts = Counts::new();
    let mut lines: BTreeMap<(i32, String, i32, bool, i64, i64, i64), Vec<(i64, i64)>> = BTreeMap::new();
    for track in items {
        let key = match track {
            BoardTrack::Track(t) if join && t.mid.is_none() && t.start != t.end => {
                let (dx, dy) = (i64::from(t.end.x - t.start.x), i64::from(t.end.y - t.start.y));
                let g = gcd(dx, dy);
                let (mut ux, mut uy) = (dx / g, dy / g);
                if ux < 0 || (ux == 0 && uy < 0) {
                    (ux, uy) = (-ux, -uy);
                }
                let along = |x: i32, y: i32| ux * i64::from(x) + uy * i64::from(y);
                let offset = ux * i64::from(t.start.y) - uy * i64::from(t.start.x);
                let (a, b) = (along(t.start.x, t.start.y), along(t.end.x, t.end.y));
                lines.entry((t.layer.0, net_name(t.net), t.width, t.locked, ux, uy, offset)).or_default().push((a.min(b), a.max(b)));
                continue;
            }
            BoardTrack::Track(t) => format!("track {} {} {} {:?} {:?} {:?} {}", t.layer.0, net_name(t.net), t.width, t.start, t.mid, t.end, t.locked),
            BoardTrack::Via(v) => format!("via {} {:?}", net_name(v.net), v.pos),
        };
        *counts.entry(key).or_insert(0) += 1;
    }
    for (line, mut spans) in lines {
        spans.sort();
        let mut joined: Vec<(i64, i64)> = Vec::new();
        for (a, b) in spans {
            match joined.last_mut() {
                Some(last) if a <= last.1 => last.1 = last.1.max(b),
                _ => joined.push((a, b)),
            }
        }
        for (a, b) in joined {
            *counts.entry(format!("line {line:?} {a} {b}")).or_insert(0) += 1;
        }
    }
    counts
}

fn surplus(a: &Counts, b: &Counts) -> usize {
    a.iter().map(|(key, count)| count.saturating_sub(b.get(key).copied().unwrap_or(0))).sum()
}

fn members<'a>(generator: &Generator, by_uuid: &HashMap<Kiid, &'a BoardTrack>) -> Vec<&'a BoardTrack> {
    generator.members.iter().filter_map(|member| by_uuid.get(member).copied()).collect()
}

fn differences(before: &TuningPattern, after: &TuningPattern) -> Vec<&'static str> {
    let points = |chain: &Option<kelvin_engine::pcb::polyline::LineChain>| chain.as_ref().map(|c| c.points.clone());
    let near = |a: [i64; 3], b: [i64; 3]| a.iter().zip(b).all(|(x, y)| (0..=1).contains(&(y - x)));
    let range = |r: &MinOptMax<i64>| [r.min, r.opt, r.max];
    let skew = |r: &MinOptMax<i32>| [r.min as i64, r.opt as i64, r.max as i64];
    let fields: [(&'static str, bool); 16] = [
        ("origin", before.origin == after.origin),
        ("end", before.end == after.end),
        ("initial_side", before.initial_side == after.initial_side),
        ("last_status", before.status == after.status),
        ("max_amplitude", before.max_amplitude == after.max_amplitude),
        ("min_amplitude", before.min_amplitude == after.min_amplitude),
        ("min_spacing", before.spacing == after.spacing),
        ("target_length", near(range(&before.target_length), range(&after.target_length))),
        ("target_delay", near(range(&before.target_delay), range(&after.target_delay))),
        ("target_skew", near(skew(&before.target_skew), skew(&after.target_skew))),
        ("last_track_width", before.track_width == after.track_width),
        ("last_diff_pair_gap", before.diff_pair_gap == after.diff_pair_gap),
        ("last_tuning_length", before.tuning_length == 0 || (0..=1).contains(&(after.tuning_length - before.tuning_length))),
        ("last_netname", before.last_net_name.is_empty() || before.last_net_name == after.last_net_name),
        ("base_line", points(&before.base_line) == points(&after.base_line)),
        ("base_line_coupled", points(&before.base_line_coupled) == points(&after.base_line_coupled)),
    ];
    fields.into_iter().filter(|(_, same)| !same).map(|(name, _)| name).collect()
}

fn stored_tunings(text: &str) -> HashMap<Kiid, (i64, i64)> {
    let mut stored = HashMap::new();
    for chunk in text.split("(generated").skip(1) {
        let field = |name: &str| chunk.split_once(&format!("({name} \"")).and_then(|(_, rest)| rest.split_once('"')).map(|(value, _)| value);
        let Some(uuid) = field("uuid").and_then(Kiid::parse) else { continue };
        let length = chunk.split_once("(last_tuning_length ").and_then(|(_, rest)| rest.split_once(')')).and_then(|(mm, _)| mm.parse::<f64>().ok());
        if let Some(mm) = length {
            stored.insert(uuid, ((mm * 1e6).round() as i64, 1));
            continue;
        }
        let Some(tuning) = field("last_tuning") else { continue };
        let Some((number, unit)) = tuning.split_once(' ') else { continue };
        let scale = match unit.split(' ').next() {
            Some("mm") => 1e6,
            Some("mils") => 25_400.0,
            _ => continue,
        };
        let Ok(value) = number.parse::<f64>() else { continue };
        let decimals = number.split_once('.').map_or(0, |(_, digits)| digits.len() as i32);
        stored.insert(uuid, ((value * scale).round() as i64, (0.5 * 10f64.powi(-decimals) * scale).ceil() as i64 + 1));
    }
    stored
}

fn file_tunings(path: &Path, board: &Board) -> HashMap<Kiid, i64> {
    let mut measured = HashMap::new();
    let project = fs::read_to_string(path.with_extension("kicad_pro")).ok().and_then(|text| ProjectFile::parse(&text).ok());
    let rules_path = path.with_extension("kicad_dru");
    let rules = BoardRules::from_file(board, project.as_ref(), rules_path.exists().then_some(rules_path.as_path()));
    let Ok(iface) = KicadIface::new(board, &rules, project.as_ref(), true) else { return measured };
    let mut router = Router::new(&iface);
    router.load_settings(RoutingSettings::default());
    router.sync_world();
    let world = router.get_world();
    let topo = Topology::new(World::ROOT, Some(&iface));
    let resolver = iface.get_rule_resolver().expect("the board adapter has a rule resolver");

    let item_of = |uuid: Kiid| {
        let parent = BoardItemRef { uuid, kind: BoardItemKind::Other, layer: 0, net: None, has_solder_mask: false, local_solder_mask_margin: None };
        world.find_items_by_parent(World::ROOT, Some(&parent)).first().copied()
    };
    let length = |start: ItemId| {
        let (mut start_pad, mut end_pad) = (None, None);
        let path = topo.assemble_tuning_path(world, &iface, iface.tuning_board_items(), start, Some(&mut start_pad), Some(&mut end_pad));
        let solid = |id: Option<ItemId>| id.and_then(|id| world.item(id).as_solid());
        i64::from(pad_to_die(world, [start_pad, end_pad]).0) + iface.calculate_routed_path_length(world, &path, solid(start_pad), solid(end_pad), None)
    };

    for generator in &board.generators {
        let pattern = &generator.pattern;
        let Some(base_net) = board.nets.iter().position(|name| *name == pattern.last_net_name) else { continue };
        if pattern.is_time_domain {
            continue;
        }
        let member_on = |net: usize| {
            generator.members.iter().find_map(|member| {
                board.tracks.iter().find_map(|track| match track {
                    BoardTrack::Track(t) if t.uuid == *member && t.net as usize == net => item_of(t.uuid),
                    _ => None,
                })
            })
        };
        let Some(base) = member_on(base_net) else { continue };
        let coupled_net = resolver.dp_coupled_net(net_handle(base_net as i32));
        let value = match pattern.tuning_mode {
            TuningMode::Single => length(base),
            TuningMode::DiffPair => {
                let Ok(coupled_code) = usize::try_from(net_code(coupled_net)) else { continue };
                let Some(coupled) = member_on(coupled_code) else { continue };
                length(base).max(length(coupled))
            }
            TuningMode::DiffPairSkew => {
                let Some(point) = pattern.base_line_coupled.as_ref().and_then(|chain| chain.points.first()) else { continue };
                let hits = world.hit_test(World::ROOT, *point);
                let coupled = hits.items.iter().filter_map(|entry| entry.stored()).find(|id| {
                    let item = world.item(*id);
                    (item.kind() == SEGMENT_T || item.kind() == ARC_T) && item.net() == coupled_net
                });
                let Some(coupled) = coupled else { continue };
                length(base) - length(coupled)
            }
        };
        measured.insert(generator.uuid, value);
    }
    measured
}

pub fn compare(args: &[&str]) -> ExitCode {
    let root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let mut found = Vec::new();
    boards(&root.join("demos"), &mut found);
    boards(&root.join("qa/data"), &mut found);
    found.retain(|path| args.first().is_none_or(|filter| path.to_string_lossy().contains(filter)));
    let detailed = args.first().is_some();

    let started = Instant::now();
    let (mut equal_boards, mut different_boards, mut failed_boards, mut strict_boards) = (0, 0, 0, 0);
    let (mut generators, mut equal_patterns) = (0, 0);
    let (mut reproduced, mut not_reproduced, mut differing_not_reproduced) = (0, 0, 0);
    let mut fields: BTreeMap<&'static str, usize> = BTreeMap::new();

    for (index, path) in found.iter().enumerate() {
        let shown = path.strip_prefix(&root).unwrap_or(path).display().to_string().replace('\\', "/");
        eprintln!("[{}/{}] {shown}", index + 1, found.len());
        let board_started = Instant::now();
        let mut engine = match Engine::open(path) {
            Ok(engine) => engine,
            Err(error) => {
                failed_boards += 1;
                println!("{shown}: does not open: {error}");
                continue;
            }
        };
        let before: Board = engine.design().pcb().clone();
        let stored = stored_tunings(&fs::read_to_string(path).unwrap_or_default());
        let measured = file_tunings(path, &before);
        let only: Vec<String> = engine.design().pcb().generators.iter().map(|g| g.uuid.to_string()).filter(|id| args.get(1).is_some_and(|prefix| id.starts_with(prefix))).collect();
        let call_args = if args.len() > 1 { json!({ "ids": only }) } else { json!({}) };
        let call = Call { command: "board.regenerate_generators".into(), args: call_args };
        if let Err(error) = engine.apply_batch(&[call]) {
            failed_boards += 1;
            println!("{shown}: refused: {}", error.error);
            continue;
        }
        let after = engine.design().pcb();
        let old_tracks: HashMap<Kiid, &BoardTrack> = before.tracks.iter().map(|t| (t.uuid(), t)).collect();
        let new_tracks: HashMap<Kiid, &BoardTrack> = after.tracks.iter().map(|t| (t.uuid(), t)).collect();

        let mut equal = 0;
        let (mut board_reproduced, mut board_not_reproduced) = (0, 0);
        for generator in &before.generators {
            let Some(rebuilt) = after.generators.iter().find(|g| g.uuid == generator.uuid) else { continue };
            let mut differing = differences(&generator.pattern, &rebuilt.pattern);
            let old_members = tracks(members(generator, &old_tracks).into_iter(), true, &[]);
            let new_members = tracks(members(rebuilt, &new_tracks).into_iter(), true, &[]);
            if old_members != new_members {
                differing.push("members");
            }
            if differing.is_empty() {
                equal += 1;
            }
            let file_value = stored.get(&generator.uuid).zip(measured.get(&generator.uuid));
            match file_value.map(|(&(value, step), &kicad_10)| (kicad_10 - value).abs() <= step) {
                Some(true) => board_reproduced += 1,
                Some(false) => {
                    board_not_reproduced += 1;
                    if !differing.is_empty() {
                        differing_not_reproduced += 1;
                    }
                }
                None => {}
            }
            if detailed {
                let (a, b) = (&generator.pattern, &rebuilt.pattern);
                println!(
                    "  {}: length {} -> {}, status {:?} -> {:?}, members {} -> {}, file {:?} measured {:?}, differs {differing:?}",
                    generator.uuid,
                    a.tuning_length,
                    b.tuning_length,
                    a.status,
                    b.status,
                    generator.members.len(),
                    rebuilt.members.len(),
                    stored.get(&generator.uuid).map(|stored| stored.0),
                    measured.get(&generator.uuid)
                );
            }
            for field in differing {
                *fields.entry(field).or_insert(0) += 1;
            }
        }
        generators += before.generators.len();
        equal_patterns += equal;
        reproduced += board_reproduced;
        not_reproduced += board_not_reproduced;

        let (old, new) = (tracks(before.tracks.iter(), false, &[]), tracks(after.tracks.iter(), false, &[]));
        let (missing, extra) = (surplus(&old, &new), surplus(&new, &old));
        let (old_joined, new_joined) = (tracks(before.tracks.iter(), true, &[]), tracks(after.tracks.iter(), true, &[]));
        let (missing_joined, extra_joined) = (surplus(&old_joined, &new_joined), surplus(&new_joined, &old_joined));
        if detailed {
            for (key, count) in &old_joined {
                if *count > new_joined.get(key).copied().unwrap_or(0) {
                    println!("  missing {key}");
                }
            }
            for (key, count) in &new_joined {
                if *count > old_joined.get(key).copied().unwrap_or(0) {
                    println!("  extra {key}");
                }
            }
        }
        if missing == 0 && extra == 0 {
            strict_boards += 1;
        }
        if missing_joined == 0 && extra_joined == 0 && equal == before.generators.len() {
            equal_boards += 1;
        } else {
            different_boards += 1;
        }
        println!(
            "{shown}: generators {}, equal {equal}, file values reproduced {board_reproduced} not {board_not_reproduced}; tracks {} -> {}, strict missing {missing} extra {extra}, joined missing {missing_joined} extra {extra_joined}; {:.1} s",
            before.generators.len(),
            before.tracks.len(),
            after.tracks.len(),
            board_started.elapsed().as_secs_f64()
        );
    }

    for (field, count) in &fields {
        println!("differs {count}: {field}");
    }
    println!(
        "file values measured by the tuning path: reproduced {reproduced}, not reproduced {not_reproduced} ({differing_not_reproduced} of them differ after the rebuild)"
    );
    println!(
        "generators-compare: boards {} (equal {equal_boards}, different {different_boards}, failed {failed_boards}; strictly equal tracks {strict_boards}); generators {generators}, equal {equal_patterns}; {:.1} s",
        found.len(),
        started.elapsed().as_secs_f64()
    );
    if different_boards == 0 && failed_boards == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

const GUI_ORACLE_NAMES: [(&str, &str); 12] = [
    ("qa/data/pcbnew/tuning_generators_load_save.kicad_pcb", "tuning_generators_load_save"),
    ("qa/data/pcbnew/diff_pair_uncoupled_tuning_drc.kicad_pcb", "diff_pair_uncoupled_tuning_drc"),
    ("qa/data/pcbnew/issue17971/issue17971.kicad_pcb", "issue17971"),
    ("qa/data/pcbnew/issue23550/issue23550.kicad_pcb", "issue23550"),
    ("qa/data/pcbnew/issue18045/test_proj.kicad_pcb", "issue18045"),
    ("qa/data/pcbnew/drc_skew/drc_skew.kicad_pcb", "drc_skew"),
    ("qa/data/pcbnew/issue22536.kicad_pcb", "issue22536"),
    ("demos/openair-max/One-Air-Max.kicad_pcb", "One-Air-Max"),
    ("demos/cm5_minima/CM5_MINIMA_3.kicad_pcb", "CM5"),
    ("qa/data/pcbnew/vme-wren.kicad_pcb", "vme-wren-qa"),
    ("demos/vme-wren/vme-wren.kicad_pcb", "vme-wren-demo"),
    ("demos/jetson-agx-thor-baseboard/jetson-agx-thor-baseboard.kicad_pcb", "jetson"),
];

pub fn gui_oracle(args: &[&str]) -> ExitCode {
    let root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let oracle = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("generators-gui");
    let (mut boards_equal, mut boards_different, mut boards_failed, mut generators, mut equal_patterns) = (0, 0, 0, 0, 0);
    let mut fields: BTreeMap<&'static str, usize> = BTreeMap::new();
    for (relative, name) in GUI_ORACLE_NAMES {
        if args.first().is_some_and(|filter| !name.contains(filter)) {
            continue;
        }
        let (original, kicad) = (root.join(relative), oracle.join(format!("{name}.kicad_pcb")));
        let (Ok(mut engine), Ok(kicad_engine)) = (Engine::open(&original), Engine::open(&kicad)) else {
            boards_failed += 1;
            println!("{name}: the board or the oracle file does not open");
            continue;
        };
        let call = Call { command: "board.regenerate_generators".into(), args: json!({}) };
        if let Err(error) = engine.apply_batch(&[call]) {
            boards_failed += 1;
            println!("{name}: refused: {}", error.error);
            continue;
        }
        let (ours, theirs) = (engine.design().pcb(), kicad_engine.design().pcb());
        let our_tracks: HashMap<Kiid, &BoardTrack> = ours.tracks.iter().map(|t| (t.uuid(), t)).collect();
        let their_tracks: HashMap<Kiid, &BoardTrack> = theirs.tracks.iter().map(|t| (t.uuid(), t)).collect();
        let mut equal = 0;
        for generator in theirs.generators.iter().filter(|g| args.get(1).is_none_or(|prefix| g.uuid.to_string().starts_with(prefix))) {
            let Some(rebuilt) = ours.generators.iter().find(|g| g.uuid == generator.uuid) else {
                println!("  {}: Kelvin's board has no such generator", generator.uuid);
                continue;
            };
            let mut differing = differences(&generator.pattern, &rebuilt.pattern);
            if tracks(members(generator, &their_tracks).into_iter(), true, &theirs.nets) != tracks(members(rebuilt, &our_tracks).into_iter(), true, &ours.nets) {
                differing.push("members");
            }
            if differing.is_empty() {
                equal += 1;
            } else {
                println!("  {}: {} -> {}, differs {differing:?}", generator.uuid, generator.pattern.tuning_length, rebuilt.pattern.tuning_length);
            }
            for field in differing {
                *fields.entry(field).or_insert(0) += 1;
            }
        }
        let (kicad_joined, our_joined) = (tracks(theirs.tracks.iter(), true, &theirs.nets), tracks(ours.tracks.iter(), true, &ours.nets));
        let (missing, extra) = (surplus(&kicad_joined, &our_joined), surplus(&our_joined, &kicad_joined));
        if args.len() == 1 {
            for (label, a, b) in [("KiCad only", &kicad_joined, &our_joined), ("Kelvin only", &our_joined, &kicad_joined)] {
                for (key, count) in a.iter().filter(|(key, count)| **count > b.get(*key).copied().unwrap_or(0)).take(12) {
                    println!("  {label} x{count}: {key}");
                }
            }
        }
        if args.len() > 1 {
            println!("{name}: generators selected, equal {equal}");
            continue;
        }
        if equal == theirs.generators.len() && missing == 0 && extra == 0 {
            boards_equal += 1;
        } else {
            boards_different += 1;
        }
        generators += theirs.generators.len();
        equal_patterns += equal;
        println!("{name}: generators {}, equal {equal}; tracks KiCad {} Kelvin {}, joined missing {missing} extra {extra}", theirs.generators.len(), theirs.tracks.len(), ours.tracks.len());
    }
    for (field, count) in &fields {
        println!("differs {count}: {field}");
    }
    println!("generators-gui: boards equal {boards_equal}, different {boards_different}, failed {boards_failed}; generators {generators}, equal {equal_patterns}");
    if boards_different == 0 && boards_failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

const PCBNEW_LENGTHS: &str = include_str!("generators_pcbnew.py");

fn kicad_python() -> PathBuf {
    crate::kicad_cli::python_program()
}

fn private_copy(source: &Path, dir: &Path) -> std::io::Result<PathBuf> {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir)?;
    let stem = source.file_stem().expect("a board has a name").to_string_lossy().into_owned();
    let folder = source.parent().expect("a board has a folder");
    for extension in ["kicad_pcb", "kicad_pro", "kicad_dru"] {
        let from = folder.join(format!("{stem}.{extension}"));
        if from.is_file() {
            let to = dir.join(from.file_name().expect("a file has a name"));
            fs::copy(&from, &to)?;
            let mut permissions = fs::metadata(&to)?.permissions();
            permissions.set_readonly(false);
            fs::set_permissions(&to, permissions)?;
        }
    }
    Ok(dir.join(format!("{stem}.kicad_pcb")))
}

const PCBNEW_SCRIPT_LIMIT: std::time::Duration = std::time::Duration::from_secs(300);

fn pcbnew_lengths(board: &Path, script: &Path) -> Result<BTreeMap<String, i64>, String> {
    let mut command = std::process::Command::new(kicad_python());
    command.arg("-I").arg(script).arg(board);
    pcbnew_lengths_by(board, command, PCBNEW_SCRIPT_LIMIT)
}

fn pcbnew_lengths_by(board: &Path, mut command: std::process::Command, limit: std::time::Duration) -> Result<BTreeMap<String, i64>, String> {
    let output = board.with_extension("lengths.json");
    command.stdout(fs::File::create(&output).map_err(|error| error.to_string())?);
    let end = crate::oracle_run::run_oracle(&mut command, limit, &[0]);
    let text = fs::read_to_string(&output).map_err(|error| error.to_string())?;
    let last = text.lines().rev().find(|line| !line.trim().is_empty()).unwrap_or("");
    end.map_err(|reason| if last.is_empty() { format!("the pcbnew script {reason}") } else { format!("the pcbnew script {reason}; it wrote {last}") })?;
    let value: serde_json::Value = serde_json::from_str(last).map_err(|error| format!("the pcbnew script wrote no JSON: {error}"))?;
    if let Some(error) = value["error"].as_str() {
        return Err(error.to_string());
    }
    Ok(value["nets"].as_object().ok_or("the pcbnew script gave no nets")?.iter().filter_map(|(name, length)| Some((name.clone(), length.as_i64()?))).collect())
}

struct Measured {
    pattern: (usize, usize),
    other: (usize, usize),
    differing: Vec<String>,
}

fn measure_board(path: &Path, work: &Path, script: &Path, tolerance: i64) -> Result<Measured, String> {
    let original = private_copy(path, &work.join("original")).map_err(|error| error.to_string())?;
    let rebuilt = private_copy(path, &work.join("rebuilt")).map_err(|error| error.to_string())?;
    let mut engine = Engine::open(&rebuilt).map_err(|error| format!("Kelvin does not open it: {error}"))?;
    let tuned: Vec<String> = engine.design().pcb().generators.iter().map(|generator| generator.pattern.last_net_name.clone()).collect();
    let call = Call { command: "board.regenerate_generators".into(), args: json!({}) };
    engine.apply_batch(&[call]).map_err(|error| format!("Kelvin refuses the rebuild: {}", error.error))?;
    engine.save().map_err(|error| format!("Kelvin does not save it: {error}"))?;
    let (before, after) = (pcbnew_lengths(&original, script)?, pcbnew_lengths(&rebuilt, script)?);
    let mut measured = Measured { pattern: (0, 0), other: (0, 0), differing: Vec::new() };
    for name in before.keys().chain(after.keys()).collect::<std::collections::BTreeSet<_>>() {
        let (a, b) = (before.get(name).copied().unwrap_or(0), after.get(name).copied().unwrap_or(0));
        let same = (a - b).abs() <= tolerance;
        let tally = if tuned.contains(name) { &mut measured.pattern } else { &mut measured.other };
        tally.0 += 1;
        tally.1 += usize::from(same);
        if !same {
            measured.differing.push(format!("{name}: {a} -> {b}"));
        }
    }
    Ok(measured)
}

pub fn pcbnew_compare(args: &[&str]) -> ExitCode {
    const TOLERANCE: i64 = 10;
    let root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let mut found = Vec::new();
    boards(&root.join("demos"), &mut found);
    boards(&root.join("qa/data"), &mut found);
    found.retain(|path| args.first().is_none_or(|filter| path.to_string_lossy().contains(filter)));
    let work = env::temp_dir().join(format!("kelvin-generators-pcbnew-{}", std::process::id()));
    let script = work.join("generators_pcbnew.py");
    if fs::create_dir_all(&work).and_then(|()| fs::write(&script, PCBNEW_LENGTHS)).is_err() {
        println!("generators-pcbnew: cannot write {}", script.display());
        return ExitCode::FAILURE;
    }

    let started = Instant::now();
    let (mut equal_boards, mut different_boards, mut failed_boards) = (0, 0, 0);
    let (mut pattern, mut other) = ((0, 0), (0, 0));
    for (index, path) in found.iter().enumerate() {
        let shown = path.strip_prefix(&root).unwrap_or(path).display().to_string().replace('\\', "/");
        eprintln!("[{}/{}] {shown}", index + 1, found.len());
        match measure_board(path, &work.join(index.to_string()), &script, TOLERANCE) {
            Ok(measured) => {
                pattern = (pattern.0 + measured.pattern.0, pattern.1 + measured.pattern.1);
                other = (other.0 + measured.other.0, other.1 + measured.other.1);
                if measured.differing.is_empty() {
                    equal_boards += 1;
                } else {
                    different_boards += 1;
                }
                println!("{shown}: pattern nets {} equal {}, other nets {} equal {}", measured.pattern.0, measured.pattern.1, measured.other.0, measured.other.1);
                for line in &measured.differing {
                    println!("  {line}");
                }
            }
            Err(error) => {
                failed_boards += 1;
                println!("{shown}: {error}");
            }
        }
    }
    let _ = fs::remove_dir_all(&work);
    println!(
        "generators-pcbnew: boards {} (equal {equal_boards}, different {different_boards}, failed {failed_boards}); pattern nets {}, equal {}; other nets {}, equal {}; {:.1} s",
        found.len(),
        pattern.0,
        pattern.1,
        other.0,
        other.1,
        started.elapsed().as_secs_f64()
    );
    if different_boards == 0 && failed_boards == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

