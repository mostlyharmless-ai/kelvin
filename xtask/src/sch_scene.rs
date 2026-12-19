use std::collections::BTreeSet;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;

use crate::api::common_script::scratch;

const PIXELS_PER_MM: f64 = 10.0;
const MATCH_RADIUS: i64 = 2;
const MIN_AGREEMENT: f64 = 0.95;
const MAX_REGION_PIXELS: usize = 2_000;
const RASTER_SCRIPT: &str = include_str!("sch_scene_raster.ps1");

const ITEM_KINDS: [&str; 26] = [
    "(symbol",
    "(wire",
    "(bus ",
    "(bus_entry",
    "(junction",
    "(no_connect",
    "(label",
    "(global_label",
    "(hierarchical_label",
    "(netclass_flag",
    "(text ",
    "(text_box",
    "(table",
    "(rule_area",
    "(polyline",
    "(rectangle",
    "(circle",
    "(arc",
    "(bezier",
    "(sheet ",
    "(image",
    "(dnp yes)",
    "(alternate",
    "(exclude_from_sim yes)",
    "(pin_names hide",
    "(pin_numbers hide",
];

struct Bitmap {
    width: usize,
    height: usize,
    ink: Vec<bool>,
}

impl Bitmap {
    fn read_pbm(path: &Path) -> Option<Bitmap> {
        let bytes = fs::read(path).ok()?;
        let mut fields = Vec::new();
        let mut at = 0;
        while fields.len() < 3 {
            while bytes.get(at)?.is_ascii_whitespace() {
                at += 1;
            }
            let start = at;
            while !bytes.get(at)?.is_ascii_whitespace() {
                at += 1;
            }
            fields.push(String::from_utf8_lossy(&bytes[start..at]).into_owned());
        }
        if fields[0] != "P4" {
            return None;
        }
        let (width, height): (usize, usize) = (fields[1].parse().ok()?, fields[2].parse().ok()?);
        let data = &bytes[at + 1..];
        let row = width.div_ceil(8);
        let ink = (0..width * height).map(|k| data.get((k / width) * row + (k % width) / 8).is_some_and(|b| b & (0x80 >> (k % width % 8)) != 0)).collect();
        Some(Bitmap { width, height, ink })
    }

    fn near(&self, x: usize, y: usize) -> bool {
        let (x, y) = (x as i64, y as i64);
        for dy in -MATCH_RADIUS..=MATCH_RADIUS {
            for dx in -MATCH_RADIUS..=MATCH_RADIUS {
                let (nx, ny) = (x + dx, y + dy);
                if nx >= 0 && ny >= 0 && (nx as usize) < self.width && (ny as usize) < self.height && self.ink[ny as usize * self.width + nx as usize] {
                    return true;
                }
            }
        }
        false
    }
}

struct Score {
    ours: usize,
    theirs: usize,
    iou: f64,
    agreement: f64,
    region: usize,
    region_box_mm: [f64; 4],
}

fn score(ours: &Bitmap, theirs: &Bitmap, diff_bmp: &Path) -> Score {
    let (w, h) = (ours.width.min(theirs.width), ours.height.min(theirs.height));
    let (mut a, mut b, mut both, mut either, mut matched) = (0, 0, 0, 0, 0);
    let mut differs = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            let (o, t) = (ours.ink[y * ours.width + x], theirs.ink[y * theirs.width + x]);
            a += usize::from(o);
            b += usize::from(t);
            both += usize::from(o && t);
            either += usize::from(o || t);
            if o {
                if theirs.near(x, y) { matched += 1 } else { differs[y * w + x] = 1 }
            }
            if t {
                if ours.near(x, y) { matched += 1 } else { differs[y * w + x] |= 2 }
            }
        }
    }
    let (region, bounds) = largest_region(&differs, w, h);
    write_diff_bmp(diff_bmp, ours, theirs, &differs, w, h);
    let mm = |v: usize| v as f64 / PIXELS_PER_MM;
    Score {
        ours: a,
        theirs: b,
        iou: if either == 0 { 1.0 } else { both as f64 / either as f64 },
        agreement: if a + b == 0 { 1.0 } else { matched as f64 / (a + b) as f64 },
        region,
        region_box_mm: [mm(bounds[0]), mm(bounds[1]), mm(bounds[2] + 1), mm(bounds[3] + 1)],
    }
}

