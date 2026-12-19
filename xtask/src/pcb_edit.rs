use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant, SystemTime};
use std::{env, fs};

use kelvin_engine::core::{Call, DocId, Engine};
use kelvin_engine::pcb::connectivity::ConnectivityData;
use serde_json::{Value, json};

use crate::connectivity::{differences, differences_either_way, edges_of, expected_edges, ignored};
use crate::core::{Rng, hash, random_calls};
use crate::oracle_run::{KICAD_BOARD_LOAD_CRASH_EXIT_CODE, json_output};
use crate::pcb::{KICAD, Oracle, Outcome, check_with, mask_new_uuids, run_silently, uuids};

const BOARDS: [&str; 30] = [
    "qa/data/pcbnew/teardrop_close_via.kicad_pcb",
    "qa/data/pcbnew/issue24649.kicad_pcb",
    "qa/data/pcbnew/issue23418_diffnet/testing.kicad_pcb",
    "qa/data/pcbnew/issue24442.kicad_pcb",
    "qa/data/pcbnew/issue24853/issue24853.kicad_pcb",
    "qa/data/pcbnew/teardrop_arc_anchor.kicad_pcb",
    "qa/data/pcbnew/keepout_no_clearance/keepout_no_clearance.kicad_pcb",
    "qa/data/pcbnew/drc_arc_arc_edge_clearance/drc_arc_arc_edge_clearance.kicad_pcb",
    "qa/data/pcbnew/issue23790/touching_zones.kicad_pcb",
    "qa/data/pcbnew/issue25021/backdrill.kicad_pcb",
    "qa/data/pcbnew/teardrop_elongated_pad.kicad_pcb",
    "qa/data/pcbnew/issue24974.kicad_pcb",
    "qa/data/pcbnew/issue24340/issue24340.kicad_pcb",
    "qa/data/pcbnew/teardrop_custom_pad_anchor.kicad_pcb",
    "qa/data/pcbnew/tuning_path_through_pad.kicad_pcb",
    "qa/data/pcbnew/issue25521_zone_names.kicad_pcb",
    "qa/data/pcbnew/issue23690_via_in_pad.kicad_pcb",
    "qa/data/pcbnew/npth_mask_bridge_test.kicad_pcb",
    "qa/data/pcbnew/diff_pair_uncoupled_tuning_drc.kicad_pcb",
    "qa/data/pcbnew/via_off_center.kicad_pcb",
    "qa/data/pcbnew/issue24192/issue24192.kicad_pcb",
    "qa/data/pcbnew/issue24286/issue24286.kicad_pcb",
    "qa/data/pcbnew/issue24758/issue24758.kicad_pcb",
    "qa/data/pcbnew/drc_skew/drc_skew.kicad_pcb",
    "qa/data/pcbnew/length_calculations.kicad_pcb",
    "qa/data/pcbnew/issue24474/issue24474.kicad_pcb",
    "qa/data/pcbnew/creepage_slots/creepage_slots.kicad_pcb",
    "qa/data/pcbnew/api_kitchen_sink.kicad_pcb",
    "demos/pic_programmer/pic_programmer.kicad_pcb",
    "demos/microwave/microwave.kicad_pcb",
];

#[derive(Default)]
struct Tally {
    sequences: usize,
    equal: usize,
    reload_order: usize,
    reloaded: Vec<String>,
    mixed: Vec<String>,
    different: Vec<String>,
    unconnected_equal: usize,
    unconnected_different: Vec<String>,
    kicad_failed: Vec<String>,
    known: BTreeMap<(&'static str, &'static str), usize>,
    errors: Vec<String>,
}

struct Known {
    board: &'static str,
    edit: Option<&'static str>,
    reason: &'static str,
}

const ANCHORS_AFTER_A_MOVED_ZONE: &str = "KiCad's editor keeps outline anchors for a zone that an edit re-added (CN_LIST::Add), its loader gives a zone layer none (CN_CONNECTIVITY_ALGO::Build), so a kept ratsnest edge that ends on the moved zone cannot equal a reload; a fresh build of the saved board agrees with kicad-cli (docs/progress/pcb-edit.md, test a_zone_moved_by_an_edit_keeps_anchors_that_a_load_does_not_give)";

const KNOWN_UNCONNECTED: [Known; 5] = [
    Known { board: "issue25521_zone_names", edit: None, reason: ANCHORS_AFTER_A_MOVED_ZONE },
    Known { board: "pic_programmer", edit: Some("item.move"), reason: ANCHORS_AFTER_A_MOVED_ZONE },
    Known { board: "teardrop_arc_anchor", edit: None, reason: "KiCad's own order dependence of the teardrop anchors, not a Kelvin defect (docs/progress/pcb-edit.md, checked 2026-11-19)" },
    Known { board: "diff_pair_uncoupled_tuning_drc", edit: Some("board_item.flip"), reason: LONE_MEMBER_FLIP },
    Known { board: "drc_skew", edit: Some("board_item.flip"), reason: LONE_MEMBER_FLIP },
];

const LONE_MEMBER_FLIP: &str = "a flip of a lone member of a tuning pattern: KiCad's loader gives the generator the layer of its first member, taken from an unordered_set, so the re-save is not deterministic; its GUI cannot make the state (FilterCollectorForHierarchy promotes the member to its pattern)";

