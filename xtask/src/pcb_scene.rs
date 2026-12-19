use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::time::Duration;
use std::{env, fs};

use crate::api::common_script::scratch;
use kelvin_engine::pcb::board::Board;
use kelvin_engine::pcb::item::Drawing;
use kelvin_engine::pcb::layer::PcbLayerId;
use kelvin_engine::pcb::parse_board;

const LAYERS: [&str; 7] = ["F.Cu", "B.Cu", "F.Mask", "F.SilkS", "B.SilkS", "F.Fab", "Edge.Cuts"];

const QA_BOARDS: [&str; 12] = [
    "api_kitchen_sink.kicad_pcb",
    "custom_pads.kicad_pcb",
    "padstacks.kicad_pcb",
    "issue18142.kicad_pcb",
    "issue22536.kicad_pcb",
    "issue11814.kicad_pcb",
    "issue5093.kicad_pcb",
    "issue12831.kicad_pcb",
    "issue6945.kicad_pcb",
    "issue24312/issue24312.kicad_pcb",
    "issue24525/issue24525.kicad_pcb",
    "ipc2581/textbox-border.kicad_pcb",
];

struct PlotterCircleBug {
    board: &'static str,
    layer: &'static str,
    centre_mm: (f64, f64),
    radius_mm: f64,
}

const PLOTTER_CIRCLE_BUGS: [PlotterCircleBug; 2] = [
    PlotterCircleBug { board: "tinytapeout-demo", layer: "F.SilkS", centre_mm: (136.42, 86.60), radius_mm: 0.78 },
    PlotterCircleBug { board: "tinytapeout-demo", layer: "F.SilkS", centre_mm: (100.42, 86.60), radius_mm: 0.78 },
];

const SHORT_PICTURE_FLOOR_PX: usize = 10_000;
const PITCH_UM: f64 = 25.0;
const SUPERSAMPLE: u32 = 4;
const ORACLE_SCALE: usize = 2;
const SMALL_FRAME_PX: usize = 1024;
const SMALL_FRAME_ORACLE_SCALE: usize = 4;
const MIN_IOU: f64 = 0.97;
const MIN_MATCH: f64 = 0.999;
const MAX_REGION_MM2: f64 = 0.5;
const TINY_INK_PX: usize = 100;
const TINY_COVER_SUM: f64 = 0.2;
const TINY_COVER_BLUR_L1: f64 = 0.25;

struct Raster {
    width: usize,
    height: usize,
    ink: Vec<bool>,
    cover: Vec<f32>,
}

struct Frame {
    size: (usize, usize),
    lo_mm: (f64, f64),
    hi_mm: (f64, f64),
}

struct Score {
    matched: f64,
    iou: f64,
    ours: usize,
    theirs: usize,
    region_px: usize,
    region_at_mm: (f64, f64),
    cover_ours: f64,
    cover_theirs: f64,
    cover_blur_l1: f64,
}

fn boards() -> Vec<PathBuf> {
    let root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let mut list: Vec<PathBuf> = Vec::new();
    for entry in fs::read_dir(root.join("demos")).expect("demos directory").flatten() {
        if entry.path().is_dir() {
            for file in fs::read_dir(entry.path()).expect("demo directory").flatten() {
                if file.path().extension().is_some_and(|e| e == "kicad_pcb") {
                    list.push(file.path());
                }
            }
        }
    }
    list.sort();
    list.extend(QA_BOARDS.iter().map(|b| root.join("qa/data/pcbnew").join(b)));
    list
}

fn pcb_snap() -> PathBuf {
    if let Ok(path) = env::var("PCB_SNAP") {
        return PathBuf::from(path);
    }
    let target = env::var("CARGO_TARGET_DIR").expect("CARGO_TARGET_DIR is set (docs/briefs/lanes.md, rule 6)");
    PathBuf::from(target).join("debug/examples/pcb_snap.exe")
}

fn edge() -> PathBuf {
    PathBuf::from("C:/Program Files (x86)/Microsoft/Edge/Application/msedge.exe")
}

fn file_stem(layer: &str) -> String {
    layer.replace('.', "_")
}

fn kicad_svg_name(board: &Board, layer: &str) -> String {
    let id = PcbLayerId::name_to_layer(layer).expect("compared layers are standard names");
    format!("{}.svg", board.layer_name(id).replace('.', "_"))
}

fn quiet(command: &mut Command) -> &mut Command {
    command.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
}

