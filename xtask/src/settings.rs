use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use kelvin_engine::project::json;
use kelvin_engine::settings::color_settings::new_color_settings;
use kelvin_engine::settings::common_settings::new_common_settings;
use kelvin_engine::settings::cvpcb_settings::new_cvpcb_settings;
use kelvin_engine::settings::eda_3d_viewer_settings::new_eda_3d_viewer_settings;
use kelvin_engine::settings::eeschema_settings::new_eeschema_settings;
use kelvin_engine::settings::footprint_editor_settings::new_footprint_editor_settings;
use kelvin_engine::settings::gerbview_settings::new_gerbview_settings;
use kelvin_engine::settings::json_settings::JsonSettings;
use kelvin_engine::settings::kicad_settings::new_kicad_settings;
use kelvin_engine::settings::params::Params;
use kelvin_engine::settings::pcb_calculator_settings::new_pcb_calculator_settings;
use kelvin_engine::settings::pcbnew_settings::new_pcbnew_settings;
use kelvin_engine::settings::pl_editor_settings::new_pl_editor_settings;
use kelvin_engine::settings::symbol_editor_settings::new_symbol_editor_settings;
use serde_json::Value;

const SETTINGS_NAMES: [&str; 11] = ["kicad_common", "kicad", "cvpcb", "pcbnew", "eeschema", "symbol_editor", "fpedit", "gerbview", "3d_viewer", "pl_editor", "pcb_calculator"];

#[derive(Default)]
struct Tally {
    found: usize,
    loaded: usize,
    lost_keys: usize,
    changed_values: usize,
    added_keys: usize,
    failures: Vec<String>,
    notes: Vec<String>,
}

pub(crate) fn leaves(value: &Value, path: &str, out: &mut BTreeMap<String, Value>) {
    match value {
        Value::Object(members) if !members.is_empty() => {
            for (key, member) in members {
                leaves(member, &format!("{path}/{key}"), out);
            }
        }
        _ => {
            out.insert(path.to_string(), value.clone());
        }
    }
}

fn settings_files(roots: &[PathBuf]) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending: Vec<PathBuf> = roots.to_vec();
    while let Some(dir) = pending.pop() {
        let Ok(entries) = fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().is_some_and(|ext| ext == "json") && is_settings_file(&path) {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn is_color_theme(path: &Path) -> bool {
    path.parent().and_then(Path::file_name).is_some_and(|name| name == "colors")
}

fn is_settings_file(path: &Path) -> bool {
    let stem = path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    is_color_theme(path) || SETTINGS_NAMES.contains(&stem.as_str())
}

fn check<T: Params + Default>(make: &dyn Fn() -> JsonSettings<T>, original: &Value, scratch: &Path, tally: &mut Tally, file: &Path) {
    let mut settings = make();
    match settings.load_from_file(Some(scratch)) {
        Ok(()) => tally.loaded += 1,
        Err(error) => {
            tally.failures.push(format!("{}: {error}", file.display()));
            return;
        }
    }
    settings.save_to_file(Some(scratch), true);
    let saved_path = scratch.join(format!("{}.json", settings.filename));
    let Ok(saved) = fs::read_to_string(&saved_path).map_err(|e| e.to_string()).and_then(|text| json::parse(&text).map_err(|e| e.to_string())) else {
        tally.failures.push(format!("{}: the saved file does not read back", file.display()));
        return;
    };
    let (mut before, mut after) = (BTreeMap::new(), BTreeMap::new());
    leaves(original, "", &mut before);
    leaves(&saved, "", &mut after);
    for (path, value) in &before {
        match after.get(path) {
            None => {
                tally.lost_keys += 1;
                tally.failures.push(format!("{}: key {path} lost", file.display()));
            }
            Some(kept) if kept != value && path != "/meta/version" => {
                tally.changed_values += 1;
                tally.notes.push(format!("{}: {path} {value} -> {kept}", file.display()));
            }
            Some(_) => {}
        }
    }
    for path in after.keys().filter(|path| !before.contains_key(*path)) {
        tally.added_keys += 1;
        tally.notes.push(format!("{}: {path} added", file.display()));
    }
}

pub fn corpus() -> ExitCode {
    let scratch_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("settings-work");
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let mut roots = vec![ref_root.join("qa")];
    if let Some(appdata) = env::var_os("APPDATA") {
        roots.push(PathBuf::from(appdata).join("kicad"));
    }
    roots.push(crate::kicad_cli::install());

    let _ = fs::remove_dir_all(&scratch_root);
    let mut tallies: BTreeMap<String, Tally> = BTreeMap::new();
    for (index, file) in settings_files(&roots).iter().enumerate() {
        let stem = file.file_stem().expect("a file has a stem").to_string_lossy().into_owned();
        let kind = if is_color_theme(file) { "colors".to_string() } else { stem.clone() };
        let tally = tallies.entry(kind.clone()).or_default();
        tally.found += 1;
        let scratch = scratch_root.join(index.to_string());
        fs::create_dir_all(&scratch).expect("the scratch directory is creatable");
        let Ok(text) = fs::read_to_string(file) else {
            tally.failures.push(format!("{}: not UTF-8", file.display()));
            continue;
        };
        let Ok(original) = json::parse(&text) else {
            tally.failures.push(format!("{}: not JSON", file.display()));
            continue;
        };
        fs::write(scratch.join(format!("{stem}.json")), &text).expect("the scratch copy is writable");
        match kind.as_str() {
            "colors" => {
                let stem_path = scratch.join(&stem).to_string_lossy().into_owned();
                check(&|| new_color_settings(&stem_path, true), &original, &scratch, tally, file);
            }
            "kicad_common" => check(&new_common_settings, &original, &scratch, tally, file),
            "kicad" => check(&new_kicad_settings, &original, &scratch, tally, file),
            "cvpcb" => check(&new_cvpcb_settings, &original, &scratch, tally, file),
            "pcbnew" => check(&new_pcbnew_settings, &original, &scratch, tally, file),
            "eeschema" => check(&new_eeschema_settings, &original, &scratch, tally, file),
            "symbol_editor" => check(&new_symbol_editor_settings, &original, &scratch, tally, file),
            "fpedit" => check(&new_footprint_editor_settings, &original, &scratch, tally, file),
            "gerbview" => check(&new_gerbview_settings, &original, &scratch, tally, file),
            "3d_viewer" => check(&new_eda_3d_viewer_settings, &original, &scratch, tally, file),
            "pl_editor" => check(&new_pl_editor_settings, &original, &scratch, tally, file),
            "pcb_calculator" => check(&new_pcb_calculator_settings, &original, &scratch, tally, file),
            _ => unreachable!("is_settings_file admits only known names"),
        }
    }

    let mut ok = true;
    for (kind, tally) in &tallies {
        println!("{kind}: found {}, loaded {}, keys lost {}, values changed {}, keys added {}", tally.found, tally.loaded, tally.lost_keys, tally.changed_values, tally.added_keys);
        for note in &tally.notes {
            println!("  changed {note}");
        }
        for failure in &tally.failures {
            println!("  FAIL {failure}");
            ok = false;
        }
    }
    let found: usize = tallies.values().map(|tally| tally.found).sum();
    println!("total settings files: {found}");
    if ok { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
