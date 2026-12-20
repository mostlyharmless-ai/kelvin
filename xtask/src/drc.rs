use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use std::{env, fs};

use kelvin_engine::pcb::drc::job::DrcBoard;
use kelvin_engine::pcb::drc::registry::ported_codes;
use serde_json::Value;

use super::connectivity::{anchors, end_match, Match, Ours, Theirs};

const SECTIONS: [&str; 3] = ["violations", "unconnected_items", "schematic_parity"];

const HASH_ORDERED_ITEMS: [&str; 1] = ["connection_width"];

const RACE_CHOSEN_ITEMS: [&str; 2] = ["creepage", "solder_mask_bridge"];

const POINTER_ORDERED_ITEMS: [&str; 4] = ["diff_pair_uncoupled_length_too_long", "length_out_of_range", "skew_out_of_range", "too_many_vias"];

pub(super) fn stored_uuids(source: &str) -> HashSet<&str> {
    let bytes = source.as_bytes();
    let is_uuid = |window: &[u8]| {
        window.iter().enumerate().all(|(i, &b)| if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() })
    };
    (0..bytes.len().saturating_sub(35)).filter(|&i| is_uuid(&bytes[i..i + 36])).map(|i| &source[i..i + 36]).collect()
}

fn marker_key(marker: &Value, stored: &HashSet<&str>) -> (String, String) {
    marker_key_in(marker, stored, true)
}

fn marker_key_in(marker: &Value, stored: &HashSet<&str>, masked: bool) -> (String, String) {
    let ty = marker["type"].as_str().unwrap_or_default().to_string();
    let mut items: Vec<Value> = marker["items"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|item| {
            let description = item["description"].clone();
            let uuid = match item["uuid"].as_str() {
                Some(uuid) if stored.contains(uuid) || uuid.starts_with("00000000-0000-0000-0000-0000") => item["uuid"].clone(),
                _ => Value::Null,
            };
            serde_json::json!([description, item["pos"]["x"], item["pos"]["y"], uuid])
        })
        .collect();
    let random_uuid = items.iter().any(|item| item[3].is_null());
    if HASH_ORDERED_ITEMS.contains(&ty.as_str()) || random_uuid {
        items.sort_by_key(Value::to_string);
    }
    if masked && (RACE_CHOSEN_ITEMS.contains(&ty.as_str()) || POINTER_ORDERED_ITEMS.contains(&ty.as_str())) {
        items = vec![Value::from(items.len())];
    }
    let key = serde_json::json!([
        ty,
        marker["severity"],
        marker["description"],
        marker.get("excluded").and_then(Value::as_bool).unwrap_or(false),
        items
    ]);
    (ty, key.to_string())
}

pub(super) fn markers(report: &Value, types: &BTreeSet<String>, stored: &HashSet<&str>) -> BTreeMap<String, usize> {
    let mut set = BTreeMap::new();
    for section in SECTIONS {
        for marker in report[section].as_array().into_iter().flatten() {
            let (ty, key) = marker_key(marker, stored);
            if types.contains(&ty) {
                *set.entry(format!("{section} {key}")).or_insert(0) += 1;
            }
        }
    }
    set
}

pub(super) fn type_of(key: &str) -> String {
    let start = key.find("[\"").map_or(0, |i| i + 2);
    key[start..].split('"').next().unwrap_or_default().to_string()
}

struct Board {
    shown: String,
    differences: Vec<String>,
}

const UNCONNECTED: &str = "unconnected_items ";

fn nm(value: &Value) -> i64 {
    (value.as_f64().expect("a coordinate") * 1e6).round() as i64
}

pub(super) fn one_sided(ours: &BTreeMap<String, usize>, theirs: &BTreeMap<String, usize>) -> (Vec<String>, Vec<String>) {
    let (mut extra, mut missing) = (Vec::new(), Vec::new());
    for key in ours.keys().chain(theirs.keys()).collect::<BTreeSet<_>>() {
        let (a, b) = (ours.get(key).copied().unwrap_or(0), theirs.get(key).copied().unwrap_or(0));
        extra.extend((b..a).map(|_| key.clone()));
        missing.extend((a..b).map(|_| key.clone()));
    }
    (extra, missing)
}

