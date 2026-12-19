use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};
use std::{env, fs};

use kelvin_engine::pcb::model3d::vrml::load_vrml;
use kelvin_engine::pcb::model3d::PluginManager;

use crate::oracle_run::{produce, stored};

pub(crate) const BOARDS: &[&str] = &[
    "ecc83/ecc83-pp_v2.kicad_pcb",
    "ecc83/ecc83-pp.kicad_pcb",
    "microwave/microwave.kicad_pcb",
    "pic_programmer/pic_programmer.kicad_pcb",
    "interf_u/interf_u.kicad_pcb",
    "complex_hierarchy/complex_hierarchy.kicad_pcb",
    "stickhub/StickHub.kicad_pcb",
    "sonde xilinx/sonde xilinx.kicad_pcb",
    "royalblue54L_feather/nfc_antenna/RoyalBlue54L-NFC-Antenna/RoyalBlue54L-NFC-Antenna.kicad_pcb",
    "multichannel/multichannel_mixer.kicad_pcb",
];

pub(crate) const MODEL_BOARDS: &[&str] = &[
    "ecc83/ecc83-pp_v2.kicad_pcb",
    "ecc83/ecc83-pp.kicad_pcb",
    "kit-dev-coldfire-xilinx_5213/kit-dev-coldfire-xilinx_5213.kicad_pcb",
    "pic_programmer/pic_programmer.kicad_pcb",
    "video/video.kicad_pcb",
];

pub(crate) const STEP_BOARDS: &[&str] = &[
    "complex_hierarchy/complex_hierarchy.kicad_pcb",
    "kit-dev-coldfire-xilinx_5213/kit-dev-coldfire-xilinx_5213.kicad_pcb",
    "video/video.kicad_pcb",
];

const NODE_BOARDS: &[&str] = &["ecc83/ecc83-pp_v2.kicad_pcb"];

const NODE_MODELS: &[&str] = &["nodes/nodes.wrl", "nodes/Pico.wrl", "nested/ecc83-pp_v2.wrl", "nodes/gzip.wrz", "nodes/proto.wrl", "nodes/x3d-test.x3d"];

const NODE_FIXTURES: &[&str] = &["nodes.wrl", "nodes-inline.wrl", "gzip.wrz", "proto.wrl", "x3d-test.x3d"];

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Models {
    None,
    Project,
    Library,
    Nodes,
}

const LINKED: &[&str] = &["--units", "mm", "--models-dir", "shapes3D"];

const FORMATS: &[(&str, Models, &[&str])] = &[
    ("vrml", Models::None, &["--units", "mm"]),
    ("vrml-inline", Models::None, LINKED),
    ("vrml-models", Models::Project, &["--units", "mm"]),
    ("vrml-models-inline", Models::Project, LINKED),
    ("vrml-models-relative", Models::Project, &["--units", "mm", "--models-dir", "shapes3D", "--models-relative"]),
    ("vrml-library", Models::Library, &["--units", "mm"]),
    ("vrml-nodes", Models::Nodes, &["--units", "mm"]),
    ("vrml-nodes-inline", Models::Nodes, LINKED),
    ("vrml-nodes-filtered", Models::Nodes, &["--units", "mm", "--no-dnp", "--no-unspecified"]),
    ("vrml-memory", Models::None, &["--units", "mm"]),
    ("vrml-inline-memory", Models::None, LINKED),
    ("vrml-models-memory", Models::Project, &["--units", "mm"]),
    ("vrml-models-relative-memory", Models::Project, &["--units", "mm", "--models-dir", "shapes3D", "--models-relative"]),
    ("vrml-nodes-filtered-memory", Models::Nodes, &["--units", "mm", "--no-dnp", "--no-unspecified"]),
];

fn memory_query(options: &[&str], path: &Path) -> serde_json::Value {
    let value_of = |flag: &str| options.iter().position(|option| *option == flag).and_then(|at| options.get(at + 1)).copied();
    serde_json::json!({
        "units": value_of("--units").unwrap_or("m"),
        "models_dir": value_of("--models-dir").unwrap_or(""),
        "relative_paths": options.contains(&"--models-relative"),
        "include_dnp": !options.contains(&"--no-dnp"),
        "include_unspecified": !options.contains(&"--no-unspecified"),
        "path": path.to_string_lossy(),
    })
}

