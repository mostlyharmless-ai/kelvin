// Port of KiCad 10.0.8 qa/tests/eeschema/sch_io/altium/test_altium_parser_sch.cpp and test_altium_sch_import.cpp. The two
// sheet name validation cases wait for the field validators.

use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use super::parser_sch::{justification, orientation, read_kicad_unit_frac, AschSymbol};
use super::props_utils::Props;
use super::sch_file::load_schematic_file;
use super::sch_helpers::{adjust_text_for_symbol_orientation, set_text_positioning};
use super::sch_lib::enumerate_symbol_lib;
use super::sch_post::{altium_derive_sheet_name, altium_wrap_bus_label, has_extension, resolve_sheet_file_name};
use crate::import::common::wx_log::WxLog;
use crate::sch::common::{EdaText, HAlign, flip_h, flip_v};
use crate::sch::connectivity::connection::parse_bus_group;
use crate::sch::format::mils_to_iu;
use crate::sch::items::LineLayer;
use crate::sch::lib_symbol::PinType;
use crate::sch::screen::SchItem;
use crate::sch::symbol::{SYM_ORIENT_0, SYM_ORIENT_180, SYM_ORIENT_270, SYM_ORIENT_90};
use crate::sch::transform::text_rotate90;
use crate::sch::wires::symbol_pins;
use crate::geom::V2;

fn corpus(relative: &str) -> PathBuf {
    PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data").join(relative)
}

fn private_dir(name: &str) -> PathBuf {
    let directory = crate::test_ref::scratch(&format!("altium-sch-{name}"));
    directory
}

#[test]
fn properties_read_kicad_unit_frac_conversion() {
    let cases: [(&str, &str, i32); 17] = [
        ("0", "0", 0),
        ("1", "0", 2540),
        ("2", "0", 5080),
        ("-1", "0", -2540),
        ("-2", "0", -5080),
        ("0", "1", 0),
        ("0", "10", 0),
        ("0", "100", 0),
        ("0", "1000", 30),
        ("0", "10000", 250),
        ("1", "10000", 2790),
        ("0", "-1", 0),
        ("0", "-10", 0),
        ("0", "-100", 0),
        ("0", "-1000", -30),
        ("0", "-10000", -250),
        ("-1", "-10000", -2790),
    ];
    for (input, frac, expected) in cases {
        let props: Props = [("TEST".to_string(), input.to_string()), ("TEST_FRAC".to_string(), frac.to_string())].into_iter().collect();
        assert_eq!(read_kicad_unit_frac(&props, "TEST"), expected, "{input} FRAC {frac}");
    }
}

#[test]
fn extensionless_filename_detection() {
    assert!(has_extension("6_power.SchDoc"));
    assert!(has_extension("my_sheet.SCHDOC"));
    assert!(!has_extension("6_power"));
    assert!(!has_extension("POWER MANAGEMENT"));
    assert!(!has_extension(""));
}

#[test]
fn extensionless_base_name_matching() {
    let directory = private_dir("basename");
    for name in ["6_POWER.SCHDOC", "7_other.SchDoc", "6_power.txt"] {
        fs::write(directory.join(name), "").expect("write a candidate");
    }
    let resolved = resolve_sheet_file_name(&directory, "6_power");
    let resolved_name = resolved.file_name().and_then(|name| name.to_str()).map(str::to_lowercase);
    assert_eq!(resolved_name.as_deref(), Some("6_power.schdoc"));
    let missing = resolve_sheet_file_name(&directory, "8_missing");
    assert_eq!(missing, directory.join("8_missing"));
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn sheet_name_derivation() {
    let cases: &[(&str, fn())] = &[
        ("sheet_name_derivation_from_filename", || {
    let none = BTreeSet::new();
    assert_eq!(altium_derive_sheet_name("6_power.SchDoc", &none), "6_power");
    assert_eq!(altium_derive_sheet_name("POWER.SchDoc", &none), "POWER");
    let mut existing: BTreeSet<String> = ["6_power".to_string()].into_iter().collect();
    assert_eq!(altium_derive_sheet_name("6_power.SchDoc", &existing), "6_power_1");
    existing.insert("6_power_1".to_string());
    assert_eq!(altium_derive_sheet_name("6_power.SchDoc", &existing), "6_power_2");
}),
        ("sheet_name_derivation", || {
    let none = BTreeSet::new();
    assert_eq!(altium_derive_sheet_name("power.SchDoc", &none), "power");
    assert_eq!(altium_derive_sheet_name("my_sheet.SchDoc", &none), "my_sheet");
    assert_eq!(altium_derive_sheet_name("", &none), "Sheet");
    let mut existing: BTreeSet<String> = ["power".to_string()].into_iter().collect();
    assert_eq!(altium_derive_sheet_name("power.SchDoc", &existing), "power_1");
    existing.insert("power_1".to_string());
    assert_eq!(altium_derive_sheet_name("power.SchDoc", &existing), "power_2");
    let sheet: BTreeSet<String> = ["Sheet".to_string()].into_iter().collect();
    assert_eq!(altium_derive_sheet_name("", &sheet), "Sheet_1");
}),
    ];
    for &(label, case) in cases {
        if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(case)) {
            let message = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied()).unwrap_or("panic");
            panic!("{label}: {message}");
        }
    }
}

