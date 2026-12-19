// Port of KiCad 10.0.8 eeschema/netlist_exporters/netlist_exporter_spice.cpp (BuildSheetList with OPTION_CUR_SHEET_AS_ROOT).

use std::path::PathBuf;

use crate::jobs::SchNetlistFormat;
use crate::sch::netlist::with_netlist;

fn mainsheet() -> PathBuf {
    PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/simulation/subsheets/mainsheet.kicad_sch")
}

fn items(text: &str) -> Vec<String> {
    text.lines().filter(|line| !line.is_empty() && !line.starts_with(['*', '.'])).map(str::to_owned).collect()
}

#[test]
fn the_current_sheet_as_root_lists_only_that_sheet_and_the_sheets_below_it() {
    with_netlist(&mainsheet(), |netlist| {
        let whole = items(&netlist.write(SchNetlistFormat::Spice)?);
        let pages: Vec<(usize, String)> = netlist.hierarchy().map(|sheet| (sheet, netlist.design.sheets[sheet].page_number.clone())).collect();
        assert!(pages.len() >= 3, "the project has a root sheet and two sub sheets: {pages:?}");
        let from_root = items(&netlist.write_spice_from_sheet(SchNetlistFormat::Spice, &pages[0].1)?);
        assert_eq!(from_root, whole, "the root as current sheet gives the whole netlist");
        let mut union = Vec::new();
        for (sheet, page) in &pages[1..] {
            let part = items(&netlist.write_spice_from_sheet(SchNetlistFormat::Spice, page)?);
            assert!(!part.is_empty(), "sheet {sheet} (page {page}) has components");
            assert!(part.len() < whole.len(), "sheet {sheet} holds a part of the circuit");
            assert!(part.iter().all(|line| whole.contains(line)), "page {page}: {part:?} against {whole:?}");
            union.extend(part);
        }
        union.sort();
        let mut sorted = whole.clone();
        sorted.sort();
        assert!(union.iter().all(|line| sorted.contains(line)));
        assert!(netlist.write_spice_from_sheet(SchNetlistFormat::Spice, "no such page").is_err());
        Ok(())
    })
    .unwrap();
}
