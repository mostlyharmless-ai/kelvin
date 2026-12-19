use std::sync::{Arc, Mutex};

use serde_json::json;

use crate::geom::V2;

use super::pcb_tests::{board, call};
use super::Engine;
use super::ar_autoplacer::{AutoplaceHooks, RefreshCallback};
use crate::progress_reporter::ProgressReporter;

const MOVING: &str = "aaaaaaaa-0000-4000-8000-000000000001";
const FIXED: &str = "aaaaaaaa-0000-4000-8000-000000000002";
const LOCKED: &str = "aaaaaaaa-0000-4000-8000-000000000003";

fn part(uuid: &str, number: u32, at: (i32, i32), locked: bool) -> String {
    let lock = if locked { " (locked yes)" } else { "" };
    format!(
        "(footprint \"R\" (layer \"F.Cu\"){lock} (uuid \"{uuid}\") (at {} {}) \
         (property \"Reference\" \"R{number}\" (at 0 -2 0) (layer \"F.Fab\") (uuid \"aaaaaaaa-1000-4000-8000-00000000000{number}\") (effects (font (size 1 1) (thickness 0.15)))) \
         (pad \"1\" smd rect (at -1 0) (size 1 1) (layers \"F.Cu\") (net \"N\") (uuid \"aaaaaaaa-2000-4000-8000-00000000000{number}\")) \
         (pad \"2\" smd rect (at 1 0) (size 1 1) (layers \"F.Cu\") (uuid \"aaaaaaaa-3000-4000-8000-00000000000{number}\")))",
        at.0, at.1
    )
}

fn edge(start: (i32, i32), end: (i32, i32), number: u32) -> String {
    format!(
        "(gr_line (start {} {}) (end {} {}) (stroke (width 0.1) (type solid)) (layer \"Edge.Cuts\") (uuid \"aaaaaaaa-4000-4000-8000-00000000000{number}\"))",
        start.0, start.1, end.0, end.1
    )
}

fn outline() -> String {
    [edge((0, 0), (40, 0), 1), edge((40, 0), (40, 30), 2), edge((40, 30), (0, 30), 3), edge((0, 30), (0, 0), 4)].join("\n")
}

fn position(engine: &Engine, uuid: &str) -> V2 {
    engine.design().pcb().footprints.iter().find(|footprint| footprint.uuid.to_string() == uuid).unwrap().pos
}

fn autoplace(engine: &mut Engine, command: &str, args: serde_json::Value) -> Result<(), String> {
    engine.apply_batch(&[call(command, args)]).map(|_| ()).map_err(|error| format!("{error:?}"))
}

#[test]
fn a_selected_footprint_moves_onto_the_board_next_to_the_footprint_it_connects_to_in_one_undo_step() {
    let text = format!("{}\n{}\n{}", outline(), part(MOVING, 1, (-20, -20), false), part(FIXED, 2, (10, 10), false));
    let mut engine = board("autoplace-move", &text);
    let before = position(&engine, MOVING);
    autoplace(&mut engine, "board.autoplace_selected", json!({ "ids": [MOVING] })).unwrap();
    let after = position(&engine, MOVING);
    assert_ne!(after, before);
    assert!(after.x >= 0 && after.x <= 40_000_000 && after.y >= 0 && after.y <= 30_000_000, "{after:?}");
    assert_eq!(position(&engine, FIXED), V2::new(10_000_000, 10_000_000), "the other footprint stays");
    engine.undo().unwrap();
    assert_eq!(position(&engine, MOVING), before);
}

#[test]
fn locked_footprints_stay_unless_the_locks_are_overridden() {
    let text = format!("{}\n{}\n{}", outline(), part(LOCKED, 3, (-20, -20), true), part(FIXED, 2, (10, 10), false));
    let mut engine = board("autoplace-locked", &text);
    autoplace(&mut engine, "board.autoplace_selected", json!({ "ids": [LOCKED] })).unwrap();
    assert_eq!(position(&engine, LOCKED), V2::new(-20_000_000, -20_000_000));
    autoplace(&mut engine, "board.autoplace_selected", json!({ "ids": [LOCKED], "override_locks": true })).unwrap();
    assert_ne!(position(&engine, LOCKED), V2::new(-20_000_000, -20_000_000));
}




