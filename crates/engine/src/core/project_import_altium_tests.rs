use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::import::altium::designer::footprint_enumerate;
use crate::import::common::wx_log::WxLog;
use crate::project::library_table::{LibraryTable, LibraryTableType};

use super::project::project_op;
use super::project_import_board::SourceLibraries;
use super::project_import_libs::{add_local_libraries, source_library_nicknames};

fn corpus(relative: &str) -> PathBuf {
    PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/pcbnew/plugins/altium").join(relative)
}

fn private_dir(name: &str) -> PathBuf {
    let directory = crate::test_ref::scratch(&format!("altium-project-{name}"));
    directory
}

fn import(input: &Path, project: &Path) -> Value {
    let args = json!({ "format": "altium", "input": input, "path": project, "create_folder": false });
    project_op("project.import", &args).expect("the project import works")
}

fn table(dir: &Path, kind: LibraryTableType) -> LibraryTable {
    let file = dir.join(if kind == LibraryTableType::Symbol { "sym-lib-table" } else { "fp-lib-table" });
    LibraryTable::read(&file, kind).expect("the library table is read")
}

fn board_footprint_names(board: &str) -> BTreeSet<String> {
    board.lines().filter_map(|line| line.strip_prefix("\t(footprint \"")).filter_map(|rest| rest.split('"').next()).filter(|name| !name.is_empty()).map(str::to_string).collect()
}

#[test]
fn an_altium_project_imports_its_board_and_caches_the_footprints_of_the_board() {
    let source = private_dir("source").join("eDP");
    crate::test_ref::copy_dir(&corpus("eDP_adapter_dvt1_source"), &source);
    let target = private_dir("target");
    let project = target.join("imported.kicad_pro");
    let result = import(&source.join("eDP_adapter_dvt1.PrjPcb"), &project);

    let board = fs::read_to_string(target.join("imported.kicad_pcb")).expect("the board is written");
    let names = board_footprint_names(&board);
    assert!(!names.is_empty());
    assert!(names.iter().all(|name| name.starts_with("imported-import-fps:")), "{names:?}");
    let saved = fs::read_dir(target.join("imported-import-fps.pretty")).expect("the cache library exists").count();
    assert_eq!(saved, names.len());
    assert_eq!(result["footprints_saved_to_cache"], saved);
    assert_eq!(result["footprints_linked_to_source"], 0);
    assert_eq!(result["footprints_unresolved"], 0);
    let row = table(&target, LibraryTableType::Footprint).row("imported-import-fps").cloned().expect("the cache has a row");
    assert!(row.options_map().contains_key("kicad_import_cache"));
    assert_eq!(row.uri, "${KIPRJMOD}/imported-import-fps.pretty");
    assert_eq!(result["schematics"].as_array().expect("schematic files").len(), 2);
}

#[test]
fn the_schematic_footprint_fields_of_an_altium_project_point_to_the_cache() {
    let source = private_dir("fields-source").join("eDP");
    crate::test_ref::copy_dir(&corpus("eDP_adapter_dvt1_source"), &source);
    let target = private_dir("fields-target");
    let result = import(&source.join("eDP_adapter_dvt1.PrjPcb"), &target.join("imported.kicad_pro"));
    let relinked = result["footprint_assignments_relinked"].as_u64().expect("a count");
    let mut assigned = 0;
    for file in result["schematics"].as_array().expect("schematic files") {
        let text = fs::read_to_string(file.as_str().expect("a path")).expect("the schematic is read");
        for line in text.lines().filter(|line| line.contains("(property \"Footprint\"")) {
            let value = line.split('"').nth(3).unwrap_or_default();
            if !value.is_empty() {
                assigned += 1;
                assert!(value.starts_with("imported-import-fps:"), "{value}");
            }
        }
    }
    assert_eq!(assigned, relinked);
    let message = format!("Re-linked {relinked} imported footprint assignment(s) to library 'imported-import-fps'.");
    let logged = result["log"].as_array().expect("the log").iter().any(|line| line.as_str().is_some_and(|line| line.contains(&message)));
    assert_eq!(logged, relinked > 0);
}

