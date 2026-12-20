use std::sync::Mutex;

use super::*;

fn schema_file() -> PathBuf {
    let path = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set (see .cargo/local.toml)")).join("kicad/api/schemas/api.v1.schema.json");
    assert!(path.is_file(), "the KiCad schema is at {path:?} under KELVIN_REF");
    path
}

fn write_plugin(root: &Path, folder: &str, manifest: &str) -> PathBuf {
    let directory = root.join(folder);
    fs::create_dir_all(&directory).expect("the plugin folder is created");
    fs::write(directory.join("plugin.json"), manifest).expect("the manifest is written");
    directory
}

fn manifest(identifier: &str, runtime: &str, actions: &str) -> String {
    format!(r#"{{ "identifier": "{identifier}", "name": "Test", "description": "A test plugin", "runtime": {{ "type": "{runtime}" }}, "actions": {actions} }}"#)
}

#[test]
fn a_scan_loads_what_kicad_loads() {
    let schema = schema_file();
    let root = crate::tests::scratch("scan");
    let exec_actions = r#"[
        { "identifier": "run", "name": "Run", "description": "Runs", "entrypoint": "run.cmd", "scopes": ["PCB", "schematic", "nowhere"], "args": ["a", 1, "b"], "show-button": true },
        { "identifier": "absolute", "name": "Abs", "description": "Absolute", "entrypoint": "/tools/run.exe" },
        { "identifier": "broken", "name": "Broken" }
    ]"#;
    write_plugin(&root, "a", &manifest("org.example.exec", "Exec", exec_actions));
    write_plugin(&root, "b/nested", &manifest("org.example.python", "python", r#"[{ "identifier": "py", "name": "Py", "description": "Python", "entrypoint": "main.py", "scopes": ["pcb"] }]"#));
    write_plugin(&root, "c", &manifest("org.example.exec", "exec", r#"[{ "identifier": "other", "name": "Other", "description": "Other", "entrypoint": "o.cmd", "scopes": ["pcb"] }]"#));
    write_plugin(&root, "d", "/* a comment */ { \"identifier\": \"x\" // short\n }");
    write_plugin(&root, "e", &manifest("bad", "exec", "[]"));
    write_plugin(&root, "f", "{ not json");
    write_plugin(&root, "g", &manifest("org.example.odd", "java", "[]").replace("\"runtime\": { \"type\": \"java\" }", "\"runtime\": 5"));

    let mut manager = PluginManager::new(&schema, Path::new("python"), &root.join("environments")).expect("the schema loads");
    manager.set_offline(false);
    let messages = manager.reload_plugins(&[root.clone()]);
    let strip = |message: &String| message.replace(root.to_str().expect("a path"), "<root>").replace('\\', "/");
    let messages: Vec<String> = messages.iter().map(strip).collect();
    assert_eq!(
        messages,
        [
            "Plugin '<root>/d/plugin.json': missing or invalid required keys: [json.exception.out_of_range.403] key 'name' not found",
            "Plugin '<root>/e/plugin.json': identifier 'bad' is invalid",
            "Plugin '<root>/f/plugin.json': plugin configuration file error: key must be a string at line 1 column 3",
            "Plugin '<root>/g/plugin.json': invalid plugin runtime: [json.exception.type_error.304] cannot use at() with number",
        ]
    );

    let identifiers: Vec<&str> = manager.plugins().map(|plugin| plugin.identifier.as_str()).collect();
    assert_eq!(identifiers, ["org.example.exec", "org.example.python"]);
    let exec = manager.plugin("org.example.exec").expect("the exec plugin loads");
    assert_eq!(exec.runtime, PluginRuntimeType::Exec);
    assert_eq!(exec.actions.len(), 1);
    let run = &exec.actions[0];
    assert_eq!((run.identifier.as_str(), run.args.as_slice(), run.show_button), ("org.example.exec.run", ["a".to_string(), "b".to_string()].as_slice(), true));
    assert_eq!(run.scopes, BTreeSet::from([PluginActionScope::Pcb, PluginActionScope::Schematic, PluginActionScope::Invalid]));
    assert!(manager.is_ready("org.example.exec"));
    assert!(!manager.is_ready("org.example.python"));
    let pcb: Vec<&str> = manager.get_actions_for_scope(PluginActionScope::Pcb).iter().map(|action| action.identifier.as_str()).collect();
    assert_eq!(pcb, ["org.example.exec.run"]);
    assert!(manager.get_action("org.example.python.py").is_some());
    assert!(manager.get_action("org.example.exec.other").is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_schema_violation_is_recorded_and_the_plugin_still_loads() {
    let schema = schema_file();
    let root = crate::tests::scratch("schema");
    write_plugin(&root, "a", &manifest("org.example.loose", "java", "[]"));
    let mut manager = PluginManager::new(&schema, Path::new("python"), &root.join("environments")).expect("the schema loads");
    assert!(manager.reload_plugins(&[root.clone()]).is_empty());
    let plugin = manager.plugin("org.example.loose").expect("the plugin loads as in KiCad");
    assert_eq!(plugin.runtime, PluginRuntimeType::Invalid);
    assert_eq!(plugin.schema_messages, ["invalid plugin configuration at '/runtime/type': instance not found in required enum"]);
    assert_eq!(plugin.error_message, "");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_exec_action_runs_with_the_socket_and_token() {
    let schema = schema_file();
    let root = crate::tests::scratch("invoke");
    let (name, script) = if cfg!(windows) {
        ("run.cmd", "@echo off\r\necho %KICAD_API_SOCKET% %KICAD_API_TOKEN% %1 %2 > out.txt\r\necho oops 1>&2\r\nexit /b 3\r\n")
    } else {
        ("run.sh", "#!/bin/sh\necho \"$KICAD_API_SOCKET $KICAD_API_TOKEN $1 $2\" > out.txt\necho oops >&2\nexit 3\n")
    };
    let directory = write_plugin(&root, "a", &manifest("org.example.exec", "exec", &format!(r#"[{{ "identifier": "run", "name": "Run", "description": "Runs", "entrypoint": "./sub/../{name}", "scopes": ["pcb"], "args": ["a", "b"] }}]"#)));
    fs::write(directory.join(name), script).expect("the script is written");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory.join(name), fs::Permissions::from_mode(0o755)).expect("the script is executable");
    }
    let mut manager = PluginManager::new(&schema, Path::new("python"), &root.join("environments")).expect("the schema loads");
    assert!(manager.reload_plugins(&[root.clone()]).is_empty());
    let reported = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reported);
    let handle = manager.invoke_action("org.example.exec.run", "ipc:///tmp/api.sock", "token-1", Arc::new(move |message| sink.lock().expect("the lock is free").push(message))).expect("the process starts");
    handle.join().expect("the watcher ends");
    assert_eq!(fs::read_to_string(directory.join("out.txt")).expect("the script wrote its output").trim(), "ipc:///tmp/api.sock token-1 a b");
    assert_eq!(*reported.lock().expect("the lock is free"), ["Plugin action 'Run': exited with code 3", "Plugin action 'Run': oops"]);
    assert!(manager.invoke_action("org.example.exec.missing", "", "", Arc::new(|_| {})).is_none());
    let _ = fs::remove_dir_all(&root);
}
