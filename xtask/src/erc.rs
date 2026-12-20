use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use kelvin_engine::jobs::{RPT_SEVERITY_ERROR, RPT_SEVERITY_EXCLUSION, RPT_SEVERITY_WARNING};
use kelvin_engine::sch::erc::describe::Units;
use serde_json::Value;

type Key = (String, String, String, bool, Vec<(String, String, String, String)>);

const KNOWN_DIFFERENT: [&str; 1] = ["qa/data/eeschema/erc_test_dynamic_power_symbol_subsheet.kicad_sch"];

pub(crate) const POINTER_ORDER_TYPES: [&str; 7] = [
    "different_unit_net",
    "no_connect_connected",
    "pin_not_connected",
    "net_not_bus_member",
    "multiple_net_names",
    "power_pin_not_driven",
    "wire_dangling",
];

type PointerKey = (String, String, String, bool, usize);

fn pointer_key(v: &Key) -> Option<PointerKey> {
    POINTER_ORDER_TYPES.contains(&v.0.as_str()).then(|| (v.0.clone(), v.1.clone(), v.2.clone(), v.3, v.4.len()))
}

struct SheetDifference {
    path: String,
    one_side_only: bool,
    kicad: Vec<Key>,
    kelvin: Vec<Key>,
}

impl SheetDifference {
    fn lines(&self) -> Vec<String> {
        let mut out = Vec::new();
        if self.one_side_only {
            out.push(format!("sheet {} is on one side only", self.path));
        }
        out.extend(self.kicad.iter().map(|v| format!("only kicad  {}: {}", self.path, show(v))));
        out.extend(self.kelvin.iter().map(|v| format!("only kelvin {}: {}", self.path, show(v))));
        out
    }
}

fn is_pointer_order(differences: &[SheetDifference]) -> bool {
    let keys = |side: fn(&SheetDifference) -> &Vec<Key>| -> Option<Vec<PointerKey>> {
        let mut keys = differences.iter().flat_map(side).map(pointer_key).collect::<Option<Vec<_>>>()?;
        keys.sort();
        Some(keys)
    };
    differences.iter().all(|d| !d.one_side_only) && keys(|d| &d.kicad).is_some_and(|kicad| keys(|d| &d.kelvin) == Some(kicad))
}

#[derive(Default)]
struct Tally {
    equal: usize,
    pointer_order: Vec<(String, Vec<String>)>,
    different: Vec<(String, Vec<String>)>,
    known_different: Vec<(String, Vec<String>)>,
    oracle_unreadable: Vec<String>,
    kelvin_failed: Vec<(String, String)>,
    expected_types: BTreeMap<String, usize>,
    written_types: BTreeMap<String, usize>,
}

pub(crate) fn report_differences(expected: &Value, written: &Value, work: &Path) -> Vec<String> {
    let masks = Masks::new(work);
    let stored = stored_uuids(work);
    let differences = differences(&sheets(expected, &masks, &stored), &sheets(written, &masks, &stored));
    if is_pointer_order(&differences) {
        return Vec::new();
    }
    differences.iter().flat_map(SheetDifference::lines).collect()
}

