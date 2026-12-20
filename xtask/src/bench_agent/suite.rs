use std::collections::VecDeque;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{app, arms};
use super::prng::{Rng, os_seed};
use super::run::{self, Order};
use super::spec::{Family, Variant};
use super::stats;
use crate::bench_ax::{MODEL, write_json};

fn default_repeats() -> usize {
    1
}

fn default_budget() -> f64 {
    6.0
}

fn default_timeout() -> u64 {
    1800
}

fn default_concurrency() -> usize {
    2
}

#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Plan {
    pub(crate) arms: Vec<String>,
    pub(crate) families: Vec<String>,
    pub(crate) jobs_per_family: usize,
    #[serde(default = "default_repeats")]
    pub(crate) repeats: usize,
    pub(crate) model: Option<String>,
    #[serde(default = "default_budget")]
    pub(crate) max_run_usd: f64,
    pub(crate) max_total_usd: Option<f64>,
    #[serde(default = "default_timeout")]
    pub(crate) timeout_s: u64,
    #[serde(default = "default_concurrency")]
    pub(crate) concurrency: usize,
    pub(crate) baseline: Option<PathBuf>,
    pub(crate) kelvin: Option<PathBuf>,
    pub(crate) variant: Option<String>,
    pub(crate) sealed: Option<PathBuf>,
    pub(crate) change_from: Option<PathBuf>,
    #[serde(default)]
    pub(crate) stop_after_equal_failures: Option<usize>,
}

#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct Expansion {
    pub(crate) arm: String,
    pub(crate) family: String,
    pub(crate) variant: String,
    pub(crate) seed: u64,
    pub(crate) repeat: u64,
}

#[derive(Serialize, Deserialize)]
struct LockFile {
    plan: Plan,
    runs: Vec<Expansion>,
}

pub(crate) fn parse_variant(word: &str) -> Result<Variant, String> {
    match word {
        "generated" => Ok(Variant::Generated),
        "frozen" => Ok(Variant::Frozen),
        "sealed" => Ok(Variant::Sealed),
        other => Err(format!("variant {other:?} is not generated, frozen or sealed")),
    }
}

impl Plan {
    fn validate(&self) -> Result<(), String> {
        if self.max_total_usd.is_none() {
            return Err("the plan needs max_total_usd (there is no default: a release plan can cost hundreds of dollars)".into());
        }
        if self.max_total_usd.is_some_and(|cap| cap <= 0.0) {
            return Err("max_total_usd must be positive".into());
        }
        if self.arms.is_empty() {
            return Err("the plan needs at least one arm".into());
        }
        for arm in &self.arms {
            arms::by_name(arm)?;
        }
        if self.families.is_empty() {
            return Err("the plan needs at least one family".into());
        }
        for family in &self.families {
            Family::parse(family)?;
        }
        if self.families.iter().any(|family| family == "app") && !self.arms.iter().any(|arm| arm == "kelvin") {
            return Err("the app family needs the kelvin arm".into());
        }
        if self.jobs_per_family == 0 || self.repeats == 0 || self.concurrency == 0 {
            return Err("jobs_per_family, repeats and concurrency must be at least 1".into());
        }
        if self.stop_after_equal_failures == Some(0) {
            return Err("stop_after_equal_failures must be at least 1".into());
        }
        if let Some(variant) = &self.variant {
            parse_variant(variant)?;
        }
        Ok(())
    }

    fn variant(&self) -> Result<Variant, String> {
        if self.sealed.is_some() {
            return Ok(Variant::Sealed);
        }
        match &self.variant {
            Some(word) => parse_variant(word),
            None => Ok(Variant::Generated),
        }
    }

    fn total_cap(&self) -> f64 {
        self.max_total_usd.unwrap_or(0.0)
    }
}

