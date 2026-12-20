use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use kelvin_engine::core::{DocId, Engine};
use kelvin_engine::core::checks::DrcInput;
use kelvin_engine::fab::bundle::{Options, build};
use kelvin_engine::fab::checks::{Check as HouseCheck, Level, outline as board_outline};
use kelvin_engine::fab::house::{House, layer_list, safe_name};
use kelvin_engine::jobs::{DrillFormat, DrillOrigin, DrillUnits, ExportPcbDrill, ExportPcbGerbers, ExportPcbPos, Job, PosFormat, PosSide, PosUnits, ZerosFormat};
use kelvin_engine::libeval::drc_rule::Severity as DrcSeverity;
use kelvin_engine::libeval::units::EdaUnits;
use kelvin_engine::pcb::board::Board;
use kelvin_engine::pcb::drc::code::DrcCode;
use kelvin_engine::pcb::drc::provider::RunOptions;
use kelvin_engine::pcb::drc::report::MarkerType;
use kelvin_engine::pcb::export::Severity;
use kelvin_engine::pcb::export::jobs::JobOutcome;
use kelvin_engine::pcb::layer::{B_MASK, B_PASTE, B_SILKS, EDGE_CUTS, F_MASK, F_PASTE, F_SILKS, PcbLayerId};
use kelvin_engine::progress_reporter::ProgressReporter;
use kelvin_render::export::Shot;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::error::Failure;
use crate::outputs::{self, Outputs, Reach};
use crate::picture::{self, Band, Image};
use crate::reads::{self, Check};
use crate::testing::{Scratch, copy_design};

pub(super) mod bom;

const OP: &str = "kelvin.export.fab";
const BUNDLE_ENDS: [&str; 8] = ["-gerbers.zip", "-bom.csv", "-cpl.csv", "-order.txt", "-preflight.png", "-report.json", "-top.png", "-bottom.png"];
const FILES_SHOWN: usize = 12;
const REPLY_BUDGET: usize = 1200;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct FabArgs {
    #[serde(default)]
    house: String,
    #[serde(default)]
    smd_only: bool,
    #[serde(default = "yes")]
    drc: bool,
    #[serde(default = "yes")]
    refill: bool,
    #[serde(default = "yes")]
    view3d: bool,
    #[serde(default)]
    folder: String,
    #[serde(default)]
    layers: Vec<String>,
    #[serde(skip)]
    pub(super) bom_fields: Vec<String>,
}

fn yes() -> bool {
    true
}

fn links_stay_harmless(engine: &Engine, out: &Path) -> Result<(), Failure> {
    for folder in [out.to_path_buf(), out.join("gerbers")] {
        outputs::confined(engine, OP, &folder)?;
        for entry in std::fs::read_dir(&folder).into_iter().flatten().flatten() {
            let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
            let written = folder != out || BUNDLE_ENDS.iter().any(|end| name.ends_with(end));
            if written && entry.path().is_symlink() {
                outputs::confined(engine, OP, &entry.path())?;
                let writes = Path::new(&name).extension().map_or_else(String::new, |extension| extension.to_string_lossy().into_owned());
                outputs::replaceable(engine, OP, &entry.path(), &writes)?;
            }
        }
    }
    Ok(())
}

fn mm_text(iu: i32) -> String {
    let sign = if iu < 0 { "-" } else { "" };
    let rest = iu.unsigned_abs();
    let fraction = format!("{:06}", rest % 1_000_000);
    let fraction = fraction.trim_end_matches('0');
    if fraction.is_empty() {
        format!("{sign}{}", rest / 1_000_000)
    } else {
        format!("{sign}{}.{fraction}", rest / 1_000_000)
    }
}

fn short_detail(detail: &str) -> String {
    if detail.chars().count() <= 160 {
        detail.to_string()
    } else {
        format!("{}…", detail.chars().take(159).collect::<String>())
    }
}

fn row(check: &str, status: &str, detail: impl Into<String>) -> Value {
    json!({ "check": check, "status": status, "detail": short_detail(&detail.into()) })
}

fn with_slash(path: &Path) -> String {
    path.join("").display().to_string()
}

fn outcome_error(outcome: Option<JobOutcome>, what: &str) -> Result<(), Failure> {
    let outcome = outcome.ok_or_else(|| Failure::new("the fab export failed", OP, format!("no runner for the {what} job"), "this is a fault in Kelvin; report it with the export options"))?;
    if outcome.code != 0 {
        let messages: Vec<String> = outcome
            .reporter
            .messages
            .iter()
            .filter(|(severity, _)| *severity == Severity::Error)
            .map(|(_, message)| message.trim().to_string())
            .filter(|message| !message.is_empty())
            .collect();
        return Err(Failure::new("the fab export failed", OP, format!("{what} export failed with code {}: {}", outcome.code, messages.join("; ")), "fix what the job named, then run the export again"));
    }
    Ok(())
}

fn layer_id(name: &str) -> Option<PcbLayerId> {
    (0..128).map(PcbLayerId).find(|layer| layer.name() == name)
}

