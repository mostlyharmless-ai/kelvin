use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::{env, fs};

use kelvin_engine::properties;

#[derive(Debug, Default, Clone)]
pub struct Registration {
    pub class: String,
    pub name: Option<String>,
    pub base: String,
    pub file: String,
    pub display: String,
    pub getter: String,
    pub setter: String,
    pub group: String,
    pub chain: String,
}

#[derive(Debug, Default)]
pub struct Scan {
    pub registrations: Vec<Registration>,
    pub masks: BTreeSet<(String, String, String)>,
    pub avail_overrides: BTreeSet<(String, String, String)>,
    pub write_overrides: BTreeSet<(String, String, String)>,
    pub replaced: BTreeSet<(String, String)>,
    pub inherits: Vec<(String, String)>,
    pub classes: BTreeSet<String>,
    pub override_expr: BTreeMap<(u8, String, String, String), String>,
    pub enum_maps: Vec<(String, Vec<(String, String)>)>,
    pub class_files: BTreeMap<String, BTreeSet<String>>,
    pub replaced_by: Vec<(String, String, String)>,
}

fn strip_comments(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let c = bytes[i];
        if in_string {
            out.push(c as char);
            if c == b'\\' && i + 1 < bytes.len() {
                out.push(bytes[i + 1] as char);
                i += 2;
                continue;
            }
            if c == b'"' {
                in_string = false;
            }
            i += 1;
        } else if c == b'"' {
            in_string = true;
            out.push('"');
            i += 1;
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'/') {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if c == b'/' && bytes.get(i + 1) == Some(&b'*') {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                i += 1;
            }
            i += 2;
        } else {
            out.push(c as char);
            i += 1;
        }
    }
    out
}

fn balanced(text: &str, open: usize, open_ch: u8, close_ch: u8) -> Option<(&str, usize)> {
    let bytes = text.as_bytes();
    let mut depth = 0;
    let mut in_string = false;
    let mut i = open;
    while i < bytes.len() {
        let c = bytes[i];
        if in_string {
            if c == b'\\' {
                i += 1;
            } else if c == b'"' {
                in_string = false;
            }
        } else if c == b'"' {
            in_string = true;
        } else if c == open_ch {
            depth += 1;
        } else if c == close_ch {
            depth -= 1;
            if depth == 0 {
                return Some((&text[open + 1..i], i));
            }
        }
        i += 1;
    }
    None
}

fn split_top(text: &str) -> Vec<String> {
    let mut parts = Vec::new();
    let (mut depth, mut angle, mut in_string) = (0i32, 0i32, false);
    let mut start = 0;
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let c = bytes[i];
        if in_string {
            if c == b'\\' {
                i += 1;
            } else if c == b'"' {
                in_string = false;
            }
        } else {
            match c {
                b'"' => in_string = true,
                b'(' | b'[' | b'{' => depth += 1,
                b')' | b']' | b'}' => depth -= 1,
                b'<' if depth == 0 => angle += 1,
                b'>' if depth == 0 && angle > 0 => angle -= 1,
                b',' if depth == 0 && angle == 0 => {
                    parts.push(text[start..i].trim().to_string());
                    start = i + 1;
                }
                _ => {}
            }
        }
        i += 1;
    }
    parts.push(text[start..].trim().to_string());
    parts
}

fn string_literal(expr: &str) -> Option<String> {
    let first = expr.find('"')?;
    let rest = &expr[first + 1..];
    let end = rest.find('"')?;
    let head = expr[..first].trim();
    let ok = head.is_empty() || head.ends_with('(') && ["_HKI", "wxS", "wxT", "_"].iter().any(|p| head.trim_end_matches('(').trim() == *p);
    ok.then(|| rest[..end].to_string())
}

fn type_hash(expr: &str) -> String {
    let inner = expr.trim().strip_prefix("TYPE_HASH").unwrap_or(expr).trim();
    inner.trim_start_matches('(').trim_end_matches(')').trim().to_string()
}

fn group_names(text: &str) -> Vec<(usize, String, String)> {
    let mut found = Vec::new();
    let mut from = 0;
    while let Some(at) = text[from..].find("wxString") {
        let at = from + at;
        from = at + 8;
        let rest = &text[from..];
        let line_end = rest.find(';').unwrap_or(rest.len());
        let line = &rest[..line_end];
        if let Some(eq) = line.find('=') {
            let var = line[..eq].trim();
            if !var.is_empty() && var.chars().all(|c| c.is_alphanumeric() || c == '_') {
                if let Some(value) = string_literal(&line[eq + 1..]) {
                    found.push((at, var.to_string(), value));
                }
            }
        }
    }
    found
}