pub(crate) fn expand(plan: &Plan, root: &Path) -> Result<Vec<Expansion>, String> {
    let lock_path = root.join("plan.lock.json");
    if lock_path.is_file() {
        let text = fs::read_to_string(&lock_path).map_err(|e| format!("read {}: {e}", lock_path.display()))?;
        let lock: LockFile = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", lock_path.display()))?;
        let canonical = |words: &[String]| words.iter().map(|word| arms::by_name(word).map(|spec| spec.name.to_string()).unwrap_or_else(|_| word.clone())).collect::<Vec<_>>();
        let mut differs = Vec::new();
        if canonical(&lock.plan.arms) != canonical(&plan.arms) {
            differs.push("arms");
        }
        if lock.plan.families != plan.families {
            differs.push("families");
        }
        if lock.plan.jobs_per_family != plan.jobs_per_family {
            differs.push("jobs_per_family");
        }
        if lock.plan.repeats != plan.repeats {
            differs.push("repeats");
        }
        if !differs.is_empty() {
            return Err(format!("{} differs from the plan in {}; use a new root or remove the lock file", lock_path.display(), differs.join(", ")));
        }
        return Ok(lock.runs);
    }
    let variant = plan.variant()?.name().to_string();
    let mut rng = Rng::new(os_seed());
    let mut seeds: std::collections::BTreeMap<String, Vec<u64>> = std::collections::BTreeMap::new();
    let mut draw_order = plan.families.clone();
    if let Some(position) = draw_order.iter().position(|family| family == "design") {
        let design = draw_order.remove(position);
        draw_order.insert(0, design);
    }
    for family in &draw_order {
        if family == "change" || family == "app" {
            if let Some(design) = seeds.get("design") {
                let shared = design.clone();
                seeds.insert(family.clone(), shared);
                continue;
            }
        }
        let drawn: Vec<u64> = (0..plan.jobs_per_family).map(|_| rng.draw()).collect();
        seeds.insert(family.clone(), drawn);
    }
    let mut runs = Vec::new();
    for arm in &plan.arms {
        let canonical = arms::by_name(arm)?.name.to_string();
        for family in &plan.families {
            if family == "app" && canonical != "kelvin" {
                continue;
            }
            for repeat in 0..plan.repeats as u64 {
                for seed in &seeds[family] {
                    runs.push(Expansion { arm: canonical.clone(), family: family.clone(), variant: variant.clone(), seed: *seed, repeat });
                }
            }
        }
    }
    runs.sort_by_key(|run| run.family == "change" || run.family == "app");
    let lock = LockFile { plan: plan.clone(), runs: runs.clone() };
    write_json(&lock_path, &serde_json::to_value(&lock).map_err(|e| e.to_string())?)?;
    Ok(runs)
}

fn folder_of(root: &Path, expansion: &Expansion) -> Result<PathBuf, String> {
    Ok(run::run_folder(root, &expansion.arm, Family::parse(&expansion.family)?, parse_variant(&expansion.variant)?, expansion.seed, expansion.repeat))
}

pub(crate) struct Ctx {
    kelvin: Option<PathBuf>,
    model: String,
    budget_usd: f64,
    timeout: Duration,
    sealed: Option<PathBuf>,
    change_from: Option<PathBuf>,
}

pub(crate) fn design_source(change_from: &Path, arm: &str, variant: Variant, seed: u64) -> Result<PathBuf, String> {
    let named = change_from.join(arm).join(format!("design-{}-{}", variant.name(), seed));
    if named.is_dir() {
        return Ok(named);
    }
    let arm_dir = change_from.join(arm);
    let suffix = format!("-{seed}");
    let mut found: Vec<PathBuf> = fs::read_dir(&arm_dir).map_err(|e| format!("read {}: {e}", arm_dir.display()))?.flatten().map(|entry| entry.path()).filter(|path| path.is_dir() && path.file_name().is_some_and(|name| name.to_string_lossy().starts_with("design-") && name.to_string_lossy().ends_with(&suffix))).collect();
    found.sort();
    found.into_iter().next().ok_or_else(|| format!("no finished design run with seed {seed} under {} for arm {arm}", change_from.display()))
}

