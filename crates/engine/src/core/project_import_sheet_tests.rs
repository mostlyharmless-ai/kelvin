use std::path::PathBuf;

use serde_json::json;

use super::project::project_op;
use super::Engine;

#[test]
fn a_non_kicad_schematic_import_writes_no_drawing_sheet_before_a_save_and_the_save_writes_it() {
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/eeschema/plugins/altium/issue22943/1_cover.SchDoc");
    let dir = crate::test_ref::scratch("import-sheet");
    let project = dir.join("p.kicad_pro");
    project_op("project.new", &json!({ "path": project, "create_folder": false })).expect("the project is made");
    project_op("project.import_schematic", &json!({ "project": project, "format": "altium", "input": source })).expect("the import works");
    let sheet = dir.join("empty.kicad_wks");
    assert!(!sheet.exists(), "KiCad writes no drawing sheet at the import");
    assert!(!std::fs::read_to_string(&project).unwrap().contains("page_layout_descr_file\": \"empty.kicad_wks"), "the project names no drawing sheet before a save");

    let mut engine = Engine::open(&project).expect("the imported project opens");
    engine.use_empty_drawing_sheet();
    assert!(engine.project_modified(), "the session holds a change that a save writes");
    assert!(!sheet.exists(), "the empty layout is in memory only");
    engine.save().expect("the save works");
    assert_eq!(std::fs::read_to_string(&sheet).unwrap(), crate::richio::text_mode(crate::project::drawing_sheet::EMPTY_DRAWING_SHEET));
    assert!(std::fs::read_to_string(&project).unwrap().contains("\"page_layout_descr_file\": \"empty.kicad_wks\""));
    assert!(!engine.project_modified());
    let _ = std::fs::remove_dir_all(&dir);
}
