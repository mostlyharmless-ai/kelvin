use std::collections::{BTreeMap, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::env;
use std::process::ExitCode;

use kelvin_engine::core::{Call, Diff, DocId, Engine, Item, ItemChange};
use kelvin_engine::kiid::Kiid;
use kelvin_engine::sch::screen::SchItem;
use kelvin_engine::sch::{self};
use kelvin_engine::{pcb, sexpr};
use serde_json::{Value, json};

use crate::pcb::Outcome;

const STEPS: usize = 50;
const ATTEMPTS: usize = 400;
const BOARD_SIZE_LIMIT: u64 = 4_000_000;

#[derive(Default)]
struct Tally {
    files: usize,
    steps: usize,
    set_steps: usize,
    rejected: usize,
    previews: usize,
    empty: usize,
    failures: Vec<String>,
}

pub fn fuzz(args: &[&str]) -> ExitCode {
    let mut filter = None;
    let mut seed = 1;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match *arg {
            "--seed" => seed = rest.next().and_then(|value| value.parse().ok()).expect("--seed takes a number"),
            other => filter = Some(other),
        }
    }
    let shown = |path: &Path| path.to_string_lossy().replace('\\', "/");
    let mut selected: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    let mut saved: HashMap<PathBuf, BTreeMap<PathBuf, Option<String>>> = HashMap::new();
    let mut sch_skipped = Vec::new();
    for path in super::corpus(&["kicad_sch"]) {
        if filter.is_some_and(|f| !shown(&path).contains(f)) {
            continue;
        }
        let Ok(source) = fs::read_to_string(&path) else { continue };
        if !source[..source.len().min(200)].contains(&format!("(version {})", sch::SEXPR_SCHEMATIC_FILE_VERSION)) {
            continue;
        }
        let mut owners = super::sch::project_candidates(&path);
        if !path.with_extension("kicad_pro").exists() {
            owners.push(path.clone());
        }
        for owner in &owners {
            saved.entry(owner.clone()).or_insert_with(|| save_differences(owner));
        }
        match owners.iter().find(|owner| saved[*owner].get(&path) == Some(&None)) {
            Some(owner) => selected.entry(owner.clone()).or_default().push(path),
            None => {
                let difference = owners.iter().find_map(|owner| saved[owner].get(&path).cloned().flatten());
                sch_skipped.push(format!("{}: {}", shown(&path), difference.unwrap_or_else(|| "no owner opens it".to_string())));
            }
        }
    }
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let oracle_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("upgrade/pcb-io");
    let (mut too_large, mut board_skipped) = (0, Vec::new());
    for path in super::corpus(&["kicad_pcb"]) {
        if filter.is_some_and(|f| !shown(&path).contains(f)) {
            continue;
        }
        if fs::metadata(&path).map_or(0, |meta| meta.len()) > BOARD_SIZE_LIMIT {
            too_large += 1;
            continue;
        }
        let relative = path.strip_prefix(&ref_root).expect("corpus files are under the reference root");
        if matches!(super::pcb::check(&path, relative, &oracle_root), Outcome::Identical) {
            let project = path.with_extension("kicad_pro");
            selected.entry(if project.exists() { project } else { path.clone() }).or_default().push(path);
        } else {
            board_skipped.push(shown(relative));
        }
    }

    let (mut schematics, mut boards) = (Tally::default(), Tally::default());
    let mut order_dependent = Vec::new();
    for (owner, files) in selected {
        let name = shown(&owner);
        let tally = if files.iter().any(|file| file.extension().is_some_and(|e| e == "kicad_pcb")) { &mut boards } else { &mut schematics };
        let mut engine = match Engine::open(&owner) {
            Ok(engine) => engine,
            Err(error) => {
                tally.failures.push(format!("{name}: does not open: {error}"));
                continue;
            }
        };
        let docs: Vec<DocId> = files
            .iter()
            .filter_map(|file| engine.design().documents().into_iter().find(|&doc| engine.design().file(doc) == file))
            .collect();
        if docs.len() != files.len() {
            tally.failures.push(format!("{name}: the project does not hold all of {files:?}"));
            continue;
        }
        if docs.contains(&DocId::Board)
            && let Some(difference) = board_order_difference(&engine)
        {
            order_dependent.push(format!("{name}: {difference}"));
        }
        let mut rng = Rng::new(seed ^ hash(&name));
        fuzz_engine(&mut engine, &docs, &mut rng, &name, &mut schematics, &mut boards);
    }

    for (kind, tally, not_fuzzed) in [
        ("schematics", &schematics, format!("{} current-format files not saved identical", sch_skipped.len())),
        ("boards", &boards, format!("{} not identical in pcb-roundtrip, {too_large} over {BOARD_SIZE_LIMIT} bytes", board_skipped.len())),
    ] {
        println!(
            "{kind}: files: {}, steps: {} ({} of them item.set), rejected batches: {}, previews: {}, failures: {}; not fuzzed: {} without items, {not_fuzzed}",
            tally.files,
            tally.steps,
            tally.set_steps,
            tally.rejected,
            tally.previews,
            tally.failures.len(),
            tally.empty
        );
    }
    println!("boards whose text depends on the order of the board's lists: {}", order_dependent.len());
    for name in &order_dependent {
        println!("ORDER {name}");
    }
    for path in sch_skipped.iter().chain(&board_skipped) {
        println!("SKIP {path}");
    }
    let failures: Vec<&String> = schematics.failures.iter().chain(&boards.failures).collect();
    for failure in &failures {
        println!("FAIL {failure}");
    }
    if failures.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn save_differences(owner: &Path) -> BTreeMap<PathBuf, Option<String>> {
    let Ok(engine) = Engine::open(owner) else { return BTreeMap::new() };
    let design = engine.design();
    let screens = design.documents().into_iter().filter(|doc| *doc != DocId::Board);
    screens
        .map(|doc| {
            let source = fs::read_to_string(design.file(doc)).unwrap_or_default().replace("\r\n", "\n");
            let written = design.render(doc);
            (design.file(doc).to_path_buf(), (source != written).then(|| first_difference(&[source], &[written])))
        })
        .collect()
}

fn board_order_difference(engine: &Engine) -> Option<String> {
    let mut board = engine.design().pcb().clone();
    board.footprints.reverse();
    board.drawings.reverse();
    board.tracks.reverse();
    board.zones.reverse();
    board.points.reverse();
    board.groups.reverse();
    board.generators.reverse();
    let reversed = pcb::write_board(&board);
    let text = engine.design().render(DocId::Board);
    (reversed != text).then(|| first_difference(&[text], &[reversed]))
}

fn render_all(engine: &Engine) -> Vec<String> {
    engine.design().documents().into_iter().map(|doc| engine.design().render(doc)).collect()
}

fn first_difference(a: &[String], b: &[String]) -> String {
    for (index, (x, y)) in a.iter().zip(b).enumerate() {
        if x != y {
            let line = x.lines().zip(y.lines()).position(|(p, q)| p != q).unwrap_or(0);
            return format!("document {index}, line {}: {:?} vs {:?}", line + 1, x.lines().nth(line), y.lines().nth(line));
        }
    }
    format!("{} documents vs {}", a.len(), b.len())
}

fn fuzz_engine(engine: &mut Engine, docs: &[DocId], rng: &mut Rng, name: &str, schematics: &mut Tally, boards: &mut Tally) {
    let original = render_all(engine);
    for &doc in docs {
        let name = format!("{name} {}", engine.design().name(doc));
        let tally = if doc == DocId::Board { &mut *boards } else { &mut *schematics };
        if !fuzz_document(engine, doc, rng, &name, tally) {
            return;
        }
    }
    let tally = if docs[0] == DocId::Board { boards } else { schematics };
    let before = render_all(engine);
    let doc = docs[0];
    let ids = unique_ids(engine, doc);
    if !ids.is_empty() {
        let id = ids[rng.below(ids.len())].to_string();
        let batch = [
            Call { command: "item.move".into(), args: json!({ "ids": [id], "dx": 2_540_000 }) },
            Call { command: "item.delete".into(), args: json!({ "ids": [id] }) },
            Call { command: "item.move".into(), args: json!({ "ids": [id], "dx": "far" }) },
        ];
        if engine.apply_batch(&batch).is_ok() || render_all(engine) != before {
            tally.failures.push(format!("{name}: a batch with an invalid last call changed the design"));
        }
    }
    while engine.undo().is_some() {}
    let restored = render_all(engine);
    if restored != original {
        tally.failures.push(format!("{name}: undo of everything: {}", first_difference(&restored, &original)));
    }
}

fn fuzz_document(engine: &mut Engine, doc: DocId, rng: &mut Rng, name: &str, tally: &mut Tally) -> bool {
    if unique_ids(engine, doc).is_empty() {
        tally.empty += 1;
        return true;
    }
    tally.files += 1;
    let render = |engine: &Engine| vec![engine.design().render(doc)];
    let mut applied = 0;
    for attempt in 0..ATTEMPTS {
        if applied >= STEPS {
            break;
        }
        let Some(calls) = random_calls(engine, doc, rng) else { continue };
        let before = render(engine);
        if attempt % 10 == 0 {
            match engine.preview_batch(&calls) {
                Ok(diff) => {
                    tally.previews += 1;
                    if render(engine) != before {
                        tally.failures.push(format!("{name}: a preview changed the design: {}", first_difference(&before, &render(engine))));
                        return false;
                    }
                    let revision = engine.revision();
                    if let Ok(done) = engine.apply_batch(&calls) {
                        if masked(&done.diff, &calls) != masked(&diff, &calls) {
                            tally.failures.push(format!("{name}: preview diff {diff:?} and apply diff {:?} differ for {calls:?}", done.diff));
                        }
                        if done.revision != revision {
                            engine.undo();
                        }
                    }
                }
                Err(_) if render(engine) != before => {
                    tally.failures.push(format!("{name}: a refused preview changed the design"));
                    return false;
                }
                Err(_) => {}
            }
        }
        match engine.apply_batch(&calls) {
            Ok(done) => {
                let after = render(engine);
                if done.diff.is_empty() {
                    continue;
                }
                engine.undo();
                let undone = render(engine);
                if undone != before {
                    tally.failures.push(format!("{name}: undo of {calls:?}: {}", first_difference(&undone, &before)));
                    return false;
                }
                engine.redo();
                let redone = render(engine);
                if redone != after {
                    tally.failures.push(format!("{name}: redo of {calls:?}: {}", first_difference(&redone, &after)));
                    return false;
                }
                applied += 1;
                tally.steps += 1;
                tally.set_steps += calls.iter().filter(|call| call.command == "item.set").count();
            }
            Err(error) => {
                tally.rejected += 1;
                let after = render(engine);
                if after != before {
                    tally.failures.push(format!("{name}: refused {calls:?} ({error}) changed the design: {}", first_difference(&before, &after)));
                    return false;
                }
            }
        }
    }
    if applied < STEPS {
        tally.failures.push(format!("{name}: only {applied} of {STEPS} steps applied in {ATTEMPTS} attempts"));
    }
    true
}

fn masked(diff: &Diff, calls: &[Call]) -> Vec<(&'static str, String, String, &'static str)> {
    let named = format!("{calls:?}");
    let entries = |state: &'static str, changes: &[ItemChange]| {
        changes
            .iter()
            .map(|change| {
                let id = if state == "added" && !named.contains(&change.id) { "*".to_string() } else { change.id.clone() };
                (state, change.document.clone(), id, change.kind)
            })
            .collect::<Vec<_>>()
    };
    let mut all = [entries("added", &diff.added), entries("removed", &diff.removed), entries("modified", &diff.modified)].concat();
    all.sort();
    all
}

