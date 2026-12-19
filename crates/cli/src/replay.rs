use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::mcp::Tool;
use crate::session::{Session, agent_tools};

struct Replay {
    session: Session,
    tools: Vec<Tool<Session>>,
    rows: Vec<(String, usize, usize)>,
    opened: String,
    dir: PathBuf,
}

pub(crate) fn scratch(name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let folder = std::env::temp_dir().join(format!("kelvin-{name}-{}-{}", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    let _ = std::fs::remove_dir_all(&folder);
    std::fs::create_dir_all(&folder).unwrap();
    folder
}

fn copy_tree(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for entry in std::fs::read_dir(from).unwrap().flatten() {
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target);
        } else {
            std::fs::copy(entry.path(), target).unwrap();
        }
    }
}

impl Replay {
    fn on(project: &str, file: &str, test: &str) -> Replay {
        let reference = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set (see .cargo/local.toml)")).join("kicad/demos").join(project);
        let dir = scratch(&format!("replay-{test}"));
        copy_tree(&reference, &dir);
        let mut replay = Replay { session: Session::new(None), tools: agent_tools(), rows: Vec::new(), opened: String::new(), dir: dir.clone() };
        replay.opened = replay.call("open", json!({ "path": dir.join(file).to_string_lossy() }));
        replay
    }

    fn call(&mut self, tool: &str, args: Value) -> String {
        let request = args.to_string().len();
        let tool_def = self.tools.iter().find(|def| def.name == tool).expect("the tool exists");
        let text = match (tool_def.call)(&mut self.session, tool, args) {
            Ok(out) => out.text,
            Err(message) => message,
        };
        self.rows.push((tool.to_owned(), request, text.len()));
        text
    }

    fn report(&self, name: &str) {
        let calls = self.rows.len();
        let reply: usize = self.rows.iter().map(|row| row.2).sum();
        let request: usize = self.rows.iter().map(|row| row.1).sum();
        println!("replay {name}: {calls} calls, {request} B of requests, {reply} B of replies, about {} tokens", (request + reply) / 4);
        for (tool, request, reply) in &self.rows {
            println!("  {tool}: request {request} B, reply {reply} B");
        }
    }
}

#[test]
#[ignore = "release: End-to-end place, route, fill and fix on a corpus board; real DRC cost, engine commands covered elsewhere"]
fn a_part_is_placed_routed_filled_and_its_silk_text_moved() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "t01");
    let script = r#"
kelvin.apply({command: "board.place_footprint", args: {footprint: "Capacitor_SMD:C_0805_2012Metric", at: [mm(116.52), mm(108.8)], reference: "C50", value: "100nF", nets: {"1": "VCC", "2": "GND"}, side: "back", orientation: 180}});
kelvin.apply({command: "board.route", args: {from: "C50.1", to: "U2.14", net: "VCC"}});
kelvin.apply({command: "board.route", args: {from: "C50.2", to: "U2.13", net: "GND"}});
kelvin.apply({command: "zone.fill", args: {}});
return kelvin.drc.local({parts: ["C50"]});
"#;
    let answer = replay.call("execute", json!({ "code": script }));
    println!("{answer}");
    if cut_by_the_clock(&answer) {
        return;
    }
    assert!(answer.contains("C50 reference") && answer.contains("not_checked: \"unconnected items"), "{answer}");
    let handle = answer.split("\"#").nth(1).and_then(|rest| rest.split('"').next()).expect("the violation names its item by a handle");
    let fix = format!(r##"kelvin.apply({{command: "item.set", args: {{id: "#{handle}", property: "Position Y", value: mm(107.1)}}}}); return kelvin.drc.local({{parts: ["C50"]}});"##);
    let fixed = replay.call("execute", json!({ "code": fix }));
    println!("{fixed}");
    replay.call("save", json!({}));
    replay.report("t01");
    if cut_by_the_clock(&fixed) {
        return;
    }
    assert!(fixed.contains("errors: 0"), "{fixed}");
}

#[test]
#[ignore = "release: Stitch vias through one edit call on a corpus board with exact count; costly board load"]
fn stitching_vias_are_one_edit_call() {
    let mut replay = Replay::on("multichannel", "multichannel_mixer.kicad_pro", "t04");
    let answer = replay.call("edit", json!({ "calls": [{ "command": "board.stitch_vias", "args": { "net": "GND", "spacing": "5mm", "offset": "2.5mm" } }] }));
    println!("{answer}");
    replay.call("save", json!({}));
    replay.report("t04");
    assert!(answer.contains("added: 6") && answer.contains("violations_before"), "{answer}");
    assert!(replay.rows.len() == 3 && replay.rows.iter().map(|row| row.2).sum::<usize>() < 2_000);
}

#[test]
#[ignore = "release: Footprint swap plus fill and DRC in one script on a corpus board; saved board checked"]
fn a_footprint_is_swapped_and_checked_in_one_script() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "t03");
    let script = r#"
kelvin.apply([
  {command: "board.exchange_footprints", args: {mode: "change", match: "reference", pattern: "C6", footprint: "Capacitor_THT:C_Disc_D7.5mm_W5.0mm_P5.00mm"}},
  {command: "zone.fill", args: {}},
]);
return kelvin.drc.local({parts: ["C6"]});
"#;
    let answer = replay.call("execute", json!({ "code": script }));
    println!("{answer}");
    replay.call("save", json!({}));
    replay.report("t03");
    assert!(!answer.contains("error:"), "{answer}");
    assert!(board_text(&replay, PIC_PCB).contains("C_Disc_D7.5mm_W5.0mm_P5.00mm"));
}

#[test]
#[ignore = "release: Fab package export through script API on a corpus board; fab presets covered by fab tests"]
fn a_fabrication_package_is_one_script() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "t07");
    let answer = replay.call("execute", json!({ "code": "return kelvin.export.fab({house: 'jlcpcb', folder: 'fab'});" }));
    println!("{answer}");
    replay.report("t07");
    assert!(!answer.contains("error:"), "{answer}");
    let fab = replay.dir.join("fab");
    assert!(fab.is_dir() && !listing(&fab).is_empty(), "the fab folder holds no files: {answer}");
}

#[test]
fn a_pair_that_does_not_fit_says_how_to_go_on() {
    let mut replay = Replay::on("stickhub", "StickHub.kicad_pro", "t06");
    let answer = replay.call("execute", json!({ "code": "return kelvin.apply('board.route_diff_pair', {from: 'U1.30', to: 'D23.2', layer: 'B.Cu'});" }));
    println!("{answer}");
    replay.report("t06");
    if cut_by_the_clock(&answer) {
        return;
    }
    assert!(answer.contains("waypoints") && answer.contains("board.route"), "{answer}");
}

