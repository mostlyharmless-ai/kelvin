use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;
use std::{env, fs};

use crate::model3d::{prepare, Models, BOARDS, STEP_BOARDS, TIMEOUT};
use crate::oracle_run::{is_known_failure, stored};

const BOARD_LAYERS: &[&str] = &["--include-tracks", "--include-pads", "--include-zones", "--include-inner-copper", "--include-silkscreen", "--include-soldermask"];

pub(crate) const FORMATS: &[(&str, &str, &str, &[&str])] = &[
    ("glb", "glb", "glb", &[]),
    ("glb-layers", "glb", "glb", BOARD_LAYERS),
    ("glb-tracks", "glb", "glb", &["--include-tracks", "--include-zones"]),
    ("glb-pads", "glb", "glb", &["--include-pads"]),
    ("glb-inner", "glb", "glb", &["--include-inner-copper", "--include-tracks", "--include-zones"]),
    ("glb-silk-mask", "glb", "glb", &["--include-silkscreen", "--include-soldermask"]),
    ("glb-no-board", "glb", "glb", &["--no-board-body", "--include-pads", "--include-tracks"]),
    ("glb-cut-vias", "glb", "glb", &["--cut-vias-in-body", "--include-tracks"]),
    ("glb-fill-vias", "glb", "glb", &["--fill-all-vias", "--include-tracks"]),
    ("glb-no-extra-pad", "glb", "glb", &["--no-extra-pad-thickness", "--include-pads"]),
    ("glb-fuse", "glb", "glb", &["--fuse-shapes", "--include-pads", "--include-tracks"]),
    ("glb-net-filter", "glb", "glb", &["--net-filter", "GND", "--include-tracks", "--include-pads", "--include-zones"]),
    ("glb-drill-origin", "glb", "glb", &["--drill-origin"]),
    ("glb-grid-origin", "glb", "glb", &["--grid-origin"]),
    ("glb-user-origin", "glb", "glb", &["--user-origin", "10x20mm"]),
    ("glb-models", "glb", "glb", &[]),
    ("glb-models-dnp", "glb", "glb", &["--no-dnp", "--no-unspecified"]),
    ("glb-models-filter", "glb", "glb", &["--component-filter", "C*,R1"]),
    ("stl", "stl", "stl", &[]),
    ("stl-models", "stl", "stl", &[]),
    ("ply-models", "ply", "ply", &[]),
    ("stl-layers", "stl", "stl", BOARD_LAYERS),
    ("ply", "ply", "ply", &[]),
    ("ply-layers", "ply", "ply", BOARD_LAYERS),
    ("step", "step", "step", &[]),
    ("step-layers", "step", "step", BOARD_LAYERS),
    ("stpz", "stpz", "stpz", &[]),
    ("step-fuse", "step", "step", &["--fuse-shapes", "--include-pads", "--include-tracks"]),
    ("step-cut-vias", "step", "step", &["--cut-vias-in-body", "--include-tracks"]),
    ("step-origin", "step", "step", &["--user-origin", "10x20mm"]),
    ("step-net-filter", "step", "step", &["--net-filter", "GND", "--include-tracks", "--include-pads", "--include-zones"]),
    ("glb-min-distance", "glb", "glb", &["--min-distance", "0.5mm"]),
    ("glb-fixture", "glb", "glb", BOARD_LAYERS),
    ("step-fixture", "step", "step", BOARD_LAYERS),
    ("brep-fixture", "brep", "brep", BOARD_LAYERS),
    ("glb-cuts", "glb", "glb", BOARD_LAYERS),
    ("step-cuts", "step", "step", BOARD_LAYERS),
    ("brep-cuts", "brep", "brep", BOARD_LAYERS),
    ("glb-models-subst", "glb", "glb", &["--subst-models"]),
    ("step-models", "step", "step", &[]),
    ("step-models-board", "step", "step", &["--board-only"]),
    ("u3d-models", "u3d", "u3d", &[]),
    ("3dpdf-models", "3dpdf", "pdf", &[]),
    ("u3d-layers", "u3d", "u3d", BOARD_LAYERS),
    ("brep", "brep", "brep", &[]),
    ("brep-layers", "brep", "brep", BOARD_LAYERS),
    ("brep-models", "brep", "brep", &[]),
    ("xao", "xao", "xao", &[]),
    ("xao-pads", "xao", "xao", &["--include-pads"]),
    ("xao-layers", "xao", "xao", BOARD_LAYERS),
    ("u3d", "u3d", "u3d", &[]),
    ("3dpdf", "3dpdf", "pdf", &[]),
];

const CUTS_FIXTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/model3d/cuts.kicad_pcb");
const CUTS_BOARDS: &[&str] = &[
    CUTS_FIXTURE,
    "../qa/data/pcbnew/issue25021/backdrill.kicad_pcb",
    "../qa/data/pcbnew/issue19325/issue19325.kicad_pcb",
];
const FIXTURE_BOARD: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/fixtures/model3d/dash-table.kicad_pcb");
const BBOX_TOLERANCE_MM: f64 = 0.05;
const RELATIVE_TOLERANCE: f64 = 0.03;
const SMALL_AREA_MM2: f64 = 1.0;
const SMALL_VOLUME_MM3: f64 = 0.5;
const COMPONENT_BBOX_TOLERANCE_MM: f64 = 0.2;
const COMPONENT_RELATIVE_TOLERANCE: f64 = 0.3;

