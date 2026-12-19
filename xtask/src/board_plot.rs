use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use std::{env, fs};

use crate::fab_export::{compare_file, files_under, oracle_root, private_copy, Board, TIMEOUT};
use crate::oracle_run::{child_process_line, oracle_for, oracle_stored};

struct Case {
    command: &'static str,
    name: &'static str,
    args: &'static [&'static str],
    reuse: Option<&'static str>,
    boards: Option<&'static [&'static str]>,
    single_file: bool,
}

const ALL_LAYERS: &str = "F.Cu,B.Cu,In1.Cu,In2.Cu,In3.Cu,In4.Cu,In5.Cu,In6.Cu,In7.Cu,In8.Cu,In9.Cu,In10.Cu,In11.Cu,In12.Cu,In13.Cu,In14.Cu,In15.Cu,In16.Cu,In17.Cu,In18.Cu,In19.Cu,In20.Cu,In21.Cu,In22.Cu,In23.Cu,In24.Cu,In25.Cu,In26.Cu,In27.Cu,In28.Cu,In29.Cu,In30.Cu,F.Paste,B.Paste,F.SilkS,B.SilkS,F.Mask,B.Mask,Edge.Cuts,F.CrtYd,B.CrtYd,F.Fab,B.Fab,Dwgs.User,Cmts.User,Eco1.User,Eco2.User,Margin";

const CASES: &[Case] = &[
    Case { command: "gerbers", name: "x2", args: &["--layers", ALL_LAYERS], reuse: Some("gerber-x2"), boards: None, single_file: false },
    Case { command: "gerbers", name: "nox2", args: &["--no-x2", "--no-netlist", "--layers", ALL_LAYERS], reuse: Some("gerber-nox2"), boards: None, single_file: false },
    Case { command: "gerbers", name: "kicad-ext", args: &["--no-protel-ext"], reuse: None, boards: Some(&["pic_programmer", "video"]), single_file: false },
    Case { command: "gerbers", name: "drill-origin", args: &["--use-drill-file-origin"], reuse: None, boards: Some(&["CM5_MINIMA_3", "StickHub"]), single_file: false },
    Case { command: "gerbers", name: "subtract-mask", args: &["--subtract-soldermask"], reuse: None, boards: Some(&["ecc83-pp", "RoyalBlue54L-Feather"]), single_file: false },
    Case { command: "gerbers", name: "common-edge", args: &["--layers", "F.Cu,B.Cu,F.SilkS", "--common-layers", "Edge.Cuts"], reuse: None, boards: Some(&["interf_u", "tinytapeout-demo"]), single_file: false },
    Case { command: "svg", name: "multi", args: &["--mode-multi", "--layers", ALL_LAYERS], reuse: None, boards: None, single_file: false },
    Case { command: "svg", name: "single-bw", args: &["--mode-single", "--black-and-white", "--exclude-drawing-sheet", "--layers", "F.Cu,F.SilkS,F.Mask,Edge.Cuts"], reuse: None, boards: None, single_file: true },
    Case { command: "ps", name: "multi", args: &["--mode-multi", "--layers", SOME_LAYERS], reuse: None, boards: None, single_file: false },
    Case { command: "dxf", name: "multi", args: &["--mode-multi", "--layers", SOME_LAYERS], reuse: None, boards: None, single_file: false },
    Case { command: "dxf", name: "contours", args: &["--mode-multi", "--use-contours", "--layers", SOME_LAYERS], reuse: None, boards: None, single_file: false },
    Case { command: "svg", name: "crossout", args: &["--mode-multi", "--crossout-DNP-footprints-on-fab-layers", "--layers", "F.SilkS,B.SilkS,F.Mask,F.Fab,B.Fab,F.CrtYd"], reuse: None, boards: Some(&["fixture-crossout"]), single_file: false },
    Case { command: "dxf", name: "crossout", args: &["--mode-multi", "--crossout-DNP-footprints-on-fab-layers", "--layers", "F.Fab,B.Fab"], reuse: None, boards: Some(&["fixture-crossout"]), single_file: false },
    Case { command: "pdf", name: "separate", args: &["--mode-separate", "--layers", SOME_LAYERS], reuse: None, boards: None, single_file: false },
    Case { command: "pdf", name: "multipage", args: &["--mode-multipage", "--include-border-title", "--layers", SOME_LAYERS], reuse: None, boards: None, single_file: true },
];

const SOME_LAYERS: &str = "F.Cu,B.Cu,F.SilkS,B.SilkS,F.Mask,B.Mask,Edge.Cuts,F.Fab";