pub(crate) fn unique_ids(engine: &Engine, doc: DocId) -> Vec<Kiid> {
    let mut counts: HashMap<Kiid, usize> = HashMap::new();
    for other in engine.design().documents() {
        for (_, id, _) in engine.design().entries(other) {
            *counts.entry(id).or_default() += 1;
        }
    }
    engine.design().entries(doc).into_iter().map(|(_, id, _)| id).filter(|id| counts[id] == 1).collect()
}

fn drawing_call(rng: &mut Rng) -> Call {
    let layer = ["F.SilkS", "B.SilkS", "F.Cu", "B.Cu", "Edge.Cuts", "F.Fab", "Cmts.User", "F.CrtYd"][rng.below(8)];
    let mut point = || json!([rng.below(2000) as i64 * 100_000, rng.below(2000) as i64 * 100_000]);
    let (a, b, c, d) = (point(), point(), point(), point());
    let (command, mut args) = match rng.below(7) {
        0 => ("board.add_line", json!({ "layer": layer, "start": a, "end": b })),
        1 => ("board.add_rectangle", json!({ "layer": layer, "start": a, "end": b })),
        2 => ("board.add_circle", json!({ "layer": layer, "center": a, "point": b })),
        3 => ("board.add_arc", json!({ "layer": layer, "center": a, "start": b, "end": c, "clockwise": rng.below(2) == 0 })),
        4 => ("board.add_bezier", json!({ "layer": layer, "start": a, "c1": b, "c2": c, "end": d })),
        5 => ("board.add_polygon", json!({ "layer": layer, "points": [a, b, c, d] })),
        _ => return dimension_call(layer, a, b, rng),
    };
    if rng.below(4) == 0 {
        args["width"] = json!(50_000 + rng.below(10) as i64 * 50_000);
    }
    Call { command: command.to_string(), args }
}