pub(super) fn pair_co_located_ties(path: &Path, extra: &mut Vec<String>, missing: &mut Vec<String>) -> usize {
    if !extra.iter().any(|k| k.starts_with(UNCONNECTED)) || !missing.iter().any(|k| k.starts_with(UNCONNECTED)) {
        return 0;
    }
    let Ok(mut drc) = DrcBoard::load(path) else { return 0 };
    drc.rebuild_connectivity();
    let anchors = anchors(&drc.board, &drc.connectivity);
    let parse = |key: &str| -> Value { serde_json::from_str(&key[UNCONNECTED.len()..]).expect("a marker key") };
    let head = |marker: &Value| marker.as_array().map(|parts| parts[..4].to_vec());
    let mut edges_used = vec![false; drc.state.unconnected.len()];
    let mut ours: Vec<(usize, Value, Vec<Ours>)> = Vec::new();
    for (index, key) in extra.iter().enumerate().filter(|(_, k)| k.starts_with(UNCONNECTED)) {
        let marker = parse(key);
        let items = marker[4].as_array().cloned().unwrap_or_default();
        let end = |item: &Value| ((nm(&item[1]), nm(&item[2])), item[3].as_str().unwrap_or_default().to_string());
        let wanted: Vec<_> = items.iter().map(end).collect();
        let found = (0..drc.state.unconnected.len()).find(|&e| {
            let edge = &drc.state.unconnected[e];
            !edges_used[e]
                && wanted.len() == 2
                && [edge.source, edge.target].iter().zip(&wanted).all(|(item, (pos, uuid))| {
                    let p = drc.board.item_position(*item);
                    (uuid.is_empty() || drc.board.item_uuid(*item).to_string() == *uuid) && (p.x as i64, p.y as i64) == *pos
                })
        });
        let Some(e) = found else { continue };
        edges_used[e] = true;
        let edge = &drc.state.unconnected[e];
        let ends = [(edge.source_pos, &wanted[0]), (edge.target_pos, &wanted[1])]
            .map(|(anchor, (pos, uuid))| Ours { pos: *pos, uuid: uuid.clone(), anchor: (anchor.x as i64, anchor.y as i64) });
        ours.push((index, marker, ends.into()));
    }
    let (mut paired_ours, mut paired_theirs) = (BTreeSet::new(), BTreeSet::new());
    for (index, key) in missing.iter().enumerate().filter(|(_, k)| k.starts_with(UNCONNECTED)) {
        let marker = parse(key);
        let items = marker[4].as_array().cloned().unwrap_or_default();
        let theirs: Vec<Theirs> = items
            .iter()
            .map(|item| Theirs { pos: (nm(&item[1]), nm(&item[2])), uuid: item[3].as_str().unwrap_or_default().to_string() })
            .collect();
        let matched = ours.iter().find(|(o, ours_marker, ends)| {
            !paired_ours.contains(o)
                && head(ours_marker) == head(&marker)
                && theirs.len() == 2
                && theirs.iter().zip(ends).all(|(t, o)| matches!(end_match(t, o, &anchors), Some(Match::Exact | Match::Tie)))
        });
        if let Some((o, _, _)) = matched {
            paired_ours.insert(*o);
            paired_theirs.insert(index);
        }
    }
    let unpaired = |list: &mut Vec<String>, paired: &BTreeSet<usize>| {
        *list = list.drain(..).enumerate().filter(|(i, _)| !paired.contains(i)).map(|(_, key)| key).collect();
    };
    unpaired(extra, &paired_ours);
    unpaired(missing, &paired_theirs);
    paired_theirs.len()
}

fn other_runs(dir: &Path, types: &BTreeSet<String>, stored: &HashSet<&str>) -> Vec<BTreeMap<String, usize>> {
    let Ok(entries) = fs::read_dir(dir) else { return Vec::new() };
    entries
        .flatten()
        .filter_map(|entry| serde_json::from_str::<Value>(&fs::read_to_string(entry.path()).ok()?).ok())
        .map(|run| markers(&run, types, stored))
        .collect()
}

fn pair_run_variance(runs: &[BTreeMap<String, usize>], extra: &mut Vec<String>, missing: &mut Vec<String>) -> usize {
    let mut pairs = 0;
    extra.retain(|ours| {
        let paired = missing.iter().position(|theirs| {
            type_of(theirs) == type_of(ours)
                && runs.iter().any(|run| run.contains_key(ours))
                && runs.iter().any(|run| !run.contains_key(theirs))
        });
        let Some(at) = paired else { return true };
        missing.remove(at);
        pairs += 1;
        false
    });
    pairs
}

