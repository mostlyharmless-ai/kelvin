use std::path::{Path, PathBuf};
use std::{env, fs};

pub(crate) fn ref_dir() -> PathBuf {
    PathBuf::from(env::var("KELVIN_REF").expect("KELVIN_REF is set in .cargo/local.toml"))
}

pub(crate) fn kicad_ref() -> PathBuf {
    ref_dir().join("kicad")
}

pub(crate) fn oracle_root() -> PathBuf {
    PathBuf::from(env::var("KELVIN_ORACLE").expect("KELVIN_ORACLE is set in .cargo/local.toml"))
}

pub(crate) fn oracle_dir(name: &str) -> PathBuf {
    oracle_root().join(name)
}

pub(crate) fn data_dir(name: &str) -> PathBuf {
    PathBuf::from(env::var("KELVIN_DATA").expect("KELVIN_DATA is set in .cargo/local.toml")).join(name)
}

fn named<'a>(doing: &'a str, path: &'a Path) -> impl Fn(std::io::Error) -> std::io::Error + 'a {
    move |error| std::io::Error::new(error.kind(), format!("cannot {doing} {}: {error}", path.display()))
}

pub(crate) fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    fs::create_dir_all(to).map_err(named("create", to))?;
    for entry in fs::read_dir(from).map_err(named("read", from))? {
        let entry = entry.map_err(named("read", from))?;
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_tree(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target).map_err(named("copy", &entry.path()))?;
        }
    }
    Ok(())
}