pub(crate) const TIMEOUT: Duration = Duration::from_secs(600);

fn project_vrml_model(block: &str) -> Option<&str> {
    let name = block.strip_prefix("(model \"${KIPRJMOD}/")?.split('"').next()?;
    let lower = name.to_lowercase();
    (lower.ends_with(".wrl") || lower.ends_with(".wrz")).then_some(name)
}

fn strip_models(text: &str, keep: impl Fn(&str) -> bool) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut copied = 0;
    let mut search = 0;
    while let Some(found) = text[search..].find("(model ") {
        let start = search + found;
        let line_start = text[..start].rfind('\n').map_or(0, |i| i + 1);
        let block_start = if text[line_start..start].trim().is_empty() { line_start } else { start };
        let (mut depth, mut i, mut quoted) = (0i32, start, false);
        while i < bytes.len() {
            match bytes[i] {
                b'\\' if quoted => i += 1,
                b'"' => quoted = !quoted,
                b'(' if !quoted => depth += 1,
                b')' if !quoted => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            i += 1;
        }
        let mut end = i + 1;
        if keep(&text[start..]) {
            search = end;
            continue;
        }
        if block_start == line_start {
            if let Some(newline) = text[end..].find('\n').filter(|&n| text[end..end + n].trim().is_empty()) {
                end += newline + 1;
            }
        }
        out.push_str(&text[copied..block_start]);
        copied = end;
        search = end;
    }
    out.push_str(&text[copied..]);
    out
}

fn rename_models(text: &str, names: &[&str]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    for n in 0.. {
        let Some(at) = rest.find("(model \"") else { break };
        let name_start = at + "(model \"".len();
        let name_end = name_start + rest[name_start..].find('"').expect("a model name ends");
        out.push_str(&rest[..name_start]);
        out.push_str("${KIPRJMOD}/");
        out.push_str(names[n % names.len()]);
        rest = &rest[name_end..];
    }
    out.push_str(rest);
    out
}

fn mark_footprints(text: &str) -> String {
    const ATTR: &str = "(attr through_hole)";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    for n in 0.. {
        let Some(at) = rest.find(ATTR) else { break };
        out.push_str(&rest[..at]);
        out.push_str(match n {
            1 => "(attr through_hole dnp)",
            2 => "(attr exclude_from_bom)",
            _ => ATTR,
        });
        rest = &rest[at + ATTR.len()..];
    }
    out.push_str(rest);
    out
}

fn prepare_node_models(board: &Path, work: &Path, demos: &Path) {
    let fixtures = Path::new(env!("CARGO_MANIFEST_DIR")).join("fixtures/model3d");
    fs::create_dir_all(work.join("nodes")).expect("create the model directory");
    for name in NODE_FIXTURES {
        fs::copy(fixtures.join(name), work.join("nodes").join(name)).expect("copy a fixture model");
    }
    fs::copy(demos.join("tiny_tapeout/tinytapeout-kicad-libs/symbols/Pico.wrl"), work.join("nodes/Pico.wrl")).expect("copy Pico.wrl");
    let nested = work.join("nested");
    let copy = prepare(board, &nested, Models::Project, demos);
    let mut command = crate::kicad_cli::command();
    command.args(["pcb", "export", "vrml", "--units", "mm", "--models-dir", "shapes3D", "--models-relative", "-o"]);
    command.arg(nested.join("ecc83-pp_v2.wrl")).arg(&copy);
    produce(&mut command, TIMEOUT, &nested.join("ecc83-pp_v2.wrl")).expect("kicad-cli writes the nested model");
}

