use std::collections::BTreeMap;
use std::path::PathBuf;

use serde_json::{Value, json};

use crate::geom::V2;
use crate::kiid::Kiid;
use crate::sch::annotate::symbol_ref;
use crate::sch::common::KiidPath;
use crate::sch::screen::SchItem;

use super::{Call, Engine};

const FONT: &str = "(effects (font (size 1.27 1.27)))";
const ROOT: &str = "eeeeeeee-0000-4000-8000-0000000000ff";
const R1: &str = "eeeeeeee-0000-4000-8000-000000000001";
const PIN_1: &str = "eeeeeeee-0000-4000-8000-000000000011";
const PIN_2: &str = "eeeeeeee-0000-4000-8000-000000000012";

fn pin(number: &str, y: f64, angle: i32) -> String {
    format!("(pin passive line (at 0 {y} {angle}) (length 1.27) (name \"~\" {FONT}) (number \"{number}\" {FONT}))")
}

fn resistor_schematic(name: &str) -> Engine {
    let lib = format!(
        "(symbol \"Lib:R\" (exclude_from_sim no) (in_bom yes) (on_board yes) \
         (property \"Reference\" \"R\" (at 2.032 0 90) {FONT}) (property \"Value\" \"R\" (at 0 0 90) {FONT}) \
         (symbol \"R_1_1\" (rectangle (start -1.016 -2.54) (end 1.016 2.54) (stroke (width 0.254) (type default)) \
         (fill (type none))) {} {}))",
        pin("1", 3.81, 270),
        pin("2", -3.81, 90)
    );
    let symbol = format!(
        "(symbol (lib_id \"Lib:R\") (at 50.8 50.8 0) (unit 1) (exclude_from_sim no) (in_bom yes) (on_board yes) \
         (dnp no) (uuid \"{R1}\") (property \"Reference\" \"R1\" (at 50.8 50.8 0) {FONT}) \
         (property \"Value\" \"10k\" (at 50.8 50.8 0) {FONT}) (pin \"1\" (uuid \"{PIN_1}\")) (pin \"2\" (uuid \"{PIN_2}\")) \
         (instances (project \"t\" (path \"/{ROOT}\" (reference \"R1\") (unit 1)))))"
    );
    let dir = crate::test_ref::scratch(&format!("clipboard-{name}"));
    let file = dir.join("t.kicad_sch");
    std::fs::write(
        &file,
        format!(
            "(kicad_sch (version 20260306) (generator \"eeschema\") (generator_version \"10.0\") (uuid \"{ROOT}\") \
             (paper \"A4\") (lib_symbols {lib}) {symbol} (embedded_fonts no))\n"
        ),
    )
    .unwrap();
    Engine::open(&file).unwrap()
}

fn corpus_project(name: &str, project: &str) -> Engine {
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/eeschema").join(project);
    let dir = crate::test_ref::scratch(&format!("clipboard-{name}"));
    for entry in std::fs::read_dir(&source).unwrap().flatten() {
        std::fs::copy(entry.path(), dir.join(entry.file_name())).unwrap();
    }
    Engine::open(&dir.join(format!("{project}.kicad_pro"))).unwrap()
}

fn apply(engine: &mut Engine, command: &str, args: Value) {
    engine.apply_batch(&[Call { command: command.to_string(), args }]).unwrap_or_else(|error| panic!("{command}: {error:?}"));
}

fn copy(engine: &Engine, ids: &[&str]) -> String {
    let copied = engine.query("clipboard.copy", &json!({ "ids": ids })).unwrap();
    copied["text"].as_str().unwrap().to_string()
}

fn items(engine: &Engine) -> Vec<SchItem> {
    let design = engine.design();
    design.screen(design.documents()[0]).items.clone()
}

fn symbols(engine: &Engine) -> Vec<(V2, String)> {
    let root = KiidPath(vec![Kiid::parse(ROOT).unwrap()]);
    let mut found: Vec<(V2, String)> = items(engine)
        .into_iter()
        .filter_map(|item| match item {
            SchItem::Symbol(symbol) => Some((symbol.position, symbol_ref(&symbol, &root))),
            _ => None,
        })
        .collect();
    found.sort_by_key(|(at, _)| (at.x, at.y));
    found
}

fn paste(engine: &mut Engine, text: &str, mode: Option<&str>) {
    let document = engine.design().name(engine.design().documents()[0]);
    apply(engine, "clipboard.paste", json!({ "document": document, "text": text, "mode": mode, "at": [101_600_000, 50_800_000] }));
}