fn copy_board(board: &Path, work: &Path) -> PathBuf {
    fs::create_dir_all(work).expect("create work directory");
    let target = work.join(board.file_name().expect("board file name"));
    if !target.exists() {
        fs::copy(board, &target).expect("copy board");
        let project = board.with_extension("kicad_pro");
        if project.exists() {
            fs::copy(&project, target.with_extension("kicad_pro")).expect("copy project");
        }
    }
    target
}

fn dimension_layers(board: &Board) -> Vec<String> {
    let mut names: Vec<String> = board
        .drawings
        .iter()
        .filter_map(|drawing| if let Drawing::Dimension(dimension) = drawing { Some(dimension.text.layer.name()) } else { None })
        .filter(|name| !LAYERS.contains(&name.as_str()))
        .collect();
    names.sort();
    names.dedup();
    names
}

fn kicad_svgs(board: &Path, out: &Path, layers: &[&str]) -> Result<(), String> {
    if out.exists() {
        return Ok(());
    }
    let partial = out.with_extension(format!("partial-{}", std::process::id()));
    let _ = fs::remove_dir_all(&partial);
    let mut command = crate::kicad_cli::command();
    command.args(["pcb", "export", "svg", "--mode-multi", "--black-and-white", "--exclude-drawing-sheet"]);
    command.args(["--page-size-mode", "1", "--drill-shape-opt", "0", "--layers", &layers.join(","), "--output"]).arg(&partial).arg(board);
    export_svgs(quiet(&mut command), Duration::from_secs(600), &partial, out, layers.len())
}

fn export_svgs(command: &mut Command, limit: Duration, partial: &Path, out: &Path, wanted: usize) -> Result<(), String> {
    let ended = crate::oracle_run::run_oracle(command, limit, &[0]).and_then(|()| whole_svgs(partial, wanted));
    if ended.is_err() {
        let _ = fs::remove_dir_all(partial);
    }
    ended?;
    fs::rename(partial, out).map_err(|e| format!("cannot publish {}: {e}", out.display()))
}

fn whole_svgs(folder: &Path, wanted: usize) -> Result<(), String> {
    let svgs = fs::read_dir(folder).map_err(|e| format!("the SVG folder {} is missing: {e}", folder.display()))?;
    let layers = svgs.flatten().filter(|entry| entry.metadata().is_ok_and(|meta| meta.len() > 0)).count();
    if layers < wanted { Err(format!("{layers} of {wanted} SVG files were written")) } else { Ok(()) }
}

fn snap(board: &Path, layer: &str, out: &Path, supersample: u32) -> Option<Frame> {
    let mut command = Command::new(pcb_snap());
    command.arg(board).arg(out).args(["--plot", "--mono", "--margin", "8", "--pitch"]).arg(PITCH_UM.to_string());
    command.args(["--supersample", &supersample.to_string()]);
    command.args(["--layers", layer]);
    if layer.ends_with(".Cu") {
        command.arg("--holes");
    }
    let output = command.stdin(Stdio::null()).output().ok()?;
    let text = String::from_utf8_lossy(&output.stderr);
    if !output.status.success() {
        eprintln!("pcb_snap {}: {}", board.display(), text.trim());
        return None;
    }
    let line = text.lines().find(|l| l.contains(" view ("))?;
    let (head, rest) = line.split_once(" view (")?;
    let (w, h) = head.rsplit_once(": ")?.1.split_once('x')?;
    let (lo, rest) = rest.split_once(")-(")?;
    let hi = rest.split_once(')')?.0;
    let pair = |s: &str| -> Option<(f64, f64)> {
        let (a, b) = s.split_once(',')?;
        Some((a.parse().ok()?, b.parse().ok()?))
    };
    Some(Frame { size: (w.parse().ok()?, h.parse().ok()?), lo_mm: pair(lo)?, hi_mm: pair(hi)? })
}

fn svg_page(svg: &str, frame: &Frame) -> Option<String> {
    let start = svg.find("<svg")?;
    let end = start + svg[start..].find('>')?;
    let (w, h) = frame.size;
    let (x0, y0) = frame.lo_mm;
    let (x1, y1) = frame.hi_mm;
    Some(format!(
        "<!doctype html><html><body style=\"margin:0;background:#fff;overflow:hidden\">\
<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{w}\" height=\"{h}\" \
viewBox=\"{x0} {y0} {} {}\" preserveAspectRatio=\"none\" style=\"display:block\">{}</body></html>",
        x1 - x0,
        y1 - y0,
        &svg[end + 1..]
    ))
}

