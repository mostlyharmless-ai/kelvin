use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::{Duration, Instant};
use std::{env, fs};

use crate::fab::compare;
use crate::oracle_run::{child_process_line, is_known_failure, oracle_for, oracle_stored};

pub(crate) const TIMEOUT: Duration = Duration::from_secs(900);

struct Case {
    command: &'static str,
    name: &'static str,
    args: &'static [&'static str],
    output: Output,
    reuse: Option<&'static str>,
    expect: Expect,
}

#[derive(Clone, Copy, PartialEq)]
enum Expect {
    Output,
    Refusal,
    MissingBoard,
}

#[derive(Clone, Copy)]
enum Output {
    Dir,
    File(&'static str),
    Tree(&'static str),
}

const fn case(command: &'static str, name: &'static str, args: &'static [&'static str], output: Output) -> Case {
    Case { command, name, args, output, reuse: None, expect: Expect::Output }
}

const fn refused(command: &'static str, name: &'static str, args: &'static [&'static str], output: Output) -> Case {
    Case { command, name, args, output, reuse: None, expect: Expect::Refusal }
}

const fn missing(command: &'static str, output: Output) -> Case {
    Case { command, name: "missing-board", args: &[], output, reuse: None, expect: Expect::MissingBoard }
}

const REFUSAL_BOARD: &str = "qa-cli_basic_test_basic_test";

const CASES: &[Case] = &[
    Case { command: "drill", name: "merged", args: &[], output: Output::Dir, reuse: Some("drill-merged"), expect: Expect::Output },
    Case { command: "drill", name: "separate", args: &["--excellon-separate-th"], output: Output::Dir, reuse: Some("drill-separate"), expect: Expect::Output },
    Case { command: "drill", name: "gerber", args: &["--format", "gerber", "--excellon-separate-th"], output: Output::Dir, reuse: Some("drill-gerber"), expect: Expect::Output },
    case("drill", "inch-lz-route-report", &["-u", "in", "--excellon-zeros-format", "suppressleading", "--excellon-oval-format", "route", "--generate-report"], Output::Dir),
    case("drill", "tz-mirror-plot-separate-report", &["--excellon-zeros-format", "suppresstrailing", "--excellon-mirror-y", "--drill-origin", "plot", "--excellon-separate-th", "--generate-report"], Output::Dir),
    case("drill", "inch-keep-minheader", &["-u", "in", "--excellon-zeros-format", "keep", "--excellon-min-header"], Output::Dir),
    case("drill", "gerber5-plot-tenting-report", &["--format", "gerber", "--gerber-precision", "5", "--drill-origin", "plot", "--generate-tenting", "--generate-report"], Output::Dir),
    case("drill", "map-pdf", &["--generate-map"], Output::Dir),
    case("drill", "map-gerberx2-plot", &["--generate-map", "--map-format", "gerberx2", "--drill-origin", "plot"], Output::Dir),
    case("drill", "map-ps-separate", &["--generate-map", "--map-format", "ps", "--excellon-separate-th"], Output::Dir),
    case("drill", "map-dxf", &["--generate-map", "--map-format", "dxf"], Output::Dir),
    case("drill", "map-dxf-inch", &["--generate-map", "--map-format", "dxf", "-u", "in"], Output::Dir),
    case("drill", "map-svg-gerber", &["--format", "gerber", "--generate-map", "--map-format", "svg"], Output::Dir),
    case("pos", "default", &[], Output::File("pos")),
    case("pos", "csv-mm-front-nodnp", &["--format", "csv", "--units", "mm", "--side", "front", "--exclude-dnp"], Output::File("csv")),
    case("pos", "back-negx-origin-smd", &["--side", "back", "--bottom-negate-x", "--use-drill-file-origin", "--smd-only", "--units", "mm"], Output::File("pos")),
    case("pos", "csv-noth", &["--format", "csv", "--exclude-fp-th"], Output::File("csv")),
    case("pos", "gerber-front-edge", &["--format", "gerber", "--side", "front", "--gerber-board-edge"], Output::File("gbr")),
    case("pos", "gerber-back", &["--format", "gerber", "--side", "back"], Output::File("gbr")),
    case("ipcd356", "default", &[], Output::File("d356")),
    case("gencad", "default", &[], Output::File("cad")),
    case("gencad", "all-options", &["--flip-bottom-pads", "--unique-pins", "--unique-footprints", "--use-drill-origin", "--store-origin-coord"], Output::File("cad")),
    case("stats", "default", &[], Output::File("rpt")),
    case("stats", "json-in-subtract", &["--format", "json", "--units", "in", "--exclude-footprints-without-pads", "--subtract-holes-from-board", "--subtract-holes-from-copper"], Output::File("json")),
    case("ipc2581", "default", &[], Output::File("xml")),
    case("ipc2581", "b-inch-p3-bom", &["--version", "B", "--units", "in", "--precision", "3", "--bom-col-mfg-pn", "Value", "--bom-col-mfg", "Footprint", "--bom-col-dist", "ACME", "--bom-rev", "R7"], Output::File("xml")),
    case("ipc2581", "compress", &["--compress"], Output::File("zip")),
    case("odb", "default", &[], Output::File("zip")),
    case("odb", "none-inch-p4", &["--compression", "none", "--units", "in", "--precision", "4"], Output::Tree("odb")),
    case("odb", "tgz", &["--compression", "tgz"], Output::File("tgz")),
    refused("drill", "bad-format", &["--format", "svg"], Output::Dir),
    refused("drill", "bad-units", &["-u", "cm"], Output::Dir),
    refused("drill", "bad-zeros", &["--excellon-zeros-format", "none"], Output::Dir),
    refused("drill", "bad-oval", &["--excellon-oval-format", "slot"], Output::Dir),
    refused("drill", "bad-map", &["--generate-map", "--map-format", "png"], Output::Dir),
    refused("drill", "bad-origin", &["--drill-origin", "grid"], Output::Dir),
    refused("drill", "bad-precision", &["--format", "gerber", "--gerber-precision", "7"], Output::Dir),
    refused("drill", "unknown-option", &["--frobnicate"], Output::Dir),
    missing("drill", Output::Dir),
    refused("pos", "bad-format", &["--format", "xml"], Output::File("pos")),
    refused("pos", "bad-units", &["--units", "cm"], Output::File("pos")),
    refused("pos", "bad-side", &["--side", "top"], Output::File("pos")),
    refused("pos", "gerber-both", &["--format", "gerber", "--side", "both"], Output::File("gbr")),
    missing("pos", Output::File("pos")),
    refused("ipcd356", "unknown-option", &["--units", "mm"], Output::File("d356")),
    missing("ipcd356", Output::File("d356")),
    refused("gencad", "unknown-option", &["--units", "mm"], Output::File("cad")),
    missing("gencad", Output::File("cad")),
    refused("stats", "bad-format", &["--format", "xml"], Output::File("rpt")),
    refused("stats", "bad-units", &["--units", "cm"], Output::File("rpt")),
    missing("stats", Output::File("rpt")),
    refused("ipc2581", "bad-version", &["--version", "D"], Output::File("xml")),
    refused("ipc2581", "bad-units", &["--units", "cm"], Output::File("xml")),
    refused("ipc2581", "bad-precision", &["--precision", "six"], Output::File("xml")),
    missing("ipc2581", Output::File("xml")),
    refused("odb", "bad-compression", &["--compression", "rar"], Output::File("zip")),
    refused("odb", "bad-units", &["--units", "cm"], Output::File("zip")),
    missing("odb", Output::File("zip")),
];

