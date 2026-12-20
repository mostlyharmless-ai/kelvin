use std::fs;
use std::path::{Path, PathBuf};

use serde_json::json;

use super::*;

fn opened(name: &str) -> (Engine, PathBuf) {
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/pic_programmer");
    let dir = crate::test_ref::scratch(&format!("save-later-{name}"));
    for entry in fs::read_dir(&source).unwrap().flatten().filter(|entry| entry.path().is_file()) {
        fs::write(dir.join(entry.file_name()), fs::read(entry.path()).unwrap()).unwrap();
    }
    let mut engine = Engine::open(&dir.join("pic_programmer.kicad_pro")).unwrap();
    let footprint = engine.design().pcb().footprints[0].uuid.to_string();
    engine.apply_batch(&[Call { command: "item.move".into(), args: json!({ "ids": [footprint], "dx": 1_270_000, "dy": 635_000 }) }]).unwrap();
    (engine, dir)
}

fn hierarchy(name: &str) -> (Engine, PathBuf) {
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/complex_hierarchy");
    let dir = crate::test_ref::scratch(&format!("save-later-{name}"));
    for entry in fs::read_dir(&source).unwrap().flatten().filter(|entry| entry.path().is_file()) {
        fs::write(dir.join(entry.file_name()), fs::read(entry.path()).unwrap()).unwrap();
    }
    let mut engine = Engine::open(&dir.join("complex_hierarchy.kicad_pro")).unwrap();
    let sheets = engine.design().schematic().screens.len();
    assert!(sheets >= 2, "the project has several sheets");
    for index in 0..sheets.min(2) {
        let symbol = engine.design().screen(DocId::Screen(index)).items.iter().find_map(|item| if let crate::sch::screen::SchItem::Symbol(symbol) = item { Some(symbol.uuid.to_string()) } else { None }).expect("the sheet has a symbol");
        engine.apply_batch(&[Call { command: "item.move".into(), args: json!({ "ids": [symbol], "dx": 25_400 * (index as i64 + 1), "dy": 0 }) }]).unwrap();
    }
    let footprint = engine.design().pcb().footprints[0].uuid.to_string();
    engine.apply_batch(&[Call { command: "item.move".into(), args: json!({ "ids": [footprint], "dx": 1_270_000, "dy": 0 }) }]).unwrap();
    engine.settings_moved = true;
    (engine, dir)
}

fn files(dir: &Path) -> Vec<(String, Vec<u8>)> {
    let mut files: Vec<(String, Vec<u8>)> = fs::read_dir(dir).unwrap().flatten().filter(|entry| entry.path().is_file()).map(|entry| (entry.file_name().to_string_lossy().into_owned(), fs::read(entry.path()).unwrap())).collect();
    files.sort();
    files
}

#[test]
fn a_save_that_writes_the_board_later_writes_the_files_of_a_save_and_names_them_in_the_same_order() {
    let (mut now, now_dir) = opened("now");
    let (mut later, later_dir) = opened("later");
    let written_now = now.save().unwrap();
    let (written_later, writes) = later.save_board_later(super::Editor::Board).unwrap();
    let writes = writes.expect("the moved footprint leaves the board to write");
    assert!(!later.modified().contains(&DocId::Board), "the board counts as saved once its write is handed out");
    assert!(writes.documents().contains(&DocId::Board));
    assert!(!writes.documents().iter().any(|doc| matches!(doc, DocId::Screen(_))), "a board-only change leaves the older-format sheets as they are");
    writes.write().unwrap();
    let names = |written: &[PathBuf], dir: &Path| written.iter().map(|path| path.strip_prefix(dir).unwrap().to_path_buf()).collect::<Vec<_>>();
    assert_eq!(names(&written_later, &later_dir), names(&written_now, &now_dir));
    assert_eq!(files(&later_dir), files(&now_dir));
    let _ = fs::remove_dir_all(&now_dir);
    let _ = fs::remove_dir_all(&later_dir);
}

