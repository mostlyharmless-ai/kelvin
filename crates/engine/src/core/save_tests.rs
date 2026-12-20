use std::fs;
use std::path::PathBuf;

use super::{DocId, Engine};

fn pic_programmer(name: &str) -> PathBuf {
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/pic_programmer");
    let dir = crate::test_ref::scratch(&format!("save-{name}"));
    crate::test_ref::copy_dir(&source, &dir);
    dir
}

const SHEETS: [&str; 2] = ["pic_programmer.kicad_sch", "pic_sockets.kicad_sch"];

#[test]
fn a_board_only_change_writes_the_board_and_leaves_every_older_format_sheet_untouched() {
    let dir = pic_programmer("board-only");
    let sheets: Vec<Vec<u8>> = SHEETS.iter().map(|sheet| fs::read(dir.join(sheet)).unwrap()).collect();
    let mut engine = Engine::open(&dir.join("pic_programmer.kicad_pro")).unwrap();
    engine.mark_unsaved(DocId::Board);
    let written = engine.save().unwrap();
    assert_eq!(written, [dir.join("pic_programmer.kicad_pcb")]);
    for (sheet, before) in SHEETS.iter().zip(&sheets) {
        assert_eq!(&fs::read(dir.join(sheet)).unwrap(), before, "{sheet} changed");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_change_to_one_older_format_sheet_writes_every_sheet_in_the_new_format_as_eeschema_does() {
    let dir = pic_programmer("one-sheet");
    let mut engine = Engine::open(&dir.join("pic_programmer.kicad_pro")).unwrap();
    engine.mark_unsaved(DocId::Screen(0));
    let mut written = engine.save().unwrap();
    written.sort();
    assert_eq!(written, SHEETS.iter().map(|sheet| dir.join(sheet)).collect::<Vec<_>>());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn an_unedited_older_format_schematic_is_upgraded_by_a_save_from_the_schematic_editor_only() {
    let dir = pic_programmer("from-schematic");
    let mut engine = Engine::open(&dir.join("pic_programmer.kicad_pro")).unwrap();
    assert!(engine.save_board_later(super::Editor::Board).unwrap().0.is_empty(), "pcbnew's save writes no sheet");
    assert!(!engine.save_drops_bus_aliases(super::Editor::Board).iter().any(|_| true));
    let (mut written, later) = engine.save_board_later(super::Editor::Schematic).unwrap();
    written.sort();
    assert_eq!(written, SHEETS.iter().map(|sheet| dir.join(sheet)).collect::<Vec<_>>(), "eeschema's save writes every sheet of an older format");
    later.unwrap().write().unwrap();
    for sheet in SHEETS {
        assert!(fs::read_to_string(dir.join(sheet)).unwrap().contains(&format!("(version {})", crate::sch::SEXPR_SCHEMATIC_FILE_VERSION)), "{sheet} is upgraded");
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_schematic_save_writes_every_sheet_and_upgrades_an_older_subsheet_under_a_current_root() {
    let dir = pic_programmer("older-subsheet");
    let older = fs::read(dir.join(SHEETS[1])).unwrap();
    let mut engine = Engine::open(&dir.join("pic_programmer.kicad_pro")).unwrap();
    if let Some(later) = engine.save_board_later(super::Editor::Schematic).unwrap().1 {
        later.write().unwrap();
    }
    fs::write(dir.join(SHEETS[1]), &older).unwrap();
    let mut engine = Engine::open(&dir.join("pic_programmer.kicad_pro")).unwrap();
    let version = format!("(version {})", crate::sch::SEXPR_SCHEMATIC_FILE_VERSION);
    assert!(fs::read_to_string(dir.join(SHEETS[0])).unwrap().contains(&version) && !fs::read_to_string(dir.join(SHEETS[1])).unwrap().contains(&version));
    assert!(engine.save().unwrap().is_empty(), "nothing changed and pcbnew's save writes no sheet");
    let root = engine.design().schematic.as_ref().unwrap().top_levels[0].screen;
    engine.mark_unsaved(DocId::Screen(root));
    let mut written = engine.save().unwrap();
    written.sort();
    assert_eq!(written, SHEETS.iter().map(|sheet| dir.join(sheet)).collect::<Vec<_>>(), "a change to one sheet writes every sheet, as eeschema's SaveProject does");
    assert!(fs::read_to_string(dir.join(SHEETS[1])).unwrap().contains(&version), "the older subsheet is upgraded");
    let (mut written, later) = engine.save_board_later(super::Editor::Schematic).unwrap();
    if let Some(later) = later {
        later.write().unwrap();
    }
    written.sort();
    assert_eq!(written, SHEETS.iter().map(|sheet| dir.join(sheet)).collect::<Vec<_>>(), "eeschema's save writes every sheet with nothing changed, since its virtual root screen has no version");
    let _ = fs::remove_dir_all(&dir);
}

fn everything(dir: &std::path::Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
    fs::read_dir(dir).unwrap().flatten().filter(|entry| entry.path().is_file()).map(|entry| (entry.path(), fs::read(entry.path()).unwrap())).collect()
}

fn retitle(engine: &mut Engine, title: &str) {
    engine.apply_batch(&[super::Call { command: "board.set_page_settings".into(), args: serde_json::json!({ "title": title }) }]).unwrap();
}

fn touched_outside(file: &std::path::Path) {
    let mut bytes = fs::read(file).unwrap();
    bytes.push(b'\n');
    fs::write(file, bytes).unwrap();
}

#[test]
fn a_save_refuses_a_design_file_that_changed_on_disk_and_writes_nothing() {
    let dir = pic_programmer("changed-on-disk");
    let (project, board) = (dir.join("pic_programmer.kicad_pro"), dir.join("pic_programmer.kicad_pcb"));
    let mut ours = Engine::open(&project).unwrap();
    let mut theirs = Engine::open(&project).unwrap();
    retitle(&mut theirs, "theirs");
    theirs.save().unwrap();
    retitle(&mut ours, "ours");
    let before = everything(&dir);
    let refused = ours.save().unwrap_err();
    assert_eq!(refused.changed_on_disk(), Some([board.clone()].as_slice()), "{refused}");
    assert!(refused.to_string().contains("pic_programmer.kicad_pcb was written on disk"), "{refused}");
    assert!(everything(&dir) == before, "a refused save writes, adds and removes nothing");
    assert!(ours.modified().contains(&DocId::Board), "the change is still unsaved");
    assert_eq!(ours.disk_changes(), [board.clone()]);
    ours.accept_disk_changes();
    assert!(ours.disk_changes().is_empty());
    ours.save().unwrap();
    assert!(fs::read_to_string(&board).unwrap().contains("(title \"ours\")"));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_background_write_leaves_a_stamp_so_the_next_save_is_checked() {
    let dir = pic_programmer("later-stamp");
    let board = dir.join("pic_programmer.kicad_pcb");
    let mut engine = Engine::open(&dir.join("pic_programmer.kicad_pro")).unwrap();
    retitle(&mut engine, "one");
    engine.save_board_later(super::Editor::Board).unwrap().1.unwrap().write().unwrap();
    retitle(&mut engine, "two");
    engine.save_board_later(super::Editor::Board).expect("Kelvin's own background write is not an outside change").1.unwrap().write().unwrap();
    touched_outside(&board);
    retitle(&mut engine, "three");
    assert_eq!(engine.save().unwrap_err().changed_on_disk(), Some([board].as_slice()));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_file_changed_while_the_design_loaded_is_reported_at_the_first_save() {
    let dir = pic_programmer("changed-during-load");
    let board = dir.join("pic_programmer.kicad_pcb");
    let (mut engine, _) = Engine::open_with(&dir.join("pic_programmer.kicad_pro"), |_| touched_outside(&board)).unwrap();
    assert_eq!(engine.disk_changes(), [board.clone()]);
    retitle(&mut engine, "mine");
    assert_eq!(engine.save().unwrap_err().changed_on_disk(), Some([board.clone()].as_slice()));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_save_that_stops_at_one_sheet_does_not_refuse_the_next_save_for_the_files_it_wrote() {
    let dir = pic_programmer("half-saved");
    let sub = dir.join(SHEETS[1]);
    let mut engine = Engine::open(&dir.join("pic_programmer.kicad_pro")).unwrap();
    engine.mark_unsaved(DocId::Screen(0));
    let writable = fs::metadata(&sub).unwrap().permissions();
    let mut locked = writable.clone();
    locked.set_readonly(true);
    fs::set_permissions(&sub, locked).unwrap();
    assert!(engine.save().unwrap_err().changed_on_disk().is_none(), "a read-only sheet stops the save");
    fs::set_permissions(&sub, writable).unwrap();
    engine.save().expect("the sheet that was written is Kelvin's own");
    let _ = fs::remove_dir_all(&dir);
}