const KNOWN_DRC_CRASHES: [Known; 1] = [Known {
    board: "issue24853",
    edit: None,
    reason: "kicad-cli pcb drc ends with exit code 0xC0000005 on this board after some edits; not tied to one command, repeats at each run (sequence 272 of seed 1: 3 of 3 runs), and the unedited board does not crash",
}];

fn known_case(list: &'static [Known], board: &str, sequence: &[Vec<Call>]) -> Option<(&'static str, &'static str)> {
    list.iter()
        .find(|case| board.contains(case.board) && case.edit.is_none_or(|edit| sequence.iter().flatten().any(|call| call.command == edit)))
        .map(|case| (case.board, case.reason))
}

fn known_crash(list: &'static [Known], board: &str, sequence: &[Vec<Call>], failure: &str) -> Option<(&'static str, &'static str)> {
    let crashed = failure.starts_with("kicad-cli pcb drc") && failure.contains(&format!("exit code {KICAD_BOARD_LOAD_CRASH_EXIT_CODE}"));
    known_case(list, board, sequence).filter(|_| crashed)
}

impl Tally {
    fn clean(&self) -> bool {
        self.different.is_empty() && self.unconnected_different.is_empty() && self.kicad_failed.is_empty() && self.errors.is_empty()
    }
}

fn read(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).replace("\r\n", "\n"))
}

fn first_line_difference(want: &str, got: &str) -> Option<String> {
    if want == got {
        return None;
    }
    let (want, got): (Vec<&str>, Vec<&str>) = (want.split('\n').collect(), got.split('\n').collect());
    let line = want.iter().zip(&got).position(|(a, b)| a != b).unwrap_or(want.len().min(got.len()));
    let shown = |lines: &[&str]| lines.get(line).map_or("<end>".to_string(), |l| format!("{l:?}"));
    Some(format!("line {}: kicad {} kelvin {}", line + 1, shown(&want), shown(&got)))
}

enum Resaved {
    Same,
    ReloadOrder,
    Reloaded(String),
    MixedPatternLayers,
    Different(String),
}

fn mixed_pattern_layers(text: &str) -> bool {
    let Ok(board) = kelvin_engine::pcb::parse_board(text) else { return false };
    let layers: HashMap<_, _> = board.tracks.iter().map(|track| (track.uuid(), track.layer())).collect();
    board.generators.iter().any(|generator| {
        let mut on: Vec<_> = generator.members.iter().filter_map(|member| layers.get(member).copied()).collect();
        on.sort();
        on.dedup();
        on.len() > 1
    })
}

fn sorted_lines(text: &str) -> Vec<&str> {
    let mut lines: Vec<&str> = text.split('\n').collect();
    lines.sort_unstable();
    lines
}

fn lines_apart(want: &str, got: &str) -> String {
    let (want, got) = (sorted_lines(want), sorted_lines(got));
    let (mut only_want, mut only_got) = (Vec::new(), Vec::new());
    let (mut i, mut j) = (0, 0);
    while i < want.len() || j < got.len() {
        match (want.get(i), got.get(j)) {
            (Some(a), Some(b)) if a == b => {
                i += 1;
                j += 1;
            }
            (Some(a), b) if b.is_none_or(|b| a < b) => {
                only_want.push(a.trim());
                i += 1;
            }
            (_, Some(b)) => {
                only_got.push(b.trim());
                j += 1;
            }
            (Some(_), None) | (None, None) => unreachable!(),
        }
    }
    let shown = |lines: &[&str]| format!("{} {:?}", lines.len(), &lines[..lines.len().min(6)]);
    format!("lines only in kicad {}, only in kelvin {}", shown(&only_want), shown(&only_got))
}

fn reload_order(saved: &str, theirs: &str) -> bool {
    sorted_lines(saved) == sorted_lines(theirs)
        && kelvin_engine::pcb::parse_board(saved).is_ok_and(|board| kelvin_engine::pcb::write_board(&board) == theirs)
}

fn uuidless_zones_apart(text: &str) -> (Vec<String>, Vec<String>) {
    let mut blocks: Vec<String> = Vec::new();
    for line in text.split('\n') {
        match blocks.last_mut() {
            Some(block) if !line.starts_with("\t(") => {
                block.push('\n');
                block.push_str(line);
            }
            _ => blocks.push(line.to_string()),
        }
    }
    let (mut loose, kept): (Vec<String>, Vec<String>) =
        blocks.into_iter().partition(|block| block.starts_with("\t(zone") && !block.contains("\n\t\t(uuid "));
    loose.sort_unstable();
    (kept, loose)
}