fn source_for(expansion: &Expansion, family: Family, variant: Variant, ctx: &Ctx) -> Result<Option<PathBuf>, String> {
    match (family, variant) {
        (_, Variant::Sealed) => ctx.sealed.clone().map(Some).ok_or_else(|| "a sealed suite needs sealed in the plan".into()),
        (Family::App, Variant::Generated) if app::is_review(&mut Rng::new(expansion.seed)) => Ok(None),
        (Family::Change | Family::App, Variant::Generated) => {
            let root = ctx.change_from.as_deref().ok_or("a change run needs change_from in the plan (the root holding the finished design runs)")?;
            design_source(root, &expansion.arm, variant, expansion.seed).map(Some)
        }
        _ => Ok(None),
    }
}

pub(crate) fn real_runner(expansion: &Expansion, root: &Path, ctx: &Ctx) -> Result<Value, String> {
    let spec = arms::by_name(&expansion.arm)?;
    let family = Family::parse(&expansion.family)?;
    let variant = parse_variant(&expansion.variant)?;
    let source = source_for(expansion, family, variant, ctx)?;
    let order = Order { family, variant, seed: expansion.seed, source: source.as_deref(), arm: spec, repeat: expansion.repeat };
    run::run_one(&order, root, ctx.kelvin.as_deref(), &ctx.model, ctx.budget_usd, ctx.timeout)
}

fn cleanup(folder: &Path, record: &Value, log: &Mutex<Vec<String>>) {
    let is_design = record["family"] == "design";
    let keep_work = is_design || !record["grade"].is_object();
    for name in ["work", "seed", "grade-scratch", "client", "bin"] {
        if keep_work && (name == "work" || name == "seed") {
            continue;
        }
        let dir = folder.join(name);
        if dir.exists() {
            match fs::remove_dir_all(&dir) {
                Ok(()) => {}
                Err(error) => log.lock().expect("log mutex").push(format!("cleanup: could not remove {}: {error}", dir.display())),
            }
        }
    }
    if !is_design && record["grade"]["pass"] == true && record["variant"] != "sealed" {
        let transcript = folder.join("transcript.jsonl");
        if transcript.is_file() {
            match fs::remove_file(&transcript) {
                Ok(()) => {}
                Err(error) => log.lock().expect("log mutex").push(format!("cleanup: could not remove {}: {error}", transcript.display())),
            }
        }
    }
}

fn finish_design_folders(root: &Path, expansions: &[Expansion], records: &[Value], log: &Mutex<Vec<String>>) {
    for expansion in expansions.iter().filter(|run| run.family == "design") {
        let Ok(folder) = folder_of(root, expansion) else { continue };
        let record = records.iter().find(|record| stats::arm_of(record).as_deref() == Some(expansion.arm.as_str()) && record["family"] == "design" && stats::seed_of(record) == expansion.seed && stats::repeat_of(record) == expansion.repeat);
        if record.is_some_and(|record| !record["grade"].is_object()) {
            continue;
        }
        for name in ["work", "seed"] {
            let dir = folder.join(name);
            if dir.exists() {
                match fs::remove_dir_all(&dir) {
                    Ok(()) => {}
                    Err(error) => log.lock().expect("log mutex").push(format!("cleanup: could not remove {}: {error}", dir.display())),
                }
            }
        }
        if record.is_some_and(|record| record["grade"]["pass"] == true) && expansion.variant != "sealed" {
            let transcript = folder.join("transcript.jsonl");
            if transcript.is_file() {
                match fs::remove_file(&transcript) {
                    Ok(()) => {}
                    Err(error) => log.lock().expect("log mutex").push(format!("cleanup: could not remove {}: {error}", transcript.display())),
                }
            }
        }
    }
}

