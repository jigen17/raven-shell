mod action;
mod entry;
mod icon;
mod scan;

pub use action::DesktopAction;
pub use entry::DesktopEntry;
pub use icon::IconIndex;
pub use scan::{applications_dirs, parse_desktop, scan_applications, scan_dirs};

use std::{
    collections::HashMap,
    io,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};

use fuzzy_matcher::{skim::SkimMatcherV2, FuzzyMatcher};

pub struct DesktopEntries {
    applications: Vec<DesktopEntry>,
    /// id -> index into `applications` (O(1) lookup).
    by_id: HashMap<String, usize>,
    matcher: SkimMatcherV2,
}

impl DesktopEntries {
    /// Pass entries in XDG priority order (user dir first, then system dirs):
    /// on duplicate ids the first one wins. Hidden / NoDisplay / wrong-desktop /
    /// missing-TryExec entries are filtered out here, once.
    pub fn new(entries: Vec<DesktopEntry>, current_desktops: &[String]) -> Self {
        let mut applications = Vec::new();
        let mut by_id = HashMap::new();
        for e in entries
            .into_iter()
            .filter(|e| e.is_visible(current_desktops))
        {
            if by_id.contains_key(&e.id) {
                continue;
            }
            by_id.insert(e.id.clone(), applications.len());
            applications.push(e);
        }
        Self {
            applications,
            by_id,
            matcher: SkimMatcherV2::default(),
        }
    }

    pub fn all(&self) -> &[DesktopEntry] {
        &self.applications
    }

    pub fn search_by_id(&self, id: &str) -> Option<&DesktopEntry> {
        let id = id.strip_suffix(".desktop").unwrap_or(id);
        self.by_id.get(id).map(|&i| &self.applications[i])
    }

    /// Best-effort match from a window's app_id to an entry.
    /// Order: exact id -> id (case-insens.) -> StartupWMClass
    ///        -> last segment of reverse-DNS id -> name.
    pub fn heuristic_look_up(&self, app_id: &str) -> Option<&DesktopEntry> {
        if let Some(e) = self.search_by_id(app_id) {
            return Some(e);
        }
        let lowered = app_id.to_lowercase();
        let needle = lowered.strip_suffix(".desktop").unwrap_or(&lowered);
        let apps = || self.applications.iter();

        apps()
            .find(|e| e.id.eq_ignore_ascii_case(needle))
            .or_else(|| {
                apps().find(|e| {
                    e.startup_wm_class
                        .as_deref()
                        .is_some_and(|c| c.eq_ignore_ascii_case(needle))
                })
            })
            .or_else(|| {
                apps().find(|e| {
                    e.id.rsplit('.')
                        .next()
                        .is_some_and(|last| last.eq_ignore_ascii_case(needle))
                })
            })
            .or_else(|| apps().find(|e| e.name.eq_ignore_ascii_case(needle)))
    }

    /// Fuzzy search over name (weighted x3), generic name, keywords, categories.
    pub fn fuzzy_search(&self, query: &str, limit: usize) -> Vec<&DesktopEntry> {
        let query = query.trim();
        if query.is_empty() {
            return Vec::new();
        }
        let mut scored: Vec<(i64, &DesktopEntry)> = self
            .applications
            .iter()
            .filter_map(|e| self.score(e, query).map(|s| (s, e)))
            .collect();
        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.name.cmp(&b.1.name)));
        scored.into_iter().take(limit).map(|(_, e)| e).collect()
    }

    fn score(&self, e: &DesktopEntry, q: &str) -> Option<i64> {
        let m = &self.matcher;
        let name = m.fuzzy_match(&e.name, q).map(|s| s * 3);
        let generic = e.generic_name.as_deref().and_then(|g| m.fuzzy_match(g, q));
        let keywords = e.keywords.iter().filter_map(|k| m.fuzzy_match(k, q)).max();
        let cats = e
            .categories
            .iter()
            .filter_map(|c| m.fuzzy_match(c, q))
            .max()
            .map(|s| s / 2);
        [name, generic, keywords, cats].into_iter().flatten().max()
    }
}

