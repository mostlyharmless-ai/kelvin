use std::path::PathBuf;

use serde_json::json;

use crate::core::{Call, CommandError, DocId, Engine};
use crate::project::drawing_sheet::{DEFAULT_DRAWING_SHEET, DrawingSheet, DsItemKind};

fn call(command: &str, args: serde_json::Value) -> Call {
    Call { command: command.to_string(), args }
}

fn scratch(name: &str, text: &str) -> PathBuf {
    let dir = crate::test_ref::scratch(&format!("ds-core-{name}"));
    let path = dir.join("sheet.kicad_wks");
    std::fs::write(&path, text).unwrap();
    path
}

fn engine(name: &str) -> Engine {
    Engine::open(&scratch(name, DEFAULT_DRAWING_SHEET)).unwrap()
}

fn assert_near(found: (f64, f64), expected: (f64, f64)) {
    assert!((found.0 - expected.0).abs() < 0.01 && (found.1 - expected.1).abs() < 0.01, "{found:?} is not near {expected:?}");
}

fn rendered(engine: &Engine) -> String {
    engine.design().render(DocId::DrawingSheet)
}

fn apply(engine: &mut Engine, command: &str, args: serde_json::Value) {
    engine.apply_batch(&[call(command, args)]).unwrap_or_else(|error| panic!("{command}: {error}"));
}

fn error_of(engine: &mut Engine, command: &str, args: serde_json::Value) -> CommandError {
    engine.apply_batch(&[call(command, args)]).unwrap_err().error
}

#[test]
fn a_line_added_by_the_tool_ends_where_the_pointer_went_and_undo_removes_it() {
    let mut engine = engine("add");
    let before = rendered(&engine);
    let count = engine.design().drawing_sheet_doc().state.sheet.items.len();
    apply(&mut engine, "ds_item.add", json!({ "kind": "line", "x": 50.0, "y": 60.0, "end_x": 80.0, "end_y": 60.0 }));
    let state = &engine.design().drawing_sheet_doc().state;
    let item = &state.sheet.items[count];
    assert!(matches!(item.kind, DsItemKind::Segment));
    assert_near((item.pos.pos.x, item.pos.pos.y), (297.0 - 10.0 - 50.0, 210.0 - 10.0 - 60.0));
    assert_near((item.end.pos.x, item.end.pos.y), (297.0 - 10.0 - 80.0, 210.0 - 10.0 - 60.0));
    engine.undo().unwrap();
    assert_eq!(rendered(&engine), before);
    engine.redo().unwrap();
    assert_eq!(engine.design().drawing_sheet_doc().state.sheet.items.len(), count + 1);
}

#[test]
fn a_move_by_zero_and_a_set_to_the_same_value_record_nothing() {
    let mut engine = engine("noop");
    apply(&mut engine, "ds_item.move", json!({ "indexes": [3], "dx": 0, "dy": 0 }));
    let info = engine_info(&engine, 3);
    apply(&mut engine, "ds_item.set", json!({ "index": 3, "property": "info", "value": info }));
    assert!(!engine.can_undo());
    assert!(engine.modified().is_empty());
}

fn engine_info(engine: &Engine, index: usize) -> String {
    engine.design().drawing_sheet_doc().state.sheet.items[index].info.clone()
}

#[test]
fn a_move_keeps_each_anchor() {
    let mut engine = engine("move");
    let before = engine.design().drawing_sheet_doc().state.sheet.items[0].clone();
    apply(&mut engine, "ds_item.move", json!({ "indexes": [0], "dx": 3.0, "dy": -2.0 }));
    let after = &engine.design().drawing_sheet_doc().state.sheet.items[0];
    assert_eq!(after.pos.anchor, before.pos.anchor);
    assert_near((after.pos.pos.x, after.pos.pos.y), (before.pos.pos.x - 3.0, before.pos.pos.y + 2.0));
}

#[test]
fn a_property_that_is_out_of_range_says_so_as_the_panel_does() {
    let mut engine = engine("range");
    let error = error_of(&mut engine, "ds_item.set", json!({ "index": 3, "property": "line_width", "value": 11.0 }));
    assert_eq!(error.to_string(), "The property 'Line width': Line width must be less than 10 mm.");
    let error = error_of(&mut engine, "ds_settings.set", json!({ "property": "default_text_width", "value": 0.0 }));
    assert!(error.to_string().contains("Text width must be at least 0.01 mm."), "{error}");
    let error = error_of(&mut engine, "ds_item.set", json!({ "index": 2, "property": "end_x", "value": "x" }));
    assert!(matches!(error, CommandError::PropertyOutOfRange { .. }));
}

