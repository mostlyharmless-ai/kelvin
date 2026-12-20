use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};
use std::{env, fs};

use kelvin_engine::core::{Call, Engine};
use kelvin_engine::sexpr;
use serde_json::{Value, json};

use crate::oracle_run::run_logged;
use crate::netlist::first_difference;
use crate::sch::make_writable;

struct Case {
    name: &'static str,
    source: Option<&'static str>,
    run: fn(&mut Engine) -> Result<(), String>,
    written: &'static [&'static str],
}

const EMPTY_LIBRARY: &str = "(kicad_symbol_lib\n\t(version 20251024)\n\t(generator \"kicad_symbol_editor\")\n\t(generator_version \"10.0\")\n)\n";
const COLDFIRE: &str = "demos/kit-dev-coldfire-xilinx_5213/kit-coldfire_schlib.kicad_sym";
const PIC: &str = "demos/pic_programmer/pic_programmer.kicad_sym";

fn apply(engine: &mut Engine, command: &str, args: Value) -> Result<(), String> {
    let mut args = args;
    if args.get("library").is_none() && !command.starts_with("symbol_library.create") {
        args["library"] = json!("Lib");
    }
    engine.apply_batch(&[Call { command: command.to_string(), args }]).map(drop).map_err(|error| format!("{command}: {error}"))
}

fn item_ids(engine: &Engine, symbol: &str, kind: &str) -> Result<Vec<Value>, String> {
    let listed = engine.query("lib_symbol.items", &json!({ "library": "Lib", "symbol": symbol })).map_err(|error| error.to_string())?;
    Ok(listed["items"].as_array().into_iter().flatten().filter(|item| item["kind"] == kind).map(|item| item["id"].clone()).collect())
}

fn new_symbol_with_every_item(engine: &mut Engine) -> Result<(), String> {
    apply(engine, "lib_symbol.create", json!({ "name": "R 1", "reference": "R", "unit_count": 2, "alternate_body_style": true }))?;
    let on = |args: Value| {
        let mut args = args;
        args["symbol"] = json!("R_1");
        args
    };
    apply(engine, "lib_shape.add", on(json!({ "kind": "rectangle", "points": [[-1270000, -2540000], [1270000, 2540000]], "fill": "background" })))?;
    apply(engine, "lib_shape.add", on(json!({ "kind": "circle", "points": [[0, 0], [508000, 0]], "unit": 1 })))?;
    apply(engine, "lib_shape.add", on(json!({ "kind": "arc", "points": [[-508000, 0], [0, -508000], [508000, 0]], "unit": 2 })))?;
    apply(engine, "lib_shape.add", on(json!({ "kind": "polyline", "points": [[-762000, 1270000], [0, 1778000], [762000, 1270000]], "stroke_width": 254000 })))?;
    apply(engine, "lib_shape.add", on(json!({ "kind": "bezier", "points": [[0, 0], [254000, 254000], [508000, -254000], [762000, 0]], "body_style": 2 })))?;
    apply(engine, "lib_pin.add", on(json!({ "at": [0, -5080000], "number": "1", "name": "IN", "orientation": "down", "type": "passive" })))?;
    apply(engine, "lib_pin.add", on(json!({ "at": [0, 5080000], "number": "2", "name": "OUT", "orientation": "up", "unit": 2, "shape": "clock",
        "alternates": [{ "name": "ALT", "type": "output", "shape": "inverted" }] })))?;
    apply(engine, "lib_pin.add", on(json!({ "at": [2540000, 0], "number": "3", "type": "power_in", "visible": false, "unit": 0 })))?;
    apply(engine, "lib_text.add", on(json!({ "text": "Label", "at": [0, 0], "bold": true, "h_justify": "center" })))?;
    apply(engine, "lib_text_box.add", on(json!({ "text": "Two\nlines", "start": [-2540000, -2540000], "end": [2540000, -1270000], "italic": true })))?;
    apply(engine, "lib_symbol.create", json!({ "name": "R_2", "parent": "R_1", "keep_footprint": true, "transfer_user_fields": true }))?;
    apply(engine, "lib_symbol.duplicate", json!({ "symbol": "R_1" }))
}

