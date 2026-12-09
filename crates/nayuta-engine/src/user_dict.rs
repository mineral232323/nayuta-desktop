//! User dictionary persisted as `user_dict.tsv` (`reading\tsurface` per line).

use std::collections::HashSet;
use std::fmt;
use std::io::Write;
use std::path::{Path, PathBuf};

use indexmap::IndexMap;

use crate::error::{EngineError, Result};

/// Mutable user dictionary with atomic TSV persistence.
pub struct UserDictionary {
    path: PathBuf,
    entries: IndexMap<String, Vec<String>>,
}

impl fmt::Debug for UserDictionary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UserDictionary")
            .field("path", &self.path)
            .field("entries", &self.len())
            .finish()
    }
}

impl UserDictionary {
    /// Opens (and loads if present) the dictionary at `path`.
    pub fn open(path: impl AsRef<Path>) -> Result<Self> {
        let path = path.as_ref().to_path_buf();
        let mut dict = UserDictionary {
            path,
            entries: IndexMap::new(),
        };
        dict.reload()?;
        Ok(dict)
    }

    /// Creates an empty in-memory dictionary that persists to `path`.
    pub fn empty(path: impl AsRef<Path>) -> Self {
        UserDictionary {
            path: path.as_ref().to_path_buf(),
            entries: IndexMap::new(),
        }
    }

