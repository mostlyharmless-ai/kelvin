use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use kelvin_engine::pcb;
use kelvin_engine::properties::{self, Cx, ItemMut, PropError, walk};
use kelvin_engine::sch;

const KNOWN_CHANGES: &[(&str, &str)] = &[
    ("PCB_BARCODE", "Width"),
    ("PCB_BARCODE", "Height"),
    ("EDA_TEXT", "Thickness"),
    ("EDA_SHAPE", "Fill"),
    ("LIB_SYMBOL", "Define as Power Symbol"),
    ("SCH_LINE", "Line Style"),
    ("PCB_DIMENSION_BASE", "Override Text"),
    ("BOARD_CONNECTED_ITEM", "Net"),
    ("PCB_TUNING_PATTERN", "Target Length"),
    ("PCB_TUNING_PATTERN", "Target Delay"),
    ("PCB_TUNING_PATTERN", "Target Skew"),
    ("PCB_TUNING_PATTERN", "Target Skew Delay"),
    ("SCH_TEXT", "Text Size"),
    ("SCH_FIELD", "Text Size"),
    ("EDA_SHAPE", "Line Style"),
    ("EDA_SHAPE", "Radius"),
    ("EDA_SHAPE", "Angle"),
    ("PAD", "Corner Radius Size"),
    ("PAD", "Size X"),
    ("ZONE", "Layer"),
    ("SCH_BUS_ENTRY_BASE", "Line Width"),
    ("SCH_LABEL_BASE", "Shape"),
    ("PCB_TUNING_PATTERN", "Net"),
];

const KNOWN_WITH_RENDER_CACHE: &[(&str, &str)] = &[
    ("EDA_TEXT", "Bold"),
    ("EDA_TEXT", "Font"),
    ("EDA_TEXT", "Height"),
    ("EDA_TEXT", "Horizontal Justification"),
    ("EDA_TEXT", "Italic"),
    ("EDA_TEXT", "Mirrored"),
    ("EDA_TEXT", "Orientation"),
    ("EDA_TEXT", "Vertical Justification"),
    ("EDA_TEXT", "Width"),
];

const KNOWN_WITHOUT_INSTANCES: &[(&str, &str)] = &[("SCH_SYMBOL", "Reference"), ("SCH_SYMBOL", "Unit")];

#[derive(Default)]
struct Tally {
    known_changes: usize,
    rejected: Vec<String>,
    files: usize,
    skipped: Vec<String>,
    items: usize,
    read: usize,
    unported_reads: BTreeMap<String, usize>,
    set: usize,
    partial_skipped: usize,
    readback_differs: Vec<String>,
    set_errors: Vec<String>,
    byte_failures: Vec<String>,
}

struct Subject {
    name: String,
    fresh: Box<dyn Fn() -> Option<Box<dyn Document>>>,
}

trait Document {
    fn walk(&mut self, visit: &mut dyn FnMut(ItemMut, &Cx));
    fn text(&self) -> String;
}

struct Board {
    board: pcb::board::Board,
    net_classes: Vec<String>,
}

impl Document for Board {
    fn walk(&mut self, visit: &mut dyn FnMut(ItemMut, &Cx)) {
        walk::walk_board_with(&mut self.board, &self.net_classes, |item, cx| visit(item, cx));
    }

    fn text(&self) -> String {
        pcb::write_board(&self.board)
    }
}

struct Sheet {
    schematic: sch::Schematic,
    index: usize,
}

impl Document for Sheet {
    fn walk(&mut self, visit: &mut dyn FnMut(ItemMut, &Cx)) {
        let path = self.schematic.hierarchy.iter().find(|p| p.screen == self.index).map(|p| p.path.clone()).unwrap_or_default();
        walk::walk_screen(&mut self.schematic.screens[self.index].screen, &path, |item, cx| visit(item, cx));
    }

    fn text(&self) -> String {
        sch::write_screen(&self.schematic.screens[self.index].screen, &self.schematic.save_context(self.index))
    }
}

struct Library(sch::SymbolLib);

impl Document for Library {
    fn walk(&mut self, visit: &mut dyn FnMut(ItemMut, &Cx)) {
        walk::walk_symbol_lib(&mut self.0, |item, cx| visit(item, cx));
    }

    fn text(&self) -> String {
        sch::write_symbol_lib(&self.0)
    }
}

fn adds_instance(reference: &str, written: &str) -> bool {
    written.lines().filter(|line| line.trim_start().starts_with("(path \"")).any(|line| !reference.contains(line))
}

fn first_difference(want: &str, got: &str) -> String {
    let (w, g): (Vec<&str>, Vec<&str>) = (want.split('\n').collect(), got.split('\n').collect());
    let line = w.iter().zip(&g).position(|(a, b)| a != b).unwrap_or(w.len().min(g.len()));
    format!("line {}: want {:?} got {:?}", line + 1, w.get(line), g.get(line))
}