fn dimension_call(layer: &str, a: Value, b: Value, rng: &mut Rng) -> Call {
    let height = (rng.below(21) as i64 - 10) * 500_000;
    let (command, args) = match rng.below(4) {
        0 => ("board.add_dimension_aligned", json!({ "layer": layer, "start": a, "end": b, "height": height })),
        1 => (
            "board.add_dimension_orthogonal",
            json!({ "layer": layer, "start": a, "end": b, "height": height, "vertical": rng.below(2) == 0 }),
        ),
        2 => ("board.add_dimension_center", json!({ "layer": layer, "center": a, "end": b })),
        _ => ("board.add_dimension_radial", json!({ "layer": layer, "center": a, "end": b })),
    };
    Call { command: command.to_string(), args }
}

fn zone_call(engine: &Engine, rng: &mut Rng) -> Call {
    let layer = ["F.Cu", "B.Cu", "F.SilkS"][rng.below(3)];
    let (x, y) = (rng.below(150) as i64 * 1_000_000, rng.below(150) as i64 * 1_000_000);
    let (w, h) = (1 + rng.below(30) as i64, 1 + rng.below(30) as i64);
    let points = json!([[x, y], [x + w * 1_000_000, y], [x + w * 1_000_000, y + h * 1_000_000], [x, y + h * 1_000_000]]);
    let mut args = json!({ "layer": layer, "points": points });
    if rng.below(3) == 0 {
        args["name"] = json!("kelvin");
    }
    if rng.below(4) == 0 {
        return Call { command: "board.add_rule_area".to_string(), args };
    }
    let nets = engine.design().nets();
    if layer != "F.SilkS" && !nets.is_empty() && rng.below(2) == 0 {
        args["net"] = json!(nets[rng.below(nets.len())]);
    }
    Call { command: "board.add_zone".to_string(), args }
}