const QA_BOARDS: &[&str] = &[
    "cli/basic_test/basic_test.kicad_pcb",
    "pcbnew/api_kitchen_sink.kicad_pcb",
    "pcbnew/custom_pads.kicad_pcb",
    "pcbnew/padstacks.kicad_pcb",
    "pcbnew/issue10697.kicad_pcb",
    "pcbnew/issue3812.kicad_pcb",
    "pcbnew/issue4257.kicad_pcb",
    "pcbnew/issue14130.kicad_pcb",
    "pcbnew/issue18142.kicad_pcb",
    "pcbnew/issue22536.kicad_pcb",
    "pcbnew/time_calculations.kicad_pcb",
    "pcbnew/issue16658/issue16658.kicad_pcb",
    "pcbnew/issue19325/issue19325.kicad_pcb",
    "pcbnew/issue23451/3Rs_bv.kicad_pcb",
    "pcbnew/issue25021/backdrill.kicad_pcb",
    "pcbnew/issue25089/odb_circles.kicad_pcb",
    "pcbnew/issue25089/odb_circle_edge_cases.kicad_pcb",
    "pcbnew/variant_test/variant_test.kicad_pcb",
    "pcbnew/ipc2581/dielectric-sublayer.kicad_pcb",
    "pcbnew/ipc2581/edgecuts-circles-only.kicad_pcb",
    "pcbnew/ipc2581/filled-silk-circle.kicad_pcb",
    "pcbnew/ipc2581/filled-tented-via.kicad_pcb",
    "pcbnew/ipc2581/textbox-border.kicad_pcb",
    "pcbnew/ipc2581/thirty-copper-layers.kicad_pcb",
    "pcbnew/ipc2581/whitespace-text.kicad_pcb",
];

