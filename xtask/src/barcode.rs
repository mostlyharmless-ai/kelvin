use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;
use std::{env, fs};

use kelvin_engine::pcb::item::Drawing;
use kelvin_engine::pcb::out::quote;
use kelvin_engine::pcb::parse_board;

const KICAD_CLI_TIMEOUT: Duration = Duration::from_secs(900);
const LONG_TEXT: usize = 500;

struct Case {
    name: String,
    kind: &'static str,
    layer: &'static str,
    board: String,
}

struct Shape {
    label: &'static str,
    text: String,
    size: (f64, f64),
    text_height: f64,
}

fn root() -> PathBuf {
    PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("barcode")
}

fn template_header() -> String {
    let path = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml"))
        .join("kicad/qa/data/pcbnew/issue24525/issue24525.kicad_pcb");
    let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let end = text.find("\t(gr_rect").expect("the template has a board outline after its setup");
    text[..end].replace("\r\n", "\n").replace("\t\t\t(pngdpi 300)\n\t\t\t(pngantialias yes)\n", "")
}

fn repeated(unit: &str, length: usize) -> String {
    unit.chars().cycle().take(length).collect()
}

fn strings(kind: &str) -> Vec<Shape> {
    let one_dimensional = matches!(kind, "code39" | "code128");
    let normal = if one_dimensional { (60.0, 15.0) } else { (30.0, 30.0) };
    let (small, large) = if one_dimensional { ((3.0, 1.0), (250.0, 50.0)) } else { ((1.0, 1.0), (200.0, 200.0)) };
    let (longest, too_long) = match kind {
        "code39" => (repeated("ABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789-. $/+%", 86), repeated("ABCDEFGHIJKLMNOPQRSTUVWXYZ", 87)),
        "code128" => (repeated("Ab1", 90), repeated("Ab1", 300)),
        "datamatrix" => (repeated("0123456789", 3116), repeated("0123456789", 3200)),
        "qr" => (repeated("ABCDEFGHIJKLMNOPQRSTUVWXYZ $%*+-./:", 4296), repeated("0123456789", 7200)),
        _ => (repeated("0123456789", 35), repeated("0123456789", 36)),
    };
    let plain = |label, text: &str| Shape { label, text: text.to_string(), size: normal, text_height: 2.0 };
    vec![
        plain("digits", "0123456789"),
        plain("digits40", "1234567890123456789012345678901234567890"),
        plain("upper", "HELLO WORLD"),
        plain("lower", "hello world"),
        plain("mixed", "Hello World 123"),
        plain("punct", "!#$%&'()*+,-./:;<=>?@[]^_{|}~"),
        plain("accents", "Caf\u{e9} \u{dc}n\u{ef}code \u{f1}"),
        plain("kanji", "\u{65e5}\u{672c}\u{8a9e}\u{30c6}\u{30ad}\u{30b9}\u{30c8}"),
        plain("empty", ""),
        plain("one", "A"),
        plain("digit", "7"),
        Shape { label: "longest-small", text: longest.clone(), size: small, text_height: 0.2 },
        Shape { label: "longest-large", text: longest, size: large, text_height: 8.0 },
        plain("too-long", &too_long),
        plain("spaces", "  "),
        plain("variable", "${LAYER}"),
        plain("newline", "Line1\nLine2"),
        plain("pair", "00"),
        plain("ean13", "4006381333931"),
        plain("url", "https://kicad.org/?q=1&r=%20ok"),
    ]
}

fn mm(value: f64) -> String {
    format!("{value}")
}