fn arrange_call(engine: &Engine, picked: Vec<String>, rng: &mut Rng) -> Call {
    let groups: Vec<String> = engine.design().pcb().groups.iter().map(|group| group.uuid.to_string()).collect();
    let mode = ["lock", "unlock", "toggle"][rng.below(3)];
    let edge = ["left", "right", "top", "bottom", "center_x", "center_y"][rng.below(6)];
    let (axis, spacing) = (["horizontal", "vertical"][rng.below(2)], ["gaps", "centers"][rng.below(2)]);
    let justify = ["left", "center", "right"][rng.below(3)];
    let attribute = ["exclude_from_bom", "exclude_from_pos_files"][rng.below(2)];
    let (angle, anchor) = ([0.0, 90.0, 180.0, 30.0][rng.below(4)], ["item", "selection_center", "aux_origin"][rng.below(3)]);
    let (dx, dy) = ((rng.below(21) as i64 - 10) * 254_000, (rng.below(21) as i64 - 10) * 254_000);
    let (command, args) = match rng.below(10) {
        0 => ("board_item.lock", json!({ "ids": picked, "mode": mode })),
        1 if !groups.is_empty() => ("board_item.ungroup", json!({ "ids": [groups[rng.below(groups.len())]] })),
        2 => ("board_item.align", json!({ "ids": picked, "edge": edge })),
        3 => ("board_item.distribute", json!({ "ids": picked, "axis": axis, "spacing": spacing })),
        4 => ("board_item.swap", json!({ "ids": picked })),
        6 => ("board_item.justify_text", json!({ "ids": picked, "justify": justify })),
        7 => ("board_item.change_track_width", json!({ "ids": picked })),
        8 => ("board_item.toggle_footprint_attribute", json!({ "ids": picked, "attribute": attribute })),
        9 => ("board_item.move_exact", json!({ "ids": picked, "dx": dx, "dy": dy, "angle": angle, "anchor": anchor })),
        _ => ("board_item.group", json!({ "ids": picked })),
    };
    Call { command: command.to_string(), args }
}

