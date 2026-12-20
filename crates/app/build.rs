fn main() {
    drop_the_pdb_of_debug_builds();
    println!("cargo:rerun-if-changed=../../build/drop_pdb.rs");
    println!("cargo:rerun-if-changed=build.rs");
    // Forced by Windows: the linker gives the main thread 1 MB of stack unless told otherwise,
    // and a debug build of the shell needs more; Linux and macOS give 8 MB.
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bin=kelvin-app=/STACK:8388608");
    }
}

include!("../../build/drop_pdb.rs");