pub(crate) fn prepare(board: &Path, work: &Path, models: Models, demos: &Path) -> PathBuf {
    let stem = board.file_stem().expect("a board has a name").to_string_lossy().into_owned();
    fs::create_dir_all(work).expect("create the work directory");
    let copy = work.join(board.file_name().expect("a board has a name"));
    if !copy.exists() {
        let text = fs::read_to_string(board).expect("read the board");
        let project = matches!(models, Models::Project | Models::Library);
        let board_text = match models {
            Models::Nodes => mark_footprints(&rename_models(&text, NODE_MODELS)),
            Models::Library => text.clone(),
            _ => strip_models(&text, |block| project && project_vrml_model(block).is_some()),
        };
        if models == Models::Nodes {
            prepare_node_models(board, work, demos);
        }
        fs::write(&copy, board_text).expect("write the board copy");
        for name in project_vrml_names(&text).into_iter().filter(|_| project) {
            let target = work.join(&name);
            fs::create_dir_all(target.parent().expect("a model file has a directory")).expect("create a model directory");
            fs::copy(board.with_file_name(&name), &target).expect("copy a model file");
        }
        for ext in ["kicad_pro", "kicad_prl"] {
            let source = board.with_file_name(format!("{stem}.{ext}"));
            if source.exists() {
                fs::copy(&source, work.join(format!("{stem}.{ext}"))).expect("copy a project file");
            }
        }
    }
    copy
}

fn project_vrml_names(text: &str) -> Vec<String> {
    let mut names: Vec<String> = text.match_indices("(model ").filter_map(|(at, _)| project_vrml_model(&text[at..])).map(str::to_owned).collect();
    names.sort();
    names.dedup();
    names
}

#[derive(Debug, Clone)]
enum Token {
    Word(String),
    Open(char),
    Close(char),
}

fn tokenize(text: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut word = String::new();
    let flush = |word: &mut String, tokens: &mut Vec<Token>| {
        if !word.is_empty() {
            tokens.push(Token::Word(std::mem::take(word)));
        }
    };
    let mut lines = text.lines();
    lines.next();
    for line in lines {
        let mut quoted = false;
        for c in line.chars() {
            match c {
                '"' => quoted = !quoted,
                _ if quoted => word.push(c),
                '{' | '[' => {
                    flush(&mut word, &mut tokens);
                    tokens.push(Token::Open(c));
                }
                '}' | ']' => {
                    flush(&mut word, &mut tokens);
                    tokens.push(Token::Close(c));
                }
                ',' | ' ' | '\t' => flush(&mut word, &mut tokens),
                _ => word.push(c),
            }
        }
        flush(&mut word, &mut tokens);
    }
    tokens
}

#[derive(Debug, Clone, Default)]
struct Node {
    kind: String,
    fields: Vec<(String, Value)>,
}

#[derive(Debug, Clone)]
enum Value {
    Words(Vec<String>),
    Node(usize),
    List(Vec<Value>),
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
    nodes: Vec<Node>,
    defs: HashMap<String, usize>,
}

impl Parser {
    fn word(&mut self) -> Option<String> {
        match self.tokens.get(self.at) {
            Some(Token::Word(w)) => {
                self.at += 1;
                Some(w.clone())
            }
            _ => None,
        }
    }

    fn node(&mut self) -> usize {
        let first = self.word().expect("a node starts with a word");
        if first == "USE" {
            let name = self.word().expect("USE names a node");
            return self.defs[&name];
        }
        let (name, kind) = if first == "DEF" {
            (Some(self.word().expect("DEF names a node")), self.word().expect("a node type"))
        } else {
            (None, first)
        };
        assert!(matches!(self.tokens[self.at], Token::Open('{')), "a node body");
        self.at += 1;
        let index = self.nodes.len();
        self.nodes.push(Node { kind, fields: Vec::new() });
        if let Some(name) = name {
            self.defs.insert(name, index);
        }
        while !matches!(self.tokens[self.at], Token::Close('}')) {
            let field = self.word().expect("a field name");
            let value = self.value();
            self.nodes[index].fields.push((field, value));
        }
        self.at += 1;
        index
    }

    fn starts_node(&self) -> bool {
        match (self.tokens.get(self.at), self.tokens.get(self.at + 1)) {
            (Some(Token::Word(w)), _) if w == "DEF" || w == "USE" => true,
            (Some(Token::Word(_)), Some(Token::Open('{'))) => true,
            _ => false,
        }
    }