fn symbol_properties(engine: &mut Engine) -> Result<(), String> {
    apply(engine, "lib_symbol.set_properties", json!({ "symbol": "74LS125", "unit_count": 6, "unit_names": ["", "", "", "", "E", "F"],
        "units_interchangeable": false, "body_styles": "demorgan", "keywords": "buffer tri-state", "footprint_filters": ["DIP*", "SO*"],
        "exclude_from_sim": true, "exclude_from_pos_files": true, "pin_names_inside": true, "pin_name_offset": 762000 }))?;
    apply(engine, "lib_symbol.set_properties", json!({ "symbol": "24C16", "body_styles": "custom", "body_style_names": ["Narrow", "Wide", "Tall"],
        "show_pin_numbers": false, "show_pin_names": false, "jumper_pin_groups": ["1, 2", "3 4"], "duplicate_pins_are_jumpers": true }))?;
    apply(engine, "lib_symbol.set_properties", json!({ "symbol": "7805", "power": "local", "pin_names_inside": false }))?;
    apply(engine, "lib_symbol.set_properties", json!({ "symbol": "74LS125", "unit_count": 2, "body_styles": "single" }))
}

fn fields(engine: &mut Engine) -> Result<(), String> {
    apply(engine, "lib_field.set", json!({ "symbol": "CP", "field": "MPN", "text": "UVR1A", "visible": true, "show_name": true, "at": [2540000, 1270000] }))?;
    apply(engine, "lib_field.set", json!({ "symbol": "CP", "field": "Datasheet", "text": "https://example.org/cp.pdf" }))?;
    apply(engine, "lib_field.set", json!({ "symbol": "CP", "field": "Tolerance", "text": "20%" }))?;
    apply(engine, "lib_field.set", json!({ "symbol": "CP", "field": "Tolerance", "name": "Tol" }))?;
    apply(engine, "lib_field.set", json!({ "symbol": "CAPAPOL", "field": "MPN", "text": "Other" }))?;
    apply(engine, "lib_field.set", json!({ "symbol": "CAPAPOL", "field": "Value", "text": "CAPAPOL", "at": [0, -2540000] }))?;
    apply(engine, "lib_field.set", json!({ "symbol": "LED", "field": "Reference", "text": "LD", "visible": false }))?;
    apply(engine, "lib_field.remove", json!({ "symbol": "CP", "field": "Tol" }))
}

fn update_fields(engine: &mut Engine) -> Result<(), String> {
    apply(engine, "lib_field.set", json!({ "symbol": "CP", "field": "MPN", "text": "UVR1A", "visible": true, "at": [2540000, 1270000] }))?;
    apply(engine, "lib_field.set", json!({ "symbol": "CAPAPOL", "field": "Extra", "text": "e" }))?;
    apply(engine, "lib_symbol.update_fields", json!({ "symbol": "CAPAPOL" }))?;
    apply(engine, "lib_symbol.update_fields", json!({ "symbol": "+3,3V", "remove_extra": true, "reset_empty": true }))
}

fn library_operations(engine: &mut Engine) -> Result<(), String> {
    apply(engine, "lib_symbol.rename", json!({ "symbol": "CP", "new_name": "CP_Polar" }))?;
    apply(engine, "lib_symbol.duplicate", json!({ "symbol": "CAPAPOL" }))?;
    apply(engine, "lib_symbol.flatten", json!({ "symbol": "LT_1129_QP" }))?;
    apply(engine, "lib_symbol.delete", json!({ "symbol": "JUMPER_TRIPLE" }))?;
    let copied = engine.query("lib_symbol.text", &json!({ "library": "Lib", "symbol": "+3,3V" })).map_err(|error| error.to_string())?;
    apply(engine, "lib_symbol.add", json!({ "text": copied["text"] }))?;
    apply(engine, "lib_symbol.export", json!({ "symbol": "CAPAPOL", "path": "exported.kicad_sym" }))?;
    apply(engine, "lib_symbol.export", json!({ "symbol": "MAX232", "path": "exported.kicad_sym" }))?;
    apply(engine, "symbol_library.save_as", json!({ "path": "saved_as.kicad_sym" }))
}

fn import(engine: &mut Engine) -> Result<(), String> {
    let coldfire = crate::fs_util::kicad_ref().join(COLDFIRE);
    apply(engine, "lib_symbol.import", json!({ "path": coldfire, "symbols": ["CAPAPOL", "MAX232"] }))?;
    apply(engine, "lib_symbol.import", json!({ "path": coldfire, "symbols": ["C"], "conflicts": "skip" }))
}

