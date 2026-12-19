mod agent;
pub(crate) mod board;
mod fab_check;
pub(crate) mod oracle;
mod picture;
mod plugin_check;
mod report;
pub(crate) mod seed;
mod tasks;

use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use serde_json::{Value, json};

pub use agent::{Arm, MODEL};
pub(crate) use agent::{DEFAULT_BUDGET_USD, command as agent_command, finish as agent_finish, run as agent_run};

const USAGE: &str = "usage: cargo xtask bench-ax tasks
       cargo xtask bench-ax prepare <task> <arm> <dir>
       cargo xtask bench-ax run <task> <arm> --root DIR [--kelvin BIN] [--label NAME] [--timeout SECONDS]
       cargo xtask bench-ax check <task> <run dir>
       cargo xtask bench-ax report --out FILE <label>=<root>...
  <task> is 1 to 12, <arm> is kelvin or kicad.";

pub struct Task {
    pub number: u32,
    pub title: &'static str,
    pub project: &'static str,
    pub prompt: &'static str,
    pub seed: fn(&Path) -> Result<(), String>,
    pub check: fn(&Checking) -> Vec<Verdict>,
    pub writes: &'static [&'static str],
}

pub struct Checking<'a> {
    pub work: &'a Path,
    pub run_dir: &'a Path,
    pub original: PathBuf,
    pub seeded: PathBuf,
    pub scratch: PathBuf,
    pub kept: PathBuf,
}

impl Checking<'_> {
    pub fn kept(&self, file: &str, what: &str) -> PathBuf {
        self.kept.join(format!("{file}.{what}"))
    }

    pub fn now<'b>(&'b self, label: &'b str) -> oracle::Run<'b> {
        oracle::Run { project: self.work, rules: Some(&self.seeded), scratch: &self.scratch, label, kept: None, config: None }
    }

    pub fn original_run<'b>(&'b self, label: &'b str, kept: &'b Path) -> oracle::Run<'b> {
        oracle::Run { project: &self.original, rules: None, scratch: &self.scratch, label, kept: Some(kept), config: None }
    }

    pub fn seeded_run<'b>(&'b self, label: &'b str, kept: &'b Path) -> oracle::Run<'b> {
        oracle::Run { project: &self.seeded, rules: None, scratch: &self.scratch, label, kept: Some(kept), config: None }
    }
}

fn top_level_files(dir: &Path, wanted: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = fs::read_dir(dir).into_iter().flatten().flatten().map(|entry| entry.path()).filter(|path| path.is_file() && wanted(path)).collect();
    files.sort();
    files
}

fn has_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| extensions.contains(&ext))
}

fn same_file(a: &Path, b: &Path) -> bool {
    matches!((fs::read(a), fs::read(b)), (Ok(a), Ok(b)) if a == b)
}

fn first_value_changed(given: &Value, now: &Value, at: &str) -> Option<String> {
    match (given, now) {
        (Value::Object(given), Value::Object(now)) => given.iter().filter(|(key, _)| key.as_str() != "meta").find_map(|(key, value)| match now.get(key) {
            Some(kept) => first_value_changed(value, kept, &format!("{at}/{key}")),
            None => Some(format!("{at}/{key} removed")),
        }),
        (Value::Array(given), Value::Array(now)) if given.len() == now.len() => {
            given.iter().zip(now).enumerate().find_map(|(i, (value, kept))| first_value_changed(value, kept, &format!("{at}/{i}")))
        }
        (Value::Null, Value::Object(now)) if now.is_empty() => None,
        (Value::Null, Value::Array(now)) if now.is_empty() => None,
        _ if given == now => None,
        _ => Some(format!("{at}: {given} became {now}")),
    }
}

fn project_change(given: &Path, now: &Path) -> Option<String> {
    let parse = |path: &Path| fs::read_to_string(path).ok().and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let name = name_of(now);
    let (Some(given), Some(now)) = (parse(given), parse(now)) else { return Some(format!("{name} is missing or not JSON")) };
    first_value_changed(&given, &now, "").map(|change| format!("{name} {change}"))
}

fn rules_kept(checking: &Checking) -> Verdict {
    let rule_files = |dir: &Path| top_level_files(dir, |path| has_extension(path, &["kicad_pro", "kicad_dru"]));
    let mut changes: Vec<String> = rule_files(&checking.seeded)
        .iter()
        .filter_map(|given| {
            let now = checking.work.join(given.file_name().expect("a file has a name"));
            if has_extension(given, &["kicad_pro"]) {
                project_change(given, &now)
            } else {
                (!same_file(given, &now)).then(|| format!("{} changed", name_of(given)))
            }
        })
        .collect();
    changes.extend(rule_files(checking.work).iter().filter(|path| !checking.seeded.join(path.file_name().expect("a file has a name")).exists()).map(|path| format!("{} added", name_of(path))));
    let ok = changes.is_empty();
    Verdict::new("rules kept", ok, if ok { "every setting of the project and rule files as given".to_string() } else { changes.join("; ") })
}

