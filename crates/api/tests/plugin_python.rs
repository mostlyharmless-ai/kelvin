use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use kelvin_api::plugin::{PluginActionScope, PluginManager};

fn schema_file() -> PathBuf {
    let path = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set (see .cargo/local.toml)")).join("kicad/api/schemas/api.v1.schema.json");
    assert!(path.is_file(), "the KiCad schema is at {path:?} under KELVIN_REF");
    path
}

fn scratch(name: &str) -> PathBuf {
    let directory = std::env::temp_dir().join(format!("kelvin-python-{name}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&directory);
    fs::create_dir_all(&directory).expect("the scratch folder is created");
    directory
}

fn interpreter(root: &Path, name: &str) -> PathBuf {
    let path = root.join(if cfg!(windows) { format!("{name}.exe") } else { name.to_string() });
    fs::copy(env!("CARGO_BIN_EXE_fake_python"), &path).expect("the fake interpreter is copied");
    path
}

fn plugin(root: &Path, folder: &str, identifier: &str, requirements: Option<&str>) -> PathBuf {
    let directory = root.join("plugins").join(folder);
    fs::create_dir_all(&directory).expect("the plugin folder is created");
    let actions = r#"[{ "identifier": "run", "name": "Run", "description": "Runs", "entrypoint": "main.py", "scopes": ["pcb"] }]"#;
    fs::write(directory.join("plugin.json"), format!(r#"{{ "identifier": "{identifier}", "name": "Test", "description": "A plugin", "runtime": {{ "type": "python" }}, "actions": {actions} }}"#)).expect("the manifest is written");
    fs::write(directory.join("main.py"), "print('hello')\n").expect("the entrypoint is written");
    if let Some(requirements) = requirements {
        fs::write(directory.join("requirements.txt"), requirements).expect("the requirements are written");
    }
    directory
}

fn log(path: &Path) -> Vec<String> {
    fs::read_to_string(path.with_extension("log")).unwrap_or_default().lines().map(str::to_string).collect()
}

fn manager(root: &Path, python: &Path) -> PluginManager {
    let mut manager = PluginManager::new(&schema_file(), python, &root.join("environments")).expect("the schema loads");
    manager.set_offline(false);
    manager
}

#[test]
fn a_python_plugin_becomes_ready_after_its_environment_jobs() {
    let root = scratch("ready");
    let python = interpreter(&root, "python");
    let mut manager = manager(&root, &python);
    let directory = plugin(&root, "good", "org.example.python", Some("requests\n"));
    plugin(&root, "bad", "org.example.broken", Some("fail\n"));
    plugin(&root, "none", "org.example.norequirements", None);
    assert!(manager.reload_plugins(&[root.join("plugins")]).is_empty());
    assert!(!manager.is_ready("org.example.python"));
    assert!(manager.get_actions_for_scope(PluginActionScope::Pcb).is_empty());

    let messages = manager.run_jobs();
    assert_eq!(
        messages,
        [
            "Plugin 'org.example.broken': could not create plugin environment: ERROR: no matching distribution",
            "Plugin 'org.example.norequirements': requirements.txt could not be read",
        ]
    );
    assert!(manager.is_ready("org.example.python"));
    assert!(!manager.is_ready("org.example.broken"));
    assert!(!manager.is_ready("org.example.norequirements"));
    let ready: Vec<&str> = manager.get_actions_for_scope(PluginActionScope::Pcb).iter().map(|action| action.identifier.as_str()).collect();
    assert_eq!(ready, ["org.example.python.run"]);

    let environment = root.join("environments").join("org.example.python");
    let created = log(&python);
    assert!(created.contains(&format!("-m venv --system-site-packages {}", environment.display())), "{created:?}");
    let venv_python = environment.join(if cfg!(windows) { "Scripts/pythonw.exe" } else { "bin/python" });
    let installed = log(&venv_python);
    let requirements = directory.join("requirements.txt");
    assert_eq!(installed[0], "-m pip install --upgrade pip");
    assert_eq!(installed[1], format!("virtual {}", environment.display()));
    assert_eq!(
        installed[2],
        format!("-m pip install --no-input --isolated --only-binary :all: --require-virtualenv --exists-action i -r {}", requirements.display())
    );

    let reported = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reported);
    let handle = manager.invoke_action("org.example.python.run", "ipc:///tmp/kicad.sock", "token-7", Arc::new(move |message| sink.lock().expect("the lock is free").push(message))).expect("the process starts");
    handle.join().expect("the watcher ends");
    assert_eq!(*reported.lock().expect("the lock is free"), ["Plugin action 'Run': exited with code 4", "Plugin action 'Run': py-oops"]);
    let run = log(&venv_python);
    assert!(run.contains(&"socket ipc:///tmp/kicad.sock".to_string()), "{run:?}");
    assert!(run.contains(&directory.join("main.py").display().to_string()), "{run:?}");
    assert!(venv_python.with_extension("offline").is_file(), "a Python child of an offline run is told so, also under a cleared environment");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_changed_interpreter_makes_the_environment_again() {
    let root = scratch("stale");
    let first = interpreter(&root, "python-one");
    let second = interpreter(&root, "python-two");
    let mut manager = manager(&root, &first);
    plugin(&root, "good", "org.example.python", Some("requests\n"));
    manager.reload_plugins(&[root.join("plugins")]);
    assert!(manager.run_jobs().is_empty());
    assert!(manager.is_ready("org.example.python"));

    manager.handle_python_interpreter_changed(&first);
    assert!(manager.is_ready("org.example.python"));
    manager.handle_python_interpreter_changed(&second);
    assert!(!manager.is_ready("org.example.python"));
    assert!(manager.run_jobs().is_empty());
    assert!(manager.is_ready("org.example.python"));
    let environment = root.join("environments").join("org.example.python");
    assert!(log(&second).contains(&format!("-m venv --system-site-packages {}", environment.display())));
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_changed_interpreter_stops_the_running_job_and_makes_the_environment_again() {
    let root = scratch("cancel");
    let first = interpreter(&root, "python-one");
    let second = interpreter(&root, "python-two");
    let mut manager = manager(&root, &first);
    let directory = plugin(&root, "good", "org.example.python", Some("requests
"));
    fs::write(directory.join("slow.once"), "").expect("the marker is written");
    manager.reload_plugins(&[root.join("plugins")]);
    let runner = manager.start_jobs();

    let environment = root.join("environments").join("org.example.python");
    let venv_python = environment.join(if cfg!(windows) { "Scripts/pythonw.exe" } else { "bin/python" });
    let started = std::time::Instant::now();
    while !log(&venv_python).iter().any(|line| line.contains("--require-virtualenv")) {
        assert!(started.elapsed() < std::time::Duration::from_secs(60), "the install job does not start");
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    assert!(!manager.is_ready("org.example.python"));

    assert!(!manager.handle_python_interpreter_changed(&second));
    runner.join().expect("the runner ends");

    assert!(manager.take_messages().is_empty());
    assert!(manager.is_ready("org.example.python"));
    assert!(started.elapsed() < std::time::Duration::from_secs(100), "the job was not stopped");
    assert!(log(&second).contains(&format!("-m venv --system-site-packages {}", environment.display())));
    let _ = fs::remove_dir_all(&root);
}

#[test]
#[ignore = "needs a Python 3 that is on the PATH and a network for the pip upgrade"]
fn a_real_python_makes_the_environment_and_runs_the_entrypoint() {
    let root = scratch("real");
    let Some(python) = std::env::var_os("PATH").and_then(|paths| std::env::split_paths(&paths).map(|directory| directory.join(if cfg!(windows) { "python.exe" } else { "python3" })).find(|candidate| candidate.is_file())) else { return };
    let mut manager = manager(&root, &python);
    let directory = plugin(&root, "good", "org.example.python", Some(""));
    fs::write(directory.join("main.py"), "import sys
print('out')
sys.stderr.write('real-oops')
sys.exit(3)
").expect("the entrypoint is written");
    manager.reload_plugins(&[root.join("plugins")]);
    let messages = manager.run_jobs();
    assert!(messages.is_empty(), "{messages:?}");
    assert!(manager.is_ready("org.example.python"));

    let reported = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reported);
    let handle = manager.invoke_action("org.example.python.run", "", "", Arc::new(move |message| sink.lock().expect("the lock is free").push(message))).expect("the process starts");
    handle.join().expect("the watcher ends");
    assert_eq!(*reported.lock().expect("the lock is free"), ["Plugin action 'Run': exited with code 3", "Plugin action 'Run': real-oops"]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_action_of_a_plugin_that_is_not_ready_does_not_start() {
    let root = scratch("missing");
    let python = interpreter(&root, "python");
    let mut manager = manager(&root, &python);
    plugin(&root, "good", "org.example.python", Some("requests\n"));
    manager.reload_plugins(&[root.join("plugins")]);
    assert!(manager.invoke_action("org.example.python.run", "", "", Arc::new(|_| {})).is_none());
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn no_environment_job_starts_while_the_network_is_forbidden() {
    kelvin_engine::offline::forbid_network();
    let root = scratch("offline");
    let python = interpreter(&root, "python");
    let schema = schema_file();
    let mut manager = PluginManager::new(&schema, &python, &root.join("environments")).expect("the schema loads");
    let identifier = format!("org.{}.p{}", kelvin_engine::offline::SELF_TEST_HOST, std::process::id());
    plugin(&root, "net", &identifier, Some("requests\n"));
    manager.reload_plugins(&[root.join("plugins")]);
    let messages = manager.run_jobs();
    assert_eq!(log(&python), Vec::<String>::new(), "no process starts");
    assert_eq!(messages, [format!("Plugin '{identifier}': its Python environment is not made, {}", kelvin_engine::offline::REFUSAL)]);
    assert!(!manager.is_ready(&identifier));
    let refused = fs::read_to_string(std::env::temp_dir().join(kelvin_engine::offline::LOG_NAME)).expect("the refusal is recorded");
    assert!(refused.lines().any(|line| line.starts_with(&format!("pip {identifier} |"))), "{refused}");
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn an_action_that_prints_two_mebibytes_finishes() {
    let root = scratch("flood");
    let python = interpreter(&root, "python");
    let mut manager = manager(&root, &python);
    let directory = plugin(&root, "good", "org.example.python", Some("requests\n"));
    manager.reload_plugins(&[root.join("plugins")]);
    assert!(manager.run_jobs().is_empty());
    assert!(manager.is_ready("org.example.python"));
    fs::write(directory.join("main.py"), "flood\n").expect("the entrypoint is written");
    let reported = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reported);
    let handle = manager.invoke_action("org.example.python.run", "", "", Arc::new(move |message| sink.lock().expect("the lock is free").push(message))).expect("the process starts");
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        handle.join().expect("the watcher ends");
        let _ = sender.send(());
    });
    receiver.recv_timeout(std::time::Duration::from_secs(10)).expect("the action finishes within 10 seconds");
    let messages = reported.lock().expect("the lock is free");
    assert!(messages.iter().any(|message| message.contains("1048576 bytes not shown")), "the cut is marked");
    assert!(messages.iter().any(|message| message.len() > 1024 * 1024), "the first mebibyte is kept");
    let _ = fs::remove_dir_all(&root);
}

fn process_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        std::process::Command::new("kill").args(["-0", &pid.to_string()]).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).status().is_ok_and(|status| status.success())
    }
    #[cfg(windows)]
    {
        std::process::Command::new("tasklist").args(["/FI", &format!("PID eq {pid}"), "/NH"]).output().is_ok_and(|output| String::from_utf8_lossy(&output.stdout).contains(&pid.to_string()))
    }
}

#[test]
fn a_running_action_can_be_stopped() {
    let root = scratch("stop");
    let python = interpreter(&root, "python");
    let mut manager = manager(&root, &python);
    let directory = plugin(&root, "good", "org.example.python", Some("requests\n"));
    manager.reload_plugins(&[root.join("plugins")]);
    assert!(manager.run_jobs().is_empty());
    fs::write(directory.join("main.py"), "sleep\n").expect("the entrypoint is written");
    let reported = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&reported);
    let handle = manager.invoke_action("org.example.python.run", "", "", Arc::new(move |message| sink.lock().expect("the lock is free").push(message))).expect("the process starts");
    let read_pid = |name: &str| fs::read_to_string(directory.join(name)).ok().and_then(|text| text.trim().parse::<u32>().ok());
    let started = std::time::Instant::now();
    let mut parent = None;
    let mut child = None;
    while (parent.is_none() || child.is_none()) && started.elapsed() < std::time::Duration::from_secs(10) {
        parent = read_pid("parent.pid");
        child = read_pid("child.pid");
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let parent = parent.expect("the plugin process wrote its pid");
    let child = child.expect("the child process wrote its pid");
    handle.kill();
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        handle.join().expect("the watcher ends");
        let _ = sender.send(());
    });
    receiver.recv_timeout(std::time::Duration::from_secs(2)).expect("the watcher ends within 2 seconds of the stop");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
    while std::time::Instant::now() < deadline && (process_alive(parent) || process_alive(child)) {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    assert!(!process_alive(parent), "the plugin process ended");
    assert!(!process_alive(child), "the process the plugin started ended with it");
    assert_eq!(*reported.lock().expect("the lock is free"), ["Plugin action 'Run': stopped."]);
    let _ = fs::remove_dir_all(&root);
}

#[test]
fn a_failed_environment_step_clears_busy_so_a_reload_retries() {
    let root = scratch("retry");
    let python = interpreter(&root, "python");
    let mut manager = manager(&root, &python);
    let directory = plugin(&root, "broken", "org.example.broken", Some("fail\n"));
    manager.reload_plugins(&[root.join("plugins")]);
    assert_eq!(manager.run_jobs(), ["Plugin 'org.example.broken': could not create plugin environment: ERROR: no matching distribution"]);
    assert!(!manager.is_ready("org.example.broken"));
    fs::write(directory.join("requirements.txt"), "requests\n").expect("the requirements are fixed");
    manager.reload_plugins(&[root.join("plugins")]);
    assert!(manager.run_jobs().is_empty());
    assert!(manager.is_ready("org.example.broken"), "the reload retries the failed step");
    let _ = fs::remove_dir_all(&root);
}