fn largest_region(differs: &[u8], w: usize, h: usize) -> (usize, [usize; 4]) {
    let mut seen = vec![false; w * h];
    let mut best = (0, [0; 4]);
    let mut stack = Vec::new();
    for start in 0..w * h {
        if differs[start] == 0 || seen[start] {
            continue;
        }
        seen[start] = true;
        stack.push(start);
        let (mut count, mut bounds) = (0, [usize::MAX, usize::MAX, 0, 0]);
        while let Some(k) = stack.pop() {
            count += 1;
            let (x, y) = (k % w, k / w);
            bounds = [bounds[0].min(x), bounds[1].min(y), bounds[2].max(x), bounds[3].max(y)];
            for (dx, dy) in [(-1, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                let (nx, ny) = (x as i64 + dx, y as i64 + dy);
                if nx < 0 || ny < 0 || nx as usize >= w || ny as usize >= h {
                    continue;
                }
                let n = ny as usize * w + nx as usize;
                if differs[n] != 0 && !seen[n] {
                    seen[n] = true;
                    stack.push(n);
                }
            }
        }
        if count > best.0 {
            best = (count, bounds);
        }
    }
    best
}

fn write_diff_bmp(path: &Path, ours: &Bitmap, theirs: &Bitmap, differs: &[u8], w: usize, h: usize) {
    let row = (w * 3).next_multiple_of(4);
    let size = 54 + row * h;
    let mut out = Vec::with_capacity(size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(size as u32).to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0, 54, 0, 0, 0, 40, 0, 0, 0]);
    out.extend_from_slice(&(w as i32).to_le_bytes());
    out.extend_from_slice(&(h as i32).to_le_bytes());
    out.extend_from_slice(&[1, 0, 24, 0, 0, 0, 0, 0]);
    out.extend_from_slice(&((row * h) as u32).to_le_bytes());
    out.extend_from_slice(&[0; 16]);
    for y in (0..h).rev() {
        let start = out.len();
        for x in 0..w {
            let k = y * w + x;
            let bgr = match differs[k] {
                1 => [0, 0, 220],
                2 => [220, 0, 0],
                _ if ours.ink[y * ours.width + x] || theirs.ink[y * theirs.width + x] => [170, 170, 170],
                _ => [255, 255, 255],
            };
            out.extend_from_slice(&bgr);
        }
        out.resize(start + row, 0);
    }
    let _ = fs::write(path, out);
}

fn run(command: &mut Command, limit: Duration) -> bool {
    command.stdout(Stdio::null()).stderr(Stdio::null());
    super::run_with_timeout(command, limit)
}

fn project_roots(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            project_roots(&path, out);
        } else if path.extension().is_some_and(|e| e == "kicad_pro") && path.with_extension("kicad_sch").is_file() {
            out.push(path.with_extension("kicad_sch"));
        }
    }
}

struct Case {
    name: String,
    file: PathBuf,
    kicad_args: Vec<String>,
    snap_args: Vec<String>,
    fixture: bool,
}

fn fixture_cases(filter: Option<&str>) -> Vec<Case> {
    let Ok(entries) = fs::read_dir("xtask/fixtures/sch-scene") else { return Vec::new() };
    let mut directories: Vec<PathBuf> = entries.flatten().map(|e| e.path()).filter(|p| p.is_dir()).collect();
    directories.sort();
    let mut cases = Vec::new();
    for directory in directories {
        let name = directory.file_name().expect("a directory has a name").to_string_lossy().into_owned();
        let file = directory.join(format!("{name}.kicad_sch"));
        if !file.is_file() || filter.is_some_and(|f| !format!("fixture_{name}").contains(f)) {
            continue;
        }
        let description = fs::read_to_string(directory.join("case.txt")).unwrap_or_default();
        let words = |key: &str| -> Vec<String> {
            description.lines().filter_map(|line| line.strip_prefix(key)).flat_map(|rest| rest.split_whitespace().map(str::to_owned).collect::<Vec<_>>()).collect()
        };
        cases.push(Case { name: format!("fixture_{name}"), file, kicad_args: words("kicad "), snap_args: words("snap "), fixture: true });
    }
    cases
}