pub(crate) struct Board {
    pub(crate) key: String,
    pub(crate) source: PathBuf,
}

fn boards() -> Vec<Board> {
    let root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let mut boards: Vec<Board> = super::corpus(&["kicad_pcb"])
        .into_iter()
        .filter(|path| path.to_string_lossy().replace('\\', "/").contains("/demos/"))
        .map(|source| Board { key: source.file_stem().expect("a board has a name").to_string_lossy().into_owned(), source })
        .collect();
    for relative in QA_BOARDS {
        let key = format!("qa-{}", relative.trim_end_matches(".kicad_pcb").replace('/', "_"));
        boards.push(Board { key, source: root.join("qa/data").join(relative) });
    }
    boards
}

pub(crate) fn oracle_root() -> PathBuf {
    PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml"))
}

fn kelvin_root() -> PathBuf {
    oracle_root().parent().expect("the oracle directory has a parent").join("fab-export")
}

fn selected<'a>(args: &[&str]) -> (Vec<&'a Case>, Vec<Board>) {
    let command = args.first().copied().filter(|c| *c != "all");
    let filter = args.get(1).copied();
    let cases = CASES.iter().filter(|c| command.is_none_or(|command| c.command == command)).collect();
    let boards = boards().into_iter().filter(|b| filter.is_none_or(|f| b.key.contains(f))).collect();
    (cases, boards)
}

pub(crate) fn private_copy(board: &Board) -> PathBuf {
    let work = oracle_root().join("fab-export/work").join(&board.key);
    let target = work.join(board.source.file_name().expect("a board has a name"));
    if target.exists() {
        return target;
    }
    fs::create_dir_all(&work).expect("create work directory");
    let stem = board.source.file_stem().expect("a board has a name");
    let dir = board.source.parent().expect("a file has a parent");
    for entry in fs::read_dir(dir).expect("read project directory").flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let same_stem = path.file_stem() == Some(stem);
        if path.is_file() && !name.starts_with('~') && (same_stem || name == "fp-lib-table" || name == "sym-lib-table") {
            fs::copy(&path, work.join(entry.file_name())).expect("copy project file");
        }
    }
    target
}

fn applies(case: &Case, board: &Board) -> bool {
    case.expect == Expect::Output || board.key == REFUSAL_BOARD
}

fn input_of(board: &Board, case: &Case) -> PathBuf {
    let input = private_copy(board);
    match case.expect {
        Expect::MissingBoard => input.with_file_name("missing.kicad_pcb"),
        Expect::Output | Expect::Refusal => input,
    }
}

fn output_argument(case: &Case, out: &Path, stem: &str) -> PathBuf {
    match case.output {
        Output::Dir => {
            let mut text = out.to_string_lossy().into_owned();
            text.push('/');
            PathBuf::from(text)
        }
        Output::File(extension) => out.join(format!("{stem}.{extension}")),
        Output::Tree(name) => out.join(name),
    }
}

fn arguments(case: &Case, out: &Path, board: &Path) -> Vec<String> {
    let stem = board.file_stem().expect("a board has a name").to_string_lossy().into_owned();
    let mut argv: Vec<String> = ["pcb", "export", case.command].iter().map(|s| s.to_string()).collect();
    argv.extend(case.args.iter().map(|s| s.to_string()));
    argv.push("-o".into());
    argv.push(output_argument(case, out, &stem).to_string_lossy().into_owned());
    argv.push(board.to_string_lossy().into_owned());
    argv
}

fn oracle_dir(board: &Board, case: &Case) -> PathBuf {
    if let Some(variant) = case.reuse {
        let reused = oracle_root().join("fab").join(&board.key).join(variant);
        if oracle_stored(&reused, false) {
            return reused;
        }
    }
    oracle_root().join("fab-export").join(&board.key).join(format!("{}-{}", case.command, case.name))
}

fn run_oracle(board: &Board, case: &Case) -> Result<PathBuf, String> {
    let input = input_of(board, case);
    let out = oracle_dir(board, case);
    let mut command = crate::kicad_cli::command();
    command.args(arguments(case, &out, &input));
    oracle_with(board, case, &mut command)
}

fn oracle_with(board: &Board, case: &Case, command: &mut Command) -> Result<PathBuf, String> {
    let label = format!("{} {}-{}", board.key, case.command, case.name);
    let empty_by_kicad = is_known_failure("fab-export-empty", &label);
    let found = oracle_for(&label, &oracle_dir(board, case), command, TIMEOUT, case.expect != Expect::Output || empty_by_kicad)?;
    match oracle_exit_code(&found) {
        Some(0) => Ok(found),
        code if empty_by_kicad => Err(format!("{label}: ended with exit code {code:?}")),
        _ => Ok(found),
    }
}

