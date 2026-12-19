use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use std::{env, fs};

use kelvin_engine::core::{Call, Engine};
use serde_json::{Value, json};

use crate::core::{Rng, hash};
use crate::oracle_run::non_empty_output;
use crate::pcb::{KICAD, Oracle, run_silently};

const LIBRARIES: [&str; 10] = [
    "Resistor_SMD",
    "Package_SO",
    "Package_DFN_QFN",
    "Connector_PinHeader_2.54mm",
    "Capacitor_THT",
    "Package_BGA",
    "MountingHole",
    "TestPoint",
    "Diode_SMD",
    "Package_TO_SOT_THT",
];

fn stock_root() -> PathBuf {
    crate::kicad_cli::install().join("share/kicad/footprints")
}

fn read(path: &Path) -> Result<String, String> {
    let bytes = fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    Ok(String::from_utf8_lossy(&bytes).replace("\r\n", "\n"))
}

fn sample(stride: usize) -> Vec<PathBuf> {
    let mut chosen = Vec::new();
    for library in LIBRARIES {
        let Ok(entries) = fs::read_dir(stock_root().join(format!("{library}.pretty"))) else { continue };
        let mut files: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|e| e == "kicad_mod")).collect();
        files.sort();
        chosen.extend(files.into_iter().step_by(stride.max(1)));
    }
    chosen
}

fn call(command: &str, args: Value) -> Call {
    Call { command: command.to_string(), args }
}

fn random_call(engine: &Engine, document: &str, rng: &mut Rng) -> Option<Call> {
    let design = engine.design();
    let footprint = design.footprint(design.document(document).ok()?);
    let pads: Vec<String> = footprint.pads.iter().map(|pad| pad.uuid.to_string()).collect();
    let mut children = pads.clone();
    children.extend(footprint.drawings.iter().map(|drawing| drawing.uuid().to_string()));
    children.extend(footprint.fields.iter().map(|field| field.text.uuid.to_string()));
    let offset = |rng: &mut Rng| (rng.below(41) as i64 - 20) * 100_000;
    let some = |rng: &mut Rng, ids: &[String]| -> Vec<String> {
        let mut picked: Vec<String> = (0..1 + rng.below(ids.len().min(3))).map(|_| ids[rng.below(ids.len())].clone()).collect();
        picked.sort();
        picked.dedup();
        picked
    };
    let direction = |rng: &mut Rng| ["left_right", "top_bottom"][rng.below(2)];
    let with_center = |rng: &mut Rng, mut args: Value| {
        if args["ids"].as_array().is_some_and(|ids| ids.len() > 1) {
            args["center"] = json!([offset(rng), offset(rng)]);
        }
        args
    };
    let kind = rng.below(10);
    if (kind > 0 && children.is_empty()) || ((kind == 1 || kind >= 7) && pads.is_empty()) {
        return None;
    }
    Some(match kind {
        0 => call("footprint.place_pad", json!({ "document": document, "at": [offset(rng), offset(rng)] })),
        1 => {
            let prefix = ["", "A"][rng.below(2)];
            call("footprint.renumber_pads", json!({ "ids": some(rng, &pads), "start": 1 + rng.below(3), "prefix": prefix }))
        }
        2 => call("footprint_item.move", json!({ "ids": some(rng, &children), "dx": offset(rng), "dy": offset(rng) })),
        3 => {
            let angle = [90.0, -90.0, 45.0, 30.0][rng.below(4)];
            let args = json!({ "ids": some(rng, &children), "angle": angle });
            call("footprint_item.rotate", with_center(rng, args))
        }
        4 => {
            let args = json!({ "ids": some(rng, &children), "direction": direction(rng) });
            call("footprint_item.flip", with_center(rng, args))
        }
        5 => {
            let args = json!({ "ids": some(rng, &children), "flip": direction(rng) });
            call("footprint_item.mirror", with_center(rng, args))
        }
        6 => call("footprint_item.duplicate", json!({ "ids": some(rng, &children), "dx": offset(rng), "increment": rng.below(2) == 1 })),
        7 => call("footprint_item.delete", json!({ "ids": some(rng, &pads) })),
        8 => call("footprint.push_pad_settings", json!({ "id": pads[rng.below(pads.len())], "same_shape": rng.below(2) == 1 })),
        _ => call("footprint.copy_pad_settings", json!({ "id": pads[rng.below(pads.len())] })),
    })
}

#[derive(Default)]
struct Tally {
    footprints: usize,
    calls: usize,
    refused: BTreeMap<String, usize>,
    unchanged: usize,
    equal: usize,
    reloaded: Vec<String>,
    different: Vec<String>,
    errors: Vec<String>,
}

