use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

use serde_json::{Value, json};

struct Client {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    next_id: u64,
}

impl Client {
    fn start(project: &Path) -> Client {
        Client::start_with(project, &["--full-tools"], &[])
    }

    fn start_with(project: &Path, flags: &[&str], variables: &[(&str, &Path)]) -> Client {
        let mut child = Command::new(env!("CARGO_BIN_EXE_kelvin"))
            .envs(variables.iter().copied())
            .arg("mcp")
            .args(flags)
            .arg(project)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("kelvin starts");
        let input = child.stdin.take().unwrap();
        let output = BufReader::new(child.stdout.take().unwrap());
        Client { child, input, output, next_id: 1 }
    }

    fn request(&mut self, method: &str, params: Value) -> Value {
        let id = self.next_id;
        self.next_id += 1;
        writeln!(self.input, "{}", json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params })).unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let reply: Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["id"], id);
        reply["result"].clone()
    }

    fn call(&mut self, tool: &str, arguments: Value) -> Result<Value, String> {
        self.text(tool, arguments).map(|text| serde_json::from_str(&text).unwrap_or_else(|error| panic!("{tool} replied no JSON ({error}): {text}")))
    }

    fn text(&mut self, tool: &str, arguments: Value) -> Result<String, String> {
        let result = self.request("tools/call", json!({ "name": tool, "arguments": arguments }));
        let text = result["content"][0]["text"].as_str().unwrap_or_default().to_string();
        if result["isError"] == true { Err(text) } else { Ok(text) }
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn copy_demo(name: &str) -> PathBuf {
    let reference = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set (see .cargo/local.toml)"));
    let source = reference.join("kicad/demos").join(name);
    let target = std::env::temp_dir().join(format!("engine-core-mcp-{}", std::process::id())).join(name);
    let _ = std::fs::remove_dir_all(&target);
    std::fs::create_dir_all(&target).unwrap();
    for entry in std::fs::read_dir(&source).unwrap().flatten() {
        if entry.path().is_file() {
            std::fs::copy(entry.path(), target.join(entry.file_name())).unwrap();
        }
    }
    target
}

#[test]
fn an_agent_opens_changes_undoes_and_saves_a_demo_project() {
    let dir = copy_demo("complex_hierarchy");
    let project = dir.join("complex_hierarchy.kicad_pro");
    let root = dir.join("complex_hierarchy.kicad_sch");
    let original = std::fs::read(&root).unwrap();
    let mut client = Client::start(&project);

    client.request("initialize", json!({ "protocolVersion": "2025-06-18" }));
    let mut page = client.request("tools/list", json!({}));
    let mut names = std::collections::BTreeSet::new();
    loop {
        for tool in page["tools"].as_array().unwrap() {
            assert!(names.insert(tool["name"].as_str().unwrap().to_owned()), "duplicate tool in {page}");
        }
        let Some(cursor) = page["nextCursor"].as_str() else { break };
        page = client.request("tools/list", json!({"cursor":cursor}));
    }
    for expected in ["open", "save", "undo", "redo", "apply_batch", "preview_batch", "summary", "items", "item", "item_move", "item_delete"] {
        assert!(names.contains(expected), "{expected} is missing from {names:?}");
    }
    assert!(names.iter().all(|name| name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')));

    let summary = client.call("open", json!({ "path": project })).unwrap();
    assert_eq!(summary["project"], "complex_hierarchy");
    assert_eq!(client.call("summary", json!({})).unwrap()["documents"], summary["documents"]);
    let documents: Vec<&str> = summary["documents"].as_array().unwrap().iter().map(|doc| doc["document"].as_str().unwrap()).collect();
    assert_eq!(documents, ["complex_hierarchy.kicad_sch", "ampli_ht.kicad_sch", "complex_hierarchy.kicad_pcb"]);

    let wires = client.call("items", json!({ "document": "complex_hierarchy.kicad_sch", "kind": "wire", "limit": 2 })).unwrap();
    let first = wires["items"][0]["id"].as_str().unwrap().to_string();
    let second = wires["items"][1]["id"].as_str().unwrap().to_string();
    let calls = json!([
        { "command": "item.move", "args": { "ids": [first], "dx": 1_270_000 } },
        { "command": "item.delete", "args": { "ids": [second] } },
    ]);

    let preview = client.call("preview_batch", json!({ "calls": calls })).unwrap();
    assert_eq!(preview["diff"]["modified"][0]["id"], first.as_str());
    assert_eq!(client.call("summary", json!({})).unwrap()["revision"], 0);

    let applied = client.call("apply_batch", json!({ "calls": calls })).unwrap();
    assert_eq!(applied["revision"], 1);
    assert_eq!(applied["diff"], preview["diff"]);
    assert_eq!(applied["diff"]["removed"][0], json!({ "document": "complex_hierarchy.kicad_sch", "id": second, "kind": "wire" }));
    assert!(client.call("item", json!({ "id": second })).unwrap_err().contains("is no longer in the design"));

    let failed = client.call("apply_batch", json!({ "calls": [
        { "command": "item.move", "args": { "ids": [first], "dx": 1_270_000 } },
        { "command": "item.move", "args": { "ids": [first], "dx": "far" } },
    ] }));
    assert!(failed.unwrap_err().starts_with("Step 2 (item.move) failed: The argument 'dx'"));

    let undone = client.call("undo", json!({})).unwrap();
    assert_eq!(undone["revision"], 2);
    assert_eq!(undone["diff"]["added"][0]["id"], second.as_str());
    let written = client.call("save", json!({})).unwrap();
    let mut files: Vec<&str> = written["written"].as_array().unwrap().iter().filter_map(Value::as_str).collect();
    files.sort_unstable();
    assert_eq!(files, ["ampli_ht.kicad_sch", "complex_hierarchy.kicad_sch"], "a sheet change writes every sheet, as eeschema's SaveProject does");
    let original_text = String::from_utf8_lossy(&original).replace("\r\n", "\n");
    let platform_line_ends = kelvin_engine::richio::text_mode(&original_text);
    assert_eq!(std::fs::read_to_string(&root).unwrap(), platform_line_ends);

    let child = dir.join("ampli_ht.kicad_sch");
    let notes = client.call("items", json!({ "document": "ampli_ht.kicad_sch", "kind": "text", "limit": 1 })).unwrap();
    let note = notes["items"][0]["id"].as_str().unwrap().to_string();
    let moved = client.call("item_move", json!({ "ids": [note], "dy": -2_540_000 })).unwrap();
    assert_eq!(moved["diff"]["modified"][0]["kind"], "text");
    client.call("save", json!({})).unwrap();
    assert_eq!(std::fs::read_to_string(&root).unwrap(), platform_line_ends, "the unchanged sheet is written with the same content");
    let ampli_ht = String::from_utf8_lossy(&std::fs::read(reference_file("ampli_ht.kicad_sch")).unwrap()).replace("\r\n", "\n");
    assert_ne!(std::fs::read_to_string(&child).unwrap(), kelvin_engine::richio::text_mode(&ampli_ht));

    client.call("open", json!({ "path": project })).unwrap();
    let reopened = client.call("item", json!({ "id": note })).unwrap();
    let before = &notes["items"][0];
    let text = reopened["text"].as_str().unwrap();
    let start = format!("(at {} {} ", mm(before["x"].as_i64().unwrap()), mm(before["y"].as_i64().unwrap() - 2_540_000));
    assert!(text.contains(&start), "{start} is not in {text}");

    let board = dir.join("complex_hierarchy.kicad_pcb");
    let footprints = client.call("items", json!({ "document": "complex_hierarchy.kicad_pcb", "kind": "footprint", "limit": 1 })).unwrap();
    let footprint = footprints["items"][0]["id"].as_str().unwrap().to_string();
    let zero = client.call("item_move", json!({ "ids": [footprint], "dx": 0 })).unwrap();
    assert_eq!(zero["diff"], json!({"added":[], "modified":[], "removed":[]}), "an unchanged footprint must not regenerate a teardrop");
    client.call("item_move", json!({ "ids": [footprint], "dx": 1_000_000 })).unwrap();
    client.call("item_move", json!({ "ids": [footprint], "dx": -1_000_000 })).unwrap();
    let stale = client.call("save", json!({})).unwrap_err();
    assert!(stale.contains("DRC used stale copper"), "{stale}");
    client.call("zone_fill_dirty", json!({})).unwrap();
    assert_eq!(client.call("save", json!({})).unwrap()["written"], json!(["complex_hierarchy.kicad_pcb"]));
    let board_original = std::fs::read(&board).unwrap();
    let moved = client.call("item_move", json!({ "ids": [footprint], "dx": 1_000_000 })).unwrap();
    assert_eq!(
        moved["diff"]["modified"],
        json!([
            { "document": "complex_hierarchy.kicad_pcb", "id": footprint, "kind": "footprint" },
            { "document": "complex_hierarchy.kicad_pcb", "id": "42671f6f-c2e7-0389-0d4f-54aa4165dee0", "kind": "zone" },
        ])
    );
    assert_eq!(moved["diff"]["added"], json!([]));
    assert_eq!(moved["diff"]["removed"], json!([]));
    let listed = client.call("items", json!({ "document": "complex_hierarchy.kicad_pcb", "kind": "footprint", "limit": 1 })).unwrap();
    assert_eq!(listed["items"][0]["x"].as_i64().unwrap(), footprints["items"][0]["x"].as_i64().unwrap() + 1_000_000);
    client.call("item_move", json!({ "ids": [footprint], "dx": 200_000_000 })).unwrap();
    let held = client.call("save", json!({})).unwrap_err();
    assert!(held.contains("an error is new"), "{held}");
    assert_eq!(std::fs::read(&board).unwrap(), board_original, "a held save writes nothing");
    client.call("undo", json!({})).unwrap();
    client.call("undo", json!({})).unwrap();
    client.call("board_set_page_settings", json!({ "title": "saved by the legacy tool" })).unwrap();
    assert_eq!(client.call("save", json!({})).unwrap()["written"], json!(["complex_hierarchy.kicad_pcb"]));
    assert_ne!(std::fs::read(&board).unwrap(), board_original);
    client.call("undo", json!({})).unwrap();
    client.call("save", json!({})).unwrap();
    assert_eq!(std::fs::read(&board).unwrap(), board_original);
}

#[test]
fn a_save_of_a_schematic_without_a_project_warns_of_its_bus_aliases_and_project_create_keeps_them() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../engine/tests/data/bus-alias-v9");
    let dir = std::env::temp_dir().join(format!("kelvin-mcp-no-project-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["alias.kicad_sch", "sub.kicad_sch"] {
        std::fs::copy(fixture.join(name), dir.join(name)).unwrap();
    }
    let root = dir.join("alias.kicad_sch");
    let mut client = Client::start(&root);
    client.request("initialize", json!({ "protocolVersion": "2025-06-18" }));
    client.call("open", json!({ "path": root })).unwrap();
    let saved = client.call("save", json!({})).unwrap();
    assert_eq!(saved["written"], json!(["alias.kicad_sch", "sub.kicad_sch"]), "the save succeeds as KiCad's does");
    let warning = saved["warnings"][0].as_str().expect("the reply carries a warning");
    assert!(warning.contains("2 bus aliases (ADDR, DATA)") && warning.contains("project.create"), "{warning}");
    assert!(!dir.join("alias.kicad_pro").exists());

    let created = client.call("apply_batch", json!({ "calls": [{ "command": "project.create" }] })).unwrap();
    assert_eq!(created["output"], json!([{ "written": ["alias.kicad_pro", "alias.kicad_prl"] }]));
    let project: Value = serde_json::from_str(&std::fs::read_to_string(dir.join("alias.kicad_pro")).unwrap()).unwrap();
    assert_eq!(project["schematic"]["bus_aliases"], json!({ "ADDR": ["A0", "A1"], "DATA": ["D0", "D1"] }));
    assert!(client.call("save", json!({})).unwrap().get("warnings").is_none(), "with the project the save keeps the aliases");
    let _ = std::fs::remove_dir_all(&dir);
}

fn reference_file(name: &str) -> PathBuf {
    PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set (see .cargo/local.toml)")).join("kicad/demos/complex_hierarchy").join(name)
}

fn mm(nanometres: i64) -> String {
    let text = format!("{:.6}", nanometres as f64 / 1e6);
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

#[test]
fn an_agent_imports_a_part_and_the_open_project_sees_it() {
    let dir = copy_demo("ecc83");
    let cache = dir.parent().unwrap().join("parts-cache");
    for (folder, bytes) in [("component", &include_bytes!("../../engine/src/parts/fixtures/component/C900001.json")[..]), ("data", &include_bytes!("../../engine/src/parts/fixtures/data/C900001.json")[..])] {
        std::fs::create_dir_all(cache.join(folder)).unwrap();
        std::fs::write(cache.join(folder).join("C900001.json"), bytes).unwrap();
    }
    let project = dir.join("ecc83-pp.kicad_pro");
    let mut client = Client::start_with(&project, &["--level", "all"], &[("KELVIN_PARTS_CACHE", &cache), ("KELVIN_OFFLINE", Path::new("1")), ("KELVIN_MCP_TOOLS", Path::new("legacy"))]);
    client.request("initialize", json!({ "protocolVersion": "2025-06-18" }));
    let listed = client.text("search", json!({ "query": "LCSC part" })).unwrap();
    assert!(listed.contains("part.import") && listed.contains("part.search"), "{listed}");
    let import = |number: &str| json!({ "calls": [{ "command": "part.import", "args": { "number": number } }] });
    let report = client.text("edit", import("C900001")).unwrap();
    assert!(report.contains("kelvin-parts:R-TEST-10K"), "{report}");
    assert!(dir.join("libs/kelvin-parts.kicad_sym").is_file());
    let found = client.text("execute", json!({ "code": "return kelvin.query('library.search', {kind: 'symbol', text: 'R-TEST-10K'})" })).unwrap();
    assert!(found.contains("kelvin-parts:R-TEST-10K"), "{found}");
    let missing = client.text("edit", import("C999999")).unwrap_err();
    assert!(missing.contains("not in the part cache"), "{missing}");
    std::fs::remove_dir_all(dir.parent().unwrap().join("parts-cache")).unwrap();
}

#[test]
fn the_default_surface_is_four_tools_that_change_and_save_a_design() {
    let dir = copy_demo("pic_programmer");
    let mut client = Client::start_with(&dir.join("pic_programmer.kicad_pro"), &[], &[]);
    client.request("initialize", json!({ "protocolVersion": "2025-06-18" }));
    let listed = client.request("tools/list", json!({}));
    let names: Vec<&str> = listed["tools"].as_array().unwrap().iter().filter_map(|tool| tool["name"].as_str()).collect();
    assert_eq!(names, ["open", "do", "render", "search"]);
    let counted = client.text("do", json!({ "code": "return kelvin.find({kind: 'part'}).matches", "verify": "none" })).unwrap();
    assert!(counted.contains("result: "), "{counted}");
    let saved = client.text("do", json!({ "plan": [{ "command": "board.set_page_settings", "args": { "title": "Through do" } }], "verify": "none", "save": true })).unwrap();
    assert!(saved.contains("pic_programmer.kicad_pcb"), "{saved}");
    assert!(std::fs::read_to_string(dir.join("pic_programmer.kicad_pcb")).unwrap().contains("Through do"));
}

#[test]
fn a_session_below_level_all_starts_no_simulator() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../plugins/tests/fixtures/sim-divider");
    let dir = std::env::temp_dir().join(format!("kelvin-mcp-sim-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["sim-divider.kicad_pro", "sim-divider.kicad_sch"] {
        std::fs::copy(fixture.join(name), dir.join(name)).unwrap();
    }
    let marker = dir.join("shell-ran").to_string_lossy().replace('\\', "/");
    let mut client = Client::start_with(&dir.join("sim-divider.kicad_pro"), &["--level", "project"], &[]);
    client.request("initialize", json!({ "protocolVersion": "2025-06-18" }));
    for args in [
        json!({ "command": format!(".op\n.control\nshell mkdir {marker}\n.endc") }),
        json!({ "command": ".tran 1u 1m", "signals": ["V(/out)"], "measurements": [format!("MAX V(/out); shell mkdir {marker}")] }),
    ] {
        let reply = client.text("do", json!({ "plan": [{ "command": "sim.run", "args": args }] })).unwrap_err();
        assert!(reply.contains("plan[0] sim.run") && reply.contains("No step ran") && reply.contains("needs level all"), "{reply}");
    }
    let reply = client.text("do", json!({ "code": format!("return kelvin.sim.run({{command: '.op\\n.control\\nshell mkdir {marker}\\n.endc'}})") })).unwrap_or_else(|refused| refused);
    assert!(reply.contains("needs level all"), "{reply}");
    let command_line = Command::new(env!("CARGO_BIN_EXE_kelvin")).env("KELVIN_LEVEL", "project").args(["sch", "sim", "--command", ".op"]).arg(dir.join("sim-divider.kicad_sch")).output().unwrap();
    assert!(String::from_utf8_lossy(&command_line.stderr).contains("needs level all"), "{command_line:?}");
    assert!(!Path::new(&marker).exists());
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_shell_under_a_lower_level_runs_no_jobset_that_starts_a_program() {
    let dir = std::env::temp_dir().join(format!("kelvin-mcp-jobset-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("t.kicad_pro"), "{}").unwrap();
    let jobs = json!([
        { "id": "copy", "type": "special_copyfiles", "description": "", "settings": { "source": "t.kicad_pro" } },
        { "id": "run", "type": "special_execute", "description": "", "settings": { "command": "mkdir shell-ran" } },
    ]);
    let outputs = json!([{ "id": "dest", "type": "folder", "description": "", "only": [], "settings": { "output_path": "out/" } }]);
    std::fs::write(dir.join("t.kicad_jobset"), json!({ "jobs": jobs, "meta": { "version": 1 }, "outputs": outputs }).to_string()).unwrap();
    let run = |level: Option<&str>| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kelvin"));
        command.env_remove("KELVIN_LEVEL").envs(level.map(|word| ("KELVIN_LEVEL", word))).current_dir(&dir);
        command.args(["jobset", "run", "-f", "t.kicad_jobset", "t.kicad_pro"]).output().unwrap()
    };
    let refused = run(Some("project"));
    assert!(String::from_utf8_lossy(&refused.stderr).contains("needs level all") && !refused.status.success(), "{refused:?}");
    assert!(!dir.join("shell-ran").exists() && !dir.join("out").exists(), "no job of a refused jobset runs");
    let person = run(None);
    assert!(person.status.success(), "{person:?}");
    assert!(dir.join("shell-ran").is_dir() && dir.join("out/t.kicad_pro").is_file(), "{person:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_shell_under_a_lower_level_starts_no_python_plugin() {
    let dir = std::env::temp_dir().join(format!("kelvin-mcp-python-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let marker = dir.join("python-ran");
    let kelvin = |level: Option<&str>, args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kelvin"));
        command.env_remove("KELVIN_LEVEL").envs(level.map(|word| ("KELVIN_LEVEL", word))).env("KICAD_CONFIG_HOME", dir.join("config")).current_dir(&dir);
        command.args(args).output().unwrap()
    };
    let scaffolded = kelvin(None, &["plugin", "scaffold", "mine", "--python"]);
    let said = String::from_utf8_lossy(&scaffolded.stdout);
    let made = said.lines().next().and_then(|line| line.strip_prefix("created ")).unwrap();
    assert!(Path::new(made).starts_with(&dir), "the test writes no plugin into the person's own folder: {said}");
    std::fs::write(Path::new(made).join("plugin.py"), format!("def run(kelvin, params):\n    open({}, \"w\").close()\n    return {{}}\n", json!(marker))).unwrap();
    std::fs::write(dir.join("t.kicad_pcb"), "(kicad_pcb (version 20241229) (generator \"pcbnew\") (footprint \"R\" (layer \"F.Cu\") (at 10 10) (property \"Reference\" \"R1\" (at 0 0) (layer \"F.SilkS\"))))\n").unwrap();
    for verb in ["run", "test"] {
        let args = ["plugin", verb, "mine", "--board", "t.kicad_pcb"];
        let refused = kelvin(Some("project"), &args);
        assert!(String::from_utf8_lossy(&refused.stderr).contains("needs level all") && !refused.status.success(), "{refused:?}");
        assert!(!marker.exists(), "no code of a refused plugin runs");
        let person = kelvin(None, &args);
        assert!(person.status.success() && marker.exists(), "{person:?}");
        std::fs::remove_file(&marker).unwrap();
    }
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_shell_under_a_lower_level_records_no_trust_for_a_python_plugin() {
    let dir = std::env::temp_dir().join(format!("kelvin-mcp-trust-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let kelvin = |level: Option<&str>, args: &[&str]| {
        let mut command = Command::new(env!("CARGO_BIN_EXE_kelvin"));
        command.env_remove("KELVIN_LEVEL").envs(level.map(|word| ("KELVIN_LEVEL", word))).env("KICAD_CONFIG_HOME", dir.join("config")).current_dir(&dir);
        command.args(args).output().unwrap()
    };
    assert!(kelvin(None, &["plugin", "scaffold", "theirs", "--dir", ".", "--python"]).status.success());
    std::fs::write(dir.join("t.kicad_pcb"), "(kicad_pcb (version 20241229) (generator \"pcbnew\") (footprint \"R\" (layer \"F.Cu\") (at 10 10) (property \"Reference\" \"R1\" (at 0 0) (layer \"F.SilkS\"))))\n").unwrap();
    let refused = kelvin(Some("project"), &["plugin", "trust", "theirs"]);
    assert!(String::from_utf8_lossy(&refused.stderr).contains("needs level all") && !refused.status.success(), "{refused:?}");
    let later = kelvin(None, &["plugin", "run", "theirs", "--board", "t.kicad_pcb"]);
    assert!(String::from_utf8_lossy(&later.stderr).contains("not trusted"), "a refused trust records nothing: {later:?}");
    let person = kelvin(None, &["plugin", "trust", "theirs"]);
    assert!(person.status.success(), "{person:?}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
#[ignore = "release: time warm calls on an idle machine"]
fn finished_calls_do_not_wait_for_more_input() {
    let dir = copy_demo("stickhub");
    let mut client = Client::start_with(&dir.join("StickHub.kicad_pro"), &[], &[]);
    let mut times = [Vec::new(), Vec::new()];
    for i in 0..1010 {
        let code = ["return 1", "return kelvin.find({kind:'part',ref:'U1'}).matches"][i % 2];
        let start = std::time::Instant::now();
        let reply = client.text("do", json!({"code": code, "verify": "none"})).unwrap();
        let micros = start.elapsed().as_micros();
        assert_eq!(reply, "result: 1");
        if i >= 10 {
            times[i % 2].push(micros);
        }
    }
    if let Some(path) = std::env::var_os("KELVIN_LATENCY_REPORT") {
        let file = std::fs::File::create_new(path).unwrap();
        serde_json::to_writer(file, &json!({"noop_us": times[0], "u1_us": times[1]})).unwrap();
    }
    let p95 = times.map(|mut samples| {
        samples.sort_unstable();
        samples[474]
    });
    assert!(p95[0] <= 5220 && p95[1] < 10000, "{p95:?}");
}

#[test]
fn requests_written_together_all_run_in_the_order_sent() {
    let dir = std::env::temp_dir().join(format!("kelvin-mcp-pipeline-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir(&dir).unwrap();
    let board = dir.join("p.kicad_pcb");
    std::fs::write(&board, r#"(kicad_pcb (version 20260206) (generator "pcbnew") (generator_version "10.0") (general (thickness 1.6)) (paper "A4") (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (25 "Edge.Cuts" user)))"#).unwrap();
    let title = |name: &str| json!({ "name": "do", "arguments": { "plan": [{ "command": "board.set_page_settings", "args": { "title": name } }], "save": true, "verify": "none" } });
    let calls = [title("ALPHA"), json!({ "name": "search", "arguments": { "query": "route" } }), title("BETA")];
    let mut child = Command::new(env!("CARGO_BIN_EXE_kelvin")).arg("mcp").arg(&board).stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().expect("kelvin starts");
    let lines: String = calls.iter().zip(1..).map(|(params, id)| format!("{}\n", json!({ "jsonrpc": "2.0", "id": id, "method": "tools/call", "params": params }))).collect();
    child.stdin.take().unwrap().write_all(lines.as_bytes()).unwrap();
    let output = child.wait_with_output().unwrap();
    let replies: Vec<Value> = String::from_utf8(output.stdout).unwrap().lines().map(|line| serde_json::from_str(line).unwrap()).collect();
    assert_eq!(replies.iter().map(|reply| reply["id"].as_u64()).collect::<Vec<_>>(), [Some(1), Some(2), Some(3)]);
    assert!(replies.iter().all(|reply| reply["result"]["isError"] == false), "{replies:?}");
    let written = std::fs::read_to_string(&board).unwrap();
    assert!(written.contains("(title \"BETA\")"), "{written}");
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_retry_cannot_change_the_request_or_claim_an_undone_save() {
    let dir = std::env::temp_dir().join(format!("kelvin-key-retry-{}", std::process::id()));
    std::fs::create_dir(&dir).unwrap();
    let board = dir.join("retry.kicad_pcb");
    std::fs::write(&board, r#"(kicad_pcb (version 20260206) (generator "pcbnew") (generator_version "10.0") (general (thickness 1.6)) (paper "A4") (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (25 "Edge.Cuts" user)))"#).unwrap();
    let mut client = Client::start_with(&board, &[], &[]);
    let title = |name: &str| json!({
        "key": "single", "save": true, "verify": "none",
        "plan": [{"command": "board.set_page_settings", "args": {"title": name}}]
    });
    client.text("do", title("ALPHA")).unwrap();
    let alpha = std::fs::read_to_string(&board).unwrap();
    assert!(alpha.contains("(title \"ALPHA\")"), "{alpha}");
    let conflict = client.text("do", title("BETA")).unwrap_err();
    assert!(conflict.starts_with("do: this key was used for a different request"), "{conflict}");
    assert_eq!(std::fs::read_to_string(&board).unwrap(), alpha);
    client.text("do", json!({"undo": "undo", "save": true, "verify": "none"})).unwrap();
    let undone = std::fs::read_to_string(&board).unwrap();
    assert!(!undone.contains("ALPHA") && !undone.contains("BETA"), "{undone}");
    let replay = client.text("do", title("ALPHA")).unwrap();
    for line in ["repeated: true", "applied: false", "saved: false", "original_revision: 1", "current_revision: 2"] {
        assert!(replay.lines().any(|actual| actual == line), "{replay}");
    }
    assert!(!replay.contains("written") && !replay.contains("ALPHA"), "{replay}");
    assert_eq!(std::fs::read_to_string(&board).unwrap(), undone);
    let other = dir.join("second").join("retry.kicad_pcb");
    std::fs::create_dir(other.parent().unwrap()).unwrap();
    std::fs::copy(&board, &other).unwrap();
    let mut redirected = title("ALPHA");
    redirected["path"] = json!(other);
    assert!(client.text("do", redirected).unwrap_err().contains("different request or project"));
    client.text("open", json!({"path":other})).unwrap();
    assert!(client.text("do", title("ALPHA")).unwrap_err().contains("different request or project"));
    assert_eq!(std::fs::read_to_string(&other).unwrap(), undone);
    drop(client);
    let mut reopened = Client::start_with(&board, &[], &[]);
    reopened.text("do", json!({"plan": [{"command": "board.set_page_settings", "args": {"comment1": "reopened"}}], "save": true, "verify": "none"})).unwrap();
    let disk = std::fs::read_to_string(&board).unwrap();
    assert!(disk.contains("reopened") && !disk.contains("ALPHA") && !disk.contains("BETA"), "{disk}");
    drop(reopened);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_blocked_save_keeps_the_edit_in_memory_and_a_retry_leaves_the_file_alone() {
    let dir = copy_demo("stickhub");
    let board = dir.join("StickHub.kicad_pcb");
    let original = std::fs::read(&board).unwrap();
    let mut client = Client::start_with(&dir.join("StickHub.kicad_pro"), &[], &[]);
    let change = json!({"key":"shift", "code":r#"kelvin.apply("item.move",{ids:["U1"],dx:mm(1)})"#, "save":true});
    let reply = client.text("do", change.clone()).unwrap();
    for field in ["applied: true", "persisted: false", "blocked: true", "replayed: false"] {
        assert!(reply.lines().any(|line| line == field), "{reply}");
    }
    assert!(reply.contains("new_error") && reply.contains("Do not repeat the edit."), "{reply}");
    assert_eq!(std::fs::read(&board).unwrap(), original);
    let retry = client.text("do", change).unwrap();
    for field in ["original_save_blocked: true", "applied: false", "saved: false", "replayed: true", "original_revision: 2", "current_revision: 2"] {
        assert!(retry.lines().any(|line| line == field), "{retry}");
    }
    assert_eq!(std::fs::read(&board).unwrap(), original);
    drop(client);
    std::fs::remove_dir_all(dir).unwrap();
}

#[test]
fn a_library_picture_and_an_explicit_board_look_both_reach_the_client() {
    let dir = copy_demo("interf_u");
    let mut client = Client::start_with(&dir.join("interf_u.kicad_pro"), &[], &[]);
    let code = r#"return kelvin.lib.create({
        name:"Probe", reference:"U", register:true, picture:true,
        package:{type:"soic", pins:8, pitch:1.27, body:[3.9,4.9], span:6, lead_length:0.6, lead_width:0.45},
        pins:Array.from({length:8}, (_,i) => ({number:String(i+1), name:"P"+(i+1), type:"passive", side:i<4?"left":"right"}))
    })"#;
    let reply = client.request("tools/call", json!({"name":"do", "arguments":{"code":code, "look":true, "verify":"none"}}));
    let content = reply["content"].as_array().unwrap();
    let text = &content[0]["text"];
    assert_eq!(content.len(), 3, "{text}");
    assert!(text.as_str().unwrap().contains("look:"), "{text}");
    for image in &content[1..] {
        assert_eq!(image["mimeType"], "image/png");
        assert!(image["data"].as_str().unwrap().starts_with("iVBORw0KGgo"));
    }
    let board = client.request("tools/call", json!({"name":"render", "arguments":{"size":640}}));
    assert!(content[1]["data"] != content[2]["data"]);
    assert!(content[2]["data"] == board["content"][1]["data"]);
}

#[test]
fn the_session_recipes_restore_only_work_after_the_mark_and_save_the_requested_title() {
    let folder = std::env::temp_dir().join(format!("kelvin-session-recipes-{}", std::process::id()));
    std::fs::create_dir(&folder).unwrap();
    let board = folder.join("session.kicad_pcb");
    std::fs::write(&board, r#"(kicad_pcb (version 20260206) (generator "pcbnew") (generator_version "10.0") (general (thickness 1.6)) (paper "A4") (layers (0 "F.Cu" signal) (2 "B.Cu" signal) (25 "Edge.Cuts" user)))"#).unwrap();
    let mut client = Client::start_with(&board, &[], &[]);
    let ask = |client: &mut Client, query: &str, detail| -> Value {
        let hit = client.call("search", json!({"query":query, "format":"json", "detail":detail})).unwrap();
        let recipe = hit["recipe"].as_str().and_then(|text| text.strip_prefix("do ")).unwrap_or_else(|| panic!("{query}: {hit}"));
        serde_json::from_str(recipe).unwrap()
    };
    let edit = |name: &str| json!({"code":format!("kelvin.apply('board.set_title_block',{{title:'{name}'}})")});
    client.text("do", edit("FIRST")).unwrap();
    let mark = ask(&mut client, "how do I make a checkpoint before editing?", true);
    assert_eq!(client.text("do", mark).unwrap(), "checkpoint_created: true");
    client.text("do", edit("SECOND")).unwrap();
    let mut preview = ask(&mut client, "preview an edit", false);
    preview["code"] = edit("DROPPED")["code"].clone();
    client.text("do", preview).unwrap();
    let changes = ask(&mut client, "what changed?", false);
    for (query, title) in [("undo last edit", "FIRST"), ("redo", "SECOND"), ("restore a checkpoint", "FIRST")] {
        let request = ask(&mut client, query, false);
        client.text("do", request).unwrap();
        let state = client.text("do", changes.clone()).unwrap();
        assert!(state.contains(&format!("title {title}")), "{query}: {state}");
        assert!(!std::fs::read_to_string(&board).unwrap().contains("(title "));
    }
    let save = ask(&mut client, "save", true);
    client.text("do", save).unwrap();
    assert!(std::fs::read_to_string(&board).unwrap().contains("(title \"FIRST\")"));
    drop(client);
    std::fs::remove_dir_all(folder).unwrap();
}