pub(crate) fn oracle_exit_code(dir: &Path) -> Option<i32> {
    let done = fs::read_to_string(dir.join(".done")).ok()?;
    if done.is_empty() {
        return Some(0);
    }
    done.lines().next().and_then(|line| line.trim().parse().ok())
}

fn oracle_streams(dir: &Path) -> (String, String) {
    let done = fs::read_to_string(dir.join(".done")).unwrap_or_default();
    let after_code = done.split_once("\n--- stdout\n").map_or("", |(_, rest)| rest);
    let (stdout, stderr) = after_code.split_once("--- stderr\n").unwrap_or((after_code, ""));
    (stdout.to_string(), stderr.to_string())
}

fn compare_refusal(expected: &Path, outcome: &kelvin_ax::cli::Outcome) -> Vec<String> {
    let mut problems = Vec::new();
    let code = oracle_exit_code(expected);
    if code != Some(outcome.code) {
        problems.push(format!("exit code: kicad {code:?} kelvin {}", outcome.code));
    }
    let (stdout, stderr) = oracle_streams(expected);
    for (stream, kicad, kelvin) in [("stdout", &stdout, &outcome.stdout), ("stderr", &stderr, &outcome.stderr)] {
        if kicad.replace("\r\n", "\n") != *kelvin {
            problems.push(format!("{stream}: kicad {kicad:?} kelvin {kelvin:?}"));
        }
    }
    problems
}