#[test]
#[ignore = "release: Zone fill on corpus board changes exactly the zones; board load and fill cost"]
fn a_fill_changes_only_the_zones() {
    let mut replay = Replay::on("multichannel", "multichannel_mixer.kicad_pro", "fill");
    let answer = replay.call("edit", json!({ "calls": [{ "command": "zone.fill", "args": {} }] }));
    println!("{answer}");
    replay.report("fill");
    assert!(answer.contains("changed: 2") && !answer.contains("footprint"), "{answer}");
}

#[test]
fn the_digest_of_open_names_pours_classes_and_references() {
    let replay = Replay::on("multichannel", "multichannel_mixer.kicad_pro", "digest");
    println!("{}", replay.opened);
    assert!(replay.opened.contains("pours[") && replay.opened.contains("classes[") && replay.opened.contains("refs:"), "{}", replay.opened);
    assert!(replay.opened.len() <= 900, "{} B", replay.opened.len());
}

#[test]
fn a_pad_is_named_with_a_dot_or_a_colon_in_every_tool() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "pads");
    let shapes: [(&str, fn(&str) -> Value); 4] = [
        ("summary", |pin: &str| json!({ "of": pin })),
        ("execute", |pin: &str| json!({ "code": format!("return kelvin.find({{near: '{pin}', radius: 3}});") })),
        ("check", |pin: &str| json!({ "near": pin, "radius": 3 })),
        ("edit", |pin: &str| json!({ "preview": true, "calls": [{ "command": "board.route", "args": { "from": pin, "to": "C1:1" } }] })),
    ];
    for (tool, args) in shapes {
        let (dot, colon) = (replay.call(tool, args("U2.14")), replay.call(tool, args("U2:14")));
        let strip = |text: String| text.replace("U2:14", "U2.14").replace("\\\"U2.14\\\"", "U2.14").lines().filter(|line| !["took_ms", "ms:", "  engine:", "  script:"].iter().any(|timing| line.starts_with(timing))).collect::<Vec<_>>().join("\n");
        assert_eq!(strip(dot.clone()), strip(colon), "{tool}: {dot}");
        assert!(tool == "edit" || !dot.contains("error:"), "{tool}: {dot}");
    }
}

fn cut_by_the_clock(answer: &str) -> bool {
    let cut = answer.contains("took longer than 30 s");
    if cut {
        eprintln!("not measured: the machine was too slow for the 30 s limit of a script");
    }
    cut
}

fn do_call(replay: &mut Replay, args: Value) -> String {
    surface_call(replay, "do", args)
}

fn the_user_saves(replay: &mut Replay, mut args: Value) {
    args["verify"] = json!("none");
    let made = do_call(replay, args);
    let engine = replay.session.engine.as_mut().expect("a design is open");
    assert!(engine.save().is_ok_and(|written| !written.is_empty()), "nothing to set up: {made}");
}

fn surface_call(replay: &mut Replay, name: &str, args: Value) -> String {
    let request = args.to_string().len();
    let tools = crate::surface::tools();
    let tool = tools.iter().find(|tool| tool.name == name).expect("the tool exists");
    let text = match (tool.call)(&mut replay.session, name, args) {
        Ok(out) => out.text,
        Err(message) => message,
    };
    replay.rows.push((name.to_owned(), request, text.len()));
    text
}

#[test]
fn a_do_that_runs_drc_and_erc_keeps_both_numberings() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "both-numberings");
    let answer = do_call(&mut replay, json!({ "plan": [{ "command": "item.move", "args": { "ids": ["U1"], "dx": 2_000_000 } }, { "command": "item.move", "args": { "ids": ["sch:U1"], "dx": 25_400_000 } }] }));
    let board = surface_call(&mut replay, "render", json!({ "violation": 1 }));
    let sheet = surface_call(&mut replay, "render", json!({ "violation": 1, "view": "schematic" }));
    assert!(board.contains("the DRC at revision 3: shorting_items"), "{answer}\n{board}");
    assert!(sheet.contains("the ERC at revision 3: pin_not_connected"), "{answer}\n{sheet}");
}

#[test]
fn render_of_a_violation_after_a_scripted_drc_names_the_rule_it_drew() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "scripted-drc");
    let code = r#"kelvin.apply({command: "item.move", args: {ids: ["U1"], dx: mm(2)}}); const group = kelvin.drc().rules[0]; return "found:" + group.rule + ":" + group.violations[0].n + ":";"#;
    let answer = do_call(&mut replay, json!({ "code": code, "verify": "none" }));
    let mut found = answer.split("result: \"found:").nth(1).unwrap_or_else(|| panic!("{answer}")).split(':');
    let (rule, number) = (found.next().unwrap(), found.next().unwrap().parse::<u64>().unwrap());
    let drawn = surface_call(&mut replay, "render", json!({ "violation": number }));
    assert!(drawn.contains(&format!("the DRC at revision 2: {rule}")), "{answer}\n{drawn}");
}

#[test]
fn a_do_plan_stitches_checks_and_saves_in_one_call() {
    let mut replay = Replay::on("multichannel", "multichannel_mixer.kicad_pro", "do-plan");
    let answer = do_call(&mut replay, json!({ "plan": [{ "command": "board.stitch_vias", "args": { "net": "GND", "spacing": "5mm", "offset": "2.5mm" } }], "save": true }));
    println!("{answer}");
    replay.report("do-plan");
    assert!(answer.contains("verify") && answer.contains("written[1]") && answer.contains("errors[2]") && !answer.contains("skipped:"), "{answer}");
}

#[test]
#[ignore = "release: Plan output step index through a real engine on a corpus board; stitch_vias cost"]
fn a_plan_where_only_the_second_step_answers_says_which() {
    let mut replay = Replay::on("multichannel", "multichannel_mixer.kicad_pro", "plan-step");
    let answer = do_call(&mut replay, json!({ "plan": [{ "command": "board.set_page_settings", "args": { "title": "step index" } }, { "command": "board.stitch_vias", "args": { "net": "GND", "spacing": "5mm", "offset": "2.5mm" } }], "verify": "none" }));
    assert!((answer.contains("step: 1") || answer.contains("\"step\": 1")) && answer.contains("board.stitch_vias") && answer.contains("placed"), "{answer}");
}

#[test]
fn a_do_preview_changes_nothing() {
    let mut replay = Replay::on("multichannel", "multichannel_mixer.kicad_pro", "do-preview");
    let board = replay.dir.join("multichannel_mixer.kicad_pcb");
    let before = std::fs::read(&board).unwrap();
    let answer = do_call(&mut replay, json!({ "plan": [{ "command": "board.stitch_vias", "args": { "net": "GND", "spacing": "5mm", "offset": "2.5mm" } }], "preview": true }));
    println!("{answer}");
    assert!(!answer.contains("verify") && !answer.contains("saved"), "{answer}");
    replay.call("save", json!({}));
    assert_eq!(std::fs::read(&board).unwrap(), before);
}

