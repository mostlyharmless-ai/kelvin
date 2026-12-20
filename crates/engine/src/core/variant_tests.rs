use std::path::PathBuf;

use serde_json::{Value, json};

use crate::sch::screen::SchItem;

use super::*;

fn open(name: &str) -> (Engine, PathBuf) {
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/pcbnew/variant_test");
    let dir = crate::test_ref::scratch(&format!("variants-{name}"));
    for entry in std::fs::read_dir(&source).unwrap().flatten() {
        std::fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
    }
    (Engine::open(&dir.join("variant_test.kicad_pro")).unwrap(), dir)
}

fn call(command: &str, args: Value) -> Call {
    Call { command: command.to_string(), args }
}

fn apply(engine: &mut Engine, command: &str, args: Value) {
    engine.apply_batch(&[call(command, args)]).unwrap_or_else(|error| panic!("{command}: {error:?}"));
}

fn symbol_id(engine: &Engine, reference: &str) -> String {
    let schematic = engine.design().schematic();
    let symbol = schematic.screens[0]
        .screen
        .items
        .iter()
        .find_map(|item| match item {
            SchItem::Symbol(symbol) if symbol.instances.iter().any(|i| i.reference == reference) => Some(symbol),
            _ => None,
        })
        .unwrap();
    symbol.uuid.to_string()
}

fn item(engine: &Engine, id: &str, variant: &str) -> Value {
    engine.query("variant.item", &json!({ "id": id, "variant": variant })).unwrap()
}