fn test_symbol(orientation: i32, mirrored: bool) -> AschSymbol {
    let props: Props = [
        ("RECORD", "1".to_string()),
        ("ORIENTATION", orientation.to_string()),
        ("ISMIRRORED", if mirrored { "T" } else { "F" }.to_string()),
        ("CURRENTPARTID", "1".to_string()),
        ("PARTCOUNT", "2".to_string()),
        ("DISPLAYMODECOUNT", "1".to_string()),
        ("LOCATION.X", "0".to_string()),
        ("LOCATION.Y", "0".to_string()),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_string(), value))
    .collect();
    AschSymbol::new(&props)
}

fn simulate_render_transform(text: &mut EdaText, altium_orientation: i32, mirrored: bool) {
    for _ in 0..altium_orientation % 4 {
        text_rotate90(text, false);
    }
    if mirrored {
        if text.angle == 0.0 {
            text.h_align = flip_h(text.h_align);
        } else {
            text.v_align = flip_v(text.v_align);
        }
    }
}

#[test]
fn text_orientation_compensation() {
    use justification::{BOTTOM_LEFT, BOTTOM_RIGHT};
    use orientation::{DOWNWARDS, LEFTWARDS, RIGHTWARDS, UPWARDS};
    let cases: [(i32, i32, i32, bool, f64, HAlign); 20] = [
        (RIGHTWARDS, BOTTOM_LEFT, 0, false, 0.0, HAlign::Left),
        (RIGHTWARDS, BOTTOM_LEFT, 1, false, 0.0, HAlign::Left),
        (RIGHTWARDS, BOTTOM_LEFT, 2, false, 0.0, HAlign::Left),
        (RIGHTWARDS, BOTTOM_LEFT, 3, false, 0.0, HAlign::Left),
        (UPWARDS, BOTTOM_LEFT, 0, false, 90.0, HAlign::Left),
        (UPWARDS, BOTTOM_LEFT, 1, false, 90.0, HAlign::Left),
        (UPWARDS, BOTTOM_LEFT, 2, false, 90.0, HAlign::Left),
        (UPWARDS, BOTTOM_LEFT, 3, false, 90.0, HAlign::Left),
        (RIGHTWARDS, BOTTOM_RIGHT, 0, false, 0.0, HAlign::Right),
        (RIGHTWARDS, BOTTOM_RIGHT, 1, false, 0.0, HAlign::Right),
        (RIGHTWARDS, BOTTOM_RIGHT, 2, false, 0.0, HAlign::Right),
        (RIGHTWARDS, BOTTOM_RIGHT, 3, false, 0.0, HAlign::Right),
        (RIGHTWARDS, BOTTOM_LEFT, 0, true, 0.0, HAlign::Left),
        (RIGHTWARDS, BOTTOM_LEFT, 1, true, 0.0, HAlign::Left),
        (UPWARDS, BOTTOM_RIGHT, 0, true, 90.0, HAlign::Right),
        (UPWARDS, BOTTOM_RIGHT, 2, true, 90.0, HAlign::Right),
        (LEFTWARDS, BOTTOM_LEFT, 0, false, 0.0, HAlign::Right),
        (LEFTWARDS, BOTTOM_LEFT, 3, false, 0.0, HAlign::Right),
        (DOWNWARDS, BOTTOM_LEFT, 0, false, 90.0, HAlign::Right),
        (DOWNWARDS, BOTTOM_LEFT, 3, false, 90.0, HAlign::Right),
    ];
    for (index, (text_orientation, justification, symbol_orientation, mirrored, angle, h_align)) in cases.into_iter().enumerate() {
        let mut text = EdaText::new("TEST");
        set_text_positioning(&mut text, justification, text_orientation);
        let symbol = test_symbol(symbol_orientation, mirrored);
        adjust_text_for_symbol_orientation(&mut text, symbol.orientation, symbol.is_mirrored);
        simulate_render_transform(&mut text, symbol_orientation, mirrored);
        assert_eq!(text.angle, angle, "case {index}");
        assert_eq!(text.h_align, h_align, "case {index}");
    }
}

