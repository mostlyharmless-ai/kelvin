#[cfg(feature = "alloc-count")]
mod alloc_count;
#[cfg(feature = "alloc-count")]
#[global_allocator]
static ALLOCATOR: alloc_count::Counting = alloc_count::Counting;
mod action_audit;
mod actions;
mod agent_text;
mod barcode;
mod bench;
mod bench_agent;
mod bench_ax;

#[global_allocator]
static ALLOCATOR: route_bench::Counting = route_bench::Counting;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;
use std::{env, fs, thread};

use kelvin_engine::sexpr::{self, FormatMode};

mod board_plot;
mod package;
mod comments;
mod feedback;
mod release_tests;
mod test_bar;
mod file_size;
mod empty_hint;
mod swallow;
mod scenes;
mod scene_honesty;
mod readme_claims;
mod dead_pub;
mod dup_fn;
mod theme_scan;
mod words;
mod kicad_cli;
mod fp_svg;
mod cli;
mod cli_jobs;
mod core;
mod design_blocks;
mod kipy;
mod kipy_wx;
mod pcbnew_compare;
mod drawing_sheet;
mod erc;
mod import_misc;
mod import_altium_sch;
mod import_compare;
mod import_qa_cadstar;
mod legacy_lib;
mod library;
mod project;
mod fab;
mod fab_export;
mod gerber_export;
mod import_cadstar_sch;
mod import_pads_sch;
mod import_project_sch;
mod import_eagle;
mod import_eagle_project;
mod import_easyeda;
mod fp_assign;
mod fp_edit;
mod generators;
mod plot;
mod plot_order;
mod netlist;
mod oracle_run;
mod fs_util;
mod netlist_read;
mod parity;
mod variants;
mod sch;
mod sch_edit;
mod pcb_open_save;
mod sch_open_save;
mod sch_scene;
mod settings;
mod settings_migrate;
mod pcb;
mod properties;
mod properties_sweep;
mod pcb_scene;
mod connectivity;
mod triangulation;
mod drc;
mod drc_rules;
mod font;
mod font_oracle;
mod frame_times;
mod bench_app;
mod pcb_edit;
mod pcm_live;
mod pns;
mod model3d;
mod model3d_export;
mod brep_read;
mod u3d_read;
mod hyperlynx;
mod idf;
mod step;
mod render3d;
mod route_bench;
mod router_bench;
mod router_fixtures;
mod router_vs_freerouting;
mod router_review_pack;
mod router;
mod sim;
mod specctra;
mod symbol_edit;
mod rule_editor;
mod vcs;
mod text_vars;
mod sync;
mod kernel_fuzz;
mod zones;
mod zones_attack;
mod api;
mod cache_compare;
mod weird;

const DESIGN_EXTENSIONS: [&str; 4] = ["kicad_pcb", "kicad_sch", "kicad_sym", "kicad_mod"];

static PRIVATE_WORK: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

pub(crate) fn private_work(shared: PathBuf) -> PathBuf {
    let path = PathBuf::from(format!("{}-{}", shared.display(), std::process::id()));
    let mut known = PRIVATE_WORK.lock().expect("the work list is not poisoned");
    if !known.contains(&path) {
        known.push(path.clone());
    }
    path
}

pub(crate) fn publish_file(temporary: &Path, final_path: &Path) -> std::io::Result<()> {
    fs::rename(temporary, final_path).or_else(|_| fs::copy(temporary, final_path).map(|_| ()).and_then(|()| fs::remove_file(temporary)))
}

