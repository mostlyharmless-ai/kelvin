use std::collections::BTreeMap;
use std::path::{Component, Path, PathBuf};

use serde_json::{Value, json};

use crate::pcb::layer::PcbLayerId;
use crate::project::archiver::{self, Report};
use crate::project::backup::{self, AutoBackup, BackupOutcome};
use crate::project::create::{self, new_project_file};
use crate::project::env_vars::Environment;
use crate::project::history::ManagerSettings;
use crate::project::lockfile::lock_path;
use crate::project::platform::LocalTime;
use crate::project::template::{Category, ProjectTemplate, TemplateFolders};
use crate::project::tree::{self, in_git_repository};

use super::{CommandError, Engine, refused};
use super::project_import_sch::SchematicFormat;
use super::project_pcm as pcm;
use super::args::{ArgDef, ArgKind, Args};

pub struct ProjectOpDef {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
    pub args: &'static [ArgDef],
    pub run: fn(&Args) -> Result<Value, CommandError>,
}

const PROJECT: ArgDef = ArgDef::new("project", ArgKind::Text, "The .kicad_pro file.").required();
const NEW_PATH: ArgDef = ArgDef::new("path", ArgKind::Text, "The new project file, such as /work/blinky.kicad_pro; the .kicad_pro ending may be left off. The file name is the project name.").required();
const CREATE_FOLDER: ArgDef = ArgDef::new("create_folder", ArgKind::Json, "A JSON boolean: true puts the project in a new folder of its name, such as /work/blinky/blinky.kicad_pro. Left out, false.").default("false");
const IMPORT_FORMATS: &[&str] = &["eagle", "cadstar", "pads", "altium", "easyeda", "easyedapro", "geda", "ltspice"];