pub fn compare(args: &[&str]) -> ExitCode {
    let filter = args.first().copied();
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set")).join("kicad");
    let oracle_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set"));
    let work = oracle_root.join("erc-work").join(super::run_name("gate"));
    let masks = Masks::new(&oracle_root);
    let mut tally = Tally::default();
    let mut without_oracle = Vec::new();
    let mut refused = Vec::new();
    for design in super::corpus(&["kicad_sch"]) {
        let relative = design.strip_prefix(&ref_root).expect("corpus files are under the reference root");
        let name = relative.to_string_lossy().replace('\\', "/");
        if filter.is_some_and(|f| !name.contains(f)) {
            continue;
        }
        let oracle = oracle_root.join("erc").join(relative).with_extension("json");
        let Ok(text) = fs::read_to_string(&oracle) else {
            if crate::oracle_run::kicad_refuses(&design) {
                refused.push(name);
            } else {
                without_oracle.push(name);
            }
            continue;
        };
        let Ok(expected) = serde_json::from_str::<Value>(&text) else {
            tally.oracle_unreadable.push(name);
            continue;
        };
        copy_project(&design, &work);
        let severities = RPT_SEVERITY_ERROR | RPT_SEVERITY_WARNING | RPT_SEVERITY_EXCLUSION;
        let file = work.join(design.file_name().expect("a design file has a name"));
        let written = match kelvin_engine::sch::erc::json_report_file(&file, severities, Units::Mm) {
            Ok(text) => serde_json::from_str::<Value>(&text).expect("Kelvin writes valid JSON"),
            Err(error) => {
                tally.kelvin_failed.push((name, error));
                continue;
            }
        };
        let stored = stored_uuids(&work);
        let expected = sheets(&expected, &masks, &stored);
        let written = sheets(&written, &masks, &stored);
        for (side, counts) in [(&expected, &mut tally.expected_types), (&written, &mut tally.written_types)] {
            for violation in side.values().flatten() {
                *counts.entry(violation.0.clone()).or_default() += 1;
            }
        }
        let differences = differences(&expected, &written);
        let lines: Vec<String> = differences.iter().flat_map(SheetDifference::lines).collect();
        if lines.is_empty() {
            tally.equal += 1;
        } else if is_pointer_order(&differences) || equals_a_proof_run(&oracle_root, &name, &written, &stored) {
            tally.pointer_order.push((name, lines));
        } else if KNOWN_DIFFERENT.contains(&name.as_str()) {
            tally.known_different.push((name, lines));
        } else {
            tally.different.push((name, lines));
        }
    }
    let _ = fs::remove_dir_all(&work);
    println!(
        "erc: equal {}, equal apart from KiCad's pointer order {}, different {}, known different {}, kelvin failed {}, oracle unreadable {}, no oracle {}, refused by KiCad as expected {}",
        tally.equal,
        tally.pointer_order.len(),
        tally.different.len(),
        tally.known_different.len(),
        tally.kelvin_failed.len(),
        tally.oracle_unreadable.len(),
        without_oracle.len(),
        refused.len()
    );
    println!("violations per type (kicad / kelvin):");
    let mut types: Vec<&String> = tally.expected_types.keys().chain(tally.written_types.keys()).collect();
    types.sort();
    types.dedup();
    for kind in types {
        let count = |counts: &BTreeMap<String, usize>| counts.get(kind).copied().unwrap_or(0);
        let (expected, written) = (count(&tally.expected_types), count(&tally.written_types));
        let mark = if expected == written { ' ' } else { '*' };
        println!("  {mark} {kind:28} {expected:7} {written:7}");
    }
    let mut all = String::new();
    for (name, differences) in tally.different.iter().chain(&tally.known_different) {
        let known = KNOWN_DIFFERENT.contains(&name.as_str());
        println!("{} {name}: {} differences", if known { "KNOWN DIFFERENT (own ledger row)" } else { "DIFF" }, differences.len());
        for difference in differences.iter().take(3) {
            println!("    {difference}");
        }
        for difference in differences {
            all.push_str(&format!("{name}\t{difference}\n"));
        }
    }
    let all_path = oracle_root.join("erc-work").join(super::run_name("differences") + ".txt");
    fs::write(&all_path, all).expect("write the difference list");
    println!("every difference: {}", all_path.display());
    let mut pointer_order = String::new();
    for (name, differences) in &tally.pointer_order {
        println!("POINTER ORDER {name}: {} differences", differences.len());
        for difference in differences {
            pointer_order.push_str(&format!("{name}\t{difference}\n"));
        }
    }
    let pointer_path = oracle_root.join("erc-work").join(super::run_name("pointer-order") + ".txt");
    fs::write(&pointer_path, pointer_order).expect("write the pointer-order list");
    println!("pointer-order differences: {}", pointer_path.display());
    for (name, error) in &tally.kelvin_failed {
        println!("KELVIN {name}: {error}");
    }
    for name in &tally.oracle_unreadable {
        println!("ORACLE UNREADABLE {name}");
    }
    for name in &without_oracle {
        println!("NO ORACLE (a failure: the oracle process did not give a report) {name}");
    }
    for name in &refused {
        println!("REFUSED BY KICAD (exit code 3, as expected) {name}");
    }
    let oracle_failed = !without_oracle.is_empty() || !tally.oracle_unreadable.is_empty();
    if tally.different.is_empty() && tally.kelvin_failed.is_empty() && !oracle_failed { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn equals_a_proof_run(oracle_root: &Path, name: &str, written: &BTreeMap<String, Vec<Key>>, stored: &HashSet<String>) -> bool {
    let masks = Masks::new(oracle_root);
    let keep = oracle_root.join("erc-work").join("pointer-proof").join(name.replace('/', "_"));
    let Ok(entries) = fs::read_dir(keep) else { return false };
    let runs: Vec<BTreeMap<String, Vec<Key>>> = entries
        .flatten()
        .filter(|entry| entry.path().extension().is_some_and(|extension| extension == "json"))
        .filter_map(|entry| fs::read_to_string(entry.path()).ok())
        .filter_map(|text| serde_json::from_str::<Value>(&text).ok())
        .map(|run| sheets(&run, &masks, stored))
        .collect();
    let types: BTreeSet<&str> = runs.iter().chain(std::iter::once(written)).flat_map(|side| side.values().flatten()).map(|v| v.0.as_str()).collect();
    !runs.is_empty() && types.iter().all(|kind| runs.iter().any(|run| differences(&of_type(run, kind), &of_type(written, kind)).is_empty()))
}

fn of_type(side: &BTreeMap<String, Vec<Key>>, kind: &str) -> BTreeMap<String, Vec<Key>> {
    side.iter().map(|(path, violations)| (path.clone(), violations.iter().filter(|v| v.0 == kind).cloned().collect())).collect()
}

const UNREAD_EXTENSIONS: [&str; 18] =
    ["kicad_pcb", "step", "stp", "wrl", "gbr", "drl", "png", "jpg", "jpeg", "pdf", "svg", "zip", "gz", "7z", "ps", "dxf", "idf", "emn"];

fn copy_project(design: &Path, work: &Path) {
    let _ = fs::remove_dir_all(work);
    fs::create_dir_all(work).expect("create work directory");
    let project_dir = design.parent().expect("a file has a directory");
    for entry in fs::read_dir(project_dir).expect("read project directory").flatten() {
        if entry.path().is_file() && is_copied(&entry.path()) {
            fs::copy(entry.path(), work.join(entry.file_name())).expect("copy project file");
        }
    }
    for name in referenced_subdirectories(project_dir) {
        copy_dir(&project_dir.join(&name), &work.join(&name));
    }
}

fn is_copied(file: &Path) -> bool {
    let unread = file.extension().and_then(|e| e.to_str()).is_some_and(|e| UNREAD_EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()));
    !unread && !file.file_name().is_some_and(|name| name.to_string_lossy().starts_with('~'))
}

pub(crate) fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("create work directory");
    for entry in fs::read_dir(from).expect("read project subdirectory").flatten() {
        let path = entry.path();
        if path.is_file() && is_copied(&path) {
            fs::copy(&path, to.join(entry.file_name())).expect("copy project file");
        } else if path.is_dir() {
            copy_dir(&path, &to.join(entry.file_name()));
        }
    }
}