fn drawing_edits(engine: &mut Engine) -> Result<(), String> {
    let pins = item_ids(engine, "74LS125", "pin")?;
    let shapes = item_ids(engine, "74LS125", "shape")?;
    apply(engine, "lib_item.move", json!({ "symbol": "74LS125", "ids": [shapes[0]], "dx": 254000, "dy": -254000 }))?;
    apply(engine, "lib_item.rotate", json!({ "symbol": "74LS125", "ids": [pins[0], pins[1]] }))?;
    apply(engine, "lib_item.mirror", json!({ "symbol": "74LS125", "ids": [pins[2]], "flip": "top_bottom" }))?;
    apply(engine, "lib_pin.set", json!({ "symbol": "74LS125", "id": pins[3], "name": "EN", "type": "tri_state", "length": 3810000 }))?;
    apply(engine, "lib_pin.push", json!({ "symbol": "74LS125", "id": pins[3], "property": "length" }))?;
    apply(engine, "lib_symbol.move_anchor", json!({ "symbol": "7805", "at": [1270000, 1270000] }))?;
    let diode = item_ids(engine, "D", "pin")?;
    apply(engine, "lib_item.swap", json!({ "symbol": "D", "ids": diode }))?;
    let caps = item_ids(engine, "C", "shape")?;
    apply(engine, "lib_item.delete", json!({ "symbol": "C", "ids": [caps[0]] }))?;
    for number in ["10", "12", "11"] {
        apply(engine, "lib_pin.add", json!({ "symbol": "7805", "at": [5080000, 0], "number": number, "orientation": "left", "type": "power_in" }))?;
    }
    let stacked = item_ids(engine, "7805", "pin")?;
    apply(engine, "lib_pin.convert_stacked", json!({ "symbol": "7805", "ids": [stacked.last()] }))?;
    apply(engine, "lib_pin.add", json!({ "symbol": "7805", "at": [5080000, 2540000], "number": "[20,22,A1]", "orientation": "left", "type": "power_in" }))?;
    let pins = item_ids(engine, "7805", "pin")?;
    apply(engine, "lib_pin.explode_stacked", json!({ "symbol": "7805", "id": pins.last() }))
}

fn save_symbol_as(engine: &mut Engine) -> Result<(), String> {
    apply(engine, "symbol_library.create", json!({ "path": "Other.kicad_sym" }))?;
    apply(engine, "lib_symbol.save_as", json!({ "symbol": "CAPAPOL", "new_library": "Other" }))?;
    apply(engine, "lib_symbol.save_as", json!({ "symbol": "CAPAPOL", "new_library": "Other", "conflicts": "rename" }))?;
    apply(engine, "lib_symbol.save_as", json!({ "symbol": "+3,3V", "new_library": "Other", "flatten": true }))?;
    apply(engine, "lib_symbol.save_as", json!({ "symbol": "MC33064P", "new_library": "Other", "new_name": "MC33064" }))?;
    apply(engine, "lib_symbol.save_as", json!({ "symbol": "MAX202", "new_name": "MAX202 B" }))
}

fn pin_table(engine: &mut Engine) -> Result<(), String> {
    let exported = engine.query("lib_symbol.pin_table", &json!({ "library": "Lib", "symbol": "74LS125", "units": "mm" })).map_err(|error| error.to_string())?;
    apply(engine, "lib_pin.import_table", json!({ "symbol": "74LS125", "text": exported["csv"], "units": "mm" }))?;
    let table = "Number\tName\tElectrical Type\tX Position\tY Position\tOrientation\n3\tK2\tPassive\t0\t-200\tUp\n";
    apply(engine, "lib_pin.import_table", json!({ "symbol": "D", "text": table, "mode": "append" }))
}

const CASES: &[Case] = &[
    Case { name: "new_symbol", source: None, run: new_symbol_with_every_item, written: &[] },
    Case { name: "properties", source: Some(PIC), run: symbol_properties, written: &[] },
    Case { name: "fields", source: Some(COLDFIRE), run: fields, written: &[] },
    Case { name: "update_fields", source: Some(COLDFIRE), run: update_fields, written: &[] },
    Case { name: "library", source: Some(COLDFIRE), run: library_operations, written: &["exported.kicad_sym", "saved_as.kicad_sym"] },
    Case { name: "import", source: Some(PIC), run: import, written: &[] },
    Case { name: "drawing", source: Some(PIC), run: drawing_edits, written: &[] },
    Case { name: "save_as", source: Some(COLDFIRE), run: save_symbol_as, written: &["Other.kicad_sym"] },
    Case { name: "pin_table", source: Some(PIC), run: pin_table, written: &[] },
];