pub fn oracle(args: &[&str]) -> ExitCode {
    let (cases, boards) = selected(args);
    let mut failed = 0;
    for board in &boards {
        for case in cases.iter().filter(|case| applies(case, board)) {
            if let Err(reason) = run_oracle(board, case) {
                if is_known_failure("fab-export", &format!("{} {}-{}", board.key, case.command, case.name)) {
                    println!("KICAD-KNOWN {reason}");
                } else {
                    failed += 1;
                    println!("KICAD-FAILED {reason}");
                }
            }
        }
    }
    println!("oracle runs that failed: {failed}");
    println!("{}", child_process_line());
    if failed > 0 { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

#[derive(Default)]
struct Tally {
    equal: usize,
    different: usize,
    kicad_failed: usize,
    kicad_known: usize,
    first_differences: Vec<String>,
}

pub fn compare_all(args: &[&str]) -> ExitCode {
    let (cases, boards) = selected(args);
    let mut tallies: Vec<(&str, Tally)> = Vec::new();
    for case in &cases {
        if !tallies.iter().any(|(c, _)| *c == case.command) {
            tallies.push((case.command, Tally::default()));
        }
    }
    for board in &boards {
        for case in cases.iter().filter(|case| applies(case, board)) {
            let tally = &mut tallies.iter_mut().find(|(c, _)| *c == case.command).expect("each command has a tally").1;
            let label = format!("{} {}-{}", board.key, case.command, case.name);
            let expected = match run_oracle(board, case) {
                Ok(expected) => expected,
                Err(reason) => {
                    if is_known_failure("fab-export", &label) {
                        tally.kicad_known += 1;
                        println!("KICAD-KNOWN {reason}");
                    } else {
                        tally.kicad_failed += 1;
                        println!("KICAD-FAILED {reason}");
                    }
                    continue;
                }
            };
            let actual = kelvin_root().join("kelvin").join(&board.key).join(format!("{}-{}", case.command, case.name));
            let input = input_of(board, case);
            let _ = fs::remove_dir_all(&actual);
            fs::create_dir_all(&actual).expect("create kelvin output directory");
            let mut argv = vec!["kicad-cli".to_string()];
            argv.extend(arguments(case, &actual, &input));
            let started = Instant::now();
            let outcome = std::panic::catch_unwind(|| kelvin_ax::cli::execute(&argv));
            kelvin_engine::cache::finish_writes();
            let elapsed = started.elapsed().as_secs_f64();
            let problems = match outcome {
                Err(_) => vec!["kelvin panicked".to_string()],
                Ok(outcome) if case.expect != Expect::Output => {
                    let mut problems = compare_refusal(&expected, &outcome);
                    let (mut left, mut right) = (BTreeSet::new(), BTreeSet::new());
                    files_under(&expected, &expected, &mut left);
                    files_under(&actual, &actual, &mut right);
                    if left != right {
                        problems.push(format!("files: kicad {left:?} kelvin {right:?}"));
                    }
                    problems
                }
                Ok(outcome) if outcome.code != 0 => vec![format!("kelvin exit {}: {}", outcome.code, outcome.stderr.trim_end())],
                Ok(_) => compare_trees(&expected, &actual, case, &[&input.parent().expect("a file has a parent").to_path_buf(), &expected, &actual]),
            };
            if problems.is_empty() {
                tally.equal += 1;
                println!("ok   {label} ({elapsed:.1} s)");
            } else {
                tally.different += problems.len();
                for problem in &problems {
                    println!("DIFF {label}: {problem}");
                }
                tally.first_differences.push(format!("{label}: {}", problems[0]));
            }
        }
    }
    let mut failing = false;
    println!();
    for (command, tally) in &tallies {
        println!("{command}: equal {}, different {}, kicad failed {}, known kicad failures {}", tally.equal, tally.different, tally.kicad_failed, tally.kicad_known);
        failing |= tally.different > 0 || tally.kicad_failed > 0;
    }
    println!("{}", child_process_line());
    if failing { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

pub(crate) fn files_under(root: &Path, dir: &Path, out: &mut BTreeSet<String>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(root, &path, out);
        } else if !entry.file_name().to_string_lossy().starts_with('.') {
            out.insert(path.strip_prefix(root).expect("below the root").to_string_lossy().replace('\\', "/"));
        }
    }
}

fn compare_trees(expected: &Path, actual: &Path, case: &Case, paths: &[&PathBuf]) -> Vec<String> {
    let (mut left, mut right) = (BTreeSet::new(), BTreeSet::new());
    files_under(expected, expected, &mut left);
    files_under(actual, actual, &mut right);
    let mut problems = Vec::new();
    for name in left.union(&right) {
        match (left.contains(name), right.contains(name)) {
            (true, false) => problems.push(format!("{name}: missing in kelvin output")),
            (false, true) => problems.push(format!("{name}: only in kelvin output")),
            _ => {
                let (a, b) = (fs::read(expected.join(name)).unwrap_or_default(), fs::read(actual.join(name)).unwrap_or_default());
                if let Some(problem) = compare_file(name, &a, &b, paths) {
                    problems.push(problem);
                }
            }
        }
    }
    if case.command == "drill" && problems.is_empty() {
        problems.extend(compare_holes(expected, actual));
    }
    problems
}

const DRILL_MAP_PITCH_UM: f64 = 20.0;

fn compare_holes(expected: &Path, actual: &Path) -> Vec<String> {
    let (left, right) = match (compare::load(expected), compare::load(actual)) {
        (Ok(left), Ok(right)) => (left, right),
        (Err(error), _) | (_, Err(error)) => return vec![format!("fab-compare: {error}")],
    };
    let mut problems = Vec::new();
    for (key, entry) in &left {
        let Some(other) = right.get(key) else {
            problems.push(format!("fab-compare: {key} has no partner"));
            continue;
        };
        let (missing, extra, _) = compare::compare_holes(&entry.image.holes(), &other.image.holes(), 0.0);
        if !missing.is_empty() || !extra.is_empty() {
            problems.push(format!("fab-compare: {key}: {} holes missing, {} extra", missing.len(), extra.len()));
        }
        let is_drill_map = entry.image.file_function.as_ref().is_some_and(|function| function.file_type() == "Drillmap");
        if is_drill_map {
            let raster = compare::raster_diff(&entry.image, &other.image, DRILL_MAP_PITCH_UM);
            if raster.diff_pixels > 0 {
                problems.push(format!("fab-compare: {key}: {} pixels differ in {} regions", raster.diff_pixels, raster.regions));
            }
        }
    }
    problems
}

pub(crate) fn compare_file(name: &str, a: &[u8], b: &[u8], paths: &[&PathBuf]) -> Option<String> {
    if a == b {
        return None;
    }
    if name.ends_with(".zip") {
        return compare_archives(name, kelvin_engine::pcb::export::archive::unzip(a), kelvin_engine::pcb::export::archive::unzip(b), paths);
    }
    if name.ends_with(".tgz") {
        return compare_archives(name, kelvin_engine::pcb::export::archive::untgz(a), kelvin_engine::pcb::export::archive::untgz(b), paths);
    }
    let (left, right) = if name.ends_with(".pdf") {
        (normalize(crate::plot::pdf_text(a).as_bytes(), paths), normalize(crate::plot::pdf_text(b).as_bytes(), paths))
    } else {
        (normalize(a, paths), normalize(b, paths))
    };
    if left == right {
        return None;
    }
    let (left_lines, right_lines): (Vec<&str>, Vec<&str>) = (left.lines().collect(), right.lines().collect());
    let index = left_lines.iter().zip(&right_lines).position(|(x, y)| x != y).unwrap_or(left_lines.len().min(right_lines.len()));
    let shown = |lines: &[&str]| lines.get(index).map_or("<end of file>".to_string(), |line| line.chars().take(160).collect());
    Some(format!("{name}: line {}: kicad `{}` kelvin `{}` ({} vs {} lines)", index + 1, shown(&left_lines), shown(&right_lines), left_lines.len(), right_lines.len()))
}

fn compare_archives(
    name: &str,
    left: Option<Vec<(String, Vec<u8>)>>,
    right: Option<Vec<(String, Vec<u8>)>>,
    paths: &[&PathBuf],
) -> Option<String> {
    let (Some(left), Some(right)) = (left, right) else { return Some(format!("{name}: an archive does not read")) };
    let names = |entries: &[(String, Vec<u8>)]| entries.iter().map(|(n, _)| n.clone()).collect::<Vec<_>>();
    if names(&left) != names(&right) {
        return Some(format!("{name}: entries {:?} vs {:?}", names(&left), names(&right)));
    }
    left.iter().zip(&right).find_map(|((entry, a), (_, b))| compare_file(&format!("{name}/{entry}"), a, b, paths))
}

struct XmlBlock<'a> {
    head: &'a str,
    children: Vec<XmlBlock<'a>>,
    tail: Option<&'a str>,
}

fn indent_of(line: &str) -> usize {
    line.len() - line.trim_start_matches(' ').len()
}

fn parse_blocks<'a>(lines: &[&'a str], at: &mut usize, indent: usize) -> Vec<XmlBlock<'a>> {
    let mut blocks = Vec::new();
    while *at < lines.len() && indent_of(lines[*at]) == indent && !lines[*at].trim_start().starts_with("</") {
        let head = lines[*at];
        *at += 1;
        let children = parse_blocks(lines, at, indent + 2);
        let tail = (*at < lines.len() && indent_of(lines[*at]) == indent && lines[*at].trim_start().starts_with("</")).then(|| {
            *at += 1;
            lines[*at - 1]
        });
        blocks.push(XmlBlock { head, children, tail });
    }
    blocks
}