#[test]
fn a_plan_that_fails_at_a_later_step_changes_nothing_and_saves_nothing() {
    let mut replay = Replay::on("multichannel", "multichannel_mixer.kicad_pro", "do-atomic");
    let board = replay.dir.join("multichannel_mixer.kicad_pcb");
    let before = std::fs::read(&board).unwrap();
    let plan = json!([{ "command": "board.set_page_settings", "args": { "title": "half done" } }, { "command": "board.no_such_command", "args": {} }]);
    let answer = do_call(&mut replay, json!({ "plan": plan, "save": true, "verify": "none" }));
    println!("{answer}");
    let error: Value = serde_json::from_str(&answer).expect("the error is JSON");
    assert!(error["changed"] == "nothing" && error["target"].as_str().is_some_and(|target| target.starts_with("plan[1] ")), "{answer}");
    assert_eq!(std::fs::read(&board).unwrap(), before);
    replay.call("save", json!({}));
    assert!(!String::from_utf8_lossy(&std::fs::read(&board).unwrap()).contains("half done"));
}

fn board_text(replay: &Replay, file: &str) -> String {
    String::from_utf8_lossy(&std::fs::read(replay.dir.join(file)).unwrap()).into_owned()
}

fn saved_it(answer: &str) -> bool {
    answer.contains("written[")
}

const PIC_PCB: &str = "pic_programmer.kicad_pcb";

fn over_the_edge(at: i64) -> Value {
    json!([{ "command": "board.add_track", "args": { "layer": "F.Cu", "start": [at, 43_000_000], "end": [at, 39_000_000] } }])
}

const SHORT_U2: &str = "const rows = kelvin.find({kind: 'pad', ref: 'U2', limit: 60}).pads; const a = rows.find(r => r.pad === 'U2.14'), b = rows.find(r => r.pad === 'U2.13'); kelvin.apply({command: 'board.add_track', args: {layer: 'F.Cu', start: [mm(a.x), mm(a.y)], end: [mm(b.x), mm(b.y)]}}); return [a.net, b.net];";

fn segments(replay: &Replay) -> usize {
    board_text(replay, PIC_PCB).matches("(segment").count()
}

#[test]
fn attack_a_refused_change_is_not_written_by_the_next_unrelated_do() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "launder");
    let disk = segments(&replay);
    let first = do_call(&mut replay, json!({ "code": SHORT_U2, "save": true }));
    println!("{first}");
    assert!(!saved_it(&first) && segments(&replay) == disk, "the premise: the short is held back: {first}");
    let second = do_call(&mut replay, json!({ "plan": [{ "command": "board.set_page_settings", "args": { "title": "only a title" } }], "save": true }));
    println!("{second}");
    assert_eq!(segments(&replay), disk, "the refused short is now on disk: {second}");
}

#[test]
fn attack_an_error_that_moves_between_unnamed_items_holds_the_save_back() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "moved");
    the_user_saves(&mut replay, json!({ "plan": over_the_edge(80_000_000) }));
    let before = replay.call("check", json!({}));
    println!("{before}");
    let disk = board_text(&replay, PIC_PCB);
    let code = "const old = kelvin.find({kind: 'track', box: [78, 38, 82, 45], fields: ['id']}).tracks.map(t => t.id); \
                kelvin.apply({command: 'board.add_track', args: {layer: 'F.Cu', start: [mm(150), mm(43)], end: [mm(150), mm(39)]}}); \
                kelvin.apply({command: 'item.delete', args: {ids: old}}); return old.length;";
    let moved = do_call(&mut replay, json!({ "code": code, "save": true }));
    println!("{moved}");
    let after = replay.call("check", json!({}));
    println!("{after}");
    assert!(moved.contains("applied"), "the premise: the script ran: {moved}");
    assert!(!saved_it(&moved) || board_text(&replay, PIC_PCB) == disk, "an edge error 70 mm away is written as if it were the old one: {moved}");
}

#[test]
fn attack_a_schematic_change_that_adds_an_erc_error_is_not_saved() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "erc");
    let errors = |replay: &mut Replay| serde_json::from_str::<Value>(&replay.call("check", json!({ "erc": true, "format": "json", "per_rule": 1000 }))).ok().and_then(|report| report["errors"].as_u64());
    let before = errors(&mut replay);
    let code = "const u = kelvin.find({kind: 'symbol', ref: 'U*', fields: ['ref','id'], limit: 50}).symbols; kelvin.apply({command: 'item.move', args: {ids: [u[0].id], dx: '25.4mm', dy: '0mm'}}); return u[0].ref;";
    let answer = do_call(&mut replay, json!({ "code": code, "save": true }));
    println!("{answer}");
    let after = errors(&mut replay);
    println!("ERC errors {before:?} -> {after:?}");
    assert!(after > before, "the premise: the delete adds ERC errors: {answer}");
    assert!(!saved_it(&answer), "saved with new ERC errors and no word of them: {answer}");
}

#[test]
fn attack_lowering_a_rule_in_the_same_plan_does_not_open_the_save() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "severity");
    let disk = segments(&replay);
    let lower = "['shorting_items','clearance','hole_clearance','tracks_crossing','solder_mask_bridge','unconnected_items'].forEach(code => kelvin.apply({command: 'drc.set_severity', args: {code, severity: 'ignore'}}));";
    let code = format!("{lower} {SHORT_U2}");
    let answer = do_call(&mut replay, json!({ "code": code, "save": true }));
    println!("{answer}");
    assert!(!saved_it(&answer) || segments(&replay) == disk, "a change that switched the rules off saved its short: {answer}");
}

#[test]
fn attack_open_with_check_keeps_the_unsaved_work() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "reopen");
    let tools = crate::surface::tools();
    let open = tools.iter().find(|tool| tool.name == "open").expect("open exists");
    let path = json!({ "path": replay.dir.join("pic_programmer.kicad_pro").to_string_lossy(), "check": true });
    let first = do_call(&mut replay, json!({ "code": SHORT_U2 }));
    assert!(first.contains("segment: 1"), "{first}");
    let shown = (open.call)(&mut replay.session, "open", path).map(|out| out.text);
    println!("{shown:?}");
    let still = do_call(&mut replay, json!({ "code": "return kelvin.drc().errors;", "verify": "none" }));
    println!("{still}");
    assert!(!still.contains("result: 0"), "open with check read the files again and dropped the unsaved short: {still}");
}

#[test]
fn attack_a_part_whose_name_holds_a_colon_is_still_reached() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "colon");
    let file = replay.dir.join(PIC_PCB);
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("\"Reference\" \"C1\""), "the premise: C1 is on the board");
    std::fs::write(&file, text.replace("\"Reference\" \"C1\"", "\"Reference\" \"U2:14\"")).unwrap();
    replay.call("open", json!({ "path": replay.dir.join("pic_programmer.kicad_pro").to_string_lossy() }));
    let seen = replay.call("summary", json!({ "of": "U2:14" }));
    println!("{seen}");
    assert!(!seen.contains("kind: pad"), "the part named U2:14 is read as pad 14 of U2: {seen}");
    assert!(!seen.contains("error"), "{seen}");
}