type Point = [f64; 3];

#[derive(Default, Clone)]
struct Piece {
    name: String,
    colour: Option<[f64; 4]>,
    mixed_colours: bool,
    triangles: Vec<[Point; 3]>,
}

struct Stats {
    min: Point,
    max: Point,
    area: f64,
    volume: f64,
    triangles: usize,
}

fn stats(triangles: &[[Point; 3]]) -> Stats {
    let (mut min, mut max) = ([f64::MAX; 3], [f64::MIN; 3]);
    let (mut area, mut volume) = (0.0, 0.0);
    for [a, b, c] in triangles {
        for p in [a, b, c] {
            for axis in 0..3 {
                min[axis] = min[axis].min(p[axis]);
                max[axis] = max[axis].max(p[axis]);
            }
        }
        let u = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let v = [c[0] - a[0], c[1] - a[1], c[2] - a[2]];
        let cross = [u[1] * v[2] - u[2] * v[1], u[2] * v[0] - u[0] * v[2], u[0] * v[1] - u[1] * v[0]];
        area += (cross[0] * cross[0] + cross[1] * cross[1] + cross[2] * cross[2]).sqrt() / 2.0;
        volume += (a[0] * (b[1] * c[2] - b[2] * c[1]) - a[1] * (b[0] * c[2] - b[2] * c[0]) + a[2] * (b[0] * c[1] - b[1] * c[0])) / 6.0;
    }
    Stats { min, max, area, volume: volume.abs(), triangles: triangles.len() }
}

fn read_stl(bytes: &[u8]) -> Result<Vec<Piece>, String> {
    let text_start = bytes.get(..5).is_some_and(|head| head == b"solid");
    let mut triangles = Vec::new();
    if text_start && bytes.windows(5).any(|window| window == b"facet") {
        let text = String::from_utf8_lossy(bytes);
        let mut vertices: Vec<Point> = Vec::new();
        for line in text.lines() {
            let mut words = line.split_whitespace();
            if words.next() == Some("vertex") {
                let numbers: Vec<f64> = words.filter_map(|word| word.parse().ok()).collect();
                if numbers.len() == 3 {
                    vertices.push([numbers[0], numbers[1], numbers[2]]);
                }
            }
        }
        triangles.extend(vertices.chunks_exact(3).map(|chunk| [chunk[0], chunk[1], chunk[2]]));
    } else {
        let count = u32::from_le_bytes(bytes.get(80..84).ok_or("a binary STL is shorter than its header")?.try_into().expect("four bytes")) as usize;
        for index in 0..count {
            let base = 84 + index * 50 + 12;
            let record = bytes.get(base..base + 36).ok_or("a binary STL ends inside a triangle")?;
            let float = |at: usize| f64::from(f32::from_le_bytes(record[at * 4..at * 4 + 4].try_into().expect("four bytes")));
            triangles.push([[float(0), float(1), float(2)], [float(3), float(4), float(5)], [float(6), float(7), float(8)]]);
        }
    }
    Ok(vec![Piece { name: "stl".into(), colour: None, mixed_colours: false, triangles }])
}