fn write_blocks(blocks: &[XmlBlock], out: &mut String) {
    for block in blocks {
        out.push_str(block.head);
        out.push('\n');
        let sorted = ["<Set", "<LayerFeature", "<Avl ", "<LogisticHeader", "<Step ", "<DictionaryUser", "<DictionaryStandard", "<DictionaryLineDesc"].iter().any(|tag| block.head.trim_start().starts_with(tag));
        if sorted {
            let mut texts: Vec<String> = block.children.iter().map(|child| {
                let mut text = String::new();
                write_blocks(std::slice::from_ref(child), &mut text);
                text
            }).collect();
            texts.sort();
            texts.iter().for_each(|text| out.push_str(text));
        } else {
            write_blocks(&block.children, out);
        }
        if let Some(tail) = block.tail {
            out.push_str(tail);
            out.push('\n');
        }
    }
}

const IPC2581_NUMBERED_IDS: [&str; 13] =
    ["PADSTACK", "LINE", "CIRCLE", "RECT", "OVAL", "ROUNDRECT", "RECTCHAMFERED", "TRAPEZOID", "CUSTOM", "UCIRCLE", "URECT", "UPOLY", "VENDOR"];

fn mask_numbered_ids(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('"') {
        out.push_str(&rest[..=start]);
        rest = &rest[start + 1..];
        let end = rest.find('"').unwrap_or(rest.len());
        let value = &rest[..end];
        let masked = value.rsplit_once('_').filter(|(prefix, number)| {
            IPC2581_NUMBERED_IDS.contains(prefix) && !number.is_empty() && number.bytes().all(|b| b.is_ascii_digit())
        });
        let random_reference = value.strip_prefix("NOREF_").is_some_and(|id| id.len() == 8 && id.bytes().all(|b| b.is_ascii_hexdigit()));
        match masked {
            Some((prefix, _)) => {
                out.push_str(prefix);
                out.push_str("_#");
            }
            None if random_reference => out.push_str("NOREF_#"),
            None => out.push_str(value),
        }
        out.push_str(&rest[end..(end + 1).min(rest.len())]);
        rest = &rest[(end + 1).min(rest.len())..];
    }
    out.push_str(rest);
    out
}

fn unoriented_rectangle(line: &str) -> String {
    let attribute = |name: &str| line.split_once(&format!(" {name}=\"")).and_then(|(_, rest)| rest.split_once('"')).map(|(value, _)| value.to_string());
    let (Some(width), Some(height)) = (attribute("width"), attribute("height")) else { return line.to_string() };
    if !line.trim_start().starts_with("<RectRound ") || width.parse::<f64>().ok() <= height.parse::<f64>().ok() {
        return line.to_string();
    }
    line.replacen(&format!(" width=\"{width}\""), &format!(" width=\"{height}\""), 1)
        .replacen(&format!(" height=\"{height}\""), &format!(" height=\"{width}\""), 1)
}