#[test]
fn a_save_that_fails_after_it_handed_out_the_board_keeps_the_board_unsaved() {
    let (mut engine, dir) = opened("fails");
    engine.apply_batch(&[Call { command: "drc_rules.set".into(), args: json!({ "text": "(version 1)\n" }) }]).unwrap();
    engine.backup_before_first_save().unwrap();
    fs::create_dir(dir.join("pic_programmer.kicad_dru")).unwrap();
    let board = fs::read(dir.join("pic_programmer.kicad_pcb")).unwrap();
    assert!(engine.save_board_later(super::Editor::Board).is_err());
    assert_eq!(fs::read(dir.join("pic_programmer.kicad_pcb")).unwrap(), board, "the board was not written");
    assert!(engine.modified().contains(&DocId::Board));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_project_and_the_local_settings_go_out_with_the_later_writes_and_make_the_same_files() {
    let (mut now, now_dir) = opened("texts-now");
    let (mut later, later_dir) = opened("texts-later");
    for engine in [&mut now, &mut later] {
        engine.settings_moved = true;
        engine.local_settings_moved = true;
    }
    now.save().unwrap();
    let (written_later, writes) = later.save_board_later(super::Editor::Board).unwrap();
    let writes = writes.expect("there is something to write");
    let kinds: Vec<TextKind> = writes.text_files().into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds.last(), Some(&TextKind::Project), "the project file comes last, as in a save that writes at once: {kinds:?}");
    assert!(!later.project_modified && !later.settings_moved, "the flags clear once the writes are handed out");
    assert!(written_later.iter().any(|path| path.extension().is_some_and(|extension| extension == "kicad_pro")), "the project file is named among the written files");
    writes.write().unwrap();
    assert_eq!(files(&later_dir), files(&now_dir));
    later.mark_text_unsaved(TextKind::Project);
    later.mark_text_unsaved(TextKind::Local);
    assert!(later.project_modified && later.local_settings_moved, "a failed write leaves them to be written by the next save");
    let _ = fs::remove_dir_all(&now_dir);
    let _ = fs::remove_dir_all(&later_dir);
}

#[test]
fn a_save_that_fails_on_the_rules_file_keeps_the_local_settings_to_be_written_by_the_next_save() {
    let (mut engine, dir) = opened("rules-fail");
    engine.project.as_mut().unwrap().local_settings = Some(crate::project::local_settings::LocalSettings::new_default("pic_programmer.kicad_prl"));
    engine.local_settings_moved = true;
    engine.apply_batch(&[Call { command: "drc_rules.set".into(), args: json!({ "text": "(version 1)\n" }) }]).unwrap();
    engine.backup_before_first_save().unwrap();
    fs::create_dir(dir.join("pic_programmer.kicad_dru")).unwrap();
    assert!(engine.save_board_later(Editor::Board).is_err());
    fs::remove_dir(dir.join("pic_programmer.kicad_dru")).unwrap();
    let (_, later) = engine.save_board_later(Editor::Board).unwrap();
    let kinds: Vec<TextKind> = later.iter().flat_map(|later| later.text_files()).map(|(kind, _)| kind).collect();
    assert!(kinds.contains(&TextKind::Local), "the .kicad_prl is queued again: {kinds:?}");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_multi_sheet_project_saved_through_the_later_writes_has_the_bytes_of_the_save_that_writes_at_once_but_for_the_board() {
    let (mut now, now_dir) = hierarchy("sheets-now");
    let (mut later, later_dir) = hierarchy("sheets-later");
    now.save().unwrap();
    let (written_later, writes) = later.save_board_later(super::Editor::Board).unwrap();
    let writes = writes.expect("the edits leave documents to write");
    assert!(writes.documents().iter().filter(|doc| matches!(doc, DocId::Screen(_))).count() >= 2, "both edited sheets go out with the later writes");
    writes.write().unwrap();
    assert!(!written_later.is_empty());
    let without_board = |dir: &Path| files(dir).into_iter().filter(|(name, _)| !name.ends_with(".kicad_pcb")).collect::<Vec<_>>();
    let (a, b) = (without_board(&later_dir), without_board(&now_dir));
    let names = |files: &[(String, Vec<u8>)]| files.iter().map(|(name, bytes)| (name.clone(), bytes.len())).collect::<Vec<_>>();
    assert_eq!(names(&a), names(&b), "the same files with the same sizes");
    let differing: Vec<&str> = a.iter().zip(&b).filter(|(x, y)| x.1 != y.1).map(|(x, _)| x.0.as_str()).collect();
    assert!(differing.is_empty(), "files that differ: {differing:?}");
    let _ = fs::remove_dir_all(&now_dir);
    let _ = fs::remove_dir_all(&later_dir);
}