fn network_check() -> ExitCode {
    let log = std::env::temp_dir().join(kelvin_engine::offline::LOG_NAME);
    let recorded = fs::read_to_string(&log).unwrap_or_default();
    let (self_test, attempts): (Vec<&str>, Vec<&str>) = recorded.lines().partition(|line| {
        let attempt = line.split_once(" | thread").map_or(*line, |(attempt, _)| attempt);
        attempt.contains(kelvin_engine::offline::SELF_TEST_HOST)
    });
    if self_test.is_empty() {
        println!("network-check: the guard did not run (no self-test line in {}): run `cargo te` first", log.display());
        return ExitCode::FAILURE;
    }
    for attempt in &attempts {
        println!("{attempt}");
    }
    println!("network-check: {} attempts, guard active", attempts.len());
    if attempts.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn main() -> ExitCode {
    keep_kicad_cli_out_of_the_user_settings();
    zones::memo_from_env();
    let code = run();
    eprintln!("{}", oracle_run::child_process_line());
    kelvin_engine::cache::finish_writes();
    let (hits, misses, writes) = kelvin_engine::cache::counters();
    if hits + misses + writes > 0 {
        eprintln!("cache: {hits} hits, {misses} misses, {writes} writes");
    }
    for path in PRIVATE_WORK.lock().expect("the work list is not poisoned").drain(..) {
        let _ = fs::remove_dir_all(path);
    }
    code
}

fn keep_kicad_cli_out_of_the_user_settings() {
    let private = kicad_cli::private_config();
    if env::var_os("KICAD_CACHE_HOME").is_none_or(|folder| folder.is_empty()) {
        unsafe { env::set_var("KICAD_CACHE_HOME", private.with_file_name("kicad-cache")) };
    }
    if env::var_os("KICAD_CONFIG_HOME").is_none_or(|folder| folder.is_empty()) {
        unsafe { env::set_var("KICAD_CONFIG_HOME", private) };
    }
}

fn run() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["roundtrip"] => roundtrip(None),
        ["roundtrip", filter] => roundtrip(Some(filter)),
        ["weird", rest @ ..] => weird::run(rest),
        ["oracle", kind @ ("drc" | "erc")] => oracle(kind),
        ["project-roundtrip"] => project::roundtrip(),
        ["gen-actions"] => actions::gen_actions(),
        ["cli-parity"] => cli::parity(),
        ["board-plot-compare", rest @ ..] => board_plot::compare(rest),
        ["fp-svg-compare", rest @ ..] => fp_svg::compare(rest),
        ["cli-jobs-compare", rest @ ..] if rest.len() <= 2 => cli_jobs::compare_all(rest),
        ["fab-export-compare", rest @ ..] if rest.len() <= 2 => fab_export::compare_all(rest),
        ["fab-export-oracle", rest @ ..] if rest.len() <= 2 => fab_export::oracle(rest),
        ["fab-export-canon", file] => fab_export::print_normalized(file),
        [command, rest @ ..] if command.starts_with("fab-") => fab::run(command, rest),
        ["sch-roundtrip", filter @ ..] => sch::roundtrip(filter.first().copied()),
        ["sch-write", file] => sch::write_one(file.as_ref()),
        ["sch-open-save"] => sch_open_save::run(None),
        ["sch-open-save", filter] => sch_open_save::run(Some(filter)),
        ["pcb-open-save"] => pcb_open_save::run(None),
        ["pcb-open-save", filter] => pcb_open_save::run(Some(filter)),
        ["core-fuzz", rest @ ..] => core::fuzz(rest),
        ["sch-scene-compare", filter @ ..] => sch_scene::compare(filter.first().copied()),
        ["frame-times", rest @ ..] => frame_times::run(rest),
        ["bench-app", rest @ ..] => bench_app::run(rest),
        ["bench-agent", rest @ ..] => bench_agent::run(rest),
        ["bench-ax", rest @ ..] => bench_ax::run(rest),
        ["bench", rest @ ..] => bench::run(rest),
        ["bench-phases", rest @ ..] => bench::phases(rest),
        ["settings"] => settings::corpus(),
        ["settings-migrate", rest @ ..] if rest.len() <= 1 => settings_migrate::compare_all(rest.first().copied()),
        ["properties-check"] => properties::check(),
        ["properties-dump"] => properties::dump(),
        ["properties-sweep"] => properties_sweep::sweep_all(),
        ["drawing-sheet-compare"] => drawing_sheet::compare(),
        ["plot-compare", rest @ ..] => plot::compare(rest),
        ["sym-compare", rest @ ..] => plot::sym_compare(rest),
        ["plot-order", rest @ ..] => plot_order::run(rest),
        ["gerber-export-roundtrip", rest @ ..] if rest.len() <= 1 => gerber_export::run_gate(rest.first().copied()),
        ["variants", rest @ ..] if rest.len() <= 1 => variants::compare(rest),
        ["pcb-roundtrip", rest @ ..] if rest.len() <= 1 => pcb::pcb_roundtrip(rest.first().copied()),
        ["erc-compare", rest @ ..] => erc::compare(rest),
        ["pcb-scene-compare", rest @ ..] if rest.len() <= 1 => pcb_scene::compare(rest.first().copied()),
        ["erc-proof", rest @ ..] => erc::proof(rest),
        ["erc-oracle", rest @ ..] => erc::oracle(rest),
        ["legacy-lib-compare", filter @ ..] => legacy_lib::compare(filter.first().copied()),
        ["import-misc", rest @ ..] => import_misc::compare(rest),
        ["netlist-compare", rest @ ..] => netlist::compare(rest),
        ["netlist-oracle", rest @ ..] => netlist::fill_oracle(rest),
        ["netlist-write", format, file] => netlist::write_one(format, file.as_ref()),
        ["netlist-read"] => netlist_read::compare(),
        ["sch-build"] => sch_edit::build(),
        ["fp-assign-gate", rest @ ..] => fp_assign::gate(rest),
        ["fp-edit-oracle", rest @ ..] if rest.len() <= 2 => fp_edit::oracle(rest),
        ["symbol-edit"] => symbol_edit::gate(),
        ["design-blocks"] => design_blocks::gate(),
        ["kipy"] => kipy::gate(false),
        ["kipy", "--corpus"] => kipy::gate(true),
        ["kipy-wx"] => kipy_wx::gate(),
        ["pcbnew-compare", rest @ ..] => pcbnew_compare::gate(rest),
        ["pcbnew-helpers"] => pcbnew_compare::helpers(),
        ["sch-edit-oracle", rest @ ..] if rest.len() <= 3 => sch_edit::oracle(rest),
        ["drc-compare", rest @ ..] => drc::compare(rest),
        ["cache-compare"] => cache_compare::compare(),
        ["cache-compare-run", work] => cache_compare::run_boards(work.as_ref()),
        ["drc-proof", rest @ ..] => drc::proof(rest),
        ["drc-rules", rest @ ..] => drc_rules::compare(rest),
        ["connectivity-compare", rest @ ..] if rest.len() <= 1 => connectivity::compare(rest.first().copied()),
        ["ipc356-compare", rest @ ..] if rest.len() <= 1 => connectivity::ipc356_compare(rest.first().copied()),
        ["connectivity-digest", rest @ ..] => connectivity::digest(rest),
        ["engine-open-time", file] => connectivity::engine_open_time(file),
        ["triangulation-digest", rest @ ..] => triangulation::digest(rest),
        ["triangulation-time", rest @ ..] => triangulation::time(rest),
        ["pcb-edit-bench", board] => pcb_edit::bench(board),
        ["pcb-edit-oracle", rest @ ..] => pcb_edit::oracle(rest),
        ["pcb-tables-oracle", rest @ ..] if rest.len() <= 1 => pcb_edit::tables(rest),
        ["pcb-edit-parity"] => pcb_edit::parity(),
        ["action-audit"] => action_audit::run(),
        ["parity", date] => parity::report(date),
        ["parity-without-oracle"] => parity::without_oracle(),
        ["pcm-live", folder] => pcm_live::run(folder),
        ["comments", rest @ ..] => comments::run(rest),
        ["feedback", rest @ ..] => feedback::run(rest),
        ["test-bar"] => test_bar::run(&[]),
        ["release-tests"] => release_tests::run(&[]),
        ["file-size"] => file_size::run(&[]),
        ["swallow"] => swallow::run(&[]),
        ["readme-claims"] => readme_claims::run(),
        ["scene-honesty", rest @ ..] => scene_honesty::run(rest),
        ["scenes", rest @ ..] => scenes::run(rest),
        ["dead-pub"] => dead_pub::run(&[]),
        ["dup-fn"] => dup_fn::run(&[]),
        ["empty-hint"] => empty_hint::run(&[]),
        ["theme-check"] => theme_scan::run(&[]),
        ["words", rest @ ..] => words::run(rest),
        ["agent-text", rest @ ..] => agent_text::run(rest),
        ["package", rest @ ..] => package::run(rest),
        ["package-check", folder] => package::check(folder, None),
        ["package-check", folder, "--archives", archives] => package::check(folder, Some(archives)),
        ["journey-oracle", kind @ ("drc" | "drc-saved" | "erc" | "sym" | "fp" | "gerbers" | "drills" | "drills-separate"), input, output] => kicad_cli::journey(kind, input, output),
        ["kicad-cli-check"] => kicad_cli::check(),
        ["network-check"] => network_check(),
        ["barcode-compare", rest @ ..] if rest.len() <= 1 => barcode::compare(rest),
        ["pns-regressions"] => pns::regressions(false),
        ["pns-regressions", "kicad7"] => pns::regressions(true),
        ["model3d-compare", rest @ ..] if rest.len() <= 2 => model3d::compare(rest),
        ["render-cache-compare", rest @ ..] if rest.len() <= 1 => font::render_cache_compare(rest.first().copied()),
        ["font-oracle", rest @ ..] if rest.len() <= 1 => font_oracle::run(rest),
        ["hyperlynx-check"] => hyperlynx::check(None),
        ["hyperlynx-check", filter] => hyperlynx::check(Some(filter)),
        ["specctra-compare", rest @ ..] if rest.len() <= 1 => specctra::compare(rest),
        ["specctra-ses-make", rest @ ..] if rest.len() <= 1 => specctra::ses_make(rest),
        ["specctra-ses-compare", rest @ ..] if rest.len() <= 1 => specctra::ses_compare(rest),
        ["step-check", rest @ ..] if rest.len() <= 2 => step::check(rest),
        ["idf-check"] => idf::check(None),
        ["idf-check", filter] => idf::check(Some(filter)),
        ["render3d-compare", rest @ ..] if rest.len() <= 1 => render3d::compare(render3d::Gate::Plain, rest.first().copied()),
        ["render3d-compare-models", rest @ ..] if rest.len() <= 1 => render3d::compare(render3d::Gate::Models, rest.first().copied()),
        ["render3d-compare-step", rest @ ..] if rest.len() <= 1 => render3d::compare(render3d::Gate::Step, rest.first().copied()),
        ["render3d-compare-presets", rest @ ..] if rest.len() <= 1 => render3d::compare(render3d::Gate::Presets, rest.first().copied()),
        ["render3d-compare-quality", rest @ ..] if rest.len() <= 1 => render3d::compare(render3d::Gate::Quality, rest.first().copied()),
        ["render3d-bench", rest @ ..] if rest.len() <= 1 => render3d::bench(rest.first().copied()),
        ["router-vs-freerouting", rest @ ..] => router_vs_freerouting::run(rest),
        ["router-review-pack", rest @ ..] => router_review_pack::run(rest),
        ["route-oracle", rest @ ..] if rest.len() <= 2 => router::route_oracle(rest),
        ["route-bench", rest @ ..] => route_bench::run(rest),
        ["router-fixtures", rest @ ..] => router_fixtures::run(rest),
        ["import-cadstar", rest @ ..] => import_cadstar_sch::run(rest),
        ["import-pads", rest @ ..] => import_pads_sch::run(rest),
        ["import-project-sch", rest @ ..] => import_project_sch::run(rest),
        ["import-altium", rest @ ..] => import_altium_sch::run(rest),
        ["import-eagle", rest @ ..] => import_eagle::run(rest),
        ["import-easyeda", rest @ ..] => import_easyeda::run(rest),
        ["import-compare", rest @ ..] if !rest.is_empty() => import_compare::compare(rest),
        ["import-qa-cadstar"] => import_qa_cadstar::run(),
        ["sim-compare", rest @ ..] if rest.len() <= 1 => sim::compare(rest),
        ["rule-editor"] => rule_editor::gate(),
        ["vcs"] => vcs::gate(),
        ["zones-oracle", rest @ ..] if rest.len() <= 1 => zones::oracle(rest),
        ["zones-compare", rest @ ..] if rest.len() <= 1 => zones::compare(rest),
        ["zones-digest", rest @ ..] if rest.len() <= 1 => zones::digest(rest),
        ["zones-incremental", rest @ ..] if rest.len() <= 1 => zones::incremental(rest),
        ["zones-attack", rest @ ..] => zones_attack::run(rest),
        ["kernel-diff", rest @ ..] if rest.len() <= 1 => zones::kernel_diff(rest),
        ["kernel-fuzz", rest @ ..] if rest.len() <= 3 => kernel_fuzz::run(rest),
        ["sync-compare", rest @ ..] if rest.len() <= 1 => sync::compare(rest),
        ["sync-edit", rest @ ..] if rest.len() <= 1 => sync::edit_compare(rest),
        ["generators-compare", rest @ ..] if rest.len() <= 1 => generators::compare(rest),
        ["generators-pcbnew", rest @ ..] if rest.len() <= 1 => generators::pcbnew_compare(rest),
        ["generators-gui", rest @ ..] if rest.len() <= 2 => generators::gui_oracle(rest),
        ["api-compare", rest @ ..] if rest.len() <= 1 => api::compare(rest.first().copied()),
        ["library-load"] => library::load(),
        ["library-search-cases"] => library::search_cases(),
        ["text-vars", rest @ ..] => text_vars::run(rest),
        _ => {
            eprintln!("usage: cargo xtask <subcommand>; the subcommands are the match arms in xtask/src/main.rs");
            ExitCode::FAILURE
        }
    }
}