// Forced by KiCad: two runs of `pcb export ipc2581` on one board write the same blocks in another order and some rectangles with width and height swapped (12,568 differing lines on pic_programmer, 2026-11-22).
fn canonical_ipc2581(text: &str) -> String {
    let text = mask_numbered_ids(text);
    let oriented: Vec<String> = text.lines().scan("", |previous, line| {
        let out = if previous.trim() == "<UserSpecial>" { unoriented_rectangle(line) } else { line.to_string() };
        *previous = line;
        Some(out)
    }).collect();
    let lines: Vec<&str> = oriented.iter().map(String::as_str).collect();
    let mut at = 1;
    let blocks = parse_blocks(&lines, &mut at, 0);
    let mut out = format!("{}\n", lines[0]);
    write_blocks(&blocks, &mut out);
    for line in &lines[at..] {
        out.push_str(line);
        out.push('\n');
    }
    out
}

const ODB_TEXT_ATTRIBUTES: [&str; 3] = [".string", ".geometry", ".net_name"];

// Forced by KiCad: two runs of `pcb export odb` on one board write ZIP files of 160,264 and 160,104 bytes (pic_programmer, 2026-11-22); the numbered symbol, name and text tables and the record order follow the run.
fn canonical_odb_features(text: &str) -> String {
    let lines: Vec<&str> = text.lines().collect();
    let (mut symbols, mut names, mut texts) = (BTreeMap::new(), BTreeMap::new(), BTreeMap::new());
    let mut header = Vec::new();
    let mut records: Vec<String> = Vec::new();
    let mut in_features = false;
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        index += 1;
        if !in_features {
            if line == "#Layer features" {
                in_features = true;
                index += 1;
            } else if let Some((n, name)) = line.strip_prefix('$').and_then(|rest| rest.split_once(' ')) {
                symbols.insert(n.to_string(), name.to_string());
            } else if let Some((n, name)) = line.strip_prefix('@').and_then(|rest| rest.split_once(' ')) {
                names.insert(n.to_string(), name.to_string());
            } else if let Some((n, value)) = line.strip_prefix('&').and_then(|rest| rest.split_once(' ')) {
                texts.insert(n.to_string(), value.to_string());
            } else if !line.starts_with('#') && !line.is_empty() {
                header.push(line.to_string());
            }
            continue;
        }
        let mut record = line.to_string();
        if line.starts_with("S ") {
            while index < lines.len() {
                record.push('\n');
                record.push_str(lines[index]);
                index += 1;
                if lines[index - 1] == "SE" {
                    break;
                }
            }
        }
        let (first, rest) = record.split_once('\n').unwrap_or((record.as_str(), ""));
        let (body, attributes) = first.split_once(" ;").unwrap_or((first.trim_end(), ""));
        let mut tokens: Vec<String> = body.split(' ').map(str::to_string).collect();
        let symbol_at = match tokens.first().map(String::as_str) {
            Some("L") => Some(5),
            Some("A") => Some(7),
            Some("P") => Some(3),
            _ => None,
        };
        if let Some(token) = symbol_at.and_then(|at| tokens.get_mut(at)) {
            *token = format!("${}", symbols.get(token.as_str()).cloned().unwrap_or_else(|| token.clone()));
        }
        let mut resolved: Vec<String> = attributes
            .split(',')
            .filter(|attribute| !attribute.is_empty())
            .map(|attribute| {
                let (id, value) = attribute.split_once('=').unwrap_or((attribute, ""));
                let name = names.get(id).cloned().unwrap_or_else(|| id.to_string());
                let value = if ODB_TEXT_ATTRIBUTES.contains(&name.as_str()) { texts.get(value).cloned().unwrap_or_default() } else { value.to_string() };
                format!("{name}={value}")
            })
            .collect();
        resolved.sort();
        let mut canonical = format!("{} ;{}", tokens.join(" "), resolved.join(","));
        if !rest.is_empty() {
            canonical.push('\n');
            canonical.push_str(rest);
        }
        records.push(canonical);
    }
    records.sort();
    let mut symbol_names: Vec<&String> = symbols.values().collect();
    symbol_names.sort();
    let mut out = header.join("\n");
    out.push_str("\n#symbols\n");
    for name in symbol_names {
        out.push_str(name);
        out.push('\n');
    }
    out.push_str("#features\n");
    for record in records {
        out.push_str(&record);
        out.push('\n');
    }
    out
}

