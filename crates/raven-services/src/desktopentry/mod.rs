//! XDG `.desktop` entry support: scanning, parsing, indexing, icons,
//! and launching.

mod action;
mod entry;

pub use action::DesktopAction;
pub use entry::DesktopEntry;

use std::{
    collections::HashMap,
    os::unix::process::CommandExt,
    path::Path,
    process::{Command, Stdio},
};

use fuzzy_matcher::{skim::SkimMatcherV2, FuzzyMatcher};
use raven_core::error::LaunchError;
use raven_core::locale::{LocaleResolver, Unescaper};
use raven_core::log::Logger;
use raven_core::{log_info, log_warn};

const LOG: Logger = Logger::new("DesktopEntry");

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

/// Walks `$XDG_DATA_DIRS/applications` and parses each `.desktop` file.
/// Returns entries in XDG priority order (user dir first).
pub fn scan_applications() -> Vec<DesktopEntry> {
    let dirs = applications_dirs();
    let locale = LocaleResolver::system_locale();
    let mut entries = Vec::new();
    let mut scanned = 0u32;
    let mut skipped = 0u32;

    for dir in &dirs {
        for path in desktop_files(dir) {
            let id = desktop_id(&path, dir);
            scanned += 1;
            let text = match std::fs::read_to_string(&path) {
                Ok(t) => t,
                Err(e) => {
                    log_warn!(LOG, "skip {}: {e}", path.display());
                    skipped += 1;
                    continue;
                }
            };
            let Some(entry) = parse_localized(&text, &id, &locale) else {
                skipped += 1;
                continue;
            };
            entries.push(entry);
        }
    }
    log_info!(LOG, "scanned {scanned} files, kept {}, skipped {skipped}", entries.len());
    entries
}

/// Parse one desktop file against the system locale.
pub fn parse_desktop(text: &str, id: &str) -> Option<DesktopEntry> {
    parse_localized(text, id, &LocaleResolver::system_locale())
}

/// Parse with an explicit locale (`"fr_FR"`, `"de"`, …).
pub fn parse_localized(text: &str, id: &str, locale: &str) -> Option<DesktopEntry> {
    let mut group = String::new();
    let mut main: HashMap<String, String> = HashMap::new();
    let mut actions: HashMap<String, HashMap<String, String>> = HashMap::new();

    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('[') {
            group = rest.strip_suffix(']').unwrap_or(rest).to_string();
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        match group.as_str() {
            "Desktop Entry" => {
                main.insert(key.to_string(), value.to_string());
            }
            _ => {
                if let Some(action_id) = group.strip_prefix("Desktop Action ") {
                    actions
                        .entry(action_id.to_string())
                        .or_default()
                        .insert(key.to_string(), value.to_string());
                }
            }
        }
    }

    if main.get("Type").map(String::as_str) != Some("Application") {
        return None;
    }
    let name = Unescaper::unescape(&LocaleResolver::pick(&main, "Name", locale)?);
    if name.is_empty() {
        return None;
    }

    let list = |key: &str| -> Vec<String> {
        LocaleResolver::pick(&main, key, locale)
            .map(|v| Unescaper::split_list(&Unescaper::unescape(v)))
            .unwrap_or_default()
    };
    let flag = |key: &str| main.get(key).is_some_and(|v| v.trim() == "true");

    let mut entry = DesktopEntry {
        id: id.to_string(),
        name,
        generic_name: LocaleResolver::pick(&main, "GenericName", locale).map(|v| Unescaper::unescape(v)),
        comment: LocaleResolver::pick(&main, "Comment", locale).map(|v| Unescaper::unescape(v)),
        icon: LocaleResolver::pick(&main, "Icon", locale).map(|v| Unescaper::unescape(v)),
        working_directory: main.get("Path").map(std::path::PathBuf::from),
        startup_wm_class: LocaleResolver::pick(&main, "StartupWMClass", locale).map(|v| Unescaper::unescape(v)),
        categories: list("Categories"),
        keywords: list("Keywords"),
        only_show_in: list("OnlyShowIn"),
        not_show_in: list("NotShowIn"),
        try_exec: main.get("TryExec").map(|v| Unescaper::unescape(v)),
        no_display: flag("NoDisplay"),
        hidden: flag("Hidden"),
        run_in_terminal: flag("Terminal"),
        command: main.get("Exec").map(|v| parse_exec(v)).unwrap_or_default(),
        actions: Vec::new(),
    };
    entry.command.retain(|t| !t.is_empty());
    if entry.try_exec.as_deref().is_some_and(str::is_empty) {
        entry.try_exec = None;
    }

    let mut pending: HashMap<String, action::DesktopAction> = HashMap::new();
    for (action_id, keys) in actions {
        let (Some(action_name), Some(exec)) = (keys.get("Name"), keys.get("Exec")) else {
            continue;
        };
        let command: Vec<String> = parse_exec(exec)
            .into_iter()
            .filter(|t| !t.is_empty())
            .collect();
        if command.is_empty() {
            continue;
        }
        pending.insert(
            action_id.clone(),
            action::DesktopAction {
                id: action_id,
                name: Unescaper::unescape(action_name),
                icon: keys.get("Icon").map(|v| Unescaper::unescape(v)),
                command,
            },
        );
    }
    match main.get("Actions") {
        Some(order) => {
            for id in Unescaper::split_list(&Unescaper::unescape(order)) {
                if let Some(action) = pending.remove(&id) {
                    entry.actions.push(action);
                }
            }
        }
        None => {
            let mut all: Vec<action::DesktopAction> = pending.into_values().collect();
            all.sort_by(|a, b| a.id.cmp(&b.id));
            entry.actions = all;
        }
    }
    Some(entry)
}

