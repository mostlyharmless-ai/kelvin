use std::collections::BTreeMap;
use std::io::Read;
use std::path::PathBuf;
use std::process::{ExitCode, Stdio};
use std::time::{Duration, Instant};
use std::{env, fs, thread};

use kelvin_ax::cli;
use kelvin_engine::jobs::jobset::Jobset;
use kelvin_engine::project::json;
use serde_json::Value;

use super::corpus;
use crate::oracle_run::count_child_code;

struct Reference {
    code: i32,
    text: String,
}

fn kicad_cli_help(words: &[String]) -> Option<Reference> {
    let spawned = crate::kicad_cli::command().args(words).arg("--help").stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn();
    let Ok(mut child) = spawned else {
        count_child_code(Some(-1));
        return None;
    };
    let mut stdout = child.stdout.take().expect("stdout is piped");
    let reader = thread::spawn(move || {
        let mut bytes = Vec::new();
        let _ = stdout.read_to_end(&mut bytes);
        bytes
    });
    let started = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if started.elapsed() < Duration::from_secs(120) => thread::sleep(Duration::from_millis(50)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                count_child_code(None);
                return None;
            }
        }
    };
    count_child_code(status.code());
    let bytes = reader.join().expect("the reader thread does not panic");
    Some(Reference { code: status.code().unwrap_or(-1), text: normalize(&String::from_utf8_lossy(&bytes)) })
}

fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").trim_end().to_string()
}

fn subcommand_names(help: &str) -> Vec<String> {
    help.lines()
        .skip_while(|line| *line != "Subcommands:")
        .skip(1)
        .take_while(|line| !line.trim().is_empty())
        .filter_map(|line| line.split_whitespace().next().map(str::to_string))
        .collect()
}

fn our_help(words: &[String]) -> Reference {
    let mut argv = vec![cli::PROGRAM_NAME.to_string()];
    argv.extend(words.iter().cloned());
    argv.push("--help".to_string());
    let outcome = cli::execute(&argv);
    Reference { code: outcome.code, text: normalize(&outcome.stdout) }
}

fn our_paths() -> Vec<Vec<String>> {
    fn walk(command: &cli::argparse::Command, prefix: &mut Vec<String>, paths: &mut Vec<Vec<String>>) {
        for sub in &command.subcommands {
            prefix.push(sub.name.to_string());
            paths.push(prefix.clone());
            walk(sub, prefix, paths);
            prefix.pop();
        }
    }
    let mut paths = vec![Vec::new()];
    walk(&cli::tree(), &mut Vec::new(), &mut paths);
    paths
}

fn help_parity() -> usize {
    let mut reference: BTreeMap<Vec<String>, Reference> = BTreeMap::new();
    let mut pending = vec![Vec::new()];
    let mut differences = 0;
    while let Some(words) = pending.pop() {
        let Some(found) = kicad_cli_help(&words) else {
            println!("DIFF {}: kicad-cli did not finish", words.join(" "));
            differences += 1;
            continue;
        };
        for name in subcommand_names(&found.text) {
            let mut child = words.clone();
            child.push(name);
            pending.push(child);
        }
        reference.insert(words, found);
    }
    let ours = our_paths();
    for words in ours.iter().filter(|words| !reference.contains_key(*words)) {
        println!("DIFF {}: command is not in kicad-cli", words.join(" "));
        differences += 1;
    }
    let leaves = |paths: Vec<&Vec<String>>| {
        paths.iter().filter(|words| !words.is_empty() && !reference.keys().any(|k| k.len() > words.len() && k.starts_with(words))).count()
    };
    println!(
        "commands: kicad-cli {}, kelvin {}; leaf commands: kicad-cli {}",
        reference.len(),
        ours.len(),
        leaves(reference.keys().collect())
    );
    for (words, expected) in &reference {
        let label = if words.is_empty() { "kicad-cli".to_string() } else { words.join(" ") };
        if !ours.contains(words) {
            println!("DIFF {label}: command is missing");
            differences += 1;
            continue;
        }
        let actual = our_help(words);
        if actual.code != expected.code {
            println!("DIFF {label}: exit code {} expected, {} found", expected.code, actual.code);
            differences += 1;
        }
        let (expected_lines, actual_lines): (Vec<&str>, Vec<&str>) = (expected.text.lines().collect(), actual.text.lines().collect());
        for index in 0..expected_lines.len().max(actual_lines.len()) {
            let (want, got) = (expected_lines.get(index), actual_lines.get(index));
            if want != got {
                println!("DIFF {label}: line {}: expected {:?}, found {:?}", index + 1, want.unwrap_or(&"<none>"), got.unwrap_or(&"<none>"));
                differences += 1;
            }
        }
    }
    differences
}

