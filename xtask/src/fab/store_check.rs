use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use super::{NON_COPPER_LAYERS, Variant};

fn plotted_layers() -> Vec<String> {
    let mut layers = vec!["F.Cu".to_string(), "B.Cu".to_string()];
    layers.extend((1..=30).map(|n| format!("In{n}.Cu")));
    layers.extend(NON_COPPER_LAYERS.split(',').map(str::to_string));
    layers
}

fn board_layers(text: &str) -> Vec<String> {
    let Some(start) = text.find("(layers") else { return Vec::new() };
    let mut depth = 0usize;
    let mut block = String::new();
    for character in text[start..].chars() {
        match character {
            '(' => depth += 1,
            ')' => depth -= 1,
            _ => {}
        }
        block.push(character);
        if depth == 0 {
            break;
        }
    }
    block["(layers".len()..]
        .split('(')
        .filter_map(|entry| {
            let entry = entry.split(')').next()?.trim();
            let mut tokens = entry.split_whitespace();
            tokens.next()?;
            Some(tokens.next()?.trim_matches('"').to_string())
        })
        .collect()
}

fn expected_gerbers(board: &Path) -> usize {
    let plotted = plotted_layers();
    board_layers(&fs::read_to_string(board).unwrap_or_default()).iter().filter(|name| plotted.contains(name)).count()
}

fn variant_files(directory: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    super::files_under(directory, &mut files);
    files.retain(|path| !path.file_name().is_some_and(|name| name.to_string_lossy().starts_with('.')));
    files.sort();
    files
}

fn last_line(path: &Path) -> String {
    let text = fs::read_to_string(path).unwrap_or_default();
    text.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or_default().to_string()
}

fn first_line(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_default().lines().next().unwrap_or_default().trim().to_string()
}

fn problems(directory: &Path, variant: &str, gerbers_expected: usize) -> Vec<String> {
    let mut problems = Vec::new();
    if !directory.join(".done").exists() {
        problems.push("no .done marker".to_string());
    }
    let files = variant_files(directory);
    if files.is_empty() {
        problems.push("no file".to_string());
        return problems;
    }
    let mut gerber_count = 0;
    let mut job_files = 0;
    for file in &files {
        let name = file.file_name().expect("a file has a name").to_string_lossy().into_owned();
        if name.ends_with(".gbrjob") {
            job_files += 1;
            continue;
        }
        let extension = file.extension().map(|extension| extension.to_string_lossy().to_lowercase()).unwrap_or_default();
        if matches!(extension.as_str(), "pdf" | "svg" | "rpt" | "txt") {
            continue;
        }
        if first_line(file) == "M48" {
            if last_line(file) != "M30" {
                problems.push(format!("{name}: the Excellon file does not end with M30"));
            }
        } else {
            gerber_count += 1;
            if last_line(file) != "M02*" {
                problems.push(format!("{name}: the Gerber file does not end with M02*"));
            }
        }
    }
    if variant.starts_with("gerber") {
        if job_files != 1 {
            problems.push(format!("{job_files} job files, 1 expected"));
        }
        if gerber_count != gerbers_expected {
            problems.push(format!("{gerber_count} Gerber files, {gerbers_expected} expected from the layers of the board"));
        }
    }
    problems
}

pub fn run() -> ExitCode {
    let root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("fab");
    let boards: Vec<PathBuf> = crate::corpus(&["kicad_pcb"]).into_iter().filter(|path| path.to_string_lossy().replace(std::path::MAIN_SEPARATOR, "/").contains("/demos/")).collect();
    let (mut checked, mut incomplete) = (0, 0);
    for board in &boards {
        let stem = board.file_stem().expect("a board has a name").to_string_lossy().into_owned();
        let expected = expected_gerbers(board);
        let mut names: Vec<Vec<String>> = Vec::new();
        for variant in Variant::ALL {
            checked += 1;
            let directory = root.join(&stem).join(variant.name);
            let found = problems(&directory, variant.name, expected);
            if !found.is_empty() && crate::oracle_run::is_known_failure("fab-oracle-empty", &format!("{stem}/{}", variant.name)) {
                println!("KNOWN {stem}/{}: {}", variant.name, found.join("; "));
            } else if !found.is_empty() {
                incomplete += 1;
                println!("INCOMPLETE {stem}/{}: {}", variant.name, found.join("; "));
            }
            if variant.name.starts_with("gerber") {
                names.push(variant_files(&directory).iter().filter_map(|path| path.file_name().map(|name| name.to_string_lossy().into_owned())).collect());
            }
        }
        if names.len() == 2 && names[0] != names[1] {
            incomplete += 1;
            println!("INCOMPLETE {stem}: gerber-x2 and gerber-nox2 have different file names");
        }
    }
    println!("fab store: {checked} variants checked ({} boards), {incomplete} incomplete", boards.len());
    if incomplete == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