#[allow(clippy::too_many_arguments)]
fn barcode_text(
    kind: &str,
    ecc: Option<&str>,
    layer: &str,
    at: (f64, f64, f64),
    size: (f64, f64),
    text: &str,
    text_height: f64,
    hide: bool,
    knockout: bool,
    margins: Option<(f64, f64)>,
) -> String {
    let mut out = String::from("\t(barcode\n");
    out += &format!("\t\t(at {} {} {})\n", mm(at.0), mm(at.1), mm(at.2));
    out += &format!("\t\t(layer \"{layer}\")\n\t\t(size {} {})\n", mm(size.0), mm(size.1));
    out += &format!("\t\t(text {})\n\t\t(text_height {})\n\t\t(type {kind})\n", quote(text), mm(text_height));
    if let Some(ecc) = ecc {
        out += &format!("\t\t(ecc_level {ecc})\n");
    }
    out += &format!("\t\t(hide {})\n\t\t(knockout {})\n", if hide { "yes" } else { "no" }, if knockout { "yes" } else { "no" });
    if let Some((x, y)) = margins {
        out += &format!("\t\t(margins {} {})\n", mm(x), mm(y));
    }
    out += "\t\t(uuid \"800b831e-bdad-4262-a72f-2b366ec9a516\")\n\t)\n";
    out
}

fn cases(filter: Option<&str>) -> Vec<Case> {
    let header = template_header();
    let page = |barcode: String| format!("{header}\t(gr_rect\n\t\t(start 100 70.5)\n\t\t(end 200 116)\n\t\t(stroke\n\t\t\t(width 0.05)\n\t\t\t(type default)\n\t\t)\n\t\t(fill no)\n\t\t(layer \"Edge.Cuts\")\n\t\t(uuid \"aa0cc8e6-9e9e-4759-9190-a573b2307875\")\n\t)\n{barcode}\t(embedded_fonts no)\n)\n");
    let kinds: [(&'static str, &[Option<&str>]); 5] = [
        ("code39", &[None]),
        ("code128", &[None]),
        ("datamatrix", &[None]),
        ("qr", &[Some("L"), Some("M"), Some("Q"), Some("H")]),
        ("microqr", &[Some("L"), Some("M"), Some("Q")]),
    ];
    let mut list = Vec::new();
    for (kind, eccs) in kinds {
        for ecc in eccs {
            for shape in strings(kind) {
                for knockout in [false, true] {
                    for text_on in [true, false] {
                        if text_on && shape.text.len() > LONG_TEXT {
                            continue;
                        }
                        let name = format!(
                            "{kind}-{}-{}-{}-{}",
                            ecc.unwrap_or("none"),
                            shape.label,
                            if knockout { "ko" } else { "plain" },
                            if text_on { "text" } else { "notext" }
                        );
                        let barcode = barcode_text(kind, *ecc, "F.SilkS", (150.0, 93.0, 0.0), shape.size, &shape.text, shape.text_height, !text_on, knockout, None);
                        list.push(Case { name, kind, layer: "F.SilkS", board: page(barcode) });
                    }
                }
            }
        }
    }
    for (kind, eccs) in kinds {
        let ecc = eccs[0];
        let size = if matches!(kind, "code39" | "code128") { (41.000001, 12.0) } else { (25.000001, 25.000001) };
        let variants = [
            ("back-rotated", "B.SilkS", (151.3, 92.7, 33.3), size, true, true, Some((3.0, 2.0))),
            ("copper-quarter", "F.Cu", (140.0, 90.0, 90.0), (28.0, 31.0), false, false, None),
            ("back-copper", "B.Cu", (160.0, 100.0, 180.0), (20.0, 20.0), true, true, None),
        ];
        for (label, layer, at, size, knockout, text_on, margins) in variants {
            let barcode = barcode_text(kind, ecc, layer, at, size, "Kelvin 1234", 1.5, !text_on, knockout, margins);
            list.push(Case { name: format!("{kind}-variant-{label}"), kind, layer, board: page(barcode) });
        }
    }
    list.retain(|case| filter.is_none_or(|f| case.name.contains(f)));
    list
}

fn run(command: &mut Command) -> bool {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    crate::oracle_run::run_oracle(command, KICAD_CLI_TIMEOUT, &[0]).is_ok()
}

fn read(path: &Path) -> String {
    String::from_utf8_lossy(&fs::read(path).unwrap_or_default()).replace("\r\n", "\n")
}

fn upgrade_unchanged(case: &Case, directory: &Path) -> bool {
    let marker = directory.join("upgrade.txt");
    if let Ok(result) = fs::read_to_string(&marker) {
        return result == "same";
    }
    let work = directory.join("upgrade");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).expect("create the upgrade directory");
    let board = work.join("board.kicad_pcb");
    fs::write(&board, &case.board).expect("write the board");
    let finished = run(crate::kicad_cli::command().args(["pcb", "upgrade", "--force"]).arg(&board));
    let expected = case.board.replace("41.000001", "41").replace("25.000001", "25");
    let same = finished && read(&board) == expected;
    if finished {
        fs::write(&marker, if same { "same" } else { "different" }).expect("write the marker");
    }
    let _ = fs::remove_dir_all(&work);
    same
}