fn read_ply(bytes: &[u8]) -> Result<Vec<Piece>, String> {
    let header_end = bytes.windows(11).position(|window| window == b"end_header\n").ok_or("a PLY has no end_header")? + 11;
    let header = String::from_utf8_lossy(&bytes[..header_end]).into_owned();
    let binary = header.contains("binary_little_endian");
    let (mut vertex_count, mut face_count) = (0usize, 0usize);
    let mut vertex_props: Vec<(String, String)> = Vec::new();
    let mut face_props: Vec<Vec<String>> = Vec::new();
    let mut current = "";
    for line in header.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["element", "vertex", count] => {
                vertex_count = count.parse().map_err(|_| "a bad vertex count")?;
                current = "vertex";
            }
            ["element", "face", count] => {
                face_count = count.parse().map_err(|_| "a bad face count")?;
                current = "face";
            }
            ["element", ..] => current = "other",
            ["property", "list", rest @ ..] if current == "face" => face_props.push(rest.iter().map(|s| s.to_string()).collect()),
            ["property", kind, name] if current == "vertex" => vertex_props.push((kind.to_string(), name.to_string())),
            ["property", kind, _] if current == "face" => face_props.push(vec![kind.to_string()]),
            _ => {}
        }
    }
    let size = |kind: &str| match kind {
        "char" | "uchar" | "int8" | "uint8" => 1,
        "short" | "ushort" | "int16" | "uint16" => 2,
        "double" | "float64" => 8,
        _ => 4,
    };
    let body = &bytes[header_end..];
    let mut points: Vec<Point> = Vec::with_capacity(vertex_count);
    let mut triangles = Vec::new();
    if binary {
        let mut at = 0usize;
        let read_number = |at: &mut usize, kind: &str| -> f64 {
            let width = size(kind);
            let slice = &body[*at..*at + width];
            *at += width;
            match kind {
                "float" | "float32" => f64::from(f32::from_le_bytes(slice.try_into().expect("four bytes"))),
                "double" | "float64" => f64::from_le_bytes(slice.try_into().expect("eight bytes")),
                "uchar" | "uint8" => f64::from(slice[0]),
                "char" | "int8" => f64::from(slice[0] as i8),
                "short" | "int16" => f64::from(i16::from_le_bytes(slice.try_into().expect("two bytes"))),
                "ushort" | "uint16" => f64::from(u16::from_le_bytes(slice.try_into().expect("two bytes"))),
                "uint" | "uint32" => f64::from(u32::from_le_bytes(slice.try_into().expect("four bytes"))),
                _ => f64::from(i32::from_le_bytes(slice.try_into().expect("four bytes"))),
            }
        };
        for _ in 0..vertex_count {
            let mut point = [0.0; 3];
            for (kind, name) in &vertex_props {
                let value = read_number(&mut at, kind);
                match name.as_str() {
                    "x" => point[0] = value,
                    "y" => point[1] = value,
                    "z" => point[2] = value,
                    _ => {}
                }
            }
            points.push(point);
        }
        for _ in 0..face_count {
            for property in &face_props {
                if property.len() == 3 {
                    let count = read_number(&mut at, &property[0]) as usize;
                    let indices: Vec<usize> = (0..count).map(|_| read_number(&mut at, &property[1]) as usize).collect();
                    if property[2] == "vertex_indices" || property[2] == "vertex_index" {
                        for corner in 1..indices.len().saturating_sub(1) {
                            triangles.push([points[indices[0]], points[indices[corner]], points[indices[corner + 1]]]);
                        }
                    }
                } else {
                    read_number(&mut at, &property[0]);
                }
            }
        }
    } else {
        let text = String::from_utf8_lossy(body);
        let mut lines = text.lines();
        for _ in 0..vertex_count {
            let values: Vec<f64> = lines.next().ok_or("a PLY ends inside the vertices")?.split_whitespace().filter_map(|word| word.parse().ok()).collect();
            let at = |name: &str| vertex_props.iter().position(|(_, n)| n == name).map(|i| values[i]).unwrap_or(0.0);
            points.push([at("x"), at("y"), at("z")]);
        }
        for _ in 0..face_count {
            let values: Vec<f64> = lines.next().ok_or("a PLY ends inside the faces")?.split_whitespace().filter_map(|word| word.parse().ok()).collect();
            let count = values[0] as usize;
            let indices: Vec<usize> = values[1..=count].iter().map(|v| *v as usize).collect();
            for corner in 1..indices.len().saturating_sub(1) {
                triangles.push([points[indices[0]], points[indices[corner]], points[indices[corner + 1]]]);
            }
        }
    }
    Ok(vec![Piece { name: "ply".into(), colour: None, mixed_colours: false, triangles }])
}

fn matrix_multiply(a: &[f64; 16], b: &[f64; 16]) -> [f64; 16] {
    let mut out = [0.0; 16];
    for column in 0..4 {
        for row in 0..4 {
            out[column * 4 + row] = (0..4).map(|k| a[k * 4 + row] * b[column * 4 + k]).sum();
        }
    }
    out
}