fn applications_dirs() -> Vec<std::path::PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("HOME").map(std::path::PathBuf::from);
    if let Some(home) = &home {
        dirs.push(home.join(".local/share/applications"));
    }
    let data_home = std::env::var_os("XDG_DATA_HOME")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| home.iter().map(|h| h.join(".local/share")).next().unwrap_or_default());
    if !data_home.as_os_str().is_empty() {
        dirs.push(data_home.join("applications"));
    }
    let data_dirs = std::env::var("XDG_DATA_DIRS")
        .unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    for base in data_dirs.split(':').filter(|s| !s.is_empty()) {
        dirs.push(std::path::Path::new(base).join("applications"));
    }
    dirs
}

fn desktop_files(dir: &Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    walk(dir, &mut out);
    out
}

fn walk(dir: &Path, out: &mut Vec<std::path::PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else { return };
    for entry in read.flatten() {
        let path = entry.path();
        if path.is_dir() {
            walk(&path, out);
        } else if path.extension().is_some_and(|e| e == "desktop") {
            out.push(path);
        }
    }
}

fn desktop_id(path: &Path, base: &Path) -> String {
    let rel = path.strip_prefix(base).unwrap_or(path);
    rel.with_extension("")
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("-")
}

/// One process launch: argv, optional cwd, optional terminal wrapper.
pub(crate) struct Launch<'a> {
    argv: &'a [String],
    cwd: Option<&'a Path>,
    terminal_program: Option<String>,
}

impl<'a> Launch<'a> {
    const DEFAULT_TERMINAL: &'static str = "xterm";

    pub fn new(argv: &'a [String], cwd: Option<&'a Path>, terminal: bool) -> Self {
        let terminal_program = terminal.then(|| {
            std::env::var("TERMINAL")
                .ok()
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| Self::DEFAULT_TERMINAL.to_string())
        });
        Self { argv, cwd, terminal_program }
    }

    pub fn run(self) -> Result<(), LaunchError> {
        let (binary, args) = self.argv.split_first().ok_or(LaunchError::EmptyCommand)?;
        if let Some(dir) = self.cwd {
            LaunchError::check_cwd(dir)?;
        }
        let program = self.terminal_program.as_deref().unwrap_or(binary.as_str());
        let mut cmd = Command::new(program);
        if self.terminal_program.is_some() {
            cmd.arg("-e").arg(binary);
        }
        cmd.args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .process_group(0);
        if let Some(dir) = self.cwd {
            cmd.current_dir(dir);
        }
        let via_terminal = self.terminal_program.is_some();
        let mut child = cmd.spawn().map_err(|e| LaunchError::from_spawn(e, program, via_terminal))?;
        log_info!(LOG, "spawned {program} (pid {})", child.id());
        std::thread::spawn(move || { let _ = child.wait(); });
        Ok(())
    }
}

/// Parse an `Exec=` value into argv: handles double quotes + backslash escapes,
/// strips field codes (%f %F %u %U %i %c %k ...), turns `%%` into `%`.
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
        assert_eq!(parse_exec(r#"env FOO="a b" app --x %F"#), ["env", "FOO=a b", "app", "--x"]);
        assert_eq!(parse_exec("echo 100%%"), ["echo", "100%"]);
        assert_eq!(parse_exec("app --file=%f"), ["app", "--file="]);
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
        assert!(parse_exec("%u %F").is_empty());
        assert_eq!(parse_exec("app %x%"), ["app", "%x%"]);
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
        assert_eq!(hits.len(), 2);
        let hits = apps.fuzzy_search("fire", 10);
        assert_eq!(hits.len(), 3);
        let hits = apps.fuzzy_search("firefox", 10);
        assert_eq!(hits.len(), 1);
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
        assert_eq!(apps.heuristic_look_up("calculator").unwrap().id, "org.gnome.Calculator");
        assert_eq!(apps.heuristic_look_up("Calculator.desktop").unwrap().id, "org.gnome.Calculator");
        assert!(apps.heuristic_look_up("totally-unrelated").is_none());
    }

    #[test]
    fn spawn_rejects_empty_command() {
        let err = Launch::new(&[], None, false).run().unwrap_err();
        assert!(matches!(err, LaunchError::EmptyCommand));
    }

    #[test]
    fn spawn_runs_detached_and_returns() {
        let args = vec!["sh".to_string(), "-c".to_string(), "exit 0".to_string()];
        Launch::new(&args, Some(Path::new("/tmp")), false)
            .run()
            .expect("spawn should succeed");
    }
}