#[test]
fn lengths_are_whole_micrometres() {
    let mut engine = engine("quantize");
    apply(&mut engine, "ds_item.set", json!({ "index": 3, "property": "x", "value": 12.3456 }));
    assert_eq!(engine.design().drawing_sheet_doc().state.sheet.items[3].pos.pos.x, 12.346);
}

#[test]
fn deleting_items_keeps_the_others_in_order() {
    let mut engine = engine("delete");
    let names: Vec<String> = engine.design().drawing_sheet_doc().state.sheet.items.iter().map(|item| item.info.clone()).collect();
    apply(&mut engine, "ds_item.delete", json!({ "indexes": [0, 2] }));
    let left: Vec<String> = engine.design().drawing_sheet_doc().state.sheet.items.iter().map(|item| item.info.clone()).collect();
    let expected: Vec<String> = names.iter().enumerate().filter(|(index, _)| ![0, 2].contains(index)).map(|(_, name)| name.clone()).collect();
    assert_eq!(left, expected);
}

#[test]
fn the_preview_data_changes_the_page_and_not_the_file() {
    let mut engine = engine("preview");
    let before = rendered(&engine);
    apply(&mut engine, "ds_preview.set", json!({ "page": "A3", "title": "T", "comments": { "2": "second" } }));
    let state = &engine.design().drawing_sheet_doc().state;
    assert_eq!((state.page.type_as_string(), state.title_block.title.as_str(), state.title_block.comments[1].as_str()), ("A3", "T", "second"));
    assert_eq!(rendered(&engine), before);
}


fn corpus(relative: &str) -> String {
    std::fs::read_to_string(crate::test_ref::reference(&format!("kicad/{relative}"))).expect("the sheet is read")
}

#[test]
fn every_corpus_sheet_opens_and_a_no_change_edit_writes_what_the_writer_writes() {
    let files = [
        "demos/interf_u/pagelayout_logo.kicad_wks",
        "demos/vme-wren/cern-ohl-left.kicad_wks",
        "qa/data/cli/basic_test/custom_ds.kicad_wks",
        "qa/data/eeschema/netlists/issue24220/cartiglio_IPSES.kicad_wks",
    ];
    for relative in files {
        let text = corpus(relative);
        let mut engine = Engine::open(&scratch("corpus", &text)).unwrap();
        let expected = DrawingSheet::parse(&text).unwrap().write();
        let margin = engine.design().drawing_sheet_doc().state.sheet.left_margin;
        apply(&mut engine, "ds_settings.set", json!({ "property": "left_margin", "value": margin }));
        assert!(engine.save().unwrap().is_empty(), "{relative}");
        assert_eq!(rendered(&engine), expected, "{relative}");
    }
}

fn template_sheets() -> Vec<String> {
    let Some(Ok(entries)) = crate::project::env_vars::stock_data_dir().map(|stock| std::fs::read_dir(stock.join("template"))) else { return Vec::new() };
    let mut sheets: Vec<String> = entries.flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|extension| extension == "kicad_wks")).filter_map(|path| std::fs::read_to_string(path).ok()).collect();
    sheets.sort();
    sheets
}