fn sweep(subject: &Subject, tally: &mut Tally) {
    let Some(mut document) = (subject.fresh)() else {
        tally.skipped.push(subject.name.clone());
        return;
    };
    tally.files += 1;
    let reference = document.text();
    let mut touched: BTreeMap<(String, String), usize> = BTreeMap::new();
    document.walk(&mut |mut item, cx| {
        tally.items += 1;
        let kind = item.kind();
        for listed in properties::available(cx, &item.as_ref()) {
            let prop = listed.prop;
            let read = catch_unwind(AssertUnwindSafe(|| properties::get(cx, &item.as_ref(), prop.name)));
            let Ok(read) = read else {
                tally.set_errors.push(format!("{} {kind:?} {}: get: panic", subject.name, prop.name));
                continue;
            };
            let value = match read {
                Ok(value) => {
                    tally.read += 1;
                    value
                }
                Err(PropError::SetterIncomplete(_)) => {
                    *tally.unported_reads.entry(format!("{}.{}", listed.owner.name, prop.name)).or_default() += 1;
                    continue;
                }
                Err(e) => {
                    tally.set_errors.push(format!("{} {kind:?} {}: get: {e}", subject.name, prop.name));
                    continue;
                }
            };
            let Some(accessor) = properties::core::accessor_of(&listed) else { continue };
            if accessor.set.is_none() || prop.read_only {
                continue;
            }
            if !accessor.incomplete.is_empty() {
                tally.partial_skipped += 1;
                continue;
            }
            let written = catch_unwind(AssertUnwindSafe(|| properties::set(cx, &mut item, prop.name, value.clone())));
            let Ok(written) = written else {
                tally.set_errors.push(format!("{} {kind:?} {}: set: panic", subject.name, prop.name));
                continue;
            };
            match written {
                Ok(()) => {
                    tally.set += 1;
                    *touched.entry((listed.owner.name.to_string(), prop.name.to_string())).or_default() += 1;
                    match properties::get(cx, &item.as_ref(), prop.name) {
                        Ok(after) if after == value => {}
                        _ if KNOWN_CHANGES.contains(&(listed.owner.name, prop.name)) => {}
                        other => tally.readback_differs.push(format!("{} {kind:?} {}: {value:?} then {other:?}", subject.name, prop.name)),
                    }
                }
                Err(PropError::ReadOnly | PropError::NotAvailable) => {}
                Err(PropError::SetterIncomplete(_)) => tally.partial_skipped += 1,
                Err(e @ (PropError::TooLarge { .. } | PropError::TooSmall { .. } | PropError::Invalid(_))) => {
                    tally.rejected.push(format!("{} {kind:?} {}: {e}", subject.name, prop.name));
                }
                Err(e) => tally.set_errors.push(format!("{} {kind:?} {}: set {value:?}: {e}", subject.name, prop.name)),
            }
        }
    });
    if document.text() == reference {
        return;
    }
    for (class, name) in touched.into_keys() {
        let Some(mut single) = (subject.fresh)() else { continue };
        let reference = single.text();
        single.walk(&mut |mut item, cx| {
            let Some(listed) = properties::find(item.kind(), &name) else { return };
            if listed.owner.name != class || !properties::available(cx, &item.as_ref()).iter().any(|l| l.prop.name == name) {
                return;
            }
            if let Ok(value) = properties::get(cx, &item.as_ref(), &name) {
                let _ = properties::set(cx, &mut item, &name, value);
            }
        });
        let written = single.text();
        let key = (class.as_str(), name.as_str());
        let known = KNOWN_CHANGES.contains(&key)
            || (reference.contains("(render_cache") && KNOWN_WITH_RENDER_CACHE.contains(&key))
            || (adds_instance(&reference, &written) && KNOWN_WITHOUT_INSTANCES.contains(&(class.as_str(), name.as_str())));
        if written != reference && known {
            tally.known_changes += 1;
        } else if written != reference {
            if let Ok(dir) = env::var("KELVIN_SWEEP_DUMP") {
                let stem = format!("{dir}/{}.{class}.{name}", subject.name.replace('/', "_"));
                let _ = fs::write(format!("{stem}.want"), &reference);
                let _ = fs::write(format!("{stem}.got"), &written);
            }
            tally.byte_failures.push(format!("{} {class}.{name}: {}", subject.name, first_difference(&reference, &written)));
        }
    }
}

fn name_of(path: &Path, ref_root: &Path) -> String {
    path.strip_prefix(ref_root).unwrap_or(path).to_string_lossy().replace('\\', "/")
}

fn net_classes_of(path: &Path, nets: &[String]) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path.with_extension("kicad_pro")) else { return Vec::new() };
    let Ok(project) = kelvin_engine::project::project_file::ProjectFile::parse(&text) else { return Vec::new() };
    properties::net_class_names(nets, &project.net_settings())
}

fn load_board(path: &Path) -> Option<Box<dyn Document>> {
    let source = String::from_utf8_lossy(&fs::read(path).ok()?).into_owned();
    let board = pcb::parse_board(&source).ok()?;
    let net_classes = net_classes_of(path, &board.nets);
    Some(Box::new(Board { board, net_classes }))
}