fn plain_layers(board: &Board, names: &[String]) -> Result<Vec<PcbLayerId>, Failure> {
    if !names.is_empty() {
        let mut layers = Vec::new();
        for name in names {
            match layer_id(name) {
                Some(layer) if board.enabled_layers.contains(layer) => layers.push(layer),
                Some(_) => return Err(Failure::new("bad arguments", OP, format!("requested layer {name} is disabled"), "enable it in board settings or omit it from layers")),
                None => {
                    return Err(Failure::new(
                        "bad arguments",
                        OP,
                        format!("unknown layer {name:?}"),
                        "layers are KiCad names such as \"F.Cu\" or \"Edge.Cuts\"",
                    ));
                }
            }
        }
        return Ok(layers);
    }
    let enabled = board.enabled_layers;
    let mut layers = enabled.cu_stack();
    for layer in [F_PASTE, B_PASTE, F_SILKS, B_SILKS, F_MASK, B_MASK, EDGE_CUTS] {
        if enabled.contains(layer) {
            layers.push(layer);
        }
    }
    Ok(layers)
}

fn csv_field(text: &str) -> String {
    if text.contains([',', '"', '\n', '\r']) {
        format!("\"{}\"", text.replace('"', "\"\""))
    } else {
        text.to_string()
    }
}

fn board_bom(board: &Board, board_path: &Path) -> String {
    let parts = kelvin_engine::fab::assembly::parts(board, board_path);
    let mut groups: Vec<(String, String, Vec<String>)> = Vec::new();
    for part in parts.iter().filter(|part| !part.excluded_from_bom) {
        match groups.iter_mut().find(|(value, footprint, _)| *value == part.value && *footprint == part.footprint) {
            Some((_, _, refs)) => refs.push(part.reference.clone()),
            None => groups.push((part.value.clone(), part.footprint.clone(), vec![part.reference.clone()])),
        }
    }
    let mut text = String::from("Reference,Value,Footprint,Quantity\n");
    for (value, footprint, refs) in &groups {
        text.push_str(&format!("{},{},{},{}\n", csv_field(&refs.join(",")), csv_field(value), csv_field(footprint), refs.len()));
    }
    text
}

fn sorted_names(folder: &Path) -> Result<Vec<String>, Failure> {
    let mut names: Vec<String> = Vec::new();
    for entry in std::fs::read_dir(folder).map_err(|error| Failure::new("the fab export failed", OP, format!("{}: {error}", folder.display()), "free space in the project folder, then run the export again"))? {
        let entry = entry.map_err(|error| Failure::new("the fab export failed", OP, error.to_string(), "free space in the project folder, then run the export again"))?;
        names.push(entry.file_name().to_string_lossy().into_owned());
    }
    names.sort();
    Ok(names)
}

fn check_link(engine: &Engine, target: &Path) -> Result<(), Failure> {
    let linked = std::fs::symlink_metadata(target).is_ok_and(|data| data.file_type().is_symlink());
    if linked {
        outputs::confined(engine, OP, target)?;
        let writes = target.extension().map_or_else(String::new, |extension| extension.to_string_lossy().into_owned());
        outputs::replaceable(engine, OP, target, &writes)?;
    }
    Ok(())
}

fn first_text(violation: &kelvin_engine::pcb::drc::report::Violation) -> String {
    format!("{} at {},{}", violation.code.settings_key(), mm_text(violation.position.x), mm_text(violation.position.y))
}

fn drc_rows(engine: &Engine, snapshot: &Snapshot, refill: bool) -> Result<(Value, Value), String> {
    let mut input = DrcInput::new(engine).map_err(|error| error.to_string())?;
    let reporter = engine.interrupt().unwrap_or_else(|| std::sync::Arc::new(ProgressReporter::new(0)));
    if refill {
        let report = input.refill_zones_reporting(&reporter).ok_or_else(|| "zone refill was cancelled".to_string())?;
        if let Some(id) = report.refused.first() {
            return Err(format!("zone refill refused {} zone(s), starting with {id}", report.refused.len()));
        }
        if !report.refill_converged {
            return Err("zone refill did not converge".to_string());
        }
    }
    let beside = snapshot.schematic.is_some();
    let mut parity_why = (!beside).then(|| "not checked: no schematic beside the board".to_string());
    if snapshot.unsaved_schematic
        && let Err(error) = input.use_open_schematic(engine)
    {
        parity_why = Some(format!("not checked: {error}"));
    }
    let options = RunOptions { units: EdaUnits::Mm, report_all_track_errors: false, test_footprints: beside && !snapshot.unsaved_schematic };
    let (violations, footprint_tests) = input.run(options, Some(&reporter), |_, _, found, run| (found.to_vec(), run)).map_err(|refused| refused.to_string())?;
    let project = engine.project.as_ref().map(|project| project.file.clone());
    let settings = kelvin_engine::pcb::design_settings::BoardDesignSettings::load(project.as_ref(), engine.design().pcb());
    let design = &settings;
    let (mut errors, mut unconnected, mut warnings, mut first) = (0usize, 0usize, 0usize, None::<String>);
    let (mut parity_errors, mut parity_warnings, mut parity_first) = (0usize, 0usize, None::<String>);
    let mut first_warning = None;
    for violation in &violations {
        let severity = violation.severity(design);
        if violation.marker_type() == MarkerType::Parity {
            match severity {
                DrcSeverity::Error => {
                    parity_errors += 1;
                    if parity_first.is_none() {
                        parity_first = Some(first_text(violation));
                    }
                }
                DrcSeverity::Warning => {
                    parity_warnings += 1;
                    first_warning.get_or_insert_with(|| format!("{} ({})", violation.message, first_text(violation)));
                }
                _ => {}
            }
            continue;
        }
        if violation.code == DrcCode::UnconnectedItems && severity == DrcSeverity::Error {
            unconnected += 1;
            if first.is_none() {
                first = Some(first_text(violation));
            }
            continue;
        }
        match severity {
            DrcSeverity::Error => {
                errors += 1;
                if first.is_none() {
                    first = Some(first_text(violation));
                }
            }
            DrcSeverity::Warning => warnings += 1,
            _ => {}
        }
    }
    let drc_row = if errors + unconnected > 0 {
        row("drc", "FAIL", format!("{errors} errors, {unconnected} unconnected (first: {})", first.unwrap_or_default()))
    } else if warnings > 0 {
        row("drc", "warn", format!("0 errors, 0 unconnected, {warnings} warnings"))
    } else {
        row("drc", "pass", "0 errors, 0 unconnected")
    };
    let parity_row = if !footprint_tests {
        row("parity", "FAIL", parity_why.unwrap_or_else(|| "not checked: schematic netlist could not be loaded".to_string()))
    } else if parity_errors > 0 {
        row("parity", "FAIL", format!("{parity_errors} mismatches (first: {})", parity_first.unwrap_or_default()))
    } else if parity_warnings > 0 {
        row("parity", "FAIL", format!("{} ({parity_warnings} parity warnings)", first_warning.unwrap_or_default()))
    } else {
        row("parity", "pass", "0 mismatches")
    };
    Ok((drc_row, parity_row))
}