#[test]
fn bus_label_wrapping() {
    assert_eq!(altium_wrap_bus_label("I2C"), "{I2C}");
    assert_eq!(altium_wrap_bus_label("SPI"), "{SPI}");
    assert_eq!(altium_wrap_bus_label("MOSI"), "{MOSI}");
    assert_eq!(altium_wrap_bus_label("{SPI}"), "{SPI}");
    assert_eq!(altium_wrap_bus_label("DATA[0..7]"), "DATA[0..7]");
    assert_eq!(altium_wrap_bus_label("I2C{I2C}"), "I2C{I2C}");
    for name in ["Net 1", "A,B"] {
        let wrapped = altium_wrap_bus_label(name);
        let (_, members) = parse_bus_group(&wrapped).expect("the wrapped label is a bus group");
        assert_eq!(members.len(), 1, "{wrapped}");
    }
}

#[test]
fn issue22943_source_library_symbol_lib_id() {
    let mut log = WxLog::default();
    let directory = private_dir("issue22943");
    let imported = load_schematic_file(&corpus("eeschema/plugins/altium/issue22943/1_cover.SchDoc"), &directory, "1_cover", &mut log).expect("the import loads");
    let names: BTreeSet<String> = enumerate_symbol_lib(&corpus("eeschema/plugins/altium/issue22943/mounting_holes.SchLib"), &mut log)
        .expect("the library loads")
        .into_iter()
        .map(|symbol| symbol.name)
        .collect();
    assert!(names.contains("MH M3"));

    let from_mounting_holes: Vec<_> = imported.schematic.screens[0]
        .screen
        .items
        .iter()
        .filter_map(|item| if let SchItem::Symbol(symbol) = item { Some(symbol) } else { None })
        .filter(|symbol| symbol.lib_id.lib_nickname == "mounting_holes")
        .collect();
    assert!(!from_mounting_holes.is_empty());
    for symbol in from_mounting_holes {
        assert!(symbol.lib_id.is_valid());
        assert!(names.contains(&symbol.lib_id.item_name), "'{}' does not resolve in mounting_holes.SchLib", symbol.lib_id.format());
    }
}

#[test]
fn issue24843_symbol_orientation_matches_altium() {
    let mut log = WxLog::default();
    let directory = private_dir("issue24843");
    let imported =
        load_schematic_file(&corpus("pcbnew/plugins/altium/eDP_adapter_dvt1_source/power.SchDoc"), &directory, "power", &mut log).expect("the import loads");
    let expected = [("L10P", SYM_ORIENT_0), ("C10P", SYM_ORIENT_90), ("R10P", SYM_ORIENT_180), ("C13P", SYM_ORIENT_270)];
    let schematic = &imported.schematic;
    for (reference, angle) in expected {
        let mut found = None;
        for path in &schematic.hierarchy {
            for item in &schematic.screens[path.screen].screen.items {
                let SchItem::Symbol(symbol) = item else { continue };
                if symbol.instance(&path.path).is_some_and(|instance| instance.reference == reference) {
                    found = Some(symbol.transform.orientation());
                }
            }
        }
        assert_eq!(found, Some(angle), "symbol '{reference}'");
    }
}

