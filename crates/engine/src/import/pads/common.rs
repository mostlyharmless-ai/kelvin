// Port of KiCad 10.0.8 common/io/pads/pads_common.cpp.

use super::stream::{stod, stoi};
use crate::import::cadstar::archive::decode_windows_1252;
use crate::pcb::shape::LineStyle;

pub fn generate_deterministic_uuid(identifier: &str) -> String {
    const FNV_PRIME: u64 = 0x0000_0100_0000_01B3;
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    let hash = |salt: &str| {
        let mut value = FNV_OFFSET;
        for byte in format!("{salt}{identifier}").bytes() {
            value ^= byte as u64;
            value = value.wrapping_mul(FNV_PRIME);
        }
        value
    };
    let hash1 = hash("PADS1:");
    let hash2 = hash("PADS2:");
    let version = ((hash1 & 0xFFFF) & 0x0FFF) | 0x4000;
    let variant = ((hash2 >> 48) & 0x3FFF) | 0x8000;
    format!("{:08x}-{:04x}-{:04x}-{:04x}-{:012x}", hash1 >> 32, (hash1 >> 16) & 0xFFFF, version, variant, hash2 & 0xFFFF_FFFF_FFFF)
}

pub fn parse_int(text: &str, default: i32) -> i32 {
    stoi(text).map_or(default, |(value, _)| value)
}

pub fn parse_double(text: &str, default: f64) -> f64 {
    stod(text).map_or(default, |(value, _)| value)
}

pub fn convert_inverted_net_name(net_name: &str) -> String {
    match net_name.strip_prefix('/') {
        Some(rest) if !net_name.is_empty() => format!("~{{{rest}}}"),
        _ => net_name.to_string(),
    }
}

pub fn convert_text(text: &str) -> String {
    let bytes: Vec<u8> = text.chars().map(|c| c as u32 as u8).collect();
    match std::str::from_utf8(&bytes) {
        Ok(decoded) => decoded.to_string(),
        Err(_) => decode_windows_1252(&bytes),
    }
}

pub fn bytes_to_text(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| *byte as char).collect()
}

pub fn pads_line_style_to_kicad(pads_style: i32) -> LineStyle {
    match (pads_style & 0xFF) as u8 as i8 {
        0 => LineStyle::Dash,
        1 | -1 => LineStyle::Solid,
        -2 => LineStyle::Dash,
        -3 => LineStyle::Dot,
        -4 => LineStyle::DashDot,
        -5 => LineStyle::DashDotDot,
        _ => LineStyle::Solid,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PadsFileKind {
    Unknown,
    PcbAscii,
    SchematicAscii,
}

pub fn detect_pads_file_type(path: &std::path::Path) -> PadsFileKind {
    use std::io::{BufRead, BufReader};

    let Ok(file) = std::fs::File::open(path) else { return PadsFileKind::Unknown };
    let mut line = Vec::new();
    if BufReader::new(file).read_until(b'\n', &mut line).is_err() || line.is_empty() {
        return PadsFileKind::Unknown;
    }
    let starts = |prefixes: &[&str]| prefixes.iter().any(|prefix| line.starts_with(prefix.as_bytes()));
    if starts(&["*PADS-POWERPCB", "!PADS-POWERPCB", "*PADS2000", "!PADS2000"]) {
        PadsFileKind::PcbAscii
    } else if starts(&["*PADS-POWERLOGIC", "!PADS-POWERLOGIC", "*PADS-LOGIC", "!PADS-LOGIC"]) {
        PadsFileKind::SchematicAscii
    } else {
        PadsFileKind::Unknown
    }
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct RelatedFiles {
    pub pcb_file: Option<std::path::PathBuf>,
    pub schematic_file: Option<std::path::PathBuf>,
}

pub fn find_related_pads_files(source: &std::path::Path) -> RelatedFiles {
    let mut result = RelatedFiles::default();
    if !source.is_file() {
        return result;
    }
    let source_type = detect_pads_file_type(source);
    match source_type {
        PadsFileKind::Unknown => return result,
        PadsFileKind::PcbAscii => result.pcb_file = Some(source.to_path_buf()),
        PadsFileKind::SchematicAscii => result.schematic_file = Some(source.to_path_buf()),
    }
    let directory = source.parent().unwrap_or(std::path::Path::new(""));
    let Ok(entries) = std::fs::read_dir(directory) else { return result };
    let mut candidates: Vec<std::path::PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    candidates.sort();
    let source_base = source.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
    for candidate in candidates {
        if candidate == source {
            continue;
        }
        let extension = candidate.extension().map(|ext| ext.to_string_lossy().to_lowercase()).unwrap_or_default();
        if !["asc", "txt"].contains(&extension.as_str()) {
            continue;
        }
        let matching_base = candidate.file_stem().is_some_and(|name| name.to_string_lossy() == source_base);
        let candidate_type = detect_pads_file_type(&candidate);
        let slot = match (source_type, candidate_type) {
            (PadsFileKind::PcbAscii, PadsFileKind::SchematicAscii) => &mut result.schematic_file,
            (PadsFileKind::SchematicAscii, PadsFileKind::PcbAscii) => &mut result.pcb_file,
            _ => continue,
        };
        if matching_base || slot.is_none() {
            *slot = Some(candidate);
        }
    }
    result
}

#[cfg(test)]
mod related_files_tests {
    use super::*;

    #[test]
    fn related_pads_files_prefer_the_matching_base_name() {
        let dir = std::path::PathBuf::from(std::env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml"))
            .join(format!("related_pads_files_prefer_the_matching_base_name-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create the test folder");
        let write = |name: &str, header: &str| std::fs::write(dir.join(name), format!("{header}\nbody\n")).expect("write a file");
        write("a_other.txt", "*PADS-POWERLOGIC-V9.0*");
        write("board.asc", "!PADS-POWERPCB-V9.0-MILS!");
        write("board.txt", "*PADS-LOGIC-V9.0*");
        write("notes.txt", "plain text");
        let related = find_related_pads_files(&dir.join("board.asc"));
        assert_eq!(related.pcb_file, Some(dir.join("board.asc")));
        assert_eq!(related.schematic_file, Some(dir.join("board.txt")));
        let from_schematic = find_related_pads_files(&dir.join("board.txt"));
        assert_eq!(from_schematic.pcb_file, Some(dir.join("board.asc")));
        assert_eq!(find_related_pads_files(&dir.join("notes.txt")), RelatedFiles::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
