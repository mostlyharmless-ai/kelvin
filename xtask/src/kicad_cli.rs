use std::env;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

const SOURCES_THAT_NAME_THE_PROGRAM: [&str; 4] = [
    "xtask/src/kicad_cli.rs",
    "crates/engine/src/project/env_vars.rs",
    "crates/engine/src/sch/bom_plugins.rs",
    "tools/release/macos.sh",
];

pub const PROGRAM_ENV: &str = "KICAD_CLI";

const MAC_PROGRAM: &str = "/Applications/KiCad/KiCad.app/Contents/MacOS/kicad-cli";

fn program() -> PathBuf {
    if let Some(program) = env::var_os(PROGRAM_ENV).filter(|program| !program.is_empty()) {
        return PathBuf::from(program);
    }
    let name = format!("kicad-cli{}", env::consts::EXE_SUFFIX);
    let fallback = if cfg!(target_os = "macos") { PathBuf::from(MAC_PROGRAM) } else { Path::new("/usr/bin").join(&name) };
    env::var_os("PATH")
        .iter()
        .flat_map(env::split_paths)
        .map(|dir| dir.join(&name))
        .find(|path| path.is_file())
        .and_then(|path| std::fs::canonicalize(path).ok())
        .unwrap_or(fallback)
}

pub fn private_config() -> PathBuf {
    env::var_os("KELVIN_KICAD_CONFIG").filter(|folder| !folder.is_empty()).map_or_else(|| env::temp_dir().join("kelvin-kicad-config"), PathBuf::from)
}

pub fn install() -> PathBuf {
    program().parent().and_then(Path::parent).expect("kicad-cli is in <install>/bin").to_path_buf()
}

pub fn use_local_install() {
    if cfg!(target_os = "macos") && !program().is_file() && Path::new(MAC_PROGRAM).is_file() {
        unsafe { env::set_var(PROGRAM_ENV, MAC_PROGRAM) };
    }
    println!("scenes: env KICAD_CLI={}", program().display());
}

pub fn stock() -> PathBuf {
    let shared = install().join("share").join("kicad");
    if shared.is_dir() { shared } else { install().join("SharedSupport") }
}

pub fn stock_tables() -> Result<[PathBuf; 2], String> {
    program().parent().and_then(Path::parent).map(|_| stock())
        .into_iter()
        .chain(kelvin_engine::project::env_vars::stock_data_dir())
        .map(|dir| ["sym-lib-table", "fp-lib-table"].map(|name| dir.join("template").join(name)))
        .find(|tables| tables.iter().all(|path| path.is_file()))
        .ok_or_else(|| "missing the stock KiCad symbol or footprint table".to_owned())
}

pub fn install_tables(config: &Path) -> Result<(), String> {
    let version = config.join("10.0");
    if ["sym-lib-table", "fp-lib-table"].iter().all(|name| version.join(name).is_file()) {
        return Ok(());
    }
    std::fs::create_dir_all(&version).map_err(|e| e.to_string())?;
    for table in stock_tables()? {
        let target = version.join(table.file_name().expect("a stock table has a name"));
        if !target.is_file() {
            std::fs::copy(&table, target).map_err(|e| format!("copy {}: {e}", table.display()))?;
        }
    }
    Ok(())
}