fn kicad_regions(case: &Case, directory: &Path) -> Option<Vec<Vec<(i64, i64)>>> {
    let output = directory.join("gerber");
    if !output.join("done").exists() {
        let work = directory.join("work");
        let _ = fs::remove_dir_all(&work);
        let _ = fs::remove_dir_all(&output);
        fs::create_dir_all(&work).expect("create the work directory");
        fs::create_dir_all(&output).expect("create the output directory");
        let board = work.join("board.kicad_pcb");
        fs::write(&board, &case.board).expect("write the board");
        let finished = run(crate::kicad_cli::command()
            .args(["pcb", "export", "gerbers", "--no-x2", "--no-netlist", "--precision", "6", "--layers", case.layer, "--output"])
            .arg(&output)
            .arg(&board));
        let _ = fs::remove_dir_all(&work);
        if !finished {
            return None;
        }
        fs::write(output.join("done"), "").expect("write the marker");
    }
    let layer_file = fs::read_dir(&output).ok()?.flatten().map(|e| e.path()).find(|p| {
        p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.starts_with('g') && e != "gbrjob")
    })?;
    Some(gerber_regions(&read(&layer_file)))
}

fn gerber_regions(text: &str) -> Vec<Vec<(i64, i64)>> {
    let mut regions = Vec::new();
    let mut current: Option<Vec<(i64, i64)>> = None;
    let (mut x, mut y) = (0i64, 0i64);
    for line in text.lines() {
        let line = line.trim_end_matches('*');
        if line == "G36" {
            current = Some(Vec::new());
        } else if line == "G37" {
            if let Some(mut region) = current.take() {
                if region.len() > 1 && region.first() == region.last() {
                    region.pop();
                }
                regions.push(region);
            }
        } else if let (Some(region), true) = (current.as_mut(), line.starts_with('X') || line.starts_with('Y')) {
            let body = line.split('D').next().unwrap_or(line);
            let number = |axis: char| -> Option<i64> {
                let start = body.find(axis)? + 1;
                let end = body[start..].find(|c: char| !(c == '-' || c.is_ascii_digit())).map_or(body.len(), |n| start + n);
                body[start..end].parse().ok()
            };
            if let Some(value) = number('X') {
                x = value;
            }
            if let Some(value) = number('Y') {
                y = value;
            }
            region.push((x, -y));
        }
    }
    regions
}

fn port_regions(case: &Case) -> Result<(Vec<Vec<(i64, i64)>>, String), String> {
    let board = parse_board(&case.board).map_err(|e| format!("parse: {e}"))?;
    let barcode = board
        .drawings
        .iter()
        .find_map(|drawing| if let Drawing::Barcode(b) = drawing { Some(b) } else { None })
        .ok_or("no barcode after parsing")?;
    let shape = barcode.assemble(&board, None);
    let mut plotted = shape.poly.clone_drop_triangulation();
    plotted.fracture(true);
    let mut regions = Vec::new();
    for i in 0..plotted.outline_count() {
        let outline = plotted.coutline(i);
        regions.push((0..outline.point_count()).map(|k| (i64::from(outline.cpoint(k).x), i64::from(outline.cpoint(k).y))).collect());
    }
    Ok((regions, shape.last_error))
}