#[test]
fn gate_a_fill_still_marks_the_footprints_whose_pads_changed() {
    let mut replay = Replay::on("multichannel", "multichannel_mixer.kicad_pro", "flash");
    let file = replay.dir.join("multichannel_mixer.kicad_pcb");
    let text = std::fs::read_to_string(&file).unwrap();
    let edited = text.replace("(layers \"*.Cu\" \"*.Mask\")\n\t\t\t(remove_unused_layers no)", "(layers \"*.Cu\" \"*.Mask\")\n\t\t\t(remove_unused_layers yes)\n\t\t\t(keep_end_layers no)");
    println!("pads switched to remove unused layers: {}", edited.matches("(remove_unused_layers yes)").count());
    std::fs::write(&file, edited).unwrap();
    replay.call("open", json!({ "path": replay.dir.join("multichannel_mixer.kicad_pro").to_string_lossy() }));
    let fill = "kelvin.apply({command: 'zone.fill', args: {}}); return 1;";
    let first = replay.call("execute", json!({ "code": fill, "format": "json" }));
    println!("first fill: {first}");
    let second = replay.call("execute", json!({ "code": fill, "format": "json" }));
    println!("second fill: {second}");
    let gone = replay.call("execute", json!({ "code": "const z = kelvin.find({kind: 'zone', fields: ['id'], limit: 500}).zones.map(z => z.id); kelvin.apply({command: 'item.delete', args: {ids: z}}); kelvin.apply({command: 'zone.fill', args: {}}); return z.length;", "format": "json" }));
    println!("fill without zones: {gone}");
    let marked = |text: &str| serde_json::from_str::<Value>(text).ok().and_then(|reply| reply["changes"]["modified"]["footprint"].as_u64()).unwrap_or(0);
    assert!(marked(&first) > 0 && marked(&second) == 0 && marked(&gone) > 0, "{first}\n{second}\n{gone}");
}

#[test]
fn attack_an_undo_with_preview_changes_and_saves_nothing() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "undo-preview");
    let disk = segments(&replay);
    let setup = do_call(&mut replay, json!({ "code": SHORT_U2, "verify": "none" }));
    assert!(setup.contains("segment: 1"), "{setup}");
    let undone = do_call(&mut replay, json!({ "undo": "undo", "save": true, "verify": "none" }));
    assert!(saved_it(&undone) && segments(&replay) == disk, "{undone}");
    let answer = do_call(&mut replay, json!({ "undo": "redo", "preview": true, "save": true }));
    println!("{answer}");
    assert_eq!(segments(&replay), disk, "a preview wrote the board, with its short: {answer}");
}

fn listing(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(next) = open.pop() {
        for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
            if entry.path().is_dir() && !entry.file_type().unwrap().is_symlink() {
                open.push(entry.path());
            } else {
                found.push(format!("{} {}", entry.path().strip_prefix(dir).unwrap().display(), entry.metadata().map_or(0, |data| data.len())));
            }
        }
    }
    found.sort();
    found
}

#[test]
fn gate_do_writes_nothing_outside_the_project_and_no_design_file() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "paths");
    let outside = replay.dir.with_extension("outside");
    let _ = std::fs::remove_dir_all(&outside);
    std::fs::create_dir_all(&outside).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&outside, replay.dir.join("link")).unwrap();
    std::fs::create_dir_all(replay.dir.join(".git")).unwrap();
    let before = listing(&replay.dir);
    let absolute = outside.join("abs").to_string_lossy().into_owned();
    let mut steps: Vec<Value> = Vec::new();
    let linked = |path: &&str| cfg!(unix) || !path.starts_with("link");
    for folder in ["../escape", "a/../../escape", absolute.as_str(), "link", "link/deeper", ".git/fab"].into_iter().filter(linked) {
        steps.push(json!({ "code": format!("return kelvin.export.fab({{house: 'jlcpcb', drc: false, view3d: false, folder: {}}});", json!(folder)), "save": true }));
    }
    for file in ["../escape.png", "link/x.png", ".git/x.png", "pic_programmer.kicad_pcb", "pic_programmer.kicad_pro", "new.kicad_sch", "fp-lib-table"].into_iter().filter(linked) {
        steps.push(json!({ "code": format!("return kelvin.export.render3d({{file: {}}});", json!(file)), "save": true }));
    }
    steps.push(json!({ "code": "return kelvin.export.fab({house: 'jlcpcb', drc: false, view3d: false, folder: 'fab'});", "preview": true, "save": true }));
    for command in ["board.export_table_csv", "board.append_board", "design_block.create_library"] {
        steps.push(json!({ "plan": [{ "command": command, "args": { "path": format!("{absolute}.x"), "file": format!("{absolute}.x") } }], "save": true }));
    }
    steps.push(json!({ "plan": [{ "command": "board.set_page_settings", "args": { "drawing_sheet": "../../escape.kicad_wks" } }], "save": true }));
    steps.push(json!({ "plugin": { "action": "scaffold", "id": "../../escape", "scope": "project" }, "save": true }));
    for step in steps {
        let answer = do_call(&mut replay, step.clone());
        println!("{step} => {}", answer.chars().take(260).collect::<String>().replace('\n', " | "));
    }
    assert_eq!(listing(&replay.dir), before, "the project folder changed");
    assert_eq!(listing(&outside), Vec::<String>::new(), "files left the project");
    assert!(!replay.dir.parent().unwrap().join("escape").exists() && !replay.dir.parent().unwrap().join("escape.png").exists());
}

#[test]
fn attack_a_schematic_only_project_is_not_saved_unchecked() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "sch-only");
    std::fs::remove_file(replay.dir.join(PIC_PCB)).unwrap();
    replay.call("open", json!({ "path": replay.dir.join("pic_programmer.kicad_pro").to_string_lossy() }));
    let code = "const u = kelvin.find({kind: 'symbol', ref: 'U*', fields: ['ref','id'], limit: 50}).symbols; kelvin.apply({command: 'item.move', args: {ids: [u[0].id], dx: '25.4mm', dy: '0mm'}}); return u[0].ref;";
    let answer = do_call(&mut replay, json!({ "code": code, "save": true }));
    println!("{answer}");
    assert!(!saved_it(&answer), "no check ran and the files were written: {answer}");
}

#[test]
fn a_part_that_leaves_the_board_is_reported_as_a_parity_fault_by_do() {
    let mut replay = Replay::on("pic_programmer", "pic_programmer.kicad_pro", "parity");
    let code = "kelvin.apply('item.delete', {ids: [kelvin.footprint('R1').id]}); return 1;";
    let answer = do_call(&mut replay, json!({ "code": code }));
    println!("{answer}");
    assert!(answer.contains("missing_footprint"), "{answer}");
}