pub fn scan_text(raw: &str, file: &str, scan: &mut Scan) {
    let text = strip_comments(raw);
    let groups = group_names(&text);
    let mut from = 0;
    while let Some(at) = text[from..].find("new PROPERTY") {
        let at = from + at;
        from = at + 12;
        let mut cursor = from;
        if text[cursor..].starts_with("_ENUM") {
            cursor += 5;
        }
        if text.as_bytes().get(cursor) != Some(&b'<') {
            continue;
        }
        let Some((template, template_end)) = balanced(&text, cursor, b'<', b'>') else { continue };
        let targs = split_top(template);
        let after = template_end + 1;
        let Some(paren) = text[after..].find('(').map(|p| after + p) else { continue };
        let Some((args_text, args_end)) = balanced(&text, paren, b'(', b')') else { continue };
        let args = split_top(args_text);
        let mut reg = Registration {
            class: targs[0].clone(),
            base: targs.get(2).cloned().unwrap_or_else(|| targs[0].clone()),
            file: file.to_string(),
            ..Registration::default()
        };
        reg.name = args.first().and_then(|a| string_literal(a));
        if reg.name.is_none() {
            reg.name = args.first().map(|a| format!("<{a}>"));
        }
        reg.getter = args.get(2).cloned().unwrap_or_default();
        reg.setter = args.get(1).cloned().unwrap_or_default();
        reg.display = args.iter().find(|a| a.contains("PT_")).cloned().unwrap_or_default();
        let tail_end = text[args_end..].find(';').map(|p| args_end + p).unwrap_or(text.len());
        let tail = &text[args_end + 1..tail_end];
        let before = text[..at].rfind("AddProperty").filter(|p| at - p < 40);
        if before.is_some() {
            let group_arg = tail.trim_start().strip_prefix(',').map(|rest| rest.trim_start());
            if let Some(rest) = group_arg {
                let token: String = rest.chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                let resolved = groups.iter().rev().find(|(pos, var, _)| *pos < at && *var == token).map(|(_, _, v)| v.clone());
                reg.group = if token == "_HKI" || token == "wxS" || token == "wxT" { string_literal(rest).unwrap_or_default() } else { resolved.unwrap_or(token) };
            }
        }
        reg.chain = tail.split_whitespace().collect::<Vec<_>>().join(" ");
        scan.registrations.push(reg);
    }
    let mut from = 0;
    while let Some(at) = text[from..].find("ENUM_MAP<") {
        let at = from + at;
        from = at + 9;
        let Some((ty, ty_end)) = balanced(&text, at + 8, b'<', b'>') else { continue };
        if !text[ty_end + 1..].trim_start().starts_with("::Instance()") {
            continue;
        }
        let stmt_end = text[ty_end..].find(';').map(|p| ty_end + p).unwrap_or(text.len());
        let stmt = &text[ty_end..stmt_end];
        let mut entries = Vec::new();
        let mut pos = 0;
        while let Some(m) = stmt[pos..].find(".Map(") {
            let open = pos + m + 4;
            let Some((args_text, close)) = balanced(stmt, open, b'(', b')') else { break };
            let args = split_top(args_text);
            if args.len() == 2 {
                entries.push((args[0].clone(), string_literal(&args[1]).unwrap_or_else(|| args[1].clone())));
            }
            pos = close;
        }
        if !entries.is_empty() {
            scan.enum_maps.push((ty.trim().to_string(), entries));
        }
    }
    for (needle, which) in [("Mask(", 0), ("OverrideAvailability(", 1), ("OverrideWriteability(", 2), ("ReplaceProperty(", 3), ("InheritsAfter(", 4), ("REGISTER_TYPE(", 5)] {
        let mut from = 0;
        while let Some(at) = text[from..].find(needle) {
            let at = from + at;
            from = at + needle.len();
            if at > 0 && (text.as_bytes()[at - 1].is_ascii_alphanumeric() || text.as_bytes()[at - 1] == b'_') && which != 5 {
                if text[..at].ends_with("SetIsHiddenFromRulesEditor") {
                    continue;
                }
            }
            let Some((args_text, _)) = balanced(&text, at + needle.len() - 1, b'(', b')') else { continue };
            let args = split_top(args_text);
            match which {
                0 | 1 | 2 if args.len() >= 3 && args[0].starts_with("TYPE_HASH") => {
                    let key = (type_hash(&args[0]), type_hash(&args[1]), string_literal(&args[2]).unwrap_or_else(|| args[2].clone()));
                    if which != 0 {
                        let expr = args.get(3).cloned().unwrap_or_default();
                        scan.override_expr.insert((which as u8, key.0.clone(), key.1.clone(), key.2.clone()), format!("{file}\u{1}{expr}"));
                    }
                    match which {
                        0 => scan.masks.insert(key),
                        1 => scan.avail_overrides.insert(key),
                        _ => scan.write_overrides.insert(key),
                    };
                }
                3 if args.len() >= 2 && args[0].starts_with("TYPE_HASH") => {
                    let base = type_hash(&args[0]);
                    let name = string_literal(&args[1]).unwrap_or_else(|| args[1].clone());
                    let new_expr = args.get(2).cloned().unwrap_or_default();
                    let owner_text = if new_expr.contains("new PROPERTY") {
                        Some(new_expr.clone())
                    } else {
                        let decl = format!("{} = new PROPERTY", new_expr.trim());
                        text[..at].rfind(&decl).map(|p| text[p..].chars().take(80).collect::<String>())
                    };
                    if let Some(owner_text) = owner_text {
                        if let Some(lt) = owner_text.find('<') {
                            let owner: String = owner_text[lt + 1..].chars().take_while(|c| c.is_alphanumeric() || *c == '_').collect();
                            scan.replaced_by.push((owner, base.clone(), name.clone()));
                        }
                    }
                    scan.replaced.insert((base, name));
                }
                4 if args.len() == 2 && args[0].starts_with("TYPE_HASH") => {
                    scan.inherits.push((type_hash(&args[0]), type_hash(&args[1])));
                }
                5 if args.len() == 1 => {
                    scan.classes.insert(args[0].clone());
                }
                _ => {}
            }
        }
    }
}

