use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use std::{env, fs};

use kelvin_engine::core::{Call, DocId, Engine};
use kelvin_engine::pcb::board::Board;
use kelvin_engine::pcb::zone::Zone;
use kelvin_engine::pcb::text::FieldId;
use serde_json::{Value, json};

fn reports(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            reports(&path, found);
        } else if path.extension().is_some_and(|e| e == "json") {
            found.push(path);
        }
    }
}

const UNCHECKED: [&str; 7] =
    ["update_sheetname", "update_sheetfile", "update_units", "exclude_from_pos_files", "blank", "add_net", "remove_net"];

enum Outcome {
    NoOp,
    Unchecked(BTreeMap<String, usize>),
    Changed(String),
    Failed(String),
}

fn compared_fields(board: &Board, uuid: &str) -> Option<BTreeMap<String, String>> {
    let footprint = board.footprints.iter().find(|footprint| footprint.uuid.to_string() == uuid)?;
    Some(
        footprint
            .fields
            .iter()
            .filter(|field| !matches!(field.id, FieldId::Reference | FieldId::Value))
            .map(|field| (field.name(), field.text.base.text.clone()))
            .filter(|(name, text)| !(name == "Datasheet" && (text.is_empty() || text == "~")))
            .collect(),
    )
}

fn update(board: &Path) -> Outcome {
    let mut engine = match Engine::open(board) {
        Ok(engine) => engine,
        Err(error) => return Outcome::Failed(format!("does not open: {error}")),
    };
    if engine.design().schematic.is_none() {
        return Outcome::Failed("the schematic does not load".to_string());
    }
    let before = engine.design().pcb().clone();
    let text_before = engine.design().render(DocId::Board);
    let call = Call { command: "board.update_from_schematic".to_string(), args: json!({}) };
    let applied = match engine.apply_batch(&[call]) {
        Ok(applied) => applied,
        Err(error) => return Outcome::Failed(format!("the update fails: {error:?}")),
    };
    if applied.diff.is_empty() && engine.design().render(DocId::Board) == text_before {
        return Outcome::NoOp;
    }
    let after = engine.design().pcb();
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    for row in applied.output[0]["report"].as_array().into_iter().flatten().filter(|row| row["severity"] == "action") {
        let kind = row["kind"].as_str().unwrap_or_default();
        let uuid = row["uuid"].as_str().unwrap_or_default();
        let blank_datasheet = kind == "update_fields" && compared_fields(&before, uuid).is_some_and(|old| Some(old) == compared_fields(after, uuid));
        let unconnected = |side: &str| row[side].as_str().is_some_and(|net| net.starts_with("unconnected-"));
        let renamed_unconnected = kind == "reconnect_pad" && unconnected("old") && unconnected("new");
        if !UNCHECKED.contains(&kind) && !blank_datasheet && !renamed_unconnected {
            return Outcome::Changed(format!("{kind} {:?}: {}", row["reference"].as_str().unwrap_or_default(), row["message"].as_str().unwrap_or_default()));
        }
        let shown = if blank_datasheet {
            "update_fields (a blank datasheet)"
        } else if renamed_unconnected {
            "reconnect_pad (an unconnected- name)"
        } else {
            kind
        };
        *kinds.entry(shown.to_string()).or_default() += 1;
    }
    let teardrop = |board: &Board, id: &str| board.zones.iter().find(|zone| zone.uuid.to_string() == id && zone.is_teardrop_area()).cloned();
    let added: Vec<_> = applied.diff.added.iter().filter(|change| teardrop(after, &change.id).is_none()).collect();
    let removed: Vec<_> = applied.diff.removed.iter().filter(|change| teardrop(&before, &change.id).is_none()).collect();
    if !added.is_empty() || !removed.is_empty() {
        return Outcome::Changed(format!("{} added, {} removed without a report row", added.len(), removed.len()));
    }
    let mut old_zones: Vec<_> = applied.diff.removed.iter().filter_map(|change| teardrop(&before, &change.id)).collect();
    let new_zones: Vec<_> = applied.diff.added.iter().filter_map(|change| teardrop(after, &change.id)).collect();
    let as_rebuilt = |old: &Zone, zone: &Zone| {
        let mut same = old.clone();
        same.uuid = zone.uuid;
        same.priority = zone.priority;
        if same.name.starts_with("$teardrop_") && zone.name.is_empty() {
            same.name.clear();
        }
        same
    };
    for zone in &new_zones {
        let partner = old_zones.iter().position(|old| as_rebuilt(old, zone) == *zone);
        match partner {
            Some(at) => {
                old_zones.remove(at);
            }
            None => {
                let shown = format!("{zone:?}");
                let nearest = old_zones.iter().find(|old| old.net == zone.net).map(|old| format!("{:?}", as_rebuilt(old, zone)));
                let difference = nearest.as_deref().and_then(|old| old.split(", ").zip(shown.split(", ")).find(|(old, new)| old != new)).map(|(old, new)| format!(": {old} became {new}")).unwrap_or_default();
                return Outcome::Changed(format!("a teardrop zone on net {} has no equal zone that the update removed{difference}", zone.net));
            }
        }
    }
    if !old_zones.is_empty() {
        return Outcome::Changed(format!("{} removed teardrop zones have no equal zone that the update added", old_zones.len()));
    }
    if !new_zones.is_empty() {
        *kinds.entry("teardrop zones rebuilt, equal but for the identifier (BOARD_COMMIT::Push)".to_string()).or_default() += new_zones.len();
    }
    Outcome::Unchecked(kinds)
}

