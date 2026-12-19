use std::collections::BTreeMap;
use std::fs;
use std::path::Path;
use std::process::ExitCode;

use kelvin_engine::core::{Call, Engine};
use serde_json::{Value, json};

use crate::corpus;

struct Outcome {
    components: usize,
    equivalences: usize,
    compared: usize,
    different: Vec<String>,
}

fn components(engine: &Engine) -> Result<Vec<Value>, String> {
    let list = engine.query("footprint.assignments", &json!({})).map_err(|error| error.to_string())?;
    Ok(list["components"].as_array().cloned().unwrap_or_default())
}

fn run(pro: &Path, name: &str) -> Result<Option<Outcome>, String> {
    let mut engine = Engine::open(pro).map_err(|error| error.to_string())?;
    if engine.design().schematic.is_none() {
        return Ok(None);
    }
    let before = components(&engine)?;
    let text = |component: &Value, key: &str| component[key].as_str().unwrap_or_default().to_string();
    let mut by_value: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for component in &before {
        let (value, footprint) = (text(component, "value"), text(component, "footprint"));
        if footprint.is_empty() || component["missing"] == json!(true) || value.contains(' ') || value.contains('\'') || footprint.contains('\'') {
            continue;
        }
        by_value.entry(value.to_lowercase()).or_default().push(footprint);
    }
    by_value.retain(|_, footprints| footprints.iter().all(|footprint| *footprint == footprints[0]));
    if by_value.len() < 3 {
        return Ok(None);
    }
    let dir = crate::fs_util::data_dir("footprint-assignment/gate").join(name);
    fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
    let equ: String = by_value.iter().map(|(value, footprints)| format!("'{value}'\t'{}'\n", footprints[0])).collect();
    let equ_file = dir.join("test.equ");
    fs::write(&equ_file, &equ).map_err(|error| error.to_string())?;

    let clear: Vec<Value> = before.iter().map(|component| json!({ "reference": text(component, "reference"), "footprint": "" })).collect();
    engine.apply_batch(&[Call { command: "symbol.assign_footprints".into(), args: json!({ "assignments": clear }) }]).map_err(|error| error.to_string())?;
    let cleared = components(&engine)?;
    if cleared.iter().any(|component| !text(component, "footprint").is_empty()) {
        return Err("a footprint is left after the clear".to_string());
    }
    let files = json!({ "equivalence_files": [equ_file.to_string_lossy()] });
    let preview = engine.query("footprint.auto_associate", &files).map_err(|error| error.to_string())?;
    engine.apply_batch(&[Call { command: "symbol.auto_assign_footprints".into(), args: files }]).map_err(|error| error.to_string())?;
    let after = components(&engine)?;
    let applied: Vec<(String, String)> = after.iter().filter(|c| !text(c, "footprint").is_empty()).map(|c| (text(c, "reference"), text(c, "footprint"))).collect();
    let previewed: Vec<(String, String)> = preview["associations"].as_array().into_iter().flatten().map(|a| (text(a, "reference"), text(a, "footprint"))).collect();
    let mut different = Vec::new();
    if applied.iter().collect::<std::collections::BTreeSet<_>>() != previewed.iter().collect() {
        different.push("the preview differs from the applied result".to_string());
    }
    let mut compared = 0;
    for (before, after) in before.iter().zip(&after) {
        let (expected, value) = (text(before, "footprint"), text(before, "value").to_lowercase());
        let wanted = by_value.get(&value).filter(|_| !expected.is_empty() && before["missing"] != json!(true));
        let got = text(after, "footprint");
        match wanted {
            Some(footprints) => {
                compared += 1;
                if got != footprints[0] {
                    different.push(format!("{}: expected {}, got {got:?}", text(before, "reference"), footprints[0]));
                }
            }
            None if !got.is_empty() => different.push(format!("{}: got {got:?} for a value without an equivalence", text(before, "reference"))),
            None => {}
        }
    }
    engine.undo();
    engine.undo();
    let restored = components(&engine)?;
    if restored.iter().zip(&before).any(|(restored, before)| restored["footprint"] != before["footprint"]) {
        different.push("two undos do not restore the footprints".to_string());
    }
    Ok(Some(Outcome { components: before.len(), equivalences: by_value.len(), compared, different }))
}

pub fn gate(args: &[&str]) -> ExitCode {
    let wanted: usize = args.first().and_then(|count| count.parse().ok()).unwrap_or(10);
    let (mut projects, mut compared, mut failed) = (0, 0, 0);
    for pro in corpus(&["kicad_pro"]) {
        if projects == wanted {
            break;
        }
        let name = pro.file_stem().map_or_else(String::new, |stem| stem.to_string_lossy().into_owned());
        match run(&pro, &name) {
            Ok(Some(outcome)) => {
                projects += 1;
                compared += outcome.compared;
                println!(
                    "{name}: components {}, equivalences {}, compared {}, different {}",
                    outcome.components,
                    outcome.equivalences,
                    outcome.compared,
                    outcome.different.len()
                );
                for line in &outcome.different {
                    println!("  {line}");
                }
                failed += usize::from(!outcome.different.is_empty());
            }
            Ok(None) => {}
            Err(error) => println!("{name}: error {error}"),
        }
    }
    println!("projects {projects}, components compared {compared}, projects with a difference {failed}");
    if failed == 0 && projects == wanted { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