const QA_BOARDS: &[&str] = &[
    "api_kitchen_sink.kicad_pcb",
    "custom_pads.kicad_pcb",
    "padstacks.kicad_pcb",
    "issue10697.kicad_pcb",
    "issue3812.kicad_pcb",
    "issue4257.kicad_pcb",
    "issue14130.kicad_pcb",
    "issue18142.kicad_pcb",
    "issue22536.kicad_pcb",
    "time_calculations.kicad_pcb",
    "issue16658/issue16658.kicad_pcb",
    "issue19325/issue19325.kicad_pcb",
    "issue23451/3Rs_bv.kicad_pcb",
    "issue25021/backdrill.kicad_pcb",
    "issue25089/odb_circles.kicad_pcb",
    "variant_test/variant_test.kicad_pcb",
    "ipc2581/dielectric-sublayer.kicad_pcb",
    "ipc2581/filled-silk-circle.kicad_pcb",
    "ipc2581/textbox-border.kicad_pcb",
    "ipc2581/thirty-copper-layers.kicad_pcb",
];

fn boards() -> Vec<Board> {
    let root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let mut boards: Vec<Board> = super::corpus(&["kicad_pcb"])
        .into_iter()
        .filter(|path| path.to_string_lossy().replace('\\', "/").contains("/demos/"))
        .map(|source| Board { key: source.file_stem().expect("a board has a name").to_string_lossy().into_owned(), source })
        .collect();
    for relative in QA_BOARDS {
        let key = format!("qa-pcbnew_{}", relative.trim_end_matches(".kicad_pcb").replace('/', "_"));
        boards.push(Board { key, source: root.join("qa/data/pcbnew").join(relative) });
    }
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/board-plot");
    let mut names: Vec<String> = fs::read_dir(&fixtures).map(|entries| entries.flatten().filter_map(|entry| entry.file_name().into_string().ok()).collect()).unwrap_or_default();
    names.sort();
    for name in names {
        boards.push(Board { key: format!("fixture-{name}"), source: fixtures.join(&name).join(format!("{name}.kicad_pcb")) });
    }
    boards
}

struct Coverage {
    board: &'static str,
    case: &'static str,
    file: &'static str,
    markers: &'static [&'static str],
}

const COVERAGE: &[Coverage] = &[
    Coverage { board: "fixture-embedded-font", case: "pdf-separate", file: "embedded-font-F_Silkscreen.pdf", markers: &["/FontFile2", "/ToUnicode", "/CIDFontType2", "/W [", "/FontDescriptor", "/CIDToGIDMap", "/Identity-H"] },
    Coverage { board: "fixture-phantom-text", case: "pdf-separate", file: "phantom-text-F_Silkscreen.pdf", markers: &[" 3 Tr", "/KicadFont "] },
];

fn missing_coverage(board: &Board, key: &str, expected: &Path) -> Vec<String> {
    COVERAGE
        .iter()
        .filter(|entry| entry.board == board.key && entry.case == key)
        .flat_map(|entry| {
            let text = crate::plot::pdf_text(&fs::read(expected.join(entry.file)).unwrap_or_default());
            entry.markers.iter().filter(|marker| !text.contains(*marker)).map(|marker| format!("{}: the KiCad PDF has no `{marker}`: the fixture no longer reaches that code", entry.file)).collect::<Vec<_>>()
        })
        .collect()
}

fn arguments(case: &Case, out: &Path, board: &Path) -> Vec<String> {
    let mut argv: Vec<String> = ["pcb", "export", case.command].iter().map(|s| s.to_string()).collect();
    argv.extend(case.args.iter().map(|s| s.to_string()));
    let mut target = out.to_string_lossy().into_owned();
    if case.single_file {
        let stem = board.file_stem().expect("a board has a name").to_string_lossy();
        target.push_str(&format!("/{stem}.{}", case.command));
    } else {
        target.push('/');
    }
    argv.push("-o".into());
    argv.push(target);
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
    oracle_root().join("board-plot").join(&board.key).join(format!("{}-{}", case.command, case.name))
}

fn run_oracle(board: &Board, case: &Case) -> Result<PathBuf, String> {
    let input = private_copy(board);
    let out = oracle_dir(board, case);
    let mut command = crate::kicad_cli::command();
    command.args(arguments(case, &out, &input));
    oracle_for(&format!("{} {}-{}", board.key, case.command, case.name), &oracle_dir(board, case), &mut command, TIMEOUT, false)
}