fn cases(reference: &Path, filter: Option<&str>) -> Vec<Case> {
    let corpus = |file: PathBuf| {
        let relative = file.strip_prefix(reference).expect("cases are under the reference root");
        let name = relative.to_string_lossy().replace(['\\', '/', ' '], "_").trim_end_matches(".kicad_sch").to_string();
        Case { name, file, kicad_args: Vec::new(), snap_args: Vec::new(), fixture: false }
    };
    let mut found: Vec<Case> = corpus_cases(reference, filter).into_iter().map(corpus).collect();
    found.extend(fixture_cases(filter));
    found
}

fn corpus_cases(reference: &Path, filter: Option<&str>) -> Vec<PathBuf> {
    let mut demos = Vec::new();
    project_roots(&reference.join("demos"), &mut demos);
    let mut qa = Vec::new();
    project_roots(&reference.join("qa").join("data"), &mut qa);
    if let Some(filter) = filter {
        return demos.into_iter().chain(qa).filter(|p| p.to_string_lossy().replace('\\', "/").contains(filter)).collect();
    }
    let mut chosen: BTreeSet<PathBuf> = BTreeSet::new();
    for kind in ITEM_KINDS {
        if let Some(file) = qa.iter().find(|p| fs::read_to_string(p).is_ok_and(|text| text.contains(kind))) {
            chosen.insert(file.clone());
        }
    }
    demos.into_iter().chain(chosen).collect()
}

fn copy_project(from: &Path, to: &Path) {
    let _ = fs::create_dir_all(to);
    let Ok(entries) = fs::read_dir(from) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            copy_project(&path, &to.join(&name));
        } else if path.extension().is_some_and(|e| ["kicad_sch", "kicad_pro", "kicad_wks", "kicad_sym"].iter().any(|k| e == *k))
            || name == "sym-lib-table"
        {
            let _ = fs::copy(&path, to.join(&name));
        }
    }
}

fn svg_size_mm(svg: &Path) -> Option<(f64, f64)> {
    let text = fs::read_to_string(svg).ok()?;
    let number = |key: &str| -> Option<f64> {
        let at = text.find(key)? + key.len();
        text[at..].split('m').next()?.parse().ok()
    };
    Some((number("width=\"")?, number("height=\"")?))
}