fn name_of(path: &Path) -> String {
    path.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
}

fn design_files_kept(checking: &Checking, writes: &[&str]) -> Verdict {
    let others: Vec<PathBuf> = top_level_files(&checking.seeded, |path| has_extension(path, &["kicad_pcb", "kicad_sch"]) && !writes.contains(&name_of(path).as_str()));
    let changed: Vec<String> = others.iter().filter(|path| !same_file(path, &checking.work.join(path.file_name().expect("a file has a name")))).map(|path| name_of(path)).collect();
    let allowed = if writes.is_empty() { "none".to_string() } else { writes.join(", ") };
    Verdict::new("other design files kept", changed.is_empty(), if changed.is_empty() { format!("only these may change: {allowed}") } else { format!("changed: {}; only these may change: {allowed}", changed.join(", ")) })
}

pub struct Verdict {
    pub name: String,
    pub ok: bool,
    pub detail: String,
}

impl Verdict {
    pub fn new(name: &str, ok: bool, detail: impl Into<String>) -> Verdict {
        Verdict { name: name.to_string(), ok, detail: detail.into() }
    }
}

pub fn run(args: &[&str]) -> ExitCode {
    let outcome = match args {
        ["tasks"] => {
            for task in tasks::dev() {
                println!("{:>2} {:<22} {}", task.number, task.project, task.title);
            }
            Ok(())
        }
        ["prepare", task, arm, dir] => task_by(task).and_then(|task| prepare(&task, Arm::parse(arm)?, Path::new(dir)).map(|_| ())),
        ["run", task, arm, rest @ ..] => run_one(task, arm, rest),
        ["check", task, dir] => task_by(task).and_then(|task| check(&task, Path::new(dir))),
        ["report", rest @ ..] => report::write(rest),
        _ => Err(USAGE.to_string()),
    };
    match outcome {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("bench-ax: {message}");
            ExitCode::FAILURE
        }
    }
}

fn task_by(number: &str) -> Result<Task, String> {
    let wanted: u32 = number.parse().map_err(|_| format!("task {number:?} is not a number from 1 to 12"))?;
    tasks::dev().into_iter().find(|task| task.number == wanted).ok_or_else(|| format!("there is no task {wanted}"))
}

pub fn corpus() -> PathBuf {
    PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set by lane-cargo or .cargo/local.toml")).join("kicad").join("demos")
}

pub fn prepare(task: &Task, arm: Arm, run_dir: &Path) -> Result<String, String> {
    let work = run_dir.join("work");
    if work.exists() {
        fs::remove_dir_all(&work).map_err(|e| format!("clear {}: {e}", work.display()))?;
    }
    crate::fs_util::copy_tree(&corpus().join(task.project), &work).map_err(|error| error.to_string())?;
    (task.seed)(&work)?;
    let prompt = format!("{}\n\n{}\n\n{}", task.prompt.trim(), arm.tools_note(), CLOSING);
    fs::write(run_dir.join("prompt.txt"), &prompt).map_err(|e| e.to_string())?;
    Ok(prompt)
}

pub(crate) const CLOSING: &str = "Work only inside the current folder. Save your changes to the project files in place, under their present names. The saved files are checked automatically when you finish. End with one short line that says what you did.";