fn comparable(name: &str, bytes: Vec<u8>) -> Vec<u8> {
    if name.ends_with(".pdf") {
        crate::plot::pdf_text(&bytes).into_bytes()
    } else if name.ends_with(".ps") {
        String::from_utf8_lossy(&bytes).split_inclusive('\n').filter(|line| !line.starts_with("%%CreationDate: ")).collect::<String>().into_bytes()
    } else {
        bytes
    }
}

#[derive(Default)]
struct Tally {
    equal_files: usize,
    different_files: usize,
    kicad_failed: usize,
}

pub fn compare(args: &[&str]) -> ExitCode {
    let mut filter = None;
    let mut format = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match *arg {
            "--format" => format = rest.next().copied(),
            other => filter = Some(other),
        }
    }
    let boards: Vec<Board> = boards().into_iter().filter(|b| filter.is_none_or(|f| b.key.contains(f))).collect();
    let cases: Vec<&Case> = CASES.iter().filter(|c| format.is_none_or(|f| c.command == f)).collect();
    let mut tallies: Vec<(String, Tally)> = Vec::new();
    let kelvin_root = oracle_root().parent().expect("the oracle directory has a parent").join("board-plot/kelvin");
    for board in &boards {
        for case in &cases {
            if case.boards.is_some_and(|only| !only.contains(&board.key.as_str())) {
                continue;
            }
            let label = format!("{} {}-{}", board.key, case.command, case.name);
            let key = format!("{}-{}", case.command, case.name);
            if !tallies.iter().any(|(k, _)| *k == key) {
                tallies.push((key.clone(), Tally::default()));
            }
            let tally = &mut tallies.iter_mut().find(|(k, _)| *k == key).expect("each case has a tally").1;
            let expected = match run_oracle(board, case) {
                Ok(expected) => expected,
                Err(reason) => {
                    tally.kicad_failed += 1;
                    println!("KICAD-FAILED {reason}");
                    continue;
                }
            };
            for problem in missing_coverage(board, &key, &expected) {
                tally.different_files += 1;
                println!("DIFF {label}: {problem}");
            }
            let actual = kelvin_root.join(&board.key).join(&key);
            let input = private_copy(board);
            let _ = fs::remove_dir_all(&actual);
            fs::create_dir_all(&actual).expect("create kelvin output directory");
            let mut argv = vec!["kicad-cli".to_string()];
            argv.extend(arguments(case, &actual, &input));
            let started = Instant::now();
            let outcome = std::panic::catch_unwind(|| kelvin_ax::cli::execute(&argv));
            let elapsed = started.elapsed().as_secs_f64();
            let paths = [&input.parent().expect("a file has a parent").to_path_buf(), &expected, &actual];
            match outcome {
                Err(_) => {
                    tally.different_files += 1;
                    println!("DIFF {label}: kelvin panicked");
                }
                Ok(outcome) if outcome.code != 0 => {
                    tally.different_files += 1;
                    println!("DIFF {label}: kelvin exit {}: {}", outcome.code, outcome.stderr.trim_end());
                }
                Ok(_) => {
                    let (mut left, mut right) = (BTreeSet::new(), BTreeSet::new());
                    files_under(&expected, &expected, &mut left);
                    files_under(&actual, &actual, &mut right);
                    let mut differences = 0;
                    for name in left.union(&right) {
                        let problem = match (left.contains(name), right.contains(name)) {
                            (true, false) => Some(format!("{name}: missing in kelvin output")),
                            (false, true) => Some(format!("{name}: only in kelvin output")),
                            _ => compare_file(name, &comparable(name, fs::read(expected.join(name)).unwrap_or_default()), &comparable(name, fs::read(actual.join(name)).unwrap_or_default()), &paths),
                        };
                        match problem {
                            Some(problem) => {
                                differences += 1;
                                println!("DIFF {label}: {problem}");
                            }
                            None => tally.equal_files += 1,
                        }
                    }
                    tally.different_files += differences;
                    if differences == 0 {
                        println!("ok   {label} ({} files, {elapsed:.1} s)", left.len());
                    }
                }
            }
        }
    }
    println!();
    let mut failing = false;
    for (key, tally) in &tallies {
        println!("{key}: equal files {}, different files {}, kicad failed {}", tally.equal_files, tally.different_files, tally.kicad_failed);
        failing |= tally.different_files > 0 || tally.kicad_failed > 0;
    }
    println!("{}", child_process_line());
    if failing { ExitCode::FAILURE } else { ExitCode::SUCCESS }
}

