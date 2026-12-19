// Port of KiCad 10.0.8 qa/tools/pns/qa_pns_regressions_main.cpp.

mod pns_log_file;
mod pns_log_player;

use std::path::PathBuf;
use std::process::ExitCode;
use std::{env, fs};

use kelvin_engine::router::pns_kicad_iface::{BoardRules, KicadIface};

use pns_log_file::PnsLogFile;
use pns_log_player::Comparison;

fn replay_and_compare(log: &PnsLogFile) -> Comparison {
    let rules = BoardRules::new(&log.board, Some(&log.project), None);
    let iface = match KicadIface::new(&log.board, &rules, Some(&log.project), true) {
        Ok(iface) => iface,
        Err(e) => return Comparison { kicad: Err(e.to_string()), strict: Err(e.to_string()) },
    };
    let mut router = pns_log_player::replay_log(log, &iface);
    pns_log_player::compare_results(&mut router, log)
}

fn run_test(path: &PathBuf) -> Result<Comparison, String> {
    let mut log = PnsLogFile::load(path)?;
    let result = replay_and_compare(&log);

    if log.reinterpret_legacy_events() {
        println!("  diagnostic replay with the events read as the older single-uuid format:");
        match replay_and_compare(&log).kicad {
            Ok(()) => println!("  diagnostic replay: PASS"),
            Err(difference) => println!("  diagnostic replay: FAIL: {difference}"),
        }
    }

    Ok(result)
}

pub fn regressions(kicad7: bool) -> ExitCode {
    let root = if kicad7 {
        PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/pcbnew/pns_regressions")
    } else {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("fixtures/pns")
    };
    let list = root.join("tests.lst");
    let Ok(text) = fs::read_to_string(&list) else {
        eprintln!("Failed to load test list from '{}'.", list.display());
        return ExitCode::FAILURE;
    };

    let mut lines = text.lines();
    let mut names: Vec<&str> = lines.next().into_iter().collect();
    names.extend(lines.filter(|l| !l.is_empty()));
    println!("Loaded {} test cases from '{}'.", names.len(), list.display());

    let mut passed = 0;
    let mut strict_passed = 0;
    for name in &names {
        println!("{name}:");
        let result = run_test(&root.join(name).join("pns"));
        let (kicad, strict) = match result {
            Ok(Comparison { kicad, strict }) => (kicad, strict.is_ok()),
            Err(e) => (Err(e), false),
        };
        strict_passed += usize::from(strict);
        match kicad {
            Ok(()) => {
                passed += 1;
                println!("{name}: PASS");
            }
            Err(difference) => println!("{name}: FAIL: {difference}"),
        }
    }

    println!("SUMMARY: {passed}/{} tests cases PASSED", names.len());
    println!("STRICT SUMMARY: {strict_passed}/{} commits equal the log", names.len());
    if passed == names.len() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
