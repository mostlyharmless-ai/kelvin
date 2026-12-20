use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::Arc;

use crate::sch::common::LibId;
use crate::sch::field::FieldId;
use crate::sch::lib_symbol::LibSymbol;

use super::connection::{DatabaseConnection, Row};
use super::lib_settings::DatabaseLibTable;
use super::sch_io_database::{
    SchIoDatabase, in_progress_loads_clear, in_progress_loads_insert, in_progress_loads_len, load_symbol_from_row,
};

fn dblib_directory() -> PathBuf {
    PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/dblib")
}

fn connection_string() -> String {
    format!("Driver={{SQLite3}};Database={}/database.sqlite", dblib_directory().to_string_lossy().replace('\\', "/"))
}

fn names(columns: &[&str]) -> BTreeSet<String> {
    columns.iter().map(|column| column.to_string()).collect()
}

fn no_source(_: &LibId) -> Option<LibSymbol> {
    None
}

#[test]
fn connect_disconnect_and_select_one() {
    let connection_string = connection_string();
    let mut dc = DatabaseConnection::new(&connection_string, 2, false);
    assert!(dc.connect());
    assert!(dc.is_connected());
    dc.disconnect();
    assert!(!dc.is_connected());
    assert!(dc.connect());
    dc.disconnect();
    drop(DatabaseConnection::new(&connection_string, 2, true));

    assert!(dc.connect());
    assert!(dc.cache_table_info("Resistors", &names(&["Part ID", "MPN"]), &BTreeSet::new()));
    assert!(dc.cache_table_info("Capacitors", &names(&["Part ID", "Cost"]), &BTreeSet::new()));
    assert!(dc.is_connected());

    let result = dc.select_one("Resistors", ("Part ID", "RES-001")).expect("RES-001 is in Resistors");
    assert_eq!(result.get("MPN").map(String::as_str), Some("RC0603FR-0710KL"));

    let result = dc.select_one("Capacitors", ("Part ID", "CAP-003")).expect("CAP-003 is in Capacitors");
    assert_eq!(result.get("Cost").map(String::as_str), Some("1.95"));
}

#[test]
fn generated_columns_are_trusted() {
    let mut dc = DatabaseConnection::new(&connection_string(), 2, true);
    assert!(dc.is_connected());
    assert!(dc.cache_table_info("GeneratedTest", &names(&["part id", "value", "resistance", "fulldesc"]), &BTreeSet::new()));

    let result = dc.select_one("GeneratedTest", ("Part ID", "GEN-001")).expect("GEN-001 is in GeneratedTest");
    assert_eq!(result.get("FullDesc").map(String::as_str), Some("10K - 10000ohm"));
    assert_eq!(result.get("Value").map(String::as_str), Some("10K"));
}

#[test]
fn unchanged_data_reuses_the_cache() {
    let path = dblib_directory().join("qa_dblib.kicad_dbl");
    let mut plugin = SchIoDatabase::new();
    let first = plugin.enumerate_symbol_lib(&path.to_string_lossy(), false, &no_source).expect("the library loads");
    assert!(!first.is_empty());
    assert_eq!(first.len(), 584);

    plugin.settings.as_mut().expect("settings are loaded").cache.max_age = 0;

    let second = plugin.enumerate_symbol_lib(&path.to_string_lossy(), false, &no_source).expect("the library loads");
    assert_eq!(first.len(), second.len());
    for symbol in &second {
        assert!(first.iter().any(|candidate| Arc::ptr_eq(candidate, symbol)));
    }
}

#[test]
fn rows_become_symbols_with_the_mapped_fields() {
    let path = dblib_directory().join("qa_dblib.kicad_dbl");
    let mut plugin = SchIoDatabase::new();
    let symbol = plugin
        .load_symbol(&path.to_string_lossy(), "Resistors/RES-001", &no_source)
        .expect("the library loads")
        .expect("Resistors/RES-001 loads");
    assert_eq!(symbol.name, "Resistors/RES-001");
    assert_eq!(symbol.sub_library_name, "Resistors");
    assert_eq!(symbol.field(FieldId::Value).map(|field| field.text.text.as_str()), Some("${Resistance}"));
    assert_eq!(symbol.field(FieldId::Footprint).map(|field| field.text.text.as_str()), Some("Resistor_SMD:R_0603_1608Metric"));
    assert_eq!(symbol.field(FieldId::Description).map(|field| field.text.text.as_str()), Some("RES TF SMD 10K 1% 1/10W 0603"));
    assert_eq!(symbol.fp_filters, vec!["Resistor_SMD:R_0603_1608Metric".to_string(), "Resistor_SMD:R_0402_1005Metric".to_string()]);
    let manufacturer = symbol.field_by_name("Manufacturer").expect("a mapped field is added");
    assert_eq!(manufacturer.text.text, "Yageo");
    assert!(manufacturer.show_name);
    assert!(!manufacturer.text.visible);
    assert_eq!(plugin.get_sub_library_names().expect("settings are loaded"), ["Resistors", "Capacitors"]);
    assert!(plugin.get_default_symbol_fields().contains(&"MPN".to_string()));
}

