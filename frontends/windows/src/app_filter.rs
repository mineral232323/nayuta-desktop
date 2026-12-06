//! Which application is in front, and whether the user asked us to leave it alone.
//!
//! The matching rules themselves live in [`nayuta_proto::exclusion`] so the settings GUI and every
//! frontend agree; this module only answers "who is focused" and caches the answer.
//!
//! The lookup is injected (`&dyn Fn`) rather than called directly so the cache is unit-testable on
//! every OS: on Windows the text service asks Win32, and here it can be a closure.

use std::fmt;

use nayuta_proto::exclusion::AppExclusions;

/// The application owning the focused window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessIdentity {
    /// File name, as TSF sees it (`notepad.exe`, `MSTeams`). Matched against bare patterns.
    pub name: String,
    /// Full executable or bundle path, when the host lets us read it.
    pub path: Option<String>,
}

impl ProcessIdentity {
    /// Identity from a full path: the file name is derived, never passed in twice.
    pub fn from_path(path: &str) -> Self {
        ProcessIdentity {
            name: file_name(path).to_string(),
            path: Some(path.to_string()),
        }
    }

    /// Identity from a name only (what a sandboxed host may be limited to).
    pub fn from_name(name: &str) -> Self {
        ProcessIdentity {
            name: name.to_string(),
            path: None,
        }
    }
}

impl fmt::Display for ProcessIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.path {
            Some(path) => write!(f, "{} ({path})", self.name),
            None => f.write_str(&self.name),
        }
    }
}

/// Last file name component of a Windows or POSIX path.
pub fn file_name(path: &str) -> &str {
    match path.rfind(['/', '\\']) {
        Some(index) if index + 1 < path.len() => &path[index + 1..],
        _ => path,
    }
}

/// The focused window and the process behind it, re-queried only when focus moves.
///
/// `OnTestKeyDown` runs for every key press, so opening a process handle and reading its image
/// path per keystroke would be wasteful — and on a sandboxed host it can fail, which is exactly
/// when it is slow. The cache makes the common case (same window, many keystrokes) a comparison.
#[derive(Debug, Default)]
pub struct FocusedApp {
    hwnd: Option<u64>,
    identity: Option<ProcessIdentity>,
}

impl FocusedApp {
    /// Cache with nothing known yet.
    pub fn new() -> Self {
        FocusedApp::default()
    }

    /// Window handle of the last lookup, if any.
    pub fn hwnd(&self) -> Option<u64> {
        self.hwnd
    }

    /// The application behind the focused window, if it could be identified.
    pub fn identity(&self) -> Option<&ProcessIdentity> {
        self.identity.as_ref()
    }

    /// Re-queries the process when `hwnd` differs from the cached one.
    ///
    /// `lookup` is called at most once per focus change. A failed lookup is remembered for that
    /// window too: retrying it on every keystroke would make typing in a protected host slow
    /// without ever succeeding.
    pub fn refresh(&mut self, hwnd: u64, lookup: impl FnOnce() -> Option<ProcessIdentity>) {
        if self.hwnd == Some(hwnd) {
            return;
        }
        self.hwnd = Some(hwnd);
        self.identity = lookup();
    }

    /// Forgets the cached window, so the next call re-queries even if focus returns to it.
    pub fn invalidate(&mut self) {
        self.hwnd = None;
        self.identity = None;
    }

    /// Whether the user excluded the focused application.
    pub fn is_excluded(&self, exclusions: &AppExclusions) -> bool {
        match &self.identity {
            Some(identity) => exclusions.excludes(&identity.name, identity.path.as_deref()),
            // An unidentifiable host is not an excluded one: losing the exclusion is a minor
            // annoyance, losing Japanese input is a bug report.
            None => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn exclusions(patterns: &[&str]) -> AppExclusions {
        AppExclusions::from_patterns(patterns.iter().copied())
    }

    #[test]
    fn a_path_yields_its_file_name() {
        assert_eq!(file_name(r"C:\Windows\System32\notepad.exe"), "notepad.exe");
        assert_eq!(file_name("/Applications/Slack.app"), "Slack.app");
        assert_eq!(file_name("notepad.exe"), "notepad.exe");
        // A trailing separator is not a file name.
        assert_eq!(file_name(r"C:\Games\"), r"C:\Games\");
    }

    #[test]
    fn identity_from_a_path_keeps_both_forms() {
        let identity = ProcessIdentity::from_path(r"C:\Program Files\Game\game.exe");
        assert_eq!(identity.name, "game.exe");
        assert_eq!(
            identity.path.as_deref(),
            Some(r"C:\Program Files\Game\game.exe")
        );
        assert_eq!(
            identity.to_string(),
            r"game.exe (C:\Program Files\Game\game.exe)"
        );
    }

    #[test]
    fn the_lookup_runs_only_when_focus_moves() {
        let mut app = FocusedApp::new();
        let mut calls = 0;

        app.refresh(1, || {
            calls += 1;
            Some(ProcessIdentity::from_path(r"C:\Games\game.exe"))
        });
        app.refresh(1, || {
            calls += 1;
            Some(ProcessIdentity::from_path(r"C:\Other\other.exe"))
        });
        assert_eq!(calls, 1, "same window keeps the cached identity");
        assert_eq!(
            app.identity().map(|identity| identity.name.as_str()),
            Some("game.exe")
        );

        app.refresh(2, || {
            calls += 1;
            Some(ProcessIdentity::from_path(r"C:\Other\other.exe"))
        });
        assert_eq!(calls, 2);
        assert_eq!(
            app.identity().map(|identity| identity.name.as_str()),
            Some("other.exe")
        );
    }

    #[test]
    fn a_failed_lookup_is_not_retried_for_the_same_window() {
        let mut app = FocusedApp::new();
        let mut calls = 0;
        app.refresh(7, || {
            calls += 1;
            None
        });
        app.refresh(7, || {
            calls += 1;
            None
        });
        assert_eq!(
            calls, 1,
            "a protected host must not be probed per keystroke"
        );
        assert!(app.identity().is_none());
        assert!(app.hwnd() == Some(7));
    }

    #[test]
    fn invalidate_forces_a_new_lookup() {
        let mut app = FocusedApp::new();
        app.refresh(3, || Some(ProcessIdentity::from_name("a.exe")));
        app.invalidate();
        assert!(app.identity().is_none());
        let mut calls = 0;
        app.refresh(3, || {
            calls += 1;
            Some(ProcessIdentity::from_name("a.exe"))
        });
        assert_eq!(calls, 1);
    }

    #[test]
    fn an_unknown_application_is_never_excluded() {
        let app = FocusedApp::new();
        assert!(!app.is_excluded(&exclusions(&["*"])));
    }

    #[test]
    fn exclusion_uses_both_the_name_and_the_path() {
        let mut app = FocusedApp::new();
        app.refresh(1, || {
            Some(ProcessIdentity::from_path(
                r"C:\Program Files\Game\game.exe",
            ))
        });
        assert!(app.is_excluded(&exclusions(&["game.exe"])));
        assert!(app.is_excluded(&exclusions(&[r"C:\Program Files\Game\game.exe"])));
        assert!(!app.is_excluded(&exclusions(&["notepad.exe"])));

        // A host that only exposes a name still matches bare patterns.
        let mut named = FocusedApp::new();
        named.refresh(2, || Some(ProcessIdentity::from_name("MSTeams")));
        assert!(named.is_excluded(&exclusions(&["msteams"])));
        assert!(!named.is_excluded(&exclusions(&["slack"])));
    }
}