    fn value(&mut self) -> Value {
        if matches!(self.tokens[self.at], Token::Open('[')) {
            self.at += 1;
            let mut items = Vec::new();
            let mut words = Vec::new();
            while !matches!(self.tokens[self.at], Token::Close(']')) {
                if self.starts_node() {
                    items.push(Value::Node(self.node()));
                } else {
                    words.push(self.word().expect("a list item"));
                }
            }
            self.at += 1;
            if items.is_empty() { Value::Words(words) } else { Value::List(items) }
        } else if self.starts_node() {
            Value::Node(self.node())
        } else {
            let mut words = Vec::new();
            while let Some(Token::Word(w)) = self.tokens.get(self.at) {
                if self.tokens.get(self.at + 1).is_some_and(|t| matches!(t, Token::Open('{'))) || is_field_name(w) && !words.is_empty() {
                    break;
                }
                words.push(w.clone());
                self.at += 1;
                if words.len() == 4 || !w.starts_with(|c: char| c.is_ascii_digit() || c == '-' || c == '.') {
                    break;
                }
            }
            Value::Words(words)
        }
    }
}

fn is_field_name(word: &str) -> bool {
    word.starts_with(|c: char| c.is_ascii_alphabetic()) && word != "TRUE" && word != "FALSE"
}

#[derive(Debug, Default)]
struct MaterialGeometry {
    vertices: Vec<[f64; 3]>,
    triangles: usize,
}

fn field<'a>(node: &'a Node, name: &str) -> Option<&'a Value> {
    node.fields.iter().find(|(n, _)| n == name).map(|(_, v)| v)
}

fn numbers(value: &Value) -> Vec<f64> {
    match value {
        Value::Words(words) => words.iter().map(|w| w.parse().expect("a number")).collect(),
        _ => Vec::new(),
    }
}

type Affine = [[f64; 4]; 3];

const IDENTITY: Affine = [[1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 0.0, 0.0], [0.0, 0.0, 1.0, 0.0]];

fn multiply(a: &Affine, b: &Affine) -> Affine {
    let mut m = [[0.0; 4]; 3];
    for (r, row) in m.iter_mut().enumerate() {
        for (c, value) in row.iter_mut().enumerate() {
            *value = (0..3).map(|k| a[r][k] * b[k][c]).sum::<f64>() + if c == 3 { a[r][3] } else { 0.0 };
        }
    }
    m
}

fn translation(v: &[f64]) -> Affine {
    [[1.0, 0.0, 0.0, v[0]], [0.0, 1.0, 0.0, v[1]], [0.0, 0.0, 1.0, v[2]]]
}

fn scaling(v: &[f64]) -> Affine {
    [[v[0], 0.0, 0.0, 0.0], [0.0, v[1], 0.0, 0.0], [0.0, 0.0, v[2], 0.0]]
}

fn rotation(axis_angle: &[f64]) -> Affine {
    let length = (axis_angle[0].powi(2) + axis_angle[1].powi(2) + axis_angle[2].powi(2)).sqrt();
    if length == 0.0 {
        return IDENTITY;
    }
    let (x, y, z) = (axis_angle[0] / length, axis_angle[1] / length, axis_angle[2] / length);
    let (s, c) = axis_angle[3].sin_cos();
    let t = 1.0 - c;
    [
        [t * x * x + c, t * x * y - s * z, t * x * z + s * y, 0.0],
        [t * x * y + s * z, t * y * y + c, t * y * z - s * x, 0.0],
        [t * x * z - s * y, t * y * z + s * x, t * z * z + c, 0.0],
    ]
}

fn transform_matrix(node: &Node) -> Affine {
    let get = |name: &str, default: &[f64]| field(node, name).map(numbers).filter(|v| !v.is_empty()).unwrap_or(default.to_vec());
    let center = get("center", &[0.0; 3]);
    let orientation = get("scaleOrientation", &[0.0, 0.0, 1.0, 0.0]);
    let inverse_orientation = [orientation[0], orientation[1], orientation[2], -orientation[3]];
    [
        translation(&get("translation", &[0.0; 3])),
        translation(&center),
        rotation(&get("rotation", &[0.0, 0.0, 1.0, 0.0])),
        rotation(&orientation),
        scaling(&get("scale", &[1.0; 3])),
        rotation(&inverse_orientation),
        translation(&[-center[0], -center[1], -center[2]]),
    ]
    .iter()
    .fold(IDENTITY, |m, step| multiply(&m, step))
}

