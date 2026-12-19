use serde_json::{Value, json};

use super::Engine;
use super::pcb_tests::{board, call};

fn segment(id: u32, y: f64, layer: &str) -> String {
    format!("(segment (start 0 {y}) (end 10 {y}) (width 0.25) (layer \"{layer}\") (uuid \"eeeeeeee-0000-4000-8000-{id:012}\"))")
}

fn id(id: u32) -> String {
    format!("eeeeeeee-0000-4000-8000-{id:012}")
}

fn select(engine: &Engine, args: Value) -> Value {
    engine.query("board.select_point", &args).unwrap()
}

#[test]
fn a_click_prefers_the_active_layer() {
    let engine = board("point-layer", &[segment(1, 0.0, "F.Cu"), segment(2, 0.1, "B.Cu")].concat());
    let front = select(&engine, json!({ "point": [5_000_000, 0], "pixel": 10_000.0 }));
    assert_eq!(front["ids"], json!([id(1)]));
    let back = select(&engine, json!({ "point": [5_000_000, 0], "pixel": 10_000.0, "layer": "B.Cu" }));
    assert_eq!(back["ids"], json!([id(2)]));
}

#[test]
fn a_click_drops_the_sloppier_hit() {
    let engine = board("point-slop", &[segment(1, 0.0, "F.Cu"), segment(3, 0.2, "F.Cu")].concat());
    let hit = select(&engine, json!({ "point": [5_000_000, 130_000], "pixel": 1_000.0 }));
    assert_eq!(hit["ids"], json!([id(3)]));
}

#[test]
fn a_click_on_a_via_over_a_track_takes_the_via() {
    let via = "(via (at 5 0) (size 0.6) (drill 0.3) (layers \"F.Cu\" \"B.Cu\") (uuid \"eeeeeeee-0000-4000-8000-000000000009\"))";
    let engine = board("point-via", &[segment(1, 0.0, "F.Cu"), via.to_string()].concat());
    let hit = select(&engine, json!({ "point": [5_000_000, 0], "pixel": 10_000.0 }));
    assert_eq!(hit["ids"], json!([id(9)]));
    let miss = select(&engine, json!({ "point": [5_000_000, 3_000_000], "pixel": 10_000.0 }));
    assert_eq!(miss["ids"], json!([]));
}

#[test]
fn a_click_outside_the_entered_group_leaves_it() {
    let mut engine = board("point-group", &[segment(1, 0.0, "F.Cu"), segment(4, 1.0, "F.Cu"), segment(3, 5.0, "F.Cu")].concat());
    engine.apply_batch(&[call("board_item.group", json!({ "ids": [id(1), id(4)] }))]).unwrap();
    let group = engine.design().pcb().groups[0].uuid.to_string();
    let inside = select(&engine, json!({ "point": [5_000_000, 0], "pixel": 10_000.0, "entered_group": group }));
    assert_eq!((inside["ids"].clone(), inside["entered_group"].clone()), (json!([id(1)]), json!(group)));
    let outside = select(&engine, json!({ "point": [5_000_000, 5_000_000], "pixel": 10_000.0, "entered_group": group }));
    assert_eq!((outside["ids"].clone(), outside["entered_group"].clone()), (json!([id(3)]), Value::Null));
    let promoted = select(&engine, json!({ "point": [5_000_000, 0], "pixel": 10_000.0 }));
    assert_eq!(promoted["ids"], json!([group]));
}

#[test]
fn filter_selection_keeps_what_the_options_name_and_drops_pads_and_unnamed_kinds() {
    let via = "(via (at 5 0) (size 0.6) (drill 0.3) (layers \"F.Cu\" \"B.Cu\") (uuid \"eeeeeeee-0000-4000-8000-000000000009\"))";
    let outline = "(gr_line (start 0 0) (end 10 0) (layer \"Edge.Cuts\") (width 0.1) (uuid \"eeeeeeee-0000-4000-8000-000000000007\"))";
    let silk = "(gr_line (start 0 1) (end 10 1) (layer \"F.SilkS\") (width 0.1) (uuid \"eeeeeeee-0000-4000-8000-000000000008\"))";
    let engine = board("filter-selection", &[segment(1, 0.0, "F.Cu"), via.to_string(), outline.to_string(), silk.to_string()].concat());
    let all = json!([id(1), id(9), id(7), id(8)]);
    let kept = |options: Value| {
        let mut args = options;
        args["ids"] = all.clone();
        engine.query("board.filter_selection", &args).unwrap()["ids"].clone()
    };
    assert_eq!(kept(json!({})), json!([id(1), id(9), id(7), id(8)]), "every option is on by default");
    assert_eq!(kept(json!({ "tracks": false })), json!([id(9), id(7), id(8)]));
    assert_eq!(kept(json!({ "vias": false, "board_outline": false })), json!([id(1), id(8)]));
    assert_eq!(kept(json!({ "tech_layer_items": false })), json!([id(1), id(9), id(7)]), "the outline layer is its own option");
    assert_eq!(kept(json!({ "tracks": false, "vias": false, "tech_layer_items": false, "board_outline": false })), json!([]));
}