fn point_call(engine: &Engine, rng: &mut Rng) -> Option<Call> {
    let board = engine.design().pcb();
    let mut ids: Vec<String> =
        board.drawings.iter().filter(|drawing| matches!(drawing, pcb::item::Drawing::Shape(_))).map(|drawing| drawing.uuid().to_string()).collect();
    ids.extend(board.zones.iter().map(|zone| zone.uuid.to_string()));
    if ids.is_empty() {
        return None;
    }
    let id = ids[rng.below(ids.len())].clone();
    let listed = engine.query("board_item.edit_points", &json!({ "id": id })).ok()?;
    let points = listed["points"].as_array()?;
    if points.is_empty() {
        return None;
    }
    let point = &points[rng.below(points.len())];
    let at = json!([point[0].as_i64()? + (rng.below(21) as i64 - 10) * 254_000, point[1].as_i64()? + (rng.below(21) as i64 - 10) * 254_000]);
    let (command, args) = match rng.below(5) {
        0 => ("board_item.add_corner", json!({ "id": id, "at": at })),
        1 => ("board_item.remove_corner", json!({ "id": id, "corner": point })),
        2 => ("board_item.chamfer_corner", json!({ "id": id, "at": at })),
        3 => {
            let lines = listed["lines"].as_array()?;
            let sides: Vec<usize> = (0..lines.len()).filter(|&index| !lines[index]["center"].is_null()).collect();
            if sides.is_empty() {
                return None;
            }
            ("board_item.move_point", json!({ "id": id, "line": sides[rng.below(sides.len())], "to": at }))
        }
        _ => {
            let mode = ["keep_center_adjust_angle_radius", "keep_center_ends_adjust_angle", "keep_endpoints_or_start_direction"][rng.below(3)];
            ("board_item.move_point", json!({ "id": id, "point": rng.below(points.len()), "to": at, "arc_mode": mode }))
        }
    };
    Some(Call { command: command.to_string(), args })
}

fn shape_call(engine: &Engine, rng: &mut Rng) -> Option<Call> {
    let shapes: Vec<&pcb::shape::Shape> = engine
        .design()
        .pcb()
        .drawings
        .iter()
        .filter_map(|drawing| match drawing {
            pcb::item::Drawing::Shape(shape) => Some(shape),
            _ => None,
        })
        .collect();
    if shapes.is_empty() {
        return None;
    }
    let first = shapes[rng.below(shapes.len())];
    let ends = [first.base.start, first.base.end];
    let near = |shape: &pcb::shape::Shape| {
        [shape.base.start, shape.base.end].iter().any(|&point| ends.iter().any(|&end| (point - end).euclidean_norm() <= 3_000_000))
    };
    let mut ids = vec![first.uuid.to_string()];
    ids.extend(shapes.iter().filter(|shape| shape.uuid != first.uuid && near(shape)).take(3).map(|shape| shape.uuid.to_string()));
    let size = [500_000, 1_000_000, 2_000_000][rng.below(3)];
    let (command, args) = match rng.below(10) {
        0 => ("board_item.heal_shapes", json!({ "ids": ids })),
        1 => ("board_item.fillet_lines", json!({ "ids": ids, "radius": size })),
        2 => ("board_item.chamfer_lines", json!({ "ids": ids, "setback": size })),
        3 => ("board_item.dogbone_corners", json!({ "ids": ids, "radius": size, "add_slots": rng.below(2) == 0 })),
        4 => ("board_item.extend_lines", json!({ "ids": ids[..ids.len().min(2)] })),
        5 => ("board_item.merge_polygons", json!({ "ids": ids })),
        6 => ("board_item.subtract_polygons", json!({ "ids": ids })),
        7 => ("board_item.intersect_polygons", json!({ "ids": ids })),
        8 => ("board_item.simplify_polygons", json!({ "ids": ids, "tolerance": size / 10 })),
        _ => ("board_item.outset", json!({ "ids": ids, "outset": size, "round_corners": rng.below(2) == 0 })),
    };
    Some(Call { command: command.to_string(), args })
}