#[test]
fn issue16903_import_keeps_geometry_on_grid() {
    let mut log = WxLog::default();
    let directory = private_dir("issue16903");
    let imported = load_schematic_file(&corpus("eeschema/plugins/altium/issue16903/hierarchical_schematic_top.SchDoc"), &directory, "hierarchical_schematic_top", &mut log)
        .expect("the import loads");
    let grid = mils_to_iu(50.0);
    let off = |point: V2| point.x % grid != 0 || point.y % grid != 0;
    let mut off_grid = 0;
    for loaded in &imported.schematic.screens {
        for item in &loaded.screen.items {
            match item {
                SchItem::Line(line) if line.layer != LineLayer::Notes => off_grid += usize::from(off(line.start) || off(line.end)),
                SchItem::BusEntry(entry) => off_grid += usize::from(off(entry.position) || off(entry.position + entry.size)),
                SchItem::Symbol(symbol) => {
                    let lib = loaded.screen.lib_symbols.get(&symbol.sch_symbol_library_name());
                    off_grid += symbol_pins(symbol, lib).iter().filter(|pin| pin.kind != PinType::Nc).any(|pin| off(pin.position)) as usize;
                }
                _ => {}
            }
        }
    }
    assert_eq!(off_grid, 0);
}

#[test]
fn issue22908_specific_no_erc_is_not_no_connect() {
    let mut log = WxLog::default();
    let directory = private_dir("issue22908");
    let imported = load_schematic_file(&corpus("eeschema/plugins/altium/issue22908/3_mpcie.SchDoc"), &directory, "3_mpcie", &mut log).expect("the import loads");
    let screen = &imported.schematic.screens[0].screen;

    let crosses: [(i32, i32); 34] = [
        (360, 500), (360, 540), (360, 610), (360, 600), (360, 620), (360, 530), (360, 460), (360, 450), (170, 550), (170, 540),
        (170, 520), (170, 510), (170, 610), (170, 590), (170, 580), (880, 500), (880, 540), (880, 610), (880, 600), (880, 620),
        (880, 530), (880, 460), (880, 450), (690, 550), (690, 540), (690, 520), (690, 510), (690, 610), (690, 590), (690, 580),
        (480, 650), (1000, 650), (290, 340), (810, 340),
    ];
    let grid = mils_to_iu(50.0);
    let page_height = (screen.page.height_mils * crate::sch::format::IU_PER_MILS) as i32;
    let flip_y = (page_height / grid) * grid;
    let expected: BTreeSet<(i32, i32)> = crosses.iter().map(|&(x, y)| (mils_to_iu(f64::from(x * 10)), flip_y - mils_to_iu(f64::from(y * 10)))).collect();

    let actual: Vec<(i32, i32)> =
        screen.items.iter().filter_map(|item| if let SchItem::NoConnect(flag) = item { Some((flag.position.x, flag.position.y)) } else { None }).collect();
    assert_eq!(actual.len(), crosses.len());
    assert_eq!(actual.into_iter().collect::<BTreeSet<_>>(), expected);
}

fn sheet_name_of_path(schematic: &crate::sch::hierarchy::Schematic, path: &crate::sch::common::KiidPath) -> String {
    let mut parent = path.clone();
    let last = parent.0.pop().expect("a path has a sheet");
    if parent.0.is_empty() {
        let top = schematic.top_levels.iter().position(|top| top.uuid == last).expect("a one sheet path names a top level sheet");
        return format!("top{top}");
    }
    let parent_screen = schematic.hierarchy.iter().find(|entry| entry.path == parent).expect("the parent is listed").screen;
    schematic.screens[parent_screen]
        .screen
        .items
        .iter()
        .find_map(|item| match item {
            SchItem::Sheet(sheet) if sheet.uuid == last => Some(sheet.name().to_string()),
            _ => None,
        })
        .expect("the sheet is on the parent screen")
}

fn repeated_channels(project_file_name: &str) -> (super::sch_file::LoadedSchematic, PathBuf) {
    let source = corpus("eeschema/plugins/altium/issue24861");
    let directory = private_dir("project");
    let mut properties = std::collections::BTreeMap::new();
    properties.insert("project_file".to_string(), source.join(project_file_name).display().to_string());
    properties.insert("sch0".to_string(), source.join("Repeated_Schematic.SchDoc").display().to_string());
    properties.insert("sch1".to_string(), source.join("Channel.SchDoc").display().to_string());
    let loaded = super::sch_project::load_schematic_project(&properties, &directory, "Repeated_Schematic", &mut WxLog::default()).expect("the project loads");
    (loaded, directory)
}