#[test]
fn a_library_under_the_source_project_is_copied_and_one_outside_keeps_its_path() {
    let source = private_dir("libs-source");
    fs::create_dir_all(source.join("lib")).expect("the library folder is created");
    let inside = source.join("lib").join("Inside.PcbLib");
    fs::copy(corpus("pcblib/Tracks.v6.PcbLib"), &inside).expect("the library is copied");
    let outside = private_dir("libs-outside").join("Outside.PcbLib");
    fs::copy(corpus("pcblib/Tracks.v6.PcbLib"), &outside).expect("the library is copied");
    let missing = source.join("Missing.PcbLib");
    let target = private_dir("libs-target");
    let names: BTreeSet<String> = [&inside, &outside, &missing].iter().map(|path| path.display().to_string()).collect();
    let mut log = WxLog::default();
    add_local_libraries(LibraryTableType::Footprint, &names, &source, &target, &mut log).expect("the libraries are added");

    assert!(target.join("Inside.PcbLib").is_file());
    assert!(!target.join("Outside.PcbLib").exists());
    assert!(!target.join("Missing.PcbLib").exists());
    let rows = table(&target, LibraryTableType::Footprint).rows;
    let find = |nickname: &str| rows.iter().find(|row| row.nickname == nickname).cloned();
    let inside_row = find("Inside").expect("the library under the project has a row");
    assert_eq!((inside_row.uri.as_str(), inside_row.library_type.as_str()), ("${KIPRJMOD}/Inside.PcbLib", "Altium Designer"));
    let slashed = |text: String| text.replace('\\', "/");
    assert_eq!(slashed(find("Outside").expect("the outside library has a row").uri), slashed(outside.display().to_string()));
    assert!(find("Missing").is_none());
    let mut nicknames = source_library_nicknames(&names);
    nicknames.sort();
    assert_eq!(nicknames, vec!["Inside".to_string(), "Missing".to_string(), "Outside".to_string()]);
    add_local_libraries(LibraryTableType::Footprint, &names, &source, &target, &mut log).expect("the second call works");
    assert_eq!(table(&target, LibraryTableType::Footprint).rows.len(), 2);
}

#[test]
fn a_footprint_that_one_source_library_holds_resolves_to_that_library() {
    let target = private_dir("resolve");
    fs::copy(corpus("pcblib/Tracks.v6.PcbLib"), target.join("Tracks.PcbLib")).expect("the library is copied");
    fs::copy(corpus("pcblib/Espressif ESP32-WROOM-32.PcbLib"), target.join("Espressif.PcbLib")).expect("the library is copied");
    let tracks = footprint_enumerate(&target.join("Tracks.PcbLib")).expect("the library lists its footprints");
    let espressif = footprint_enumerate(&target.join("Espressif.PcbLib")).expect("the library lists its footprints");
    assert!(!tracks.is_empty() && !espressif.is_empty());
    let set: BTreeSet<String> = ["Tracks.PcbLib", "Espressif.PcbLib"].iter().map(|name| target.join(name).display().to_string()).collect();
    add_local_libraries(LibraryTableType::Footprint, &set, &target, &target, &mut WxLog::default()).expect("the libraries are added");
    let mut sources = SourceLibraries::new(&target, table(&target, LibraryTableType::Footprint));
    let libraries = vec!["Tracks".to_string(), "Espressif".to_string()];
    for name in tracks.iter().filter(|name| !espressif.contains(name)) {
        assert_eq!(sources.resolve_source("", &libraries, name).as_deref(), Some("Tracks"));
        assert_eq!(sources.resolve_source("Espressif", &libraries, name).as_deref(), Some("Tracks"));
    }
    for name in espressif.iter().filter(|name| !tracks.contains(name)) {
        assert_eq!(sources.resolve_source("", &libraries, name).as_deref(), Some("Espressif"));
    }
    for name in tracks.iter().filter(|name| espressif.contains(name)) {
        assert_eq!(sources.resolve_source("", &libraries, name), None);
    }
    assert_eq!(sources.resolve_source("", &libraries, "no such footprint"), None);
}

#[test]
fn net_names_take_the_schematic_case_in_a_project_and_keep_the_file_case_alone() {
    let directory = corpus("issue25374");
    let board = directory.join("altium_import_netname.CSPcbDoc");
    let schematic = directory.join("altium_import_netname.SchDoc");
    let has = |nets: &[String], name: &str| nets.iter().any(|net| net == name);

    let in_project = crate::import::altium::circuit_studio::load_board_in_project(&board, &[schematic], &mut WxLog::default(), &mut crate::import::common::layer_mapping::LayerMapping::default()).expect("the board loads");
    for name in ["all_low_letter", "UperCamelCase", "lowerCamelCase", "ALL_BIG_LETTER", "GND"] {
        assert!(has(&in_project.nets, name), "{name}");
    }
    assert!(!has(&in_project.nets, "ALL_LOW_LETTER"));

    let alone = crate::import::altium::circuit_studio::load_board_for_job(&board, &mut WxLog::default()).expect("the board loads");
    assert!(has(&alone.nets, "ALL_LOW_LETTER"));
    assert!(!has(&alone.nets, "all_low_letter"));
}

#[test]
fn the_net_classes_of_an_altium_board_reach_the_net_settings_of_the_board() {
    let board = crate::import::altium::designer::load_board_for_job(&corpus("eDP_adapter_dvt1_source/eDP_adapter_dvt1.PcbDoc"), &mut WxLog::default()).expect("the board loads");
    let loaded = board.legacy.loaded_net_settings.clone().expect("the Classes6 stream sets the flag");
    let read = crate::pcb::net_settings::NetSettings::load(None, &board.legacy);
    assert_eq!(read.loaded(), loaded);
    assert!(!loaded.net_classes.is_empty());
}