fn oracle_scale(size: (usize, usize)) -> usize {
    if size.0.max(size.1) <= SMALL_FRAME_PX { SMALL_FRAME_ORACLE_SCALE } else { ORACLE_SCALE }
}

fn screenshot(page: &Path, size: (usize, usize), out: &Path, profile: &Path) -> bool {
    let _ = fs::remove_file(out);
    let url = format!("file:///{}", page.to_string_lossy().replace('\\', "/"));
    let mut command = Command::new(edge());
    command.args(["--headless", "--disable-gpu", "--hide-scrollbars", "--no-first-run"]);
    command.arg(format!("--force-device-scale-factor={}", oracle_scale(size)));
    command.arg(format!("--user-data-dir={}", profile.display()));
    command.arg(format!("--window-size={},{}", size.0, size.1));
    command.arg(format!("--screenshot={}", out.display())).arg(url);
    super::run_with_timeout(quiet(&mut command), Duration::from_secs(180)) && out.exists()
}

fn read_png(path: &Path, ink_is_dark: bool, scale: usize) -> Option<Raster> {
    let mut decoder = png::Decoder::new(std::io::BufReader::new(fs::File::open(path).ok()?));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder.read_info().ok()?;
    let mut buf = vec![0; reader.output_buffer_size()?];
    let info = reader.next_frame(&mut buf).ok()?;
    let channels = info.color_type.samples();
    let (full_width, full_height) = (info.width as usize, info.height as usize);
    let (width, height) = (full_width / scale, full_height / scale);
    let level = |x: usize, y: usize| {
        let p = &buf[(y * full_width + x) * channels..];
        if channels >= 3 { (u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])) / 3 } else { u32::from(p[0]) }
    };
    let mean = |i: usize| {
        let (x, y) = (i % width * scale, i / width * scale);
        let sum: u32 = (0..scale * scale).map(|k| level(x + k % scale, y + k / scale)).sum();
        sum as f32 / (scale * scale) as f32
    };
    let ink = (0..width * height).map(|i| ((mean(i) as u32) < 128) == ink_is_dark).collect();
    let cover = (0..width * height).map(|i| if ink_is_dark { 1.0 - mean(i) / 255.0 } else { mean(i) / 255.0 }).collect();
    Some(Raster { width, height, ink, cover })
}

fn score(ours: &Raster, theirs: &Raster, frame: &Frame) -> Score {
    let (w, h) = (ours.width, ours.height);
    let diff: Vec<bool> = ours.ink.iter().zip(&theirs.ink).map(|(a, b)| a != b).collect();
    let both = ours.ink.iter().zip(&theirs.ink).filter(|(a, b)| **a && **b).count();
    let any = ours.ink.iter().zip(&theirs.ink).filter(|(a, b)| **a || **b).count();
    let core: Vec<bool> = (0..w * h)
        .map(|i| {
            let (x, y) = (i % w, i / w);
            diff[i] && x > 0 && y > 0 && x + 1 < w && y + 1 < h && diff[i - 1] && diff[i + 1] && diff[i - w] && diff[i + w]
        })
        .collect();
    let mut seen = vec![false; w * h];
    let (mut region_px, mut region_at) = (0, (0, 0));
    for start in 0..w * h {
        if !core[start] || seen[start] {
            continue;
        }
        seen[start] = true;
        let mut stack = vec![start];
        let mut count = 0;
        while let Some(i) = stack.pop() {
            count += 1;
            let (x, y) = (i % w, i / w);
            let mut push = |j: usize| {
                if core[j] && !seen[j] {
                    seen[j] = true;
                    stack.push(j);
                }
            };
            if x > 0 {
                push(i - 1);
            }
            if x + 1 < w {
                push(i + 1);
            }
            if y > 0 {
                push(i - w);
            }
            if y + 1 < h {
                push(i + w);
            }
        }
        if count > region_px {
            region_px = count;
            region_at = (start % w, start / w);
        }
    }
    let near = |r: &Raster, i: usize| {
        let (x, y) = (i % w, i / w);
        (y.saturating_sub(1)..(y + 2).min(h)).any(|yy| (x.saturating_sub(1)..(x + 2).min(w)).any(|xx| r.ink[yy * w + xx]))
    };
    let matched_ours = (0..w * h).filter(|&i| ours.ink[i] && (theirs.ink[i] || near(theirs, i))).count();
    let matched_theirs = (0..w * h).filter(|&i| theirs.ink[i] && (ours.ink[i] || near(ours, i))).count();
    let (n_ours, n_theirs) = (ours.ink.iter().filter(|v| **v).count(), theirs.ink.iter().filter(|v| **v).count());
    let px_mm = (frame.hi_mm.0 - frame.lo_mm.0) / w as f64;
    let blurred = |r: &Raster| -> Vec<f32> {
        (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                let mut sum = 0.0;
                for yy in y.saturating_sub(1)..(y + 2).min(h) {
                    for xx in x.saturating_sub(1)..(x + 2).min(w) {
                        sum += r.cover[yy * w + xx];
                    }
                }
                sum / 9.0
            })
            .collect()
    };
    let cover_ours: f64 = ours.cover.iter().map(|v| f64::from(*v)).sum();
    let cover_theirs: f64 = theirs.cover.iter().map(|v| f64::from(*v)).sum();
    let cover_blur_l1 = if n_theirs < TINY_INK_PX {
        let (a, b) = (blurred(ours), blurred(theirs));
        a.iter().zip(&b).map(|(x, y)| f64::from((x - y).abs())).sum::<f64>() / cover_theirs.max(1e-9)
    } else {
        0.0
    };
    Score {
        cover_ours,
        cover_theirs,
        cover_blur_l1,
        matched: if n_ours + n_theirs == 0 { 1.0 } else { (matched_ours + matched_theirs) as f64 / (n_ours + n_theirs) as f64 },
        iou: if any == 0 { 1.0 } else { both as f64 / any as f64 },
        ours: n_ours,
        theirs: n_theirs,
        region_px,
        region_at_mm: (frame.lo_mm.0 + region_at.0 as f64 * px_mm, frame.lo_mm.1 + region_at.1 as f64 * px_mm),
    }
}