pub static PROJECT_OPS: &[ProjectOpDef] = &[
    ProjectOpDef {
        name: "project.templates",
        title: "Project templates",
        description: "Lists the project templates as KiCad's template selector does: the user folder (KICAD_USER_TEMPLATE_DIR), \
                      the stock folder (KICAD10_TEMPLATE_DIR), an optional browsed folder, and the built-in default template; \
                      sorted by title with default first. A template is a folder with a meta/info.html file.",
        args: &[ArgDef::new("browsed", ArgKind::Text, "Another folder to scan for templates. Left out, only the user, stock and default templates.")],
        run: templates,
    },
    ProjectOpDef {
        name: "project.new",
        title: "New project",
        description: "Creates an empty project as KiCad's project manager does: the stock kicad.kicad_pro (or {} when KiCad's \
                      template folder is unknown), an empty schematic and an empty board. Returns the project file.",
        args: &[
            NEW_PATH,
            CREATE_FOLDER,
        ],
        run: new,
    },
    ProjectOpDef {
        name: "project.from_template",
        title: "New project from template",
        description: "Creates a project from a template folder with KiCad's rules: every file is copied, and the template's \
                      project name is replaced by the new name in file and folder names, except drawing sheets, legacy \
                      symbol libraries and the files of .pretty folders. Then the missing schematic and board are added. \
                      Refuses to overwrite files unless `overwrite` is true; the error lists them.",
        args: &[
            ArgDef::new("template", ArgKind::Text, "The template folder, as project.templates lists it.").required(),
            NEW_PATH,
            CREATE_FOLDER,
            ArgDef::new("overwrite", ArgKind::Json, "A JSON boolean: true replaces files that already exist; Undo does not restore them. Left out, false.").default("false"),
        ],
        run: from_template,
    },
    ProjectOpDef {
        name: "project.import",
        title: "Import project",
        description: "Imports a non-KiCad project into a new project as KiCad's project manager does. Format `eagle` reads the .sch and the .brd of the input's name: the schematic pages, the project symbol library <project>-eagle-import.kicad_sym, the board, and a footprint cache <project>-import-fps.pretty that the schematic's footprint fields and the board's footprints point to. Format `cadstar` reads the .csa of the input's name and format `pads` the PADS Logic schematic of the input's folder (the input itself, or the one that goes with a PADS PCB file); format `altium` reads one .SchDoc file with its sheet hierarchy; format `easyeda` reads an EasyEDA Std schematic (one page, or one sheet per schematic of the file); format `easyedapro` reads an EasyEDA Pro .epro or .zip project (one schematic, chosen by `sch_id` when there are several, with its sheets) and writes the project symbol library; all five write the schematic pages, and CADSTAR also its project library, text variables and bus aliases. Format `geda` reads a gEDA or Lepton-EDA schematic, board or .prj project. Both tables get their rows. Returns the files written and the import log (`log` as lines, `log_text` as one text).",
        args: &[
            ArgDef::new("format", ArgKind::Text, "The source format. ltspice is refused here; use project.import_schematic.").required().values(IMPORT_FORMATS),
            ArgDef::new("input", ArgKind::Text, "The .sch or .brd file of an Eagle project, the .csa file of a CADSTAR project, a PADS .asc or .txt file, an Altium .SchDoc file, an EasyEDA Std .json or .zip file, an EasyEDA Pro .epro or .zip file, or a gEDA .sch, .pcb or .prj file.").required(),
            NEW_PATH,
            CREATE_FOLDER,
            ArgDef::new("sch_id", ArgKind::Text, "Format easyedapro: the id of the schematic to import. Left out or \"\", the only one; with several, the error lists their ids. Other formats ignore it."),
        ],
        run: import,
    },
    ProjectOpDef {
        name: "project.import_schematic",
        title: "Import schematic into project",
        description: "Replaces the schematic of an existing project with a schematic imported from another application, as the schematic editor's File > Import > Non-KiCad Schematic does when a project is open: the root page takes the name <project>.kicad_sch, the pages, the symbol library of the format and the project's top-level sheet list are written, and the footprint fields stay as the loader made them. Pages of the old schematic with other names stay on disk, as after a save. Formats: eagle (.sch), cadstar (.csa), pads (a PADS Logic .asc or .txt file), altium (a .SchDoc file), easyeda (an EasyEDA Std .json or .zip file), easyedapro (an EasyEDA Pro .epro or .zip file), geda (a gEDA or Lepton-EDA .sch file; the sub-schematics that its source= attributes name become pages of the project), ltspice (an LTspice .asc file; each BLOCK symbol with an .asc file of its name becomes a sub-sheet page). Returns the files written and the import log (`log` as lines, `log_text` as one text, for the report that KiCad shows).",
        args: &[
            PROJECT,
            ArgDef::new("format", ArgKind::Text, "The source format.").required().values(IMPORT_FORMATS),
            ArgDef::new("input", ArgKind::Text, "The schematic file to import (an absolute path).").required(),
            ArgDef::new("sch_id", ArgKind::Text, "Format easyedapro: the id of the schematic to import. Left out or \"\", the only one; with several, the error lists their ids. Other formats ignore it."),
        ],
        run: import_schematic,
    },
    ProjectOpDef {
        name: "project.import_board",
        title: "Import board into project",
        description: "Replaces the board of an existing project with a board imported from another application, as the board editor's File > Import > Non-KiCad Board File does when a project is open: the importer is the first one that reads the file (Allegro, Altium Designer, Altium Circuit Maker, Altium Circuit Studio, CADSTAR PCB Archive, EasyEDA Std, EasyEDA Pro, Eagle, Fabmaster, gEDA PCB, P-CAD, PADS, SolidWorks PCB, legacy KiCad), the board is written to <project>.kicad_pcb, and the net classes and design rules that the loader found go to the project file. Returns the board file, the format name and the import log.",
        args: &[
            PROJECT,
            ArgDef::new("input", ArgKind::Text, "The board file to import (an absolute path).").required(),
            ArgDef::new("layer_mapping", ArgKind::Json, "An object from each imported layer name, as project.import_board_layers lists it, to the KiCad layer that takes it, such as {\"Top Layer\":\"F.Cu\",\"Bottom Layer\":\"B.Cu\"}. A layer that it does not name, or maps to \"\", is not imported. Left out, each layer takes the importer's guess."),
            ArgDef::new("keep_kicad_layer_names", ArgKind::Bool, "True clears the layer names that the importer set, so that the layers keep their KiCad names. Left out, false."),
        ],
        run: import_board,
    },
    ProjectOpDef {
        name: "project.import_board_layers",
        title: "Layers of a board to import",
        description: "Lists the layers that the importer of a board file hands to the layer dialog (DIALOG_MAP_LAYERS) of File > Import > Non-KiCad Board File: for each the name, the KiCad layer that the importer guesses (empty when none), the KiCad layers that the layer may take and whether the layer must be matched. The list is empty for a format that has no layer dialog. Returns the format name and the layers.",
        args: &[ArgDef::new("input", ArgKind::Text, "The board file to import (an absolute path).").required()],
        run: import_board_layers,
    },
    ProjectOpDef {
        name: "project.tree",
        title: "Project tree",
        description: "Lists one folder of the project tree as KiCad's project manager shows it: the file kinds it shows, \
                      folders first, then the project's own files, then by name. Without `dir` it lists the project folder.",
        args: &[PROJECT, ArgDef::new("dir", ArgKind::Text, "A folder in the project, to list one level: an absolute path, or one relative to the project folder. Left out, the project folder.")],
        run: project_tree,
    },
    ProjectOpDef {
        name: "project.recent",
        title: "Recent projects",
        description: "Lists the recently opened projects of KiCad's project manager (kicad.json, system.file_history), \
                      newest first, with whether each file still exists.",
        args: &[],
        run: recent,
    },
    ProjectOpDef {
        name: "project.remember",
        title: "Add to recent projects",
        description: "Puts a project file at the top of the recent projects, as opening it in the project manager does.",
        args: &[PROJECT],
        run: remember,
    },
    ProjectOpDef {
        name: "project.forget",
        title: "Remove from recent projects",
        description: "Removes a project file from the recent projects.",
        args: &[PROJECT],
        run: forget,
    },
    ProjectOpDef {
        name: "project.archive",
        title: "Archive project",
        description: "Writes a zip of the project folder as KiCad's Archive Project does: KiCad files, library tables, \
                      and with `extra` also fabrication outputs, 3D models, legacy files, netlists and reports.",
        args: &[
            PROJECT,
            ArgDef::new("output", ArgKind::Text, "The zip file. Default: <project>.zip in the project folder. An existing file is replaced. A name of a kind that the archive holds, such as .kicad_pcb, is refused."),
            ArgDef::new("extra", ArgKind::Json, "A JSON boolean: true also archives fabrication outputs, 3D models, legacy files, netlists and reports; false only the files a backup holds. Left out, true.").default("true"),
        ],
        run: archive,
    },
    ProjectOpDef {
        name: "project.unarchive",
        title: "Unarchive project",
        description: "Extracts a zip archive into a folder, refusing entries that point outside it.",
        args: &[
            ArgDef::new("archive", ArgKind::Text, "The zip file.").required(),
            ArgDef::new("dest", ArgKind::Text, "The folder to extract into.").required(),
        ],
        run: unarchive,
    },
    ProjectOpDef {
        name: "project.backup",
        title: "Back up project",
        description: "Runs KiCad's automatic backup for a project with the settings of kicad_common.json: a new \
                      <project>-<date>.zip in the backups folder unless it equals the newest one, then the size limit. With \
                      `force` it writes a backup whatever the settings say.",
        args: &[PROJECT, ArgDef::new("force", ArgKind::Json, "A JSON boolean: true writes a new archive whatever the backup settings say. Left out, false, which follows them.").default("false")],
        run: backup,
    },
    ProjectOpDef {
        name: "project.lock",
        title: "Lock owner",
        description: "Returns the lock file of a project or document file and who holds it, if a lock file exists.",
        args: &[ArgDef::new("file", ArgKind::Text, "The .kicad_pro, .kicad_sch or .kicad_pcb file.").required()],
        run: lock,
    },
    ProjectOpDef {
        name: "pcm.repositories",
        title: "Package repositories",
        description: "Lists the repositories of the plugin and content manager (kicad.json, pcm.repositories) with their ids.",
        args: &[],
        run: pcm::repositories,
    },
    ProjectOpDef {
        name: "pcm.packages",
        title: "Repository packages",
        description: "Reads a repository as KiCad's plugin and content manager does (the local cache when it is current) and                       lists its packages with their versions, compatibility with this KiCad, and state: available,                       unavailable, installed or update_available. With `search` it ranks them as KiCad's search box does.",
        args: &[
            ArgDef::new("repository", ArgKind::Text, "The repository id, name or URL.").required(),
            ArgDef::new("search", ArgKind::Text, "Words to rank the packages by; packages that do not match are dropped. Left out or blank, every package."),
        ],
        run: pcm::packages,
    },
    ProjectOpDef {
        name: "pcm.installed",
        title: "Installed packages",
        description: "Lists the installed packages (installed_packages.json and the package folders of KICAD10_3RD_PARTY).",
        args: &[],
        run: pcm::installed,
    },
    ProjectOpDef {
        name: "pcm.install",
        title: "Install package",
        description: "Downloads a package version from a repository, checks its SHA-256, extracts it into the package folders                       and records it. Without `version` it takes the newest compatible version. An installed package is                       updated: its files go, except those its keep_on_update patterns match.",
        args: &[
            ArgDef::new("repository", ArgKind::Text, "The repository id, name or URL.").required(),
            ArgDef::new("package", ArgKind::Text, "The package identifier.").required(),
            ArgDef::new("version", ArgKind::Text, "The version to install, as pcm.packages lists it. Left out, the newest compatible version; refused when none is."),
        ],
        run: pcm::install,
    },
    ProjectOpDef {
        name: "pcm.install_file",
        title: "Install package from file",
        description: "Installs a package archive whose metadata.json defines one version, as KiCad's Install from File does.",
        args: &[ArgDef::new("archive", ArgKind::Text, "The package zip.").required()],
        run: pcm::install_file,
    },
    ProjectOpDef {
        name: "pcm.uninstall",
        title: "Uninstall package",
        description: "Removes an installed package's folders and its record.",
        args: &[ArgDef::new("package", ArgKind::Text, "The package identifier.").required()],
        run: pcm::uninstall,
    },
    ProjectOpDef {
        name: "pcm.pin",
        title: "Pin package",
        description: "Pins or unpins an installed package; KiCad's update all leaves a pinned package as it is.",
        args: &[
            ArgDef::new("package", ArgKind::Text, "The package identifier.").required(),
            ArgDef::new("pinned", ArgKind::Json, "A JSON boolean: true pins, false unpins. A package that is not installed is refused.").required(),
        ],
        run: pcm::pin,
    },
];

