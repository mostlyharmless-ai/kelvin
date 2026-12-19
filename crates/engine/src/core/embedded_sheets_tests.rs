use std::path::{Path, PathBuf};

use serde_json::json;

use super::{Call, Engine};

const ROOT: &str = "eeeeeeee-0000-4000-8000-0000000000ff";

fn scratch(name: &str) -> PathBuf {
    let dir = crate::test_ref::scratch(&format!("embedded-sheet-{name}"));
    std::fs::write(dir.join("t.kicad_pro"), "{}").unwrap();
    std::fs::write(dir.join("own.kicad_wks"), crate::project::drawing_sheet::EMPTY_DRAWING_SHEET).unwrap();
    dir
}

fn apply(engine: &mut Engine, command: &str, args: serde_json::Value) {
    engine.apply_batch(&[Call { command: command.to_string(), args }]).unwrap_or_else(|error| panic!("{command}: {error:?}"));
}

fn reference(path: &str) -> PathBuf {
    PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad").join(path)
}

#[test]
fn the_embedded_sheet_of_a_corpus_board_project_opens_as_a_file_that_exists() {
    let engine = Engine::open(&reference("qa/data/pcbnew/connect/connect.kicad_pcb")).unwrap();
    let project = engine.project.as_ref().unwrap();
    assert_eq!(project.file.board_drawing_sheet_file(), "kicad-embed://V2_A4_Empty.kicad_wks");
    let path = project.board_drawing_sheet_file.as_ref().expect("the embedded link resolves to a file");
    assert_eq!(path.file_name().unwrap(), "V2_A4_Empty.kicad_wks");
    assert!(path.is_file());
    assert!(crate::project::read_drawing_sheet(Some(path)).is_ok());

    let engine = Engine::open(&reference("qa/data/pcbnew/issue22102.kicad_pcb")).unwrap();
    let project = engine.project.as_ref().unwrap();
    assert_eq!(project.file.board_drawing_sheet_file(), "kicad-embed://SchematicTemplateEmpty.kicad_wks");
    assert!(project.board_drawing_sheet_file.as_ref().is_some_and(|path| path.is_file()));
}

#[test]
fn a_schematic_embeds_its_drawing_sheet_in_the_step_that_sets_the_link_and_undo_and_redo_follow() {
    let dir = scratch("sch");
    let file = dir.join("t.kicad_sch");
    std::fs::write(&file, format!("(kicad_sch (version 20260306) (generator \"eeschema\") (generator_version \"10.0\") (uuid \"{ROOT}\") (paper \"A4\") (lib_symbols) (embedded_fonts no))\n")).unwrap();
    let mut engine = Engine::open(&file).unwrap();
    let default_items = engine.design().drawing_sheet.items.len();
    assert!(default_items > 1);

    let missing = Call { command: "schematic.set_page_settings".to_string(), args: json!({ "drawing_sheet": "kicad-embed://own.kicad_wks" }) };
    assert!(engine.apply_batch(&[missing]).is_err(), "a link to a file that is not embedded is refused");
    apply(&mut engine, "schematic.set_page_settings", json!({ "drawing_sheet_embed": "own.kicad_wks" }));
    let embedded = engine.design().schematic().embedded_files.0.get("own.kicad_wks").expect("the file is embedded");
    assert_eq!(embedded.kind, crate::sch::embedded::EmbeddedFileType::Worksheet);
    let project = engine.project.as_ref().unwrap();
    assert_eq!(project.file.schematic_drawing_sheet_file(), "kicad-embed://own.kicad_wks");
    let path = project.schematic_drawing_sheet_file.clone().expect("the link resolves to a file");
    assert!(path.is_file() && path.starts_with(std::env::temp_dir().join("kelvin-embed")));
    assert_eq!(engine.design().drawing_sheet.items.len(), 1, "the sheet is the embedded empty one");

    engine.undo().unwrap();
    assert!(engine.design().schematic().embedded_files.0.is_empty());
    assert_eq!(engine.project.as_ref().unwrap().schematic_drawing_sheet_file, None);
    assert_eq!(engine.design().drawing_sheet.items.len(), default_items);
    engine.redo().unwrap();
    assert_eq!(engine.project.as_ref().unwrap().schematic_drawing_sheet_file.as_deref(), Some(path.as_path()));
    assert_eq!(engine.design().drawing_sheet.items.len(), 1);

    apply(&mut engine, "schematic.set_page_settings", json!({ "drawing_sheet": "" }));
    assert_eq!(engine.design().drawing_sheet.items.len(), default_items, "the default sheet returns while the embedded copy stays in the file");
    assert!(engine.design().schematic().embedded_files.0.contains_key("own.kicad_wks"));
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_board_embeds_its_drawing_sheet_and_the_link_survives_the_other_commands() {
    let dir = scratch("pcb");
    let file = dir.join("t.kicad_pcb");
    std::fs::write(&file, crate::pcb::write_board(&crate::pcb::board::Board::default())).unwrap();
    let mut engine = Engine::open(&file).unwrap();
    assert_eq!(engine.project.as_ref().unwrap().board_drawing_sheet_file, None);

    apply(&mut engine, "board.set_page_settings", json!({ "drawing_sheet_embed": "own.kicad_wks", "title": "Filter" }));
    assert!(engine.design().pcb().embedded_files.contains_key("own.kicad_wks"));
    let project = engine.project.as_ref().unwrap();
    assert_eq!(project.file.board_drawing_sheet_file(), "kicad-embed://own.kicad_wks");
    let path = project.board_drawing_sheet_file.clone().expect("the link resolves to a file");
    assert!(Path::new(&path).is_file());
    assert_eq!(project.board_drawing_sheet_path("kicad-embed://own.kicad_wks"), Some(path.clone()));

    apply(&mut engine, "board.set_page_settings", json!({ "paper": "A3" }));
    assert_eq!(engine.project.as_ref().unwrap().board_drawing_sheet_file.as_deref(), Some(path.as_path()));

    apply(&mut engine, "board.remove_embedded_file", json!({ "name": "own.kicad_wks" }));
    assert_eq!(engine.project.as_ref().unwrap().board_drawing_sheet_file, None, "a link without its file resolves to nothing");
    engine.undo().unwrap();
    assert_eq!(engine.project.as_ref().unwrap().board_drawing_sheet_file.as_deref(), Some(path.as_path()));
    engine.undo().unwrap();
    engine.undo().unwrap();
    assert!(engine.design().pcb().embedded_files.is_empty());
    assert_eq!(engine.project.as_ref().unwrap().board_drawing_sheet_file, None);
    engine.redo().unwrap();
    assert_eq!(engine.project.as_ref().unwrap().board_drawing_sheet_file.as_deref(), Some(path.as_path()));
    let _ = std::fs::remove_dir_all(&dir);
}
