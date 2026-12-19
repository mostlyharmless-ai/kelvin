// Port of KiCad 10.0.8 eeschema/files-io.cpp (SCH_EDIT_FRAME::SaveProject with a save copy under a project manager, and PrepareSaveAsFiles): the root schematic under another name, the subsheets that lie below the folder of the root, and the project files that go with it.

use std::path::{Path, PathBuf};

use super::board_save_as::ensure_extension;
use super::{DocId, Engine, SaveError};

fn copied_sheet_destination(source: &Path, old_root: &Path, new_root: &Path) -> Option<PathBuf> {
    let internal = source.to_string_lossy().starts_with(old_root.to_string_lossy().as_ref());
    if !internal {
        return None;
    }
    Some(match source.strip_prefix(old_root) {
        Ok(relative) => new_root.join(relative),
        Err(_) => new_root.join(source.file_name()?),
    })
}

impl Engine {
    pub fn save_schematic_copy(&self, path: &Path) -> Result<(Vec<PathBuf>, Vec<String>), SaveError> {
        let Some(schematic) = &self.design.schematic else { return Ok(Default::default()) };
        let target = ensure_extension(path, "kicad_sch");
        let io = |path: &Path, error| SaveError { path: path.to_path_buf(), error };
        let root = schematic.top_levels[0].screen;
        let old_root = schematic.screens[root].file.parent().map(Path::to_path_buf).unwrap_or_default();
        let new_root = target.parent().map(Path::to_path_buf).unwrap_or_default();
        std::fs::create_dir_all(&new_root).map_err(|error| io(&new_root, error))?;
        let (mut written, mut kept) = (Vec::new(), Vec::new());
        match schematic.kept_from_writing(&target) {
            Some(why) => kept.push(why),
            None => {
                crate::atomic_file::write_text(&target, &self.design.render(DocId::Screen(root))).map_err(|error| io(&target, error))?;
                written.push(target.clone());
            }
        }
        for (index, loaded) in schematic.screens.iter().enumerate().filter(|&(index, _)| index != root) {
            let Some(destination) = copied_sheet_destination(&loaded.file, &old_root, &new_root) else { continue };
            if let Some(why) = schematic.kept_from_writing(&destination) {
                kept.push(why);
                continue;
            }
            if let Some(folder) = destination.parent() {
                std::fs::create_dir_all(folder).map_err(|error| io(folder, error))?;
            }
            crate::atomic_file::write_text(&destination, &self.design.render(DocId::Screen(index))).map_err(|error| io(&destination, error))?;
            written.push(destination);
        }
        written.extend(self.write_project_copy(&target.with_extension("kicad_pro"))?);
        Ok((written, kept))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn copy_dir(from: &Path, to: &Path) {
        std::fs::create_dir_all(to).unwrap();
        for entry in std::fs::read_dir(from).unwrap().flatten() {
            let path = entry.path();
            if path.is_file() {
                std::fs::copy(&path, to.join(entry.file_name())).unwrap();
            }
        }
    }

    #[test]
    fn a_subsheet_below_the_root_folder_keeps_its_relative_place_and_one_outside_is_not_copied() {
        let (old, new) = (Path::new("/work/old"), Path::new("/work/new"));
        assert_eq!(copied_sheet_destination(Path::new("/work/old/a.kicad_sch"), old, new), Some(PathBuf::from("/work/new/a.kicad_sch")));
        assert_eq!(copied_sheet_destination(Path::new("/work/old/deep/b.kicad_sch"), old, new), Some(PathBuf::from("/work/new/deep/b.kicad_sch")));
        assert_eq!(copied_sheet_destination(Path::new("/work/shared/c.kicad_sch"), old, new), None);
        assert_eq!(copied_sheet_destination(Path::new("/work/older/d.kicad_sch"), old, new), Some(PathBuf::from("/work/new/d.kicad_sch")));
    }

    #[test]
    fn a_schematic_copy_holds_every_sheet_and_a_project_that_names_itself() {
        let source = PathBuf::from(std::env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml")).join("kicad/demos/complex_hierarchy");
        let tag = std::process::id();
        let old = crate::test_ref::scratch(&format!("sch-save-as-old-{tag}"));
        let new = crate::test_ref::scratch(&format!("sch-save-as-new-{tag}"));
        let _ = std::fs::remove_dir_all(&old);
        let _ = std::fs::remove_dir_all(&new);
        copy_dir(&source, &old);
        let engine = Engine::open(&old.join("complex_hierarchy.kicad_pro")).unwrap();
        let screens = &engine.design().schematic.as_ref().unwrap().screens;
        assert!(screens.len() >= 2, "the project is hierarchical");

        let (written, kept) = engine.save_schematic_copy(&new.join("moved")).unwrap();
        assert!(kept.is_empty(), "{kept:?}");
        assert_eq!(written.len(), screens.len() + 1, "every sheet and the project");
        let root = engine.design().schematic.as_ref().unwrap().top_levels[0].screen;
        assert_eq!(std::fs::read_to_string(new.join("moved.kicad_sch")).unwrap(), crate::richio::text_mode(&engine.design().render(DocId::Screen(root))));
        for (index, loaded) in screens.iter().enumerate().filter(|&(index, _)| index != root) {
            let name = loaded.file.file_name().unwrap();
            assert_eq!(std::fs::read_to_string(new.join(name)).unwrap(), crate::richio::text_mode(&engine.design().render(DocId::Screen(index))), "{name:?}");
        }
        assert!(std::fs::read_to_string(new.join("moved.kicad_pro")).unwrap().contains("\"filename\": \"moved.kicad_pro\""));
        assert!(old.join("complex_hierarchy.kicad_sch").is_file());
        let _ = std::fs::remove_dir_all(&old);
        let _ = std::fs::remove_dir_all(&new);
    }
}