fn erc_row(engine: &Engine) -> Value {
    match reads::report(engine, Check::Erc, json!({})) {
        Ok(report) => {
            let errors = report["errors"].as_u64().unwrap_or(0);
            let warnings = report["warnings"].as_u64().unwrap_or(0);
            let first = report["violations"].as_array().and_then(|list| list.first()).and_then(|one| one["text"].as_str()).unwrap_or_default().to_string();
            if errors > 0 {
                let detail = if first.is_empty() { format!("{errors} errors") } else { format!("{errors} errors (first: {first})") };
                row("erc", "FAIL", detail)
            } else if warnings > 0 {
                row("erc", "warn", format!("0 errors, {warnings} warnings"))
            } else {
                row("erc", "pass", "0 errors")
            }
        }
        Err(failure) => row("erc", "FAIL", format!("not checked: {}", failure.cause)),
    }
}

fn outline_row(engine: &Engine) -> Value {
    match engine.design().board.as_ref() {
        Some((_, board)) => {
            let found = board_outline(board);
            if found.closed {
                row("outline", "pass", format!("closed, {} x {} mm", mm_text(found.width), mm_text(found.height)))
            } else {
                row("outline", "FAIL", "not closed")
            }
        }
        None => row("outline", "FAIL", "not checked: no board"),
    }
}

fn core_preflight(engine: &Engine, snapshot: &Snapshot, refill: bool, drc: bool) -> Vec<Value> {
    let (drc_row, parity_row) = if !drc {
        (row("drc", "FAIL", "not checked: drc is off"), row("parity", "FAIL", "not checked: drc is off"))
    } else {
        match drc_rows(engine, snapshot, refill) {
            Ok(rows) => rows,
            Err(cause) => (row("drc", "FAIL", format!("not checked: {cause}")), row("parity", "FAIL", format!("not checked: {cause}"))),
        }
    };
    let mut rows = vec![drc_row];
    if engine.design().schematic.is_some() {
        rows.push(erc_row(engine));
    } else if snapshot.schematic.is_some() {
        rows.push(row("erc", "FAIL", "not checked: the schematic beside the board is not open"));
    }
    rows.push(parity_row);
    rows.push(outline_row(engine));
    rows
}

fn file_rows(out: &Path, paths: &[PathBuf]) -> Vec<Value> {
    paths
        .iter()
        .map(|path| {
            let shown = path.strip_prefix(out).unwrap_or(path).display().to_string();
            let bytes = std::fs::metadata(path).map_or(0, |data| data.len());
            json!({ "path": shown, "bytes": bytes })
        })
        .collect()
}

fn capped_files(rows: Vec<Value>) -> (Vec<Value>, Option<usize>) {
    if rows.len() <= FILES_SHOWN {
        (rows, None)
    } else {
        let more = rows.len() - FILES_SHOWN;
        (rows.into_iter().take(FILES_SHOWN).collect(), Some(more))
    }
}

fn no_row_failed(preflight: &[Value]) -> bool {
    preflight.iter().all(|one| one["status"] != "FAIL")
}

fn next_step(preflight: &[Value]) -> Value {
    let found = |check: &str| preflight.iter().any(|one| one["check"] == check && one["status"] == "FAIL" && !one["detail"].as_str().unwrap_or_default().starts_with("not checked"));
    let mut next = Vec::new();
    if found("drc") || found("parity") {
        next.push("render {violation: 1}");
    }
    if found("erc") {
        next.push("render {violation: 1, view: \"schematic\"}");
    }
    json!(next)
}

fn shrink(reply: &mut Value) {
    for _ in 0..64 {
        let size = serde_json::to_string(reply).map_or(0, |text| text.len());
        if size <= REPLY_BUDGET {
            break;
        }
        let Some(rows) = reply.get_mut("preflight").and_then(Value::as_array_mut) else { break };
        if let Some(at) = rows.iter().rposition(|one| one["status"] != "FAIL" && one["check"] != "parity") {
            rows.remove(at);
            continue;
        }
        let (at, longest) = rows
            .iter()
            .enumerate()
            .map(|(index, one)| (index, one["detail"].as_str().map_or(0, str::len)))
            .max_by_key(|(_, len)| *len)
            .unwrap_or((0, 0));
        if longest <= 40 {
            break;
        }
        let detail = rows[at]["detail"].as_str().unwrap_or_default().to_string();
        let cut: String = detail.chars().take(longest / 2).collect();
        rows[at]["detail"] = json!(cut);
    }
}