const THREADED_LIMITS: [(&str, usize); 8] = [
    ("clearance", 499),
    ("hole_clearance", 199),
    ("shorting_items", 199),
    ("tracks_crossing", 199),
    ("zones_intersect", 199),
    ("silk_over_copper", 199),
    ("solder_mask_bridge", 199),
    ("starved_thermal", 199),
];

pub(super) fn drop_capped_threaded(
    ours: &BTreeMap<String, usize>,
    theirs: &BTreeMap<String, usize>,
    extra: &mut Vec<String>,
    missing: &mut Vec<String>,
) -> usize {
    let count = |set: &BTreeMap<String, usize>, ty: &str| set.iter().filter(|(key, _)| type_of(key) == ty).map(|(_, n)| n).sum::<usize>();
    let capped: Vec<&str> =
        THREADED_LIMITS.iter().filter(|(ty, limit)| count(ours, ty) == *limit && count(theirs, ty) == *limit).map(|(ty, _)| *ty).collect();
    for list in [extra, missing] {
        list.retain(|key| !capped.contains(&type_of(key).as_str()));
    }
    capped.len()
}

pub(crate) fn report_differences(ours: &Value, theirs: &Value, board: &Path) -> Vec<String> {
    let source = fs::read_to_string(board).unwrap_or_default();
    let stored = stored_uuids(&source);
    let types: BTreeSet<String> = [ours, theirs]
        .iter()
        .flat_map(|report| SECTIONS.iter().flat_map(|section| report[*section].as_array().into_iter().flatten()))
        .filter_map(|marker| marker["type"].as_str().map(str::to_string))
        .collect();
    let (ours, theirs) = (markers(ours, &types, &stored), markers(theirs, &types, &stored));
    let (mut extra, mut missing) = one_sided(&ours, &theirs);
    pair_co_located_ties(board, &mut extra, &mut missing);
    drop_capped_threaded(&ours, &theirs, &mut extra, &mut missing);
    extra.iter().map(|key| format!("extra   {key}")).chain(missing.iter().map(|key| format!("missing {key}"))).collect()
}

fn private_copy(board: &Path, work: &Path, copied: &mut Option<PathBuf>) -> PathBuf {
    let project_dir = board.parent().expect("a file has a parent");
    if copied.as_deref() != Some(project_dir) {
        let _ = fs::remove_dir_all(work);
        fs::create_dir_all(work).expect("create the work directory");
        for entry in fs::read_dir(project_dir).expect("read the project directory").flatten() {
            let path = entry.path();
            if path.is_file() && !entry.file_name().to_string_lossy().starts_with('~') {
                fs::copy(&path, work.join(entry.file_name())).expect("copy a project file");
            }
        }
        for name in super::erc::referenced_subdirectories(project_dir) {
            super::erc::copy_dir(&project_dir.join(&name), &work.join(&name));
        }
        *copied = Some(project_dir.to_path_buf());
    }
    work.join(board.file_name().expect("a board file has a name"))
}

fn types_that_differ(reports: &[Value], stored: &HashSet<&str>) -> BTreeSet<String> {
    let per_type = |report: &Value| {
        let mut set = BTreeMap::<(String, String), usize>::new();
        for section in SECTIONS {
            for marker in report[section].as_array().into_iter().flatten() {
                let (ty, key) = marker_key_in(marker, stored, false);
                *set.entry((ty, format!("{section} {key}"))).or_insert(0) += 1;
            }
        }
        set
    };
    let sets: Vec<_> = reports.iter().map(per_type).collect();
    let mut differing = BTreeSet::new();
    for other in &sets[1..] {
        for (key, count) in &sets[0] {
            if other.get(key) != Some(count) {
                differing.insert(key.0.clone());
            }
        }
        for key in other.keys().filter(|key| !sets[0].contains_key(*key)) {
            differing.insert(key.0.clone());
        }
    }
    differing
}