fn check_saved(engine: &Engine, board: &Path, drc: bool, oracle: Oracle) -> (Option<Result<(Vec<String>, usize), String>>, Result<Resaved, String>) {
    let text = engine.design().render(DocId::Board);
    if let Err(e) = fs::write(board, &text) {
        return (None, Err(e.to_string()));
    }
    if mixed_pattern_layers(&text) {
        return (None, Ok(Resaved::MixedPatternLayers));
    }
    let unconnected = drc.then(|| {
        let json = board.with_extension("drc.json");
        let _ = fs::remove_file(&json);
        let mut command = (oracle.command)();
        command.args(["pcb", "drc", "--format", "json", "--severity-all", "--output"]).arg(&json).arg(board);
        run_silently(command, oracle.limit, "kicad-cli pcb drc")?;
        json_output(&json)?;
        let oracle: Value = serde_json::from_str(&read(&json)?).map_err(|e| e.to_string())?;
        if ignored(&oracle) {
            return Ok((Vec::new(), 0));
        }
        let design = engine.design();
        let expected = expected_edges(&oracle);
        let (ours, anchors) = edges_of(design.pcb(), design.connectivity().expect("a board has connectivity"));
        let kept = differences_either_way(&expected, &ours, &anchors).0;
        if kept.is_empty() {
            return Ok((kept, 0));
        }
        let mut board = design.pcb().clone();
        let fresh = ConnectivityData::build(&mut board);
        let (fresh_ours, fresh_anchors) = edges_of(&board, &fresh);
        Ok((kept, differences(&expected, &fresh_ours, &fresh_anchors).0.len()))
    });
    let mut command = (oracle.command)();
    command.args(["pcb", "upgrade", "--force"]).arg(board);
    let upgraded = rewritten_by(board, || run_silently(command, oracle.limit, "kicad-cli pcb upgrade")).and_then(|()| read(board)).map(|theirs| {
        let known: HashSet<&str> = uuids(&text).collect();
        let theirs = mask_new_uuids(&theirs, &known);
        let Some(difference) = first_line_difference(&theirs, &text) else { return Resaved::Same };
        if reload_order(&text, &theirs) || uuidless_zones_apart(&text) == uuidless_zones_apart(&theirs) {
            return Resaved::ReloadOrder;
        }
        if kelvin_engine::pcb::parse_board(&text).is_ok_and(|board| {
            let reloaded = kelvin_engine::pcb::write_board(&board);
            reloaded == theirs || uuidless_zones_apart(&reloaded) == uuidless_zones_apart(&theirs)
        }) {
            return Resaved::Reloaded(format!("{difference}; {}", lines_apart(&theirs, &text)));
        }
        let _ = fs::write(board.with_extension("kicad"), &theirs);
        let _ = fs::write(board.with_extension("kelvin"), &text);
        Resaved::Different(difference)
    });
    (unconnected, upgraded)
}

fn rewritten_by(board: &Path, run: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    let stamp = |time: SystemTime| fs::File::options().write(true).open(board).and_then(|file| file.set_modified(time)).map_err(|e| format!("{}: {e}", board.display()));
    stamp(SystemTime::UNIX_EPOCH)?;
    run()?;
    let modified = fs::metadata(board).and_then(|meta| meta.modified()).map_err(|e| format!("{}: {e}", board.display()))?;
    if modified == SystemTime::UNIX_EPOCH {
        return Err("kicad-cli pcb upgrade ended with exit code 0 but did not write the board".to_string());
    }
    Ok(())
}

fn selection_calls(engine: &Engine, rng: &mut Rng) -> Option<Vec<Call>> {
    let corner = |rng: &mut Rng| rng.below(250_000_000) as i64 - 25_000_000;
    let (x, y) = (corner(rng), corner(rng));
    let size = 5_000_000 + rng.below(80_000_000) as i64;
    let mode = ["window", "crossing"][rng.below(2)];
    let selected = engine.query("board.select_box", &json!({ "box": [x, y, x + size, y + size], "mode": mode })).ok()?;
    let ids = selected["ids"].as_array().filter(|ids| !ids.is_empty())?.clone();
    let call = |command: &str, args: Value| Call { command: command.to_string(), args };
    Some(vec![match rng.below(3) {
        0 => call("item.move", json!({ "ids": ids, "dx": 1_270_000, "dy": -2_540_000 })),
        1 => call("board_item.rotate", json!({ "ids": ids, "angle": 90.0, "center": [x, y] })),
        _ => call("item.delete", json!({ "ids": ids })),
    }])
}

fn random_sequence(engine: &mut Engine, rng: &mut Rng) -> Vec<Vec<Call>> {
    let length = 1 + rng.below(5);
    let mut done = Vec::new();
    for _ in 0..50 {
        if done.len() == length {
            break;
        }
        let calls = if rng.below(5) == 0 { selection_calls(engine, rng) } else { random_calls(engine, DocId::Board, rng) };
        let Some(calls) = calls else { continue };
        if engine.apply_batch(&calls).is_ok_and(|applied| !applied.diff.is_empty()) {
            done.push(calls);
        }
    }
    done
}

fn culprit(engine: &mut Engine, board: &Path, sequence: &[Vec<Call>], oracle: Oracle) -> String {
    while engine.undo().is_some() {}
    for (step, calls) in sequence.iter().enumerate() {
        if engine.apply_batch(calls).is_err() {
            return format!("step {} no longer applies: {calls:?}", step + 1);
        }
        if let (_, Ok(Resaved::Different(line))) = check_saved(engine, board, false, oracle) {
            return format!("step {}: {calls:?}: {line}", step + 1);
        }
    }
    "no single prefix differs".to_string()
}

pub fn oracle(args: &[&str]) -> ExitCode {
    run_oracle(args, KICAD)
}