fn put_file(engine: &Engine, written: &mut Outputs, out: &Path, name: &str, bytes: &[u8], paths: &mut Vec<PathBuf>) -> Result<(), Failure> {
    let target = out.join(name);
    check_link(engine, &target)?;
    written.write(OP, &target, bytes)?;
    paths.push(target);
    Ok(())
}

fn copy_staged(engine: &Engine, written: &mut Outputs, out: &Path, from: &Path, name: &str, paths: &mut Vec<PathBuf>) -> Result<(), Failure> {
    let bytes = std::fs::read(from).map_err(|error| Failure::new("the fab export failed", OP, format!("{}: {error}", from.display()), "free space in the project folder, then run the export again"))?;
    put_file(engine, written, out, name, &bytes, paths)
}

struct Snapshot {
    _scratch: Option<Scratch>,
    board: PathBuf,
    origin: PathBuf,
    schematic: Option<PathBuf>,
    unsaved_schematic: bool,
}

fn snapshot(engine: &Engine) -> Result<Snapshot, Failure> {
    let origin = outputs::board_path(engine, OP)?;
    let (mut scratch, mut board) = outputs::board_on_disk(engine, OP)?;
    let beside = origin.with_extension("kicad_sch").is_file();
    let unsaved_schematic = beside && engine.modified().iter().any(|doc| matches!(doc, DocId::Screen(_)));
    if unsaved_schematic {
        let folder = match scratch.take() {
            Some(folder) => folder,
            None => {
                let (folder, copy) = copy_design(&origin)?;
                board = copy;
                folder
            }
        };
        stage_schematic(engine, folder.path())?;
        scratch = Some(folder);
    }
    let schematic = beside.then(|| board.with_extension("kicad_sch"));
    Ok(Snapshot { _scratch: scratch, board, origin, schematic, unsaved_schematic })
}

fn stage_schematic(engine: &Engine, folder: &Path) -> Result<(), Failure> {
    let design = engine.design();
    let screens = design.schematic.as_ref().map_or(0, |schematic| schematic.screens.len());
    for doc in (0..screens).map(DocId::Screen) {
        let file = design.file(doc);
        let inside = file.strip_prefix(&design.dir).map_err(|_| Failure::new("the fab export failed", OP, format!("{} is outside the project folder, so the unsaved schematic cannot be exported", file.display()), "save the schematic first"))?;
        let staged = folder.join(inside);
        if engine.modified().contains(&doc) {
            outputs::write_staged(OP, &staged, design.render(doc).as_bytes())?;
        } else if !staged.is_file() && file.is_file() {
            let bytes = std::fs::read(file).map_err(|error| Failure::new("the fab export failed", OP, format!("{}: {error}", file.display()), "make the sheet readable, then run the export again"))?;
            outputs::write_staged(OP, &staged, &bytes)?;
        }
    }
    Ok(())
}

fn plain_exports(args: &FabArgs, snapshot: &Snapshot, staging: &Path, variant: &str) -> Result<(), Failure> {
    let board_path = snapshot.board.as_path();
    let board = kelvin_engine::fab::bundle::load(board_path).map_err(|error| Failure::new("the fab export failed", OP, error.to_string(), "save the design, then run the export again"))?;
    let layers = plain_layers(&board, &args.layers)?;
    for sub in ["gerbers", "drill", "pos", "bom"] {
        std::fs::create_dir_all(staging.join(sub)).map_err(|error| Failure::new("the fab export failed", OP, format!("{}: {error}", staging.join(sub).display()), "free space in the project folder, then run the export again"))?;
    }
    let mut gerbers = ExportPcbGerbers::default();
    gerbers.plot.filename = board_path.to_string_lossy().into_owned();
    gerbers.base.set_configured_output_path(&with_slash(&staging.join("gerbers")));
    gerbers.plot.arg_layers = Some(layer_list(&layers));
    gerbers.plot.arg_common_layers = Some(String::new());
    gerbers.plot.plot_footprint_values = true;
    gerbers.plot.plot_ref_des = true;
    gerbers.plot.plot_drawing_sheet = false;
    gerbers.plot.sketch_pads_on_fab_layers = false;
    gerbers.plot.hide_dnp_fps_on_fab_layers = false;
    gerbers.plot.sketch_dnp_fps_on_fab_layers = false;
    gerbers.plot.crossout_dnp_fps_on_fab_layers = false;
    gerbers.plot.subtract_solder_mask_from_silk = false;
    gerbers.plot.use_drill_origin = false;
    gerbers.plot.check_zones_before_plot = args.refill;
    gerbers.gerber.disable_aperture_macros = false;
    gerbers.gerber.include_netlist_attributes = true;
    gerbers.gerber.use_x2_format = true;
    gerbers.gerber.use_protel_file_extension = true;
    gerbers.gerber.precision = 6;
    outcome_error(kelvin_engine::pcb::plot::jobs::run(&Job::ExportPcbGerbers(gerbers)), "Gerber")?;
    let mut drill = ExportPcbDrill::default();
    drill.filename = board_path.to_string_lossy().into_owned();
    drill.base.set_configured_output_path(&with_slash(&staging.join("drill")));
    drill.format = DrillFormat::Excellon;
    drill.drill_units = DrillUnits::Mm;
    drill.zero_format = ZerosFormat::Decimal;
    drill.drill_origin = DrillOrigin::Abs;
    drill.excellon_oval_drill_route = false;
    drill.excellon_mirror_y = false;
    drill.excellon_minimal_header = false;
    drill.excellon_combine_pth_npth = false;
    drill.generate_map = false;
    drill.generate_report = false;
    drill.generate_tenting = false;
    drill.gerber_precision = 6;
    outcome_error(kelvin_engine::pcb::export::jobs::run(&Job::ExportPcbDrill(drill)), "drill")?;
    let mut pos = ExportPcbPos::default();
    pos.filename = board_path.to_string_lossy().into_owned();
    pos.base.set_configured_output_path(&staging.join("pos").join("cpl.csv").display().to_string());
    pos.format = PosFormat::Csv;
    pos.units = PosUnits::Mm;
    pos.side = PosSide::Both;
    pos.single_file = true;
    pos.naked_filename = true;
    pos.smd_only = args.smd_only;
    pos.use_drill_place_file_origin = false;
    pos.negate_bottom_x = false;
    outcome_error(kelvin_engine::pcb::export::jobs::run(&Job::ExportPcbPos(pos)), "position")?;
    let bom_path = staging.join("bom").join("bom.csv");
    if let Some(schematic) = &snapshot.schematic {
        outcome_error(bom::export(schematic, &bom_path, &args.bom_fields, variant), "BOM")?;
    } else {
        std::fs::write(&bom_path, board_bom(&board, &snapshot.origin)).map_err(|error| Failure::new("the fab export failed", OP, format!("{}: {error}", bom_path.display()), "close the file in another program, or pick another folder"))?;
    }
    Ok(())
}