fn apply(m: &Affine, p: [f64; 3]) -> [f64; 3] {
    [0, 1, 2].map(|r| m[r][0] * p[0] + m[r][1] * p[1] + m[r][2] * p[2] + m[r][3])
}

fn geometry(text: &str) -> BTreeMap<String, MaterialGeometry> {
    let mut parser = Parser { tokens: tokenize(text), at: 0, nodes: Vec::new(), defs: HashMap::new() };
    let mut roots = Vec::new();
    while parser.at < parser.tokens.len() {
        roots.push(parser.node());
    }
    let mut result: BTreeMap<String, MaterialGeometry> = BTreeMap::new();
    let mut pending: Vec<(usize, Affine)> = roots.into_iter().map(|root| (root, IDENTITY)).collect();
    while let Some((index, matrix)) = pending.pop() {
        let node = parser.nodes[index].clone();
        match node.kind.as_str() {
            "Transform" | "Group" => {
                let matrix = if node.kind == "Transform" { multiply(&matrix, &transform_matrix(&node)) } else { matrix };
                if let Some(Value::List(children)) = field(&node, "children") {
                    pending.extend(children.iter().filter_map(|c| if let Value::Node(i) = c { Some((*i, matrix)) } else { None }));
                } else if let Some(Value::Node(child)) = field(&node, "children") {
                    pending.push((*child, matrix));
                }
            }
            "Shape" => {
                let mut key = String::new();
                if let Some(Value::Node(app)) = field(&node, "appearance") {
                    if let Some(Value::Node(material)) = field(&parser.nodes[*app], "material") {
                        for (name, value) in &parser.nodes[*material].fields {
                            key.push_str(&format!("{name}={:?} ", numbers(value)));
                        }
                    }
                }
                let Some(Value::Node(face)) = field(&node, "geometry") else { continue };
                let face = &parser.nodes[*face];
                let Some(Value::Node(coord)) = field(face, "coord") else { continue };
                let points: Vec<f64> = field(&parser.nodes[*coord], "point").map(numbers).unwrap_or_default();
                let index: Vec<f64> = field(face, "coordIndex").map(numbers).unwrap_or_default();
                let entry = result.entry(key).or_default();
                for polygon in index.split(|&i| i < 0.0) {
                    if polygon.is_empty() {
                        continue;
                    }
                    entry.triangles += 1;
                    for &i in polygon {
                        let i = i as usize * 3;
                        entry.vertices.push(apply(&matrix, [points[i], points[i + 1], points[i + 2]]));
                    }
                }
            }
            _ => {}
        }
    }
    result
}

fn tolerance(a: f64, b: f64) -> f64 {
    let magnitude = a.abs().max(b.abs());
    if magnitude < 1e-8 { 1e-8 } else { 10f64.powi(magnitude.log10().floor() as i32 - 7) }
}

fn close(a: [f64; 3], b: [f64; 3]) -> bool {
    (0..3).all(|k| (a[k] - b[k]).abs() <= tolerance(a[k], b[k]) * 1.000001)
}

fn unmatched(expected: &[[f64; 3]], actual: &[[f64; 3]]) -> usize {
    const CELL: f64 = 1e-4;
    let key = |p: [f64; 3]| [(p[0] / CELL).floor() as i64, (p[1] / CELL).floor() as i64, (p[2] / CELL).floor() as i64];
    let mut buckets: HashMap<[i64; 3], Vec<[f64; 3]>> = HashMap::new();
    for &p in actual {
        buckets.entry(key(p)).or_default().push(p);
    }
    let mut missing = 0;
    for &p in expected {
        let k = key(p);
        let mut found = false;
        'search: for dx in -1..=1 {
            for dy in -1..=1 {
                for dz in -1..=1 {
                    if let Some(bucket) = buckets.get_mut(&[k[0] + dx, k[1] + dy, k[2] + dz]) {
                        if let Some(at) = bucket.iter().position(|&q| close(p, q)) {
                            bucket.swap_remove(at);
                            found = true;
                            break 'search;
                        }
                    }
                }
            }
        }
        if !found {
            missing += 1;
        }
    }
    missing
}

