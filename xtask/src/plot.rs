use std::collections::BTreeMap;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use crate::fs_util::{data_dir, kicad_ref, oracle_dir};

fn plot_oracle() -> PathBuf {
    oracle_dir("plot")
}

fn plot_out() -> PathBuf {
    data_dir("plot-out")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Class {
    Equal,
    Pixels,
    Streams,
    Outline,
    Order,
    Style,
    Different,
    Missing,
    Extra,
}

fn normalise(text: &str, format: &str) -> String {
    text.split('\n')
        .filter(|line| match format {
            "svg" => !line.starts_with("<title>SVG Image created as "),
            "ps" => !line.starts_with("%%CreationDate: "),
            _ => true,
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack.get(from..)?.windows(needle.len()).position(|window| window == needle).map(|at| at + from)
}

pub(crate) fn pdf_text(bytes: &[u8]) -> String {
    let mut out = String::new();
    let mut at = 0;
    while let Some(start) = find_bytes(bytes, b" 0 obj\n", at) {
        let number_start = bytes[..start].iter().rposition(|b| !b.is_ascii_digit()).map_or(0, |p| p + 1);
        let number = String::from_utf8_lossy(&bytes[number_start..start]);
        let body_start = start + b" 0 obj\n".len();
        let Some(end) = find_bytes(bytes, b"endobj\n", body_start) else { break };
        let body = &bytes[body_start..end];
        at = end + b"endobj\n".len();
        out.push_str(&format!("obj {number}\n"));
        if let Some(stream_at) = find_bytes(body, b"stream\n", 0)
            && let Some(stream_end) = body.windows(b"endstream".len()).rposition(|window| window == b"endstream")
        {
            out.push_str(&String::from_utf8_lossy(&body[..stream_at]).replace("\r", ""));
            let raw = &body[stream_at + b"stream\n".len()..stream_end];
            match miniz_oxide::inflate::decompress_to_vec_zlib(raw) {
                Ok(data) => out.push_str(&String::from_utf8_lossy(&data)),
                Err(_) => out.push_str(&format!("<{} undecodable bytes>", raw.len())),
            }
            out.push_str("\nendstream\n");
        } else if body.iter().all(|b| b.is_ascii_digit() || b.is_ascii_whitespace()) && !body.is_empty() {
            out.push_str("<length>\n");
        } else {
            for line in String::from_utf8_lossy(body).lines() {
                if line.starts_with("/CreationDate ") {
                    out.push_str("/CreationDate <date>\n");
                } else {
                    out.push_str(line);
                    out.push('\n');
                }
            }
        }
    }
    out
}

fn pdf_streams(bytes: &[u8]) -> Vec<Vec<u8>> {
    let mut streams = Vec::new();
    let mut at = 0;
    while let Some(start) = find_bytes(bytes, b">>\nstream\n", at) {
        let data_start = start + b">>\nstream\n".len();
        let Some(end) = find_bytes(bytes, b"\nendstream\n", data_start) else { break };
        streams.push(miniz_oxide::inflate::decompress_to_vec_zlib(&bytes[data_start..end]).unwrap_or_default());
        at = end;
    }
    streams
}

fn lines_with_state<'a>(lines: impl Iterator<Item = &'a str>, slot: impl Fn(&str) -> Option<usize>) -> Vec<(String, String)> {
    let mut state = [""; 4];
    let mut elements = Vec::new();
    for line in lines {
        match slot(line) {
            Some(index) => state[index] = line,
            None => elements.push((state.join("|"), line.to_string())),
        }
    }
    elements
}

fn pdf_elements(text: &str) -> Vec<(String, String)> {
    lines_with_state(text.lines().filter(|line| !line.starts_with("obj ")), |line| {
        [" rg", " RG", " w", " d"].iter().position(|operator| line.ends_with(operator))
    })
}

fn svg_image_pixels(text: &str) -> String {
    const MARKER: &str = "data:image/png;base64,";
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find(MARKER) {
        let start = at + MARKER.len();
        let Some(len) = rest[start..].find('"') else { break };
        out.push_str(&rest[..start]);
        let mut data: String = rest[start..start + len].chars().filter(|c| !c.is_whitespace()).collect();
        while data.len() % 4 != 0 {
            data.push('=');
        }
        let image = kelvin_engine::sch::items::base64_decode(&data).and_then(|bytes| kelvin_engine::plot::png::decode(&bytes).ok());
        match image {
            Some(image) => {
                let mut hasher = DefaultHasher::new();
                image.rgba.hash(&mut hasher);
                out.push_str(&format!("pixels {}x{} {:016x}", image.width, image.height, hasher.finish()));
            }
            None => out.push_str(&data),
        }
        rest = &rest[start + len..];
    }
    out.push_str(rest);
    out
}

pub fn svg_element_list(text: &str) -> Vec<(String, String)> {
    let mut elements = Vec::new();
    let mut groups: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(start) = rest.find('<') {
        let Some(len) = rest[start..].find('>') else { break };
        let tag = rest[start..start + len + 1].split_whitespace().collect::<Vec<_>>().join(" ");
        rest = &rest[start + len + 1..];
        let style = || groups.iter().rev().find(|group| group.contains("style=")).cloned().unwrap_or_default();
        if tag.starts_with("<g") {
            groups.push(tag);
        } else if tag == "</g>" {
            groups.pop();
        } else if tag.starts_with("<text") || tag.starts_with("<desc") {
            let end = rest.find('<').unwrap_or(rest.len());
            elements.push((style(), format!("{tag}{}", &rest[..end])));
        } else if !["</", "<?", "<!", "<svg", "<title"].iter().any(|prefix| tag.starts_with(prefix)) {
            elements.push((style(), tag));
        }
    }
    elements
}

fn ps_elements(text: &str) -> Vec<(String, String)> {
    lines_with_state(text.lines(), |line| {
        if line.ends_with(" setrgbcolor") {
            Some(0)
        } else if line.ends_with(" setlinewidth") {
            Some(1)
        } else if line.ends_with(" setdash") || line == "solidline" {
            Some(2)
        } else {
            None
        }
    })
}

fn dxf_elements(text: &str) -> Vec<(String, String)> {
    let lines: Vec<&str> = text.lines().collect();
    let mut elements = Vec::new();
    let mut current = String::new();
    for pair in lines.chunks(2) {
        let (code, value) = (pair[0].trim(), pair.get(1).copied().unwrap_or(""));
        if code == "0" && !current.is_empty() {
            elements.push((String::new(), std::mem::take(&mut current)));
        }
        if code != "5" && code != "330" {
            current.push_str(&format!("{code}={value};"));
        }
    }
    elements.push((String::new(), current));
    elements
}

fn elements(text: &str, format: &str) -> Option<Vec<(String, String)>> {
    match format {
        "svg" => Some(svg_element_list(text)),
        "ps" => Some(ps_elements(text)),
        "dxf" => Some(dxf_elements(text)),
        "pdf" => Some(pdf_elements(text)),
        _ => None,
    }
}

fn sorted_elements(elements: &[(String, String)], styled: bool) -> Vec<String> {
    let mut list: Vec<String> =
        elements.iter().map(|(state, shape)| if styled { format!("{state}|{shape}") } else { shape.clone() }).collect();
    list.sort();
    list
}

fn numeric_difference(a: &str, b: &str) -> Option<f64> {
    let split = |text: &str| -> (String, Vec<f64>) {
        let mut skeleton = String::new();
        let mut numbers = Vec::new();
        let mut current = String::new();
        for c in text.chars().chain(std::iter::once(' ')) {
            if c.is_ascii_digit() || c == '.' || (c == '-' && current.is_empty()) {
                current.push(c);
            } else {
                if !current.is_empty() {
                    match current.parse::<f64>() {
                        Ok(value) => {
                            numbers.push(value);
                            skeleton.push('#');
                        }
                        Err(_) => skeleton.push_str(&current),
                    }
                    current.clear();
                }
                skeleton.push(c);
            }
        }
        (skeleton, numbers)
    };
    let ((sa, na), (sb, nb)) = (split(a), split(b));
    (sa == sb).then(|| na.iter().zip(&nb).map(|(x, y)| (x - y).abs()).fold(0.0, f64::max))
}

fn multiset_difference<'a>(a: &'a [String], b: &'a [String]) -> (Vec<&'a String>, Vec<&'a String>) {
    let (mut only_a, mut only_b) = (Vec::new(), Vec::new());
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        match (a.get(i), b.get(j)) {
            (Some(x), Some(y)) if x == y => {
                i += 1;
                j += 1;
            }
            (Some(x), Some(y)) if x < y => {
                only_a.push(x);
                i += 1;
            }
            (Some(_), Some(y)) => {
                only_b.push(y);
                j += 1;
            }
            (Some(x), None) => {
                only_a.push(x);
                i += 1;
            }
            (None, Some(y)) => {
                only_b.push(y);
                j += 1;
            }
            (None, None) => break,
        }
    }
    (only_a, only_b)
}