pub fn compare(filter: Option<&str>) -> ExitCode {
    let reference = crate::fs_util::kicad_ref();
    let root = env::var_os("SCH_SCENE_ORACLE").map_or_else(|| crate::fs_util::oracle_dir("sch-scene"), PathBuf::from);
    let target = env::var("CARGO_TARGET_DIR").expect("CARGO_TARGET_DIR is set (docs/briefs/lanes.md, rule 6)");
    let example = |profile: &str| Path::new(&target).join(profile).join("examples").join(format!("sch_snap{}", env::consts::EXE_SUFFIX));
    let snap = if example("release").is_file() { example("release") } else { example("debug") };
    if !snap.is_file() {
        eprintln!("{} is missing: build it with `cargo build --release -p kelvin-render --example sch_snap`", snap.display());
        return ExitCode::FAILURE;
    }
    let session = scratch("sch-scene");
    let script = session.join("raster.ps1");
    let _ = fs::create_dir_all(&root);
    let _ = fs::create_dir_all(&session);
    if fs::write(&script, RASTER_SCRIPT).is_err() {
        eprintln!("cannot write {}", script.display());
        return ExitCode::FAILURE;
    }
    let (mut passed, mut failed) = (0, 0);
    println!("{:<64} {:>9} {:>9} {:>6} {:>7} {:>8}  region (mm)", "sheet", "kelvin", "kicad", "IoU", "agree", "region");
    for Case { name, file, kicad_args, snap_args, fixture } in cases(&reference, filter) {
        let case_dir = root.join("cases").join(&name);
        let svg = case_dir.join(file.with_extension("svg").file_name().expect("a file has a name"));
        if fixture {
            let _ = fs::remove_dir_all(&case_dir);
        }
        if !crate::oracle_run::stored(&svg) {
            let work = session.join("work").join(&name);
            let _ = fs::remove_dir_all(&work);
            copy_project(file.parent().expect("a file has a parent"), &work);
            let mut command = crate::kicad_cli::command();
            command.args(["sch", "export", "svg", "-b", "--pages", "1"]).args(&kicad_args).arg("-o").arg(&case_dir).arg(work.join(file.file_name().expect("a file has a name")));
            let produced = crate::oracle_run::produce(&mut command, Duration::from_secs(300), &svg);
            let _ = fs::remove_dir_all(&work);
            if let Err(error) = produced {
                println!("{name:<64} FAIL {error}");
                failed += 1;
                continue;
            }
        }
        let Some((w_mm, h_mm)) = svg_size_mm(&svg) else {
            println!("{name:<64} unreadable SVG size");
            failed += 1;
            continue;
        };
        let (px, py) = ((w_mm * PIXELS_PER_MM).round() as i64, (h_mm * PIXELS_PER_MM).round() as i64);
        let theirs_pbm = case_dir.join("kicad.pbm");
        if !crate::oracle_run::stored(&theirs_pbm) {
            let mut command = Command::new("powershell");
            command.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&script);
            command.args(["-Mode", "svg", "-In"]).arg(&svg);
            command.args(["-W", &w_mm.to_string(), "-H", &h_mm.to_string(), "-Px", &px.to_string(), "-Py", &py.to_string(), "-Out"]).arg(&theirs_pbm);
            if let Err(error) = crate::oracle_run::produce(&mut command, Duration::from_secs(300), &theirs_pbm) {
                println!("{name:<64} FAIL the raster of the oracle: {error}");
                failed += 1;
                continue;
            }
        }
        let ours_pbm = case_dir.join("kelvin.pbm");
        let _ = fs::remove_file(&ours_pbm);
        let mut command = Command::new(&snap);
        command.arg(&file).arg("/").arg(format!("{px}x{py}")).arg("1").arg(&ours_pbm).arg("--plot-bw");
        command.arg("--view").arg(format!("0,0,{w_mm},{h_mm}")).args(&snap_args);
        run(&mut command, Duration::from_secs(300));
        let (Some(ours), Some(theirs)) = (Bitmap::read_pbm(&ours_pbm), Bitmap::read_pbm(&theirs_pbm)) else {
            println!("{name:<64} no raster (kelvin {}, kicad {})", ours_pbm.is_file(), theirs_pbm.is_file());
            failed += 1;
            continue;
        };
        let diff = case_dir.join("diff.bmp");
        let s = score(&ours, &theirs, &diff);
        let mut command = Command::new("powershell");
        command.args(["-NoProfile", "-ExecutionPolicy", "Bypass", "-File"]).arg(&script).args(["-Mode", "png", "-In"]).arg(&diff).arg("-Out").arg(case_dir.join("diff.png"));
        run(&mut command, Duration::from_secs(120));
        let _ = fs::remove_file(&diff);
        let ok = s.agreement >= MIN_AGREEMENT && s.region <= MAX_REGION_PIXELS;
        if ok { passed += 1 } else { failed += 1 }
        let [x0, y0, x1, y1] = s.region_box_mm;
        println!(
            "{name:<64} {:>9} {:>9} {:>6.3} {:>7.4} {:>8}  {x0:.1},{y0:.1},{x1:.1},{y1:.1}{}",
            s.ours,
            s.theirs,
            s.iou,
            s.agreement,
            s.region,
            if ok { "" } else { "  FAIL" }
        );
    }
    let _ = fs::remove_dir_all(&session);
    println!("passed {passed}, failed {failed}; agreement >= {MIN_AGREEMENT} within {MATCH_RADIUS} px at {PIXELS_PER_MM} px/mm, largest differing region <= {MAX_REGION_PIXELS} px; diffs under {}", root.join("cases").display());
    if failed == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