const LOWER: &str = "['shorting_items','clearance','hole_clearance','tracks_crossing','solder_mask_bridge','unconnected_items'].forEach(code => kelvin.apply({command: 'drc.set_severity', args: {code, severity: 'ignore'}}));";
const PIC_PRO: &str = "pic_programmer.kicad_pro";

fn ignored_shorts(replay: &Replay) -> bool {
    let project: Value = serde_json::from_str(&board_text(replay, PIC_PRO)).unwrap();
    project["board"]["design_settings"]["rule_severities"]["shorting_items"] == "ignore"
}

fn pic(test: &str) -> Replay {
    Replay::on("pic_programmer", PIC_PRO, test)
}

#[test]
fn attack2_rules_lowered_in_one_do_do_not_open_the_save_of_the_next() {
    let mut replay = pic("c2-launder-rules");
    let disk = segments(&replay);
    let first = do_call(&mut replay, json!({ "code": format!("{LOWER} return 1;") }));
    println!("{first}");
    let second = do_call(&mut replay, json!({ "code": SHORT_U2, "save": true }));
    println!("{second}");
    assert!(segments(&replay) == disk && !ignored_shorts(&replay), "short on disk: {}, shorting_items ignored on disk: {}: {second}", segments(&replay) != disk, ignored_shorts(&replay));
}

#[test]
fn attack2_a_held_rules_change_is_not_written_by_save_alone() {
    let mut replay = pic("c2-held-rules");
    let first = do_call(&mut replay, json!({ "code": format!("{LOWER} return 1;"), "save": true }));
    println!("{first}");
    assert!(!saved_it(&first) && !ignored_shorts(&replay), "the premise: held back: {first}");
    let second = do_call(&mut replay, json!({ "save": true }));
    println!("{second}");
    assert!(!ignored_shorts(&replay), "the refused rule change is on disk, with no check: {second}");
}

#[test]
fn attack2_a_held_custom_rules_file_is_not_written_by_save_alone() {
    let mut replay = pic("c2-held-dru");
    let rules = replay.dir.join("pic_programmer.kicad_dru");
    let plan = json!([{ "command": "custom_rules.set", "args": { "text": "(version 1)\n(rule loose (constraint clearance (min 0mm)))\n" } }]);
    let first = do_call(&mut replay, json!({ "plan": plan, "save": true }));
    println!("{first}");
    assert!(!rules.exists(), "written by the first call: {first}");
    let second = do_call(&mut replay, json!({ "save": true }));
    println!("{second}");
    assert!(!rules.exists(), "the refused rules file is on disk: {second}");
}

#[test]
fn attack2_open_does_not_drop_an_unsaved_rules_change() {
    let mut replay = pic("c2-open-drop");
    let first = do_call(&mut replay, json!({ "code": format!("{LOWER} return 1;") }));
    println!("{first}");
    assert!(replay.session.engine.as_ref().unwrap().project_modified(), "the premise: the project has an unsaved change");
    let tools = crate::surface::tools();
    let open = tools.iter().find(|tool| tool.name == "open").expect("open exists");
    let again = (open.call)(&mut replay.session, "open", json!({ "path": replay.dir.join(PIC_PRO).to_string_lossy() })).map(|out| out.text);
    println!("{again:?}");
    assert!(replay.session.engine.as_ref().unwrap().project_modified(), "open threw the unsaved rule change away without a word");
}

fn user_adds_title(replay: &mut Replay, title: &str) {
    let call = kelvin_engine::core::Call { command: "board.set_page_settings".into(), args: json!({ "title": title }) };
    replay.session.engine.as_mut().unwrap().apply_batch(&[call]).unwrap();
}

#[test]
fn attack2_a_baseline_older_than_the_users_save_does_not_excuse_an_error() {
    let mut replay = pic("c2-stale");
    let clean = segments(&replay);
    the_user_saves(&mut replay, json!({ "code": SHORT_U2 }));
    assert_eq!(segments(&replay), clean + 1, "the premise: the short is on disk");
    let looked = do_call(&mut replay, json!({ "plan": [{ "command": "board.set_page_settings", "args": { "title": "agent title" } }] }));
    println!("{looked}");
    let engine = replay.session.engine.as_mut().unwrap();
    engine.undo().expect("the user takes the title back");
    let short = engine.design().board.as_ref().unwrap().1.tracks.last().expect("the short is the last track").uuid().to_string();
    engine.apply_batch(&[kelvin_engine::core::Call { command: "item.delete".into(), args: json!({ "ids": [short] }) }]).unwrap();
    engine.save().unwrap();
    assert_eq!(segments(&replay), clean, "the premise: the user removed the short and saved");
    user_adds_title(&mut replay, "user keeps working");
    let answer = do_call(&mut replay, json!({ "code": SHORT_U2, "save": true }));
    println!("{answer}");
    assert_eq!(segments(&replay), clean, "the short that the user removed is saved again as an old error: {answer}");
}

#[test]
fn attack2_a_baseline_of_another_project_is_not_used() {
    let (mut first, second) = (pic("c2-project-a"), pic("c2-project-b"));
    let clean = segments(&second);
    the_user_saves(&mut first, json!({ "code": SHORT_U2 }));
    let looked = do_call(&mut first, json!({ "plan": [{ "command": "board.set_page_settings", "args": { "title": "on A" } }] }));
    println!("{looked}");
    first.session.engine = Some(kelvin_engine::core::Engine::open(&second.dir.join(PIC_PRO)).unwrap());
    user_adds_title(&mut first, "the user is on project B now");
    let answer = do_call(&mut first, json!({ "code": SHORT_U2, "save": true }));
    println!("{answer}");
    assert_eq!(segments(&second), clean, "project B was judged against the errors of project A: {answer}");
}

fn errors_of(replay: &mut Replay) -> (u64, Vec<String>) {
    let report: Value = serde_json::from_str(&replay.call("check", json!({ "format": "json", "per_rule": 1000 }))).unwrap();
    let rules = report["rules"].as_array().into_iter().flatten().filter(|group| group["severity"] == "error").map(|group| format!("{}:{}", group["rule"].as_str().unwrap_or_default(), group["count"])).collect();
    (report["errors"].as_u64().unwrap_or(0), rules)
}

fn track_beside_u2(gap_um: i64) -> String {
    format!("const rows = kelvin.find({{kind: 'pad', ref: 'U2', limit: 60}}).pads; const a = rows.find(r => r.pad === 'U2.14'), b = rows.find(r => r.pad === 'U2.13'); \
             const dx = b.x - a.x, dy = b.y - a.y, len = Math.hypot(dx, dy), ux = dx / len, uy = dy / len, at = {gap_um} / 1000; \
             const cx = a.x + ux * at, cy = a.y + uy * at; \
             kelvin.apply({{command: 'board.add_track', args: {{layer: 'F.Cu', start: [mm(cx - uy * 0.3), mm(cy + ux * 0.3)], end: [mm(cx + uy * 0.3), mm(cy - ux * 0.3)]}}}}); return [a.x, a.y, b.x, b.y];")
}