fn plain_outputs(staging: &Path) -> Result<Vec<(String, PathBuf)>, Failure> {
    let mut found = Vec::new();
    for sub in ["gerbers", "drill"] {
        for name in sorted_names(&staging.join(sub))? {
            let from = staging.join(sub).join(&name);
            found.push((name, from));
        }
    }
    found.push(("cpl.csv".to_string(), staging.join("pos").join("cpl.csv")));
    found.push(("bom.csv".to_string(), staging.join("bom").join("bom.csv")));
    Ok(found)
}

fn current_variant(engine: &Engine) -> &str {
    engine.design().schematic.as_ref().map_or("", |sheet| sheet.variants.get_current_variant())
}

fn plain_package(engine: &Engine, written: &mut Outputs, args: &FabArgs, snapshot: &Snapshot, out: &Path) -> Result<Vec<PathBuf>, Failure> {
    std::fs::create_dir_all(out).map_err(|error| Failure::new("the fab export failed", OP, format!("{}: {error}", out.display()), "free space in the project folder, then run the export again"))?;
    let staging = out.join(".fab-staging");
    let _ = std::fs::remove_dir_all(&staging);
    std::fs::create_dir_all(&staging).map_err(|error| Failure::new("the fab export failed", OP, format!("{}: {error}", staging.display()), "free space in the project folder, then run the export again"))?;
    let result = plain_exports(args, snapshot, &staging, current_variant(engine)).and_then(|()| {
        let mut paths = Vec::new();
        for (name, from) in plain_outputs(&staging)? {
            copy_staged(engine, written, out, &from, &name, &mut paths)?;
        }
        Ok(paths)
    });
    let _ = std::fs::remove_dir_all(&staging);
    result
}

fn house_of(args: &FabArgs) -> Result<Option<House>, Failure> {
    let wanted = args.house.to_ascii_lowercase().replace(' ', "");
    if wanted.is_empty() || wanted == "kicad" {
        return Ok(None);
    }
    House::from_id(&wanted)
        .map(Some)
        .ok_or_else(|| Failure::new("unknown board house", OP, format!("{:?} has no preset", args.house), "house is kicad, jlcpcb, pcbway or oshpark"))
}

fn house_preflight(engine: &Engine, snapshot: &Snapshot, args: &FabArgs, checks: &[HouseCheck]) -> Vec<Value> {
    let mut preflight = core_preflight(engine, snapshot, args.refill, args.drc);
    if let Some(outline_check) = checks.iter().find(|check| check.title == "Board outline") {
        for one in &mut preflight {
            if one["check"] == "outline" {
                *one = row("outline", outline_check.level.word(), outline_check.detail.clone());
            }
        }
    }
    for check in checks {
        if !matches!(check.title.as_str(), "Design rules" | "Unrouted connections" | "Board outline") {
            preflight.push(row(&check.title, check.level.word(), check.detail.clone()));
        }
    }
    preflight
}

pub(super) struct Rebuilt {
    pub(super) preflight: Vec<Value>,
    pub(super) files: BTreeMap<String, Vec<u8>>,
}

