fn main() {
    println!("cargo:rerun-if-env-changed=NAYUTA_VERSION");
    let raw = std::env::var("NAYUTA_VERSION").unwrap_or_default();
    let trimmed = raw.trim().trim_start_matches('v');
    let version = if trimmed.is_empty() {
        env!("CARGO_PKG_VERSION")
    } else {
        trimmed
    };
    println!("cargo:rustc-env=NAYUTA_BUILD_VERSION={version}");
}
