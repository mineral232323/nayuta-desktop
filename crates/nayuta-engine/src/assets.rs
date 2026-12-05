//! Asset and data directory discovery.

use std::path::{Path, PathBuf};

use crate::error::{EngineError, Result};

/// Environment variable overriding the assets root.
pub const ASSETS_ENV: &str = "NAYUTA_ASSETS_DIR";
/// Environment variable overriding the user data root.
pub const DATA_ENV: &str = "NAYUTA_DATA_DIR";

fn has_dictionary(dir: &Path) -> bool {
    dir.join("dict").join("lexicon.ndict").is_file()
}

/// Candidate asset roots in documented priority order.
fn candidates(explicit: Option<&Path>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    if let Some(dir) = explicit {
        out.push(dir.to_path_buf());
    }
    if let Some(dir) = std::env::var_os(ASSETS_ENV) {
        out.push(PathBuf::from(dir));
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            out.push(dir.join("assets"));
            out.push(dir.join("../share/nayuta/assets"));
        }
    }
    // Handy when running `cargo run` from the repository root (`./assets` is symlinked there).
    if let Ok(cwd) = std::env::current_dir() {
        out.push(cwd.join("assets"));
    }
    if let Some(data) = dirs::data_dir() {
        out.push(data.join("nayuta").join("assets"));
    }
    out.push(PathBuf::from("/usr/share/nayuta/assets"));
    out
}

/// Finds the assets directory containing `dict/lexicon.ndict`.
pub fn resolve_assets_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        if !has_dictionary(dir) {
            return Err(EngineError::AssetsDirMissing(format!(
                "{} (no dict/lexicon.ndict)",
                dir.display()
            )));
        }
        return Ok(dir.to_path_buf());
    }
    let candidates = candidates(None);
    if let Some(found) = candidates.iter().find(|dir| has_dictionary(dir)) {
        return Ok(found.clone());
    }
    let tried = candidates
        .iter()
        .map(|p| p.display().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    Err(EngineError::AssetsDirMissing(tried))
}

/// Resolves the writable data directory (user dictionary, online learner).
///
/// Order: explicit argument → `NAYUTA_DATA_DIR` → the platform data directory.
pub fn resolve_data_dir(explicit: Option<&Path>) -> PathBuf {
    if let Some(dir) = explicit {
        return dir.to_path_buf();
    }
    if let Some(dir) = std::env::var_os(DATA_ENV) {
        return PathBuf::from(dir);
    }
    match dirs::data_dir() {
        Some(dir) => dir.join("nayuta"),
        None => PathBuf::from("."),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_directory_must_contain_a_dictionary() {
        let dir = tempfile::tempdir().unwrap();
        assert!(resolve_assets_dir(Some(dir.path())).is_err());
        std::fs::create_dir_all(dir.path().join("dict")).unwrap();
        std::fs::write(dir.path().join("dict/lexicon.ndict"), b"x").unwrap();
        assert_eq!(
            resolve_assets_dir(Some(dir.path())).unwrap(),
            dir.path().to_path_buf()
        );
    }

    #[test]
    fn explicit_data_directory_wins() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(resolve_data_dir(Some(dir.path())), dir.path());
    }
}