fn first_difference(ours: &str, theirs: &str) -> String {
    for (index, (a, b)) in ours.lines().zip(theirs.lines()).enumerate() {
        if a != b {
            return format!("line {}: kicad `{}` kelvin `{}`", index + 1, b.trim(), a.trim());
        }
    }
    format!("lengths {} (kicad) and {} (kelvin) lines", theirs.lines().count(), ours.lines().count())
}

pub(crate) fn compare_file(ours: &Path, theirs: &Path, format: &str) -> (Class, String) {
    let (Ok(a), Ok(b)) = (fs::read(ours), fs::read(theirs)) else {
        return (Class::Different, "unreadable".into());
    };
    let streams_equal = format == "pdf" && pdf_streams(&a) == pdf_streams(&b);
    let (a, b) = if format == "pdf" {
        (pdf_text(&a), pdf_text(&b))
    } else {
        (normalise(&String::from_utf8_lossy(&a), format), normalise(&String::from_utf8_lossy(&b), format))
    };
    if a == b {
        return (Class::Equal, String::new());
    }
    let (a, b) = if format == "svg" { (svg_image_pixels(&a), svg_image_pixels(&b)) } else { (a, b) };
    if format == "svg" && a == b {
        return (Class::Pixels, String::new());
    }
    if streams_equal {
        return (Class::Streams, first_difference(&a, &b));
    }
    if let (Some(pairs_a), Some(pairs_b)) = (elements(&a, format), elements(&b, format)) {
        let (ea, eb) = (sorted_elements(&pairs_a, false), sorted_elements(&pairs_b, false));
        if ea == eb {
            let (sa, sb) = (sorted_elements(&pairs_a, true), sorted_elements(&pairs_b, true));
            if sa == sb {
                return (Class::Order, first_difference(&a, &b));
            }
            let (only_kicad, _) = multiset_difference(&sb, &sa);
            let example = only_kicad.first().map(|e| e.chars().take(160).collect::<String>()).unwrap_or_default();
            return (Class::Style, format!("{} elements drawn in another state; e.g. kicad `{example}`; {}", only_kicad.len(), first_difference(&a, &b)));
        }
        let (only_kicad, only_kelvin) = multiset_difference(&eb, &ea);
        if format == "svg"
            && only_kicad.len() == only_kelvin.len()
            && only_kicad.iter().chain(&only_kelvin).all(|e| e.contains("fill-rule:evenodd"))
            && let Some(max) = only_kicad.iter().zip(&only_kelvin).map(|(k, m)| numeric_difference(k, m)).collect::<Option<Vec<f64>>>()
        {
            let max = max.into_iter().fold(0.0, f64::max);
            return (Class::Outline, format!("{} outline-font glyph paths differ; largest coordinate difference {max:.4} mm", only_kicad.len()));
        }
        let example = only_kicad.first().or(only_kelvin.first()).map(|e| e.chars().take(120).collect::<String>()).unwrap_or_default();
        return (
            Class::Different,
            format!("{} elements only in kicad, {} only in kelvin; e.g. `{example}`; {}", only_kicad.len(), only_kelvin.len(), first_difference(&a, &b)),
        );
    }
    (Class::Different, first_difference(&a, &b))
}