fn field(value: &Value, name: &str) -> String {
    value["fields"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap()["text"].as_str().unwrap().to_string()
}

fn texts(engine: &Engine) -> Vec<String> {
    engine.design().documents().into_iter().map(|doc| engine.design().render(doc)).collect()
}

#[test]
fn schematic_variants_follow_kicad_and_undo_restores_everything() {
    let (mut engine, dir) = open("sch");
    let before = texts(&engine);
    let listed = engine.query("variants", &json!({})).unwrap();
    assert_eq!(listed["schematic"]["names"], json!(["Variant A"]));
    assert_eq!(listed["schematic"]["current"], json!(""));
    let r1 = symbol_id(&engine, "R1");

    for (name, reason) in [("variant a", "exists"), (" < Default > ", "reserved"), ("  ", "empty")] {
        let refused = engine.apply_batch(&[call("variant.add", json!({ "editor": "schematic", "name": name }))]);
        assert!(refused.is_err(), "{reason}");
    }

    apply(&mut engine, "variant.add", json!({ "editor": "schematic", "name": " B ", "description": "second " }));
    let listed = engine.query("variants", &json!({})).unwrap();
    assert_eq!(listed["schematic"]["names"], json!(["B", "Variant A"]));
    assert_eq!(listed["schematic"]["current"], json!("B"));
    assert_eq!(listed["schematic"]["descriptions"]["B"], json!("second"));
    apply(&mut engine, "variant.set_description", json!({ "editor": "schematic", "name": "B", "description": " " }));
    assert_eq!(engine.query("variants", &json!({})).unwrap()["schematic"]["descriptions"]["B"], json!(""));
    apply(&mut engine, "variant.set_description", json!({ "editor": "schematic", "name": "B", "description": "second " }));

    apply(&mut engine, "variant.set_attribute", json!({ "id": r1, "variant": "B", "attribute": "dnp", "value": true }));
    apply(&mut engine, "variant.set_field", json!({ "id": r1, "variant": "B", "field": "Value", "text": "10k" }));
    let shown = item(&engine, &r1, "B");
    assert_eq!(shown["attributes"]["dnp"], json!(true));
    assert_eq!(field(&shown, "Value"), "10k");
    let base = item(&engine, &r1, "");
    assert_eq!(base["attributes"]["dnp"], json!(false));
    assert_ne!(field(&base, "Value"), "10k");

    apply(&mut engine, "variant.set_field", json!({ "id": r1, "variant": "B", "field": "Value", "text": field(&base, "Value") }));
    assert_eq!(field(&item(&engine, &r1, "B"), "Value"), field(&base, "Value"));

    apply(&mut engine, "variant.copy", json!({ "editor": "schematic", "name": "B", "new_name": "C" }));
    assert_eq!(item(&engine, &r1, "C")["attributes"]["dnp"], json!(true));
    apply(&mut engine, "variant.rename", json!({ "editor": "schematic", "name": "C", "new_name": "D" }));
    assert_eq!(item(&engine, &r1, "D")["attributes"]["dnp"], json!(true));
    assert!(engine.query("variant.item", &json!({ "id": r1, "variant": "C" })).is_err());

    let datasheet_in_a = field(&item(&engine, &r1, "Variant A"), "Datasheet");
    apply(&mut engine, "variant.delete", json!({ "editor": "schematic", "name": "Variant A" }));
    let listed = engine.query("variants", &json!({})).unwrap();
    assert_eq!(listed["schematic"]["names"], json!(["B", "D"]));
    assert!(!texts(&engine)[0].contains("Variant A"));

    while engine.undo().is_some() {}
    assert_eq!(texts(&engine), before);
    assert_eq!(field(&item(&engine, &r1, "Variant A"), "Datasheet"), datasheet_in_a);
    assert_eq!(engine.query("variants", &json!({})).unwrap()["schematic"]["names"], json!(["Variant A"]));

    while engine.redo().is_some() {}
    let written = engine.save().unwrap();
    assert!(written.iter().any(|path| path.extension().is_some_and(|e| e == "kicad_pro")));
    let reopened = Engine::open(&dir.join("variant_test.kicad_pro")).unwrap();
    let listed = reopened.query("variants", &json!({})).unwrap();
    assert_eq!(listed["schematic"]["names"], json!(["B", "D"]));
    assert_eq!(listed["schematic"]["descriptions"]["B"], json!("second"));
    assert_eq!(item(&reopened, &r1, "D")["attributes"]["dnp"], json!(true));
}

#[test]
fn board_variants_follow_kicad() {
    let (mut engine, dir) = open("pcb");
    let board = engine.design().pcb();
    let names: Vec<String> = board.variants.iter().map(|v| v.name.clone()).collect();
    let fp = board.footprints[0].uuid.to_string();
    let first = names.first().cloned().expect("the corpus board holds a variant");

    assert!(engine.apply_batch(&[call("variant.add", json!({ "editor": "board", "name": first.to_uppercase() }))]).is_err());
    apply(&mut engine, "variant.add", json!({ "editor": "board", "name": "X", "description": "x board" }));
    assert_eq!(engine.design().pcb().current_variant, "X");
    apply(&mut engine, "variant.set_attribute", json!({ "id": fp, "variant": "x", "attribute": "dnp", "value": true }));
    apply(&mut engine, "variant.set_field", json!({ "id": fp, "variant": "X", "field": "Value", "text": "X-value" }));
    let shown = item(&engine, &fp, "X");
    assert_eq!(shown["attributes"]["dnp"], json!(true));
    assert_eq!(field(&shown, "Value"), "X-value");
    assert!(engine.apply_batch(&[call("variant.set_attribute", json!({ "id": fp, "variant": "X", "attribute": "exclude_from_sim", "value": true }))]).is_err());

    apply(&mut engine, "variant.copy", json!({ "editor": "board", "name": "X", "new_name": "Y" }));
    apply(&mut engine, "variant.rename", json!({ "editor": "board", "name": first, "new_name": "Renamed" }));
    apply(&mut engine, "variant.delete", json!({ "editor": "board", "name": "X" }));
    let listed = engine.query("variants", &json!({})).unwrap();
    let mut expected: Vec<String> = names.iter().map(|n| if *n == first { "Renamed".to_string() } else { n.clone() }).collect();
    expected.push("Y".to_string());
    assert_eq!(listed["board"]["names"], json!(expected));
    assert_eq!(listed["board"]["descriptions"]["Y"], json!("x board"));
    assert_eq!(listed["board"]["current"], json!(""));

    engine.save().unwrap();
    let reopened = Engine::open(&dir.join("variant_test.kicad_pro")).unwrap();
    assert_eq!(field(&item(&reopened, &fp, "Y"), "Value"), "X-value");
    assert_eq!(item(&reopened, &fp, "Y")["attributes"]["dnp"], json!(true));
}

#[test]
fn the_board_footprint_dialog_command_writes_dnp_and_the_exclusions_to_the_current_variant_and_keeps_the_base_flags() {
    let (mut engine, _dir) = open("fp-dialog");
    let fp = engine.design().pcb().footprints[0].uuid.to_string();
    let flags = |engine: &Engine, variant: &str| {
        let footprint = &engine.design().pcb().footprints[0];
        (footprint.dnp_for_variant(variant), footprint.excluded_from_bom_for_variant(variant), footprint.excluded_from_pos_files_for_variant(variant))
    };
    let base = flags(&engine, "");
    apply(&mut engine, "variant.add", json!({ "editor": "board", "name": "Fresh" }));
    assert_eq!(engine.design().pcb().current_variant, "Fresh");
    apply(&mut engine, "board.set_footprint_properties", json!({ "selection": [fp], "dnp": !base.0, "exclude_from_bom": !base.1, "exclude_from_position_files": !base.2 }));
    assert_eq!(flags(&engine, "Fresh"), (!base.0, !base.1, !base.2), "the current variant holds the values of the dialog");
    assert_eq!(flags(&engine, ""), base, "the base flags stay as they were");
    apply(&mut engine, "variant.set_current", json!({ "editor": "board", "name": "" }));
    apply(&mut engine, "board.set_footprint_properties", json!({ "selection": [fp], "dnp": !base.0 }));
    assert_eq!((flags(&engine, "").0, flags(&engine, "Fresh").0), (!base.0, !base.0), "without a current variant the base flags change and the variant keeps its own");
}

#[test]
fn attribute_toggles_change_the_current_variant() {
    let (mut engine, _dir) = open("toggle");
    let r1 = symbol_id(&engine, "R1");
    let dnp = |engine: &Engine, variant: &str| item(engine, &r1, variant)["attributes"]["dnp"].as_bool().unwrap();
    let (base, in_a) = (dnp(&engine, ""), dnp(&engine, "Variant A"));

    apply(&mut engine, "variant.set_current", json!({ "editor": "schematic", "name": "Variant A" }));
    apply(&mut engine, "item.set_attribute", json!({ "ids": [r1], "attribute": "dnp" }));
    assert_eq!((dnp(&engine, ""), dnp(&engine, "Variant A")), (base, !in_a));

    apply(&mut engine, "variant.set_current", json!({ "editor": "schematic", "name": "" }));
    apply(&mut engine, "item.set_attribute", json!({ "ids": [r1], "attribute": "dnp" }));
    assert_eq!((dnp(&engine, ""), dnp(&engine, "Variant A")), (!base, !in_a));
}

#[test]
fn the_symbol_fields_table_edits_a_variant_of_each_symbol_and_leaves_the_symbol_alone() {
    let (mut engine, _) = open("fields-table");
    let row = |engine: &Engine, variant: &str| {
        let args = if variant.is_empty() { json!({}) } else { json!({ "variant": variant }) };
        let table = engine.query("symbol.fields", &args).unwrap();
        table["rows"].as_array().unwrap().iter().find(|row| row["reference"] == "R1").cloned().unwrap()
    };
    let before = row(&engine, "");
    let value = before["fields"]["Value"].as_str().unwrap().to_string();
    assert_ne!(value, "47k");
    apply(
        &mut engine,
        "symbol.set_fields",
        json!({ "variant": "Variant A", "edits": [
            { "reference": "R1", "field": "Value", "value": "47k" },
            { "reference": "R1", "field": "${EXCLUDE_FROM_BOM}", "value": "1" },
            { "reference": "R1", "field": "${EXCLUDE_FROM_BOARD}", "value": "1" },
        ] }),
    );
    let base = row(&engine, "");
    assert_eq!(base["fields"]["Value"], value.as_str(), "the symbol keeps its own value");
    assert_eq!(base["exclude_from_bom"], before["exclude_from_bom"]);
    assert_eq!(base["exclude_from_board"], true, "the board exclusion has no variant form and lands on the symbol");
    let in_a = row(&engine, "Variant A");
    assert_eq!(in_a["fields"]["Value"], "47k");
    assert_eq!(in_a["exclude_from_bom"], true);
    let refused = engine.apply_batch(&[call("symbol.set_fields", json!({ "variant": "Nope", "edits": [{ "reference": "R1", "field": "Value", "value": "1" }] }))]);
    assert!(refused.is_err());
    engine.undo().unwrap();
    assert_eq!(row(&engine, "Variant A")["fields"]["Value"], value.as_str());
}