#[test]
fn a_hidden_layer_takes_its_items_out_of_the_click() {
    let engine = board("point-hidden", &[segment(1, 0.0, "F.Cu"), segment(2, 0.1, "B.Cu"), segment(3, 4.0, "F.Cu")].concat());
    let both = select(&engine, json!({ "point": [5_000_000, 50_000], "pixel": 10_000.0, "layer": "B.Cu" }));
    assert_eq!(both["ids"], json!([id(2)]), "the active layer comes first and wins");
    let hidden = select(&engine, json!({ "point": [5_000_000, 50_000], "pixel": 10_000.0, "layer": "B.Cu", "hidden_layers": ["B.Cu"] }));
    assert_eq!(hidden["ids"], json!([id(1)]), "with B.Cu hidden the click falls to F.Cu");
    let nothing = select(&engine, json!({ "point": [5_000_000, 4_000_000], "pixel": 10_000.0, "hidden_layers": ["F.Cu"] }));
    assert_eq!(nothing["ids"], json!([]));
    let refused = engine.query("board.select_point", &json!({ "point": [0, 0], "pixel": 10_000.0, "hidden_layers": ["Nope"] }));
    assert!(refused.is_err(), "a name that is no layer is refused");
}

#[test]
fn high_contrast_leaves_only_the_active_layer_to_the_click() {
    let engine = board("point-contrast", &[segment(1, 0.0, "F.Cu"), segment(2, 2.0, "B.Cu")].concat());
    let click = json!({ "point": [5_000_000, 2_000_000], "pixel": 10_000.0 });
    assert_eq!(select(&engine, click.clone())["ids"], json!([id(2)]), "the other layer is still selectable in normal mode");
    let contrast = select(&engine, json!({ "point": [5_000_000, 2_000_000], "pixel": 10_000.0, "high_contrast": true }));
    assert_eq!(contrast["ids"], json!([]), "F.Cu is active, the B.Cu track is in the background");
    let active = select(&engine, json!({ "point": [5_000_000, 2_000_000], "pixel": 10_000.0, "high_contrast": true, "layer": "B.Cu" }));
    assert_eq!(active["ids"], json!([id(2)]));
}

#[test]
#[ignore = "release: fills a pick cache over the pic_programmer corpus board; stale-cache guard, costly"]
fn a_pick_cache_carried_over_an_edit_of_one_footprint_equals_a_fresh_one() {
    use std::sync::Arc;

    use crate::geom::V2;
    use crate::pcb::item::Drawing;

    use super::PickGeometry;
    use super::pcb_item::move_footprint;

    let file = std::path::PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/pic_programmer/pic_programmer.kicad_pcb");
    let before = crate::pcb::parse_board(&std::fs::read_to_string(file).unwrap()).unwrap();
    let old = Arc::new(PickGeometry::new(&before));
    old.fill(&before, || true);
    old.warm(&before, &(0..before.footprints.len() as u32).map(crate::pcb::expr::item::ItemId::Footprint).collect::<Vec<_>>(), 2_000.0);
    let mut after = before.clone();
    let moved = (0..after.footprints.len()).max_by_key(|&f| after.footprints[f].pads.len()).unwrap();
    move_footprint(&mut after.footprints[moved], V2::new(1_270_000, -2_540_000));
    let text = after.drawings.iter().position(|drawing| matches!(drawing, Drawing::Text(_)));
    if let Some(Drawing::Text(text)) = text.map(|d| &mut after.drawings[d]) {
        text.base.pos = text.base.pos + V2::new(500_000, 0);
    }
    let carried = PickGeometry::carried(old, &before, &after);
    assert_eq!(carried.wrong_entries(&after), Vec::<String>::new(), "what the carry keeps is right for the new board");
    let fresh = PickGeometry::new(&after);
    for geometry in [&carried, &fresh] {
        geometry.fill(&after, || true);
        geometry.warm(&after, &(0..after.footprints.len() as u32).map(crate::pcb::expr::item::ItemId::Footprint).collect::<Vec<_>>(), 2_000.0);
    }
    assert_eq!(carried.differing_content(&fresh), Vec::<String>::new());
    assert_eq!(carried.wrong_entries(&after), Vec::<String>::new());
}