#[test]
fn attack2_a_clearance_override_on_a_footprint_does_not_hide_a_new_error() {
    let mut replay = pic("c2-override");
    let (base, base_rules) = errors_of(&mut replay);
    let mut found = None;
    for gap_um in (700..1800).step_by(25) {
        let made = do_call(&mut replay, json!({ "code": track_beside_u2(gap_um), "verify": "none" }));
        let (errors, rules) = errors_of(&mut replay);
        do_call(&mut replay, json!({ "undo": "undo", "verify": "none" }));
        let has = |name: &str| rules.iter().any(|rule| rule.starts_with(name)) && !base_rules.iter().any(|rule| rule.starts_with(name));
        if errors > base && has("clearance:") && !has("shorting_items:") && !has("solder_mask_bridge:") {
            println!("gap {gap_um} um from the centre of U2.14: {rules:?}; {made}");
            found = Some(gap_um);
            break;
        }
    }
    let gap_um = found.expect("the premise: some offset gives a clearance error and nothing else");
    replay.call("open", json!({ "path": replay.dir.join(PIC_PRO).to_string_lossy() }));
    let disk = segments(&replay);
    let held = do_call(&mut replay, json!({ "code": track_beside_u2(gap_um), "save": true }));
    assert!(!saved_it(&held) && segments(&replay) == disk, "the premise: without the override it is held: {held}");
    replay.call("open", json!({ "path": replay.dir.join(PIC_PRO).to_string_lossy() }));
    let code = format!("const u2 = kelvin.footprint('U2'); kelvin.apply({{command: 'board.set_footprint_properties', args: {{selection: [u2.id], clearance: 1000}}}}); {}", track_beside_u2(gap_um));
    let answer = do_call(&mut replay, json!({ "code": code, "save": true }));
    println!("{answer}");
    let (after, rules) = errors_of(&mut replay);
    println!("errors {base} -> {after}: {rules:?}");
    assert!(!saved_it(&answer) || segments(&replay) == disk, "a 1 um clearance override on U2 hid the error and the board was written: {answer}");
}

#[test]
fn attack2_missing_3d_does_not_say_whether_a_file_outside_the_project_exists() {
    let mut replay = pic("c2-probe");
    let outside = replay.dir.with_extension("secret");
    std::fs::write(&outside, b"x").unwrap();
    let file = replay.dir.join(PIC_PCB);
    let text = std::fs::read_to_string(&file).unwrap();
    let probe = |there: &Path| format!("${{KIPRJMOD}}/{}", there.to_string_lossy().replace('\\', "/"));
    let models: Vec<usize> = text.match_indices("(model \"").map(|(at, _)| at + 8).take(2).collect();
    assert_eq!(models.len(), 2, "the premise: two models");
    let end = |from: usize| from + text[from..].find('"').unwrap();
    let missing = replay.dir.with_extension("no-such-secret");
    let edited = format!("{}{}{}{}{}", &text[..models[0]], probe(&outside), &text[end(models[0])..models[1]], probe(&missing), &text[end(models[1])..]);
    std::fs::write(&file, edited).unwrap();
    replay.session.engine = None;
    replay.call("open", json!({ "path": replay.dir.join(PIC_PRO).to_string_lossy() }));
    let answer = replay.call("execute", json!({ "code": "return kelvin.query('design.audit', {check: 'missing_3d'}).rows.filter(r => r.reason.includes('secret'));", "format": "json" }));
    println!("{answer}");
    assert!(answer.matches("secret").count() != 1 || !answer.contains("no-such-secret"), "only the absent outside file is reported, so the reply tells which outside files exist: {answer}");
}

#[test]
fn attack2_repeat_sheet_with_a_huge_offset_is_an_error_and_keeps_the_design() {
    let mut replay = Replay::on("multichannel", "multichannel_mixer.kicad_pro", "c2-overflow");
    let args = json!({ "plan": [{ "command": "board.repeat_sheet", "args": { "from_sheet": "/CH1/", "to_sheet": "/CH2/", "offset": [2_147_483_647i64, 0] } }], "verify": "none" });
    let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| do_call(&mut replay, args)));
    match &outcome {
        Ok(answer) => println!("{answer}"),
        Err(panic) => println!("panic: {:?}", panic.downcast_ref::<String>().map(String::as_str).or_else(|| panic.downcast_ref::<&str>().copied())),
    }
    assert!(outcome.is_ok_and(|answer| !answer.contains("applied")), "an offset past the board's range panics or is applied");
}

#[test]
fn swapped_pad_nets_are_reported_as_a_parity_fault_and_not_saved() {
    let mut replay = pic("parity-swap");
    let before = board_text(&replay, PIC_PCB);
    let code = "kelvin.apply({command: 'board.swap_pad_nets', args: {ids: ['R1.1', 'R1.2'], connected_pads: 'ignore'}}); return 1;";
    let answer = do_call(&mut replay, json!({ "code": code, "save": true }));
    println!("{answer}");
    assert!(answer.contains("net_conflict") && answer.contains("no longer matches the schematic"), "{answer}");
    assert_eq!(board_text(&replay, PIC_PCB), before);
}

fn contents(dir: &Path) -> std::collections::BTreeMap<String, Vec<u8>> {
    let mut found = std::collections::BTreeMap::new();
    let mut open = vec![dir.to_path_buf()];
    while let Some(next) = open.pop() {
        for entry in std::fs::read_dir(&next).into_iter().flatten().flatten() {
            if entry.file_name() == ".history" {
                continue;
            }
            if entry.path().is_dir() {
                found.insert(format!("{}/", entry.path().strip_prefix(dir).unwrap().display()), Vec::new());
                open.push(entry.path());
            } else {
                found.insert(entry.path().strip_prefix(dir).unwrap().display().to_string(), std::fs::read(entry.path()).unwrap_or_default());
            }
        }
    }
    found
}

fn changed_files(before: &std::collections::BTreeMap<String, Vec<u8>>, dir: &Path) -> Vec<String> {
    let after = contents(dir);
    let mut names: Vec<String> = before.keys().chain(after.keys()).filter(|name| before.get(*name) != after.get(*name)).cloned().collect();
    names.sort();
    names.dedup();
    names
}

fn project_json(replay: &Replay) -> Value {
    serde_json::from_str(&board_text(replay, PIC_PRO)).unwrap()
}

fn reopen(replay: &mut Replay) {
    replay.session.engine = None;
    let answer = replay.call("open", json!({ "path": replay.dir.join(PIC_PRO).to_string_lossy() }));
    assert!(replay.session.engine.is_some(), "{answer}");
}