fn compare_vrml(expected: &str, actual: &str) -> Vec<String> {
    let (expected, actual) = (geometry(expected), geometry(actual));
    let mut differences = Vec::new();
    for key in expected.keys().chain(actual.keys().filter(|k| !expected.contains_key(*k))) {
        let (Some(e), Some(a)) = (expected.get(key), actual.get(key)) else {
            differences.push(format!("material only in {}: {key}", if expected.contains_key(key) { "kicad-cli" } else { "Kelvin" }));
            continue;
        };
        let missing = unmatched(&e.vertices, &a.vertices);
        if missing > 0 || e.vertices.len() != a.vertices.len() || e.triangles != a.triangles {
            differences.push(format!(
                "material {key}: kicad-cli {} triangles {} vertices, Kelvin {} triangles {} vertices, {missing} kicad-cli vertices unmatched",
                e.triangles,
                e.vertices.len(),
                a.triangles,
                a.vertices.len()
            ));
        }
    }
    differences
}

fn bounds(vertices: &[[f64; 3]]) -> Option<([f64; 3], [f64; 3])> {
    let first = *vertices.first()?;
    Some(vertices.iter().fold((first, first), |(low, high), v| (std::array::from_fn(|k| low[k].min(v[k])), std::array::from_fn(|k| high[k].max(v[k])))))
}

fn compare_vrml_library(expected: &str, actual: &str) -> Vec<String> {
    let (expected, actual) = (geometry(expected), geometry(actual));
    let mut differences = Vec::new();
    for key in expected.keys().chain(actual.keys().filter(|k| !expected.contains_key(*k))) {
        let (Some(e), Some(a)) = (expected.get(key), actual.get(key)) else {
            differences.push(format!("material only in {}: {key}", if expected.contains_key(key) { "kicad-cli" } else { "Kelvin" }));
            continue;
        };
        let (Some((e_low, e_high)), Some((a_low, a_high))) = (bounds(&e.vertices), bounds(&a.vertices)) else { continue };
        let off = (0..3).map(|k| (e_low[k] - a_low[k]).abs().max((e_high[k] - a_high[k]).abs())).fold(0.0, f64::max);
        if off > 1.0 {
            differences.push(format!("material {key}: the box of kicad-cli {e_low:?} {e_high:?} and of Kelvin {a_low:?} {a_high:?} differ by {off:.3} mm ({} and {} triangles)", e.triangles, a.triangles));
        }
    }
    differences
}

fn node_model_differences(work: &Path) -> Vec<String> {
    NODE_MODELS
        .iter()
        .filter(|name| {
            let loaded = if name.ends_with(".x3d") {
                PluginManager::default().load_3d_model(&work.join(name)).is_some()
            } else {
                load_vrml(&work.join(name)).is_some()
            };
            loaded == name.ends_with("proto.wrl")
        })
        .map(|name| format!("model {name}: Kelvin's loader does not give the scene that the fixture expects"))
        .collect()
}

fn file_names(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir).into_iter().flatten().flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
    names.sort();
    names
}

fn linked_file_differences(work: &Path) -> Vec<String> {
    let (expected, actual) = (work.join("shapes3D-kicad"), work.join("shapes3D"));
    let (expected_names, actual_names) = (file_names(&expected), file_names(&actual));
    if expected_names != actual_names {
        return vec![format!("model files: kicad-cli {expected_names:?}, Kelvin {actual_names:?}")];
    }
    expected_names
        .iter()
        .filter(|name| fs::read(expected.join(name)).ok() != fs::read(actual.join(name)).ok())
        .map(|name| format!("model file {name} differs"))
        .collect()
}

fn without_title(text: &str) -> String {
    text.lines().filter(|line| !line.starts_with("  title \"")).collect::<Vec<_>>().join("\n")
}