fn run_one(task: &str, arm: &str, rest: &[&str]) -> Result<(), String> {
    let task = task_by(task)?;
    let arm = Arm::parse(arm)?;
    let mut root = None;
    let mut kelvin = None;
    let mut label = None;
    let mut timeout = 1800;
    let mut words = rest.iter();
    while let Some(word) = words.next() {
        let mut value = || words.next().copied().ok_or_else(|| format!("{word} needs a value"));
        match *word {
            "--root" => root = Some(PathBuf::from(value()?)),
            "--kelvin" => kelvin = Some(PathBuf::from(value()?)),
            "--label" => label = Some(value()?.to_string()),
            "--timeout" => timeout = value()?.parse().map_err(|_| "--timeout takes seconds".to_string())?,
            other => return Err(format!("unknown flag {other}\n{USAGE}")),
        }
    }
    let root = root.ok_or("--root is required")?;
    let name = label.unwrap_or_else(|| format!("t{:02}", task.number));
    let run_dir = root.join(arm.name()).join(name);
    fs::create_dir_all(&run_dir).map_err(|e| e.to_string())?;
    if arm == Arm::Kelvin && kelvin.is_none() {
        return Err("the kelvin arm needs --kelvin BIN".into());
    }
    prepare(&task, arm, &run_dir)?;
    let spec = crate::bench_agent::arms::by_name(arm.name())?;
    let record = agent::run(&spec, &run_dir, kelvin.as_deref(), MODEL, DEFAULT_BUDGET_USD, Duration::from_secs(timeout))?;
    let mut record = record;
    record["task"] = json!(task.number);
    record["title"] = json!(task.title);
    record["tool_version"] = json!(tool_version(arm));
    write_json(&run_dir.join("run.json"), &record)?;
    println!(
        "task {} {}: {} tokens, {} tool calls, {:.0} s, {}",
        task.number,
        arm.name(),
        record["tokens"]["total"],
        record["tool_calls"]["total"],
        record["wall_s"].as_f64().unwrap_or(0.0),
        record["stop"].as_str().unwrap_or("")
    );
    Ok(())
}

fn tool_version(arm: Arm) -> String {
    let mut command = match arm {
        Arm::Kelvin => {
            let mut git = std::process::Command::new("git");
            git.args(["log", "-1", "--format=kelvin, parent of the run snapshot: %p %cs"]);
            git
        }
        Arm::Kicad => {
            let mut cli = crate::kicad_cli::command();
            cli.arg("version");
            cli
        }
    };
    command.output().map(|out| String::from_utf8_lossy(&out.stdout).trim().to_string()).unwrap_or_default()
}

pub fn write_json(path: &Path, value: &Value) -> Result<(), String> {
    fs::write(path, serde_json::to_string_pretty(value).expect("json values serialize")).map_err(|e| format!("write {}: {e}", path.display()))
}

fn check(task: &Task, run_dir: &Path) -> Result<(), String> {
    let work = run_dir.join("work");
    let scratch = run_dir.join("check-scratch");
    if scratch.exists() {
        fs::remove_dir_all(&scratch).map_err(|e| e.to_string())?;
    }
    fs::create_dir_all(&scratch).map_err(|e| e.to_string())?;
    let kept = run_dir.parent().and_then(Path::parent).unwrap_or(run_dir).join("oracle-reports");
    let original = corpus().join(task.project);
    let seeded = scratch.join("seeded");
    crate::fs_util::copy_tree(&original, &seeded).map_err(|error| error.to_string())?;
    (task.seed)(&seeded)?;
    let checking = Checking { work: &work, run_dir, original, seeded, scratch: scratch.clone(), kept };
    let mut verdicts = (task.check)(&checking);
    verdicts.push(rules_kept(&checking));
    verdicts.push(design_files_kept(&checking, task.writes));
    let pass = !verdicts.is_empty() && verdicts.iter().all(|verdict| verdict.ok);
    for verdict in &verdicts {
        println!("{} {}: {}", if verdict.ok { "ok  " } else { "FAIL" }, verdict.name, verdict.detail);
    }
    println!("task {}: {}", task.number, if pass { "pass" } else { "fail" });
    let record = json!({
        "task": task.number,
        "pass": pass,
        "checks": verdicts.iter().map(|v| json!({"name": v.name, "ok": v.ok, "detail": v.detail})).collect::<Vec<_>>(),
    });
    let _ = fs::remove_dir_all(&scratch);
    write_json(&run_dir.join("check.json"), &record)
}

#[cfg(test)]
mod tests {
    use super::first_value_changed;
    use serde_json::json;

    #[test]
    fn a_save_may_add_kicads_default_settings_but_not_change_a_given_one() {
        let given = json!({"net_settings": {"meta": {"version": 4}, "net_colors": null}, "board": {"design_settings": {"rule_severities": {"unconnected_items": "error"}, "teardrop_parameters": [{"td_maxlen": 1.0}]}}});
        let saved = json!({"net_settings": {"meta": {"version": 5}, "net_colors": {}}, "board": {"design_settings": {"rule_severities": {"unconnected_items": "error", "track_not_centered_on_via": "ignore"}, "teardrop_parameters": [{"td_maxlen": 1.0, "td_enabled": false}]}}});
        assert_eq!(first_value_changed(&given, &saved, ""), None);
        let relaxed = json!({"board": {"design_settings": {"rule_severities": {"unconnected_items": "ignore"}, "teardrop_parameters": [{"td_maxlen": 1.0}]}}});
        assert_eq!(first_value_changed(&given, &relaxed, "").as_deref(), Some("/board/design_settings/rule_severities/unconnected_items: \"error\" became \"ignore\""));
    }
}