pub fn proof(args: &[&str]) -> ExitCode {
    let Some(&filter) = args.first() else {
        eprintln!("usage: cargo xtask drc-proof <filter> [runs]");
        return ExitCode::FAILURE;
    };
    let runs: usize = args.get(1).and_then(|r| r.parse().ok()).unwrap_or(3);
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let oracle = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml"));
    let Some(path) = super::corpus(&["kicad_pcb"]).into_iter().find(|b| b.to_string_lossy().replace('\\', "/").contains(filter)) else {
        eprintln!("no corpus board matches {filter}");
        return ExitCode::FAILURE;
    };
    let relative = path.strip_prefix(&ref_root).expect("corpus files are under the reference root");
    let name = relative.to_string_lossy().replace('\\', "/");
    let out_dir = super::tmp_root().join(super::run_name("drc-proof"));
    let keep = oracle.join("drc-runs").join(relative.with_extension(""));
    fs::create_dir_all(&keep).expect("create the proof directory");
    let board = private_copy(&path, &out_dir.join("work"), &mut None);
    let stored_source = fs::read_to_string(&path).unwrap_or_default();
    let mut reports = Vec::new();
    for run in 0..runs {
        let out = out_dir.join(format!("run{run}.json"));
        let mut command = crate::kicad_cli::command();
        command.args(["pcb", "drc", "--format", "json", "--severity-all", "--schematic-parity", "--output"]).arg(&out).arg(&board);
        command.stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null());
        let outcome = crate::oracle_run::run_oracle(&mut command, std::time::Duration::from_secs(900), &[0]).and_then(|()| crate::oracle_run::json_output(&out));
        if let Err(reason) = outcome {
            eprintln!("run {run} failed on {name}: {reason}");
            return ExitCode::FAILURE;
        }
        super::publish_copy(&out, &keep.join(format!("proof{run}.json")));
        reports.push(serde_json::from_str::<Value>(&fs::read_to_string(&out).expect("read the report")).expect("the report is JSON"));
    }
    let differing = types_that_differ(&reports, &stored_uuids(&stored_source));
    let _ = fs::remove_dir_all(&out_dir);
    println!("drc-proof {name}: {runs} runs; types that differ between runs: {differing:?}");
    println!("runs: {}", keep.display());
    println!("{}", crate::oracle_run::child_process_line());
    ExitCode::SUCCESS
}

