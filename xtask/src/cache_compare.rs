use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::{env, fs};

const BOARDS: [&str; 8] = [
    "demos/jetson-agx-thor-baseboard/jetson-agx-thor-baseboard",
    "demos/video/video",
    "demos/pic_programmer/pic_programmer",
    "demos/complex_hierarchy/complex_hierarchy",
    "qa/data/pcbnew/issue2568",
    "qa/data/pcbnew/issue11814",
    "qa/data/pcbnew/api_kitchen_sink",
    "qa/data/pcbnew/component_classes",
];

const JOBS: [(&[&str], &str); 6] = [
    (&["pcb", "drc", "--format", "json", "--severity-all"], "drc.json"),
    (&["pcb", "export", "gerbers"], "gerbers/"),
    (&["pcb", "export", "drill"], "drill/"),
    (&["pcb", "export", "pos"], "board.pos"),
    (&["pcb", "export", "stats"], "stats.txt"),
    (&["pcb", "export", "ipcd356"], "board.d356"),
];

const DATE_MARKS: [&str; 5] = ["CreationDate", "\"date\"", "date 20", "created on", "Date:"];

const UUID_DIFFERS_WITHOUT_A_CACHE: &str = "component_classes/drc.json";

pub fn run_boards(work: &Path) -> ExitCode {
    let reference = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    for board in BOARDS {
        let source = reference.join(format!("{board}.kicad_pcb"));
        let name = source.file_stem().expect("a board has a name").to_owned();
        let project = work.join("input").join(&name);
        let out = work.join("out").join(&name);
        fs::create_dir_all(&project).expect("create the input folder");
        for entry in fs::read_dir(source.parent().expect("a board has a folder")).expect("read the project folder").flatten() {
            let path = entry.path();
            if path.is_file() && (path.file_stem() == Some(&name) || entry.file_name() == "fp-lib-table") {
                fs::copy(&path, project.join(entry.file_name())).expect("copy a project file");
            }
        }
        let input = project.join(source.file_name().expect("a board has a name"));
        for (command, output) in JOBS {
            let target = out.join(output);
            fs::create_dir_all(if output.ends_with('/') { target.as_path() } else { out.as_path() }).expect("create the output folder");
            let mut argv: Vec<String> = std::iter::once("kicad-cli").chain(command.iter().copied()).map(str::to_owned).collect();
            let mut target = target.to_string_lossy().into_owned();
            if output.ends_with('/') && !target.ends_with('/') {
                target.push('/');
            }
            argv.extend(["-o".to_owned(), target, input.to_string_lossy().into_owned()]);
            let outcome = kelvin_ax::cli::execute(&argv);
            kelvin_engine::cache::finish_writes();
            if outcome.code != 0 {
                eprintln!("cache-compare: {argv:?} ended with code {}", outcome.code);
                return ExitCode::FAILURE;
            }
        }
        let text = fs::read_to_string(&input).expect("read the board");
        let parsed = kelvin_engine::pcb::parse_board(&text).expect("the board parses");
        kelvin_engine::pcb::connectivity::algo::cache_zone_triangulations(&parsed);
        kelvin_engine::cache::finish_writes();
        fs::write(out.join("triangulations.txt"), kelvin_engine::pcb::connectivity::algo::zone_triangulation_text(&parsed)).expect("write the triangulations");
    }
    ExitCode::SUCCESS
}

fn files_under(root: &Path, folder: &Path, found: &mut BTreeMap<String, PathBuf>) {
    for entry in fs::read_dir(folder).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            files_under(root, &path, found);
        } else {
            let relative = path.strip_prefix(root).expect("below the root").to_string_lossy().replace('\\', "/");
            found.insert(relative, path);
        }
    }
}

fn comparable(name: &str, path: &Path) -> Vec<Vec<u8>> {
    let bytes = fs::read(path).expect("read an output");
    bytes
        .split(|&byte| byte == b'\n')
        .filter(|line| {
            let text = String::from_utf8_lossy(line);
            !DATE_MARKS.iter().any(|mark| text.contains(mark)) && !(name == UUID_DIFFERS_WITHOUT_A_CACHE && text.contains("\"uuid\""))
        })
        .map(<[u8]>::to_vec)
        .collect()
}

fn counter(report: &str, what: &str) -> usize {
    report
        .lines()
        .filter_map(|line| line.strip_prefix("cache: "))
        .flat_map(|line| line.split(", "))
        .find_map(|part| part.strip_suffix(what).and_then(|count| count.trim().parse().ok()))
        .unwrap_or(0)
}

pub fn compare() -> ExitCode {
    let work = crate::private_work(env::temp_dir().join("kelvin-cache-compare"));
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work).expect("create the work folder");
    let cache = work.join("cache");
    let mut hits = BTreeMap::new();
    for mode in ["off", "cold", "warm"] {
        let mut command = Command::new(env::current_exe().expect("the gate program has a path"));
        command.arg("cache-compare-run").arg(&work).env("KELVIN_OFFLINE", "1").env_remove("KELVIN_CACHE_DIR");
        if mode != "off" {
            command.env("KELVIN_CACHE_DIR", &cache);
        }
        let done = command.output().expect("start the gate program");
        let report = String::from_utf8_lossy(&done.stderr).into_owned();
        if !done.status.success() {
            println!("cache-compare: the {mode} run failed: {}\n{report}", done.status);
            return ExitCode::FAILURE;
        }
        let counters = (counter(&report, " hits"), counter(&report, " misses"), counter(&report, " writes"));
        println!("cache-compare: {mode}: {} hits, {} misses, {} writes", counters.0, counters.1, counters.2);
        hits.insert(mode, counters);
        fs::rename(work.join("out"), work.join(mode)).expect("keep the outputs of the mode");
    }
    let mut passed = hits["off"] == (0, 0, 0) && hits["cold"].2 > 0 && hits["warm"].0 > 0 && hits["warm"].2 == 0;
    if hits["warm"].2 > 0 {
        println!("cache-compare: the warm run wrote {} entries: a stored entry was refused or missing", hits["warm"].2);
    }
    let mut off = BTreeMap::new();
    files_under(&work.join("off"), &work.join("off"), &mut off);
    for mode in ["cold", "warm"] {
        let mut other = BTreeMap::new();
        files_under(&work.join(mode), &work.join(mode), &mut other);
        let mut equal = 0;
        for (name, path) in &off {
            match other.get(name) {
                Some(other) if comparable(name, path) == comparable(name, other) => equal += 1,
                Some(_) => println!("DIFFERS {mode} {name}"),
                None => println!("MISSING {mode} {name}"),
            }
        }
        for name in other.keys().filter(|name| !off.contains_key(*name)) {
            println!("EXTRA {mode} {name}");
        }
        println!("cache-compare: {mode} against off: {equal} of {} files equal, {} files in {mode}", off.len(), other.len());
        passed &= equal == off.len() && other.len() == off.len();
    }
    if passed { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
