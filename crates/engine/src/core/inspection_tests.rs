use std::fs;
use std::path::PathBuf;

use serde_json::{Value, json};

use super::*;
use crate::pcb::track::BoardTrack;

fn open(name: &str) -> (Engine, PathBuf) {
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/pic_programmer");
    let dir = crate::test_ref::scratch(&format!("inspect-{name}"));
    crate::test_ref::copy_dir(&source, &dir);
    (Engine::open(&dir.join("pic_programmer.kicad_pro")).unwrap(), dir)
}

fn lines(pages: &Value, title: &str) -> Vec<String> {
    let page = pages["pages"].as_array().unwrap().iter().find(|page| page["title"] == title).unwrap_or_else(|| panic!("no page {title} in {pages}"));
    page["lines"].as_array().unwrap().iter().map(|line| line.as_str().unwrap().to_owned()).collect()
}

fn tracks_of(engine: &Engine) -> Vec<(String, i32, i32)> {
    engine
        .design()
        .pcb()
        .tracks
        .iter()
        .filter_map(|track| if let BoardTrack::Track(track) = track { Some((track.uuid.to_string(), track.net, track.layer.0 as i32)) } else { None })
        .collect()
}

#[test]
fn the_constraints_of_a_track_resolve_through_the_rules_that_apply() {
    let (engine, dir) = open("constraints");
    let (track, _, _) = tracks_of(&engine)[0].clone();
    let reply = engine.query("board.inspect_constraints", &json!({ "item": track })).unwrap();
    let titles: Vec<&str> = reply["pages"].as_array().unwrap().iter().map(|page| page["title"].as_str().unwrap()).collect();
    assert_eq!(titles, ["Track Width", "Solder Mask", "Keepouts", "Assertions"]);
    let width = lines(&reply, "Track Width");
    assert_eq!(width[0], "<h7>Track width resolution for:</h7>");
    assert!(width[1].contains("[netclass POWER]"), "{width:?}");
    assert!(width.contains(&"Checking board setup constraints track width: min 0.2500 mm.".to_owned()), "{width:?}");
    assert!(width.contains(&"Unconditional constraint applied.".to_owned()), "{width:?}");
    assert_eq!(width.last().unwrap(), "Resolved width constraints: min 0.25 mm; opt 0.8 mm; max <i>undefined</i>.");
    assert_eq!(lines(&reply, "Keepouts").last().unwrap(), "Item allowed at current location.");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn the_clearance_between_tracks_of_two_nets_names_the_rule_that_wins() {
    let (engine, dir) = open("clearance");
    let (a, b) = rivals(&engine);
    let reply = engine.query("board.inspect_clearance", &json!({ "a": a, "b": b, "layer": "top_layer" })).unwrap();
    let pages = reply["pages"].as_array().unwrap();
    assert_eq!(pages.last().unwrap()["title"], "Physical Clearances");
    let first = pages[0]["lines"].as_array().unwrap();
    assert_eq!(first[0], "<h7>Clearance resolution for:</h7>");
    let text: Vec<&str> = first.iter().map(|line| line.as_str().unwrap()).collect();
    assert!(text.iter().any(|line| line.starts_with("Checking netclass ") && line.contains(" clearance: ")), "{text:?}");
    assert!(text.iter().any(|line| line.starts_with("Board minimum clearance: ")), "{text:?}");
    assert!(text.last().unwrap().starts_with("Resolved min clearance: "), "{text:?}");
    let same = engine.query("board.inspect_clearance", &json!({ "a": a, "b": a })).unwrap_err();
    assert!(format!("{same:?}").contains("two different items"), "{same:?}");
    let _ = fs::remove_dir_all(dir);
}

#[test]
fn a_clearance_violation_has_a_resolution_report_and_other_codes_have_none() {
    let (engine, dir) = open("violation");
    let (a, b) = rivals(&engine);
    let items = json!([a, b]);
    let reply = engine.query("board.inspect_violation", &json!({ "code": "clearance", "items": items })).unwrap();
    let page = &reply["pages"][0]["lines"];
    assert_eq!(page[0], "<h7>Clearance resolution for:</h7>");
    assert_eq!(reply["pages"][0]["title"], "Clearance");
    let text: Vec<&str> = page.as_array().unwrap().iter().map(|line| line.as_str().unwrap()).collect();
    assert!(text.contains(&"<h7>Physical clearance resolution for:</h7>"), "{text:?}");
    let none = engine.query("board.inspect_violation", &json!({ "code": "lib_footprint_mismatch", "items": items }));
    assert!(none.is_err(), "{none:?}");
    let unknown = engine.query("board.inspect_violation", &json!({ "code": "nonsense", "items": items }));
    assert!(unknown.is_err());
    let _ = fs::remove_dir_all(dir);
}

fn rivals(engine: &Engine) -> (String, String) {
    let tracks = tracks_of(engine);
    tracks
        .iter()
        .find_map(|(a, net, layer)| tracks.iter().find(|(_, other, same)| other != net && same == layer).map(|(b, _, _)| (a.clone(), b.clone())))
        .expect("two tracks of different nets on one layer")
}