pub(super) fn rebuild(engine: &Engine, args: &FabArgs) -> Result<Rebuilt, Failure> {
    let house = house_of(args)?;
    let origin = outputs::board_path(engine, OP)?;
    let (scratch, board) = copy_design(&origin)?;
    let out = scratch.path().join(".kelvin-proof");
    let design = engine.design();
    let screens = design.schematic.as_ref().map_or(0, |schematic| schematic.screens.len());
    let sheets_copied = (0..screens).all(|index| design.file(DocId::Screen(index)).starts_with(&design.dir));
    let source = if sheets_copied { &board } else { &origin };
    let schematic = origin.with_extension("kicad_sch").is_file().then(|| source.with_extension("kicad_sch"));
    let snapshot = Snapshot { _scratch: Some(scratch), board, origin, schematic, unsaved_schematic: false };
    let failed = |cause: String| Failure::new("the fab export failed", OP, cause, "fix what is named, then run the export again");
    let (preflight, produced) = if let Some(house) = house {
        let options = Options { house, board: snapshot.board.clone(), out: out.clone(), check_zones: args.refill, smd_only: args.smd_only, drc: false };
        let bundle = build(&options).map_err(|error| failed(error.to_string()))?;
        let mut produced: Vec<(String, PathBuf)> = bundle.zipped.iter().map(|name| (format!("gerbers/{name}"), out.join("gerbers").join(name))).collect();
        for path in [&bundle.zip, &bundle.bom, &bundle.cpl, &bundle.order] {
            produced.push((path.file_name().unwrap_or_default().to_string_lossy().into_owned(), path.clone()));
        }
        (house_preflight(engine, &snapshot, args, &bundle.checks), produced)
    } else {
        plain_exports(args, &snapshot, &out, current_variant(engine))?;
        (core_preflight(engine, &snapshot, args.refill, args.drc), plain_outputs(&out)?)
    };
    let files = produced
        .into_iter()
        .map(|(name, path)| std::fs::read(&path).map(|bytes| (name, bytes)).map_err(|error| failed(format!("{}: {error}", path.display()))))
        .collect::<Result<BTreeMap<_, _>, _>>()?;
    Ok(Rebuilt { preflight, files })
}

pub(crate) fn fab(engine: &Engine, reach: &Reach, written: &mut Outputs, args: FabArgs) -> Result<Value, Failure> {
    let house = house_of(&args)?;
    if !args.layers.is_empty() {
        if house.is_some() {
            return Err(Failure::new("bad arguments", OP, "the house preset chooses its own layers", "omit layers or use house kicad for an explicit layer list"));
        }
        if let Some((_, board)) = &engine.design().board {
            plain_layers(board, &args.layers)?;
        }
    }
    let folder = if args.folder.is_empty() {
        match house {
            Some(house) => format!("fab/{}", house.id()),
            None => "fab".to_string(),
        }
    } else {
        args.folder.clone()
    };
    let out = outputs::inside(engine, OP, &folder)?;
    if let Some(house) = house {
        links_stay_harmless(engine, &out)?;
        if reach.dry {
            return Ok(json!({ "house": house.name(), "would_write": folder }));
        }
    } else if reach.dry {
        return Ok(json!({ "house": "kicad", "would_write": folder }));
    }
    let snapshot = snapshot(engine)?;
    let Some(house) = house else {
        let paths = plain_package(engine, written, &args, &snapshot, &out)?;
        let (files, more) = capped_files(file_rows(&out, &paths));
        let preflight = core_preflight(engine, &snapshot, args.refill, args.drc);
        let (ready, next) = (no_row_failed(&preflight), next_step(&preflight));
        let mut reply = json!({
            "house": "kicad",
            "folder": folder,
            "files": files,
            "ready": ready,
            "preflight": preflight,
            "next": next,
        });
        if let Some(more) = more {
            reply["files_more"] = json!(more);
        }
        shrink(&mut reply);
        return Ok(reply);
    };
    let board = snapshot.board.clone();
    let options = Options { house, board: board.clone(), out: out.clone(), check_zones: args.refill, smd_only: args.smd_only, drc: args.drc };
    let prefix = safe_name(&board.file_stem().unwrap_or_default().to_string_lossy());
    written.guard_folder(OP, &out, &prefix)?;
    written.guard_folder(OP, &out.join("gerbers"), &prefix)?;
    let bundle = build(&options).map_err(|error| Failure::new("the fab export failed", OP, error.to_string(), "fix what the build named, then run the export again"))?;
    let mut sheet = std::fs::read(&bundle.preflight).map_err(|error| Failure::new("cannot read the preflight sheet", OP, error.to_string(), "run the export again; the build writes the preflight sheet just before"))?;
    let mut note = Value::Null;
    if args.view3d {
        let shot = Shot { width: 1536, height: Some(760), ..Shot::default() };
        let source = outputs::board_path(engine, OP)?;
        let composed = super::studio(engine, &source, shot).and_then(|view| {
            let flat = Image::decode(&sheet)?;
            picture::stack(&flat, &[Band { title: "3D view", note: "the board as made, with the parts that have a model or a stand-in", image: &view }])
        });
        match composed {
            Ok(png) => {
                written.write(OP, &bundle.preflight, &png)?;
                sheet = png;
            }
            Err(cause) => note = json!(format!("the preflight sheet has no 3D view: {cause}")),
        }
    }
    let bundle_paths: Vec<PathBuf> = [&bundle.zip, &bundle.bom, &bundle.cpl, &bundle.order, &bundle.preflight, &bundle.report].into_iter().cloned().chain(bundle.sides.iter().cloned()).collect();
    for path in &bundle_paths {
        written.record(path);
    }
    written.picture = Some(sheet);
    let count = |level: Level| bundle.checks.iter().filter(|check| check.level == level).count();
    let problems: Vec<Value> = bundle
        .checks
        .iter()
        .filter(|check| matches!(check.level, Level::Warn | Level::Fail))
        .map(|check| json!({ "level": check.level.word().to_lowercase(), "check": check.title, "detail": check.detail }))
        .collect();
    let preflight = house_preflight(engine, &snapshot, &args, &bundle.checks);
    let (ready, next) = (no_row_failed(&preflight), next_step(&preflight));
    let (files, more) = capped_files(file_rows(&out, &bundle_paths));
    let mut reply = json!({
        "house": house.name(),
        "folder": folder,
        "files": files,
        "bom_lines": bundle.assembly.bom_lines,
        "placements": bundle.assembly.placements,
        "passed": count(Level::Pass),
        "warnings": count(Level::Warn),
        "failed": count(Level::Fail),
        "problems": problems,
        "ready": ready,
        "preflight": preflight,
        "next": next,
    });
    if let Some(more) = more {
        reply["files_more"] = json!(more);
    }
    if !note.is_null() {
        reply["note"] = note;
    }
    shrink(&mut reply);
    Ok(reply)
}