fn node_matrix(node: &serde_json::Value) -> [f64; 16] {
    let numbers = |key: &str| node.get(key).and_then(|v| v.as_array()).map(|a| a.iter().map(|n| n.as_f64().unwrap_or(0.0)).collect::<Vec<f64>>());
    if let Some(matrix) = numbers("matrix") {
        return matrix.try_into().unwrap_or([1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
    }
    let t = numbers("translation").unwrap_or(vec![0.0; 3]);
    let r = numbers("rotation").unwrap_or(vec![0.0, 0.0, 0.0, 1.0]);
    let s = numbers("scale").unwrap_or(vec![1.0; 3]);
    let (x, y, z, w) = (r[0], r[1], r[2], r[3]);
    [
        (1.0 - 2.0 * (y * y + z * z)) * s[0], 2.0 * (x * y + z * w) * s[0], 2.0 * (x * z - y * w) * s[0], 0.0,
        2.0 * (x * y - z * w) * s[1], (1.0 - 2.0 * (x * x + z * z)) * s[1], 2.0 * (y * z + x * w) * s[1], 0.0,
        2.0 * (x * z + y * w) * s[2], 2.0 * (y * z - x * w) * s[2], (1.0 - 2.0 * (x * x + y * y)) * s[2], 0.0,
        t[0], t[1], t[2], 1.0,
    ]
}

fn read_glb(bytes: &[u8]) -> Result<Vec<Piece>, String> {
    if bytes.get(..4) != Some(b"glTF") {
        return Err("not a GLB file".into());
    }
    let (mut json, mut bin): (Option<serde_json::Value>, &[u8]) = (None, &[]);
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let length = u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four bytes")) as usize;
        let kind = &bytes[at + 4..at + 8];
        let chunk = &bytes[at + 8..(at + 8 + length).min(bytes.len())];
        if kind == b"JSON" {
            json = Some(serde_json::from_slice(chunk).map_err(|e| e.to_string())?);
        } else if kind == b"BIN\0" {
            bin = chunk;
        }
        at += 8 + length;
    }
    let json = json.ok_or("a GLB has no JSON chunk")?;
    let accessor = |index: usize| -> Result<(Vec<f64>, usize), String> {
        let accessor = &json["accessors"][index];
        let view = &json["bufferViews"][accessor["bufferView"].as_u64().ok_or("an accessor has no buffer view")? as usize];
        let components = match accessor["type"].as_str() {
            Some("VEC3") => 3,
            Some("VEC4") => 4,
            Some("VEC2") => 2,
            _ => 1,
        };
        let count = accessor["count"].as_u64().unwrap_or(0) as usize;
        let component_type = accessor["componentType"].as_u64().unwrap_or(5126);
        let width = match component_type {
            5126 | 5125 => 4,
            5123 | 5122 => 2,
            _ => 1,
        };
        let stride = view["byteStride"].as_u64().map_or(components * width, |s| s as usize);
        let start = view["byteOffset"].as_u64().unwrap_or(0) as usize + accessor["byteOffset"].as_u64().unwrap_or(0) as usize;
        let mut values = Vec::with_capacity(count * components);
        for element in 0..count {
            for component in 0..components {
                let base = start + element * stride + component * width;
                let slice = bin.get(base..base + width).ok_or("an accessor reads outside the buffer")?;
                values.push(match component_type {
                    5126 => f64::from(f32::from_le_bytes(slice.try_into().expect("four bytes"))),
                    5125 => f64::from(u32::from_le_bytes(slice.try_into().expect("four bytes"))),
                    5123 => f64::from(u16::from_le_bytes(slice.try_into().expect("two bytes"))),
                    _ => f64::from(slice[0]),
                });
            }
        }
        Ok((values, components))
    };
    let mut pieces = Vec::new();
    let scene = json["scene"].as_u64().unwrap_or(0) as usize;
    let roots: Vec<usize> = json["scenes"][scene]["nodes"].as_array().map(|a| a.iter().filter_map(|n| n.as_u64().map(|n| n as usize)).collect()).unwrap_or_default();
    let mut stack: Vec<(usize, [f64; 16], Option<usize>)> = roots.iter().rev().map(|n| (*n, [1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0], None)).collect();
    let mut groups: Vec<usize> = Vec::new();
    while let Some((index, parent, group)) = stack.pop() {
        let node = &json["nodes"][index];
        let matrix = matrix_multiply(&parent, &node_matrix(node));
        let group = group.unwrap_or(index);
        if let Some(children) = node["children"].as_array() {
            for child in children.iter().rev().filter_map(|c| c.as_u64()) {
                let child_group = if roots.contains(&index) { child as usize } else { group };
                stack.push((child as usize, matrix, Some(child_group)));
            }
        }
        let Some(mesh) = node["mesh"].as_u64() else { continue };
        let mesh = &json["meshes"][mesh as usize];
        let node_name = node["name"].as_str().filter(|name| !name.starts_with("=>"));
        let mut piece = Piece { name: node_name.or(mesh["name"].as_str()).unwrap_or("").to_string(), ..Piece::default() };
        for primitive in mesh["primitives"].as_array().into_iter().flatten() {
            if primitive["mode"].as_u64().unwrap_or(4) != 4 {
                continue;
            }
            if let Some(material) = primitive["material"].as_u64() {
                let factor = &json["materials"][material as usize]["pbrMetallicRoughness"]["baseColorFactor"];
                if let Some(values) = factor.as_array() {
                    let colour: Vec<f64> = values.iter().map(|v| v.as_f64().unwrap_or(0.0)).collect();
                    let colour: Option<[f64; 4]> = colour.try_into().ok();
                    if piece.colour.is_some() && colour != piece.colour {
                        piece.mixed_colours = true;
                    }
                    piece.colour = colour;
                }
            }
            let (positions, _) = accessor(primitive["attributes"]["POSITION"].as_u64().ok_or("a primitive has no positions")? as usize)?;
            let points: Vec<Point> = positions
                .chunks_exact(3)
                .map(|p| {
                    let x = matrix[0] * p[0] + matrix[4] * p[1] + matrix[8] * p[2] + matrix[12];
                    let y = matrix[1] * p[0] + matrix[5] * p[1] + matrix[9] * p[2] + matrix[13];
                    let z = matrix[2] * p[0] + matrix[6] * p[1] + matrix[10] * p[2] + matrix[14];
                    [x * 1000.0, -z * 1000.0, y * 1000.0]
                })
                .collect();
            let indices: Vec<usize> = match primitive["indices"].as_u64() {
                Some(accessor_index) => accessor(accessor_index as usize)?.0.iter().map(|v| *v as usize).collect(),
                None => (0..points.len()).collect(),
            };
            for triangle in indices.chunks_exact(3) {
                piece.triangles.push([points[triangle[0]], points[triangle[1]], points[triangle[2]]]);
            }
        }
        groups.push(group);
        pieces.push(piece);
    }
    let mut merged: Vec<(usize, Piece)> = Vec::new();
    for (group, piece) in groups.into_iter().zip(pieces) {
        match merged.iter_mut().find(|(existing, _)| *existing == group) {
            Some((_, into)) => {
                if into.colour != piece.colour || piece.mixed_colours {
                    into.mixed_colours = true;
                }
                into.triangles.extend(piece.triangles);
            }
            None => {
                let group_name = json["nodes"][group]["name"].as_str().filter(|name| !name.starts_with("=>"));
                let name = group_name.map_or(piece.name.clone(), str::to_string);
                merged.push((group, Piece { name, ..piece }));
            }
        }
    }
    Ok(merged.into_iter().map(|(_, piece)| piece).collect())
}

fn inflate_gzip(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.get(..2) != Some(&[0x1f, 0x8b]) {
        return Ok(bytes.to_vec());
    }
    let flags = bytes[3];
    let mut at = 10;
    if flags & 4 != 0 {
        at += 2 + usize::from(u16::from_le_bytes([bytes[at], bytes[at + 1]]));
    }
    for bit in [8, 16] {
        if flags & bit != 0 {
            while bytes[at] != 0 {
                at += 1;
            }
            at += 1;
        }
    }
    if flags & 2 != 0 {
        at += 2;
    }
    miniz_oxide::inflate::decompress_to_vec(&bytes[at..bytes.len() - 8]).map_err(|error| format!("gzip: {error:?}"))
}

fn step_products(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for part in text.split("PRODUCT(").skip(1) {
        let Some(part) = part.trim_start().strip_prefix('\'') else { continue };
        let mut name = String::new();
        let mut chars = part.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                } else {
                    break;
                }
            }
            name.push(c);
        }
        names.push(name.replace(['\r', '\n'], ""));
    }
    names
}