fn prepare(dir: &Path, source: Option<&str>) -> Result<PathBuf, String> {
    let _ = fs::remove_dir_all(dir);
    fs::create_dir_all(dir).map_err(|error| error.to_string())?;
    let pro = dir.join("t.kicad_pro");
    fs::write(&pro, "{\n  \"meta\": {\n    \"filename\": \"t.kicad_pro\",\n    \"version\": 3\n  }\n}\n").map_err(|error| error.to_string())?;
    let table = "(sym_lib_table\n  (version 7)\n  (lib (name \"Lib\")(type \"KiCad\")(uri \"${KIPRJMOD}/Lib.kicad_sym\")(options \"\")(descr \"\"))\n)\n";
    fs::write(dir.join("sym-lib-table"), table).map_err(|error| error.to_string())?;
    let library = dir.join("Lib.kicad_sym");
    match source {
        Some(source) => {
            fs::copy(crate::fs_util::kicad_ref().join(source), &library).map_err(|error| error.to_string())?;
            make_writable(&library)?;
        }
        None => fs::write(&library, EMPTY_LIBRARY).map_err(|error| error.to_string())?,
    }
    Ok(pro)
}

fn kicad_resave(file: &Path, out: &Path) -> Result<String, String> {
    let mut command = crate::kicad_cli::command();
    command.args(["sym", "upgrade", "--force", "-o"]).arg(out).arg(file);
    resave(&mut command, out, RESAVE_LIMIT)
}

const RESAVE_LIMIT: Duration = Duration::from_secs(300);

fn resave(command: &mut Command, out: &Path, limit: Duration) -> Result<String, String> {
    run_logged(command, &out.with_extension("log"), limit).map_err(|reason| format!("kicad-cli sym upgrade {reason}"))?;
    let text = fs::read_to_string(out).map(|text| text.replace("\r\n", "\n")).map_err(|error| format!("{}: {error}", out.display()))?;
    sexpr::parse(&text).map(drop).map_err(|error| format!("{} is cut off: {error:?}", out.display()))?;
    Ok(text)
}

fn run_case(case: &Case, root: &Path) -> Result<Vec<(String, Option<String>)>, String> {
    let dir = root.join("kelvin").join(case.name);
    let pro = prepare(&dir, case.source)?;
    let mut engine = Engine::open(&pro).map_err(|error| error.to_string())?;
    (case.run)(&mut engine)?;
    engine.save().map_err(|error| error.to_string())?;
    let mut compared = Vec::new();
    for file in std::iter::once("Lib.kicad_sym").chain(case.written.iter().copied()) {
        let written = dir.join(file);
        let kelvin = fs::read_to_string(&written).map_err(|error| format!("{}: {error}", written.display()))?;
        let out = root.join("kicad").join(case.name).join(file);
        fs::create_dir_all(out.parent().expect("a file has a parent")).map_err(|error| error.to_string())?;
        let _ = fs::remove_file(&out);
        let expected = kicad_resave(&written, &out)?;
        compared.push((file.to_string(), first_difference(&kelvin, &expected)));
    }
    Ok(compared)
}

pub fn gate() -> ExitCode {
    let root = env::var_os("KELVIN_SYMBOL_EDITOR").map_or_else(|| crate::fs_util::data_dir("symbol-editor/gate"), PathBuf::from);
    let started = Instant::now();
    let (mut equal, mut different, mut failed) = (0, 0, 0);
    for case in CASES {
        match run_case(case, &root) {
            Ok(files) => {
                for (file, difference) in files {
                    match difference {
                        None => equal += 1,
                        Some(difference) => {
                            different += 1;
                            println!("DIFFERENT {}/{file}: {difference}", case.name);
                        }
                    }
                }
            }
            Err(error) => {
                failed += 1;
                println!("FAILED {}: {error}", case.name);
            }
        }
    }
    println!(
        "symbol-edit: {} cases, files equal {equal}, different {different}, cases failed {failed}, {:.0} s",
        CASES.len(),
        started.elapsed().as_secs_f64()
    );
    println!("{}", crate::oracle_run::child_process_line());
    if different == 0 && failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