fn corpus(extensions: &[&str]) -> Vec<PathBuf> {
    let root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let mut files = Vec::new();
    let mut pending = match env::var("KELVIN_CORPUS_ROOT") {
        Ok(roots) => roots.split(';').map(PathBuf::from).collect(),
        Err(_) => vec![root.join("demos"), root.join("qa/data")],
    };
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())).flatten() {
            let path = entry.path();
            if path.is_dir() {
                pending.push(path);
            } else if path.extension().and_then(|e| e.to_str()).is_some_and(|e| extensions.contains(&e)) {
                files.push(path);
            }
        }
    }
    files.sort();
    files
}

fn execute_in_reference(argv: &[String]) -> thread::Result<kelvin_ax::cli::Outcome> {
    static COPIES: AtomicUsize = AtomicUsize::new(0);
    let scratch = env::temp_dir().join(format!("kelvin-reference-{}-{}", std::process::id(), COPIES.fetch_add(1, Ordering::Relaxed)));
    let mut copied = false;
    let argv: Vec<String> = argv
        .iter()
        .map(|word| {
            let design = Path::new(word);
            let is_design = design.extension().is_some_and(|extension| extension == "kicad_sch" || extension == "kicad_pcb");
            let reaches_sibling = is_design && fs::read_to_string(design).is_ok_and(|text| text.contains("\"../"));
            let root = if reaches_sibling { design.parent().and_then(Path::parent) } else { design.parent() };
            match (is_design, root) {
                (true, Some(root)) if !copied && cli_jobs::copy_tree(root, &scratch).is_ok() => {
                    copied = true;
                    scratch.join(design.strip_prefix(root).unwrap_or(design)).to_string_lossy().into_owned()
                }
                _ => word.clone(),
            }
        })
        .collect();
    let outcome = std::panic::catch_unwind(|| kelvin_ax::cli::execute(&argv));
    let _ = fs::remove_dir_all(&scratch);
    outcome
}