// Forced by KiCad: the feature id at the end of each FID line is a number of the run.
fn mask_odb_feature_ids(text: &str) -> String {
    text.split_inclusive('\n')
        .map(|line| match line.strip_prefix("FID ").and_then(|rest| rest.rsplit_once(' ')) {
            Some((head, _)) => format!("FID {head} #\n"),
            None => line.to_string(),
        })
        .collect()
}

// Forced by KiCad: the output names the folder of the run and KiCad's build version.
fn normalize(bytes: &[u8], paths: &[&PathBuf]) -> String {
    let mut text = String::from_utf8_lossy(bytes).into_owned();
    for path in paths {
        text = replace_path(&text, &path.to_string_lossy());
    }
    text = text.replace(kelvin_engine::pcb::export::BUILD_VERSION, "<VERSION>").replace("10.0.8", "<VERSION>");
    mask_dates(&canonical_fab_output(text))
}

pub(crate) fn canonical_fab_output(mut text: String) -> String {
    if text.starts_with("<?xml") && text.contains("\n<IPC-2581 ") {
        text = canonical_ipc2581(&text);
    }
    if text.starts_with("UNITS=") && text.contains("\n#Num Features\n") {
        text = canonical_odb_features(&text);
    }
    if text.contains("\nHDR KiCad EDA ") {
        text = mask_odb_feature_ids(&text);
    }
    // Forced by KiCad: three runs of `pcb export gencad` on pic_programmer give PART "6.2K" or "5,1K" at line 45 and "220nF" or "10nF" at line 7: KiCad picks the value of one footprint of each package by heap address.
    let gencad = text.starts_with("$HEADER\nGENCAD") || text.starts_with("$HEADER\r\nGENCAD");
    let mut devices = false;
    text = text
        .split_inclusive('\n')
        .map(|line| {
            if gencad && line.starts_with('$') {
                devices = line.trim_end() == "$DEVICES";
            }
            if line.starts_with("- Date: ") {
                "- Date: <DATE>\n"
            } else if line.starts_with("%%CreationDate: ") {
                "%%CreationDate: <DATE>
"
            } else if line.starts_with("CREATION_DATE=") || line.starts_with("SAVE_DATE=") {
                "ODB_DATE=<DATE>\n"
            } else if devices && line.starts_with("PART \"") {
                "PART <VALUE OF ONE FOOTPRINT, CHOSEN BY HEAP ADDRESS IN KICAD>\n"
            } else if devices && line.starts_with("PACKAGE \"") {
                "PACKAGE <LIBRARY ID OF THE SAME FOOTPRINT>\n"
            } else {
                line
            }
        })
        .collect();
    text
}

fn replace_path(text: &str, path: &str) -> String {
    let (bytes, pattern) = (text.as_bytes(), path.as_bytes());
    let same = |a: u8, b: u8| a == b || (matches!(a, b'/' | b'\\') && matches!(b, b'/' | b'\\'));
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if !pattern.is_empty() && bytes.len() - index >= pattern.len() && bytes[index..index + pattern.len()].iter().zip(pattern).all(|(a, b)| same(*a, *b)) {
            out.extend_from_slice(b"<PATH>");
            index += pattern.len();
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).expect("the text stays UTF-8")
}

// Forced by KiCad: the files carry the date and time of the run.
fn mask_dates(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut index = 0;
    let digits = |at: usize, count: usize| bytes.len() >= at + count && bytes[at..at + count].iter().all(u8::is_ascii_digit);
    while index < bytes.len() {
        let is_date = digits(index, 4) && bytes.get(index + 4) == Some(&b'-') && digits(index + 5, 2) && bytes.get(index + 7) == Some(&b'-') && digits(index + 8, 2);
        if is_date && (index == 0 || !bytes[index - 1].is_ascii_digit()) {
            let mut end = index + 10;
            if matches!(bytes.get(end), Some(b'T' | b' ')) && digits(end + 1, 2) && bytes.get(end + 3) == Some(&b':') {
                end += 1;
                while end < bytes.len() && (bytes[end].is_ascii_digit() || matches!(bytes[end], b':' | b'+' | b'-' | b'.')) {
                    end += 1;
                }
            }
            out.push_str("<DATE>");
            index = end;
            continue;
        }
        let character = text[index..].chars().next().expect("index is on a character boundary");
        out.push(character);
        index += character.len_utf8();
    }
    out
}

pub fn print_normalized(file: &str) -> ExitCode {
    match fs::read(file) {
        Ok(bytes) => {
            print!("{}", normalize(&bytes, &[]));
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("{file}: {error}");
            ExitCode::FAILURE
        }
    }
}

