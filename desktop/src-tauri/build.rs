use sha2::{Digest, Sha256};
use std::path::Path;

fn main() {
    for (input, output) in [
        ("VEYRIX_CORE_BINARY", "VEYRIX_CORE_SHA256"),
        ("VEYRIX_BOOTSTRAP_BINARY", "VEYRIX_BOOTSTRAP_SHA256"),
    ] {
        println!("cargo:rerun-if-env-changed={input}");
        if let Some(value) = std::env::var_os(input) {
            let path = Path::new(&value);
            println!("cargo:rerun-if-changed={}", path.display());
            let bytes = std::fs::read(path)
                .unwrap_or_else(|err| panic!("failed to hash {}: {err}", path.display()));
            let checksum: String = Sha256::digest(&bytes)
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect();
            println!("cargo:rustc-env={output}={checksum}");
        }
    }
    if std::env::var_os("CARGO_FEATURE_TRUSTED_BOOTSTRAP").is_some()
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        println!("cargo:rustc-link-arg-bin=veyrix-bootstrap=/DEPENDENTLOADFLAG:0x800");
    }
    tauri_build::build();
}