fn fillet_tracks_call(engine: &Engine, rng: &mut Rng) -> Option<Call> {
    let tracks: Vec<&pcb::track::Track> = engine
        .design()
        .pcb()
        .tracks
        .iter()
        .filter_map(|track| match track {
            pcb::track::BoardTrack::Track(track) if track.mid.is_none() => Some(track),
            _ => None,
        })
        .collect();
    if tracks.is_empty() {
        return None;
    }
    let first = tracks[rng.below(tracks.len())];
    let shares = |track: &pcb::track::Track| [track.start, track.end].iter().any(|point| *point == first.start || *point == first.end);
    let mut ids = vec![first.uuid.to_string()];
    ids.extend(tracks.iter().filter(|track| track.uuid != first.uuid && shares(track)).take(3).map(|track| track.uuid.to_string()));
    let radius = [250_000, 500_000, 1_000_000][rng.below(3)];
    Some(Call { command: "board_item.fillet_tracks".to_string(), args: json!({ "ids": ids, "radius": radius }) })
}

fn array_call(ids: Vec<String>, rng: &mut Rng) -> Call {
    let args = if rng.below(2) == 0 {
        json!({
            "ids": ids,
            "kind": "grid",
            "nx": 1 + rng.below(3),
            "ny": 1 + rng.below(2),
            "dx": 2_540_000,
            "dy": (1 + rng.below(2)) as i64 * 1_270_000,
            "stagger": 1 + rng.below(2),
            "arrange": rng.below(3) == 0,
        })
    } else {
        let centre = [rng.below(200) as i64 * 1_000_000, rng.below(200) as i64 * 1_000_000];
        let angle = [90.0, 45.0, 30.5][rng.below(3)];
        json!({
            "ids": ids,
            "kind": "circular",
            "centre": centre,
            "count": 2 + rng.below(3),
            "angle": angle,
            "rotate_items": rng.below(2) == 0,
        })
    };
    Call { command: "board_item.create_array".to_string(), args }
}

fn pack_call(engine: &Engine, rng: &mut Rng) -> Option<Call> {
    let footprints = &engine.design().pcb().footprints;
    if footprints.is_empty() {
        return None;
    }
    let ids: Vec<String> = (0..1 + rng.below(4)).map(|_| footprints[rng.below(footprints.len())].uuid.to_string()).collect();
    let at = [rng.below(200) as i64 * 1_000_000, rng.below(200) as i64 * 1_000_000];
    Some(Call { command: "board_item.pack_footprints".to_string(), args: json!({ "ids": ids, "dx": at[0], "dy": at[1] }) })
}

fn anchor_point(engine: &Engine, rng: &mut Rng) -> [i64; 2] {
    let board = engine.design().pcb();
    let pads: Vec<[i64; 2]> =
        board.footprints.iter().flat_map(|footprint| &footprint.pads).map(|pad| [pad.pos.x.into(), pad.pos.y.into()]).collect();
    let middles: Vec<[i64; 2]> = board
        .tracks
        .iter()
        .filter_map(|track| match track {
            pcb::track::BoardTrack::Track(track) if track.mid.is_none() => Some([
                (i64::from(track.start.x) + i64::from(track.end.x)) / 2,
                (i64::from(track.start.y) + i64::from(track.end.y)) / 2,
            ]),
            _ => None,
        })
        .collect();
    match rng.below(3) {
        0 if !middles.is_empty() => middles[rng.below(middles.len())],
        1 if !pads.is_empty() => pads[rng.below(pads.len())],
        _ => [rng.below(200) as i64 * 1_000_000, rng.below(200) as i64 * 1_000_000],
    }
}

fn via_args(engine: &Engine, rng: &mut Rng) -> Value {
    let at = anchor_point(engine, rng);
    if rng.below(4) == 0 { json!({ "at": at, "diameter": 800_000, "drill": 400_000 }) } else { json!({ "at": at }) }
}

fn track_call(engine: &Engine, rng: &mut Rng) -> Call {
    let start = anchor_point(engine, rng);
    let offsets: Vec<i64> = (0..4).map(|_| (rng.below(101) as i64 - 50) * 100_000).collect();
    let end = [start[0] + offsets[0], start[1] + offsets[1]];
    let layer = ["F.Cu", "B.Cu"][rng.below(2)];
    let (command, mut args) = if rng.below(4) == 0 {
        let mid = [(start[0] + end[0]) / 2 + offsets[2], (start[1] + end[1]) / 2 + offsets[3]];
        ("board.add_track_arc", json!({ "layer": layer, "start": start, "mid": mid, "end": end }))
    } else {
        ("board.add_track", json!({ "layer": layer, "start": start, "end": end }))
    };
    if rng.below(4) == 0 {
        args["width"] = json!(100_000 + rng.below(10) as i64 * 50_000);
    }
    Call { command: command.to_string(), args }
}

