// Port of KiCad 10.0.8 kicad/import_proj.cpp (IMPORT_PROJ_HELPER::AltiumProjectHandler: the [DocumentN] groups of a .PrjPcb).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::sch::hierarchy::normalize;

use super::project_variants::read_ini;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct ProjectDocuments {
    pub schematics: BTreeSet<String>,
    pub board: Option<PathBuf>,
    pub schematic_libraries: BTreeSet<String>,
    pub footprint_libraries: BTreeSet<String>,
}

const BOARD_EXTENSIONS: [&str; 4] = ["pcbdoc", "cspcbdoc", "cmpcbdoc", "swpcbdoc"];

fn absolute_document_path(path: &str, project_directory: &Path) -> PathBuf {
    let converted = PathBuf::from(path.replace('\\', "/"));
    if converted.is_absolute() { normalize(&converted) } else { normalize(&project_directory.join(converted)) }
}

pub fn altium_project_documents(project_file: &Path) -> ProjectDocuments {
    let mut documents = ProjectDocuments::default();
    let Ok(bytes) = std::fs::read(project_file) else { return documents };
    let project_directory = project_file.parent().unwrap_or(Path::new(""));
    for group in read_ini(&String::from_utf8_lossy(&bytes)) {
        let Some(number) = group.name.strip_prefix("Document") else { continue };
        if number.parse::<i64>().is_err() {
            continue;
        }
        let path = group.read("DocumentPath");
        if path.is_empty() {
            continue;
        }
        let file = absolute_document_path(path, project_directory);
        let extension = file.extension().map(|extension| extension.to_string_lossy().to_lowercase()).unwrap_or_default();
        if documents.board.is_none() && BOARD_EXTENSIONS.contains(&extension.as_str()) {
            documents.board = Some(file.clone());
        }
        let full_path = file.display().to_string();
        match extension.as_str() {
            "schdoc" => {
                documents.schematics.insert(full_path);
            }
            "pcblib" => {
                documents.footprint_libraries.insert(full_path);
            }
            "schlib" => {
                documents.schematic_libraries.insert(full_path);
            }
            _ => {}
        }
    }
    documents
}

#[cfg(test)]
mod tests {
    use super::*;

    fn corpus(relative: &str) -> PathBuf {
        PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data").join(relative)
    }

        #[test]
    fn altium_project_files() {
        let cases: &[(&str, fn())] = &[
            ("a_project_lists_its_schematics_and_its_board", || {
        let project = corpus("pcbnew/plugins/altium/eDP_adapter_dvt1_source/eDP_adapter_dvt1.PrjPcb");
        let documents = altium_project_documents(&project);
        let directory = project.parent().expect("the project has a folder");
        let expected: BTreeSet<String> = ["it6251_core.SchDoc", "power.SchDoc"].iter().map(|name| normalize(&directory.join(name)).display().to_string()).collect();
        assert_eq!(documents.schematics, expected);
        assert_eq!(documents.board, Some(normalize(&directory.join("eDP_adapter_dvt1.PcbDoc"))));
        assert!(documents.schematic_libraries.is_empty() && documents.footprint_libraries.is_empty());
    }),
            ("a_relative_document_path_with_backslashes_is_resolved_from_the_project_folder", || {
        let directory = crate::test_ref::scratch("prjpcb");
        let project = directory.join("A.PrjPcb");
        std::fs::write(&project, "[Document1]\r\nDocumentPath=sub\\..\\One.SCHDOC\r\n[Document2]\r\nDocumentPath=lib\\Parts.PcbLib\r\n[DocumentX]\r\nDocumentPath=Skip.SchDoc\r\n").expect("the project is written");
        let documents = altium_project_documents(&project);
        assert_eq!(documents.schematics, BTreeSet::from([normalize(&directory.join("One.SCHDOC")).display().to_string()]));
        assert_eq!(documents.footprint_libraries, BTreeSet::from([normalize(&directory.join("lib").join("Parts.PcbLib")).display().to_string()]));
        let _ = std::fs::remove_dir_all(&directory);
    }),
        ];
        for &(label, case) in cases {
            if let Err(payload) = std::panic::catch_unwind(std::panic::AssertUnwindSafe(case)) {
                let message = payload.downcast_ref::<String>().map(String::as_str).or_else(|| payload.downcast_ref::<&str>().copied()).unwrap_or("panic");
                panic!("{label}: {message}");
            }
        }
    }

}