fn run_oracle(args: &[&str], oracle: Oracle) -> ExitCode {
    let mut numbers = Vec::new();
    let mut drc_every = 1;
    let mut board_part = None;
    let mut only_sequence = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match *arg {
            "--drc-every" => drc_every = rest.next().and_then(|value| value.parse().ok()).expect("--drc-every takes a number"),
            "--board" => board_part = Some(*rest.next().expect("--board takes a part of a board path")),
            "--sequence" => only_sequence = rest.next().and_then(|value| value.parse::<usize>().ok()),
            other => numbers.push(other.parse::<u64>().expect("seed and count are numbers")),
        }
    }
    let seed = numbers.first().copied().unwrap_or(1);
    let count = numbers.get(1).map_or(2000, |&count| count as usize);
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let oracle_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml"));
    let upgrade_root = oracle_root.join("upgrade/pcb-io");
    let work_root = oracle_root.join("pcb-edit");
    let per_board = count.div_ceil(BOARDS.len());
    let mut tally = Tally::default();
    let mut skipped = 0;
    let started = Instant::now();
    for (index, relative) in BOARDS.iter().enumerate() {
        let source = ref_root.join(relative);
        match check_with(&source, Path::new(relative), &upgrade_root, oracle) {
            Outcome::Identical | Outcome::Resaved => {}
            Outcome::PointerOrder => {
                tally.errors.push(format!("{relative}: pcb-roundtrip matches KiCad only up to its pointer order"));
                continue;
            }
            Outcome::Different(reason) | Outcome::Rejected(reason) | Outcome::Error(reason) => {
                tally.errors.push(format!("{relative}: pcb-roundtrip fails: {reason}"));
                continue;
            }
        }
        if board_part.is_some_and(|part| !relative.contains(part)) {
            let next = (tally.sequences + per_board).min(count);
            skipped += next - tally.sequences;
            tally.sequences = next;
            continue;
        }
        let dir = work_root.join(format!("{index:02}"));
        let _ = fs::remove_dir_all(&dir);
        if let Err(e) = fs::create_dir_all(&dir) {
            tally.errors.push(format!("{relative}: {e}"));
            continue;
        }
        let files = std::iter::once(source.clone()).chain(["kicad_pro", "kicad_prl", "kicad_dru"].map(|e| source.with_extension(e)));
        for file in files.filter(|file| file.exists()) {
            let _ = fs::copy(&file, dir.join(file.file_name().expect("a file name")));
        }
        let board = dir.join(source.file_name().expect("a file name"));
        let mut engine = match Engine::open(&board) {
            Ok(engine) => engine,
            Err(e) => {
                tally.errors.push(format!("{relative}: does not open: {e}"));
                continue;
            }
        };
        let original = engine.design().render(DocId::Board);
        for _ in 0..per_board {
            if tally.sequences == count {
                break;
            }
            let number = tally.sequences;
            if only_sequence.is_some_and(|only| only != number) {
                tally.sequences += 1;
                skipped += 1;
                continue;
            }
            let mut rng = Rng::new(seed ^ hash(relative) ^ ((number as u64) << 24));
            let sequence = random_sequence(&mut engine, &mut rng);
            tally.sequences += 1;
            let name = format!("{relative} #{number}");
            let (unconnected, upgraded) = check_saved(&engine, &board, number % drc_every == 0, oracle);
            match unconnected {
                Some(Ok((lines, _))) if lines.is_empty() => tally.unconnected_equal += 1,
                Some(Ok((_, _))) if known_case(&KNOWN_UNCONNECTED, relative, &sequence).is_some() => {
                    eprintln!("known case: {name}");
                    *tally.known.entry(known_case(&KNOWN_UNCONNECTED, relative, &sequence).expect("a known case")).or_default() += 1;
                }
                Some(Ok((lines, fresh))) => tally.unconnected_different.push(format!(
                    "{name}: {} differences ({fresh} for a fresh build of the saved board), the first {}; {sequence:?}",
                    lines.len(),
                    lines.iter().take(4).cloned().collect::<Vec<_>>().join(" | ")
                )),
                Some(Err(e)) => match known_crash(&KNOWN_DRC_CRASHES, relative, &sequence, &e) {
                    Some(known) => *tally.known.entry(known).or_default() += 1,
                    None => tally.kicad_failed.push(format!("{name}: {e}; {sequence:?}")),
                },
                None => {}
            }
            match upgraded {
                Ok(Resaved::Same) => tally.equal += 1,
                Ok(Resaved::ReloadOrder) => tally.reload_order += 1,
                Ok(Resaved::Reloaded(line)) => tally.reloaded.push(format!("{name}: {line}; {sequence:?}")),
                Ok(Resaved::MixedPatternLayers) => tally.mixed.push(format!("{name}: {sequence:?}")),
                Ok(Resaved::Different(_)) => {
                    let cause = culprit(&mut engine, &board, &sequence, oracle);
                    tally.different.push(format!("{name}: {cause}"));
                }
                Err(e) => tally.kicad_failed.push(format!("{name}: {e}; {sequence:?}")),
            }
            while engine.undo().is_some() {}
            if engine.design().render(DocId::Board) != original {
                tally.errors.push(format!("{name}: undo of the sequence does not give back the board"));
                break;
            }
        }
        println!("{relative}: {} sequences so far, {:.0} s", tally.sequences - skipped, started.elapsed().as_secs_f64());
    }
    println!(
        "pcb-edit-oracle: sequences {}, files equal {}, equal after KiCad's reload order {}, equal after a reload {}, tuning patterns on mixed layers {}, different {}; unconnected equal {}, different {}; kicad-cli failures {}; known {}; errors {}",
        tally.sequences - skipped,
        tally.equal,
        tally.reload_order,
        tally.reloaded.len(),
        tally.mixed.len(),
        tally.different.len(),
        tally.unconnected_equal,
        tally.unconnected_different.len(),
        tally.kicad_failed.len(),
        tally.known.values().sum::<usize>(),
        tally.errors.len()
    );
    for ((board, reason), count) in &tally.known {
        println!("KNOWN {count} on {board}: {reason}");
    }
    for line in &tally.reloaded {
        println!("RELOADED {line}");
    }
    for line in &tally.mixed {
        println!("MIXED {line}");
    }
    for line in &tally.different {
        println!("DIFF {line}");
    }
    for line in &tally.unconnected_different {
        println!("UNCONNECTED {line}");
    }
    for line in &tally.kicad_failed {
        println!("KICAD-FAILED {line}");
    }
    for line in &tally.errors {
        println!("ERROR {line}");
    }
    if tally.clean() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

