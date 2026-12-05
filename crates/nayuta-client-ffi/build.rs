//! Generates `include/nayuta_client.h` from the Rust sources with cbindgen.

use std::path::Path;

fn main() {
    let manifest_dir = std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR");
    let crate_dir = Path::new(&manifest_dir);
    let config_path = crate_dir.join("cbindgen.toml");
    let header_path = crate_dir.join("include/nayuta_client.h");

    println!("cargo:rerun-if-changed=src/lib.rs");
    println!("cargo:rerun-if-changed=cbindgen.toml");

    let config = cbindgen::Config::from_file(&config_path).unwrap_or_else(|error| {
        panic!("cannot read {}: {error}", config_path.display());
    });

    let mut builder = cbindgen::Builder::new()
        .with_crate(&manifest_dir)
        .with_config(config);
    // The crate name used for `#[no_mangle]` exports is irrelevant for C output, but cbindgen
    // needs it to filter items when `include` is empty.
    builder = builder.with_language(cbindgen::Language::C);

    match builder.generate() {
        Ok(bindings) => {
            if let Some(parent) = header_path.parent() {
                std::fs::create_dir_all(parent).expect("create include directory");
            }
            bindings.write_to_file(&header_path);
        }
        Err(error) => panic!("cbindgen failed: {error}"),
    }
}