pub(crate) fn referenced_subdirectories(project_dir: &Path) -> Vec<std::ffi::OsString> {
    let entries: Vec<fs::DirEntry> = fs::read_dir(project_dir).expect("read project directory").flatten().collect();
    let names: Vec<std::ffi::OsString> = entries.iter().filter(|e| e.path().is_dir()).map(fs::DirEntry::file_name).collect();
    if names.is_empty() {
        return names;
    }
    let texts: Vec<String> = entries
        .iter()
        .map(fs::DirEntry::path)
        .filter(|path| {
            path.is_file()
                && (path.extension().is_some_and(|e| e == "kicad_sch" || e == "kicad_pro")
                    || path.file_name().is_some_and(|n| n == "sym-lib-table" || n == "fp-lib-table"))
        })
        .filter_map(|path| fs::read_to_string(path).ok())
        .collect();
    names
        .into_iter()
        .filter(|name| {
            let name = name.to_string_lossy();
            let forms = [format!("{name}/"), format!("/{name}"), format!("{name}\\\\"), format!("\\\\{name}")];
            texts.iter().any(|text| forms.iter().any(|form| text.contains(form.as_str())))
        })
        .collect()
}

fn copies_subdirectories(design: &Path) -> bool {
    !referenced_subdirectories(design.parent().expect("a file has a directory")).is_empty()
}