fn text_call(rng: &mut Rng) -> Call {
    let layer = ["F.SilkS", "B.SilkS", "F.Cu", "B.Cu", "Edge.Cuts", "F.Fab", "Cmts.User", "F.CrtYd"][rng.below(8)];
    let text = ["KELVIN", "say \"hi\"", "two\nlines", "${R1:VALUE}", "${REFERENCE}", "a\\b"][rng.below(6)];
    let at = [rng.below(2000) as i64 * 100_000, rng.below(2000) as i64 * 100_000];
    Call { command: "board.add_text".to_string(), args: json!({ "layer": layer, "at": at, "text": text }) }
}

pub(crate) fn random_calls(engine: &Engine, doc: DocId, rng: &mut Rng) -> Option<Vec<Call>> {
    let ids = unique_ids(engine, doc);
    if ids.is_empty() {
        return None;
    }
    let pick = |rng: &mut Rng| ids[rng.below(ids.len())];
    let some = |rng: &mut Rng| -> Vec<String> { (0..1 + rng.below(3)).map(|_| pick(rng).to_string()).collect() };
    let call = |command: &str, args: Value| Call { command: command.to_string(), args };
    if doc == DocId::Board && rng.below(4) == 0 {
        let (ids, center) = if rng.below(2) == 0 { (vec![pick(rng).to_string()], Value::Null) } else { (some(rng), json!([rng.below(200_000_000), rng.below(200_000_000)])) };
        let direction = ["left_right", "top_bottom"][rng.below(2)];
        let angle = [90.0, -90.0, 180.0, 45.0, 30.5][rng.below(5)];
        let footprints = [
            "Resistor_SMD:R_0603_1608Metric",
            "Capacitor_SMD:C_0805_2012Metric",
            "Package_SO:SOIC-8_3.9x4.9mm_P1.27mm",
            "Connector_PinHeader_2.54mm:PinHeader_1x04_P2.54mm_Vertical",
        ];
        let calls = match rng.below(17) {
            0 => vec![call("board_item.rotate", json!({ "ids": ids, "angle": angle, "center": center }))],
            1 => vec![call("board_item.flip", json!({ "ids": ids, "direction": direction, "center": center }))],
            2 => vec![call("board_item.mirror", json!({ "ids": ids, "flip": direction, "center": center }))],
            3 => vec![call("board_item.duplicate", json!({ "ids": ids, "dx": 1_270_000, "dy": rng.below(3) as i64 * 635_000 }))],
            4 => {
                let at = [rng.below(200) as i64 * 1_000_000, rng.below(200) as i64 * 1_000_000];
                vec![call("board.place_footprint", json!({ "footprint": footprints[rng.below(footprints.len())], "at": at }))]
            }
            5 => vec![call("board.add_via", via_args(engine, rng))],
            6 => vec![drawing_call(rng)],
            7 => vec![text_call(rng)],
            8 => vec![track_call(engine, rng)],
            9 => vec![zone_call(engine, rng)],
            10 => vec![arrange_call(engine, some(rng), rng)],
            11 => vec![shape_call(engine, rng)?],
            12 => vec![call("board_item.delete", json!({ "ids": some(rng), "cursor": center }))],
            13 => vec![fillet_tracks_call(engine, rng)?],
            14 => vec![array_call(some(rng), rng)],
            15 => vec![point_call(engine, rng)?],
            _ => vec![pack_call(engine, rng)?],
        };
        return Some(calls);
    }
    let roll = rng.below(if matches!(doc, DocId::Screen(_)) { 36 } else { 24 });
    if roll >= 24 {
        return super::sch_edit::fuzz_calls(engine, doc, &ids, &mut |n| rng.below(n));
    }
    let roll = if ids.len() < 6 && (roll < 4 || roll == 23) { 11 } else { roll };
    let calls = match roll {
        0..4 => vec![call("item.delete", json!({ "ids": some(rng) }))],
        4..11 => {
            let step = if rng.below(4) == 0 { 100 } else { 1_270_000 };
            let (dx, dy) = ((rng.below(11) as i64 - 5) * step, (rng.below(11) as i64 - 5) * step);
            vec![call("item.move", json!({ "ids": some(rng), "dx": dx, "dy": dy }))]
        }
        11..16 => vec![call("item.add", json!({ "document": engine.design().name(doc), "text": copy_text(engine, doc, pick(rng), rng)? }))],
        16..19 => {
            let id = pick(rng);
            let text = engine.query("item", &json!({ "id": id.to_string() })).ok()?["text"].as_str()?.to_string();
            vec![call("item.replace", json!({ "id": id.to_string(), "text": shift_first_point(&text)? }))]
        }
        19..23 => {
            let id = pick(rng).to_string();
            let listed = engine.query("item.properties", &json!({ "id": id })).ok()?;
            let writable: Vec<&Value> = listed["properties"].as_array()?.iter().filter(|property| property["writable"] == true).collect();
            if writable.is_empty() {
                return None;
            }
            let property = writable[rng.below(writable.len())];
            let value = changed_value(property, rng)?;
            vec![call("item.set", json!({ "id": id, "property": property["name"], "value": value }))]
        }
        _ => {
            let id = pick(rng).to_string();
            let last = if rng.below(3) == 0 { json!({ "ids": [rng.uuid()] }) } else { json!({ "ids": some(rng) }) };
            vec![
                call("item.move", json!({ "ids": [id], "dx": 1_270_000 })),
                call("item.move", json!({ "ids": [id], "dy": -1_270_000 })),
                call("item.delete", last),
            ]
        }
    };
    Some(calls)
}

