//! Per-application opt-out: which programs the input method leaves alone.
//!
//! Users need a way to say "never switch into Japanese in this window". Games with their own
//! text handling, remote desktops, and editors with their own completion all break when an IME
//! eats keys, and every mainstream IME solves it with an exclusion list. This module is the
//! matching half only: it is pure string logic so the rules are unit-tested on every OS, while
//! each frontend supplies the process name of the focused window.
//!
//! Matching is deliberately simple and predictable — users type these by hand into a settings
//! GUI, not a regex engine:
//!
//! * case-insensitive;
//! * a bare name matches the process name only (`notepad.exe`), never a path;
//! * a name containing a separator (`/`, `\`) or ending in `.exe`, `.app` is matched against the
//!   full executable path as a suffix, so `C:\Windows\System32\notepad.exe` and
//!   `.../Microsoft Teams.app` work without the user pasting the whole path;
//! * `*` is the only wildcard and stands for any run of characters.

use serde::{Deserialize, Serialize};

/// Maximum number of exclusion entries accepted from `config.toml`.
pub const MAX_EXCLUSIONS: usize = 128;

/// Programs the IME must not interfere with.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppExclusions {
    /// Entries as written by the user; empty means "no exclusions".
    pub apps: Vec<String>,
}

impl AppExclusions {
    /// Exclusions from a list of patterns, dropping blanks and duplicates.
    pub fn from_patterns(patterns: impl IntoIterator<Item = impl Into<String>>) -> Self {
        let mut apps: Vec<String> = Vec::new();
        for pattern in patterns {
            let pattern = pattern.into().trim().to_string();
            if pattern.is_empty() || apps.iter().any(|seen| seen.eq_ignore_ascii_case(&pattern)) {
                continue;
            }
            apps.push(pattern);
        }
        AppExclusions { apps }
    }

    /// Whether `process_name` (for example `notepad.exe`) is excluded.
    ///
    /// `path` is the executable's full path when the frontend can obtain it; entries that look
    /// like paths are matched against it.
    pub fn excludes(&self, process_name: &str, path: Option<&str>) -> bool {
        self.apps
            .iter()
            .any(|pattern| matches_pattern(pattern, process_name, path))
    }

    /// Whether any entry excludes this program (opposite of [`Self::excludes`], for readability).
    pub fn allows(&self, process_name: &str, path: Option<&str>) -> bool {
        !self.excludes(process_name, path)
    }

    /// Trims entries, drops blanks and duplicates, and caps the list at [`MAX_EXCLUSIONS`].
    pub fn sanitized(mut self) -> Self {
        let mut apps = std::mem::take(&mut self.apps);
        apps.truncate(MAX_EXCLUSIONS);
        AppExclusions::from_patterns(apps)
    }
}

fn has_separator(pattern: &str) -> bool {
    pattern.contains('/') || pattern.contains('\\')
}

/// Whether `pattern` matches this program.
fn matches_pattern(pattern: &str, process_name: &str, path: Option<&str>) -> bool {
    let pattern = pattern.trim();
    if pattern.is_empty() {
        return false;
    }
    let process_name = process_name.to_ascii_lowercase();

    if !has_separator(pattern) {
        // A bare name is the process name, but a full path also satisfies it so that
        // `notepad.exe` keeps working wherever Windows installed it.
        let pattern = pattern.to_ascii_lowercase();
        if wildcard_match(&pattern, &process_name) {
            return true;
        }
        return path.is_some_and(|path| path_matches(&pattern, &path.to_ascii_lowercase()));
    }

    // A path (or bundle) pattern matches the reported path, or — when the frontend reports no
    // path — its own file name, which is all some hosts expose.
    let pattern = pattern.to_ascii_lowercase();
    if let Some(path) = path {
        if path_matches(&pattern, &path.to_ascii_lowercase()) {
            return true;
        }
    }
    file_name(&pattern).is_some_and(|name| wildcard_match(name, &process_name))
}

/// Path comparison: a suffix match unless the pattern has a wildcard, so an install directory
/// moving does not silently un-exclude a program.
fn path_matches(pattern: &str, path: &str) -> bool {
    if pattern.contains('*') || pattern.contains('?') {
        wildcard_match(pattern, path)
    } else {
        path.ends_with(pattern)
    }
}

/// File name part of a path-like pattern, if it has one.
fn file_name(pattern: &str) -> Option<&str> {
    let index = pattern.rfind(['/', '\\'])?;
    let name = &pattern[index + 1..];
    if name.is_empty() {
        None
    } else {
        Some(name)
    }
}