fn step_colours(text: &str) -> Vec<[f64; 3]> {
    let mut colours: Vec<[f64; 3]> = Vec::new();
    for part in text.split("COLOUR_RGB('',").skip(1) {
        let numbers: Vec<f64> = part.split(')').next().unwrap_or("").split(',').filter_map(|n| n.trim().parse().ok()).collect();
        if let [r, g, b] = numbers[..] {
            if !colours.iter().any(|c| (c[0] - r).abs() < 0.005 && (c[1] - g).abs() < 0.005 && (c[2] - b).abs() < 0.005) {
                colours.push([r, g, b]);
            }
        }
    }
    colours.sort_by(f64_triplet_order);
    colours
}

fn f64_triplet_order(a: &[f64; 3], b: &[f64; 3]) -> std::cmp::Ordering {
    a.iter().zip(b).map(|(x, y)| x.total_cmp(y)).find(|o| o.is_ne()).unwrap_or(std::cmp::Ordering::Equal)
}

fn read_step(bytes: &[u8], scratch: &Path) -> Result<Vec<Piece>, String> {
    let text = String::from_utf8_lossy(&inflate_gzip(bytes)?).into_owned();
    fs::write(scratch, &text).map_err(|error| error.to_string())?;
    let scene = kelvin_engine::pcb::model3d::step::load_step(scratch).map_err(|error| format!("the STEP loader: {error:?}"))?;
    let model = scene.get_model().ok_or("the STEP file has no meshes")?;
    let mut triangles = Vec::new();
    for mesh in &model.meshes {
        if env::var_os("KELVIN_GATE_DEBUG").is_some() {
            let (mut low, mut high) = ([f32::MAX; 3], [f32::MIN; 3]);
            for position in &mesh.positions {
                for axis in 0..3 {
                    low[axis] = low[axis].min(position[axis]);
                    high[axis] = high[axis].max(position[axis]);
                }
            }
            eprintln!("mesh {} positions, {} faces, {low:?} {high:?}", mesh.positions.len(), mesh.face_idx.len() / 3);
        }
        for face in mesh.face_idx.chunks_exact(3) {
            let point = |i: u32| mesh.positions[i as usize].map(f64::from);
            triangles.push([point(face[0]), point(face[1]), point(face[2])]);
        }
    }
    Ok(vec![Piece { name: "step".into(), colour: None, mixed_colours: false, triangles }])
}

fn step_meta(path: &Path) -> Result<(Vec<String>, Vec<[f64; 3]>), String> {
    let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    let text = String::from_utf8_lossy(&inflate_gzip(&bytes)?).into_owned();
    let root = format!("{} 1", path.file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default());
    let mut names: Vec<String> = step_products(&text).into_iter().map(|name| if name == root { "<output> 1".to_string() } else { name }).collect();
    names.sort();
    Ok((names, step_colours(&text)))
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack.get(from..)?.windows(needle.len()).position(|window| window == needle).map(|at| at + from)
}

fn u3d_in_pdf(pdf: &[u8]) -> Result<Vec<u8>, String> {
    let object = find_bytes(pdf, b"/Subtype /U3D", 0).ok_or("the PDF has no U3D object")?;
    let start = find_bytes(pdf, b"stream\n", object).ok_or("the U3D object has no stream")? + 7;
    let end = find_bytes(pdf, b"\nendstream", start).ok_or("the U3D stream does not end")?;
    miniz_oxide::inflate::decompress_to_vec_zlib(&pdf[start..end]).map_err(|error| format!("the U3D stream does not inflate: {error:?}"))
}