fn kelvin_summary(records: &[Value]) -> Value {
    let kelvin: Vec<&Value> = records.iter().filter(|record| stats::arm_of(record).as_deref() == Some("kelvin") && !stats::setup_error(record)).collect();
    let clean = kelvin.iter().filter(|record| stats::finished_clean(record)).count();
    let tokens: Vec<f64> = kelvin.iter().map(|record| stats::metric_value(record, "tokens")).collect();
    json!({
        "arm": "kelvin",
        "runs": kelvin.len(),
        "finished_clean": clean,
        "finished_clean_rate": if kelvin.is_empty() { 0.0 } else { clean as f64 / kelvin.len() as f64 },
        "median_weighted_tokens": stats::median(&tokens),
    })
}

fn regression_report(plan: &Plan, records: &[Value]) -> Result<(bool, String), String> {
    let Some(baseline_path) = &plan.baseline else { return Ok((false, "no baseline in the plan: nothing compared\n".to_string())) };
    let text = fs::read_to_string(baseline_path).map_err(|e| format!("read {}: {e}", baseline_path.display()))?;
    let baseline: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", baseline_path.display()))?;
    let now = kelvin_summary(records);
    let mut lines = Vec::new();
    let base_rate = baseline["finished_clean_rate"].as_f64().unwrap_or(0.0);
    let now_rate = now["finished_clean_rate"].as_f64().unwrap_or(0.0);
    if now_rate < base_rate - 0.10 {
        lines.push(format!("finished-and-clean rate fell from {:.1}% to {:.1}% (more than 10 points)", base_rate * 100.0, now_rate * 100.0));
    }
    let base_tokens = baseline["median_weighted_tokens"].as_f64().unwrap_or(0.0);
    let now_tokens = now["median_weighted_tokens"].as_f64().unwrap_or(0.0);
    if base_tokens > 0.0 && now_tokens > base_tokens * 1.25 {
        lines.push(format!("median cost-weighted tokens rose from {:.0} to {:.0} (more than 25%)", base_tokens, now_tokens));
    }
    if lines.is_empty() {
        Ok((false, format!("no regression against {}: kelvin finished clean {} of {}, median cost-weighted tokens {:.0}\n", baseline_path.display(), now["finished_clean"], now["runs"], now_tokens)))
    } else {
        Ok((true, format!("regression against {}:\n{}\n", baseline_path.display(), lines.join("\n"))))
    }
}