fn self_reference_table() -> DatabaseLibTable {
    DatabaseLibTable {
        name: "SelfRefDB".to_string(),
        table: "Parts".to_string(),
        key_col: "Part ID".to_string(),
        symbols_col: "Symbols".to_string(),
        ..DatabaseLibTable::default()
    }
}

#[test]
fn a_load_that_is_in_progress_is_not_loaded_again() {
    in_progress_loads_clear();
    let table = self_reference_table();
    let mut row = Row::new();
    row.insert(table.symbols_col.clone(), "SelfRefDB:R-001".to_string());
    in_progress_loads_insert("SelfRefDB:R-001");

    let loader = |_: &LibId| -> Option<LibSymbol> { panic!("a cycle must not call the loader") };
    let symbol = load_symbol_from_row("R-001", &table, &row, &loader, &mut BTreeSet::new(), &mut BTreeSet::new());

    assert_eq!(symbol.name, "R-001");
    assert_eq!(in_progress_loads_len(), 1);
    in_progress_loads_clear();
}

#[test]
fn the_in_progress_set_is_balanced_after_a_load() {
    in_progress_loads_clear();
    let table = self_reference_table();
    let mut row = Row::new();
    row.insert(table.symbols_col.clone(), "SomeLib:R-001".to_string());

    for _ in 0..2 {
        let symbol = load_symbol_from_row("R-001", &table, &row, &no_source, &mut BTreeSet::new(), &mut BTreeSet::new());
        assert_eq!(symbol.name, "R-001");
        assert_eq!(in_progress_loads_len(), 0);
    }
}

const DEVICE_LIBRARY: &str = r#"(kicad_symbol_lib (version 20251024) (generator "test") (generator_version "10.0")
  (symbol "R" (pin_numbers (hide yes)) (pin_names (offset 0)) (exclude_from_sim no) (in_bom yes) (on_board yes)
    (property "Reference" "R" (at 0 0 0) (effects (font (size 1.27 1.27))))
    (property "Value" "R" (at 0 0 0) (effects (font (size 1.27 1.27))))
    (property "Footprint" "" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
    (property "Datasheet" "~" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
    (property "Description" "Resistor" (at 0 0 0) (effects (font (size 1.27 1.27)) (hide yes)))
    (symbol "R_1_1"
      (pin passive line (at 0 3.81 270) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "1" (effects (font (size 1.27 1.27)))))
      (pin passive line (at 0 -3.81 90) (length 1.27) (name "~" (effects (font (size 1.27 1.27)))) (number "2" (effects (font (size 1.27 1.27))))))))
"#;

#[test]
fn the_library_manager_reads_a_database_row_and_resolves_the_source_symbols() {
    use crate::library::{LibraryKind, LibraryManager};
    use crate::project::env_vars::Environment;

    let directory = crate::test_ref::scratch("database-library-manager");
    for name in ["database.sqlite", "qa_dblib.kicad_dbl"] {
        std::fs::copy(dblib_directory().join(name), directory.join(name)).expect("the fixture is copied");
    }
    std::fs::write(directory.join("Device.kicad_sym"), DEVICE_LIBRARY).expect("the library is written");
    std::fs::write(
        directory.join("sym-lib-table"),
        "(sym_lib_table\n\t(version 7)\n\t(lib (name \"Device\") (type \"KiCad\") (uri \"${KIPRJMOD}/Device.kicad_sym\") (options \"\") (descr \"\"))\n\t(lib (name \"Parts\") (type \"Database\") (uri \"${KIPRJMOD}/qa_dblib.kicad_dbl\") (options \"\") (descr \"\"))\n)\n",
    )
    .expect("the table is written");

    let manager = LibraryManager::new(Environment::new(), Some(&directory), None, None);
    let library = manager.symbol_library("Parts").expect("the database row loads");
    assert_eq!(library.infos.len(), 584);
    assert!(library.infos.iter().any(|info| info.name == "Capacitors/CAP-003" && info.sub_library == "Capacitors"));

    let symbol = manager.symbol("Parts:Resistors/RES-001").expect("the symbol is in the library");
    assert_eq!(symbol.items.iter().filter(|item| matches!(item, crate::sch::lib_symbol::LibItem::Pin(_))).count(), 2);
    assert_eq!(symbol.source_lib_id.format(), "Device:R");
    assert_eq!(symbol.field(FieldId::Footprint).map(|field| field.text.text.as_str()), Some("Resistor_SMD:R_0603_1608Metric"));
    assert_eq!(manager.rows(LibraryKind::Symbol).len(), 2);

    let _ = std::fs::remove_dir_all(&directory);
}