#[test]
#[ignore = "release: carries a pick cache over two corpus boards through many edits; costly, release-tier"]
fn a_pick_cache_carried_over_deletes_undos_and_moves_equals_a_fresh_one_after_each_edit() {
    use std::sync::Arc;

    use crate::geom::V2;
    use crate::pcb::board::Board;
    use crate::pcb::expr::item::ItemId;
    use crate::pcb::item::Drawing;

    use super::PickGeometry;
    use super::pcb_item::move_footprint;

    let filled = |geometry: &PickGeometry, board: &Board| {
        geometry.fill(board, || true);
        geometry.warm(board, &(0..board.footprints.len() as u32).map(ItemId::Footprint).collect::<Vec<_>>(), 2_000.0);
        let texts: Vec<ItemId> = (0..board.drawings.len() as u32).map(ItemId::Drawing).chain((0..board.zones.len() as u32).map(ItemId::Zone)).collect();
        geometry.warm(board, &texts, 2_000.0);
    };
    for name in ["pic_programmer", "video"] {
        let file = std::path::PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join(format!("kicad/demos/{name}/{name}.kicad_pcb"));
        let start = crate::pcb::parse_board(&std::fs::read_to_string(file).unwrap()).unwrap();
        let largest = (0..start.footprints.len()).max_by_key(|&f| start.footprints[f].pads.len()).unwrap();
        let other = (largest + 1) % start.footprints.len();
        let mut steps: Vec<(&str, Board)> = Vec::new();
        let mut board = start.clone();
        let deleted = board.footprints.remove(largest);
        steps.push(("delete of a footprint", board.clone()));
        board.footprints.insert(largest, deleted);
        steps.push(("undo of the delete", board.clone()));
        move_footprint(&mut board.footprints[other], V2::new(1_270_000, -2_540_000));
        steps.push(("move of another footprint", board.clone()));
        board.footprints.remove(0);
        steps.push(("delete of the first footprint", board.clone()));
        if let Some(text) = board.drawings.iter().position(|drawing| matches!(drawing, Drawing::Text(_))) {
            let removed = board.drawings.remove(text);
            steps.push(("delete of a text", board.clone()));
            board.drawings.insert(text, removed);
            steps.push(("undo of the text delete", board.clone()));
        }
        if !board.zones.is_empty() {
            let removed = board.zones.remove(0);
            steps.push(("delete of a zone", board.clone()));
            board.zones.push(removed);
            steps.push(("the zone added at the end", board.clone()));
        }
        let mut geometry = Arc::new(PickGeometry::new(&start));
        filled(&geometry, &start);
        let mut before = start;
        for (step, after) in steps {
            let carried = PickGeometry::carried(geometry, &before, &after);
            let footprints: Vec<ItemId> = (0..after.footprints.len() as u32).map(ItemId::Footprint).collect();
            assert!(carried.cold(&after, &footprints, 2_000.0).len() <= 1, "{name}: {step} keeps the footprints that it does not change");
            assert_eq!(carried.wrong_entries(&after), Vec::<String>::new(), "{name}: {step}: what the carry keeps");
            let fresh = PickGeometry::new(&after);
            filled(&carried, &after);
            filled(&fresh, &after);
            assert_eq!(carried.differing_content(&fresh), Vec::<String>::new(), "{name}: {step}");
            assert_eq!(carried.wrong_entries(&after), Vec::<String>::new(), "{name}: {step}: after a fill");
            geometry = Arc::new(carried);
            before = after;
        }
    }
}