fn report_text(plan: &Plan, records: &[Value], total_usd: f64) -> String {
    let mut text = format!("# Suite report\n\nModel {} (or the plan default), per-run cap {:.2} USD, total cap {:.2} USD, spent {:.2} USD.\n\n", plan.model.as_deref().unwrap_or(MODEL), plan.max_run_usd, plan.total_cap(), total_usd);
    text.push_str("| arm | runs | finished clean | median cost-weighted tokens | median calls | median shell calls | median wall s | total USD |\n| --- | --- | --- | --- | --- | --- | --- | --- |\n");
    for arm_word in &plan.arms {
        let arm = arms::by_name(arm_word).map(|spec| spec.name.to_string()).unwrap_or_else(|_| arm_word.clone());
        let rows: Vec<&Value> = records.iter().filter(|record| stats::arm_of(record).as_deref() == Some(arm.as_str()) && !stats::setup_error(record)).collect();
        let clean = rows.iter().filter(|record| stats::finished_clean(record)).count();
        let values = |metric: &str| stats::median(&rows.iter().map(|record| stats::metric_value(record, metric)).collect::<Vec<_>>());
        let spent: f64 = rows.iter().map(|record| record["cost_usd"].as_f64().unwrap_or(0.0)).sum();
        text.push_str(&format!("| {arm} | {} | {clean} | {:.0} | {:.1} | {:.1} | {:.1} | {spent:.2} |\n", rows.len(), values("tokens"), values("calls"), values("shell"), values("wall")));
    }
    let setup: Vec<&Value> = records.iter().filter(|record| stats::setup_error(record)).collect();
    if !setup.is_empty() {
        text.push_str(&format!("\nSetup errors (excluded from the comparisons): {}\n", setup.iter().map(|record| format!("{} {} seed {}", stats::arm_of(record).unwrap_or_default(), record["family"].as_str().unwrap_or_default(), stats::seed_of(record))).collect::<Vec<_>>().join(", ")));
    }
    if plan.arms.len() > 1 {
        let baseline = arms::by_name(&plan.arms[0]).map(|spec| spec.name.to_string()).unwrap_or_else(|_| plan.arms[0].clone());
        text.push_str(&format!("\n## Against {baseline}\n"));
        for arm_word in &plan.arms[1..] {
            let candidate = arms::by_name(arm_word).map(|spec| spec.name.to_string()).unwrap_or_else(|_| arm_word.clone());
            let stats = stats::pair(records, &baseline, &candidate);
            text.push_str(&format!("\n{candidate}: {} paired jobs, finished clean {} against {}, paired difference {:.1} points (exact sign p {:.3}).\n", stats.pairs, stats.cand_clean, stats.base_clean, stats.diff * 100.0, stats.sign_p));
            for ratio in &stats.ratios {
                text.push_str(&format!("- {}: {:.2} times (90% interval {:.2} to {:.2})\n", ratio.metric, ratio.ratio, ratio.lo, ratio.hi));
            }
            for ratio in &stats.biased_ratios {
                if ratio.metric == "cost-weighted tokens" {
                    text.push_str(&format!("- cost-weighted tokens on jobs both arms finished clean (biased towards easy jobs): {:.2} times\n", ratio.ratio));
                }
            }
            if !stats.excluded.is_empty() {
                text.push_str(&format!("- excluded (setup error): {}\n", stats.excluded.join(", ")));
            }
        }
    }
    text
}

pub(crate) type Runner<'a> = dyn Fn(&Expansion, &Path, &Ctx) -> Result<Value, String> + Sync + 'a;

fn note_outcome(streak: &Mutex<(Option<String>, usize)>, signature: Option<String>, limit: Option<usize>) -> Option<(usize, String)> {
    let Some(limit) = limit else { return None };
    let mut state = streak.lock().expect("streak mutex");
    let (next, count) = super::plan::streak_after(state.0.clone(), state.1, signature);
    *state = (next.clone(), count);
    (count >= limit).then(|| (count, next.unwrap_or_default()))
}