#[test]
fn issue24861_repeated_schematic_channels() {
    let (mut loaded, _) = repeated_channels("Repeated_Schematic.PrjPcb");
    assert_eq!(loaded.schematic.top_levels.len(), 1);
    assert_eq!(loaded.top_level_sheets.len(), 1);
    assert_eq!(loaded.top_level_sheets[0].name, "Repeated_Schematic");
    assert_eq!(loaded.top_level_sheets[0].file_name, "Repeated_Schematic.kicad_sch");
    loaded.schematic.refresh_hierarchy();
    let schematic = &loaded.schematic;

    let mut top_page = None;
    let mut channel_pages = std::collections::BTreeMap::new();
    let mut leds = BTreeSet::new();
    let mut resistors = BTreeSet::new();
    for entry in &schematic.hierarchy {
        let name = sheet_name_of_path(schematic, &entry.path);
        if name == "top0" {
            top_page = Some(entry.page_number.clone());
        } else if name.starts_with("CH") {
            for item in &schematic.screens[entry.screen].screen.items {
                let SchItem::Symbol(symbol) = item else { continue };
                let reference = crate::sch::annotate::symbol_ref(symbol, &entry.path);
                if reference.starts_with("LED") {
                    leds.insert(reference);
                } else if reference.starts_with('R') {
                    resistors.insert(reference);
                }
            }
            channel_pages.insert(name, entry.page_number.clone());
        }
    }
    assert_eq!(top_page.as_deref(), Some("1"));
    assert_eq!(channel_pages.into_iter().collect::<Vec<_>>(), [("CH1".to_string(), "2".to_string()), ("CH2".to_string(), "3".to_string()), ("CH3".to_string(), "4".to_string())]);
    assert_eq!(leds, ["LED1_CH1", "LED1_CH2", "LED1_CH3"].map(String::from).into_iter().collect());
    assert_eq!(resistors, ["R1_CH1", "R1_CH2", "R1_CH3"].map(String::from).into_iter().collect());
}

#[test]
fn a_project_import_leaves_no_hierarchical_labels_on_a_top_level_sheet() {
    let source = corpus("eeschema/plugins/altium/issue24861");
    let directory = private_dir("hierarchical");
    let mut properties = std::collections::BTreeMap::new();
    properties.insert("sch0".to_string(), source.join("Channel.SchDoc").display().to_string());
    let loaded = super::sch_project::load_schematic_project(&properties, &directory, "Channel", &mut WxLog::default()).expect("the project loads");
    let top = loaded.schematic.top_levels[0].screen;
    let kinds: Vec<crate::sch::label::LabelKind> = loaded.schematic.screens[top]
        .screen
        .items
        .iter()
        .filter_map(|item| if let SchItem::Label(label) = item { Some(label.kind) } else { None })
        .collect();
    assert!(!kinds.contains(&crate::sch::label::LabelKind::Hierarchical));
    assert!(kinds.contains(&crate::sch::label::LabelKind::Global));
}

#[test]
fn project_variants_mark_the_symbols_of_their_designators() {
    let source = corpus("eeschema/plugins/altium/issue24861");
    let directory = private_dir("variants");
    let project = directory.join("Variants.PrjPcb");
    fs::write(
        &project,
        "[Design]\r\nVersion=1.0\r\n[ProjectVariant1]\r\nDescription=Lite\r\nVariationCount=3\r\nVariation1=Designator=LED1_CH1|UniqueId=\\SHEET\\ABC|Kind=1\r\nVariation2=Designator=R1_CH2|Kind=0|AlternatePart=Resistor|Footprint=Foo:Bar|Ignored=\r\nVariation3=UniqueId=\\X\r\n[ProjectVariantEngine]\r\nDescription=Nope\r\n",
    )
    .expect("the project file is written");
    let mut properties = std::collections::BTreeMap::new();
    properties.insert("project_file".to_string(), project.display().to_string());
    properties.insert("sch0".to_string(), source.join("Repeated_Schematic.SchDoc").display().to_string());
    properties.insert("sch1".to_string(), source.join("Channel.SchDoc").display().to_string());
    let loaded = super::sch_project::load_schematic_project(&properties, &directory, "Variants", &mut WxLog::default()).expect("the project loads");
    let schematic = &loaded.schematic;
    assert_eq!(schematic.variants.names.iter().cloned().collect::<Vec<_>>(), ["Lite"]);
    assert_eq!(schematic.variants.get_variant_description("Lite"), "");

    let mut dnp = Vec::new();
    let mut alternate = Vec::new();
    for entry in &schematic.hierarchy {
        for item in &schematic.screens[entry.screen].screen.items {
            let SchItem::Symbol(symbol) = item else { continue };
            let Some(variant) = symbol.get_variant(&entry.path, "Lite") else { continue };
            let reference = crate::sch::annotate::symbol_ref(symbol, &entry.path);
            if variant.dnp {
                assert!(variant.excluded_from_bom && variant.excluded_from_pos_files);
                dnp.push(reference.clone());
            }
            if !variant.fields.is_empty() {
                alternate.push((reference, variant.fields.clone()));
            }
        }
    }
    assert_eq!(dnp, ["LED1_CH1"]);
    assert_eq!(alternate.len(), 1);
    assert_eq!(alternate[0].0, "R1_CH2");
    assert_eq!(alternate[0].1.get("Value").map(String::as_str), Some("Resistor"));
    assert_eq!(alternate[0].1.get("Footprint").map(String::as_str), Some("Foo:Bar"));
}