fn roundtrip(filter: Option<&str>) -> ExitCode {
    let (mut identical, mut legacy, mut rejected, mut failed) = (0, 0, 0, Vec::new());
    for path in corpus(&DESIGN_EXTENSIONS) {
        if filter.is_some_and(|f| !path.to_string_lossy().replace('\\', "/").contains(f)) {
            continue;
        }
        let Ok(source) = fs::read_to_string(&path) else {
            failed.push((path, "not UTF-8".to_string()));
            continue;
        };
        let source = if env::var_os("KELVIN_CORPUS_ROOT").is_some() { source.replace("\r\n", "\n") } else { source };
        let negative = env::var_os("KELVIN_CORPUS_ROOT").is_none()
            && path.ends_with("qa/data/pcbnew/plugins/fakeboard.kicad_pcb")
            && source == "A fake Board file for testing";
        match sexpr::parse(&source) {
            Err(sexpr::ParseError { kind: sexpr::ParseErrorKind::NoRootList, offset: 0 }) if negative => {
                rejected += 1;
                continue;
            }
            Ok(_) if negative => {
                failed.push((path, "accepted the invalid board fixture".to_owned()));
                continue;
            }
            Ok(_) => {}
            Err(sexpr::ParseError { kind: sexpr::ParseErrorKind::TrailingContent, .. }) if path.extension().is_some_and(|e| e == "kicad_pcb" || e == "kicad_mod") => {
                legacy += 1;
                continue;
            }
            Err(error) => {
                failed.push((path, error.to_string()));
                continue;
            }
        }
        let modes = [FormatMode::Normal, FormatMode::CompactTextProperties];
        if modes.iter().any(|mode| sexpr::prettify(&source, *mode) == source) {
            identical += 1;
        } else {
            legacy += 1;
            if env::var_os("KELVIN_CORPUS_ROOT").is_some() {
                println!("LEGACY {}", path.display());
            }
        }
    }
    println!("byte-identical: {identical}, legacy format: {legacy}, rejected as expected: {rejected}, failed: {}", failed.len());
    for (path, reason) in &failed {
        println!("FAIL {}: {reason}", path.display());
    }
    if failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn oracle(kind: &str) -> ExitCode {
    let out_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml"));
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set")).join("kicad");
    let extension = if kind == "drc" { "kicad_pcb" } else { "kicad_sch" };
    let pending = Mutex::new(corpus(&[extension]));
    let (stored, failed, refused) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    thread::scope(|scope| {
        for worker in 0..8 {
            let (pending, stored, failed, refused, out_root, ref_root) = (&pending, &stored, &failed, &refused, &out_root, &ref_root);
            scope.spawn(move || {
                loop {
                    let Some(path) = pending.lock().expect("no worker panics while it holds the lock").pop() else { return };
                    let relative = path.strip_prefix(ref_root).expect("corpus files are under the reference root");
                    let out = out_root.join(kind).join(relative).with_extension("json");
                    if out.exists() || run_kicad_check(kind, &path, &out, &out_root.join(format!("work-{kind}-{}{worker}", std::process::id()))) {
                        let counter = if kind == "erc" && oracle_run::kicad_refuses(&path) { refused } else { stored };
                        counter.fetch_add(1, Ordering::Relaxed);
                    } else {
                        failed.fetch_add(1, Ordering::Relaxed);
                        println!("FAIL {}", path.display());
                    }
                }
            });
        }
    });
    let failed = failed.into_inner();
    println!("stored: {}, refused by KiCad as expected (exit code 3): {}, failed: {failed} under {}", stored.into_inner(), refused.into_inner(), out_root.join(kind).display());
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn run_kicad_check(kind: &str, design: &Path, out: &Path, work: &Path) -> bool {
    let project_dir = design.parent().expect("a file has a parent");
    let _ = fs::remove_dir_all(work);
    fs::create_dir_all(work).expect("create work directory");
    for entry in fs::read_dir(project_dir).expect("read project directory").flatten() {
        let path = entry.path();
        if path.is_file() && !entry.file_name().to_string_lossy().starts_with('~') {
            fs::copy(&path, work.join(entry.file_name())).expect("copy project file");
        }
    }
    for name in erc::referenced_subdirectories(project_dir) {
        erc::copy_dir(&project_dir.join(&name), &work.join(&name));
    }
    fs::create_dir_all(out.parent().expect("a file has a parent")).expect("create oracle directory");
    let mut command = crate::kicad_cli::command();
    command.args(if kind == "drc" { ["pcb", "drc"] } else { ["sch", "erc"] });
    let report = work.join("oracle-report.json");
    command.args(["--format", "json", "--severity-all", "--output"]).arg(&report);
    if kind == "drc" {
        command.arg("--schematic-parity");
    }
    command.arg(work.join(design.file_name().expect("a design file has a name")));
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let stored = if oracle_run::kicad_refuses(design) {
        oracle_run::run_oracle(&mut command, Duration::from_secs(900), &[oracle_run::KICAD_REFUSES_EXIT_CODE])
    } else {
        store_oracle_report(&mut command, Duration::from_secs(900), &report, out)
    };
    let published = match stored {
        Ok(()) => true,
        Err(reason) => {
            eprintln!("FAIL {}: {reason}", design.display());
            false
        }
    };
    let _ = fs::remove_dir_all(work);
    published
}

pub(crate) fn store_oracle_report(command: &mut Command, limit: Duration, report: &Path, out: &Path) -> Result<(), String> {
    oracle_run::run_oracle(command, limit, &[0])?;
    oracle_run::json_output(report)?;
    publish_copy(report, out);
    Ok(())
}

fn tmp_root() -> PathBuf {
    env::temp_dir()
}

fn run_name(name: &str) -> String {
    format!("{name}-{}", std::process::id())
}

fn publish_copy(report: &Path, to: &Path) {
    let temporary = to.with_file_name(format!("{}.{}.tmp", to.file_name().expect("a file has a name").to_string_lossy(), std::process::id()));
    fs::create_dir_all(to.parent().expect("a file has a parent")).expect("create the cache directory");
    fs::copy(report, &temporary).expect("copy the report beside its cache file");
    fs::rename(&temporary, to).expect("publish the cache file");
}

pub(crate) use oracle_run::count_child_end;

fn run_with_timeout(command: &mut Command, limit: Duration) -> bool {
    oracle_run::run_child(command, limit).is_ok()
}