#[cfg(test)]
mod tests {
    use kelvin_engine::core::Engine;
    use serde_json::json;

    use crate::Mode;
    use crate::run_stop_tests::folder_bytes;
    use crate::tests::{BOARD, engine, error, go, value};

    use super::*;

    const CLEARANCE: &str = r#"(kicad_pcb
	(version 20260206)
	(generator "pcbnew")
	(generator_version "10.0")
	(general (thickness 1.6))
	(paper "A4")
	(layers (0 "F.Cu" signal) (2 "B.Cu" signal) (25 "Edge.Cuts" user))
	(net 0 "")
	(net 1 "A")
	(net 2 "B")
	(gr_rect (start 100 100) (end 140 130) (stroke (width 0.1) (type default)) (fill no) (layer "Edge.Cuts") (uuid "11111111-1111-1111-1111-111111111111"))
	(segment (start 105 110) (end 120 110) (width 0.5) (layer "F.Cu") (net 1) (uuid "22222222-2222-2222-2222-222222222222"))
	(segment (start 105 110.3) (end 120 110.3) (width 0.5) (layer "F.Cu") (net 2) (uuid "33333333-3333-3333-3333-333333333333"))
	(footprint "R" (layer "F.Cu") (uuid "44444444-4444-4444-4444-444444444444") (at 105 120)
		(property "Reference" "R1" (at 0 0 0) (layer "F.SilkS") (uuid "55555555-5555-5555-5555-555555555555") (effects (font (size 1 1))))
		(property "Value" "10k" (at 0 1 0) (layer "F.Fab") (uuid "66666666-6666-6666-6666-666666666666") (effects (font (size 1 1))))
		(pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net 1 "A") (uuid "77777777-7777-7777-7777-777777777777"))
	)
	(footprint "R" (layer "F.Cu") (uuid "88888888-8888-8888-8888-888888888888") (at 130 120)
		(property "Reference" "R2" (at 0 0 0) (layer "F.SilkS") (uuid "99999999-9999-9999-9999-999999999999") (effects (font (size 1 1))))
		(property "Value" "10k" (at 0 1 0) (layer "F.Fab") (uuid "aaaaaaaa-aaaa-aaaa-aaaa-aaaaaaaaaaaa") (effects (font (size 1 1))))
		(pad "1" smd rect (at 0 0) (size 1 1) (layers "F.Cu") (net 1 "A") (uuid "bbbbbbbb-bbbb-bbbb-bbbb-bbbbbbbbbbbb"))
	)
)
"#;

    fn seeded(name: &str, text: &str) -> Engine {
        let file = crate::testing::scratch(name).join("t.kicad_pcb");
        std::fs::write(&file, text).unwrap();
        Engine::open(&file).unwrap()
    }

    fn preflight_row<'a>(reply: &'a Value, check: &str) -> &'a Value {
        reply["preflight"].as_array().expect("a preflight list").iter().find(|one| one["check"] == check).unwrap_or_else(|| panic!("no {check} row in {reply:#}"))
    }

    #[test]
    fn fab_ready_is_false_when_the_drc_has_an_error_and_says_which() {
        let mut engine = seeded("fab-drc-error", CLEARANCE);
        let folder = engine.design().dir.clone();
        let reply = value(go(&mut engine, "return kelvin.fab({folder: 'fab'})", Mode::Apply));
        assert_eq!(reply["ready"], json!(false), "{reply:#}");
        let drc = preflight_row(&reply, "drc");
        assert_eq!(drc["status"], json!("FAIL"), "{reply:#}");
        let detail = drc["detail"].as_str().unwrap_or_default();
        assert!(detail.contains("errors") && detail.contains("first:") && !detail.contains("0 unconnected"), "{detail}");
        assert_eq!(reply["next"], json!(["render {violation: 1}"]), "{reply:#}");
        assert!(folder.join("fab").join("bom.csv").is_file(), "{reply:#}");
        assert!(folder.join("fab").join("cpl.csv").is_file(), "{reply:#}");
    }

    #[test]
    fn a_check_that_could_not_run_is_a_fail_row_and_not_a_pass() {
        let mut engine = engine("fab-not-checked");
        let reply = value(go(&mut engine, "return kelvin.fab({folder: 'fab', drc: false, refill: false})", Mode::Apply));
        assert_eq!(reply["ready"], json!(false), "{reply:#}");
        let drc = preflight_row(&reply, "drc");
        assert_eq!(drc["status"], json!("FAIL"), "{reply:#}");
        assert!(drc["detail"].as_str().unwrap_or_default().starts_with("not checked:"), "{}", drc["detail"]);
        assert_eq!(reply["next"], json!([]), "{reply:#}");
    }

    #[test]
    fn the_bom_of_a_fab_package_holds_the_unsaved_values_of_the_schematic() {
        let demo = std::path::PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set (see .cargo/local.toml)")).join("kicad/demos/pic_programmer/pic_programmer.kicad_pro");
        let (_scratch, project) = copy_design(&demo).unwrap();
        let mut engine = Engine::open(&project).unwrap();
        let reply = value(go(&mut engine, "kelvin.apply({command: 'item.set', args: {id: 'sch:R1', property: 'Value', value: '999k'}}); return kelvin.fab({folder: 'out', drc: false, refill: false})", Mode::Apply));
        let bom = std::fs::read_to_string(engine.design().dir.join("out").join("bom.csv")).unwrap();
        assert!(bom.contains("999k"), "{bom}\n{reply:#}");
    }

    fn check_mismatch(reply: &Value) {
        let parity = preflight_row(reply, "parity");
        assert_eq!(parity["status"], "FAIL", "{reply:#}");
        assert_eq!(reply["ready"], false, "{reply:#}");
        assert!(parity["detail"].as_str().unwrap().contains("Value (R1)"), "{reply:#}");
    }

    #[test]
    fn fab_parity_and_bom_read_the_same_unsaved_schematic() {
        let demo = std::path::PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set (see .cargo/local.toml)")).join("kicad/demos/pic_programmer/pic_programmer.kicad_pro");
        let (_scratch, project) = copy_design(&demo).unwrap();
        let mut engine = Engine::open(&project).unwrap();
        let plain = "return kelvin.fab({folder: 'plain', refill: false})";
        let house = "return kelvin.fab({house: 'jlcpcb', folder: 'house', refill: false, view3d: false})";
        assert_eq!(preflight_row(&value(go(&mut engine, plain, Mode::Apply)), "parity")["status"], "pass");
        assert_eq!(preflight_row(&value(go(&mut engine, house, Mode::Apply)), "parity")["status"], "pass");
        value(go(&mut engine, "kelvin.apply('symbol.set_fields', {edits: [{reference: 'R1', field: 'Value', value: '999k'}]}); kelvin.apply('item.move', {ids: [kelvin.footprint('R2').id], dx: mm(1)})", Mode::Apply));
        let out = |name: &str| engine.design().dir.join(name);
        let (plain_folder, house_folder) = (out("plain"), out("house"));

        let reply = value(go(&mut engine, plain, Mode::Apply));
        check_mismatch(&reply);
        let bom = std::fs::read_to_string(plain_folder.join("bom.csv")).unwrap();
        assert!(bom.contains("999k"), "{bom}");

        let reply = value(go(&mut engine, house, Mode::Apply));
        check_mismatch(&reply);
        value(go(&mut engine, "kelvin.apply('symbol.set_fields', {edits: [{reference: 'R1', field: 'LCSC', value: 'C99999'}]})", Mode::Apply));
        let reply = value(go(&mut engine, house, Mode::Apply));
        let bom = folder_bytes(&house_folder).into_iter().find(|(name, _)| name.ends_with("-bom.csv")).map(|(_, bytes)| String::from_utf8_lossy(&bytes).into_owned()).expect("the bundle holds a BOM");
        assert!(bom.contains("C99999"), "{bom}\n{reply:#}");
    }

    #[test]
    fn the_plain_package_writes_the_kicad_files() {
        let mut engine = seeded("fab-plain", BOARD);
        let folder = engine.design().dir.clone();
        let reply = value(go(&mut engine, "return kelvin.fab({folder: 'out'})", Mode::Apply));
        assert_eq!(reply["house"], json!("kicad"), "{reply:#}");
        let out = folder.join("out");
        for name in ["bom.csv", "cpl.csv"] {
            assert!(out.join(name).is_file(), "{name}: {reply:#}");
        }
        assert_eq!(std::fs::read_to_string(out.join("bom.csv")).unwrap(), "Reference,Value,Footprint,Quantity\nR1,10k,R,1\n");
        let gerbers: Vec<String> = std::fs::read_dir(&out).unwrap().map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned()).filter(|name| name.ends_with(".gtl") || name.ends_with(".gbl")).collect();
        assert_eq!(gerbers.len(), 2, "{gerbers:?}");
        let preview = value(go(&mut engine, "return kelvin.fab({folder: 'later'}).would_write", Mode::Preview));
        assert_eq!(preview, json!("later"));
        assert!(!folder.join("later").exists());
        let refused = error(go(&mut engine, "kelvin.fab({house: 'acme'})", Mode::Apply));
        assert!(refused.contains("kicad, jlcpcb"), "{refused}");
    }

    #[test]
    fn a_failed_run_leaves_the_fab_folder_as_it_was() {
        let mut engine = seeded("fab-rollback", BOARD);
        let folder = engine.design().dir.clone();
        value(go(&mut engine, "return kelvin.fab({house: 'jlcpcb', folder: 'out', drc: false, refill: false, view3d: false})", Mode::Apply));
        let out = folder.join("out");
        let gerber = folder_bytes(&out).keys().find(|name| name.ends_with(".gtl")).expect("the bundle holds a gerber").clone();
        std::fs::write(out.join(&gerber), b"SENTINEL").unwrap();
        std::fs::write(out.join("gerbers/keep.txt"), b"keep").unwrap();
        let before = folder_bytes(&out);
        let failed = error(go(&mut engine, "kelvin.fab({house: 'jlcpcb', folder: 'out', drc: false, refill: false, view3d: false}); throw new Error('boom')", Mode::Apply));
        assert!(failed.contains("boom"), "{failed}");
        assert_eq!(folder_bytes(&out), before, "the failed run changed the fab folder");
    }
}