pub fn oracle(args: &[&str]) -> ExitCode {
    let filter = args.first().copied();
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set")).join("kicad");
    let oracle_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set"));
    let work = oracle_root.join("erc-work").join(super::run_name("oracle"));
    let (mut stored, mut failed) = (0, Vec::new());
    for design in super::corpus(&["kicad_sch"]) {
        let relative = design.strip_prefix(&ref_root).expect("corpus files are under the reference root");
        let name = relative.to_string_lossy().replace('\\', "/");
        if filter.is_some_and(|f| !name.contains(f)) || !copies_subdirectories(&design) {
            continue;
        }
        let out = oracle_root.join("erc").join(relative).with_extension("json");
        let former = oracle_root.join("erc-work").join("top-level-oracle").join(relative).with_extension("json");
        if out.exists() && !former.exists() {
            fs::create_dir_all(former.parent().expect("a file has a directory")).expect("create the former-oracle directory");
            fs::rename(&out, &former).expect("move the former oracle file");
        }
        copy_project(&design, &work);
        let fresh = work.join("erc.json");
        let mut command = crate::kicad_cli::command();
        command.args(["sch", "erc", "--format", "json", "--severity-all", "--output"]).arg(&fresh);
        command.arg(work.join(design.file_name().expect("a design file has a name")));
        command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        match super::store_oracle_report(&mut command, std::time::Duration::from_secs(900), &fresh, &out) {
            Ok(()) => {
                stored += 1;
                println!("stored {name}");
            }
            Err(reason) => {
                eprintln!("FAIL {name}: {reason}");
                failed.push(name);
            }
        }
    }
    let _ = fs::remove_dir_all(&work);
    println!("erc-oracle: stored {stored}, failed {}", failed.len());
    for name in &failed {
        println!("FAIL {name}");
    }
    if failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

struct Masks {
    oracle_work: [String; 2],
    kelvin_work: Vec<String>,
}

impl Masks {
    fn new(oracle_root: &Path) -> Masks {
        let kelvin_work = ["gate-", "proof-", "oracle-", "gate", "proof", "oracle"]
            .iter()
            .flat_map(|dir| {
                let display = oracle_root.join("erc-work").join(dir).display().to_string();
                [display.replace('/', "\\"), display.replace('\\', "/")]
            })
            .collect();
        let oracle_work = oracle_root.join("work-erc-").display().to_string();
        Masks { oracle_work: [oracle_work.replace('/', "\\"), oracle_work.replace('\\', "/")], kelvin_work }
    }

    fn apply(&self, text: &str) -> String {
        let mut text = text.to_string();
        for prefix in &self.oracle_work {
            while let Some(start) = text.find(prefix.as_str()) {
                let digits = text[start + prefix.len()..].chars().take_while(char::is_ascii_digit).count();
                text.replace_range(start..start + prefix.len() + digits, "<WORK>");
            }
        }
        for work in &self.kelvin_work {
            if work.ends_with('-') {
                while let Some(start) = text.find(work.as_str()) {
                    let digits = text[start + work.len()..].chars().take_while(char::is_ascii_digit).count();
                    text.replace_range(start..start + work.len() + digits, "<WORK>");
                }
            } else {
                text = text.replace(work.as_str(), "<WORK>");
            }
        }
        text
    }
}

fn stored_uuids(work: &Path) -> HashSet<String> {
    let mut out = HashSet::new();
    for entry in fs::read_dir(work).expect("read work directory").flatten() {
        let path = entry.path();
        if path.is_dir() {
            out.extend(stored_uuids(&path));
        } else if path.extension().is_some_and(|e| e == "kicad_sch")
            && let Ok(text) = fs::read_to_string(&path)
        {
            out.extend(text.split(|c: char| !(c.is_ascii_hexdigit() || c == '-')).filter(|t| is_uuid(t)).map(str::to_lowercase));
        }
    }
    out
}

fn is_uuid(text: &str) -> bool {
    text.len() == 36 && text.char_indices().all(|(i, c)| if matches!(i, 8 | 13 | 18 | 23) { c == '-' } else { c.is_ascii_hexdigit() })
}

fn mask_random(uuid: &str, stored: &HashSet<String>) -> String {
    if is_uuid(uuid) && !stored.contains(uuid) { "<RANDOM>".to_string() } else { uuid.to_string() }
}

fn sheets(report: &Value, masks: &Masks, stored: &HashSet<String>) -> BTreeMap<String, Vec<Key>> {
    let mut out = BTreeMap::new();
    for sheet in report["sheets"].as_array().into_iter().flatten() {
        let mut violations: Vec<Key> = sheet["violations"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|v| {
                let text = |value: &Value| masks.apply(value.as_str().unwrap_or(""));
                let items = v["items"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|item| {
                        let description = text(&item["description"]);
                        let uuid = if description.starts_with("Field ") {
                            "<FIELD>".to_string()
                        } else {
                            mask_random(&text(&item["uuid"]), stored)
                        };
                        (description, uuid, item["pos"]["x"].to_string(), item["pos"]["y"].to_string())
                    })
                    .collect();
                (text(&v["type"]), text(&v["severity"]), text(&v["description"]), v["excluded"].as_bool().unwrap_or(false), items)
            })
            .collect();
        violations.sort();
        let path = sheet["uuid_path"].as_str().unwrap_or("").split('/').map(|part| mask_random(part, stored)).collect::<Vec<_>>().join("/");
        out.entry(path).or_insert_with(Vec::new).extend(violations);
    }
    out
}

fn differences(expected: &BTreeMap<String, Vec<Key>>, written: &BTreeMap<String, Vec<Key>>) -> Vec<SheetDifference> {
    let mut out = Vec::new();
    let empty = Vec::new();
    let mut paths: Vec<&String> = expected.keys().chain(written.keys()).collect();
    paths.sort();
    paths.dedup();
    for path in paths {
        let (mut kicad, mut kelvin) = (expected.get(path).unwrap_or(&empty).clone(), written.get(path).unwrap_or(&empty).clone());
        let one_side_only = !expected.contains_key(path) || !written.contains_key(path);
        kicad.retain(|v| match kelvin.iter().position(|w| w == v) {
            Some(i) => {
                kelvin.remove(i);
                false
            }
            None => true,
        });
        if one_side_only || !kicad.is_empty() || !kelvin.is_empty() {
            out.push(SheetDifference { path: path.clone(), one_side_only, kicad, kelvin });
        }
    }
    out
}

fn show(v: &Key) -> String {
    let items: Vec<String> = v.4.iter().map(|(d, u, x, y)| format!("{d} {u} ({x}, {y})")).collect();
    format!("[{}] {} {}{} | {}", v.0, v.1, v.2, if v.3 { " (excluded)" } else { "" }, items.join(" | "))
}

pub fn proof(args: &[&str]) -> ExitCode {
    let Some(&filter) = args.first() else {
        eprintln!("usage: cargo xtask erc-proof <filter> [runs]");
        return ExitCode::FAILURE;
    };
    let runs: usize = args.get(1).and_then(|r| r.parse().ok()).unwrap_or(3);
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set")).join("kicad");
    let oracle_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set"));
    let Some(design) = super::corpus(&["kicad_sch"]).into_iter().find(|d| d.to_string_lossy().replace('\\', "/").contains(filter)) else {
        eprintln!("no corpus schematic matches {filter}");
        return ExitCode::FAILURE;
    };
    let name = design.strip_prefix(&ref_root).expect("corpus files are under the reference root").to_string_lossy().replace('\\', "/");
    let work = oracle_root.join("erc-work").join(super::run_name("proof"));
    let keep = oracle_root.join("erc-work").join("pointer-proof").join(name.replace('/', "_"));
    fs::create_dir_all(&keep).expect("create the proof directory");
    copy_project(&design, &work);
    let masks = Masks::new(&oracle_root);
    let stored = stored_uuids(&work);
    let file = work.join(design.file_name().expect("a design file has a name"));
    let mut reports = Vec::new();
    for run in 0..runs {
        let out = work.join(format!("run{run}.json"));
        let mut command = crate::kicad_cli::command();
        command.args(["sch", "erc", "--format", "json", "--severity-all", "--output"]).arg(&out).arg(&file);
        command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        if let Err(reason) = crate::oracle_run::run_oracle_json(&mut command, std::time::Duration::from_secs(900), &out) {
            eprintln!("kicad-cli run {run} failed on {name}: {reason}");
            return ExitCode::FAILURE;
        }
        super::publish_copy(&out, &keep.join(format!("run{run}.json")));
        let text = fs::read_to_string(&out).expect("read the kicad-cli report");
        reports.push(sheets(&serde_json::from_str(&text).expect("kicad-cli writes valid JSON"), &masks, &stored));
    }
    let _ = fs::remove_dir_all(&work);
    let mut types = BTreeMap::<String, usize>::new();
    for other in &reports[1..] {
        for difference in differences(&reports[0], other) {
            for v in difference.kicad.iter().chain(&difference.kelvin) {
                *types.entry(v.0.clone()).or_default() += 1;
            }
        }
    }
    println!("erc-proof {name}: {runs} runs; types that differ between runs: {types:?}");
    println!("runs: {}", keep.display());
    ExitCode::SUCCESS
}