#[derive(Default)]
struct Delta {
    added: usize,
    dropped: Vec<String>,
}

fn compare(source: &Value, written: &Value, path: &str, delta: &mut Delta) -> Result<(), String> {
    match (source, written) {
        (Value::Object(source), Value::Object(written)) => {
            delta.added += written.keys().filter(|key| !source.contains_key(*key)).count();
            for (key, value) in source {
                match written.get(key) {
                    Some(other) => compare(value, other, &format!("{path}/{key}"), delta)?,
                    None => delta.dropped.push(key.clone()),
                }
            }
            Ok(())
        }
        (Value::Array(source), Value::Array(written)) if source.len() == written.len() => {
            for (index, (a, b)) in source.iter().zip(written).enumerate() {
                compare(a, b, &format!("{path}/{index}"), delta)?;
            }
            Ok(())
        }
        _ if source == written => Ok(()),
        _ => Err(format!("{path} changes from {source} to {written}")),
    }
}

fn job_sources() -> String {
    let dir = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/common/jobs");
    let mut text = String::new();
    for entry in fs::read_dir(&dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())).flatten() {
        if entry.path().extension().is_some_and(|e| e == "cpp") {
            text.push_str(&fs::read_to_string(entry.path()).unwrap_or_default());
        }
    }
    text
}

fn jobset_roundtrip() -> usize {
    let (mut identical, mut canonical, mut failed) = (0, 0, 0);
    let files: Vec<PathBuf> = corpus(&["kicad_jobset"]);
    let sources = job_sources();
    for path in &files {
        let source = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let verdict = Jobset::parse(&source).map_err(|error| error.to_string()).and_then(|jobset| {
            let written = jobset.to_text();
            let again = Jobset::parse(&written).map_err(|error| error.to_string())?;
            if again.jobs != jobset.jobs || again.destinations != jobset.destinations {
                return Err("the written file reads back as another value".to_string());
            }
            if again.to_text() != written {
                return Err("a second write differs from the first".to_string());
            }
            if written == source {
                return Ok(None);
            }
            let (before, after) = (json::parse(&source).map_err(|e| e.to_string())?, json::parse(&written).map_err(|e| e.to_string())?);
            let mut delta = Delta::default();
            compare(&before, &after, "", &mut delta)?;
            let registered = |key: &&String| !matches!(key.as_str(), "output_dir" | "output_filename") && sources.contains(&format!("\"{key}\""));
            if let Some(key) = delta.dropped.iter().find(registered) {
                return Err(format!("the key \"{key}\" is dropped, but KiCad registers it"));
            }
            Ok(Some(delta))
        });
        match verdict {
            Ok(None) => identical += 1,
            Ok(Some(delta)) => {
                let mut dropped = delta.dropped;
                dropped.sort();
                dropped.dedup();
                println!("NOTE {}: KiCad's writer adds {} keys and drops {:?}", path.display(), delta.added, dropped);
                canonical += 1;
            }
            Err(reason) => {
                println!("DIFF {}: {reason}", path.display());
                failed += 1;
            }
        }
    }
    println!("jobset files: {}, byte-identical: {identical}, canonical with added or dropped keys: {canonical}, failed: {failed}", files.len());
    failed
}

pub fn parity() -> ExitCode {
    let help = help_parity();
    let jobsets = jobset_roundtrip();
    println!("differences: {}", help + jobsets);
    println!("{}", crate::oracle_run::child_process_line());
    if help + jobsets == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