type Edge = (i32, (i32, i32), (i32, i32));

fn edge_set(data: &ConnectivityData) -> Vec<Edge> {
    let mut edges: Vec<Edge> = data
        .unconnected_edges()
        .into_iter()
        .map(|e| {
            let (a, b) = ((e.source_pos.x, e.source_pos.y), (e.target_pos.x, e.target_pos.y));
            (e.net, a.min(b), a.max(b))
        })
        .collect();
    edges.sort();
    edges
}

fn report(name: &str, times: &mut [Duration]) {
    times.sort();
    let ms = |d: Duration| d.as_secs_f64() * 1000.0;
    println!("{name}: {} runs, median {:.2} ms, max {:.2} ms", times.len(), ms(times[times.len() / 2]), ms(times[times.len() - 1]));
}

pub fn bench(path: &str) -> ExitCode {
    let started = Instant::now();
    let mut engine = match Engine::open(Path::new(path)) {
        Ok(engine) => engine,
        Err(error) => {
            eprintln!("{error}");
            return ExitCode::FAILURE;
        }
    };
    println!("open: {:.2} s", started.elapsed().as_secs_f64());
    let ids: Vec<String> = engine.design().pcb().footprints.iter().take(20).map(|f| f.uuid.to_string()).collect();
    let (mut moves, mut undos) = (Vec::new(), Vec::new());
    for id in &ids {
        let call = Call { command: "item.move".to_string(), args: json!({ "ids": [id], "dx": 1_000_000 }) };
        let at = Instant::now();
        engine.apply_batch(&[call]).expect("a footprint moves");
        moves.push(at.elapsed());
        let at = Instant::now();
        engine.undo().expect("the move undoes");
        undos.push(at.elapsed());
    }
    report("move one footprint", &mut moves);
    report("undo", &mut undos);
    let calls: Vec<Call> = ids.iter().map(|id| Call { command: "item.move".to_string(), args: json!({ "ids": [id], "dy": 2_000_000 }) }).collect();
    engine.apply_batch(&calls).expect("the footprints move");
    let kept = edge_set(engine.design().connectivity().expect("a board has connectivity"));
    let mut board = engine.design().pcb().clone();
    let at = Instant::now();
    let fresh = edge_set(&ConnectivityData::build(&mut board));
    println!("fresh build: {:.2} s", at.elapsed().as_secs_f64());
    println!("unconnected edges: kept {}, fresh {}", kept.len(), fresh.len());
    if kept == fresh {
        ExitCode::SUCCESS
    } else {
        for edge in kept.iter().filter(|e| !fresh.contains(e)).take(5) {
            println!("only kept: {edge:?}");
        }
        for edge in fresh.iter().filter(|e| !kept.contains(e)).take(5) {
            println!("only fresh: {edge:?}");
        }
        ExitCode::FAILURE
    }
}

const QUERY_ACTIONS: &[(&str, &str)] = &[
    ("board.expand_connection", "pcbnew.InteractiveSelection.SelectConnection"),
    ("board.select_net", "pcbnew.InteractiveSelection.SelectNet"),
    ("board.select_sheet", "pcbnew.InteractiveSelection.SelectOnSheet"),
    ("board.select_sheet", "pcbnew.InteractiveSelection.SelectSameSheet"),
    ("board.statistics", "pcbnew.InspectionTool.ShowBoardStatistics"),
    ("board.measure", "common.Interactive.measureTool"),
];

const INTERACTIVE: &str = "a step of an interactive tool; the command takes the final points and values";
const SIZE_LISTS: &str = "the toolbar's track and via size lists are frame state; the commands take a size or the first entry";
const LATER: &str = "not ported yet";
const DRC: &str = "runs the DRC engine's rule resolution; the drc stream is not on dev";