pub(crate) fn execute_plan(plan: &Plan, root: &Path, runner: &Runner) -> Result<i32, String> {
    plan.validate()?;
    fs::create_dir_all(root).map_err(|e| format!("create {}: {e}", root.display()))?;
    let expansions = expand(plan, root)?;
    let ctx = Ctx { kelvin: plan.kelvin.clone(), model: plan.model.clone().unwrap_or_else(|| MODEL.to_string()), budget_usd: plan.max_run_usd, timeout: Duration::from_secs(plan.timeout_s), sealed: plan.sealed.clone(), change_from: plan.change_from.clone() };
    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let mut spent = 0.0f64;
    for expansion in &expansions {
        let folder = folder_of(root, expansion)?;
        let record_file = folder.join("run.json");
        if record_file.is_file() {
            let text = fs::read_to_string(&record_file).map_err(|e| format!("read {}: {e}", record_file.display()))?;
            let record: Value = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", record_file.display()))?;
            spent += record["cost_usd"].as_f64().unwrap_or(0.0);
        }
    }
    let total = Arc::new(Mutex::new(spent));
    let streak: Arc<Mutex<(Option<String>, usize)>> = Arc::new(Mutex::new((None, 0)));
    let stopped = Arc::new(AtomicBool::new(spent >= plan.total_cap()));
    let mut remaining = 0usize;
    for change_phase in [false, true] {
        let items: VecDeque<Expansion> = expansions.iter().filter(|expansion| (expansion.family == "change" || expansion.family == "app") == change_phase).cloned().collect();
        if items.is_empty() {
            continue;
        }
        let queue: Arc<Mutex<VecDeque<Expansion>>> = Arc::new(Mutex::new(items));
        std::thread::scope(|scope| {
            for _ in 0..plan.concurrency {
                let (queue, total, stopped, log, streak) = (Arc::clone(&queue), Arc::clone(&total), Arc::clone(&stopped), Arc::clone(&log), Arc::clone(&streak));
                let ctx_ref = &ctx;
                scope.spawn(move || loop {
                    if stopped.load(Ordering::Relaxed) {
                        break;
                    }
                    let expansion = { queue.lock().expect("queue mutex").pop_front() };
                    let Some(expansion) = expansion else { break };
                    let folder = match folder_of(root, &expansion) {
                        Ok(folder) => folder,
                        Err(error) => {
                            log.lock().expect("log mutex").push(format!("{} {} seed {}: {error}", expansion.arm, expansion.family, expansion.seed));
                            continue;
                        }
                    };
                    if folder.join("run.json").is_file() {
                        log.lock().expect("log mutex").push(format!("skip {} {} seed {} repeat {}: run.json exists", expansion.arm, expansion.family, expansion.seed, expansion.repeat));
                        continue;
                    }
                    {
                        let spent_now = *total.lock().expect("total mutex");
                        if spent_now >= plan.total_cap() {
                            stopped.store(true, Ordering::Relaxed);
                            let not_started = queue.lock().expect("queue mutex").len() + 1;
                            log.lock().expect("log mutex").push(format!("stop: spent {spent_now:.2} USD reaches the total cap {:.2} USD; {not_started} runs not started", plan.total_cap()));
                            break;
                        }
                    }
                    log.lock().expect("log mutex").push(format!("start {} {} seed {} repeat {}", expansion.arm, expansion.family, expansion.seed, expansion.repeat));
                    match runner(&expansion, root, ctx_ref) {
                        Ok(record) => {
                            cleanup(&folder, &record, &log);
                            let cost = record["cost_usd"].as_f64().unwrap_or(0.0);
                            let total_now = {
                                let mut spent_now = total.lock().expect("total mutex");
                                *spent_now += cost;
                                *spent_now
                            };
                            log.lock().expect("log mutex").push(format!("done {} {} seed {} repeat {}: {:.2} USD, total {:.2} USD", expansion.arm, expansion.family, expansion.seed, expansion.repeat, cost, total_now));
                            if let Some((count, signature)) = note_outcome(&streak, super::plan::failure_signature(&record), plan.stop_after_equal_failures) {
                                stopped.store(true, Ordering::Relaxed);
                                log.lock().expect("log mutex").push(format!("stop: {count} runs in a row failed the same way ({signature}); no further run starts"));
                            }
                            if total_now > plan.total_cap() && !queue.lock().expect("queue mutex").is_empty() {
                                stopped.store(true, Ordering::Relaxed);
                            }
                        }
                        Err(error) => {
                            let record = json!({"arm": expansion.arm, "family": expansion.family, "variant": expansion.variant, "seed": expansion.seed, "repeat": expansion.repeat, "setup_error": true, "error": error, "cost_usd": 0.0, "grade": Value::Null});
                            let note = match fs::create_dir_all(&folder) {
                                Ok(()) => match write_json(&folder.join("run.json"), &record) {
                                    Ok(()) => String::new(),
                                    Err(write_error) => format!(" (could not write run.json: {write_error})"),
                                },
                                Err(write_error) => format!(" (could not write run.json: {write_error})"),
                            };
                            log.lock().expect("log mutex").push(format!("setup error {} {} seed {}: {error}{note}", expansion.arm, expansion.family, expansion.seed));
                            if let Some((count, signature)) = note_outcome(&streak, super::plan::failure_signature(&record), plan.stop_after_equal_failures) {
                                stopped.store(true, Ordering::Relaxed);
                                log.lock().expect("log mutex").push(format!("stop: {count} runs in a row failed the same way ({signature}); no further run starts"));
                            }
                        }
                    }
                });
            }
        });
        remaining += queue.lock().expect("queue mutex").len();
    }
    let total_usd = *total.lock().expect("total mutex");
    let records = stats::load_records(&[root.to_path_buf()])?;
    if remaining == 0 {
        finish_design_folders(root, &expansions, &records, &log);
    } else {
        log.lock().expect("log mutex").push("design folders kept: runs remain after the cap stop, so a resume can still run their change jobs".to_string());
    }
    let all_setup = !records.is_empty() && records.iter().all(|record| stats::setup_error(record));
    let (regressed, regression) = regression_report(plan, &records)?;
    let mut lines = log.lock().expect("log mutex").clone();
    if stopped.load(Ordering::Relaxed) && remaining > 0 {
        if total_usd >= plan.total_cap() {
            lines.push(format!("stopped by the total cap: {remaining} runs not started, spent {total_usd:.2} USD of {:.2} USD", plan.total_cap()));
        } else {
            lines.push(format!("stopped after equal failures: {remaining} runs not started, spent {total_usd:.2} USD of {:.2} USD", plan.total_cap()));
        }
    }
    if all_setup {
        lines.push("every record is a setup error: the runner never started a run".to_string());
    }
    lines.push(format!("suite finished: {} runs planned, {:.2} USD spent", expansions.len(), total_usd));
    fs::write(root.join("suite.log"), lines.join("\n") + "\n").map_err(|e| format!("write {}: {e}", root.join("suite.log").display()))?;
    fs::write(root.join("report.md"), report_text(plan, &records, total_usd)).map_err(|e| format!("write {}: {e}", root.join("report.md").display()))?;
    fs::write(root.join("regression.md"), &regression).map_err(|e| format!("write {}: {e}", root.join("regression.md").display()))?;
    write_json(&root.join("baseline.json"), &kelvin_summary(&records))?;
    if all_setup {
        Ok(2)
    } else if stopped.load(Ordering::Relaxed) && remaining > 0 {
        Ok(3)
    } else if regressed {
        Ok(1)
    } else {
        Ok(0)
    }
}