fn files_in(dir: &Path, extension: &str) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .map(|entries| {
            entries
                .filter_map(Result::ok)
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .filter(|name| name.ends_with(&format!(".{extension}")))
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

fn variant_args(variant: &str) -> Vec<String> {
    match variant {
        "bw" => vec!["--black-and-white".into()],
        "nosheet" => vec!["--exclude-drawing-sheet".into()],
        "nobg" => vec!["--no-background-color".into()],
        "pages" => vec!["--pages".into(), "1,2".into()],
        "hopover" => vec!["--draw-hop-over".into()],
        "classic" => vec!["--theme".into(), "_builtin_classic".into()],
        _ => Vec::new(),
    }
}

pub fn compare(args: &[&str]) -> ExitCode {
    let format = args.first().copied().unwrap_or("svg");
    let variant = args.get(1).copied().unwrap_or("default");
    let filter = args.get(2).copied();
    let roots = fs::read_to_string(oracle_dir("plot_roots.txt")).unwrap_or_default();
    let mut tally: BTreeMap<Class, usize> = BTreeMap::new();
    let (mut kicad_failed, mut kelvin_failed, mut roots_run) = (0, 0, 0);
    let mut reports = Vec::new();
    for rel in roots.lines().filter(|line| !line.is_empty()) {
        if filter.is_some_and(|filter| !rel.starts_with(filter)) {
            continue;
        }
        let rel_path = Path::new(rel);
        let dir = rel_path.parent().unwrap_or(Path::new(""));
        let stem = rel_path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
        let oracle = plot_oracle().join(variant).join(format).join(dir).join(&stem);
        if !oracle.join(".done").exists() {
            continue;
        }
        roots_run += 1;
        let status = fs::read_to_string(oracle.join(".status")).unwrap_or_default();
        if status.trim() != "0" {
            kicad_failed += 1;
            reports.push(format!("KICAD FAILED {rel}: exit {}", status.trim()));
            continue;
        }
        let out: PathBuf = plot_out().join(variant).join(format).join(dir).join(&stem);
        let _ = fs::remove_dir_all(&out);
        let _ = fs::create_dir_all(&out);
        let mut argv: Vec<String> = vec!["kelvin".into(), "sch".into(), "export".into(), format.into()];
        argv.extend(variant_args(variant));
        argv.push("-o".into());
        argv.push(if format == "pdf" { out.join(format!("{stem}.pdf")) } else { out.clone() }.to_string_lossy().into_owned());
        argv.push(kicad_ref().join(rel).to_string_lossy().into_owned());
        let outcome = super::execute_in_reference(&argv).unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        if outcome.code != 0 {
            kelvin_failed += 1;
            reports.push(format!("KELVIN FAILED {rel}: exit {} {}", outcome.code, outcome.stderr.trim()));
            continue;
        }
        compare_dirs(&out, &oracle, format, rel, &mut tally, &mut reports);
    }
    report(&format!("plot-compare {format} {variant}"), roots_run, kicad_failed, kelvin_failed, &tally, &reports)
}

fn compare_dirs(out: &Path, oracle: &Path, format: &str, rel: &str, tally: &mut BTreeMap<Class, usize>, reports: &mut Vec<String>) {
    let theirs = files_in(oracle, format);
    let ours = files_in(out, format);
    for name in &theirs {
        let (class, detail) = if ours.contains(name) {
            compare_file(&out.join(name), &oracle.join(name), format)
        } else {
            (Class::Missing, String::new())
        };
        *tally.entry(class).or_default() += 1;
        if class != Class::Equal {
            reports.push(format!("{class:?} {rel} {name}: {detail}"));
        }
    }
    for name in ours.iter().filter(|name| !theirs.contains(name)) {
        *tally.entry(Class::Extra).or_default() += 1;
        reports.push(format!("Extra {rel} {name}"));
    }
}

fn report(title: &str, runs: usize, kicad_failed: usize, kelvin_failed: usize, tally: &BTreeMap<Class, usize>, reports: &[String]) -> ExitCode {
    for report in reports {
        println!("{report}");
    }
    println!("{title}: {runs} roots, {kicad_failed} KiCad failed, {kelvin_failed} Kelvin failed");
    for (class, count) in tally {
        println!("  {class:?}: {count}");
    }
    let clean = tally.keys().all(|class| *class == Class::Equal) && kelvin_failed == 0;
    if clean { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}

fn sym_variant_args(variant: &str) -> Vec<String> {
    match variant {
        "hidden" => vec!["--include-hidden-pins".into(), "--include-hidden-fields".into()],
        "bw" => vec!["--black-and-white".into()],
        "classic" => vec!["--theme".into(), "_builtin_classic".into()],
        _ => Vec::new(),
    }
}

pub fn sym_compare(args: &[&str]) -> ExitCode {
    let variant = args.first().copied().unwrap_or("default");
    let filter = args.get(1).copied();
    let libs = fs::read_to_string(oracle_dir("sym_libs.txt")).unwrap_or_default();
    let mut tally: BTreeMap<Class, usize> = BTreeMap::new();
    let (mut kicad_failed, mut kelvin_failed, mut runs) = (0, 0, 0);
    let mut reports = Vec::new();
    for rel in libs.lines().filter(|line| !line.is_empty()) {
        if filter.is_some_and(|filter| !rel.starts_with(filter)) {
            continue;
        }
        let stem = Path::new(rel).with_extension("");
        let oracle = plot_oracle().join(format!("sym-{variant}")).join(&stem);
        if !oracle.join(".done").exists() {
            continue;
        }
        runs += 1;
        let status = fs::read_to_string(oracle.join(".status")).unwrap_or_default();
        if status.trim() != "0" {
            kicad_failed += 1;
            reports.push(format!("KICAD FAILED {rel}: exit {}", status.trim()));
            continue;
        }
        let out = plot_out().join(format!("sym-{variant}")).join(&stem);
        let _ = fs::remove_dir_all(&out);
        let _ = fs::create_dir_all(&out);
        let mut argv: Vec<String> = vec!["kelvin".into(), "sym".into(), "export".into(), "svg".into()];
        argv.extend(sym_variant_args(variant));
        argv.push("-o".into());
        argv.push(out.to_string_lossy().into_owned());
        argv.push(kicad_ref().join(rel).to_string_lossy().into_owned());
        let outcome = super::execute_in_reference(&argv).unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        if outcome.code != 0 {
            kelvin_failed += 1;
            reports.push(format!("KELVIN FAILED {rel}: exit {} {}", outcome.code, outcome.stderr.trim()));
            continue;
        }
        compare_dirs(&out, &oracle, "svg", rel, &mut tally, &mut reports);
    }
    report(&format!("sym-compare {variant}"), runs, kicad_failed, kelvin_failed, &tally, &reports)
}