fn violations(engine: &Engine, schematic: &Path) -> Result<Vec<(kelvin_engine::pcb::drc::code::DrcCode, String)>, String> {
    let netlist = kelvin_engine::pcb::drc::job::schematic_netlist(schematic)?;
    Ok(kelvin_engine::pcb::drc::schematic_parity::test_netlist(engine.design().pcb(), &netlist).into_iter().map(|violation| (violation.code, violation.message)).collect())
}

fn repair(board: &Path) -> Result<(usize, Vec<String>), String> {
    let mut engine = Engine::open(board).map_err(|error| format!("does not open: {error}"))?;
    let schematic = board.with_extension("kicad_sch");
    let before = violations(&engine, &schematic)?.len();
    let call = Call { command: "board.update_from_schematic".to_string(), args: json!({ "delete_extra_footprints": true }) };
    engine.apply_batch(&[call]).map_err(|error| format!("the update fails: {error:?}"))?;
    let mut left: BTreeMap<String, (usize, String)> = BTreeMap::new();
    for (code, message) in violations(&engine, &schematic)? {
        left.entry(format!("{code:?}")).or_insert((0, message)).0 += 1;
    }
    Ok((before, left.into_iter().map(|(code, (count, message))| format!("{code} {count} ({message})")).collect()))
}

pub fn compare(args: &[&str]) -> ExitCode {
    let filter = args.first().copied();
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let store = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("drc");
    let mut found = Vec::new();
    reports(&store, &mut found);
    found.sort();
    let (mut no_op_count, mut unchecked_count, mut with_parity, mut without_schematic) = (0, 0, 0, 0);
    let mut unchecked_kinds: BTreeMap<String, usize> = BTreeMap::new();
    let (mut changed, mut failed) = (Vec::new(), Vec::new());
    let (mut repaired, mut repair_left, mut repair_failed, mut repair_before) = (0, Vec::new(), Vec::new(), 0);
    let started = Instant::now();
    for report in found {
        let relative = report.strip_prefix(&store).expect("a report under the store").with_extension("kicad_pcb");
        let name = relative.to_string_lossy().replace('\\', "/");
        if filter.is_some_and(|filter| !name.contains(filter)) {
            continue;
        }
        let board = ref_root.join(&relative);
        if !board.with_extension("kicad_pro").is_file() || !board.with_extension("kicad_sch").is_file() {
            without_schematic += 1;
            continue;
        }
        let parity = fs::read_to_string(&report)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|json| json["schematic_parity"].as_array().map(Vec::len));
        match parity {
            Some(0) => {}
            Some(count) => {
                with_parity += 1;
                match repair(&board) {
                    Ok((before, left)) if left.is_empty() => {
                        repaired += 1;
                        repair_before += before.max(count);
                    }
                    Ok((before, left)) => repair_left.push(format!("{name}: {before} before, left {}", left.join(", "))),
                    Err(reason) => repair_failed.push(format!("{name}: {reason}")),
                }
                continue;
            }
            None => {
                failed.push(format!("{name}: the report has no schematic_parity list"));
                continue;
            }
        }
        match update(&board) {
            Outcome::NoOp => no_op_count += 1,
            Outcome::Unchecked(kinds) => {
                unchecked_count += 1;
                for (kind, count) in kinds {
                    *unchecked_kinds.entry(kind).or_default() += count;
                }
            }
            Outcome::Changed(reason) => changed.push(format!("{name}: {reason}")),
            Outcome::Failed(reason) => failed.push(format!("{name}: {reason}")),
        }
    }
    println!("sync-compare repair: {repaired} of {with_parity} boards with parity violations have none after the update with the extra footprints deleted ({repair_before} violations repaired), {} keep some, {} failed", repair_left.len(), repair_failed.len());
    for line in repair_left.iter().chain(&repair_failed) {
        println!("  {line}");
    }
    for line in changed.iter().chain(&failed) {
        println!("{line}");
    }
    let kinds: Vec<String> = unchecked_kinds.iter().map(|(kind, count)| format!("{kind} {count}")).collect();
    println!(
        "sync-compare no-op: {no_op_count} unchanged, {unchecked_count} changed only where parity does not check ({}), \
         {} changed where it checks, {} failed; {with_parity} with parity violations and {without_schematic} without a \
         schematic skipped; {:.1} s",
        kinds.join(", "),
        changed.len(),
        failed.len(),
        started.elapsed().as_secs_f64()
    );
    if changed.is_empty() && failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