/// Shared spawn logic for entries and actions.
/// Detached (own process group, stdio -> null) so apps survive the shell,
/// and a tiny thread reaps the child so no zombies pile up.
pub(crate) fn spawn(command: &[String], cwd: Option<&Path>, terminal: bool) -> io::Result<()> {
    if command.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "empty command"));
    }
    let mut argv: Vec<String> = Vec::with_capacity(command.len() + 2);
    if terminal {
        argv.push(std::env::var("TERMINAL").unwrap_or_else(|_| "xterm".into()));
        argv.push("-e".into());
    }
    argv.extend(command.iter().cloned());

    let mut cmd = Command::new(&argv[0]);
    cmd.args(&argv[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    if let Some(dir) = cwd {
        cmd.current_dir(dir);
    }
    let mut child = cmd.spawn()?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Parse an `Exec=` value into argv: handles double quotes + backslash escapes,
/// strips field codes (%f %F %u %U %i %c %k ...), turns `%%` into `%`.
/// (%i / %c are just dropped, not expanded.)
pub fn parse_exec(exec: &str) -> Vec<String> {
    let mut tokens: Vec<String> = Vec::new();
    let (mut cur, mut in_tok, mut in_quotes) = (String::new(), false, false);
    let mut chars = exec.chars();

    while let Some(c) = chars.next() {
        match c {
            '\\' if in_quotes => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                }
            }
            '"' | '\'' => {
                in_quotes = !in_quotes;
                in_tok = true;
            }
            c if c.is_whitespace() && !in_quotes => {
                if in_tok {
                    tokens.push(std::mem::take(&mut cur));
                    in_tok = false;
                }
            }
            c => {
                cur.push(c);
                in_tok = true;
            }
        }
    }
    if in_tok {
        tokens.push(cur);
    }

    tokens
        .into_iter()
        .filter_map(|t| {
            let mut out = String::with_capacity(t.len());
            let mut it = t.chars().peekable();
            while let Some(c) = it.next() {
                if c != '%' {
                    out.push(c);
                    continue;
                }
                match it.peek() {
                    Some('%') => {
                        out.push('%');
                        it.next();
                    }
                    Some(n) if "fFuUdDnNickvm".contains(*n) => {
                        it.next();
                    }
                    _ => out.push('%'),
                }
            }
            (!out.is_empty()).then_some(out)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exec_parsing() {
        assert_eq!(parse_exec("firefox %u"), ["firefox"]);
        assert_eq!(
            parse_exec(r#"env FOO="a b" app --x %F"#),
            ["env", "FOO=a b", "app", "--x"]
        );
        assert_eq!(parse_exec("echo 100%%"), ["echo", "100%"]);
        assert_eq!(parse_exec("app --file=%f"), ["app", "--file="]);
        // single quotes too, per real-world desktop files
        assert_eq!(parse_exec("env FOO='a b' app"), ["env", "FOO=a b", "app"]);
    }

    #[test]
    fn lookups() {
        let e = |id: &str, name: &str, wm: Option<&str>| DesktopEntry {
            id: id.into(),
            name: name.into(),
            startup_wm_class: wm.map(Into::into),
            command: vec![id.into()],
            ..Default::default()
        };
        let apps = DesktopEntries::new(
            vec![
                e("org.mozilla.firefox", "Firefox", None),
                e("code", "Visual Studio Code", Some("Code")),
            ],
            &[],
        );
        assert!(apps.search_by_id("code.desktop").is_some());
        assert_eq!(apps.heuristic_look_up("firefox").unwrap().name, "Firefox");
        assert_eq!(apps.heuristic_look_up("CODE").unwrap().id, "code");
        assert_eq!(apps.fuzzy_search("vscode", 5).len(), 1);
    }

    #[test]
    fn all_field_codes_are_stripped() {
        assert_eq!(
            parse_exec("app %f %F %u %U %d %D %n %N %v %m %i %c %k --flag"),
            ["app", "--flag"]
        );
        // A command that is only field codes collapses to nothing.
        assert!(parse_exec("%u %F").is_empty());
        // Unknown codes are kept verbatim rather than dropped.
        assert_eq!(parse_exec("app %x%"), ["app", "%x%"]);
    }

    #[test]
    fn exec_quotes_escapes_and_whitespace() {
        assert_eq!(parse_exec("  a   b  "), ["a", "b"]);
        assert_eq!(
            parse_exec(r#"app "one two" "say \"hi\"""#),
            ["app", "one two", r#"say "hi""#]
        );
        // Backslash inside quotes escapes the next character (incl. spaces).
        assert_eq!(parse_exec(r#"app "a\ b""#), ["app", "a b"]);
        // Unterminated quote still yields a token instead of panicking.
        assert_eq!(parse_exec("app \"oops"), ["app", "oops"]);
    }

    #[test]
    fn first_id_wins_and_invisible_entries_are_dropped() {
        let e = |id: &str, name: &str, no_display: bool| DesktopEntry {
            id: id.into(),
            name: name.into(),
            command: vec![id.into()],
            no_display,
            ..Default::default()
        };
        let apps = DesktopEntries::new(
            vec![
                e("app", "First", false),
                e("app", "Second", false),
                e("stealth", "Hidden", true),
                e("other", "Other", false),
            ],
            &[],
        );
        assert_eq!(apps.all().len(), 2);
        assert_eq!(apps.search_by_id("app").unwrap().name, "First");
    }

    #[test]
    fn fuzzy_search_respects_limit_and_empty_query() {
        let e = |id: &str, name: &str| DesktopEntry {
            id: id.into(),
            name: name.into(),
            command: vec![id.into()],
            ..Default::default()
        };
        let apps = DesktopEntries::new(
            vec![
                e("firefox", "Firefox"),
                e("files", "Files"),
                e("firmware", "Firmware Setup"),
                e("firewall", "Firewall"),
            ],
            &[],
        );
        assert!(apps.fuzzy_search("", 5).is_empty());
        assert!(apps.fuzzy_search("   ", 5).is_empty());
        let hits = apps.fuzzy_search("fire", 2);
        assert_eq!(hits.len(), 2); // three candidates ("Files" doesn't match), limit 2
        let hits = apps.fuzzy_search("fire", 10);
        assert_eq!(hits.len(), 3);
        let hits = apps.fuzzy_search("firefox", 10);
        assert_eq!(hits.len(), 1); // only Firefox matches the full name
        assert_eq!(hits[0].id, "firefox");
    }

    #[test]
    fn heuristic_matches_reverse_dns_last_segment() {
        let e = DesktopEntry {
            id: "org.gnome.Calculator".into(),
            name: "Calculator".into(),
            command: vec!["gnome-calculator".into()],
            ..Default::default()
        };
        let apps = DesktopEntries::new(vec![e], &[]);
        assert_eq!(
            apps.heuristic_look_up("calculator").unwrap().id,
            "org.gnome.Calculator"
        );
        assert_eq!(
            apps.heuristic_look_up("Calculator.desktop").unwrap().id,
            "org.gnome.Calculator"
        );
        assert!(apps.heuristic_look_up("totally-unrelated").is_none());
    }

    #[test]
    fn spawn_rejects_empty_command() {
        let err = spawn(&[], None, false).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[test]
    fn spawn_runs_detached_and_returns() {
        spawn(
            &["sh".into(), "-c".into(), "exit 0".into()],
            Some(Path::new("/tmp")),
            false,
        )
        .expect("spawn should succeed");
    }
}