#[test]
fn a_copy_writes_the_instances_relative_to_the_current_sheet() {
    let engine = resistor_schematic("copy");
    let text = copy(&engine, &[R1]);
    assert!(text.contains("(lib_symbols"), "{text}");
    assert!(text.contains("(path \"\""), "{text}");
    assert!(text.contains("(reference \"R1\")"), "{text}");
    assert!(!text.contains("(kicad_sch"), "{text}");
}

#[test]
fn a_plain_paste_annotates_the_copy_with_a_free_reference_at_the_anchor() {
    let mut engine = resistor_schematic("unique");
    let text = copy(&engine, &[R1]);
    paste(&mut engine, &text, None);
    assert_eq!(symbols(&engine), [(V2::new(508_000, 508_000), "R1".to_string()), (V2::new(1_016_000, 508_000), "R2".to_string())]);
}

#[test]
fn paste_special_keeps_or_removes_the_references() {
    let mut engine = resistor_schematic("keep");
    let text = copy(&engine, &[R1]);
    paste(&mut engine, &text, Some("keep"));
    assert_eq!(symbols(&engine)[1].1, "R1");

    let mut engine = resistor_schematic("remove");
    let text = copy(&engine, &[R1]);
    paste(&mut engine, &text, Some("remove"));
    assert_eq!(symbols(&engine)[1].1, "R?");
}

#[test]
fn text_that_is_not_schematic_items_becomes_a_text() {
    let mut engine = resistor_schematic("text");
    let document = engine.design().name(engine.design().documents()[0]);
    apply(&mut engine, "clipboard.paste", json!({ "document": document, "text": "Hello (world" }));
    let texts: Vec<(V2, String)> = items(&engine)
        .into_iter()
        .filter_map(|item| match item {
            SchItem::Text(text) => Some((text.text.pos, text.text.text)),
            _ => None,
        })
        .collect();
    assert_eq!(texts, [(V2::ZERO, "Hello (world".to_string())]);
}

#[test]
fn a_duplicate_lands_its_nearest_connection_point_on_the_pointer() {
    let mut engine = resistor_schematic("duplicate");
    apply(&mut engine, "item.duplicate", json!({ "ids": [R1], "at": [101_600_000, 88_900_000] }));
    let found = symbols(&engine);
    assert_eq!(found[1], (V2::new(1_016_000, 850_900), "R2".to_string()));
}

fn references(engine: &Engine, path: &KiidPath) -> BTreeMap<Kiid, String> {
    let schematic = engine.design().schematic();
    let found = schematic.hierarchy.iter().find(|candidate| candidate.path == *path).expect("the path is in the hierarchy");
    schematic.screens[found.screen]
        .screen
        .items
        .iter()
        .filter_map(|item| match item {
            SchItem::Symbol(symbol) => Some((symbol.uuid, symbol_ref(symbol, path))),
            _ => None,
        })
        .filter(|(_, reference)| !reference.starts_with('#'))
        .collect()
}

#[test]
fn duplicating_a_shared_sheet_keeps_the_first_sheet_and_annotates_the_copy() {
    let mut engine = corpus_project("issue20173", "issue20173");
    let schematic = engine.design().schematic();
    let ch1 = schematic.hierarchy.iter().find(|path| path.path.0.len() > 1).expect("a sub-sheet").clone();
    let before = references(&engine, &ch1.path);
    let sheet = *ch1.path.0.last().unwrap();
    apply(&mut engine, "item.duplicate", json!({ "ids": [sheet.to_string()], "at": [254_000_000, 0] }));
    let schematic = engine.design().schematic();
    let ch2 = schematic
        .hierarchy
        .iter()
        .find(|path| path.path.0.len() > 1 && path.screen == ch1.screen && path.path != ch1.path)
        .expect("the copy shares the screen")
        .clone();
    assert_eq!(references(&engine, &ch1.path), before);
    let copied = references(&engine, &ch2.path);
    assert_eq!(copied.len(), before.len());
    for (id, reference) in &copied {
        assert!(!reference.ends_with('?'), "{reference}");
        assert!(!before.values().any(|first| first == reference), "{reference} is used on both sheets");
        assert!(before.contains_key(id));
    }
    assert!(ch2.page_number.parse::<i32>().is_ok());
    assert_ne!(ch2.page_number, ch1.page_number);
}