fn changed_value(property: &Value, rng: &mut Rng) -> Option<Value> {
    let present = &property["value"];
    match property["type"].as_str()? {
        "boolean" => Some(json!(!present.as_bool()?)),
        "integer" => {
            let step = if property.get("unit").is_some() { 254_000 } else { 1 };
            Some(json!(present.as_i64()? + step))
        }
        "number" | "angle" => Some(json!(present.as_f64()? + 1.0)),
        "string" if property["name"] == "Hyperlink" => Some(json!(format!("https://example.org/{}", present.as_str()?.len()))),
        "string" => Some(json!(format!("{}x", present.as_str()?))),
        "enum" => {
            let choices = property["choices"].as_array()?;
            if choices.is_empty() {
                return None;
            }
            Some(choices[rng.below(choices.len())]["value"].clone())
        }
        _ => None,
    }
}

fn copy_text(engine: &Engine, doc: DocId, id: Kiid, rng: &mut Rng) -> Option<String> {
    let shown = engine.query("item", &json!({ "id": id.to_string() })).ok()?;
    let text = shown["text"].as_str()?;
    if text.is_empty() {
        return None;
    }
    let mut fresh: HashMap<String, String> = HashMap::new();
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('"') {
        let candidate = rest.get(start + 1..start + 37);
        if let Some(uuid) = candidate.filter(|c| Kiid::parse(c).is_some() && c.len() == 36 && rest.as_bytes().get(start + 37) == Some(&b'"')) {
            out.push_str(&rest[..start + 1]);
            out.push_str(fresh.entry(uuid.to_string()).or_insert_with(|| rng.uuid()));
            rest = &rest[start + 37..];
        } else {
            out.push_str(&rest[..start + 1]);
            rest = &rest[start + 1..];
        }
    }
    out.push_str(rest);
    let slot = engine.design().locate(doc, id)?;
    if let Item::Sch(SchItem::Symbol(symbol)) = engine.design().get(doc, slot) {
        let name = symbol.sch_symbol_library_name();
        let document = engine.design().render(doc);
        let tree = sexpr::parse(&document).ok()?;
        let library = tree.child("lib_symbols")?.children().find(|lib| lib.atom(0).is_some_and(|atom| atom.text() == name.as_str()))?;
        out = format!("(lib_symbols {})\n{out}", &document[library.span.clone()]);
    }
    Some(out)
}

fn shift_first_point(text: &str) -> Option<String> {
    let start = ["(at ", "(xy ", "(start ", "(center "].iter().filter_map(|token| text.find(token).map(|at| at + token.len())).min()?;
    let end = start + text[start..].find([' ', ')'])?;
    let value: f64 = text[start..end].parse().ok()?;
    Some(format!("{}{}{}", &text[..start], value + 2.54, &text[end..]))
}

pub(crate) fn hash(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325, |h, b| (h ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3))
}

pub(crate) struct Rng(u64);

impl Rng {
    pub(crate) fn new(seed: u64) -> Rng {
        Rng(seed | 1)
    }

    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub(crate) fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn uuid(&mut self) -> String {
        let mut bytes = [0u8; 16];
        bytes[..8].copy_from_slice(&self.next().to_le_bytes());
        bytes[8..].copy_from_slice(&self.next().to_le_bytes());
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        Kiid(bytes).to_string()
    }
}