#[test]
fn a_project_that_lists_the_channel_first_still_has_the_repeated_schematic_as_its_only_top_level_sheet() {
    let source = corpus("eeschema/plugins/altium/issue24861");
    let directory = private_dir("channel-first");
    let mut properties = std::collections::BTreeMap::new();
    properties.insert("sch0".to_string(), source.join("Channel.SchDoc").display().to_string());
    properties.insert("sch1".to_string(), source.join("Repeated_Schematic.SchDoc").display().to_string());
    let mut loaded = super::sch_project::load_schematic_project(&properties, &directory, "Repeated_Schematic", &mut WxLog::default()).expect("the project loads");
    assert_eq!(loaded.schematic.top_levels.len(), 1);
    assert_eq!(loaded.top_level_sheets.iter().map(|sheet| sheet.name.as_str()).collect::<Vec<_>>(), ["Repeated_Schematic"]);
    loaded.schematic.refresh_hierarchy();
    assert_eq!(loaded.schematic.hierarchy.len(), 4);
}

fn altium_schematics(directory: &std::path::Path, files: &mut Vec<PathBuf>) {
    for path in fs::read_dir(directory).into_iter().flatten().flatten().map(|entry| entry.path()) {
        if path.is_dir() {
            altium_schematics(&path, files);
        } else if path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("schdoc")) {
            files.push(path);
        }
    }
}

#[test]
fn a_schematic_import_writes_the_smallest_line_widths_into_the_default_net_class() {
    let mut files = Vec::new();
    altium_schematics(&corpus("eeschema/plugins/altium"), &mut files);
    altium_schematics(&corpus("pcbnew/plugins/altium"), &mut files);
    files.sort();
    let mut checked = 0;
    for input in files {
        let stem = input.file_stem().expect("a file has a stem").to_string_lossy().into_owned();
        let loaded = load_schematic_file(&input, &private_dir("widths-load"), &stem, &mut WxLog::default()).expect("the schematic loads");
        if loaded.min_wire_width.is_none() && loaded.min_bus_width.is_none() {
            continue;
        }
        let project = private_dir("widths").join("imported").join("project.kicad_pro");
        let args = serde_json::json!({ "format": "altium", "input": input, "path": project, "create_folder": false });
        crate::core::project::project_op("project.import", &args).expect("the project import works");
        let written: serde_json::Value = serde_json::from_str(&fs::read_to_string(&project).expect("the project is written")).expect("the project is JSON");
        let classes = written["net_settings"]["classes"].as_array().expect("the project has net classes");
        let default = classes.iter().find(|class| class["name"] == "Default").expect("the project has the default class");
        let mils = |width: Option<i32>| width.map(|width| (f64::from(width) / 254.0).round() as i64);
        assert_eq!(default["wire_width"].as_i64(), mils(loaded.min_wire_width), "{stem}");
        assert_eq!(default["bus_width"].as_i64(), mils(loaded.min_bus_width), "{stem}");
        checked += 1;
    }
    println!("schematics with line widths: {checked}");
    assert!(checked > 0);
}
