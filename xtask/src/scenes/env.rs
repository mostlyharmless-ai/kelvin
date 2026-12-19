use std::path::{Path, PathBuf};

fn ngspice_usable(path: &Path) -> bool {
    path.is_file()
        && !path
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
}

fn set_ngspice(candidates: &[&str]) {
    if let Some(current) = std::env::var_os("KELVIN_NGSPICE") {
        let path = PathBuf::from(&current);
        if ngspice_usable(&path) {
            println!("scenes: env KELVIN_NGSPICE={}", path.display());
            return;
        }
    }
    for candidate in candidates {
        if ngspice_usable(Path::new(candidate)) {
            unsafe { std::env::set_var("KELVIN_NGSPICE", candidate) };
            println!("scenes: env KELVIN_NGSPICE={candidate}");
            return;
        }
    }
    println!("scenes: env KELVIN_NGSPICE not set (nothing found)");
}

fn set_folder(key: &str, stock: &Path) {
    let current = std::env::var_os(key).map(PathBuf::from).filter(|path| path.is_dir());
    let Some(folder) = current.or_else(|| stock.is_dir().then(|| stock.to_path_buf())) else {
        println!("scenes: env {key} not set (nothing found)");
        return;
    };
    unsafe { std::env::set_var(key, &folder) };
    println!("scenes: env {key}={}", folder.display());
}

pub(super) fn apply_machine_env() {
    crate::kicad_cli::use_local_install();
    if cfg!(target_os = "macos") {
        set_ngspice(&[
            "/opt/homebrew/lib/libngspice.dylib",
            "/Applications/KiCad/KiCad.app/Contents/PlugIns/sim/libngspice.dylib",
        ]);
    } else if cfg!(windows) {
        set_ngspice(&[&crate::kicad_cli::install().join("bin/ngspice.dll").to_string_lossy()]);
    } else {
        set_ngspice(&["/usr/lib/libngspice.so.0", "/usr/lib/x86_64-linux-gnu/libngspice.so.0", "/usr/local/lib/libngspice.so.0"]);
    }
    let stock = crate::kicad_cli::stock();
    for (key, folder) in [
        ("KICAD10_3DMODEL_DIR", "3dmodels"),
        ("KICAD10_SYMBOL_DIR", "symbols"),
        ("KICAD10_FOOTPRINT_DIR", "footprints"),
    ] {
        set_folder(key, &stock.join(folder));
    }
}

pub(super) fn needs_met(need: &str) -> bool {
    match need {
        "ngspice" => std::env::var_os("KELVIN_NGSPICE")
            .is_some_and(|path| ngspice_usable(Path::new(&path))),
        "models" => [
            "KICAD10_3DMODEL_DIR",
            "KICAD3DMOD",
            "KISYS3DMOD",
        ]
        .iter()
        .any(|key| std::env::var_os(key).is_some_and(|path| Path::new(&path).is_dir())),
        _ => false,
    }
}