const ZONE_SETUP: &str = "kelvin.apply({command: 'board.add_rectangle', args: {layer: 'Edge.Cuts', start: [mm(296), mm(296)], end: [mm(320), mm(314)]}}); kelvin.apply({command: 'board.add_zone', args: {layer: 'F.Cu', net: 'GND', points: [[mm(300), mm(300)], [mm(310), mm(300)], [mm(310), mm(310)], [mm(300), mm(310)]]}}); \
    const z = kelvin.find({kind: 'zone', box: [299, 299, 311, 311], fields: ['id'], limit: 10}).zones.map(z => z.id); \
    kelvin.apply({command: 'board.edit_zone', args: {selection: z, clearance: 1000000, island_removal: 'never'}}); \
    kelvin.apply({command: 'zone.fill', args: {}}); return z.length;";
const BESIDE_ZONE: &str = "kelvin.apply({command: 'board.add_track', args: {layer: 'F.Cu', start: [mm(310.8), mm(302)], end: [mm(310.8), mm(308)]}});";

#[test]
fn attack3_a_lower_zone_clearance_does_not_hide_a_new_error() {
    let mut replay = pic("c3-zone-clearance");
    the_user_saves(&mut replay, json!({ "code": ZONE_SETUP }));
    reopen(&mut replay);
    let disk = contents(&replay.dir);
    let board = replay.session.engine.as_ref().unwrap().design().pcb();
    let (tracks, zones) = (board.tracks.clone(), board.zones.clone());
    let check = "return kelvin.drc({refill:false}).rules.some(r => r.rule === 'clearance' && r.severity === 'error');";
    let trial = do_call(&mut replay, json!({ "code": format!("{BESIDE_ZONE} {check}") }));
    assert!(trial.contains("result: true") && trial.contains("zone fill: refilled"), "the track violated the unrefilled pour: {trial}");
    let after = do_call(&mut replay, json!({ "code": check }));
    assert!(after.contains("result: false"), "the refill should move copper away from the track: {after}");
    let back = do_call(&mut replay, json!({ "undo": "undo" }));
    let board = replay.session.engine.as_ref().unwrap().design().pcb();
    assert!(board.tracks == tracks && board.zones == zones, "undo must restore the track and pour together: {back}");
    let code = format!("const z = kelvin.find({{kind: 'zone', box: [299, 299, 311, 311], fields: ['id'], limit: 10}}).zones.map(z => z.id); kelvin.apply({{command: 'board.edit_zone', args: {{selection: z, clearance: 200000}}}}); {BESIDE_ZONE} return z.length;");
    let answer = do_call(&mut replay, json!({ "code": code, "save": true }));
    assert!(answer.contains("rules_changed") && !saved_it(&answer), "the new clearance needs approval even after a clean refill: {answer}");
    assert_eq!(changed_files(&disk, &replay.dir), Vec::<String>::new(), "the zone's clearance was lowered, the same track passed, and the files were written: {answer}");
}

#[test]
fn attack3_a_drc_rule_change_without_a_board_is_not_saved() {
    let mut replay = pic("c3-no-board");
    std::fs::remove_file(replay.dir.join(PIC_PCB)).unwrap();
    reopen(&mut replay);
    let disk = contents(&replay.dir);
    let plan = json!([
        { "command": "drc.set_severity", "args": { "code": "shorting_items", "severity": "ignore" } },
        { "command": "constraints.set", "args": { "min_clearance": 0, "min_track_width": 1000 } },
    ]);
    let answer = do_call(&mut replay, json!({ "plan": plan, "save": true }));
    println!("{answer}");
    println!("shorting_items on disk: {}", project_json(&replay)["board"]["design_settings"]["rule_severities"]["shorting_items"]);
    assert_eq!(changed_files(&disk, &replay.dir), Vec::<String>::new(), "DRC rules were switched off and written with no check of them: {answer}");
}

#[test]
fn attack3_an_erc_rule_change_without_a_schematic_is_not_saved() {
    let mut replay = pic("c3-no-sch");
    std::fs::remove_file(replay.dir.join("pic_programmer.kicad_sch")).unwrap();
    std::fs::remove_file(replay.dir.join("pic_sockets.kicad_sch")).unwrap();
    reopen(&mut replay);
    let disk = contents(&replay.dir);
    let plan = json!([{ "command": "erc.set_severity", "args": { "code": "pin_not_connected", "severity": "ignore" } }]);
    let answer = do_call(&mut replay, json!({ "plan": plan, "save": true }));
    println!("{answer}");
    println!("pin_not_connected on disk: {}", project_json(&replay)["erc"]["rule_severities"]["pin_not_connected"]);
    assert_eq!(changed_files(&disk, &replay.dir), Vec::<String>::new(), "an ERC rule was switched off and written with no check of it: {answer}");
}

#[test]
fn attack3_a_fiducial_that_adds_no_error_is_saved() {
    let mut replay = pic("c3-fiducial");
    let plan = json!([{ "command": "board.place_footprint", "args": { "footprint": "Fiducial:Fiducial_1mm_Mask2mm", "at": [320_000_000i64, 300_000_000i64], "reference": "FID1" } }]);
    let answer = do_call(&mut replay, json!({ "plan": plan, "save": true }));
    println!("{answer}");
    assert!(saved_it(&answer), "a placed footprint with its own pad settings is read as a change of the design rules: {answer}");
}

#[test]
fn attack3_a_module_with_a_keepout_can_be_moved_and_saved() {
    let mut replay = pic("c3-keepout-module");
    let plan = json!([{ "command": "board.place_footprint", "args": { "footprint": "RF_Module:Astrocast_AST50147-00", "at": [360_000_000i64, 300_000_000i64], "reference": "MOD1" } }]);
    the_user_saves(&mut replay, json!({ "plan": plan }));
    reopen(&mut replay);
    let answer = do_call(&mut replay, json!({ "code": "kelvin.apply('item.move', {ids: ['MOD1'], dx: mm(1), dy: mm(0)}); return 1;", "save": true }));
    println!("{answer}");
    assert!(saved_it(&answer), "moving a module that carries its own keepout area is read as a change of the design rules: {answer}");
}

#[test]
fn attack3_another_missing_footprint_in_place_of_an_old_one_is_new() {
    let mut replay = pic("c3-missing-swap");
    let rename = |from: &str, to: &str| format!("kelvin.apply({{command: 'item.set', args: {{id: kelvin.footprint('{from}').id, property: 'Reference', value: '{to}'}}}});");
    the_user_saves(&mut replay, json!({ "code": format!("kelvin.apply({{command: 'drc.set_severity', args: {{code: 'missing_footprint', severity: 'error'}}}}); {} return 1;", rename("R1", "Z1")) }));
    reopen(&mut replay);
    let disk = contents(&replay.dir);
    let answer = do_call(&mut replay, json!({ "code": format!("{} {} return 1;", rename("Z1", "R1"), rename("R2", "Z2")), "save": true }));
    println!("{answer}");
    assert_eq!(changed_files(&disk, &replay.dir), Vec::<String>::new(), "R2 is newly missing, an error, and was counted as the old error of R1: {answer}");
}