#[test]
fn a_cancelled_reporter_stops_the_autoplacer_and_changes_nothing() {
    let text = format!("{}
{}
{}", outline(), part(MOVING, 1, (-20, -20), false), part(FIXED, 2, (45, 10), false));
    let mut engine = board("autoplace-cancel", &text);
    let reporter = Arc::new(ProgressReporter::new(1));
    reporter.cancel();
    engine.set_autoplace_hooks(AutoplaceHooks { progress: Some(reporter.clone()), refresh: None });
    let applied = engine.apply_batch(&[call("board.autoplace_selected", json!({ "ids": [MOVING, FIXED] }))]).unwrap();
    assert_eq!(applied.output, vec![json!({ "placed": [], "cancelled": true })]);
    assert_eq!(position(&engine, MOVING), V2::new(-20_000_000, -20_000_000));
    assert_eq!(position(&engine, FIXED), V2::new(45_000_000, 10_000_000));
}

#[test]
fn the_refresh_callback_gets_each_footprint_that_moved_after_one_call_without_a_footprint() {
    let text = format!("{}
{}
{}", outline(), part(MOVING, 1, (-20, -20), false), part(FIXED, 2, (45, 10), false));
    let mut engine = board("autoplace-refresh", &text);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = seen.clone();
    let refresh: RefreshCallback = Arc::new(move |placement| sink.lock().unwrap().push(placement.map(|placement| (placement.footprint.to_string(), placement.position))));
    engine.set_autoplace_hooks(AutoplaceHooks { progress: None, refresh: Some(refresh) });
    autoplace(&mut engine, "board.autoplace_selected", json!({ "ids": [MOVING, FIXED] })).unwrap();
    let seen = seen.lock().unwrap();
    assert_eq!(seen.len(), 3);
    assert_eq!(seen[0], None);
    let moved: Vec<&str> = seen[1..].iter().map(|entry| entry.as_ref().unwrap().0.as_str()).collect();
    assert!(moved.contains(&MOVING) && moved.contains(&FIXED), "{moved:?}");
    assert_eq!(seen[1].as_ref().unwrap().1, position(&engine, &seen[1].as_ref().unwrap().0));
}

#[test]
fn a_commit_that_appends_joins_the_previous_undo_step_and_redo_brings_both_back() {
    let text = format!("{}
{}
{}", outline(), part(MOVING, 1, (-20, -20), false), part(FIXED, 2, (45, 10), false));
    let mut engine = board("autoplace-append", &text);
    let (moving, fixed) = (position(&engine, MOVING), position(&engine, FIXED));
    engine.apply_batch(&[call("board.autoplace_selected", json!({ "ids": [MOVING] }))]).unwrap();
    engine.apply_appending(&[call("board.autoplace_selected", json!({ "ids": [FIXED] }))]).unwrap();
    let (moved, also_moved) = (position(&engine, MOVING), position(&engine, FIXED));
    assert_ne!((moved, also_moved), (moving, fixed));
    engine.undo().unwrap();
    assert_eq!((position(&engine, MOVING), position(&engine, FIXED)), (moving, fixed), "one undo takes both commits back");
    engine.redo().unwrap();
    assert_eq!((position(&engine, MOVING), position(&engine, FIXED)), (moved, also_moved), "one redo brings both back");
}

fn corpus_board(name: &str) -> Engine {
    let source = std::path::PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/pic_programmer");
    let dir = crate::test_ref::scratch(&format!("autoplace-{name}"));
    for file in ["pic_programmer.kicad_pro", "pic_programmer.kicad_pcb"] {
        std::fs::copy(source.join(file), dir.join(file)).unwrap();
    }
    Engine::open(&dir.join("pic_programmer.kicad_pro")).unwrap()
}

fn conflicts(engine: &Engine, ids: &[String]) -> std::collections::BTreeSet<String> {
    let output = engine.query("pcb.courtyard_conflicts", &json!({ "items": ids })).unwrap();
    output["conflicts"].as_array().unwrap().iter().map(|conflict| conflict["item"].as_str().unwrap().to_string()).collect()
}

#[test]
fn the_autoplacer_leaves_the_footprints_of_a_corpus_board_on_the_board_without_new_courtyard_conflicts() {
    use crate::pcb::board_bbox::board_edges_bbox;
    use crate::pcb::item_bbox::footprint_bbox;

    let mut engine = corpus_board("legal");
    let ids: Vec<String> = engine.design().pcb().footprints.iter().filter(|footprint| !footprint.locked).take(8).map(|footprint| footprint.uuid.to_string()).collect();
    assert_eq!(ids.len(), 8);
    let before = conflicts(&engine, &ids);
    let started: Vec<V2> = engine.design().pcb().footprints.iter().map(|footprint| footprint.pos).collect();
    autoplace(&mut engine, "board.autoplace_selected", json!({ "ids": ids })).unwrap();
    let board = engine.design().pcb();
    let moved = board.footprints.iter().zip(&started).filter(|(footprint, start)| footprint.pos != **start).count();
    assert!(moved > 0, "the autoplacer moved footprints");
    let edges = board_edges_bbox(board);
    for footprint in board.footprints.iter().filter(|footprint| ids.contains(&footprint.uuid.to_string())) {
        let bbox = footprint_bbox(board, footprint, false).unwrap();
        assert!(edges.contains_box(&bbox), "{} is inside the board edges", footprint.reference());
    }
    let after = conflicts(&engine, &ids);
    assert!(after.is_subset(&before), "new courtyard conflicts: {:?}", after.difference(&before).collect::<Vec<_>>());
}

#[test]
fn a_job_runs_on_another_thread_and_place_footprints_moves_the_footprints_in_one_undo_step() {
    use super::pcb_autoplace::AutoplaceOutcome;
    use crate::kiid::Kiid;
    let text = format!("{}\n{}\n{}", outline(), part(MOVING, 1, (-20, -20), false), part(FIXED, 2, (45, 10), false));
    let mut engine = board("autoplace-job", &text);
    let before = (position(&engine, MOVING), position(&engine, FIXED));
    let ids = [Kiid::parse(MOVING).unwrap(), Kiid::parse(FIXED).unwrap()];
    let job = engine.autoplace_job(Some(&ids), false).unwrap();
    let outcome = std::thread::spawn(move || job.run(AutoplaceHooks::default())).join().unwrap().unwrap();
    let AutoplaceOutcome::Placed(placements) = outcome else { panic!("the job was not cancelled") };
    assert_eq!(placements.len(), 2);
    assert_eq!((position(&engine, MOVING), position(&engine, FIXED)), before, "the board is untouched while the job runs");
    let list: Vec<_> = placements.iter().map(|placement| json!({ "id": placement.footprint.to_string(), "at": [placement.position.x, placement.position.y] })).collect();
    engine.apply_batch(&[call("board.place_footprints", json!({ "placements": list }))]).unwrap();
    for placement in &placements {
        assert_eq!(position(&engine, &placement.footprint.to_string()), placement.position);
    }
    engine.undo().unwrap();
    assert_eq!((position(&engine, MOVING), position(&engine, FIXED)), before, "one undo takes both back");
}

#[test]
fn place_footprints_refuses_a_track_id_and_a_locked_footprint() {
    const TRACK: &str = "aaaaaaaa-5000-4000-8000-000000000001";
    const GONE: &str = "aaaaaaaa-5000-4000-8000-000000000099";
    let segment = format!("(segment (start 0 0) (end 10 0) (width 0.25) (layer \"F.Cu\") (net \"N\") (uuid \"{TRACK}\"))");
    let text = format!("{}\n{}\n{}\n{}", outline(), segment, part(MOVING, 1, (10, 10), false), part(LOCKED, 3, (20, 10), true));
    let mut engine = board("autoplace-place", &text);
    let place = |engine: &mut Engine, placements: serde_json::Value| autoplace(engine, "board.place_footprints", json!({ "placements": placements }));
    let refused =
        place(&mut engine, json!([{ "id": TRACK, "at": [5_000_000, 5_000_000] }])).expect_err("a track id is not a footprint");
    assert!(refused.contains(TRACK) && refused.contains("not a footprint"), "{refused}");
    let refused =
        place(&mut engine, json!([{ "id": LOCKED, "at": [5_000_000, 5_000_000] }])).expect_err("a locked footprint is refused");
    assert!(refused.contains("R3") && refused.contains("locked"), "{refused}");
    let refused = place(&mut engine, json!([{ "id": GONE, "at": [5_000_000, 5_000_000] }])).expect_err("an unknown id is refused");
    assert!(refused.contains(GONE) && refused.contains("not a footprint"), "{refused}");
    let refused = place(
        &mut engine,
        json!([{ "id": MOVING, "at": [5_000_000, 5_000_000] }, { "id": MOVING, "at": [6_000_000, 5_000_000] }]),
    )
    .expect_err("a footprint named twice is refused");
    assert!(refused.contains(MOVING) && refused.contains("more than once"), "{refused}");
    assert_eq!(position(&engine, MOVING), V2::new(10_000_000, 10_000_000), "nothing moved");
    assert_eq!(position(&engine, LOCKED), V2::new(20_000_000, 10_000_000), "nothing moved");
}

#[test]
fn place_footprints_refusal_names_the_id_field_and_an_example() {
    let text = format!("{}\n{}\n{}", outline(), part(MOVING, 1, (10, 10), false), part(FIXED, 2, (20, 10), false));
    let mut engine = board("autoplace-refusal", &text);
    let refused = engine.apply_batch(&[call("board.place_footprints", json!({ "placements": [{ "id": "R1", "at": [10_000_000, 10_000_000] }] }))]);
    let message = format!("{:?}", refused.expect_err("a reference is not a footprint id"));
    assert!(message.contains("<footprint id>") && message.contains("[x, y]"), "the refusal shows the shape of an entry: {message}");
    assert!(message.contains("U1") && message.contains("not an id"), "the refusal says a reference such as U1 is not an id: {message}");
}