pub fn find_project_op(name: &str) -> Option<&'static ProjectOpDef> {
    PROJECT_OPS.iter().find(|def| def.name == name)
}

pub fn project_op(name: &str, args: &Value) -> Result<Value, CommandError> {
    let def = find_project_op(name).ok_or_else(|| CommandError::UnknownCommand(name.to_string()))?;
    (def.run)(&Args::parse(def.args, args)?)
}

impl Engine {
    pub fn written_over_by(&self, name: &str, args: &Value) -> Result<bool, CommandError> {
        if name != "project.import" {
            return Ok(self.holds_any(&project_overwrites(name, args)?));
        }
        let def = find_project_op(name).expect("project.import is a project operation");
        let args = Args::parse(def.args, args)?;
        let file = new_project_file(Path::new(args.text("path")), flag(&args, "create_folder")?);
        Ok(self.holds_under(folder_of(&file)))
    }
}

fn folder_of(project: &Path) -> &Path {
    project.parent().filter(|folder| !folder.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

fn project_overwrites(name: &str, args: &Value) -> Result<Vec<PathBuf>, CommandError> {
    if !matches!(name, "project.unarchive" | "project.from_template") {
        return Ok(Vec::new());
    }
    let def = find_project_op(name).expect("both names are project operations");
    let args = Args::parse(def.args, args)?;
    if name == "project.unarchive" {
        return archiver::destinations(Path::new(args.text("archive")), Path::new(args.text("dest"))).map_err(refused);
    }
    let file = new_project_file(Path::new(args.text("path")), flag(&args, "create_folder")?);
    let mut files = ProjectTemplate::new(Path::new(args.text("template")), Category::Browsed).destination_files(&file);
    files.extend(["kicad_pro", "kicad_sch", "kicad_pcb"].map(|extension| file.with_extension(extension)));
    Ok(files)
}

fn flag(args: &Args, name: &str) -> Result<bool, CommandError> {
    args.json(name).as_bool().ok_or_else(|| CommandError::argument(name, "expected true or false".into()))
}

fn existing_project(args: &Args) -> Result<PathBuf, CommandError> {
    let path = PathBuf::from(args.text("project"));
    if path.extension().is_none_or(|e| e != "kicad_pro") {
        return Err(CommandError::argument("project", "expected a .kicad_pro file".into()));
    }
    Ok(path)
}

pub(crate) fn reports(list: Vec<Report>) -> Value {
    Value::Array(
        list.into_iter()
            .map(|r| match r {
                Report::Info(text) => json!({ "severity": "info", "message": text }),
                Report::Error(text) => json!({ "severity": "error", "message": text }),
            })
            .collect(),
    )
}

fn to_json<T: serde::Serialize>(value: T) -> Value {
    serde_json::to_value(value).expect("project results serialize")
}

fn templates(args: &Args) -> Result<Value, CommandError> {
    let folders = TemplateFolders::resolve(&Environment::from_process());
    let list = folders.templates(args.opt_text("browsed").map(Path::new));
    Ok(json!({ "folders": to_json(&folders), "templates": to_json(list) }))
}

fn new(args: &Args) -> Result<Value, CommandError> {
    let file = new_project_file(Path::new(args.text("path")), flag(args, "create_folder")?);
    create::create_new_project(&file, true, &Environment::from_process()).map_err(refused)?;
    Ok(json!({ "project": file }))
}

fn schematic_format(args: &Args) -> Result<SchematicFormat, CommandError> {
    let name = args.text("format");
    SchematicFormat::parse(name).ok_or_else(|| CommandError::argument("format", format!("{name:?} is not an import format; the formats are eagle, cadstar, pads, altium, easyeda, easyedapro, geda and ltspice")))
}

fn import(args: &Args) -> Result<Value, CommandError> {
    let format = schematic_format(args)?;
    if !format.is_project_format() {
        return Err(CommandError::argument("format", "ltspice imports a schematic only; use project.import_schematic".to_string()));
    }
    super::project_import::import_project(format, Path::new(args.text("input")), Path::new(args.text("path")), flag(args, "create_folder")?, args.opt_text("sch_id").filter(|id| !id.is_empty()))
}

fn import_schematic(args: &Args) -> Result<Value, CommandError> {
    let project = existing_project(args)?;
    super::project_import_sch::import_into_project(schematic_format(args)?, Path::new(args.text("input")), &project, args.opt_text("sch_id").filter(|id| !id.is_empty()))
}

fn import_board(args: &Args) -> Result<Value, CommandError> {
    let project = existing_project(args)?;
    let chosen = args.opt_json("layer_mapping").filter(|value| !value.is_null()).map(chosen_layers).transpose()?;
    let keep = args.opt_bool("keep_kicad_layer_names").unwrap_or(false);
    super::project_import_board::import_into_project(Path::new(args.text("input")), &project, chosen, keep)
}

fn chosen_layers(value: &Value) -> Result<BTreeMap<String, PcbLayerId>, CommandError> {
    let object = value.as_object().ok_or_else(|| CommandError::argument("layer_mapping", "expected an object".into()))?;
    let mut chosen = BTreeMap::new();
    for (name, layer) in object {
        let layer = layer.as_str().ok_or_else(|| CommandError::argument("layer_mapping", format!("the layer of '{name}' is not a name")))?;
        if layer.is_empty() {
            continue;
        }
        let id = PcbLayerId::name_to_layer(layer).ok_or_else(|| CommandError::argument("layer_mapping", format!("'{layer}' is not a KiCad layer")))?;
        chosen.insert(name.clone(), id);
    }
    Ok(chosen)
}

fn import_board_layers(args: &Args) -> Result<Value, CommandError> {
    super::project_import_board::describe_board_layers(Path::new(args.text("input")))
}

fn from_template(args: &Args) -> Result<Value, CommandError> {
    let dir = PathBuf::from(args.text("template"));
    let template = ProjectTemplate::new(&dir, Category::Browsed);
    if let Some(error) = &template.error {
        return Err(CommandError::Refused(error.clone()));
    }
    let file = new_project_file(Path::new(args.text("path")), flag(args, "create_folder")?);
    let existing = create::overwritten_files(&template, &file);
    if !existing.is_empty() && !flag(args, "overwrite")? {
        let names: Vec<String> = existing.iter().filter_map(|f| f.file_name()).map(|n| n.to_string_lossy().into_owned()).collect();
        return Err(CommandError::Refused(format!("Similar files already exist in the destination folder.\nOverwriting files:\n\n{}", names.join("\n"))));
    }
    create::create_from_template(&template, &file, &Environment::from_process()).map_err(refused)?;
    ManagerSettings::load().push_template(&dir);
    Ok(json!({ "project": file }))
}

fn project_tree(args: &Args) -> Result<Value, CommandError> {
    let project = existing_project(args)?;
    let all = in_git_repository(&project);
    Ok(match args.opt_text("dir") {
        Some(dir) => json!({ "items": to_json(tree::list_dir(&folder_in_project(&project, dir)?, &project, all)) }),
        None => to_json(tree::project_tree(&project, all)),
    })
}

fn folder_in_project(project: &Path, named: &str) -> Result<PathBuf, CommandError> {
    let root = folder_of(project);
    let dir = root.join(named);
    let linked = dir.strip_prefix(root).is_ok_and(|under| under.components().all(|part| matches!(part, Component::Normal(_) | Component::CurDir)));
    match (std::fs::canonicalize(root), std::fs::canonicalize(&dir)) {
        (Ok(root), Ok(real)) if real.is_dir() && (linked || real.starts_with(&root)) => Ok(dir),
        _ => Err(CommandError::argument("dir", format!("'{named}' is not a folder in the project"))),
    }
}

fn recent(_: &Args) -> Result<Value, CommandError> {
    let settings = ManagerSettings::load();
    let list: Vec<Value> = settings.file_history().iter().map(|f| json!({ "project": f, "exists": Path::new(f).is_file() })).collect();
    Ok(Value::Array(list))
}

fn remember(args: &Args) -> Result<Value, CommandError> {
    let project = existing_project(args)?;
    let mut settings = ManagerSettings::load();
    settings.push_project(&project);
    Ok(to_json(settings.file_history()))
}

fn forget(args: &Args) -> Result<Value, CommandError> {
    let mut settings = ManagerSettings::load();
    settings.remove_project(args.text("project"));
    Ok(to_json(settings.file_history()))
}

fn archive(args: &Args) -> Result<Value, CommandError> {
    let project = existing_project(args)?;
    let output = args.opt_text("output").map(PathBuf::from).unwrap_or_else(|| project.with_extension("zip"));
    let resolved = std::fs::canonicalize(&output).unwrap_or_else(|_| output.clone());
    if archiver::wants(&output, true) || archiver::wants(&resolved, true) {
        return Err(CommandError::argument("output", format!("'{}' is a kind of file that the archive holds, so a zip is never written over it; give the zip file a name ending in .zip", output.display())));
    }
    let dir = project.parent().unwrap_or(Path::new(""));
    let list = archiver::archive(dir, &output, true, flag(args, "extra")?).map_err(refused)?;
    Ok(json!({ "archive": output, "report": reports(list) }))
}

fn unarchive(args: &Args) -> Result<Value, CommandError> {
    let list = archiver::unarchive(Path::new(args.text("archive")), Path::new(args.text("dest"))).map_err(refused)?;
    Ok(json!({ "report": reports(list) }))
}

fn backup(args: &Args) -> Result<Value, CommandError> {
    let project = existing_project(args)?;
    let settings = AutoBackup::load();
    let now = LocalTime::now();
    if flag(args, "force")? {
        let root = backup::backup_root(&project, settings.location).ok_or_else(|| CommandError::Refused("KiCad's settings folder is unknown".into()))?;
        let (file, unread) = backup::backup_project(&project, &root, now).map_err(refused)?;
        return Ok(to_json(BackupOutcome::Written { file, removed: Vec::new(), unread }));
    }
    Ok(to_json(backup::trigger_backup_if_needed(&project, &settings, now).map_err(refused)?))
}

fn lock(args: &Args) -> Result<Value, CommandError> {
    let path = lock_path(Path::new(args.text("file")));
    let owner: Option<Value> = std::fs::read_to_string(&path).ok().map(|text| serde_json::from_str(&text).unwrap_or(Value::Null));
    Ok(json!({ "lock_file": path, "exists": path.is_file(), "owner": owner }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_template_cannot_overwrite_a_nested_worksheet_that_keeps_its_name_without_approval() {
        let dir = crate::test_ref::scratch("template-worksheet");
        let template = dir.join("mine");
        let file = dir.join("board.kicad_pro");
        let sheet = dir.join("sheets/mine.kicad_wks");
        for folder in [template.join("meta"), template.join("sheets"), dir.join("sheets")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(template.join("meta/info.html"), "<html><head><title>Mine</title></head></html>").unwrap();
        std::fs::write(template.join("mine.kicad_pro"), "{}\n").unwrap();
        std::fs::write(template.join("sheets/mine.kicad_wks"), "template").unwrap();
        std::fs::write(&sheet, "user worksheet").unwrap();
        let result = project_op("project.from_template", &json!({ "template": template, "path": file, "overwrite": false }));
        assert_eq!(std::fs::read_to_string(&sheet).unwrap(), "user worksheet");
        assert!(!file.exists());
        assert!(matches!(result, Err(CommandError::Refused(message)) if message.contains("mine.kicad_wks")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn overwrite_cannot_copy_a_template_onto_itself_or_leave_a_partial_project() {
        let dir = crate::test_ref::scratch("template-source");
        std::fs::create_dir(dir.join("meta")).unwrap();
        std::fs::write(dir.join("meta/info.html"), "<html><head><title>Mine</title></head></html>").unwrap();
        std::fs::write(dir.join("mine.kicad_pro"), "{}\n").unwrap();
        let sheet = dir.join("mine.kicad_wks");
        std::fs::write(&sheet, "original worksheet").unwrap();
        let file = dir.join("board.kicad_pro");
        let result = project_op("project.from_template", &json!({ "template": dir, "path": file, "overwrite": true }));
        assert_eq!(std::fs::read_to_string(&sheet).unwrap(), "original worksheet");
        assert!(!file.exists(), "creation wrote a project before handling the source collision: {result:?}");
        assert!(matches!(result, Err(CommandError::Refused(message)) if message.contains("mine.kicad_wks")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_destination_hard_link_cannot_replace_another_template_source() {
        let dir = crate::test_ref::scratch("template-alias");
        let template = dir.join("mine");
        std::fs::create_dir_all(template.join("meta")).unwrap();
        std::fs::write(template.join("meta/info.html"), "<html><head><title>Mine</title></head></html>").unwrap();
        std::fs::write(template.join("mine.kicad_pro"), "{}\n").unwrap();
        let source = template.join("other.kicad_wks");
        std::fs::write(&source, "keep the original").unwrap();
        let file = dir.join("board.kicad_pro");
        std::fs::hard_link(&source, &file).unwrap();
        let result = project_op("project.from_template", &json!({ "template": template, "path": file, "overwrite": true }));
        assert_eq!(std::fs::read_to_string(&source).unwrap(), "keep the original");
        assert!(!dir.join("other.kicad_wks").exists(), "no copy may precede the refusal");
        assert!(matches!(result, Err(CommandError::Refused(message)) if message.contains("other.kicad_wks")));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_archive_is_never_written_over_a_design_file() {
        let dir = crate::test_ref::scratch("archive-output");
        let (project, board) = (dir.join("t.kicad_pro"), dir.join("t.kicad_pcb"));
        std::fs::write(&project, "{}").unwrap();
        std::fs::write(&board, "the board").unwrap();
        let mut outputs = vec![project.clone(), board.clone(), dir.join("t.kicad_sch"), dir.join("fp-lib-table")];
        #[cfg(unix)]
        {
            let link = dir.join("link.zip");
            std::os::unix::fs::symlink(&board, &link).unwrap();
            outputs.push(link);
        }
        for output in outputs {
            let result = project_op("project.archive", &json!({ "project": project, "output": output }));
            assert_eq!(std::fs::read_to_string(&board).unwrap(), "the board", "{}", output.display());
            assert_eq!(std::fs::read_to_string(&project).unwrap(), "{}", "{}", output.display());
            assert!(result.is_err(), "{}", output.display());
        }
        project_op("project.archive", &json!({ "project": project, "output": dir.join("t.zip") })).unwrap();
        assert!(dir.join("t.zip").is_file());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn project_tree_reads_a_relative_folder_from_the_project_and_refuses_one_outside_it() {
        let dir = crate::test_ref::scratch("tree-scope");
        let root = dir.join("mine");
        for folder in [root.join("notes"), dir.join("other")] {
            std::fs::create_dir_all(folder).unwrap();
        }
        std::fs::write(root.join("notes/a.txt"), "a").unwrap();
        std::fs::write(dir.join("other/b.txt"), "b").unwrap();
        let project = root.join("mine.kicad_pro");
        std::fs::write(&project, "{}\n").unwrap();
        let tree = |folder: Value| project_op("project.tree", &json!({ "project": project, "dir": folder }));
        for folder in [json!("notes"), json!(root.join("notes"))] {
            assert_eq!(tree(folder).unwrap()["items"][0]["name"], "a.txt");
        }
        for folder in [json!("../other"), json!(dir.join("other")), json!("missing")] {
            let result = tree(folder.clone());
            assert!(result.as_ref().is_err_and(|error| error.to_string().contains("not a folder in the project")), "{folder}: {result:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn an_empty_schematic_id_imports_into_a_project_like_a_left_out_one() {
        let dir = crate::test_ref::scratch("import-empty-id");
        let source = Path::new(&std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/qa/data/pcbnew/plugins/easyedapro/ProProject_Yuzuki Chameleon_2023-09-02.epro");
        let project = dir.join("p.kicad_pro");
        project_op("project.new", &json!({ "path": project })).unwrap();
        let mut args = json!({ "project": project, "format": "easyedapro", "input": source });
        let left_out = project_op("project.import_schematic", &args).map(|_| ()).map_err(|error| error.to_string());
        args["sch_id"] = json!("");
        let empty = project_op("project.import_schematic", &args).map(|_| ()).map_err(|error| error.to_string());
        assert_eq!(empty, left_out);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