pub(crate) fn date_string() -> String {
    let days = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |span| span.as_secs() / 86_400) as i64;
    let (mut year, mut era_days) = (1970i64, days);
    loop {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let year_days = if leap { 366 } else { 365 };
        if era_days < year_days {
            break;
        }
        era_days -= year_days;
        year += 1;
    }
    let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
    let months = [31, if leap { 29 } else { 28 }, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut month = 1;
    for length in months {
        if era_days < length {
            break;
        }
        era_days -= length;
        month += 1;
    }
    format!("{year:04}-{month:02}-{:02}", era_days + 1)
}

pub(crate) fn default_root() -> PathBuf {
    let home = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map(PathBuf::from).unwrap_or_default();
    home.join("kelvin-build/bench-agent").join(date_string())
}

fn execute_inner(args: &[&str]) -> Result<ExitCode, String> {
    let mut plan_path: Option<PathBuf> = None;
    let mut root: Option<PathBuf> = None;
    let mut dry = false;
    let mut words = args.iter();
    while let Some(word) = words.next() {
        match *word {
            "--plan" => plan_path = Some(PathBuf::from(words.next().ok_or("--plan needs a file")?)),
            "--root" => root = Some(PathBuf::from(words.next().ok_or("--root needs a folder")?)),
            "--dry" => dry = true,
            other if other.starts_with("--") => return Err(format!("unknown flag {other}")),
            other => return Err(format!("unexpected argument {other:?}")),
        }
    }
    let plan_path = plan_path.ok_or("--plan <file> is required")?;
    let text = fs::read_to_string(&plan_path).map_err(|e| format!("read {}: {e}", plan_path.display()))?;
    let plan: Plan = serde_json::from_str(&text).map_err(|e| format!("{}: {e}", plan_path.display()))?;
    plan.validate()?;
    let root = root.unwrap_or_else(default_root);
    if dry {
        fs::create_dir_all(&root).map_err(|e| format!("create {}: {e}", root.display()))?;
        let expansions = expand(&plan, &root)?;
        println!("suite --dry: {} runs in {}", expansions.len(), root.display());
        for expansion in &expansions {
            println!("  {} {} {} seed {} repeat {}", expansion.arm, expansion.family, expansion.variant, expansion.seed, expansion.repeat);
        }
        if let Some(first) = expansions.first() {
            let ctx = Ctx { kelvin: plan.kelvin.clone(), model: plan.model.clone().unwrap_or_else(|| MODEL.to_string()), budget_usd: plan.max_run_usd, timeout: Duration::from_secs(plan.timeout_s), sealed: plan.sealed.clone(), change_from: plan.change_from.clone() };
            let spec = arms::by_name(&first.arm)?;
            let family = Family::parse(&first.family)?;
            let variant = parse_variant(&first.variant)?;
            let source = source_for(first, family, variant, &ctx)?;
            let order = Order { family, variant, seed: first.seed, source: source.as_deref(), arm: spec, repeat: first.repeat };
            println!("first run:");
            run::run(&order, &root, ctx.kelvin.as_deref(), &ctx.model, ctx.budget_usd, ctx.timeout, true)?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    match execute_plan(&plan, &root, &real_runner) {
        Ok(code) => Ok(ExitCode::from(code as u8)),
        Err(error) => {
            eprintln!("suite: {error}");
            Ok(ExitCode::from(2))
        }
    }
}

pub(crate) fn execute(args: &[&str]) -> Result<ExitCode, String> {
    match execute_inner(args) {
        Ok(code) => Ok(code),
        Err(error) => {
            eprintln!("suite: {error}");
            Ok(ExitCode::from(2))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn a_suite_restart_does_not_rerun_a_finished_job_and_keeps_the_seeds() {
        let root = std::env::temp_dir().join(format!("kelvin-suite-a1b-{}", std::process::id()));
        if root.exists() {
            fs::remove_dir_all(&root).unwrap();
        }
        let plan = Plan { arms: vec!["kelvin".to_string()], families: vec!["route".to_string()], jobs_per_family: 2, repeats: 1, model: None, max_run_usd: 6.0, max_total_usd: Some(100.0), timeout_s: 1800, concurrency: 1, baseline: None, kelvin: None, variant: None, sealed: None, change_from: None, stop_after_equal_failures: None };
        let calls = Arc::new(AtomicUsize::new(0));
        let runner = {
            let calls = Arc::clone(&calls);
            move |expansion: &Expansion, root: &Path, _ctx: &Ctx| -> Result<Value, String> {
                calls.fetch_add(1, Ordering::Relaxed);
                let folder = folder_of(root, expansion)?;
                fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
                let record = json!({"arm": expansion.arm, "family": expansion.family, "variant": expansion.variant, "seed": expansion.seed, "repeat": expansion.repeat, "cost_usd": 0.5, "grade": {"pass": true, "clean_strict": true, "finished": true}, "tokens": {"total": 100}, "tool_calls": {"total": 3}, "shell_calls": 1, "errors": 0, "wall_s": 1.0});
                write_json(&folder.join("run.json"), &record)?;
                Ok(record)
            }
        };
        assert_eq!(execute_plan(&plan, &root, &runner).unwrap(), 0);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        let lock = fs::read_to_string(root.join("plan.lock.json")).unwrap();
        assert_eq!(execute_plan(&plan, &root, &runner).unwrap(), 0);
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(fs::read_to_string(root.join("plan.lock.json")).unwrap(), lock);
        assert!(root.join("report.md").is_file() && root.join("regression.md").is_file());
        let baseline: Value = serde_json::from_str(&fs::read_to_string(root.join("baseline.json")).unwrap()).unwrap();
        assert_eq!(baseline["runs"], 2);
        fs::remove_dir_all(&root).unwrap();
    }
}
