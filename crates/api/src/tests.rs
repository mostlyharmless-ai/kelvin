use std::fs;
use std::path::{Path, PathBuf};

use kelvin_engine::core::Engine;
use kelvin_engine::geom::V2;
use kelvin_engine::pcb::drc::code::DrcCode;
use kelvin_engine::pcb::item::Drawing;
use kelvin_engine::pcb::shape::ShapeType;
use kelvin_engine::settings::layer_ids::{LAYER_DRC_ERROR, LAYER_DRC_WARNING};
use prost::Message;

use crate::kiapi::board::commands as bc;
use crate::kiapi::board::types as bt;
use crate::kiapi::common::commands as cmd;
use crate::kiapi::common::types as ct;
use crate::kiapi::common::{ApiRequest, ApiRequestHeader, ApiResponse, ApiStatusCode};
use crate::server::ApiServer;
use crate::utils::{pack_any, unpack_any};

mod extensions;
mod origin;

fn send<M: prost::Name>(server: &mut ApiServer, message: &M) -> ApiResponse {
    let header = Some(ApiRequestHeader { kicad_token: server.token().to_string(), client_name: "test".to_string() });
    let bytes = ApiRequest { header, message: Some(pack_any(message)) }.encode_to_vec();
    ApiResponse::decode(server.handle(1, &bytes).as_slice()).expect("the response decodes")
}

fn status_of(response: &ApiResponse) -> i32 {
    response.status.as_ref().expect("the response has a status").status
}