fn check(source: &Path, dir: &Path, rng: &mut Rng, tally: &mut Tally, oracle: Oracle) -> Result<(), String> {
    let name = source.file_stem().and_then(|stem| stem.to_str()).ok_or("a footprint file name")?.to_string();
    let _ = fs::remove_dir_all(dir);
    let library = dir.join("test.pretty");
    fs::create_dir_all(&library).map_err(|e| e.to_string())?;
    let text = fs::read(source).map_err(|e| e.to_string())?;
    fs::write(library.join(format!("{name}.kicad_mod")), text).map_err(|e| e.to_string())?;
    fs::write(dir.join("p.kicad_pro"), "{}").map_err(|e| e.to_string())?;
    let table = "(fp_lib_table (version 7) (lib (name \"Test\") (type \"KiCad\") (uri \"${KIPRJMOD}/test.pretty\") (options \"\") (descr \"\")))";
    fs::write(dir.join("fp-lib-table"), table).map_err(|e| e.to_string())?;
    let mut engine = Engine::open(&dir.join("p.kicad_pro")).map_err(|e| e.to_string())?;
    let document = format!("Test:{name}");
    engine.apply_batch(&[call("footprint.edit", json!({ "footprint": document }))]).map_err(|e| format!("does not open: {e:?}"))?;
    let mut calls = Vec::new();
    for _ in 0..1 + rng.below(6) {
        let Some(next) = random_call(&engine, &document, rng) else { continue };
        tally.calls += 1;
        let pasted = next.command == "footprint.copy_pad_settings";
        let mut batch = vec![next.clone()];
        if pasted {
            let design = engine.design();
            let footprint = design.footprint(design.document(&document).map_err(|e| e.to_string())?);
            let targets: Vec<String> = footprint.pads.iter().map(|pad| pad.uuid.to_string()).take(2).collect();
            batch.push(call("footprint.apply_pad_settings", json!({ "ids": targets })));
        }
        match engine.apply_batch(&batch) {
            Ok(_) => calls.extend(batch.iter().map(|call| format!("{} {}", call.command, call.args))),
            Err(error) => *tally.refused.entry(format!("{}: {}", next.command, error.error)).or_default() += 1,
        }
    }
    let written = engine.save().map_err(|e| format!("does not save: {e}"))?;
    if written.is_empty() {
        tally.unchanged += 1;
        return Ok(());
    }
    let saved = library.join(format!("{name}.kicad_mod"));
    let ours = read(&saved)?;
    let out = dir.join("kicad.pretty");
    let mut command = (oracle.command)();
    command.args(["fp", "upgrade", "--force", "-o"]).arg(&out).arg(&library);
    run_silently(command, oracle.limit, "kicad-cli fp upgrade")?;
    let upgraded = out.join(format!("{name}.kicad_mod"));
    non_empty_output(&upgraded)?;
    let theirs = read(&upgraded)?;
    let exported = engine.query("footprint.export_file", &json!({ "document": document })).map_err(|e| format!("does not export: {e:?}"))?;
    if exported["text"].as_str() != Some(theirs.as_str()) && ours == theirs {
        tally.different.push(format!("{name}: the text of Export Current Footprint is not the file that KiCad writes"));
        return Ok(());
    }
    if ours == theirs {
        tally.equal += 1;
        return Ok(());
    }
    let line = ours.lines().zip(theirs.lines()).position(|(a, b)| a != b).map_or(0, |line| line + 1);
    let shown = |text: &str| text.lines().nth(line.saturating_sub(1)).unwrap_or_default().trim().to_string();
    let difference = format!("{name}: line {line}: ours {:?}, KiCad {:?}; calls {calls:?}", shown(&ours), shown(&theirs));
    if kelvin_engine::pcb::parse_footprint(&ours).is_ok_and(|footprint| kelvin_engine::pcb::write_footprint(&footprint) == theirs) {
        tally.reloaded.push(difference);
    } else {
        tally.different.push(difference);
    }
    Ok(())
}

pub fn oracle(args: &[&str]) -> ExitCode {
    let numbers: Vec<u64> = args.iter().map(|arg| arg.parse().expect("seed and stride are numbers")).collect();
    let seed = numbers.first().copied().unwrap_or(1);
    let stride = numbers.get(1).map_or(10, |&stride| stride as usize);
    let work = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("fp-edit");
    let mut tally = Tally::default();
    let started = Instant::now();
    for (index, source) in sample(stride).iter().enumerate() {
        let shown = source.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let mut rng = Rng::new(seed ^ hash(&shown));
        tally.footprints += 1;
        if let Err(error) = check(source, &work.join(format!("{index:04}")), &mut rng, &mut tally, KICAD) {
            tally.errors.push(format!("{shown}: {error}"));
        }
    }
    for line in &tally.reloaded {
        println!("RELOADED {line}");
    }
    for line in tally.different.iter().chain(&tally.errors) {
        println!("{line}");
    }
    for (reason, count) in &tally.refused {
        println!("refused {count}: {reason}");
    }
    println!(
        "fp-edit-oracle: footprints {}, calls {} ({} refused), equal {}, equal after a reload {}, unchanged {}, different {}, errors {}; {:.1} s",
        tally.footprints,
        tally.calls,
        tally.refused.values().sum::<usize>(),
        tally.equal,
        tally.reloaded.len(),
        tally.unchanged,
        tally.different.len(),
        tally.errors.len(),
        started.elapsed().as_secs_f64()
    );
    if tally.different.is_empty() && tally.errors.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