fn source_files(root: &Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    for dir in ["pcbnew", "eeschema", "common", "libs"] {
        let mut pending = vec![root.join(dir)];
        while let Some(path) = pending.pop() {
            let Ok(entries) = fs::read_dir(&path) else { continue };
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir() {
                    pending.push(p);
                } else if p.extension().and_then(|e| e.to_str()) == Some("cpp") {
                    files.push(p);
                }
            }
        }
    }
    files.sort();
    files
}

pub fn scan_source() -> Scan {
    let root = PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad");
    let mut scan = Scan::default();
    for path in source_files(&root) {
        let Ok(raw) = fs::read(&path) else { continue };
        let raw = String::from_utf8_lossy(&raw);
        if !raw.contains("PROPERTY_MANAGER") || !raw.contains("new PROPERTY") && !raw.contains("Mask(") {
            continue;
        }
        let rel = path.strip_prefix(&root).unwrap_or(&path).to_string_lossy().replace('\\', "/");
        if rel.contains("property_mgr") || rel.contains("properties_panel") || rel.contains("/properties/") {
            continue;
        }
        let before = (scan.registrations.len(), scan.classes.clone(), scan.inherits.len());
        scan_text(&raw, &rel, &mut scan);
        let mut names: Vec<String> = scan.registrations[before.0..].iter().map(|r| r.class.clone()).collect();
        names.extend(scan.classes.difference(&before.1).cloned());
        for (a, _) in &scan.inherits[before.2..] {
            names.push(a.clone());
        }
        for name in names {
            scan.class_files.entry(name).or_default().insert(rel.clone());
        }
    }
    scan
}

pub fn dump() -> ExitCode {
    let scan = scan_source();
    for reg in &scan.registrations {
        println!(
            "{}|{}|{}|{}|{}|{}|{}|{}|{}",
            reg.file,
            reg.class,
            reg.name.as_deref().unwrap_or("?"),
            reg.base,
            reg.group,
            reg.display,
            reg.getter,
            reg.setter,
            reg.chain
        );
    }
    for (kind, set) in [("mask", &scan.masks), ("avail", &scan.avail_overrides), ("write", &scan.write_overrides)] {
        for (a, b, n) in set {
            println!("@{kind}|{a}|{b}|{n}");
        }
    }
    for (b, n) in &scan.replaced {
        println!("@replace|{b}|{n}");
    }
    for (a, b) in &scan.inherits {
        println!("@inherits|{a}|{b}");
    }
    ExitCode::SUCCESS
}