const REASONS: &[(&str, &str)] = &[
    ("pcbnew.InteractiveDrawing.incWidth", INTERACTIVE),
    ("pcbnew.InteractiveDrawing.decWidth", INTERACTIVE),
    ("pcbnew.InteractiveDrawing.arcPosture", INTERACTIVE),
    ("pcbnew.InteractiveDrawing.deleteLastPoint", INTERACTIVE),
    ("pcbnew.InteractiveDrawing.closeOutline", INTERACTIVE),
    ("pcbnew.InteractiveDrawing.changeDimensionArrows", INTERACTIVE),
    ("pcbnew.InteractiveEdit.skip", INTERACTIVE),
    ("pcbnew.EditorControl.lineMode", "the angle snap mode is frame state; the commands take the corners that the mode would give"),
    ("pcbnew.EditorControl.angleSnapModeChanged", "the angle snap mode is frame state; the commands take the corners that the mode would give"),
    ("pcbnew.EditorControl.trackWidth", SIZE_LISTS),
    ("pcbnew.EditorControl.viaSize", SIZE_LISTS),
    ("pcbnew.EditorControl.autoTrackWidth", SIZE_LISTS),
    ("pcbnew.EditorControl.trackViaSizeChanged", SIZE_LISTS),
    ("pcbnew.Picker.", "interactive picking; an agent names ids and points"),
    ("pcbnew.InteractiveMove.", "an interactive move with a reference point; item.move and board_item.duplicate take the final offset"),
    ("pcbnew.InteractiveEdit.FindMove", "finds a footprint and starts an interactive move; the select queries and item.move do both steps"),
    ("pcbnew.InteractiveSelection.DeselectNet", "selection is a query and holds no state to remove items from"),
    ("pcbnew.InteractiveSelection.FilterSelection", "the filter argument of the selection queries"),
    ("pcbnew.Control.changeTrackLayer", "steps the active layer, which is frame state; item.set Layer sets a track's layer"),
    ("pcbnew.InteractiveEdit.properties", "the properties dialog: the item.properties query and item.set"),
    ("pcbnew.InteractiveEdit.duplicateIncrementPads", "the footprint editor's pad duplicate"),
    ("pcbnew.InteractiveDrawing.textbox", "the dialog grows the box to PCB_TEXTBOX::GetMinSize, which needs KIFONT::FONT::LinebreakText"),
    ("pcbnew.InteractiveDrawing.leader", "KiCad sets the leader's text in the dimension dialog right after the commit; not ported yet"),
    ("pcbnew.InteractiveDrawing.placeCharacteristics", "builds a table from the board characteristics; not ported yet"),
    ("pcbnew.InteractiveDrawing.placeStackup", "builds a table from the stackup; not ported yet"),
    ("pcbnew.InteractiveDrawing.placeImportedGraphics", "the graphics importers (DXF, SVG) are not ported"),
    ("pcbnew.InteractiveDrawing.ddImportGraphics", "the graphics importers (DXF, SVG) are not ported"),
    ("pcbnew.InteractiveEdit.editVertices", "the point editor's vertex dialog; not ported yet"),
    ("common.Control.magneticSnap", "the magnetic snap settings are frame state; board.snap takes them as arguments"),
    ("pcbnew.InspectionTool.InspectClearance", DRC),
    ("pcbnew.InspectionTool.InspectConstraints", DRC),
    ("pcbnew.InspectionTool.DiffFootprint", "FOOTPRINT::FootprintNeedsUpdate belongs to the drc stream's library_parity provider, not on dev"),
    ("pcbnew.EditorControl.highlight", "net highlighting is view state; board.select_net gives the items"),
    ("pcbnew.EditorControl.toggleLastNetHighlight", "net highlighting is view state; board.select_net gives the items"),
    ("pcbnew.EditorControl.toggleNetHighlight", "net highlighting is view state; board.select_net gives the items"),
    ("pcbnew.EditorControl.clearHighlight", "net highlighting is view state"),
    ("pcbnew.Control.localRatsnestTool", "the local ratsnest is view state; board.ratsnest with footprint gives its edges"),
    ("pcbnew.Control.hideDynamicRatsnest", "the dynamic ratsnest is view state of a move"),
    ("pcbnew.Control.updateLocalRatsnest", "the local ratsnest is view state; board.ratsnest with footprint gives its edges"),
    ("pcbnew.Control.showRatsnest", "ratsnest display is view state"),
    ("pcbnew.Control.ratsnestLineMode", "ratsnest display is view state"),
    ("pcbnew.Control.ratsnestModeCycle", "ratsnest display is view state"),
    ("pcbnew.", LATER),
];

fn parity_reason(action: &str, owner: &str) -> String {
    if !matches!(owner, "pcb-edit" | "unassigned (nearest: pcb-edit)" | "not in docs/parity") {
        return format!("work of `{owner}`");
    }
    REASONS.iter().find(|(prefix, _)| action.starts_with(prefix)).map_or(LATER, |(_, reason)| reason).to_string()
}