fn first_difference(port: &[Vec<(i64, i64)>], kicad: &[Vec<(i64, i64)>]) -> String {
    if port.len() != kicad.len() {
        return format!("{} polygons against {} from KiCad", port.len(), kicad.len());
    }
    for (index, (a, b)) in port.iter().zip(kicad).enumerate() {
        if a.len() != b.len() {
            return format!("polygon {index}: {} vertices against {}", a.len(), b.len());
        }
        if let Some(vertex) = a.iter().zip(b).position(|(p, k)| p != k) {
            return format!("polygon {index} vertex {vertex}: {:?} against {:?}", a[vertex], b[vertex]);
        }
    }
    "equal".into()
}

#[derive(Default)]
struct Tally {
    equal: usize,
    equal_empty: usize,
    different: usize,
    upgrade_changed: usize,
    kicad_failed: usize,
}

pub fn compare(args: &[&str]) -> ExitCode {
    let root = root();
    let mut tally: BTreeMap<&'static str, Tally> = BTreeMap::new();
    let mut problems = Vec::new();
    let all = cases(args.first().copied());
    for (done, case) in all.iter().enumerate() {
        let directory = root.join("cases").join(&case.name);
        fs::create_dir_all(&directory).expect("create the case directory");
        fs::write(directory.join("board.kicad_pcb"), &case.board).expect("write the case board");
        let entry = tally.entry(case.kind).or_default();
        if !upgrade_unchanged(case, &directory) {
            entry.upgrade_changed += 1;
            problems.push(format!("UPGRADE {}: kicad-cli pcb upgrade changed the board", case.name));
        }
        let Some(kicad) = kicad_regions(case, &directory) else {
            entry.kicad_failed += 1;
            problems.push(format!("KICAD {}: kicad-cli failed", case.name));
            continue;
        };
        match port_regions(case) {
            Ok((port, error)) => {
                let dump = |regions: &[Vec<(i64, i64)>]| regions.iter().map(|r| format!("{r:?}
")).collect::<String>();
                let _ = fs::write(directory.join("port.txt"), dump(&port));
                let _ = fs::write(directory.join("kicad.txt"), dump(&kicad));
                let difference = first_difference(&port, &kicad);
                if difference == "equal" {
                    entry.equal += 1;
                    if port.is_empty() {
                        entry.equal_empty += 1;
                    }
                } else {
                    entry.different += 1;
                    problems.push(format!("DIFF {}: {difference}{}", case.name, if error.is_empty() { String::new() } else { format!(" (port error: {error})") }));
                }
            }
            Err(error) => {
                entry.different += 1;
                problems.push(format!("DIFF {}: {error}", case.name));
            }
        }
        if (done + 1) % 100 == 0 {
            eprintln!("{} of {} cases", done + 1, all.len());
        }
    }
    let (mut different, mut failed) = (0, 0);
    for (kind, t) in &tally {
        println!(
            "{kind}: equal {} (of which empty {}), different {}, upgrade changed {}, kicad-cli failed {}",
            t.equal, t.equal_empty, t.different, t.upgrade_changed, t.kicad_failed
        );
        different += t.different;
        failed += t.upgrade_changed + t.kicad_failed;
    }
    for problem in problems.iter().take(60) {
        println!("{problem}");
    }
    if problems.len() > 60 {
        println!("... and {} more", problems.len() - 60);
    }
    println!("cases: {}, different: {different}, harness failures: {failed}", all.len());
    println!("{}", crate::oracle_run::child_process_line());
    if different == 0 && failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