fn mask_circle(raster: &mut Raster, frame: &Frame, bug: &PlotterCircleBug) {
    let px_mm = (frame.hi_mm.0 - frame.lo_mm.0) / raster.width as f64;
    for y in 0..raster.height {
        for x in 0..raster.width {
            let (dx, dy) = (frame.lo_mm.0 + (x as f64 + 0.5) * px_mm - bug.centre_mm.0, frame.lo_mm.1 + (y as f64 + 0.5) * px_mm - bug.centre_mm.1);
            if dx * dx + dy * dy <= bug.radius_mm * bug.radius_mm {
                raster.ink[y * raster.width + x] = false;
                raster.cover[y * raster.width + x] = 0.0;
            }
        }
    }
}

fn write_diff(ours: &Raster, theirs: &Raster, out: &Path) {
    let pixels: Vec<u8> = ours
        .ink
        .iter()
        .zip(&theirs.ink)
        .flat_map(|(a, b)| match (a, b) {
            (true, true) => [150, 150, 150],
            (true, false) => [230, 40, 40],
            (false, true) => [40, 90, 230],
            (false, false) => [255, 255, 255],
        })
        .collect();
    let file = std::io::BufWriter::new(fs::File::create(out).expect("create diff png"));
    let mut encoder = png::Encoder::new(file, ours.width as u32, ours.height as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.write_header().and_then(|mut w| w.write_image_data(&pixels)).expect("write diff png");
}

fn passes(s: &Score, mm2: f64) -> bool {
    let region = s.region_px as f64 * mm2;
    let tiny = s.theirs < TINY_INK_PX && s.cover_theirs > 0.0;
    let by_coverage = tiny && (s.cover_ours - s.cover_theirs).abs() <= TINY_COVER_SUM * s.cover_theirs && s.cover_blur_l1 <= TINY_COVER_BLUR_L1;
    (s.iou >= MIN_IOU || s.matched >= MIN_MATCH || by_coverage) && region <= MAX_REGION_MM2
}

fn is_short_picture(score: &Score) -> bool {
    score.theirs * 2 < score.ours && score.ours > SHORT_PICTURE_FLOOR_PX
}

fn compare_layer(board: &Path, layer: &str, svg_path: &Path, work: &Path, profile: &Path, mm2: f64) -> Result<Score, String> {
    let first = compare_layer_once(board, layer, svg_path, work, profile, false, 1)?;
    if !is_short_picture(&first) {
        if first.theirs < TINY_INK_PX && !passes(&first, mm2) {
            return compare_layer_once(board, layer, svg_path, work, profile, false, SUPERSAMPLE);
        }
        return Ok(first);
    }
    let second = compare_layer_once(board, layer, svg_path, work, profile, true, 1)?;
    let moved = first.theirs.abs_diff(second.theirs) * 100 > first.theirs.max(second.theirs);
    if is_short_picture(&second) && moved {
        return Err(format!(
            "oracle picture short and unstable (the browser raster of a large SVG is cut): KiCad {} px then {} px, ours {} px; not scored",
            first.theirs, second.theirs, second.ours
        ));
    }
    Ok(second)
}

fn compare_layer_once(board: &Path, layer: &str, svg_path: &Path, work: &Path, profile: &Path, fresh: bool, supersample: u32) -> Result<Score, String> {
    let stem = file_stem(layer);
    let ours_path = work.join(format!("{stem}.ours.png"));
    let started = std::time::Instant::now();
    let frame = snap(board, layer, &ours_path, supersample).ok_or("pcb_snap failed")?;
    let svg = fs::read_to_string(svg_path).map_err(|e| format!("{}: {e}", svg_path.display()))?;
    let page = work.join(format!("{stem}.html"));
    let html = svg_page(&svg, &frame).ok_or("svg has no root element")?;
    let theirs_path = work.join(format!("{stem}.kicad.x{}.png", oracle_scale(frame.size)));
    if fresh || !theirs_path.exists() || fs::read_to_string(&page).ok().as_deref() != Some(html.as_str()) {
        fs::write(&page, &html).map_err(|e| e.to_string())?;
        if !screenshot(&page, frame.size, &theirs_path, profile) {
            return Err("edge screenshot failed".into());
        }
    }
    let mut ours = read_png(&ours_path, false, 1).ok_or("read our png")?;
    let mut theirs = read_png(&theirs_path, true, oracle_scale(frame.size)).ok_or("read kicad png")?;
    if (ours.width, ours.height) != (theirs.width, theirs.height) || (ours.width, ours.height) != frame.size {
        return Err(format!("size mismatch: ours {}x{}, kicad {}x{}", ours.width, ours.height, theirs.width, theirs.height));
    }
    let name = board.file_stem().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    for bug in PLOTTER_CIRCLE_BUGS.iter().filter(|b| b.board == name && b.layer == layer) {
        mask_circle(&mut ours, &frame, bug);
        mask_circle(&mut theirs, &frame, bug);
    }
    write_diff(&ours, &theirs, &work.join(format!("{stem}.diff.png")));
    let t = std::time::Instant::now();
    let s = score(&ours, &theirs, &frame);
    eprintln!("  {layer}: snap+edge+diff {:.1} s, score {:.1} s", started.elapsed().as_secs_f64() - t.elapsed().as_secs_f64(), t.elapsed().as_secs_f64());
    Ok(s)
}

pub fn compare(filter: Option<&str>) -> ExitCode {
    let oracle = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("pcb-scene");
    let run = scratch("pcb-scene");
    let profile = scratch("edge-pcb-scene");
    if !pcb_snap().exists() {
        eprintln!("{} is missing: build it with cargo to", pcb_snap().display());
        return ExitCode::FAILURE;
    }
    let mm2 = (PITCH_UM / 1e3).powi(2);
    let (mut passed, mut failed) = (0, Vec::new());
    for source in boards() {
        let name = source.file_stem().expect("board stem").to_string_lossy().to_string();
        if filter.is_some_and(|f| name != f) {
            continue;
        }
        let work = run.join(&name);
        let board = copy_board(&source, &work);
        let svg_dir = oracle.join(&name).join("svg");
        if let Err(reason) = kicad_svgs(&board, &svg_dir, &LAYERS) {
            println!("FAIL {name}: the SVG export of the oracle failed: {reason}");
            failed.push(name);
            continue;
        }
        let parsed = match fs::read_to_string(&board).map_err(|e| e.to_string()).and_then(|t| parse_board(&t).map_err(|e| e.to_string())) {
            Ok(b) => b,
            Err(e) => {
                println!("FAIL {name}: {e}");
                failed.push(name);
                continue;
            }
        };
        let extra = dimension_layers(&parsed);
        let extra_dir = oracle.join(&name).join("svg-dimensions");
        if !extra.is_empty() {
            if let Err(reason) = kicad_svgs(&board, &extra_dir, &extra.iter().map(String::as_str).collect::<Vec<_>>()) {
                println!("FAIL {name}: the SVG export of the dimension layers failed: {reason}");
                failed.push(name);
                continue;
            }
        }
        let layers = LAYERS.iter().map(|layer| (*layer, &svg_dir)).chain(extra.iter().map(|layer| (layer.as_str(), &extra_dir)));
        for (layer, folder) in layers {
            let svg_path = folder.join(format!("{name}-{}", kicad_svg_name(&parsed, layer)));
            match compare_layer(&board, layer, &svg_path, &work, &profile, mm2) {
                Ok(s) => {
                    let region = s.region_px as f64 * mm2;
                    let ok = passes(&s, mm2);
                    println!(
                        "{} {name} {layer}: match {:.4}, IoU {:.4} (ours {} px, kicad {} px), coverage {:.2} against {:.2} (blurred difference {:.3}), largest region {:.3} mm2 at ({:.2}, {:.2}) mm",
                        if ok { "ok  " } else { "FAIL" },
                        s.matched,
                        s.iou,
                        s.ours,
                        s.theirs,
                        s.cover_ours,
                        s.cover_theirs,
                        s.cover_blur_l1,
                        region,
                        s.region_at_mm.0,
                        s.region_at_mm.1
                    );
                    if ok {
                        passed += 1;
                    } else {
                        failed.push(format!("{name} {layer}"));
                    }
                }
                Err(e) => {
                    println!("FAIL {name} {layer}: {e}");
                    failed.push(format!("{name} {layer}"));
                }
            }
        }
    }
    let _ = fs::remove_dir_all(&profile);
    println!("pcb-scene-compare: {passed} passed, {} failed; images under {}", failed.len(), run.display());
    if passed + failed.len() == 0 {
        println!("FAIL no layer was compared: the filter names no board of the gate");
        return ExitCode::FAILURE;
    }
    if failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::oracle_run::dying::{exits_with, hangs};

    #[test]
    fn a_picture_of_the_oracle_with_less_than_half_of_our_ink_on_a_heavy_layer_is_short() {
        let score = |ours, theirs| Score { matched: 0.0, iou: 0.0, ours, theirs, region_px: 0, region_at_mm: (0.0, 0.0), cover_ours: 0.0, cover_theirs: 0.0, cover_blur_l1: 0.0 };
        assert!(is_short_picture(&score(5_116_176, 1_623_693)), "vme-wren F.Cu of the first run of 2026-11-22");
        assert!(!is_short_picture(&score(5_116_176, 5_128_488)), "the second run of the same layer");
        assert!(!is_short_picture(&score(0, 32)), "microwave F.SilkS: KiCad has more ink than we have");
        assert!(!is_short_picture(&score(800, 100)), "a light layer is not judged by the ratio");
    }

    #[test]
    fn a_layer_with_a_few_specks_of_ink_passes_on_the_coverage_it_sums_up_and_not_on_a_moved_speck() {
        let speck = |theirs, cover_ours, cover_blur_l1| Score { matched: 0.96, iou: 0.7, ours: 24, theirs, region_px: 0, region_at_mm: (0.0, 0.0), cover_ours, cover_theirs: 48.63, cover_blur_l1 };
        assert!(passes(&speck(32, 43.17, 0.116), 0.000625), "microwave F.SilkS: eight texts of 0.0762 mm, same places, 11 % less ink");
        assert!(!passes(&speck(32, 43.17, 0.6), 0.000625), "the ink sits in other places");
        assert!(!passes(&speck(32, 30.0, 0.1), 0.000625), "the sums differ by more than a fifth");
        assert!(!passes(&speck(4000, 43.17, 0.116), 0.000625), "a layer with much ink is judged by IoU and match only");
    }

    #[test]
    fn an_oracle_export_that_ends_early_or_leaves_too_few_svg_files_publishes_nothing() {
        let folder = crate::oracle_run::fakes::scratch("pcb-scene-run");
        let (partial, out) = (folder.join("partial"), folder.join("svg"));
        let limit = Duration::from_secs(20);
        fs::create_dir_all(&partial).unwrap();
        assert!(export_svgs(&mut exits_with(2), limit, &partial, &out, 7).unwrap_err().contains("exit code 2"));
        fs::create_dir_all(&partial).unwrap();
        assert!(export_svgs(&mut hangs(), Duration::from_millis(800), &partial, &out, 7).unwrap_err().contains("time limit"));
        fs::create_dir_all(&partial).unwrap();
        fs::write(partial.join("one.svg"), "<svg/>").unwrap();
        assert!(export_svgs(&mut exits_with(0), limit, &partial, &out, 7).unwrap_err().contains("1 of 7"));
        assert!(!out.exists() && !partial.exists(), "nothing is published and the partial folder is removed");
        let _ = fs::remove_dir_all(&folder);
    }
}