#[test]
fn every_scripted_change_of_every_sheet_writes_a_stable_file_and_undo_gives_back_the_bytes() {
    let mut sheets: Vec<String> = [
        "demos/interf_u/pagelayout_logo.kicad_wks",
        "demos/vme-wren/cern-ohl-left.kicad_wks",
        "qa/data/cli/basic_test/custom_ds.kicad_wks",
        "qa/data/eeschema/netlists/issue24220/cartiglio_IPSES.kicad_wks",
    ]
    .iter()
    .map(|relative| corpus(relative))
    .collect();
    sheets.extend(template_sheets());
    sheets.push(DEFAULT_DRAWING_SHEET.to_string());
    let script = [
        ("ds_item.add", json!({ "kind": "line", "x": 40.0, "y": 50.0, "end_x": 90.0, "end_y": 50.0 })),
        ("ds_item.add", json!({ "kind": "rectangle", "x": 20.0, "y": 20.0, "end_x": 60.0, "end_y": 40.0 })),
        ("ds_item.add", json!({ "kind": "text", "x": 30.0, "y": 30.0, "text": "scripted" })),
        ("ds_item.move", json!({ "indexes": [0], "dx": 1.5, "dy": -2.0 })),
        ("ds_item.set", json!({ "index": 0, "property": "info", "value": "scripted comment" })),
        ("ds_item.set", json!({ "index": 0, "property": "page_option", "value": "First page only" })),
        ("ds_item.set_point", json!({ "index": 0, "point": "start", "x": 12.0, "y": 13.0 })),
        ("ds_settings.set", json!({ "property": "left_margin", "value": 12.0 })),
        ("ds_settings.set", json!({ "property": "default_text_width", "value": 2.0 })),
        ("ds_settings.reset", json!({})),
        ("ds_item.delete", json!({ "indexes": [0] })),
    ];
    assert!(sheets.len() >= 5, "{} sheets", sheets.len());
    for (number, text) in sheets.iter().enumerate() {
        let mut engine = Engine::open(&scratch("script", text)).unwrap();
        for (command, args) in &script {
            let before = rendered(&engine);
            let Ok(_) = engine.apply_batch(&[call(command, args.clone())]) else { continue };
            let after = rendered(&engine);
            let reparsed = DrawingSheet::parse(&after).unwrap_or_else(|error| panic!("sheet {number} {command}: {error}")).write();
            assert_eq!(reparsed, after, "sheet {number} {command}: the written file is not a fixed point of the reader and the writer");
            if after != before {
                engine.undo().unwrap();
                assert_eq!(rendered(&engine), before, "sheet {number} {command}: undo");
                engine.redo().unwrap();
            }
        }
    }
}

#[test]
fn appending_a_file_adds_its_items_and_undo_removes_them() {
    let mut engine = engine("append");
    let before = rendered(&engine);
    let count = engine.design().drawing_sheet_doc().state.sheet.items.len();
    let source = scratch("append-source", DEFAULT_DRAWING_SHEET);
    apply(&mut engine, "ds_sheet.append", json!({ "file": source.to_string_lossy() }));
    assert_eq!(engine.design().drawing_sheet_doc().state.sheet.items.len(), count * 2);
    engine.undo().unwrap();
    assert_eq!(rendered(&engine), before);
    assert!(matches!(error_of(&mut engine, "ds_sheet.append", json!({ "file": "D:/kelvin/tmp/no-such-sheet.kicad_wks" })), CommandError::Argument { .. }));
}

#[test]
fn the_edit_mode_keeps_the_tokens_of_a_text() {
    use crate::drawing_sheet::{DrawItem, SheetContext, build_draw_items};
    let state = crate::core::design::DsState::new(DrawingSheet::parse(DEFAULT_DRAWING_SHEET).unwrap());
    let mut context = SheetContext::schematic();
    let texts = |context: &SheetContext| -> Vec<String> {
        build_draw_items(&state.sheet, &state.page, &state.title_block, context)
            .iter()
            .filter_map(|item| match item {
                DrawItem::Text(text) => Some(text.text_item().shown_text),
                _ => None,
            })
            .collect()
    };
    assert!(!texts(&context).iter().any(|text| text.contains("${TITLE}")));
    context.edit_mode = true;
    assert!(texts(&context).iter().any(|text| text.contains("${TITLE}")));
}

#[test]
fn a_drawing_sheet_without_a_file_starts_empty_and_save_as_names_and_writes_it() {
    let mut engine = Engine::new_drawing_sheet();
    let empty = DrawingSheet::empty_sheet().items.len();
    assert_eq!(engine.design().drawing_sheet_doc().state.sheet.items.len(), empty, "the unnamed sheet is the empty sheet of KiCad");
    assert!(engine.save().unwrap().is_empty(), "an unnamed sheet writes nothing");
    let dir = crate::test_ref::scratch("ds-unnamed");
    let path = dir.join("new.kicad_wks");
    assert_eq!(engine.save_drawing_sheet_as(&path).unwrap(), vec![path.clone()]);
    assert_eq!(engine.design().drawing_sheet_doc().path, path);
    assert_eq!(DrawingSheet::parse(&std::fs::read_to_string(&path).unwrap()).unwrap().items.len(), empty, "the file holds the empty sheet");
}

#[test]
fn a_move_or_a_delete_without_indexes_is_an_argument_error_and_does_not_panic() {
    let mut engine = engine("no-indexes");
    for (command, args) in [("ds_item.move", json!({ "dx": 1.0, "dy": 1.0 })), ("ds_item.delete", json!({}))] {
        let error = error_of(&mut engine, command, args);
        assert!(matches!(&error, CommandError::Argument { name, .. } if name == "indexes"), "{command}: {error:?}");
        assert!(error.to_string().contains("required"), "{command}: {error}");
    }
}