pub fn parity() -> ExitCode {
    use kelvin_engine::action::table::ACTIONS;
    use kelvin_engine::action::tool_action::ActionSource;
    use std::collections::BTreeMap;

    let mut done: BTreeMap<&str, Vec<&str>> = BTreeMap::new();
    for def in kelvin_engine::core::COMMANDS {
        for &action in def.kicad_actions {
            done.entry(action).or_default().push(def.name);
        }
    }
    for &(query, action) in QUERY_ACTIONS {
        done.entry(action).or_default().push(query);
    }
    let board = |name: &str| name.starts_with("pcbnew.") || done.contains_key(name);
    let mut tools: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut rows = Vec::new();
    for action in ACTIONS.iter().filter(|action| action.source == ActionSource::Pcbnew && board(action.name) || done.contains_key(action.name)) {
        let tool = action.name.rsplit_once('.').map_or(action.name, |(tool, _)| tool).to_string();
        let entry = tools.entry(tool).or_default();
        entry.0 += 1;
        if let Some(names) = done.get(action.name) {
            entry.1 += 1;
            rows.push(format!("| `{}` | {} | {} |", action.name, action.get_friendly_name(), names.iter().map(|n| format!("`{n}`")).collect::<Vec<_>>().join(", ")));
        }
    }
    let (all, with): (usize, usize) = tools.values().fold((0, 0), |(a, w), (t, c)| (a + t, w + c));
    println!("Board actions: {all}; with a command or query: {with}; without: {}.\n", all - with);
    println!("| Tool | Actions | With a command |\n| --- | --- | --- |");
    for (tool, (total, covered)) in &tools {
        println!("| `{tool}` | {total} | {covered} |");
    }
    println!("\n| KiCad action | Name | Engine |\n| --- | --- | --- |");
    for row in rows {
        println!("{row}");
    }
    let owners = parity_owners();
    println!("\n| KiCad action without a command | Name | Stream | Reason |\n| --- | --- | --- | --- |");
    for action in ACTIONS.iter().filter(|action| action.source == ActionSource::Pcbnew && !done.contains_key(action.name)) {
        let owner = owners.get(action.name).map_or("not in docs/parity", String::as_str);
        println!("| `{}` | {} | {owner} | {} |", action.name, action.get_friendly_name(), parity_reason(action.name, owner));
    }
    ExitCode::SUCCESS
}