fn export_in_memory(board: &Path, options: &[&str], out: &Path) -> kelvin_ax::cli::Outcome {
    let engine = match kelvin_engine::core::Engine::open(board) {
        Ok(engine) => engine,
        Err(error) => return kelvin_ax::cli::Outcome { code: 1, stderr: error.to_string(), ..Default::default() },
    };
    match engine.query("board.export_vrml", &memory_query(options, out)) {
        Ok(result) => {
            let text = result["text"].as_str().unwrap_or_default();
            match fs::write(out, text) {
                Ok(()) => kelvin_ax::cli::Outcome::default(),
                Err(error) => kelvin_ax::cli::Outcome { code: 1, stderr: error.to_string(), ..Default::default() },
            }
        }
        Err(error) => kelvin_ax::cli::Outcome { code: 1, stderr: error.to_string(), ..Default::default() },
    }
}

pub fn compare(rest: &[&str]) -> ExitCode {
    let (format, filter) = match rest {
        [] => ("vrml", None),
        [format] => (*format, None),
        [format, filter, ..] => (*format, Some(*filter)),
    };
    if crate::model3d_export::FORMATS.iter().any(|(name, _, _, _)| *name == format) {
        return crate::model3d_export::compare(format, filter);
    }
    let Some(&(_, models, options)) = FORMATS.iter().find(|(name, _, _)| *name == format) else {
        let names: Vec<&str> = FORMATS.iter().map(|(name, _, _)| *name).collect();
        eprintln!("model3d-compare: the formats are: {}", names.join(", "));
        return ExitCode::FAILURE;
    };
    let memory = format.ends_with("-memory");
    let base_format = format.trim_end_matches("-memory");
    let linked = options.contains(&"--models-dir");
    let demos = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos");
    let (directory, board_list) = match models {
        Models::None => ("3d-model", BOARDS),
        Models::Project => ("3d-model-models", MODEL_BOARDS),
        Models::Library => ("3d-model-library", STEP_BOARDS),
        Models::Nodes => ("3d-model-nodes", NODE_BOARDS),
    };
    let oracle = PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml")).join(directory);
    let (mut boards, mut identical, mut equal, mut failed) = (0, 0, 0, Vec::new());
    for relative in board_list.iter().filter(|b| filter.is_none_or(|f| b.contains(f))) {
        boards += 1;
        let board = demos.join(relative);
        let stem = board.file_stem().expect("a board has a name").to_string_lossy().into_owned();
        let work = oracle.join(&stem);
        let copy = prepare(&board, &work, models, &demos);
        let suffix = &base_format["vrml".len()..];
        let expected_path = work.join(format!("kicad{suffix}.wrl"));
        if !stored(&expected_path) {
            let _ = fs::remove_dir_all(work.join("shapes3D"));
            let started = Instant::now();
            let mut command = crate::kicad_cli::command();
            command.args(["pcb", "export", "vrml"]).args(options).arg("-o").arg(&expected_path).arg(&copy);
            let produced = produce(&mut command, TIMEOUT, &expected_path).map_err(|error| format!("{stem}: {error}"));
            println!("{stem}: kicad-cli {} in {:.1} s", if produced.is_ok() { "ended with exit code 0" } else { "failed" }, started.elapsed().as_secs_f64());
            if let Err(error) = produced {
                failed.push(error);
                continue;
            }
            if linked {
                let _ = fs::remove_dir_all(work.join("shapes3D-kicad"));
                fs::rename(work.join("shapes3D"), work.join("shapes3D-kicad")).expect("keep kicad-cli's model directory");
            }
        }
        let actual_path = work.join(format!("kelvin{}{suffix}.wrl", if memory { "-memory" } else { "" }));
        let _ = fs::remove_file(&actual_path);
        if linked {
            let _ = fs::remove_dir_all(work.join("shapes3D"));
        }
        let started = Instant::now();
        let outcome = if memory {
            export_in_memory(&copy, options, &actual_path)
        } else {
            let argv: Vec<String> = ["kelvin", "pcb", "export", "vrml"]
                .iter()
                .chain(options)
                .chain(&["-o"])
                .map(|s| s.to_string())
                .chain([actual_path.to_string_lossy().into_owned(), copy.to_string_lossy().into_owned()])
                .collect();
            kelvin_ax::cli::execute(&argv)
        };
        let seconds = started.elapsed().as_secs_f64();
        let (Ok(expected), Ok(actual)) = (fs::read_to_string(&expected_path), fs::read_to_string(&actual_path)) else {
            failed.push(format!("{stem}: an output is missing (Kelvin exit {}: {}{})", outcome.code, outcome.stdout, outcome.stderr));
            continue;
        };
        let same_bytes = without_title(&expected) == without_title(&actual);
        if same_bytes {
            identical += 1;
        }
        let mut differences = if models == Models::Library { compare_vrml_library(&expected, &actual) } else { compare_vrml(&expected, &actual) };
        if linked {
            differences.extend(linked_file_differences(&work));
        }
        if models == Models::Nodes {
            differences.extend(node_model_differences(&work));
        }
        if differences.is_empty() {
            equal += 1;
            println!("{stem}: equal{} (Kelvin {seconds:.1} s)", if same_bytes { ", byte-identical" } else { "" });
        } else {
            println!("{stem}: {} differences (Kelvin {seconds:.1} s)", differences.len());
            for difference in differences.iter().take(8) {
                println!("  {difference}");
            }
            failed.push(stem);
        }
    }
    println!("model3d-compare {format}: {boards} boards, {equal} equal in geometry, {identical} byte-identical, {} failed", failed.len());
    for failure in &failed {
        println!("FAIL {failure}");
    }
    if failed.is_empty() { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strip_models_drops_and_keeps_model_blocks_by_their_path() {
        let cases: &[(&str, fn(&str))] = &[
            ("strips_model_blocks", |label| {
                let text = "(footprint \"A\"\n\t(pad \"1\")\n\t(model \"x (1).wrl\"\n\t\t(offset\n\t\t\t(xyz 0 0 0)\n\t\t)\n\t)\n)\n";
                assert_eq!(strip_models(text, |_| false), "(footprint \"A\"\n\t(pad \"1\")\n)\n", "{label}");
            }),
            ("keeps_project_vrml_models", |label| {
                let text = "(footprint \"A\"\n\t(model \"${KIPRJMOD}/m/a.wrl\"\n\t)\n\t(model \"${KICAD10_3DMODEL_DIR}/b.step\"\n\t)\n)\n";
                let kept = strip_models(text, |block| project_vrml_model(block).is_some());
                assert_eq!(rename_models(text, &["x.wrl"]), text.replace("${KIPRJMOD}/m/a.wrl", "${KIPRJMOD}/x.wrl").replace("${KICAD10_3DMODEL_DIR}/b.step", "${KIPRJMOD}/x.wrl"), "{label} rename");
                assert_eq!(kept, "(footprint \"A\"\n\t(model \"${KIPRJMOD}/m/a.wrl\"\n\t)\n)\n", "{label} kept");
                assert_eq!(project_vrml_names(text), ["m/a.wrl"], "{label} names");
                let marked = mark_footprints("(attr through_hole) (attr through_hole) (attr through_hole) (attr through_hole)");
                assert_eq!(marked, "(attr through_hole) (attr through_hole dnp) (attr exclude_from_bom) (attr through_hole)", "{label} marked");
            }),
        ];
        for (label, check) in cases {
            check(label);
        }
    }

    #[test]
    fn transform_matrix_rotates_about_the_centre() {
        let node = Node {
            kind: "Transform".into(),
            fields: vec![
                ("center".into(), Value::Words(vec!["1".into(), "0".into(), "0".into()])),
                ("rotation".into(), Value::Words(vec!["0".into(), "0".into(), "1".into(), std::f64::consts::FRAC_PI_2.to_string()])),
                ("translation".into(), Value::Words(vec!["0".into(), "0".into(), "5".into()])),
            ],
        };
        let p = apply(&transform_matrix(&node), [2.0, 0.0, 0.0]);
        assert!(close(p, [1.0, 1.0, 5.0]), "{p:?}");
    }
}