pub fn agent_wrappers() -> [(&'static str, String); 2] {
    let environment: String = private_environment().iter().map(|(name, value)| format!("{name}='{}' ", value.display())).collect();
    let (python, _) = python();
    [
        ("kicad-cli", format!("#!/bin/sh\n{environment}exec '{}' \"$@\"\n", program().display())),
        ("kipython", format!("#!/bin/sh\n{environment}exec '{}' \"$@\"\n", python.display())),
    ]
}

pub fn private_environment() -> [(&'static str, PathBuf); 2] {
    let private = private_config();
    let set = |name: &str| env::var_os(name).filter(|folder| !folder.is_empty()).map(PathBuf::from);
    [
        ("KICAD_CONFIG_HOME", set("KICAD_CONFIG_HOME").unwrap_or_else(|| private.clone())),
        ("KICAD_CACHE_HOME", set("KICAD_CACHE_HOME").unwrap_or_else(|| private.with_file_name("kicad-cache"))),
    ]
}

pub fn command() -> Command {
    static TABLES: std::sync::Once = std::sync::Once::new();
    let environment = private_environment();
    TABLES.call_once(|| {
        let config = &environment[0].1;
        if let Err(reason) = install_tables(config) {
            eprintln!("kicad-cli library tables in {}: {reason}", config.display());
        }
    });
    let mut command = Command::new(program());
    command.envs(environment);
    command
}

pub fn python_program() -> PathBuf {
    if cfg!(target_os = "macos") {
        install().join("Frameworks/Python.framework/Versions/Current/bin/python3")
    } else {
        install().join("bin").join(if cfg!(windows) { "python.exe" } else { "python3" })
    }
}

pub fn python() -> (PathBuf, [(&'static str, PathBuf); 2]) {
    (python_program(), private_environment())
}

pub fn journey(kind: &str, input: &str, output: &str) -> ExitCode {
    let args: &[&str] = match kind {
        "drc" => &["pcb", "drc", "--format", "json", "--severity-all", "--schematic-parity", "--refill-zones"],
        "drc-saved" => &["pcb", "drc", "--format", "json", "--severity-all", "--schematic-parity"],
        "gerbers" => &["pcb", "export", "gerbers", "--no-protel-ext"],
        "drills" => &["pcb", "export", "drill"],
        "drills-separate" => &["pcb", "export", "drill", "--excellon-separate-th"],
        "erc" => &["sch", "erc", "--format", "json", "--severity-all"],
        "sym" | "fp" => &[kind, "export", "svg"],
        _ => return ExitCode::FAILURE,
    };
    let output = Path::new(output);
    let files = match kind {
        "sym" | "fp" => Some("svg"),
        "gerbers" => Some("gbr"),
        "drills" | "drills-separate" => Some("drl"),
        _ => None,
    };
    if !matches!(output.try_exists(), Ok(false)) {
        eprintln!("expected a new output path: {}", output.display());
        return ExitCode::FAILURE;
    }
    if files.is_some() && let Err(error) = std::fs::create_dir(output) {
        eprintln!("{}: {error}", output.display());
        return ExitCode::FAILURE;
    }
    let mut job = command();
    job.args(args).arg("--output").arg(output).arg(input);
    if let Err(error) = crate::oracle_run::run_oracle(&mut job, std::time::Duration::from_secs(590), &[0]) {
        eprintln!("{kind}: {error}");
        return ExitCode::FAILURE;
    }
    let written = |file: &Path| file.metadata().is_ok_and(|meta| meta.is_file() && meta.len() > 0);
    let found = if let Some(extension) = files {
        std::fs::read_dir(output).is_ok_and(|mut entries| entries.any(|entry| entry.is_ok_and(|entry| {
            let path = entry.path();
            path.extension().is_some_and(|ext| ext == extension) && written(&path)
        })))
    } else {
        written(output)
    };
    if !found {
        eprintln!("{kind}: no {} was written to {}", files.unwrap_or("report"), output.display());
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}

fn names_the_program(name: &str, line: &str) -> bool {
    if name.ends_with(".rs") {
        line.contains("\"KICAD_CLI\"") || line.contains("kicad-cli.exe") || (line.contains("Command::new(\"") && line.contains("kicad-cli"))
    } else {
        line.contains("KICAD_CLI") || line.to_ascii_lowercase().contains("kicad-cli")
    }
}

pub fn check() -> ExitCode {
    let top = Command::new("git").args(["rev-parse", "--show-toplevel"]).output().expect("git names the worktree of the current directory");
    let root = PathBuf::from(String::from_utf8(top.stdout).expect("git prints a UTF-8 path").trim_end());
    let listed = Command::new("git")
        .current_dir(&root)
        .args(["ls-files", "--cached", "--others", "--exclude-standard", "--", "*.rs", "*.py", "*.sh", "*.ps1", "*.cmd", "*.bat"])
        .output()
        .expect("git lists the source files");
    let listing = String::from_utf8(listed.stdout).expect("git prints UTF-8 paths");
    let mut found = 0;
    for name in listing.lines().filter(|name| !name.starts_with("vendor/") && !SOURCES_THAT_NAME_THE_PROGRAM.contains(name)) {
        let Ok(source) = std::fs::read_to_string(root.join(name)) else { continue };
        for (index, line) in source.lines().enumerate().filter(|(_, line)| names_the_program(name, line)) {
            println!("{name}:{}: {}", index + 1, line.trim());
            found += 1;
        }
    }
    println!("kicad-cli-check: {found} places name the kicad-cli program outside xtask/src/kicad_cli.rs; start it with crate::kicad_cli::command() and find KiCad's folders with crate::kicad_cli::install()");
    if found == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
