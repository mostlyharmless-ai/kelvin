use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

use kelvin_api::kiapi::board::commands as bc;
use kelvin_api::kiapi::common::commands as cmd;
use kelvin_api::kiapi::common::types as ct;
use kelvin_api::kiapi::common::{ApiResponse, ApiStatusCode};
use kelvin_api::server::{request_bytes, response_message, ApiServer};
use kelvin_engine::core::Engine;
use kelvin_engine::geom::V2;
use prost::Message;

const BOARD: &str = "pic_programmer.kicad_pcb";

fn open_copy(name: &str) -> (ApiServer, PathBuf) {
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set (see .cargo/local.toml)")).join("kicad/demos/pic_programmer");
    let directory = std::env::temp_dir().join(format!("kelvin-ipc-docs-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).expect("the scratch folder is created");
    for file in [BOARD, "pic_programmer.kicad_pro"] {
        fs::copy(source.join(file), directory.join(file)).expect("the file is copied");
    }
    (ApiServer::new(Engine::open(&directory.join(BOARD)).expect("the board opens")), directory)
}

fn send<M: prost::Name>(server: &mut ApiServer, message: &M) -> Vec<u8> {
    let bytes = request_bytes(server.token(), "test", message);
    server.handle(1, &bytes)
}

fn status(reply: &[u8]) -> (i32, String) {
    let status = ApiResponse::decode(reply).expect("the response decodes").status.expect("a status");
    (status.status, status.error_message)
}

fn document() -> ct::DocumentSpecifier {
    ct::DocumentSpecifier { r#type: ct::DocumentType::DoctypePcb as i32, project: None, identifier: Some(ct::document_specifier::Identifier::BoardFilename(BOARD.to_string())) }
}

fn header() -> Option<ct::ItemHeader> {
    Some(ct::ItemHeader { document: Some(document()), container: None, field_mask: None })
}

fn grid_origin(server: &ApiServer) -> V2 {
    server.engine.design().board.as_ref().expect("a board").1.design.grid_origin
}

#[test]
fn contract_the_two_requests_that_kicad_leaves_unhandled_answer_as_unhandled_and_change_nothing() {
    let (mut server, directory) = open_copy("unhandled");
    let revision = server.engine.revision();
    let replies = [
        ("kiapi.board.commands.UpdateBoardStackup", send(&mut server, &bc::UpdateBoardStackup { board: Some(document()), stackup: None })),
        ("kiapi.common.commands.RefreshEditor", send(&mut server, &cmd::RefreshEditor::default())),
    ];
    for (name, reply) in replies {
        assert_eq!(status(&reply), (ApiStatusCode::AsUnhandled as i32, format!("no handler available for request of type {name}")));
    }
    assert_eq!(server.engine.revision(), revision);
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn contract_a_kelvin_command_applies_inside_an_open_commit_and_a_drop_keeps_it() {
    let (mut server, directory) = open_copy("command-commit");
    let target = V2::new(1_234_567, -7_654_321);
    assert_ne!(grid_origin(&server), target);
    let begin = send(&mut server, &cmd::BeginCommit { header: header() });
    let id = response_message::<cmd::BeginCommitResponse>(&begin).expect("a begin response").id;
    let command = bc::KelvinCommand { header: header(), name: "board.set_origin".to_string(), arguments: r#"{"type":"grid","point":[1234567,-7654321]}"#.to_string() };
    assert_eq!(status(&send(&mut server, &command)).0, ApiStatusCode::AsOk as i32);
    assert_eq!(grid_origin(&server), target);
    let end = cmd::EndCommit { header: header(), id, action: cmd::CommitAction::CmaDrop as i32, message: String::new() };
    assert_eq!(status(&send(&mut server, &end)).0, ApiStatusCode::AsOk as i32);
    assert_eq!(grid_origin(&server), target);
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn contract_kelvin_query_refuses_an_engine_query_outside_the_pcbnew_set() {
    let (mut server, directory) = open_copy("query-set");
    let query = bc::KelvinQuery { header: header(), name: "board.footprint_field_table".to_string(), arguments: "{}".to_string() };
    assert_eq!(status(&send(&mut server, &query)), (ApiStatusCode::AsBadRequest as i32, "unknown query board.footprint_field_table".to_string()));
    let _ = fs::remove_dir_all(&directory);
}

fn raise_sites(source: &str) -> BTreeSet<String> {
    let mut scopes: Vec<(usize, &str)> = Vec::new();
    let mut sites = BTreeSet::new();
    for line in source.lines() {
        let code = line.trim_start_matches(' ');
        let indent = line.len() - code.len();
        let head = code.strip_prefix("async ").unwrap_or(code);
        if let Some(rest) = head.strip_prefix("def ").or_else(|| head.strip_prefix("class ")) {
            scopes.retain(|&(outer, _)| outer < indent);
            scopes.push((indent, rest.split(['(', ':']).next().unwrap_or_default()));
        } else if code.contains("raise NotImplementedError") {
            let names: Vec<&str> = scopes.iter().filter(|&&(outer, _)| outer < indent).map(|&(_, name)| name).collect();
            sites.insert(names.join("."));
        }
    }
    sites
}

#[test]
fn contract_the_gap_table_lists_each_method_of_pcbnew_that_raises_not_implemented() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let mut raised = BTreeSet::new();
    for entry in fs::read_dir(root.join("python/pcbnew")).expect("the package folder is read").flatten() {
        let path = entry.path();
        if path.extension().is_some_and(|extension| extension == "py") {
            let module = entry.file_name().to_string_lossy().into_owned();
            let source = fs::read_to_string(&path).expect("the module is read");
            raised.extend(raise_sites(&source).into_iter().map(|method| (module.clone(), method)));
        }
    }
    let guide = fs::read_to_string(root.join("../../docs/ax/ipc.md")).expect("the guide is read");
    let table = guide.split_once("<!-- pcbnew-gaps:start -->").and_then(|(_, rest)| rest.split_once("<!-- pcbnew-gaps:end -->")).expect("the guide has the gap table").0;
    let listed: BTreeSet<(String, String)> = table
        .lines()
        .filter_map(|line| {
            let mut cells = line.strip_prefix("| `")?.split('|');
            let module = cells.next()?.trim().trim_end_matches('`');
            let method = cells.next()?.trim().trim_matches('`');
            Some((module.to_string(), method.to_string()))
        })
        .collect();
    let missing: Vec<_> = raised.difference(&listed).collect();
    let stale: Vec<_> = listed.difference(&raised).collect();
    assert!(missing.is_empty() && stale.is_empty(), "rows to add: {missing:?}; rows to remove: {stale:?}");
}

fn table<'a>(guide: &'a str, start: &str, end: &str) -> impl Iterator<Item = Vec<&'a str>> {
    let body = guide.split_once(start).and_then(|(_, rest)| rest.split_once(end)).expect("the guide has the table").0;
    body.lines().filter(|line| line.starts_with("| `")).map(|line| line.trim_matches('|').split('|').map(|cell| cell.trim().trim_matches('`')).collect())
}

#[test]
fn contract_each_dispatch_arm_has_a_row_with_its_document_type_in_the_guide() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let guide = fs::read_to_string(root.join("../../docs/ax/ipc.md")).expect("the guide is read");
    let mut handled: BTreeSet<(String, &str)> = BTreeSet::new();
    for (file, document) in [("src/common.rs", ""), ("src/pcb/mod.rs", "pcb"), ("src/sch.rs", "sch")] {
        let source = fs::read_to_string(root.join(file)).expect("the dispatcher is read");
        let arms = source.lines().filter_map(|line| line.trim_start().strip_prefix("\"kiapi.")?.split_once("\" =>"));
        handled.extend(arms.map(|(name, _)| (name.replacen(".commands.", ".", 1), document)));
    }
    let mut listed: BTreeMap<String, &str> = table(&guide, "<!-- ipc-requests:start -->", "<!-- ipc-requests:end -->").map(|cells| (cells[0].to_string(), cells[2])).collect();
    let kelvin = table(&guide, "## Kelvin messages", "### When a change lands").map(|cells| (format!("board.{}", cells[0]), "pcb"));
    listed.extend(kelvin);
    let names: BTreeSet<&String> = handled.iter().map(|(name, _)| name).collect();
    assert_eq!(listed.keys().collect::<BTreeSet<_>>(), names);
    for (name, document) in &handled {
        assert!(listed[name].contains(document), "{name} is dispatched for {document}, the guide says {}", listed[name]);
    }
}
