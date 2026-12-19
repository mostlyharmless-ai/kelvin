use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Mutex;
use std::time::{Duration, Instant};
use std::{env, fs, thread};

use kelvin_engine::gerber;

use crate::oracle_run::{child_process_line, is_known_failure, oracle_for};

pub mod compare;
mod mutate;
mod pbm;
mod render;
mod store_check;

pub fn run(command: &str, args: &[&str]) -> ExitCode {
    match (command, args) {
        ("fab-oracle", []) => oracle(),
        ("fab-store-check", []) => store_check::run(),
        ("fab-parse", [first, rest @ ..]) => parse(&[first].into_iter().chain(rest).map(PathBuf::from).collect::<Vec<_>>()),
        ("fab-compare", _) => compare::run(args),
        ("fab-mutate", _) => mutate::run(args),
        ("fab-vs-pbm", _) => pbm::run(args),
        ("fab-render", _) => render::run(args),
        _ => {
            eprintln!("usage: cargo xtask fab-oracle | fab-parse <dir>... | fab-compare <dir-a> <dir-b> [options] | fab-mutate <src> <dst> pad|track|drill");
            ExitCode::FAILURE
        }
    }
}

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(&path, out);
        } else {
            out.push(path);
        }
    }
}

fn parse(dirs: &[PathBuf]) -> ExitCode {
    let mut files = Vec::new();
    for dir in dirs {
        files_under(dir, &mut files);
    }
    files.sort();
    let (mut parsed, mut skipped, mut with_messages, mut panics, mut items) = (0, 0, 0, 0, 0usize);
    let started = Instant::now();
    let mut parse_time = Duration::ZERO;
    for path in &files {
        let Ok(bytes) = fs::read(path) else { continue };
        if !is_fab_file(path, &bytes) {
            skipped += 1;
            continue;
        }
        let parse_started = Instant::now();
        let outcome = std::panic::catch_unwind(|| match gerber::detect_file(path, &bytes) {
            gerber::FileKind::Excellon => gerber::read_excellon(&bytes, gerber::ExcellonDefaults::default()),
            gerber::FileKind::Gerber => gerber::read_gerber(&bytes),
        });
        parse_time += parse_started.elapsed();
        match outcome {
            Ok(image) => {
                parsed += 1;
                items += image.items.len();
                if !image.messages.is_empty() {
                    with_messages += 1;
                    println!("MESSAGES {} ({} items)", path.display(), image.items.len());
                    for message in image.messages.iter().take(5) {
                        println!("    {}", message.trim_end());
                    }
                }
            }
            Err(_) => {
                panics += 1;
                println!("PANIC {}", path.display());
            }
        }
    }
    println!("files parsed {parsed}, skipped (not Gerber or Excellon) {skipped}, with messages {with_messages}, panics {panics}, items {items}, total {:.2} s, parsing only {:.2} s", started.elapsed().as_secs_f64(), parse_time.as_secs_f64());
    if panics == 0 && with_messages == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

const NON_COPPER_LAYERS: &str = "F.Paste,B.Paste,F.SilkS,B.SilkS,F.Mask,B.Mask,Edge.Cuts,F.CrtYd,B.CrtYd,F.Fab,B.Fab,Dwgs.User,Cmts.User,Eco1.User,Eco2.User,Margin";

fn oracle() -> ExitCode {
    let out_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("fab");
    let boards: Vec<PathBuf> = super::corpus(&["kicad_pcb"]).into_iter().filter(|path| path.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/").contains("/demos/")).collect();
    let pending = Mutex::new(boards);
    let failures = Mutex::new(Vec::new());
    thread::scope(|scope| {
        for worker in 0..1 {
            let (pending, failures, out_root) = (&pending, &failures, &out_root);
            scope.spawn(move || {
                loop {
                    let Some(board) = pending.lock().expect("no worker panics while it holds the lock").pop() else { return };
                    let stem = board.file_stem().expect("a board has a name").to_string_lossy().into_owned();
                    let work = out_root.parent().expect("the fab directory has a parent").join(format!("work-fab-{worker}"));
                    let private_board = copy_project(&board, &work);
                    for variant in Variant::ALL {
                        let out = out_root.join(&stem).join(variant.name);
                        let mut command = crate::kicad_cli::command();
                        command.args(variant.arguments).arg("-o").arg(&out);
                        if variant.name.starts_with("gerber") {
                            command.args(["--layers", &layer_list()]);
                        }
                        command.arg(&private_board);
                        let name = format!("{stem}/{}", variant.name);
                        if let Err(reason) = oracle_for(&name, &out, &mut command, Duration::from_secs(1800), is_known_failure("fab-oracle-empty", &name)) {
                            failures.lock().expect("no worker panics while it holds the lock").push(reason);
                        }
                    }
                    let _ = fs::remove_dir_all(&work);
                    println!("done {stem}");
                }
            });
        }
    });
    let failures = failures.into_inner().expect("no worker panics while it holds the lock");
    println!("failed variants: {}", failures.len());
    println!("{}", child_process_line());
    for failure in &failures {
        println!("FAIL {failure}");
    }
    if failures.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

struct Variant {
    name: &'static str,
    arguments: &'static [&'static str],
}

impl Variant {
    const ALL: [Variant; 5] = [
        Variant { name: "gerber-x2", arguments: &["pcb", "export", "gerbers"] },
        Variant { name: "gerber-nox2", arguments: &["pcb", "export", "gerbers", "--no-x2", "--no-netlist"] },
        Variant { name: "drill-merged", arguments: &["pcb", "export", "drill"] },
        Variant { name: "drill-separate", arguments: &["pcb", "export", "drill", "--excellon-separate-th"] },
        Variant { name: "drill-gerber", arguments: &["pcb", "export", "drill", "--format", "gerber", "--excellon-separate-th"] },
    ];
}

fn layer_list() -> String {
    let inner: Vec<String> = (1..=30).map(|n| format!("In{n}.Cu")).collect();
    format!("F.Cu,B.Cu,{},{NON_COPPER_LAYERS}", inner.join(","))
}

fn copy_project(board: &Path, work: &Path) -> PathBuf {
    let _ = fs::remove_dir_all(work);
    fs::create_dir_all(work).expect("create work directory");
    let project_dir = board.parent().expect("a file has a parent");
    for entry in fs::read_dir(project_dir).expect("read project directory").flatten() {
        let path = entry.path();
        if path.is_file() && !entry.file_name().to_string_lossy().starts_with('~') {
            fs::copy(&path, work.join(entry.file_name())).expect("copy project file");
        }
    }
    work.join(board.file_name().expect("a board has a name"))
}

const FAB_EXTENSIONS: [&str; 15] = ["gbr", "drl", "gtl", "gbl", "gts", "gbs", "gto", "gbo", "gtp", "gbp", "gko", "gm1", "gml", "exc", "xln"];

fn is_fab_file(path: &Path, bytes: &[u8]) -> bool {
    path.extension().and_then(|extension| extension.to_str()).is_some_and(|extension| FAB_EXTENSIONS.iter().any(|known| extension.eq_ignore_ascii_case(known))) || gerber::is_excellon(bytes) || gerber::is_rs274(bytes)
}