/// `*`-only wildcard match, case already normalised by the caller.
fn wildcard_match(pattern: &str, text: &str) -> bool {
    let pattern: Vec<char> = pattern.chars().collect();
    let text: Vec<char> = text.chars().collect();

    // Iterative glob with backtracking to the last `*`, so a pattern of many stars cannot blow the
    // stack the way naive recursion would.
    let (mut p, mut t) = (0usize, 0usize);
    let (mut star, mut resume) = (None::<usize>, 0usize);
    while t < text.len() {
        if p < pattern.len() && (pattern[p] == '?' || pattern[p] == text[t]) {
            p += 1;
            t += 1;
        } else if p < pattern.len() && pattern[p] == '*' {
            star = Some(p);
            resume = t;
            p += 1;
        } else if let Some(star_index) = star {
            p = star_index + 1;
            resume += 1;
            t = resume;
        } else {
            return false;
        }
    }
    while p < pattern.len() && pattern[p] == '*' {
        p += 1;
    }
    p == pattern.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exclusions(patterns: &[&str]) -> AppExclusions {
        AppExclusions::from_patterns(patterns.iter().copied())
    }

    #[test]
    fn an_empty_list_excludes_nothing() {
        let exclusions = AppExclusions::default();
        assert!(!exclusions.excludes("notepad.exe", None));
        assert!(exclusions.allows("notepad.exe", None));
    }

    #[test]
    fn a_bare_name_matches_the_process_name_case_insensitively() {
        let exclusions = exclusions(&["notepad.exe"]);
        assert!(exclusions.excludes("notepad.exe", None));
        assert!(exclusions.excludes("Notepad.EXE", None));
        assert!(!exclusions.excludes("notepadexe", None));
        assert!(!exclusions.excludes("notepad.exe.bak", None));
    }

    #[test]
    fn a_full_path_excludes_the_program_wherever_it_is_installed() {
        let exclusions = exclusions(&[r"C:\Program Files\Game\game.exe"]);
        assert!(exclusions.excludes("game.exe", Some(r"C:\Program Files\Game\game.exe")));
        assert!(
            exclusions.excludes("game.exe", None),
            "the file name alone also matches"
        );
        assert!(
            exclusions.excludes("game.exe", Some(r"C:\Other\game.exe")),
            "the file name matches regardless of the directory"
        );
    }

    #[test]
    fn wildcards_cover_games_with_launchers() {
        let exclusions = exclusions(&["*steam*"]);
        assert!(exclusions.excludes("steam.exe", None));
        assert!(exclusions.excludes("steamwebhelper.exe", None));
        assert!(exclusions.excludes(
            "x.exe",
            Some(r"C:\Steam\bin\cef\cef.win7\steamwebhelper.exe")
        ));
        assert!(!exclusions.excludes("epic.exe", None));
    }

    #[test]
    fn a_bundle_path_matches_the_bundle() {
        let teams = exclusions(&["/Applications/Microsoft Teams.app"]);
        // The frontend reports the bundle path.
        assert!(teams.excludes("Microsoft Teams", Some("/Applications/Microsoft Teams.app")));
        // A binary inside the bundle needs a wildcard, because its path is not a suffix of the
        // bundle path.
        assert!(!teams.excludes(
            "MSTeams",
            Some("/Applications/Microsoft Teams.app/Contents/MacOS/MSTeams")
        ));
        assert!(exclusions(&["*Microsoft Teams.app*"]).excludes(
            "MSTeams",
            Some("/Applications/Microsoft Teams.app/Contents/MacOS/MSTeams")
        ));
        // A different bundle with a similar name is not excluded.
        assert!(!teams.excludes("Slack", Some("/Applications/Slack.app")));
    }

    #[test]
    fn sanitize_drops_blanks_and_duplicates_and_caps_the_list() {
        let exclusions = AppExclusions::from_patterns([
            " notepad.exe ",
            "",
            "NOTEPAD.EXE",
            "game.exe",
            "game.exe",
        ]);
        assert_eq!(exclusions.apps, vec!["notepad.exe", "game.exe"]);

        let many: Vec<String> = (0..MAX_EXCLUSIONS + 10)
            .map(|index| format!("app{index}.exe"))
            .collect();
        let capped = AppExclusions::from_patterns(many).sanitized();
        assert_eq!(capped.apps.len(), MAX_EXCLUSIONS);
    }

    #[test]
    fn a_lone_star_excludes_everything_only_when_the_user_asked_for_it() {
        assert!(exclusions(&["*"]).excludes("anything.exe", None));
    }

    #[test]
    fn a_path_pattern_falls_back_to_its_file_name_without_a_path() {
        // Some hosts expose only the process name; refusing to match would silently disable the
        // exclusion there.
        assert!(exclusions(&["foo/bar"]).excludes("bar", None));
        assert!(exclusions(&["foo/bar"]).excludes("bar", Some("/opt/foo/bar")));
        assert!(!exclusions(&["foo/bar"]).excludes("baz", Some("/opt/foo/baz")));
    }

    #[test]
    fn round_trips_through_toml() {
        // Inside `config.toml` this becomes `[exclusions]` + `apps = [...]`.
        let exclusions = AppExclusions::from_patterns(["notepad.exe", "*steam*"]);
        let text = toml::to_string(&exclusions).unwrap();
        assert_eq!(text.trim(), "apps = [\"notepad.exe\", \"*steam*\"]");
        let parsed: AppExclusions = toml::from_str(&text).unwrap();
        assert_eq!(parsed, exclusions);
    }
}