const EDIT_LIMIT: std::time::Duration = std::time::Duration::from_secs(900);

fn kicad_parity(board: &Path) -> Result<Vec<String>, String> {
    let out = board.with_file_name("kelvin-parity.json");
    let _ = fs::remove_file(&out);
    let mut command = crate::kicad_cli::command();
    command.args(["pcb", "drc", "--format", "json", "--severity-all", "--schematic-parity", "--output"]).arg(&out).arg(board);
    command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
    crate::oracle_run::run_oracle_writing(&mut command, EDIT_LIMIT, &out).map_err(|reason| format!("kicad-cli pcb drc: {reason}"))?;
    let report: Value = serde_json::from_str(&fs::read_to_string(&out).unwrap_or_default()).map_err(|error| format!("the DRC report is not JSON: {error}"))?;
    Ok(report["schematic_parity"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| format!("{} ({})", row["type"].as_str().unwrap_or("?"), row["description"].as_str().unwrap_or_default()))
        .collect())
}

fn edit_then_update(source: &Path, work: &Path) -> Result<(usize, Vec<String>), String> {
    let _ = fs::remove_dir_all(work);
    crate::fs_util::copy_tree(source.parent().expect("a board lies in a folder"), work).map_err(|error| format!("copy: {error}"))?;
    let board = work.join(source.file_name().expect("a board has a name"));
    let mut engine = Engine::open(&board).map_err(|error| format!("does not open: {error}"))?;
    let mut references: Vec<String> = engine.design().pcb().footprints.iter().map(|footprint| footprint.reference().to_string()).filter(|reference| !reference.is_empty() && !reference.starts_with('#')).collect();
    references.sort();
    references.dedup();
    let edits: Vec<Value> = references.iter().take(2).map(|reference| json!({ "reference": reference, "field": "Value", "value": format!("kelvin-{reference}") })).collect();
    if edits.is_empty() {
        return Err("the board has no footprint with a reference".to_string());
    }
    engine.apply_batch(&[Call { command: "symbol.set_fields".to_string(), args: json!({ "edits": edits }) }]).map_err(|error| format!("the edit fails: {error:?}"))?;
    engine.save().map_err(|error| format!("save after the edit: {error:?}"))?;
    let seen = kicad_parity(&board)?.len();
    engine.apply_batch(&[Call { command: "board.update_from_schematic".to_string(), args: json!({}) }]).map_err(|error| format!("the update fails: {error:?}"))?;
    engine.save().map_err(|error| format!("save after the update: {error:?}"))?;
    Ok((seen, kicad_parity(&board)?))
}

pub fn edit_compare(args: &[&str]) -> ExitCode {
    let filter = args.first().copied();
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let store = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("drc");
    let mut found = Vec::new();
    reports(&store, &mut found);
    found.sort();
    let (mut passed, mut failures) = (0, Vec::new());
    let started = Instant::now();
    for report in found {
        let relative = report.strip_prefix(&store).expect("a report under the store").with_extension("kicad_pcb");
        let name = relative.to_string_lossy().replace('\\', "/");
        let board = ref_root.join(&relative);
        if filter.is_some_and(|filter| !name.contains(filter)) || !board.with_extension("kicad_sch").is_file() {
            continue;
        }
        let parity = fs::read_to_string(&report).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok()).and_then(|json| json["schematic_parity"].as_array().map(Vec::len));
        if parity != Some(0) {
            continue;
        }
        let work = env::temp_dir().join("kelvin-sync-edit").join(name.replace(['/', ' '], "_"));
        match edit_then_update(&board, &work) {
            Ok((seen, left)) if seen > 0 && left.is_empty() => {
                passed += 1;
                println!("{name}: KiCad saw {seen} parity rows after the schematic edit and none after Kelvin's update");
            }
            Ok((0, _)) => failures.push(format!("{name}: KiCad saw no parity row after the schematic edit")),
            Ok((_, left)) => failures.push(format!("{name}: KiCad still reports {}", left.join(", "))),
            Err(reason) => failures.push(format!("{name}: {reason}")),
        }
        let _ = fs::remove_dir_all(&work);
    }
    for line in &failures {
        println!("{line}");
    }
    println!("sync-edit: {passed} boards in parity after an edit and Kelvin's update, {} failed; {:.1} s", failures.len(), started.elapsed().as_secs_f64());
    if failures.is_empty() && passed > 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