fn parity_owners() -> std::collections::BTreeMap<String, String> {
    let parity = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../docs/parity");
    let rows = |file: &str, column: usize| -> Vec<(String, String)> {
        let text = fs::read_to_string(parity.join(file)).unwrap_or_default();
        text.lines()
            .filter_map(|line| {
                let cells: Vec<&str> = line.split('|').map(str::trim).collect();
                let name = cells.get(1..)?.iter().find_map(|cell| cell.split('`').nth(1).filter(|n| n.starts_with("pcbnew.")))?;
                Some((name.to_string(), cells.get(column)?.to_string()))
            })
            .collect()
    };
    let nearest: std::collections::BTreeMap<String, String> = rows("14-unassigned.md", 5).into_iter().collect();
    rows("02-actions-pcb.md", 3)
        .into_iter()
        .map(|(name, stream)| {
            let owner = match (stream.as_str(), nearest.get(&name)) {
                ("unassigned", Some(near)) => format!("unassigned (nearest: {near})"),
                _ => stream,
            };
            (name, owner)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::oracle_run::fakes;
    use crate::pcb::tests::{dies_with_code_0, dies_with_code_7, early, ends, never_ends};

    fn saved_board(name: &str) -> (PathBuf, PathBuf) {
        let folder = fakes::scratch(name);
        let board = folder.join("board.kicad_pcb");
        fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/pcb/footprint_text_box.kicad_pcb"), &board).unwrap();
        (folder, board)
    }

    #[test]
    fn an_oracle_that_ends_early_fails_both_checks_of_a_saved_board_and_the_gate() {
        let (folder, board) = saved_board("pcb-edit");
        let engine = Engine::open(&board).unwrap();
        for (oracle, reason) in [(ends(dies_with_code_7), "exit code 7"), (early(never_ends), "time limit")] {
            let (unconnected, upgraded) = check_saved(&engine, &board, true, oracle);
            let drc = unconnected.expect("the drc check ran").unwrap_err();
            assert!(drc.contains(reason), "{drc}");
            let upgrade = upgraded.err().expect("the upgrade check failed");
            assert!(upgrade.contains(reason), "{upgrade}");
        }
        let (unconnected, upgraded) = check_saved(&engine, &board, true, ends(dies_with_code_0));
        assert!(unconnected.expect("the drc check ran").unwrap_err().contains("missing"), "a drc run without a report is no verdict");
        assert!(upgraded.err().expect("the upgrade check failed").contains("did not write the board"));
        let mut tally = Tally::default();
        assert!(tally.clean());
        tally.kicad_failed.push("a dead oracle".to_string());
        assert!(!tally.clean(), "a sequence that KiCad did not judge fails the gate");
        let _ = fs::remove_dir_all(&folder);
    }

    #[test]
    fn a_known_case_needs_its_board_and_its_edit_and_a_crash_needs_the_exit_code_of_the_crash() {
        let call = |command: &str| vec![Call { command: command.to_string(), args: json!({}) }];
        let moved = [call("item.move")];
        let zones = "qa/data/pcbnew/issue25521_zone_names.kicad_pcb";
        assert!(known_case(&KNOWN_UNCONNECTED, zones, &moved).is_some());
        assert!(known_case(&KNOWN_UNCONNECTED, zones, &[call("board_item.rotate")]).is_some(), "a known board without an edit condition");
        let pic = "demos/pic_programmer/pic_programmer.kicad_pcb";
        assert!(known_case(&KNOWN_UNCONNECTED, pic, &moved).is_some());
        assert!(known_case(&KNOWN_UNCONNECTED, pic, &[call("board_item.rotate")]).is_none(), "another edit on a known board is not known");
        assert!(known_case(&KNOWN_UNCONNECTED, "qa/data/pcbnew/other.kicad_pcb", &moved).is_none(), "another board is not known");
        let board = "qa/data/pcbnew/issue24853/issue24853.kicad_pcb";
        let crash = format!("kicad-cli pcb drc ended with exit code {KICAD_BOARD_LOAD_CRASH_EXIT_CODE}, the gate expects [0]");
        assert!(known_crash(&KNOWN_DRC_CRASHES, board, &moved, &crash).is_some());
        assert!(known_crash(&KNOWN_DRC_CRASHES, board, &moved, "kicad-cli pcb drc ended with exit code 1, the gate expects [0]").is_none());
        assert!(known_crash(&KNOWN_DRC_CRASHES, board, &moved, "kicad-cli pcb drc stopped at the time limit of 900 s").is_none());
        assert!(known_crash(&KNOWN_DRC_CRASHES, board, &moved, &crash.replace("pcb drc", "pcb upgrade")).is_none());
        assert!(known_crash(&KNOWN_DRC_CRASHES, "qa/data/pcbnew/other.kicad_pcb", &moved, &crash).is_none());
    }
}

pub fn tables(args: &[&str]) -> ExitCode {
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let work_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("pcb-tables");
    let count = args.first().and_then(|value| value.parse::<usize>().ok()).unwrap_or(8);
    let at = [10_000_000, 20_000_000];
    let _ = fs::create_dir_all(&work_root);
    let shape_file = work_root.join("shape.txt");
    if fs::write(&shape_file, "# a shape
Unit=MM
XScale=10
YScale=2

$COORD
0 0.5
0.5 1
1 0.5
0.5 0
$ENDCOORD
").is_err() {
        println!("pcb-tables-oracle: the shape file is not written");
        return ExitCode::FAILURE;
    }
    let shape_file = shape_file.to_string_lossy().replace('\\', "/");
    let variants = [
        ("board.add_board_characteristics", json!({ "layer": "Cmts.User", "at": at })),
        ("board.add_board_characteristics", json!({ "layer": "F.Silkscreen", "at": at, "units": "inch" })),
        ("board.add_stackup_table", json!({ "layer": "Cmts.User", "at": at })),
        ("board.add_stackup_table", json!({ "layer": "Eco1.User", "at": at, "units": "inch" })),
        ("board.add_stackup_table", json!({ "layer": "Dwgs.User", "at": at, "units": "mils" })),
        ("board.add_microwave_gap", json!({ "at": at, "size": 300_000 })),
        ("board.add_microwave_stub", json!({ "at": at, "size": 500_000, "track_width": 200_000 })),
        ("board.add_microwave_stub_arc", json!({ "at": at, "radius": 1_000_000, "angle": 90.0 })),
        ("board.add_microwave_inductor", json!({ "start": [0, 0], "end": [5_000_000, 0], "length": 17_000_000, "name": "L1" })),
        ("board.add_microwave_polygon", json!({ "at": at, "file": shape_file, "shape": "normal", "track_width": 200_000 })),
        ("board.add_microwave_polygon", json!({ "at": at, "file": shape_file, "shape": "symmetrical", "track_width": 200_000 })),
        ("board.add_microwave_polygon", json!({ "at": at, "file": shape_file, "shape": "mirrored", "track_width": 200_000 })),
    ];
    let (mut same, mut skipped, mut failures) = (0, 0, Vec::new());
    for (index, relative) in BOARDS.iter().take(count).enumerate() {
        let source = ref_root.join(relative);
        let dir = work_root.join(format!("{index:02}"));
        let _ = fs::remove_dir_all(&dir);
        if fs::create_dir_all(&dir).is_err() {
            failures.push(format!("{relative}: no scratch directory"));
            continue;
        }
        let files = std::iter::once(source.clone()).chain(["kicad_pro", "kicad_prl", "kicad_dru"].map(|e| source.with_extension(e)));
        for file in files.filter(|file| file.exists()) {
            let _ = fs::copy(&file, dir.join(file.file_name().expect("a file name")));
        }
        let board = dir.join(source.file_name().expect("a file name"));
        let Ok(mut engine) = Engine::open(&board) else {
            failures.push(format!("{relative}: does not open"));
            continue;
        };
        for (command, args) in &variants {
            let call = Call { command: (*command).to_string(), args: args.clone() };
            if let Err(error) = engine.apply_batch(&[call]) {
                let reason = format!("{error:?}");
                let disabled = reason.contains("is not an enabled layer of the board") || reason.contains("Requested length too large");
                if disabled {
                    skipped += 1;
                } else {
                    failures.push(format!("{relative}: {command} {args}: {error:?}"));
                }
                continue;
            }
            match check_saved(&engine, &board, false, KICAD).1 {
                Ok(Resaved::Same | Resaved::ReloadOrder) => same += 1,
                Ok(Resaved::Reloaded(line) | Resaved::Different(line)) => failures.push(format!("{relative}: {command} {args}: {line}")),
                Ok(Resaved::MixedPatternLayers) => {}
                Err(error) => failures.push(format!("{relative}: kicad-cli: {error}")),
            }
            engine.undo();
        }
    }
    println!("pcb-tables-oracle: boards {count}, variants {}, files equal after kicad-cli pcb upgrade {same}, skipped as refused for a layer that the board lacks or a coil that is too long {skipped}, failures {}", variants.len(), failures.len());
    for failure in &failures {
        println!("  {failure}");
    }
    if failures.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