pub fn check() -> ExitCode {
    let scan = scan_source();
    let mut cxx: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut unresolved = Vec::new();
    for reg in &scan.registrations {
        match &reg.name {
            Some(name) if !name.starts_with('<') => {
                cxx.entry(reg.class.clone()).or_default().insert(name.clone());
            }
            Some(name) => unresolved.push(format!("{} {} ({name})", reg.file, reg.class)),
            None => {}
        }
    }
    let mut rust: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for class in properties::all_classes() {
        for prop in class.props {
            rust.entry(class.name.to_string()).or_default().insert(prop.name.to_string());
        }
    }
    let (mut missing, mut extra, mut total_cxx, mut total_rust) = (0, 0, 0, 0);
    let classes: BTreeSet<&String> = cxx.keys().chain(rust.keys()).collect();
    println!("{:<28} {:>6} {:>6}", "class", "KiCad", "Kelvin");
    for class in classes {
        let empty = BTreeSet::new();
        let (c, r) = (cxx.get(class).unwrap_or(&empty), rust.get(class).unwrap_or(&empty));
        total_cxx += c.len();
        total_rust += r.len();
        println!("{class:<28} {:>6} {:>6}", c.len(), r.len());
        for name in c.difference(r) {
            missing += 1;
            println!("    missing in Kelvin: {name}");
        }
        for name in r.difference(c) {
            extra += 1;
            println!("    extra in Kelvin:   {name}");
        }
    }
    println!("properties: KiCad {total_cxx}, Kelvin {total_rust}; parity doc has 366");
    println!("unresolved names in source: {}", unresolved.len());
    for line in &unresolved {
        println!("    {line}");
    }
    let rust_masks: BTreeSet<(String, String, String)> = properties::all_classes()
        .iter()
        .flat_map(|c| c.masked.iter().map(move |(b, n)| (c.name.to_string(), b.to_string(), n.to_string())))
        .collect();
    let rust_avail: BTreeSet<(String, String, String)> = properties::all_classes()
        .iter()
        .flat_map(|c| c.avail_overrides.iter().map(move |(b, n, _)| (c.name.to_string(), b.to_string(), n.to_string())))
        .collect();
    let rust_write: BTreeSet<(String, String, String)> = properties::all_classes()
        .iter()
        .flat_map(|c| c.write_overrides.iter().map(move |(b, n, _)| (c.name.to_string(), b.to_string(), n.to_string())))
        .collect();
    let rust_replaced: BTreeSet<(String, String)> = properties::all_classes()
        .iter()
        .flat_map(|c| c.replaced.iter().map(|(b, n)| (b.to_string(), n.to_string())))
        .collect();
    let rust_inherits: BTreeSet<(String, String)> = properties::all_classes()
        .iter()
        .flat_map(|c| c.bases.iter().map(move |b| (c.name.to_string(), b.to_string())))
        .collect();
    let mut rules = 0;
    for (label, cxx_set, rust_set) in [
        ("Mask", &scan.masks, &rust_masks),
        ("OverrideAvailability", &scan.avail_overrides, &rust_avail),
        ("OverrideWriteability", &scan.write_overrides, &rust_write),
    ] {
        for key in cxx_set.difference(rust_set) {
            rules += 1;
            println!("{label} missing in Kelvin: {key:?}");
        }
        for key in rust_set.difference(cxx_set) {
            rules += 1;
            println!("{label} extra in Kelvin: {key:?}");
        }
    }
    for key in scan.replaced.difference(&rust_replaced) {
        rules += 1;
        println!("ReplaceProperty missing in Kelvin: {key:?}");
    }
    for key in rust_replaced.difference(&scan.replaced) {
        rules += 1;
        println!("ReplaceProperty extra in Kelvin: {key:?}");
    }
    let cxx_inherits: BTreeSet<(String, String)> = scan.inherits.iter().cloned().collect();
    for key in cxx_inherits.difference(&rust_inherits) {
        rules += 1;
        println!("InheritsAfter missing in Kelvin: {key:?}");
    }
    for key in rust_inherits.difference(&cxx_inherits) {
        rules += 1;
        println!("InheritsAfter extra in Kelvin: {key:?}");
    }
    let incomplete = properties::incomplete();
    for (class, name, note) in &incomplete {
        println!("incomplete {class}.{name}: {note}");
    }
    println!(
        "properties missing: {missing}, extra: {extra}; Mask/Override/Replace/Inherits differences: {rules}; incomplete getters or setters: {}",
        incomplete.len()
    );
    if missing + extra + rules == 0 { ExitCode::SUCCESS } else { ExitCode::FAILURE }
}