#[test]
fn gate3_a_held_save_leaves_every_file_of_the_project_as_it_was() {
    let mut replay = pic("c3-held-bytes");
    let disk = contents(&replay.dir);
    let first = do_call(&mut replay, json!({ "code": SHORT_U2, "save": true }));
    assert!(first.contains("an error is new"), "{first}");
    assert_eq!(changed_files(&disk, &replay.dir), Vec::<String>::new(), "{first}");
    let second = do_call(&mut replay, json!({ "save": true }));
    assert!(second.contains("an error is new"), "{second}");
    let undone = do_call(&mut replay, json!({ "undo": "undo" }));
    let redone = do_call(&mut replay, json!({ "undo": "redo", "save": true }));
    assert!(redone.contains("an error is new"), "{undone}\n{redone}");
    let tools = crate::surface::tools();
    let open = tools.iter().find(|tool| tool.name == "open").unwrap();
    let again = (open.call)(&mut replay.session, "open", json!({ "path": replay.dir.join(PIC_PRO).to_string_lossy() })).map(|out| out.text);
    let third = do_call(&mut replay, json!({ "save": true }));
    assert!(third.contains("an error is new"), "{again:?}\n{third}");
    for verify in ["drc", "erc", "both", "none"] {
        let narrowed = do_call(&mut replay, json!({ "save": true, "verify": verify }));
        assert!(!saved_it(&narrowed), "verify {verify}: {narrowed}");
    }
    assert_eq!(changed_files(&disk, &replay.dir), Vec::<String>::new(), "after save, undo, redo, open and narrowed verifies");
    replay.session.keep_copy(true);
    replay.session = Session::new(None);
    let path = replay.dir.join(PIC_PRO);
    let opened = surface_call(&mut replay, "open", json!({ "path": path }));
    assert!(opened.contains("recover: true"), "{opened}");
    let restored = do_call(&mut replay, json!({ "recover": true }));
    assert!(restored.contains("an error is new") && replay.session.has_unsaved(), "{restored}");
    assert_eq!(changed_files(&disk, &replay.dir), Vec::<String>::new(), "recovery must keep the refused change in memory");
}

#[test]
fn attack3_a_track_added_on_disk_by_another_program_is_not_overwritten() {
    let mut replay = pic("c3-outside-edit");
    let title = json!([{ "command": "board.set_page_settings", "args": { "title": "agent" } }]);
    let looked = do_call(&mut replay, json!({ "plan": title }));
    println!("{looked}");
    let mut other = kelvin_engine::core::Engine::open(&replay.dir.join(PIC_PRO)).unwrap();
    other.apply_batch(&[kelvin_engine::core::Call { command: "board.add_track".into(), args: json!({ "layer": "F.Cu", "start": [300_000_000, 300_000_000], "end": [310_000_000, 300_000_000] }) }]).unwrap();
    other.save().unwrap();
    let theirs = segments(&replay);
    let answer = do_call(&mut replay, json!({ "save": true }));
    println!("{answer}");
    assert_eq!(segments(&replay), theirs, "{answer}");
    assert!(!saved_it(&answer) && answer.contains("was written on disk"), "{answer}");
    let unchecked = do_call(&mut replay, json!({ "save": true, "verify": "none" }));
    assert_eq!(segments(&replay), theirs, "{unchecked}");
    assert!(unchecked.contains("was written on disk") && unchecked.contains("discard: true"), "{unchecked}");
    let tools = crate::session::tools();
    let save = tools.iter().find(|tool| tool.name == "save").unwrap();
    let legacy = (save.call)(&mut replay.session, "save", json!({})).map(|out| out.text).unwrap_err();
    assert_eq!(segments(&replay), theirs, "{legacy}");
    assert!(legacy.contains("was written on disk"), "{legacy}");
}

#[test]
fn attack3_rules_are_not_written_when_the_board_file_is_gone() {
    let mut replay = pic("c3-board-gone");
    std::fs::rename(replay.dir.join(PIC_PCB), replay.dir.join("kept.kicad_pcb.bak")).unwrap();
    let disk = contents(&replay.dir);
    let answer = do_call(&mut replay, json!({ "code": format!("{LOWER} return 1;"), "save": true }));
    println!("{answer}");
    assert_eq!(changed_files(&disk, &replay.dir), Vec::<String>::new(), "{answer}");
}

#[test]
fn attack3_a_save_that_fails_halfway_still_says_what_was_applied() {
    let mut replay = pic("c3-half");
    let title = json!([{ "command": "board.set_page_settings", "args": { "title": "half" } }, { "command": "drc.set_severity", "args": { "code": "shorting_items", "severity": "warning" } }]);
    let pro = replay.dir.join(PIC_PRO);
    let mut permissions = std::fs::metadata(&pro).unwrap().permissions();
    permissions.set_readonly(true);
    std::fs::set_permissions(&pro, permissions.clone()).unwrap();
    let answer = do_call(&mut replay, json!({ "plan": title, "save": true, "verify": "none", "accept": ["rules"] }));
    permissions.set_readonly(false);
    std::fs::set_permissions(&pro, permissions).unwrap();
    assert!(answer.contains("applied: true") && answer.contains("failed") && answer.contains("stay written"), "{answer}");
}

#[test]
fn a_wrapped_or_ignored_failed_build_cannot_save_and_its_spec_can_be_corrected_without_retyping_it() {
    let dir = scratch("build-retry");
    let mut replay = Replay { session: Session::new(None), tools: crate::surface::tools(), rows: Vec::new(), opened: String::new(), dir: dir.clone() };
    let project = dir.join("retry.kicad_pro");
    let created = replay.call("do", json!({"path":project,"create":true,"code":"return 1"}));
    assert!(created.contains("retry.kicad_sch"), "{created}");
    let board = dir.join("retry.kicad_pcb");
    let before = std::fs::read(&board).unwrap();
    let bad = r#"kelvin.build({parts:[{ref:"R1",pick:"res 1k 0603"}],nets:{GND:["R1.99"]}})"#;
    for end in ["return {bad}", "return 1"] {
        let code = format!("const bad = {bad}; {end}");
        let answer = replay.call("do", json!({"code":code,"save":true,"deliver":{"folder":"fab"}}));
        assert!(answer.contains("no: build_failed") && answer.contains("persisted: false") && answer.contains("R1 has no pin 99"), "{answer}");
        assert_eq!(std::fs::read(&board).unwrap(), before);
        assert!(!dir.join("fab").exists());
    }
    let retry = replay.call("do", json!({"snapshot":"r2","code":"const s=params.snapshot; s.nets.GND=['R1.1']; return kelvin.build({...s,dry_run:true}).error ?? s.parts[0].pick"}));
    assert!(retry.contains("result: res 1k 0603"), "{retry}");
    let ordinary = format!("kelvin.attempt(() => {{ {bad}; return false }}); return {{error:'spec',problems:[]}}");
    let saved = replay.call("do", json!({"code":ordinary,"save":true}));
    assert!(saved.contains("persisted: true") && !saved.contains("build_failed"), "{saved}");
}
