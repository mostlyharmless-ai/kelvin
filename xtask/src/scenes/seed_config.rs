use std::path::{Path, PathBuf};

pub fn apply_autosave(design: &Path) -> Result<(), String> {
    let mut schematics: Vec<PathBuf> = std::fs::read_dir(design)
        .map_err(|error| error.to_string())?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "kicad_sch"))
        .collect();
    schematics.sort();
    let source = schematics
        .first()
        .ok_or("the design copy holds no schematic")?
        .clone();
    let name = source
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut text = std::fs::read_to_string(&source)
        .map_err(|error| format!("{}: {error}", source.display()))?;
    text.push('\n');
    let autosave = design.join(format!("_autosave-{name}"));
    std::fs::write(&autosave, text).map_err(|error| format!("{}: {error}", autosave.display()))?;
    let saved = std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
    let copied = saved + std::time::Duration::from_secs(60);
    for (file, at) in [(&source, saved), (&autosave, copied)] {
        let handle = std::fs::File::options()
            .write(true)
            .open(file)
            .map_err(|error| error.to_string())?;
        let times = std::fs::FileTimes::new().set_modified(at).set_accessed(at);
        handle.set_times(times).map_err(|error| error.to_string())?;
    }
    Ok(())
}

fn entry(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub fn apply_recents(
    config: &Path,
    design: Option<&Path>,
    scratch: &Path,
    reference: &Path,
) -> Result<(), String> {
    let demos = reference.join("kicad").join("demos");
    let first = match design {
        Some(dir) => {
            super::run::project_file(dir).ok_or("the design copy holds no .kicad_pro")?
        }
        None => super::run::project_file(&demos.join("pic_programmer"))
            .ok_or("demos/pic_programmer holds no .kicad_pro")?,
    };
    let second = match design {
        Some(_) => {
            let dir = scratch.join("other");
            std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
            let file = dir.join("seeded-board.kicad_pro");
            std::fs::write(&file, "{}\n").map_err(|error| error.to_string())?;
            file
        }
        None => super::run::project_file(&demos.join("cm5_minima"))
            .ok_or("demos/cm5_minima holds no .kicad_pro")?,
    };
    let missing = scratch.join("gone").join("missing-board.kicad_pro");
    let settings_dir = config.join("10.0");
    std::fs::create_dir_all(&settings_dir).map_err(|error| error.to_string())?;
    let mut settings = kelvin_engine::settings::kicad_settings::new_kicad_settings();
    settings.values.base.params.system_file_history =
        vec![entry(&first), entry(&second), entry(&missing)];
    if !settings.save_to_file(Some(&settings_dir), false) {
        return Err(format!(
            "cannot write the recent-projects settings into {}",
            settings_dir.display()
        ));
    }
    Ok(())
}

pub fn apply_templates(reference: &Path) -> Result<Vec<(String, String)>, String> {
    let candidates = [reference.join("kicad").join("template"), crate::kicad_cli::stock().join("template")];
    for candidate in candidates {
        let usable = candidate.is_dir()
            && std::fs::read_dir(&candidate).is_ok_and(|entries| {
                entries.flatten().any(|entry| {
                    entry.path().is_dir() && entry.path().join("meta").is_dir()
                })
            });
        if usable {
            let name = kelvin_engine::project::env_vars::versioned_env_var_name("TEMPLATE_DIR");
            return Ok(vec![(name, candidate.to_string_lossy().into_owned())]);
        }
    }
    Err("no stock template folder with a meta folder was found".to_string())
}

pub fn apply_output(scratch: &Path, design: Option<&Path>) -> Result<(), String> {
    let dir = match design {
        Some(dir) => dir.join("out"),
        None => scratch.join("output"),
    };
    std::fs::create_dir_all(&dir).map_err(|error| error.to_string())
}