fn read_u3d_pieces(bytes: &[u8]) -> Result<Vec<Piece>, String> {
    let mut pieces: Vec<Piece> = Vec::new();
    for mesh in crate::u3d_read::read_u3d(bytes)? {
        let colour = Some(mesh.diffuse.map(f64::from));
        let triangles = mesh.triangles.into_iter();
        match pieces.iter_mut().find(|piece| piece.name == mesh.group) {
            Some(piece) => {
                piece.mixed_colours |= piece.colour != colour;
                piece.triangles.extend(triangles);
            }
            None => pieces.push(Piece { name: mesh.group, colour, mixed_colours: false, triangles: triangles.collect() }),
        }
    }
    Ok(pieces)
}

fn read_pieces(format: &str, path: &Path) -> Result<Vec<Piece>, String> {
    let bytes = fs::read(path).map_err(|error| format!("{}: {error}", path.display()))?;
    match format {
        "glb" => read_glb(&bytes),
        "stl" => read_stl(&bytes),
        "ply" => read_ply(&bytes),
        "step" | "stpz" => read_step(&bytes, &path.with_extension("scratch.step")),
        "u3d" => read_u3d_pieces(&bytes),
        "3dpdf" => read_u3d_pieces(&u3d_in_pdf(&bytes)?),
        other => Err(format!("{other} has no reader in the gate yet")),
    }
}

fn relative(a: f64, b: f64) -> f64 {
    (a - b).abs() / a.abs().max(b.abs()).max(1e-9)
}

fn compare_stats(label: &str, expected: &Stats, actual: &Stats, differences: &mut Vec<String>, component: bool) {
    let (bbox_tolerance, relative_tolerance) = if component { (COMPONENT_BBOX_TOLERANCE_MM, COMPONENT_RELATIVE_TOLERANCE) } else { (BBOX_TOLERANCE_MM, RELATIVE_TOLERANCE) };
    for axis in 0..3 {
        for (what, a, b) in [("min", expected.min[axis], actual.min[axis]), ("max", expected.max[axis], actual.max[axis])] {
            if (a - b).abs() > bbox_tolerance {
                differences.push(format!("{label}: bbox {what} {} is {a:.4} in KiCad and {b:.4} in Kelvin", ["x", "y", "z"][axis]));
            }
        }
    }
    if relative(expected.area, actual.area) > relative_tolerance && (expected.area - actual.area).abs() > SMALL_AREA_MM2 {
        differences.push(format!("{label}: area {:.3} in KiCad and {:.3} in Kelvin", expected.area, actual.area));
    }
    if relative(expected.volume, actual.volume) > relative_tolerance && (expected.volume - actual.volume).abs() > SMALL_VOLUME_MM3 {
        differences.push(format!("{label}: volume {:.3} in KiCad and {:.3} in Kelvin", expected.volume, actual.volume));
    }
}

fn is_board_body(name: &str) -> bool {
    ["_PCB", "_copper", "_pad", "_via", "_silkscreen", "_soldermask"].iter().any(|suffix| name.ends_with(suffix) || name.contains(&format!("{suffix}_")))
}

fn compare_pieces(format: &str, expected: &[Piece], actual: &[Piece]) -> Vec<String> {
    let mut differences = Vec::new();
    if matches!(format, "glb" | "u3d" | "3dpdf") {
        if expected.len() != actual.len() {
            differences.push(format!("{} bodies in KiCad and {} in Kelvin", expected.len(), actual.len()));
        }
        let sorted = |pieces: &[Piece]| {
            let mut pieces = pieces.to_vec();
            pieces.sort_by(|a, b| a.name.cmp(&b.name));
            pieces
        };
        for (a, b) in sorted(expected).iter().zip(sorted(actual).iter()) {
            if env::var_os("KELVIN_GATE_DEBUG").is_some() {
                let (x, y) = (stats(&a.triangles), stats(&b.triangles));
                eprintln!("{} / {}: area {:.3} vs {:.3} volume {:.3} vs {:.3} triangles {} vs {}", a.name, b.name, x.area, y.area, x.volume, y.volume, x.triangles, y.triangles);
            }
            if a.name != b.name {
                differences.push(format!("body name {:?} in KiCad and {:?} in Kelvin", a.name, b.name));
            }
            if let (Some(c), Some(d)) = (a.colour.filter(|_| !a.mixed_colours), b.colour.filter(|_| !b.mixed_colours)) {
                if (0..4).any(|i| (c[i] - d[i]).abs() > 0.01) {
                    differences.push(format!("{}: colour {c:?} in KiCad and {d:?} in Kelvin", a.name));
                }
            }
            compare_stats(&a.name, &stats(&a.triangles), &stats(&b.triangles), &mut differences, !is_board_body(&a.name));
        }
    }
    let all = |pieces: &[Piece]| pieces.iter().flat_map(|piece| piece.triangles.iter().copied()).collect::<Vec<_>>();
    compare_stats("total", &stats(&all(expected)), &stats(&all(actual)), &mut differences, expected.iter().any(|piece| !is_board_body(&piece.name)));
    differences
}