fn load_sheet(path: &Path) -> Option<Box<dyn Document>> {
    for pro in super::sch::project_candidates(path) {
        if let Some(schematic) = super::sch::editor_project(&pro)
            && let Some(index) = schematic.screens.iter().position(|loaded| loaded.file == path)
        {
            return Some(Box::new(Sheet { schematic, index }));
        }
    }
    let schematic = sch::load_schematic(path, "").ok()?;
    Some(Box::new(Sheet { schematic, index: 0 }))
}

fn load_library(path: &Path) -> Option<Box<dyn Document>> {
    let source = fs::read_to_string(path).ok()?.replace("\r\n", "\n");
    Some(Box::new(Library(sch::parse_symbol_lib(&source).ok()?)))
}

fn subjects(ref_root: &Path, extension: &str, load: fn(&Path) -> Option<Box<dyn Document>>) -> Vec<Subject> {
    let only = env::var("KELVIN_SWEEP_ONLY").ok();
    let max_bytes: u64 = env::var("KELVIN_SWEEP_MAX_BYTES").ok().and_then(|v| v.parse().ok()).unwrap_or(u64::MAX);
    super::corpus(&[extension])
        .into_iter()
        .filter(|path| only.as_ref().is_none_or(|o| name_of(path, ref_root).contains(o.as_str())))
        .filter(|path| fs::metadata(path).is_ok_and(|m| m.len() <= max_bytes))
        .skip(env::var("KELVIN_SWEEP_SKIP").ok().and_then(|v| v.parse().ok()).unwrap_or(0))
        .take(env::var("KELVIN_SWEEP_TAKE").ok().and_then(|v| v.parse().ok()).unwrap_or(usize::MAX))
        .map(|path| Subject { name: name_of(&path, ref_root), fresh: Box::new(move || load(&path)) })
        .collect()
}

fn report(label: &str, subjects: &[Subject], failed: &mut bool) {
    let mut tally = Tally::default();
    let progress = env::var("KELVIN_SWEEP_PROGRESS").is_ok();
    for subject in subjects {
        if progress {
            eprintln!("{label} {}", subject.name);
        }
        sweep(subject, &mut tally);
    }
    let unported: usize = tally.unported_reads.values().sum();
    println!(
        "{label}: files {}, not loaded {}, items {}, properties read {}, not readable (getter not ported) {}, properties set {}, partial setters skipped {}",
        tally.files,
        tally.skipped.len(),
        tally.items,
        tally.read,
        unported,
        tally.set,
        tally.partial_skipped
    );
    println!(
        "{label}: known KiCad non-identity sets {}, validator rejections of the value read {}
{label}: failures: get or set errors {}, read-back differs {}, saved bytes differ {}",
        tally.known_changes,
        tally.rejected.len(),
        tally.set_errors.len(),
        tally.readback_differs.len(),
        tally.byte_failures.len()
    );
    for name in &tally.skipped {
        println!("  not loaded {name}");
    }
    let mut rejected: BTreeMap<&str, usize> = BTreeMap::new();
    for line in &tally.rejected {
        let key = line.split_once(' ').map_or(line.as_str(), |(_, rest)| rest).split(": ").next().unwrap_or_default();
        *rejected.entry(key).or_default() += 1;
    }
    for (key, n) in &rejected {
        println!("  rejected {key} x{n}");
    }
    for (key, n) in &tally.unported_reads {
        println!("  not readable {key} x{n}");
    }
    let all: Vec<&String> = tally.set_errors.iter().chain(&tally.readback_differs).chain(&tally.byte_failures).collect();
    let mut counted: BTreeMap<String, usize> = BTreeMap::new();
    for line in &all {
        let key = line.split_once(' ').map_or(line.as_str(), |(_, rest)| rest).split(": ").next().unwrap_or_default().to_string();
        *counted.entry(key).or_default() += 1;
    }
    for (key, n) in counted.iter().take(80) {
        println!("  FAIL {key} x{n}");
    }
    let mut shown = std::collections::BTreeSet::new();
    for line in &all {
        let key = line.split_once(' ').map_or(line.as_str(), |(_, rest)| rest).split(": ").next().unwrap_or_default();
        if shown.insert(key.to_string()) && shown.len() <= 80 {
            println!("  e.g. {line}");
        }
    }
    *failed |= !all.is_empty() || unported > 0;
}

pub fn sweep_all() -> ExitCode {
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let mut failed = false;
    let kinds = env::var("KELVIN_SWEEP_KINDS").unwrap_or_else(|_| "pcb,sch,lib".to_string());
    let wanted = |kind: &str| kinds.split(',').any(|k| k == kind);
    if wanted("pcb") {
        report("pcb", &subjects(&ref_root, "kicad_pcb", load_board), &mut failed);
    }
    if wanted("sch") {
        report("sch", &subjects(&ref_root, "kicad_sch", load_sheet), &mut failed);
    }
    if wanted("lib") {
        report("lib", &subjects(&ref_root, "kicad_sym", load_library), &mut failed);
    }
    if failed { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}