pub(crate) fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let folder = std::env::temp_dir().join(format!("kelvin-{name}-{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

fn copy_dir(source: &Path, target: &Path) {
    fs::create_dir_all(target).expect("the target folder is created");
    for entry in fs::read_dir(source).expect("the source folder is read").flatten() {
        let path = entry.path();
        if path.is_dir() {
            copy_dir(&path, &target.join(entry.file_name()));
        } else {
            fs::copy(&path, target.join(entry.file_name())).expect("the file is copied");
        }
    }
}

fn pic_programmer_copy(name: &str) -> PathBuf {
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/pic_programmer");
    let directory = scratch(name);
    copy_dir(&source, &directory);
    directory
}

fn board_document(name: &str) -> ct::DocumentSpecifier {
    ct::DocumentSpecifier {
        r#type: ct::DocumentType::DoctypePcb as i32,
        project: None,
        identifier: Some(ct::document_specifier::Identifier::BoardFilename(name.to_string())),
    }
}

fn binary_path(server: &mut ApiServer, name: &str) -> String {
    let response = send(server, &cmd::GetKiCadBinaryPath { binary_name: name.to_string() });
    assert_eq!(status_of(&response), ApiStatusCode::AsOk as i32);
    unpack_any::<cmd::PathResponse>(&response.message.expect("the response has a message")).expect("a path response").path
}

#[test]
fn the_binary_path_of_a_file_beside_the_program_is_that_file() {
    let program = std::env::current_exe().expect("the test program has a path");
    let mut server = ApiServer::new(Engine::empty());
    let found = binary_path(&mut server, &program.file_name().expect("a file name").to_string_lossy());
    assert_eq!(Path::new(&found), program.as_path());
}

#[test]
fn a_binary_that_does_not_exist_answers_its_short_name_with_the_extension_of_the_system() {
    let mut server = ApiServer::new(Engine::empty());
    let found = binary_path(&mut server, "no-such-kicad-program.bat");
    let expected = if cfg!(windows) { "no-such-kicad-program.exe" } else { "no-such-kicad-program.bat" };
    assert_eq!(found, expected);
}

#[test]
fn save_document_writes_the_changed_board_to_its_file() {
    let directory = pic_programmer_copy("save-document");
    let board_file = directory.join("pic_programmer.kicad_pcb");
    let mut server = ApiServer::new(Engine::open(&board_file).expect("the board opens"));
    let document = board_document("pic_programmer.kicad_pcb");
    let origin = ct::Vector2 { x_nm: 1_234_567, y_nm: -7_654_321 };
    let set = bc::SetBoardOrigin { board: Some(document.clone()), r#type: bc::BoardOriginType::BotGrid as i32, origin: Some(origin) };
    assert_eq!(status_of(&send(&mut server, &set)), ApiStatusCode::AsOk as i32);
    let before = fs::read_to_string(&board_file).expect("the board file is read");
    assert!(!before.contains("(grid_origin 1.234567 -7.654321)"));
    let save = cmd::SaveDocument { document: Some(document) };
    assert_eq!(status_of(&send(&mut server, &save)), ApiStatusCode::AsOk as i32);
    let after = fs::read_to_string(&board_file).expect("the board file is read");
    assert!(after.contains("(grid_origin 1.234567 -7.654321)"));
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn save_document_of_a_board_that_is_not_open_is_a_bad_request_and_writes_nothing() {
    let directory = pic_programmer_copy("save-other");
    let board_file = directory.join("pic_programmer.kicad_pcb");
    let mut server = ApiServer::new(Engine::open(&board_file).expect("the board opens"));
    let before = fs::read_to_string(&board_file).expect("the board file is read");
    let save = cmd::SaveDocument { document: Some(board_document("other.kicad_pcb")) };
    let response = send(&mut server, &save);
    assert_eq!(status_of(&response), ApiStatusCode::AsBadRequest as i32);
    assert_eq!(response.status.expect("a status").error_message, "the requested document other.kicad_pcb is not open");
    assert_eq!(fs::read_to_string(&board_file).expect("the board file is read"), before);
    let _ = fs::remove_dir_all(&directory);
}

fn first_footprint_arc(server: &ApiServer) -> (kelvin_engine::kiid::Kiid, kelvin_engine::kiid::Kiid, V2) {
    let (_, board) = server.engine.design().board.as_ref().expect("the server holds a board");
    board
        .footprints
        .iter()
        .find_map(|footprint| {
            footprint.drawings.iter().find_map(|drawing| match drawing {
                Drawing::Shape(shape) if shape.base.shape == ShapeType::Arc => Some((footprint.uuid, shape.uuid, shape.base.arc_center)),
                _ => None,
            })
        })
        .expect("pic_programmer has a footprint with an arc")
}

fn footprint_arc_center(server: &ApiServer, footprint_id: kelvin_engine::kiid::Kiid, shape_id: kelvin_engine::kiid::Kiid) -> V2 {
    let (_, board) = server.engine.design().board.as_ref().expect("the server holds a board");
    let footprint = board.footprints.iter().find(|footprint| footprint.uuid == footprint_id).expect("the footprint stays");
    footprint
        .drawings
        .iter()
        .find_map(|drawing| match drawing {
            Drawing::Shape(shape) if shape.uuid == shape_id => Some(shape.base.arc_center),
            _ => None,
        })
        .expect("the arc stays")
}

#[test]
fn kelvin_move_items_moves_the_stored_arc_centre_by_the_exact_vector() {
    let directory = pic_programmer_copy("kelvin-move-items");
    let mut server = ApiServer::new(Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens"));
    let (footprint_id, shape_id, before) = first_footprint_arc(&server);
    let header = Some(ct::ItemHeader { document: Some(board_document("pic_programmer.kicad_pcb")), container: None, field_mask: None });
    let delta = V2::new(1_234_567, -765_431);
    let request = bc::KelvinMoveItems {
        header: header.clone(),
        items: vec![ct::Kiid { value: footprint_id.to_string() }],
        delta: Some(ct::Vector2 { x_nm: i64::from(delta.x), y_nm: i64::from(delta.y) }),
    };
    let response = send(&mut server, &request);
    assert_eq!(status_of(&response), ApiStatusCode::AsOk as i32);
    assert_eq!(footprint_arc_center(&server, footprint_id, shape_id), before + delta);
    let rotate = bc::KelvinRotateItems {
        header,
        items: vec![ct::Kiid { value: footprint_id.to_string() }],
        center: None,
        angle: Some(ct::Angle { value_degrees: 90.0 }),
        set_orientation: false,
    };
    assert_eq!(status_of(&send(&mut server, &rotate)), ApiStatusCode::AsOk as i32);
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn kelvin_get_arc_centers_answers_the_stored_centre_of_each_arc_shape() {
    let directory = pic_programmer_copy("kelvin-arc-centers");
    let mut server = ApiServer::new(Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens"));
    let (_, shape_id, center) = first_footprint_arc(&server);
    let header = Some(ct::ItemHeader { document: Some(board_document("pic_programmer.kicad_pcb")), container: None, field_mask: None });
    let response = send(&mut server, &bc::KelvinGetArcCenters { header });
    assert_eq!(status_of(&response), ApiStatusCode::AsOk as i32);
    let answer = unpack_any::<bc::KelvinArcCentersResponse>(&response.message.expect("the response has a message")).expect("an arc centre response");
    let found = answer.arcs.iter().find(|arc| arc.id.as_ref().is_some_and(|id| id.value == shape_id.to_string())).expect("the arc is listed");
    let stored = found.center.as_ref().expect("the arc has a centre");
    assert_eq!((stored.x_nm, stored.y_nm), (i64::from(center.x), i64::from(center.y)));
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn run_action_answers_ok_for_a_name_that_the_editor_knows_invalid_for_another_and_posts_only_the_known() {
    use kelvin_engine::core::AppRequest;
    let directory = pic_programmer_copy("run-action");
    let mut server = ApiServer::new(Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens"));
    let run = |server: &mut ApiServer, name: &str| {
        let response = send(server, &cmd::RunAction { action: name.to_string() });
        (status_of(&response), response.message.and_then(|message| unpack_any::<cmd::RunActionResponse>(&message)).map(|answer| answer.status))
    };
    assert_eq!(run(&mut server, "common.Control.zoomFitScreen").0, ApiStatusCode::AsUnimplemented as i32, "a headless server has no editor");
    server.engine.host_app(|name| name == "common.Control.zoomFitScreen");
    assert_eq!(run(&mut server, "common.Control.zoomFitScreen"), (ApiStatusCode::AsOk as i32, Some(cmd::RunActionStatus::RasOk as i32)));
    assert_eq!(run(&mut server, "pcbnew.NoSuchAction"), (ApiStatusCode::AsOk as i32, Some(cmd::RunActionStatus::RasInvalid as i32)));
    assert_eq!(server.engine.take_app_requests(), vec![AppRequest::RunAction("common.Control.zoomFitScreen".to_string())]);
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn interactive_move_items_posts_the_items_that_exist_and_refuses_when_none_exists() {
    use kelvin_engine::core::AppRequest;
    let directory = pic_programmer_copy("interactive-move");
    let mut server = ApiServer::new(Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens"));
    let footprint = server.engine.design().board.as_ref().expect("a board").1.footprints[0].uuid;
    let ask = |server: &mut ApiServer, ids: Vec<String>| {
        let items = ids.into_iter().map(|value| ct::Kiid { value }).collect();
        send(server, &bc::InteractiveMoveItems { board: Some(board_document("pic_programmer.kicad_pcb")), items })
    };
    assert_eq!(status_of(&ask(&mut server, vec![footprint.to_string()])), ApiStatusCode::AsUnimplemented as i32, "a headless server has no editor");
    server.engine.host_app(|_| false);
    let response = ask(&mut server, vec!["00000000-0000-4000-8000-000000000001".to_string()]);
    assert_eq!(status_of(&response), ApiStatusCode::AsBadRequest as i32);
    assert_eq!(response.status.expect("a status").error_message, "None of the given items exist on the board");
    assert_eq!(status_of(&ask(&mut server, vec![footprint.to_string(), "00000000-0000-4000-8000-000000000001".to_string()])), ApiStatusCode::AsOk as i32);
    assert_eq!(server.engine.take_app_requests(), vec![AppRequest::MoveItems { ids: vec![footprint], client: "test".to_string(), connection: 1 }]);
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn a_move_that_the_editor_stages_for_a_client_is_one_undo_entry_at_the_end_of_the_commit_and_none_before() {
    use kelvin_engine::core::Call;
    let directory = pic_programmer_copy("staged-move");
    let mut server = ApiServer::new(Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens"));
    let footprint = server.engine.design().board.as_ref().expect("a board").1.footprints[0].uuid;
    let position = |server: &ApiServer| server.engine.design().board.as_ref().expect("a board").1.footprints[0].pos;
    let start = position(&server);
    let header = || Some(ct::ItemHeader { document: Some(board_document("pic_programmer.kicad_pcb")), container: None, field_mask: None });
    let step = |server: &mut ApiServer| server.stage_call(1, "test", Call { command: "item.move".to_string(), args: serde_json::json!({ "ids": [footprint.to_string()], "dx": 1_000_000, "dy": 0 }) });
    let begin = send(&mut server, &cmd::BeginCommit { header: header() });
    assert_eq!(status_of(&begin), ApiStatusCode::AsOk as i32, "{:?}", begin.status);
    let id = unpack_any::<cmd::BeginCommitResponse>(begin.message.as_ref().expect("a message")).expect("the response unpacks").id.expect("a commit id");
    let depth = server.engine.undo_depth();
    assert!(step(&mut server));
    assert_eq!((server.staged_calls(), server.engine.undo_depth(), position(&server)), (1, depth, start), "the move waits in the commit of the client");
    let end = |server: &mut ApiServer, action: cmd::CommitAction| send(server, &cmd::EndCommit { header: header(), id: Some(id.clone()), action: action as i32, message: "Moved by script".to_string() });
    assert_eq!(status_of(&end(&mut server, cmd::CommitAction::CmaCommit)), ApiStatusCode::AsOk as i32);
    assert_eq!((server.staged_calls(), server.engine.undo_depth(), position(&server)), (0, depth + 1, V2::new(start.x + 1_000_000, start.y)));
    assert_eq!(server.engine.undo().expect("the entry of the commit").description, "Undo Moved by script");
    let begin = send(&mut server, &cmd::BeginCommit { header: header() });
    assert_eq!(status_of(&begin), ApiStatusCode::AsOk as i32, "{:?}", begin.status);
    let id = unpack_any::<cmd::BeginCommitResponse>(begin.message.as_ref().expect("a message")).expect("the response unpacks").id.expect("a commit id");
    assert!(step(&mut server));
    let dropped = send(&mut server, &cmd::EndCommit { header: header(), id: Some(id), action: cmd::CommitAction::CmaDrop as i32, message: String::new() });
    assert_eq!((status_of(&dropped), server.staged_calls(), server.engine.undo_depth(), position(&server)), (ApiStatusCode::AsOk as i32, 0, depth, start), "a dropped commit takes the move with it");
    assert!(step(&mut server));
    assert_eq!((server.staged_calls(), server.engine.undo_depth()), (1, depth), "a client without a commit keeps the move staged, as KiCad does");
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn inject_drc_error_puts_a_generic_marker_on_the_board_and_answers_its_id() {
    let directory = pic_programmer_copy("inject-drc");
    let board_file = directory.join("pic_programmer.kicad_pcb");
    let mut server = ApiServer::new(Engine::open(&board_file).expect("the board opens"));
    let item = ct::Kiid { value: "00000000-0000-0000-0000-0000000000aa".to_string() };
    let inject = |severity: bc::DrcSeverity, message: &str, items: Vec<ct::Kiid>| bc::InjectDrcError {
        board: Some(board_document("pic_programmer.kicad_pcb")),
        severity: severity as i32,
        message: message.to_string(),
        position: Some(ct::Vector2 { x_nm: 1_500_000, y_nm: -2_500_000 }),
        items,
    };
    let response = send(&mut server, &inject(bc::DrcSeverity::DrsWarning, "a warning", vec![item.clone()]));
    assert_eq!(status_of(&response), ApiStatusCode::AsOk as i32);
    let warning_id = unpack_any::<bc::InjectDrcErrorResponse>(response.message.as_ref().expect("a message")).expect("the response unpacks").marker.expect("a marker id").value;
    let response = send(&mut server, &inject(bc::DrcSeverity::DrsUnknown, "an error", Vec::new()));
    let error_id = unpack_any::<bc::InjectDrcErrorResponse>(response.message.as_ref().expect("a message")).expect("the response unpacks").marker.expect("a marker id").value;
    let markers = server.engine.design().board.as_ref().expect("a board").1.markers.clone();
    assert_eq!(markers.len(), 2);
    assert_eq!((markers[0].uuid.to_string(), markers[0].code, markers[0].message.as_str()), (warning_id, DrcCode::GenericWarning, "a warning"));
    assert_eq!((markers[0].layer, markers[0].position, markers[0].items.len()), (LAYER_DRC_WARNING, V2::new(1_500_000, -2_500_000), 1));
    assert_eq!((markers[1].uuid.to_string(), markers[1].code, markers[1].layer), (error_id, DrcCode::GenericError, LAYER_DRC_ERROR));
    assert!(markers[1].items.is_empty());
    server.engine.undo().expect("the marker is undone");
    assert_eq!(server.engine.design().board.as_ref().expect("a board").1.markers.len(), 1);
    let refused = send(&mut server, &bc::InjectDrcError { board: Some(board_document("other.kicad_pcb")), ..inject(bc::DrcSeverity::DrsError, "x", Vec::new()) });
    assert_eq!(status_of(&refused), ApiStatusCode::AsBadRequest as i32);
    let _ = fs::remove_dir_all(&directory);
}

fn flip(server: &mut ApiServer, file: &str, ids: &[kelvin_engine::kiid::Kiid], direction: bc::BoardFlipDirection) -> ApiResponse {
    let header = Some(ct::ItemHeader { document: Some(board_document(file)), container: None, field_mask: None });
    let items = ids.iter().map(|id| ct::Kiid { value: id.to_string() }).collect();
    send(server, &bc::FlipItems { header, items, direction: direction as i32 })
}

#[test]
fn flip_items_flips_a_pad_and_a_group_and_a_second_flip_restores_them() {
    use kelvin_engine::pcb::pad::PadAttrib;
    struct Case {
        label: &'static str,
        board_file: &'static str,
        one_item_back: bool,
    }
    let cases = [
        Case { label: "flip_items_flips_a_pad_about_its_own_position_and_a_second_flip_restores_it", board_file: "pic_programmer.kicad_pcb", one_item_back: true },
        Case { label: "flip_items_flips_the_members_of_a_group_about_the_centre_of_the_group", board_file: "groups_load_save.kicad_pcb", one_item_back: false },
    ];
    for case in cases {
        let (mut server, directory, target, board_file, read): (ApiServer, PathBuf, kelvin_engine::kiid::Kiid, &str, Box<dyn Fn(&ApiServer) -> String>) = if case.one_item_back {
            let directory = pic_programmer_copy("flip-pad");
            let server = ApiServer::new(Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens"));
            let (footprint, pad) = server.engine.design().board.as_ref().expect("a board").1.footprints.iter().find_map(|footprint| footprint.pads.iter().find(|pad| pad.attribute == PadAttrib::Smd).map(|pad| (footprint.uuid, pad.uuid))).expect("pic_programmer has an SMD pad");
            let read: Box<dyn Fn(&ApiServer) -> String> = Box::new(move |server: &ApiServer| {
                let (_, board) = server.engine.design().board.as_ref().expect("a board");
                let pad = board.footprints.iter().find(|candidate| candidate.uuid == footprint).expect("the footprint stays").pads.iter().find(|candidate| candidate.uuid == pad).expect("the pad stays");
                format!("{:?}{:?}", pad.pos, pad)
            });
            (server, directory, pad, case.board_file, read)
        } else {
            let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/pcbnew");
            let directory = scratch("flip-group");
            for name in ["groups_load_save.kicad_pcb", "groups_load_save.kicad_pro"] {
                fs::copy(source.join(name), directory.join(name)).expect("the file is copied");
            }
            let server = ApiServer::new(Engine::open(&directory.join("groups_load_save.kicad_pcb")).expect("the board opens"));
            let group = server.engine.design().board.as_ref().expect("a board").1.groups[0].uuid;
            let read: Box<dyn Fn(&ApiServer) -> String> = Box::new(|server: &ApiServer| {
                let (_, board) = server.engine.design().board.as_ref().expect("a board");
                format!("{:?}{:?}{:?}{:?}", board.footprints, board.tracks, board.drawings, board.zones)
            });
            (server, directory, group, case.board_file, read)
        };
        let before = read(&server);
        let response = flip(&mut server, board_file, &[target], bc::BoardFlipDirection::BfdTopBottom);
        assert_eq!(status_of(&response), ApiStatusCode::AsOk as i32, "{}", case.label);
        let answer = unpack_any::<bc::FlipItemsResponse>(&response.message.expect("a message")).expect("a flip response");
        if case.one_item_back {
            assert_eq!(answer.flipped_items.len(), 1, "{}", case.label);
            assert!(answer.flipped_items[0].item.is_some(), "{}: the flipped pad comes back", case.label);
        }
        assert_eq!(answer.flipped_items[0].status.as_ref().expect("a status").code, cmd::ItemStatusCode::IscOk as i32, "{}", case.label);
        assert_ne!(read(&server), before, "{}: flipped once", case.label);
        let response = flip(&mut server, board_file, &[target], bc::BoardFlipDirection::BfdTopBottom);
        assert_eq!(status_of(&response), ApiStatusCode::AsOk as i32, "{}", case.label);
        assert_eq!(read(&server), before, "{}: two flips restore", case.label);
        let _ = fs::remove_dir_all(&directory);
    }
}

#[test]
fn hit_test_answers_a_table_cell_a_reference_image_and_a_tuning_pattern() {
    use kelvin_engine::kiid::Kiid;
    use kelvin_engine::pcb::footprint_bbox::reference_image_bbox;
    use kelvin_engine::pcb::item::Drawing;
    use kelvin_engine::pcb::track::BoardTrack;
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/pcbnew");
    let directory = scratch("hit-test");
    for name in ["api_kitchen_sink.kicad_pcb", "api_kitchen_sink.kicad_pro"] {
        fs::copy(source.join(name), directory.join(name)).expect("the file is copied");
    }
    let mut sink = ApiServer::new(Engine::open(&directory.join("api_kitchen_sink.kicad_pcb")).expect("the board opens"));
    let (cell, cell_box, image, image_centre) = {
        let (_, board) = sink.engine.design().board.as_ref().expect("a board");
        let (max_error, cell) = (board.design.max_error, board.drawings.iter().find_map(|drawing| if let Drawing::Table(table) = drawing { table.cells.first() } else { None }).expect("the board has a table"));
        let image = board.drawings.iter().find_map(|drawing| if let Drawing::ReferenceImage(image) = drawing { Some(image) } else { None }).expect("the board has a reference image");
        (cell.textbox.uuid, cell.textbox.shape.bounding_box(max_error), image.uuid, reference_image_bbox(image).centre())
    };
    let generator_directory = scratch("hit-test-generator");
    for name in ["tuning_generators_load_save.kicad_pcb", "tuning_generators_load_save.kicad_pro"] {
        if source.join(name).is_file() {
            fs::copy(source.join(name), generator_directory.join(name)).expect("the file is copied");
        }
    }
    let mut tuning = ApiServer::new(Engine::open(&generator_directory.join("tuning_generators_load_save.kicad_pcb")).expect("the board opens"));
    let (pattern, on_member, on_baseline) = {
        let (_, board) = tuning.engine.design().board.as_ref().expect("a board");
        let generator = board.generators.iter().find(|generator| !generator.members.is_empty()).expect("the board has a tuning pattern with members");
        let member = board.tracks.iter().find(|track| track.uuid() == generator.members[0]).expect("a member is a track");
        let BoardTrack::Track(track) = member else { panic!("a member is a segment or an arc") };
        let baseline = generator.pattern.base_line.as_ref().expect("the pattern keeps its base line");
        let (first, second) = (baseline.points[0], baseline.points[1]);
        (generator.uuid, V2::new((track.start.x + track.end.x) / 2, (track.start.y + track.end.y) / 2), V2::new((first.x + second.x) / 2, (first.y + second.y) / 2))
    };
    let hit = |server: &mut ApiServer, file: &str, id: Kiid, at: V2, tolerance: i32| {
        let header = Some(ct::ItemHeader { document: Some(board_document(file)), container: None, field_mask: None });
        let request = cmd::HitTest { header, id: Some(ct::Kiid { value: id.to_string() }), position: Some(ct::Vector2 { x_nm: i64::from(at.x), y_nm: i64::from(at.y) }), tolerance };
        let response = send(server, &request);
        (status_of(&response), response.message.and_then(|message| unpack_any::<cmd::HitTestResponse>(&message)).map(|answer| answer.result))
    };
    let (hit_result, no_hit) = (Some(cmd::HitTestResult::HtrHit as i32), Some(cmd::HitTestResult::HtrNoHit as i32));
    let ok = ApiStatusCode::AsOk as i32;
    let outside_cell = V2::new(cell_box.right() + 1_000_000, cell_box.centre().y);
    let cases: &[(&str, bool, Kiid, V2, i32, Option<i32>)] = &[
        ("hit_test_answers_a_table_cell_and_a_reference_image_by_their_boxes_and_the_tolerance/the middle of the cell", false, cell, cell_box.centre(), 0, hit_result),
        ("hit_test_answers_a_table_cell_and_a_reference_image_by_their_boxes_and_the_tolerance/a millimetre right of the cell", false, cell, outside_cell, 0, no_hit),
        ("hit_test_answers_a_table_cell_and_a_reference_image_by_their_boxes_and_the_tolerance/the tolerance reaches it", false, cell, outside_cell, 1_500_000, hit_result),
        ("hit_test_answers_a_table_cell_and_a_reference_image_by_their_boxes_and_the_tolerance/the middle of the image", false, image, image_centre, 0, hit_result),
        ("hit_test_answers_a_table_cell_and_a_reference_image_by_their_boxes_and_the_tolerance/far from the image", false, image, V2::new(image_centre.x + 1_000_000_000, image_centre.y), 0, no_hit),
        ("hit_test_answers_a_tuning_pattern_by_its_outline_and_then_by_the_copper_of_its_members/the middle of a member track", true, pattern, on_member, 0, hit_result),
        ("hit_test_answers_a_tuning_pattern_by_its_outline_and_then_by_the_copper_of_its_members/the middle of the first segment of the base line is inside the outline", true, pattern, on_baseline, 0, hit_result),
        ("hit_test_answers_a_tuning_pattern_by_its_outline_and_then_by_the_copper_of_its_members/a metre away from the pattern", true, pattern, V2::new(on_member.x + 1_000_000_000, on_member.y), 0, no_hit),
    ];
    for (label, tuning_case, id, at, tolerance, expected) in cases {
        let (server, file) = if *tuning_case { (&mut tuning, "tuning_generators_load_save.kicad_pcb") } else { (&mut sink, "api_kitchen_sink.kicad_pcb") };
        assert_eq!(hit(server, file, *id, *at, *tolerance), (ok, *expected), "{label}");
    }
    let _ = fs::remove_dir_all(&directory);
    let _ = fs::remove_dir_all(&generator_directory);
}

#[test]
fn save_selection_to_string_of_a_table_cell_id_writes_the_whole_table_as_kicad_selects_the_table() {
    use kelvin_engine::pcb::item::Drawing;
    let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/pcbnew");
    let directory = scratch("selection-table");
    for name in ["api_kitchen_sink.kicad_pcb", "api_kitchen_sink.kicad_pro"] {
        fs::copy(source.join(name), directory.join(name)).expect("the file is copied");
    }
    let mut server = ApiServer::new(Engine::open(&directory.join("api_kitchen_sink.kicad_pcb")).expect("the board opens"));
    let (table, cell, cells) = {
        let (_, board) = server.engine.design().board.as_ref().expect("a board");
        let table = board.drawings.iter().find_map(|drawing| if let Drawing::Table(table) = drawing { Some(table) } else { None }).expect("the board has a table");
        assert!(table.cells.len() > 1, "the table has more than one cell");
        (table.uuid, table.cells[0].textbox.uuid, table.cells.len())
    };
    let header = Some(ct::ItemHeader { document: Some(board_document("api_kitchen_sink.kicad_pcb")), container: None, field_mask: None });
    let added = send(&mut server, &cmd::AddToSelection { header: header.clone(), items: vec![ct::Kiid { value: cell.to_string() }] });
    assert_eq!(status_of(&added), ApiStatusCode::AsOk as i32);
    let selection = unpack_any::<cmd::SelectionResponse>(&added.message.expect("a message")).expect("a selection response");
    assert_eq!(selection.items.len(), 1, "the table is selected once");
    let saved = send(&mut server, &cmd::SaveSelectionToString {});
    let text = unpack_any::<cmd::SavedSelectionResponse>(&saved.message.expect("a message")).expect("a saved selection").contents;
    assert_eq!(text.matches("(table_cell ").count(), cells, "every cell is written");
    assert!(text.contains(&table.to_string()), "the table is written");
    let removed = send(&mut server, &cmd::RemoveFromSelection { header, items: vec![ct::Kiid { value: cell.to_string() }] });
    let selection = unpack_any::<cmd::SelectionResponse>(&removed.message.expect("a message")).expect("a selection response");
    assert!(selection.items.is_empty(), "the cell id removes the table");
    let _ = fs::remove_dir_all(&directory);
}

fn serve_on_socket(api: ApiServer, name: &str) -> (std::sync::Arc<std::sync::Mutex<ApiServer>>, PathBuf, crate::nng::StopHandle) {
    let api = std::sync::Arc::new(std::sync::Mutex::new(api));
    let path = scratch(name).join("api.sock");
    let server = crate::nng::RequestServer::bind(&path).expect("the socket binds");
    let stop = server.stop_handle();
    let run_api = std::sync::Arc::clone(&api);
    let closed_api = std::sync::Arc::clone(&api);
    std::thread::spawn(move || {
        let callback: Box<crate::nng::Callback> = Box::new(move |connection, bytes: &[u8]| {
            run_api.lock().expect("the server lock").handle(connection, bytes)
        });
        let closed: Box<crate::nng::ConnectionClosed> = Box::new(move |connection| {
            closed_api.lock().expect("the server lock").connection_closed(connection);
        });
        let _ = server.run(callback, closed);
    });
    (api, path, stop)
}

fn socket_send<M: prost::Name>(client: &mut crate::nng::RequestClient, token: &str, client_name: &str, message: &M) -> ApiResponse {
    let bytes = crate::server::request_bytes(token, client_name, message);
    ApiResponse::decode(client.request(&bytes).expect("the server answers").as_slice()).expect("the response decodes")
}

fn first_footprint_of(engine: &Engine) -> (kelvin_engine::kiid::Kiid, V2) {
    let (_, board) = engine.design().board.as_ref().expect("a board");
    (board.footprints[0].uuid, board.footprints[0].pos)
}

#[test]
fn a_commit_dies_with_its_connection() {
    let directory = pic_programmer_copy("commit-dies");
    let engine = Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens");
    let (footprint, start) = first_footprint_of(&engine);
    let depth = engine.undo_depth();
    let api = ApiServer::new(engine);
    let token = api.token().to_owned();
    let (api, path, stop) = serve_on_socket(api, "commit-dies");
    let header = || Some(ct::ItemHeader { document: Some(board_document("pic_programmer.kicad_pcb")), container: None, field_mask: None });
    let move_items = bc::KelvinMoveItems {
        header: header(),
        items: vec![ct::Kiid { value: footprint.to_string() }],
        delta: Some(ct::Vector2 { x_nm: 1_000_000, y_nm: 0 }),
    };
    let mut a = crate::nng::RequestClient::dial(&path).expect("client A connects");
    let begin = socket_send(&mut a, &token, "x", &cmd::BeginCommit { header: header() });
    assert_eq!(status_of(&begin), ApiStatusCode::AsOk as i32, "{:?}", begin.status);
    assert_eq!(status_of(&socket_send(&mut a, &token, "x", &move_items)), ApiStatusCode::AsOk as i32);
    drop(a);
    let mut b = crate::nng::RequestClient::dial(&path).expect("client B connects");
    let begin_b = socket_send(&mut b, &token, "x", &cmd::BeginCommit { header: header() });
    assert_eq!(status_of(&begin_b), ApiStatusCode::AsOk as i32, "{:?}", begin_b.status);
    let id_b = unpack_any::<cmd::BeginCommitResponse>(begin_b.message.as_ref().expect("a message"))
        .expect("a begin response")
        .id
        .expect("a commit id");
    let end_b = socket_send(
        &mut b,
        &token,
        "x",
        &cmd::EndCommit { header: header(), id: Some(id_b), action: cmd::CommitAction::CmaCommit as i32, message: "B".to_string() },
    );
    assert_eq!(status_of(&end_b), ApiStatusCode::AsOk as i32, "{:?}", end_b.status);
    drop(b);
    stop.stop();
    let locked = api.lock().expect("the server lock");
    let (_, board) = locked.engine.design().board.as_ref().expect("a board");
    assert_eq!(board.footprints[0].pos, start, "the commit of the disconnected client pushed nothing");
    assert_eq!(locked.engine.undo_depth(), depth, "the disconnected commit left no undo entry");
    drop(locked);
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn two_connections_with_one_name_do_not_share_a_commit() {
    let directory = pic_programmer_copy("two-connections");
    let engine = Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens");
    let (footprint, start) = first_footprint_of(&engine);
    let depth = engine.undo_depth();
    let api = ApiServer::new(engine);
    let token = api.token().to_owned();
    let (api, path, stop) = serve_on_socket(api, "two-connections");
    let header = || Some(ct::ItemHeader { document: Some(board_document("pic_programmer.kicad_pcb")), container: None, field_mask: None });
    let move_items = bc::KelvinMoveItems {
        header: header(),
        items: vec![ct::Kiid { value: footprint.to_string() }],
        delta: Some(ct::Vector2 { x_nm: 1_000_000, y_nm: 0 }),
    };
    let mut a = crate::nng::RequestClient::dial(&path).expect("client A connects");
    let mut b = crate::nng::RequestClient::dial(&path).expect("client B connects");
    let begin_a = socket_send(&mut a, &token, "x", &cmd::BeginCommit { header: header() });
    assert_eq!(status_of(&begin_a), ApiStatusCode::AsOk as i32, "{:?}", begin_a.status);
    let id_a = unpack_any::<cmd::BeginCommitResponse>(begin_a.message.as_ref().expect("a message"))
        .expect("a begin response")
        .id
        .expect("a commit id");
    let begin_b = socket_send(&mut b, &token, "x", &cmd::BeginCommit { header: header() });
    assert_eq!(status_of(&begin_b), ApiStatusCode::AsOk as i32, "{:?}", begin_b.status);
    let id_b = unpack_any::<cmd::BeginCommitResponse>(begin_b.message.as_ref().expect("a message"))
        .expect("a begin response")
        .id
        .expect("a commit id");
    assert_eq!(status_of(&socket_send(&mut a, &token, "x", &move_items)), ApiStatusCode::AsOk as i32);
    let end_b = socket_send(
        &mut b,
        &token,
        "x",
        &cmd::EndCommit { header: header(), id: Some(id_b), action: cmd::CommitAction::CmaCommit as i32, message: "B".to_string() },
    );
    assert_eq!(status_of(&end_b), ApiStatusCode::AsOk as i32, "{:?}", end_b.status);
    {
        let locked = api.lock().expect("the server lock");
        let (_, board) = locked.engine.design().board.as_ref().expect("a board");
        assert_eq!(board.footprints[0].pos, start, "the end of the other connection pushed nothing");
        assert_eq!(locked.engine.undo_depth(), depth);
    }
    let end_a = socket_send(
        &mut a,
        &token,
        "x",
        &cmd::EndCommit { header: header(), id: Some(id_a), action: cmd::CommitAction::CmaCommit as i32, message: "A".to_string() },
    );
    assert_eq!(status_of(&end_a), ApiStatusCode::AsOk as i32, "{:?}", end_a.status);
    drop(a);
    drop(b);
    stop.stop();
    let locked = api.lock().expect("the server lock");
    let (_, board) = locked.engine.design().board.as_ref().expect("a board");
    assert_eq!(board.footprints[0].pos, V2::new(start.x + 1_000_000, start.y), "its own end pushes its staged move");
    assert_eq!(locked.engine.undo_depth(), depth + 1);
    drop(locked);
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn a_request_above_1_mib_is_served() {
    let api = ApiServer::new(Engine::empty());
    let token = api.token().to_owned();
    let (_api, path, stop) = serve_on_socket(api, "above-1mib");
    let mut client = crate::nng::RequestClient::dial(&path).expect("the client connects");
    let long_name = "x".repeat(1_100_000);
    let reply = socket_send(&mut client, &token, &long_name, &cmd::Ping {});
    assert_eq!(status_of(&reply), ApiStatusCode::AsOk as i32, "{:?}", reply.status);
    drop(client);
    stop.stop();
}

#[test]
fn a_missing_board_is_a_bad_request() {
    let directory = pic_programmer_copy("missing-board");
    let mut engine = Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens");
    let (footprint, _) = first_footprint_of(&engine);
    let mut server = ApiServer::for_session(&engine, "test-token");
    let token = server.token().to_owned();
    let header = || Some(ct::ItemHeader { document: Some(board_document("pic_programmer.kicad_pcb")), container: None, field_mask: None });
    let ask = |server: &mut ApiServer, engine: &mut Engine, bytes: Vec<u8>| {
        ApiResponse::decode(server.handle_with(engine, 7, &bytes).as_slice()).expect("the response decodes")
    };
    let begin = ask(&mut server, &mut engine, crate::server::request_bytes(&token, "test", &cmd::BeginCommit { header: header() }));
    assert_eq!(status_of(&begin), ApiStatusCode::AsOk as i32, "{:?}", begin.status);
    let id = unpack_any::<cmd::BeginCommitResponse>(begin.message.as_ref().expect("a message"))
        .expect("a begin response")
        .id
        .expect("a commit id");
    let move_items = bc::KelvinMoveItems {
        header: header(),
        items: vec![ct::Kiid { value: footprint.to_string() }],
        delta: Some(ct::Vector2 { x_nm: 1_000_000, y_nm: 0 }),
    };
    let moved = ask(&mut server, &mut engine, crate::server::request_bytes(&token, "test", &move_items));
    assert_eq!(status_of(&moved), ApiStatusCode::AsOk as i32, "{:?}", moved.status);
    let mut empty = Engine::empty();
    let end = ask(
        &mut server,
        &mut empty,
        crate::server::request_bytes(
            &token,
            "test",
            &cmd::EndCommit { header: None, id: Some(id), action: cmd::CommitAction::CmaCommit as i32, message: "Moved".to_string() },
        ),
    );
    assert_eq!(status_of(&end), ApiStatusCode::AsBadRequest as i32, "{:?}", end.status);
    assert_eq!(end.status.expect("a status").error_message, "the board is not open");
    let ping = ask(&mut server, &mut engine, crate::server::request_bytes(&token, "test", &cmd::Ping {}));
    assert_eq!(status_of(&ping), ApiStatusCode::AsOk as i32, "the same connection answers the next request");
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn a_panic_in_a_handler_leaves_the_engine_where_it_was() {
    let directory = pic_programmer_copy("panic-board");
    let mut caller = Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens");
    let mut server = ApiServer::for_session(&caller, "test-token");
    let mut lent = false;
    let bytes = server.answer_with(&mut caller, |server| {
        lent = server.engine.design().board.is_some();
        panic!("a handler fault")
    });
    let reply = ApiResponse::decode(bytes.as_slice()).expect("the response decodes");
    assert!(lent, "the handler held the caller's engine");
    assert_eq!(status_of(&reply), ApiStatusCode::AsBadRequest as i32, "{:?}", reply.status);
    assert_eq!(reply.status.expect("a status").error_message, "internal error in the API server: a handler fault; the request had no effect");
    assert!(caller.design().board.is_some(), "the caller engine is back with the caller");
    assert!(server.engine.design().board.is_none(), "the placeholder engine is back in the server");
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn a_schematic_that_is_not_open_is_a_bad_request() {
    let directory = pic_programmer_copy("schematic-gone");
    let schematic_engine = Engine::open(&directory.join("pic_programmer.kicad_sch")).expect("the schematic opens");
    let mut server = ApiServer::for_session(&schematic_engine, "test-token");
    let mut caller = Engine::empty();
    let schematic = ct::DocumentSpecifier { r#type: ct::DocumentType::DoctypeSchematic as i32, project: None, identifier: None };
    let mut header = item_header(schematic);
    header.container = Some(ct::Kiid { value: "00000000-0000-0000-0000-0000000000aa".to_string() });
    let requests = [
        crate::server::request_bytes("test-token", "test", &cmd::GetOpenDocuments { r#type: ct::DocumentType::DoctypeSchematic as i32 }),
        crate::server::request_bytes("test-token", "test", &cmd::CreateItems { header: Some(header), items: Vec::new(), container: None }),
    ];
    for request in requests {
        let reply = ApiResponse::decode(server.handle_with(&mut caller, 3, &request).as_slice()).expect("the response decodes");
        assert_eq!(status_of(&reply), ApiStatusCode::AsBadRequest as i32, "{:?}", reply.status);
        assert_eq!(reply.status.expect("a status").error_message, "the schematic is not open");
    }
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn a_drc_marker_on_a_bad_item_id_is_refused() {
    let directory = pic_programmer_copy("drc-bad-item");
    let mut server = ApiServer::new(Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens"));
    let depth = server.engine.undo_depth();
    let request = bc::InjectDrcError {
        board: Some(board_document("pic_programmer.kicad_pcb")),
        severity: bc::DrcSeverity::DrsError as i32,
        message: "x".to_string(),
        position: Some(ct::Vector2 { x_nm: 0, y_nm: 0 }),
        items: vec![ct::Kiid { value: "not-a-uuid".to_string() }],
    };
    let response = send(&mut server, &request);
    assert_eq!(status_of(&response), ApiStatusCode::AsBadRequest as i32, "{:?}", response.status);
    assert_eq!(response.status.expect("a status").error_message, "the item id \"not-a-uuid\" is not a UUID");
    assert_eq!(server.engine.undo_depth(), depth, "no marker was made");
    let _ = fs::remove_dir_all(&directory);
}

fn item_header(document: ct::DocumentSpecifier) -> ct::ItemHeader {
    ct::ItemHeader { document: Some(document), container: None, field_mask: None }
}

#[test]
fn a_track_beyond_the_32_bit_range_is_refused() {
    let directory = pic_programmer_copy("track-range");
    let board_file = directory.join("pic_programmer.kicad_pcb");
    let mut server = ApiServer::new(Engine::open(&board_file).expect("the board opens"));
    let track_count = |server: &ApiServer| server.engine.design().board.as_ref().expect("a board").1.tracks.len();
    let before = track_count(&server);
    let track = bt::Track {
        start: Some(ct::Vector2 { x_nm: 0, y_nm: 0 }),
        end: Some(ct::Vector2 { x_nm: 3_000_000_000, y_nm: 0 }),
        width: Some(ct::Distance { value_nm: 200_000 }),
        layer: bt::BoardLayer::BlFCu as i32,
        ..Default::default()
    };
    let request = cmd::CreateItems { header: Some(item_header(board_document("pic_programmer.kicad_pcb"))), items: vec![pack_any(&track)], container: None };
    let response = send(&mut server, &request);
    let created = unpack_any::<cmd::CreateItemsResponse>(&response.message.expect("a message")).expect("a create response");
    assert_eq!(created.created_items.len(), 1);
    let status = created.created_items[0].status.as_ref().expect("a status");
    assert_eq!(status.code, cmd::ItemStatusCode::IscInvalidData as i32, "{}", status.error_message);
    assert!(status.error_message.contains("end"), "{}", status.error_message);
    assert!(status.error_message.contains("3000000000"), "{}", status.error_message);
    assert_eq!(track_count(&server), before, "no track was created");
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn a_move_delta_beyond_the_range_is_a_bad_request() {
    let directory = pic_programmer_copy("move-range");
    let board_file = directory.join("pic_programmer.kicad_pcb");
    let mut server = ApiServer::new(Engine::open(&board_file).expect("the board opens"));
    let (footprint, _, _) = first_footprint_arc(&server);
    let request = bc::KelvinMoveItems {
        header: Some(item_header(board_document("pic_programmer.kicad_pcb"))),
        items: vec![ct::Kiid { value: footprint.to_string() }],
        delta: Some(ct::Vector2 { x_nm: 3_000_000_000, y_nm: 0 }),
    };
    let response = send(&mut server, &request);
    assert_eq!(status_of(&response), ApiStatusCode::AsBadRequest as i32, "{:?}", response.status);
    let message = response.status.expect("a status").error_message;
    assert!(message.contains("delta"), "{message}");
    assert!(message.contains("3000000000"), "{message}");
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn delete_items_echoes_a_bad_id_and_keeps_the_count() {
    let directory = pic_programmer_copy("delete-echo");
    let board_file = directory.join("pic_programmer.kicad_pcb");
    let mut server = ApiServer::new(Engine::open(&board_file).expect("the board opens"));
    let missing = "12345678-1234-5678-1234-567812345678";
    let ids = vec![
        ct::Kiid { value: missing.to_string() },
        ct::Kiid { value: "not-a-uuid".to_string() },
        ct::Kiid { value: missing.to_string() },
    ];
    let request = cmd::DeleteItems { header: Some(item_header(board_document("pic_programmer.kicad_pcb"))), item_ids: ids };
    let response = send(&mut server, &request);
    let deleted = unpack_any::<cmd::DeleteItemsResponse>(&response.message.expect("a message")).expect("a delete response");
    let echoed: Vec<String> = deleted.deleted_items.iter().map(|result| result.id.as_ref().expect("an id").value.clone()).collect();
    assert_eq!(echoed, [missing, "not-a-uuid", missing]);
    assert!(deleted.deleted_items.iter().all(|result| result.status == cmd::ItemDeletionStatus::IdsNonexistent as i32));
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn unpack_distance_accepts_exactly_the_i32_range() {
    use crate::utils::unpack_distance;
    for value in [i64::MIN, i32::MIN as i64 - 1, i32::MIN as i64, -1, 0, 1, i32::MAX as i64, i32::MAX as i64 + 1, i64::MAX] {
        let result = unpack_distance(Some(&ct::Distance { value_nm: value }), "value");
        assert_eq!(result.is_ok(), i32::try_from(value).is_ok(), "{value}");
        if let Ok(distance) = result {
            assert_eq!(distance as i64, value);
        }
    }
    assert_eq!(unpack_distance(None, "value").expect("a missing distance is zero"), 0);
}

#[test]
fn a_bad_container_id_is_named() {
    let directory = pic_programmer_copy("container-name");
    let board_file = directory.join("pic_programmer.kicad_pcb");
    let mut server = ApiServer::new(Engine::open(&board_file).expect("the board opens"));
    let mut header = item_header(board_document("pic_programmer.kicad_pcb"));
    header.container = Some(ct::Kiid { value: "bogus-container".to_string() });
    let request = cmd::CreateItems { header: Some(header), items: Vec::new(), container: None };
    let response = send(&mut server, &request);
    assert_eq!(status_of(&response), ApiStatusCode::AsBadRequest as i32, "{:?}", response.status);
    let message = response.status.expect("a status").error_message;
    assert!(message.contains("bogus-container"), "{message}");
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn an_empty_id_makes_a_new_item_each_time() {
    let empty = ct::Kiid { value: String::new() };
    let made = || crate::utils::new_kiid_if_missing(Some(&empty)).expect("an empty id is a missing id");
    assert_ne!(made(), made());
}

#[test]
fn a_commit_for_a_board_that_vanished_is_a_bad_request() {
    let directory = pic_programmer_copy("commit-board-vanished");
    let mut server = ApiServer::new(Engine::open(&directory.join("pic_programmer.kicad_pcb")).expect("the board opens"));
    let header = Some(ct::ItemHeader { document: Some(board_document("pic_programmer.kicad_pcb")), container: None, field_mask: None });
    let begin = send(&mut server, &cmd::BeginCommit { header: header.clone() });
    assert_eq!(status_of(&begin), ApiStatusCode::AsOk as i32, "{:?}", begin.status);
    let id = unpack_any::<cmd::BeginCommitResponse>(begin.message.as_ref().expect("a message")).expect("the response unpacks").id.expect("a commit id");
    let packed = {
        let (_, board) = server.engine.design().board.as_ref().expect("the server holds a board");
        let ctx = crate::board::BoardCtx::new(board, server.board_uuid().expect("a board handler"));
        crate::pcb::ItemRef::Footprint(&board.footprints[0]).pack(&ctx)
    };
    let update = send(&mut server, &cmd::UpdateItems { header, items: vec![packed] });
    assert_eq!(status_of(&update), ApiStatusCode::AsOk as i32, "{:?}", update.status);
    let kept = std::mem::replace(&mut server.engine, Engine::empty());
    let end = send(&mut server, &cmd::EndCommit { header: None, id: Some(id), action: cmd::CommitAction::CmaCommit as i32, message: "Moved by script".to_string() });
    assert_eq!(status_of(&end), ApiStatusCode::AsBadRequest as i32);
    assert_eq!(end.status.expect("a status").error_message, "the board is not open");
    server.engine = kept;
    let documents = send(&mut server, &cmd::GetOpenDocuments { r#type: ct::DocumentType::DoctypePcb as i32 });
    assert_eq!(status_of(&documents), ApiStatusCode::AsOk as i32, "{:?}", documents.status);
    let _ = fs::remove_dir_all(&directory);
}

#[test]
fn a_bad_schematic_container_or_delete_id_is_not_replaced() {
    let directory = pic_programmer_copy("schematic-ids");
    let mut server = ApiServer::new(Engine::open(&directory.join("pic_programmer.kicad_sch")).expect("the schematic opens"));
    let schematic = ct::DocumentSpecifier { r#type: ct::DocumentType::DoctypeSchematic as i32, project: None, identifier: None };
    let mut header = item_header(schematic.clone());
    header.container = Some(ct::Kiid { value: "bogus-container".to_string() });
    let refused = send(&mut server, &cmd::CreateItems { header: Some(header), items: Vec::new(), container: None });
    assert_eq!(status_of(&refused), ApiStatusCode::AsBadRequest as i32, "{:?}", refused.status);
    assert_eq!(refused.status.expect("a status").error_message, "the container id \"bogus-container\" is not a UUID");
    let missing = "12345678-1234-5678-1234-567812345678";
    let item_ids = [missing, "not-a-uuid", missing].map(|value| ct::Kiid { value: value.to_string() }).to_vec();
    let response = send(&mut server, &cmd::DeleteItems { header: Some(item_header(schematic)), item_ids });
    let deleted = unpack_any::<cmd::DeleteItemsResponse>(&response.message.expect("a message")).expect("a delete response");
    let echoed: Vec<String> = deleted.deleted_items.iter().map(|result| result.id.as_ref().expect("an id").value.clone()).collect();
    assert_eq!(echoed, [missing, "not-a-uuid", missing]);
    let _ = fs::remove_dir_all(&directory);
}
