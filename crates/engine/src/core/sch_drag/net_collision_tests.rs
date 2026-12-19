use std::path::PathBuf;

use serde_json::{Value, json};

use super::super::Engine;

const STUB: &str = "3b4eed65-c7c5-4efe-babc-151ad52f99ad";

fn sallen_key(name: &str) -> Engine {
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/simulation/sallen_key/sallen_key.kicad_sch");
    let dir = crate::test_ref::scratch(&format!("net-collision-{name}"));
    let file = dir.join("sallen_key.kicad_sch");
    std::fs::copy(source, &file).unwrap();
    Engine::open(&file).unwrap()
}

fn collisions(engine: &Engine, dx: i64, dy: i64) -> Value {
    engine.query("schematic.drag_net_collision", &json!({ "ids": [STUB], "dx": dx, "dy": dy })).unwrap()
}

#[test]
fn a_stub_dragged_over_the_wires_of_another_net_marks_the_junctions_where_they_meet() {
    let engine = sallen_key("meets");
    let answer = collisions(&engine, 16_510_000, 0);
    let found: Vec<(&Value, f64)> = answer["collisions"].as_array().unwrap().iter().map(|c| (&c["at"], c["radius"].as_f64().unwrap())).collect();
    assert_eq!(found, vec![(&json!([168_910_000, 124_460_000]), 1_371_600.0), (&json!([168_910_000, 125_730_000]), 1_371_600.0)], "{answer}");
}

#[test]
fn the_pins_that_the_stub_left_are_marked_as_disconnected() {
    let engine = sallen_key("left");
    let answer = collisions(&engine, 16_510_000, 0);
    assert_eq!(
        answer["disconnections"],
        json!([
            { "a": [168_910_000, 124_460_000], "b": [152_400_000, 124_460_000], "radius": 152_400.0 },
            { "a": [168_910_000, 127_000_000], "b": [152_400_000, 127_000_000], "radius": 152_400.0 },
        ])
    );
}

#[test]
fn a_stub_dragged_through_free_space_marks_nothing() {
    let engine = sallen_key("free");
    let answer = collisions(&engine, 2_540_000, 0);
    assert_eq!(answer["collisions"], json!([]), "{answer}");
}
