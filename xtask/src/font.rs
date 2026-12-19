use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use kelvin_engine::pcb;

const RENDER_CACHE_BOARDS: [&str; 5] = [
    "demos/jetson-agx-thor-baseboard/jetson-agx-thor-baseboard.kicad_pcb",
    "demos/royalblue54L_feather/RoyalBlue54L-Feather.kicad_pcb",
    "demos/tiny_tapeout/tinytapeout-demo.kicad_pcb",
    "qa/data/pcbnew/issue14549.kicad_pcb",
    "qa/data/pcbnew/issue22475/issue22475.kicad_pcb",
];

type Ring = Vec<(i64, i64)>;

struct Cache {
    header: String,
    block: String,
    rings: Vec<Ring>,
}

fn closing(text: &str, open: usize) -> usize {
    let bytes = text.as_bytes();
    let (mut depth, mut i) = (0, open);
    loop {
        match bytes[i] {
            b'"' => {
                i += 1;
                while bytes[i] != b'"' {
                    i += if bytes[i] == b'\\' { 2 } else { 1 };
                }
            }
            b'(' => depth += 1,
            b')' => {
                depth -= 1;
                if depth == 0 {
                    return i;
                }
            }
            _ => {}
        }
        i += 1;
    }
}

fn nm(value: &str) -> i64 {
    (value.parse::<f64>().expect("a number") * 1e6).round() as i64
}

fn caches(text: &str) -> Vec<Cache> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(offset) = text[from..].find("(render_cache ") {
        let start = from + offset;
        let end = closing(text, start);
        let block = &text[start..=end];
        let header_end = block.find("(polygon").unwrap_or(block.len() - 1);
        let mut rings = Vec::new();
        let mut rest = block;
        while let Some(at) = rest.find("(pts") {
            let pts_end = closing(rest, at);
            let ring = rest[at + 4..pts_end]
                .split("(xy ")
                .skip(1)
                .map(|xy| {
                    let mut parts = xy.trim_end_matches([')', ' ', '\t', '\n', '\r']).split_whitespace();
                    (nm(parts.next().expect("x")), nm(parts.next().expect("y")))
                })
                .collect();
            rings.push(ring);
            rest = &rest[pts_end..];
        }
        found.push(Cache { header: block[..header_end].split_whitespace().collect::<Vec<_>>().join(" "), block: block.split_whitespace().collect(), rings });
        from = end;
    }
    found
}

fn segment_distance(p: (i64, i64), a: (i64, i64), b: (i64, i64)) -> f64 {
    let (dx, dy) = ((b.0 - a.0) as f64, (b.1 - a.1) as f64);
    let length = dx * dx + dy * dy;
    let t = if length == 0.0 { 0.0 } else { ((((p.0 - a.0) as f64) * dx + ((p.1 - a.1) as f64) * dy) / length).clamp(0.0, 1.0) };
    ((p.0 - a.0) as f64 - t * dx).hypot((p.1 - a.1) as f64 - t * dy)
}

fn farthest(from: &[Ring], to: &[Ring]) -> f64 {
    let edges: Vec<((i64, i64), (i64, i64))> = to.iter().flat_map(|ring| (0..ring.len()).map(|i| (ring[i], ring[(i + 1) % ring.len()]))).collect();
    from.iter()
        .flatten()
        .map(|&p| edges.iter().map(|&(a, b)| segment_distance(p, a, b)).fold(f64::INFINITY, f64::min))
        .fold(0.0, f64::max)
}

fn vertices(cache: &Cache) -> usize {
    cache.rings.iter().map(Vec::len).sum()
}

pub fn render_cache_compare(filter: Option<&str>) -> ExitCode {
    let ref_root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let oracle_root = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("upgrade/pcb-io");
    let mut different_files = 0;
    for relative in RENDER_CACHE_BOARDS.iter().filter(|r| filter.is_none_or(|f| r.contains(f))) {
        let source = fs::read_to_string(ref_root.join(relative)).expect("a corpus board");
        let expected = match crate::pcb::upgraded(&ref_root.join(relative), Path::new(relative), &oracle_root, true) {
            Ok(text) => text.replace("\r\n", "\n"),
            Err(e) => {
                println!("ERROR {relative}: {e}");
                different_files += 1;
                continue;
            }
        };
        let written = match pcb::parse_board(&source) {
            Ok(board) => pcb::write_board(&board),
            Err(e) => {
                println!("ERROR {relative}: {e}");
                different_files += 1;
                continue;
            }
        };
        let (ours, theirs) = (caches(&written), caches(&expected));
        let mut equal = 0;
        let mut worst = (0.0f64, String::new());
        let mut header_differences = 0;
        for (a, b) in ours.iter().zip(&theirs) {
            if a.block == b.block {
                equal += 1;
                continue;
            }
            if a.header != b.header {
                header_differences += 1;
            }
            let distance = farthest(&a.rings, &b.rings).max(farthest(&b.rings, &a.rings));
            if distance > worst.0 {
                worst = (distance, format!("{} ({} against {} vertices)", a.header, vertices(a), vertices(b)));
            }
        }
        let (ours_vertices, theirs_vertices): (usize, usize) = (ours.iter().map(vertices).sum(), theirs.iter().map(vertices).sum());
        println!(
            "{relative}: {} caches against {}, {equal} identical, {header_differences} headers differ, vertices {ours_vertices} against {theirs_vertices}, largest distance {:.0} nm",
            ours.len(),
            theirs.len(),
            worst.0
        );
        if !worst.1.is_empty() {
            println!("  worst: {}", worst.1);
        }
        if equal != theirs.len() || ours.len() != theirs.len() {
            different_files += 1;
        }
    }
    println!("{different_files} files differ");
    if different_files == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