    /// File this dictionary is persisted to.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Re-reads the TSV file, discarding in-memory state.
    pub fn reload(&mut self) -> Result<()> {
        self.entries.clear();
        let text = match std::fs::read_to_string(&self.path) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(EngineError::io(&self.path, e)),
        };
        for line in text.split('\n') {
            let line = line.strip_suffix('\r').unwrap_or(line);
            if line.is_empty() {
                continue;
            }
            let Some(tab) = line.find('\t') else {
                continue;
            };
            if tab == 0 {
                continue;
            }
            let reading = line[..tab].to_string();
            let surface = line[tab + 1..].to_string();
            let list = self.entries.entry(reading).or_default();
            if !list.contains(&surface) {
                list.push(surface);
            }
        }
        Ok(())
    }

    /// Adds `(reading, surface)` at the front. Duplicates are ignored.
    ///
    /// Returns `true` when the dictionary changed.
    pub fn add(&mut self, reading: &str, surface: &str) -> bool {
        if reading.is_empty() || surface.is_empty() {
            return false;
        }
        let list = self.entries.entry(reading.to_string()).or_default();
        if list.iter().any(|s| s == surface) {
            return false;
        }
        list.insert(0, surface.to_string());
        true
    }

    /// Inserts `(reading, surface)` at the front, or moves it to the front if already present.
    ///
    /// Returns `true` when the dictionary changed.
    pub fn promote(&mut self, reading: &str, surface: &str) -> bool {
        if reading.is_empty() || surface.is_empty() {
            return false;
        }
        let list = self.entries.entry(reading.to_string()).or_default();
        if list.first().is_some_and(|s| s == surface) {
            return false;
        }
        list.retain(|s| s != surface);
        list.insert(0, surface.to_string());
        true
    }

    /// Removes `(reading, surface)`. Returns `true` when something was removed.
    pub fn remove(&mut self, reading: &str, surface: &str) -> bool {
        let Some(list) = self.entries.get_mut(reading) else {
            return false;
        };
        let before = list.len();
        list.retain(|s| s != surface);
        let removed = list.len() != before;
        if list.is_empty() {
            self.entries.shift_remove(reading);
        }
        removed
    }

    /// Candidate surfaces registered for `reading`, most recent first.
    pub fn entries(&self, reading: &str) -> Vec<String> {
        self.entries.get(reading).cloned().unwrap_or_default()
    }

    /// All `(reading, surface)` pairs sorted by reading (export order).
    pub fn all_entries(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = Vec::with_capacity(self.len());
        for (reading, surfaces) in &self.entries {
            for surface in surfaces {
                out.push((reading.clone(), surface.clone()));
            }
        }
        out.sort_by(|a, b| a.0.cmp(&b.0));
        out
    }

    /// Removes entries once per `flag`, persisting the applied flag beside the dictionary.
    ///
    /// Mirrors Android's `UserDictionary.pruneOnceIf`: the cleanup runs a single time so a user
    /// who re-adds an entry later keeps it.
    pub fn prune_once<F>(&mut self, flag: &str, mut should_remove: F) -> Result<usize>
    where
        F: FnMut(&str, &str) -> bool,
    {
        let flags_path = self.flags_path();
        let applied = std::fs::read_to_string(&flags_path).unwrap_or_default();
        if applied.lines().any(|line| line.trim() == flag) {
            return Ok(0);
        }
        let mut removed = 0usize;
        self.entries.retain(|reading, surfaces| {
            surfaces.retain(|surface| {
                if should_remove(reading, surface) {
                    removed += 1;
                    false
                } else {
                    true
                }
            });
            !surfaces.is_empty()
        });
        if removed > 0 {
            self.save()?;
        }
        let mut flags = applied;
        if !flags.is_empty() && !flags.ends_with('\n') {
            flags.push('\n');
        }
        flags.push_str(flag);
        flags.push('\n');
        if let Some(parent) = flags_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| EngineError::io(parent, e))?;
            }
        }
        std::fs::write(&flags_path, flags).map_err(|e| EngineError::io(&flags_path, e))?;
        Ok(removed)
    }

    /// Sidecar file recording the one-shot cleanups already applied.
    fn flags_path(&self) -> PathBuf {
        let mut name = self.path.clone().into_os_string();
        name.push(".flags");
        PathBuf::from(name)
    }

    /// Total number of `(reading, surface)` pairs.
    pub fn len(&self) -> usize {
        self.entries.values().map(Vec::len).sum()
    }

    /// Whether the dictionary holds no entries.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Imports `reading\tsurface` lines. Duplicates are skipped; an exported file keeps its
    /// candidate order because the lines are consumed bottom-up.
    ///
    /// Returns the number of newly added entries.
    pub fn import_tsv(&mut self, text: &str) -> usize {
        let mut added = 0usize;
        let mut seen: HashSet<(&str, &str)> = HashSet::new();
        for line in text.lines().collect::<Vec<_>>().into_iter().rev() {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some(tab) = line.find('\t') else {
                continue;
            };
            if tab == 0 {
                continue;
            }
            let reading = &line[..tab];
            let surface = &line[tab + 1..];
            if surface.is_empty() || reading.is_empty() {
                continue;
            }
            if !seen.insert((reading, surface)) {
                continue;
            }
            if self.add(reading, surface) {
                added += 1;
            }
        }
        added
    }

    /// Removes every entry.
    pub fn clear(&mut self) {
        self.entries.clear();
    }

    /// Serializes the dictionary as `reading\tsurface\n` TSV (preserving candidate priority).
    pub fn to_tsv(&self) -> String {
        self.serialize()
    }

    fn serialize(&self) -> String {
        let mut out = String::with_capacity(self.len() * 24);
        for (reading, surfaces) in &self.entries {
            for surface in surfaces {
                out.push_str(reading);
                out.push('\t');
                out.push_str(surface);
                out.push('\n');
            }
        }
        out
    }

    /// Atomically persists the dictionary: write a temp file next to the target, then rename.
    pub fn save(&self) -> Result<()> {
        if let Some(parent) = self.path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).map_err(|e| EngineError::io(parent, e))?;
            }
        }
        let payload = self.serialize();
        let directory = self
            .path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        let mut temp = tempfile::Builder::new()
            .prefix(".user_dict")
            .suffix(".tmp")
            .tempfile_in(&directory)
            .map_err(|e| EngineError::io(&directory, e))?;
        temp.write_all(payload.as_bytes())
            .map_err(|e| EngineError::io(temp.path(), e))?;
        temp.flush().map_err(|e| EngineError::io(temp.path(), e))?;
        temp.as_file()
            .sync_all()
            .map_err(|e| EngineError::io(temp.path(), e))?;
        temp.persist(&self.path)
            .map_err(|e| EngineError::io(&self.path, e.error))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir() -> tempfile::TempDir {
        tempfile::tempdir().unwrap()
    }

    #[test]
    fn add_inserts_at_front_and_dedupes() {
        let dir = temp_dir();
        let mut dict = UserDictionary::empty(dir.path().join("user_dict.tsv"));
        assert!(dict.add("いーろんますく", "イーロンマスク"));
        assert!(dict.add("いーろんますく", "ヰーロン"));
        assert!(!dict.add("いーろんますく", "イーロンマスク"));
        assert_eq!(
            dict.entries("いーろんますく"),
            vec!["ヰーロン".to_string(), "イーロンマスク".to_string()]
        );
        assert!(!dict.add("", "x"));
        assert!(!dict.add("x", ""));
        assert_eq!(dict.len(), 2);
        assert!(!dict.is_empty());

        // promote bubbles an existing entry to index 0 without duplicating it.
        assert!(!dict.promote("いーろんますく", "ヰーロン"));
        assert!(dict.promote("いーろんますく", "イーロンマスク"));
        assert_eq!(
            dict.entries("いーろんますく"),
            vec!["イーロンマスク".to_string(), "ヰーロン".to_string()]
        );
        assert!(dict.to_tsv().contains("いーろんますく\tイーロンマスク\n"));
    }

    #[test]
    fn remove_and_clear() {
        let dir = temp_dir();
        let mut dict = UserDictionary::empty(dir.path().join("user_dict.tsv"));
        dict.add("きょう", "今日");
        dict.add("きょう", "京");
        assert!(dict.remove("きょう", "今日"));
        assert!(!dict.remove("きょう", "今日"));
        assert_eq!(dict.entries("きょう"), vec!["京".to_string()]);
        dict.clear();
        assert!(dict.is_empty());
        assert!(dict.entries("きょう").is_empty());
    }

    #[test]
    fn save_and_reload_round_trip() {
        let dir = temp_dir();
        let path = dir.path().join("nested/user_dict.tsv");
        let mut dict = UserDictionary::empty(&path);
        dict.add("きょう", "今日");
        dict.add("あんどろいど", "Android");
        dict.save().unwrap();
        assert!(path.exists());

        let mut loaded = UserDictionary::open(&path).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded.entries("きょう"), vec!["今日".to_string()]);
        assert_eq!(loaded.entries("あんどろいど"), vec!["Android".to_string()]);
        loaded.add("きょう", "京");
        loaded.save().unwrap();
        let reloaded = UserDictionary::open(&path).unwrap();
        assert_eq!(
            reloaded.entries("きょう"),
            vec!["京".to_string(), "今日".to_string()]
        );
    }

    #[test]
    fn all_entries_sorted_by_reading() {
        let dir = temp_dir();
        let mut dict = UserDictionary::empty(dir.path().join("user_dict.tsv"));
        dict.add("ん", "ん");
        dict.add("あ", "亜");
        dict.add("あ", "唖");
        let all = dict.all_entries();
        assert_eq!(all[0].0, "あ");
        assert_eq!(all[0].1, "唖");
        assert_eq!(all[1].1, "亜");
        assert_eq!(all[2].0, "ん");
    }

    #[test]
    fn import_tsv_restores_candidate_order() {
        let dir = temp_dir();
        let mut dict = UserDictionary::empty(dir.path().join("user_dict.tsv"));
        // Newest first, like an export.
        let tsv = "# exported\nきょう\t京\nきょう\t今日\nあんどろいど\tAndroid\n";
        let added = dict.import_tsv(tsv);
        assert_eq!(added, 3);
        // Reversing the export restores the exported order: 京 was listed first, so it is newest.
        assert_eq!(
            dict.entries("きょう"),
            vec!["京".to_string(), "今日".to_string()]
        );
        // Importing the same file again changes nothing.
        assert_eq!(dict.import_tsv(tsv), 0);
        assert_eq!(dict.len(), 3);
    }

    #[test]
    fn prune_once_removes_entries_only_the_first_time() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("user_dict.tsv");
        let mut dict = UserDictionary::open(&path).unwrap();
        dict.add("きょう", "京");
        dict.add("きょう", "強");
        dict.add("たろう", "太郎");
        dict.save().unwrap();

        let removed = dict
            .prune_once("homophones", |reading, surface| {
                reading == "きょう" && surface == "京"
            })
            .unwrap();
        assert_eq!(removed, 1);
        assert_eq!(
            dict.entries("きょう"),
            vec!["強".to_string()],
            "the unknown word survives"
        );
        assert!(path.with_extension("tsv.flags").exists());

        // Re-adding the entry must not be undone by a second run of the same cleanup.
        dict.add("きょう", "京");
        let removed = dict
            .prune_once("homophones", |reading, surface| {
                reading == "きょう" && surface == "京"
            })
            .unwrap();
        assert_eq!(removed, 0);
        assert_eq!(dict.entries("きょう").len(), 2);

        // A fresh dictionary on the same files also remembers the flag.
        let mut reopened = UserDictionary::open(&path).unwrap();
        let removed = reopened
            .prune_once("homophones", |_, _| true)
            .unwrap();
        assert_eq!(removed, 0);
    }

    #[test]
    fn missing_file_is_empty_not_an_error() {
        let dir = temp_dir();
        let dict = UserDictionary::open(dir.path().join("nope.tsv")).unwrap();
        assert!(dict.is_empty());
    }
}