pub fn compare(args: &[&str]) -> ExitCode {
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let oracle_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("drc");
    let listing_dir = super::tmp_root().join("drc-compare");
    let out_dir = super::tmp_root().join(super::run_name("drc-compare"));
    fs::create_dir_all(&listing_dir).expect("create the listing directory");
    fs::create_dir_all(&out_dir).expect("create the output directory");
    let mut filter = None;
    let mut types: BTreeSet<String> = ported_codes().into_iter().map(|code| code.settings_key().to_string()).collect();
    let mut rest = args.iter();
    while let Some(&arg) = rest.next() {
        if arg == "--types" {
            let wanted: BTreeSet<String> = rest.next().expect("--types takes a list").split(',').map(str::to_string).collect();
            types.retain(|ty| wanted.contains(ty));
        } else {
            filter = Some(arg);
        }
    }
    let runs_root = oracle_root.with_file_name("drc-runs");
    let (mut boards, mut missing, mut errors, mut ties, mut capped, mut variance) = (Vec::new(), 0, Vec::new(), 0, 0, 0);
    let (mut ours_by_type, mut theirs_by_type) = (BTreeMap::<String, usize>::new(), BTreeMap::<String, usize>::new());
    let mut copied = None;
    for path in super::corpus(&["kicad_pcb"]) {
        let relative = path.strip_prefix(&ref_root).expect("corpus files are under the reference root");
        let shown = relative.to_string_lossy().replace('\\', "/");
        if filter.is_some_and(|f| !shown.contains(f)) {
            continue;
        }
        let Ok(oracle) = fs::read_to_string(oracle_root.join(relative).with_extension("json")) else {
            missing += 1;
            continue;
        };
        let theirs: Value = serde_json::from_str(&oracle).expect("kicad-cli writes valid JSON");
        let out = out_dir.join("report.json");
        let _ = fs::remove_file(&out);
        let board = private_copy(&path, &out_dir.join("work"), &mut copied);
        let argv: Vec<String> = ["kicad-cli", "pcb", "drc", "--format", "json", "--severity-all", "--schematic-parity", "--output"]
            .into_iter()
            .map(str::to_string)
            .chain([out.to_string_lossy().into_owned(), board.to_string_lossy().into_owned()])
            .collect();
        let started = Instant::now();
        let outcome = super::execute_in_reference(&argv);
        kelvin_engine::cache::finish_writes();
        let elapsed = started.elapsed().as_secs_f64();
        let ours = match (outcome, fs::read_to_string(&out)) {
            (Err(_), _) => {
                errors.push(format!("{shown}: panicked"));
                continue;
            }
            (Ok(outcome), Err(_)) => {
                errors.push(format!("{shown}: exit {}: {}", outcome.code, outcome.stderr.trim_end()));
                continue;
            }
            (Ok(outcome), Ok(text)) => match serde_json::from_str::<Value>(&text) {
                Ok(report) => report,
                Err(error) => {
                    errors.push(format!("{shown}: exit {}: report is not JSON ({error}): {}", outcome.code, outcome.stderr.trim_end()));
                    continue;
                }
            },
        };
        if filter.is_some() {
            println!("{shown}: {elapsed:.2} s");
        }
        let source = fs::read_to_string(&path).unwrap_or_default();
        let stored = stored_uuids(&source);
        let (ours, theirs) = (markers(&ours, &types, &stored), markers(&theirs, &types, &stored));
        for (set, totals) in [(&ours, &mut ours_by_type), (&theirs, &mut theirs_by_type)] {
            for (key, count) in set {
                *totals.entry(type_of(key)).or_insert(0) += count;
            }
        }
        let (mut extra, mut absent) = one_sided(&ours, &theirs);
        ties += pair_co_located_ties(&path, &mut extra, &mut absent);
        capped += drop_capped_threaded(&ours, &theirs, &mut extra, &mut absent);
        if !extra.is_empty() && !absent.is_empty() {
            let runs = other_runs(&runs_root.join(relative).with_extension(""), &types, &stored);
            variance += pair_run_variance(&runs, &mut extra, &mut absent);
        }
        let differences =
            extra.iter().map(|key| format!("extra   {key}")).chain(absent.iter().map(|key| format!("missing {key}"))).collect();
        boards.push(Board { shown, differences });
    }
    let different: Vec<&Board> = boards.iter().filter(|b| !b.differences.is_empty()).collect();
    println!("boards: equal {}, different {}, no oracle {missing}, errors {}", boards.len() - different.len(), different.len(), errors.len());
    println!("unconnected items paired as co-located ties: {ties}");
    println!("threaded types at their error limit, compared by count: {capped}");
    println!("markers paired with another stored KiCad run: {variance}");
    println!("{:<40} {:>8} {:>8}", "type", "ours", "kicad");
    for ty in &types {
        let (a, b) = (ours_by_type.get(ty).copied().unwrap_or(0), theirs_by_type.get(ty).copied().unwrap_or(0));
        println!("{ty:<40} {a:>8} {b:>8}");
    }
    let listing: String =
        different.iter().flat_map(|board| board.differences.iter().map(move |line| format!("{} {line}\n", board.shown))).collect();
    let listing_path = listing_dir.join(format!("differences-{}.txt", std::process::id()));
    fs::write(&listing_path, listing).expect("write the differences file");
    println!("differences: {}", listing_path.display());
    for board in &different {
        println!("DIFF {} ({} differences)", board.shown, board.differences.len());
        for line in board.differences.iter().take(3) {
            println!("    {line}");
        }
    }
    for error in &errors {
        println!("ERROR {error}");
    }
    if different.is_empty() && errors.is_empty() {
        let _ = fs::remove_dir_all(&out_dir);
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn report(length_items: [&str; 2], clearance_pos: i64) -> Value {
        let item = |text: &str, x: i64| json!({ "description": text, "pos": { "x": x, "y": 0 }, "uuid": "00000000-0000-0000-0000-000000000001" });
        json!({
            "violations": [
                { "type": "length_out_of_range", "severity": "error", "description": "length", "items": [item(length_items[0], 1), item(length_items[1], 2)] },
                { "type": "clearance", "severity": "error", "description": "clearance", "items": [item("track", clearance_pos)] }
            ]
        })
    }

    #[test]
    fn a_proof_names_the_types_whose_markers_differ_between_two_runs_and_only_those() {
        let stored = HashSet::new();
        let same = types_that_differ(&[report(["pad A", "pad B"], 5), report(["pad A", "pad B"], 5)], &stored);
        assert!(same.is_empty(), "{same:?}");
        let other_items = types_that_differ(&[report(["pad A", "pad B"], 5), report(["pad C", "pad B"], 5)], &stored);
        assert_eq!(other_items, BTreeSet::from(["length_out_of_range".to_owned()]), "the mask of the gate does not hide the item names from the proof");
    }
}