fn brep_source(format: &str, path: &Path) -> Result<String, String> {
    let text = fs::read_to_string(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if format == "xao" { crate::brep_read::brep_in_xao(&text).map(str::to_string) } else { Ok(text) }
}

fn brep_differences(format: &str, expected_path: &Path, actual_path: &Path, reference: &Path) -> Result<(Vec<String>, String), String> {
    let kicad = crate::brep_read::read_brep(&brep_source(format, expected_path)?)?;
    let kelvin = crate::brep_read::read_brep(&brep_source(format, actual_path)?)?;
    let mut differences = Vec::new();
    let with_models = reference.to_string_lossy().contains("-models");
    if !with_models && kicad.solids.len() != kelvin.solids.len() {
        differences.push(format!("{} solids and shells in KiCad and {} in Kelvin", kicad.solids.len(), kelvin.solids.len()));
    } else if !with_models && kicad.solids.iter().all(|solid| solid.area.is_some()) {
        let sorted = |solids: &[crate::brep_read::BrepSolid]| {
            let mut boxes: Vec<(Point, Point)> = solids.iter().map(|solid| (solid.min, solid.max)).collect();
            boxes.sort_by(|a, b| f64_triplet_order(&a.0, &b.0).then(f64_triplet_order(&a.1, &b.1)));
            boxes
        };
        for (index, (a, b)) in sorted(&kicad.solids).iter().zip(sorted(&kelvin.solids).iter()).enumerate() {
            for axis in 0..3 {
                if (a.0[axis] - b.0[axis]).abs() > BBOX_TOLERANCE_MM || (a.1[axis] - b.1[axis]).abs() > BBOX_TOLERANCE_MM {
                    differences.push(format!("solid {index}: bbox {} is {:.3}..{:.3} in KiCad and {:.3}..{:.3} in Kelvin", ["x", "y", "z"][axis], a.0[axis], a.1[axis], b.0[axis], b.1[axis]));
                }
            }
        }
    }
    if env::var_os("KELVIN_GATE_DEBUG").is_some() {
        for (label, brep) in [("KiCad", &kicad), ("Kelvin", &kelvin)] {
            for solid in &brep.solids {
                eprintln!("{label}: closed {} area {:?} volume {:?} {:?} {:?}", solid.closed, solid.area, solid.volume, solid.min, solid.max);
            }
        }
    }
    let pieces = read_step(&fs::read(reference).map_err(|error| format!("{}: {error}", reference.display()))?, &reference.with_extension("scratch.step"))?;
    let expected = stats(&pieces.iter().flat_map(|piece| piece.triangles.iter().copied()).collect::<Vec<_>>());
    let (mut min, mut max) = ([f64::MAX; 3], [f64::MIN; 3]);
    for solid in &kelvin.solids {
        for axis in 0..3 {
            min[axis] = min[axis].min(solid.min[axis]);
            max[axis] = max[axis].max(solid.max[axis]);
        }
    }
    let area = kelvin.solids.iter().map(|solid| solid.area.map(|area| if solid.flat { area * 2.0 } else { area })).sum::<Option<f64>>().ok_or("Kelvin's BREP has a face that is not planar")?;
    let volume = if with_models { expected.volume } else { kelvin.solids.iter().filter(|solid| solid.closed).map(|solid| solid.volume).sum::<Option<f64>>().ok_or("Kelvin's BREP has a solid without a volume")? };
    let actual = Stats { min, max, area, volume, triangles: 0 };
    compare_stats("total (KiCad STEP of the same options)", &expected, &actual, &mut differences, false);
    if format == "xao" {
        let groups = |path: &Path| fs::read_to_string(path).map(|text| crate::brep_read::xao_groups(&text)).map_err(|error| error.to_string());
        let (a, b) = (groups(expected_path)?, groups(actual_path)?);
        if a != b {
            differences.push(format!("groups {a:?} in KiCad and {b:?} in Kelvin"));
        }
    }
    let summary = format!("{} solids, KiCad STEP area {:.1} volume {:.1}, Kelvin BREP area {:.1} volume {:.1}", kelvin.solids.len(), expected.area, expected.volume, actual.area, actual.volume);
    Ok((differences, summary))
}

pub fn compare(case: &str, filter: Option<&str>) -> ExitCode {
    let Some(&(_, format, extension, options)) = FORMATS.iter().find(|(name, _, _, _)| *name == case) else {
        return ExitCode::FAILURE;
    };
    let demos = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos");
    let oracle = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join("3d-export");
    let (mut boards, mut equal, mut known, mut failed) = (0, 0, 0, Vec::new());
    let with_models = case.contains("-models");
    let board_list: &[&str] = if case.ends_with("-fixture") { &[FIXTURE_BOARD] } else if case.ends_with("-cuts") { CUTS_BOARDS } else if with_models { STEP_BOARDS } else { BOARDS };
    for relative_path in board_list.iter().filter(|b| filter.is_none_or(|f| b.contains(f))) {
        boards += 1;
        let board = demos.join(relative_path);
        let stem = board.file_stem().expect("a board has a name").to_string_lossy().into_owned();
        let work = oracle.join(&stem);
        let copy = prepare(&board, &work, if with_models { Models::Library } else { Models::None }, &demos);
        let expected_path = work.join(format!("kicad-{case}.{extension}"));
        if !stored(&expected_path) {
            let started = Instant::now();
            let mut command = crate::kicad_cli::command();
            command.args(["pcb", "export", format]).args(options).arg("-o").arg(&expected_path).arg(&copy);
            let produced = crate::oracle_run::produce(&mut command, TIMEOUT, &expected_path).map_err(|error| format!("{stem}: {error}"));
            println!("{stem}: kicad-cli {} in {:.1} s", if produced.is_ok() { "ended with exit code 0" } else { "failed" }, started.elapsed().as_secs_f64());
            if let Err(error) = produced {
                println!("  {error}");
                if is_known_failure("model3d-export", &format!("{stem} {case}")) {
                    known += 1;
                } else {
                    failed.push(stem);
                }
                continue;
            }
        }
        let actual_path = work.join(format!("kelvin-{case}.{extension}"));
        let _ = fs::remove_file(&actual_path);
        let started = Instant::now();
        let argv: Vec<String> = ["kelvin", "pcb", "export", format]
            .iter()
            .map(|s| s.to_string())
            .chain(options.iter().map(|s| s.to_string()))
            .chain(["-o".into(), actual_path.to_string_lossy().into_owned(), copy.to_string_lossy().into_owned()])
            .collect();
        let outcome = kelvin_ax::cli::execute(&argv);
        let seconds = started.elapsed().as_secs_f64();
        if matches!(format, "brep" | "xao") {
            let reference = work.join(format!("kicad-{case}-ref.step"));
            if !stored(&reference) {
                let mut command = crate::kicad_cli::command();
                command.args(["pcb", "export", "step"]).args(options).arg("-o").arg(&reference).arg(&copy);
                if let Err(error) = crate::oracle_run::produce(&mut command, TIMEOUT, &reference).map_err(|error| format!("{stem}: {error}")) {
                    println!("  {error}");
                    failed.push(stem);
                    continue;
                }
            }
            let (differences, summary) = brep_differences(format, &expected_path, &actual_path, &reference).unwrap_or_else(|error| (vec![format!("{error} (Kelvin exit {}: {}{})", outcome.code, outcome.stdout, outcome.stderr)], String::new()));
            if differences.is_empty() {
                equal += 1;
                println!("{stem}: equal ({summary}, Kelvin {seconds:.1} s)");
            } else {
                println!("{stem}: {} differences ({summary}, Kelvin {seconds:.1} s)", differences.len());
                for difference in differences.iter().take(25) {
                    println!("  {difference}");
                }
                failed.push(stem);
            }
            continue;
        }
        let (expected, actual) = (read_pieces(format, &expected_path), read_pieces(format, &actual_path));
        let (expected, actual) = match (expected, actual) {
            (Ok(expected), Ok(actual)) => (expected, actual),
            (Err(error), _) | (_, Err(error)) => {
                println!("{stem}: {error} (Kelvin exit {}: {}{})", outcome.code, outcome.stdout, outcome.stderr);
                failed.push(stem);
                continue;
            }
        };
        let mut differences = compare_pieces(format, &expected, &actual);
        if matches!(format, "step" | "stpz") {
            match (step_meta(&expected_path), step_meta(&actual_path)) {
                (Ok((expected_names, expected_colours)), Ok((actual_names, actual_colours))) => {
                    let mut unmatched = expected_names.clone();
                    let extra: Vec<&String> = actual_names
                        .iter()
                        .filter(|name| match unmatched.iter().position(|candidate| candidate == *name) {
                            Some(at) => {
                                unmatched.remove(at);
                                false
                            }
                            None => true,
                        })
                        .collect();
                    unmatched.retain(|name| !case.contains("-models") || name == "<output> 1" || is_board_body(name));
                    if !extra.is_empty() || !unmatched.is_empty() {
                        differences.push(format!("product names: {unmatched:?} only in KiCad and {extra:?} only in Kelvin"));
                    }
                    let missing = |from: &[[f64; 3]], into: &[[f64; 3]]| from.iter().filter(|c| !into.iter().any(|d| (0..3).all(|i| (c[i] - d[i]).abs() < 0.01))).count();
                    if missing(&expected_colours, &actual_colours) > 0 || missing(&actual_colours, &expected_colours) > 0 {
                        differences.push(format!("colours {expected_colours:?} in KiCad and {actual_colours:?} in Kelvin"));
                    }
                }
                (Err(error), _) | (_, Err(error)) => differences.push(error),
            }
        }
        let total = stats(&expected.iter().flat_map(|piece| piece.triangles.iter().copied()).collect::<Vec<_>>());
        let ours = stats(&actual.iter().flat_map(|piece| piece.triangles.iter().copied()).collect::<Vec<_>>());
        if differences.is_empty() {
            equal += 1;
            println!("{stem}: equal ({} and {} triangles, Kelvin {seconds:.1} s)", total.triangles, ours.triangles);
        } else {
            println!("{stem}: {} differences (Kelvin {seconds:.1} s)", differences.len());
            for difference in differences.iter().take(25) {
                println!("  {difference}");
            }
            failed.push(stem);
        }
    }
    println!("model3d-compare {case}: {boards} boards, {equal} equal, {known} known kicad-cli failures, {} failed", failed.len());
    for failure in &failed {
        println!("FAIL {failure}");
    }
    if failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

