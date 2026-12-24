use std::{env, fs, path::PathBuf};

/// Embeds the effect DLL, so the program stays a single file. Build the
/// `soundra-apo` crate in release mode first.
fn main() {
    let dll = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap())
        .join("../target/release/soundra_apo.dll");
    println!("cargo:rerun-if-changed={}", dll.display());
    let bytes = fs::read(&dll).unwrap_or_default();
    if bytes.is_empty() {
        assert!(
            env::var("PROFILE").unwrap() != "release",
            "run `cargo build --release -p soundra-apo` first"
        );
        println!("cargo:warning=soundra_apo.dll is missing; this build cannot install the effect");
    }
    fs::write(
        PathBuf::from(env::var("OUT_DIR").unwrap()).join("effect.dll"),
        bytes,
    )
    .unwrap();
    // Resolve DLLs from System32 only. Otherwise a file planted next to the program
    // would run as administrator when the user connects a microphone.
    println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    tauri_build::build();
}
