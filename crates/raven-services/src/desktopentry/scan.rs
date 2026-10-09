//! XDG application scan: read `*.desktop` files into [`DesktopEntry`]s.
//!
//! Directories are visited in XDG priority order (user dir first), so a
//! duplicate id is already resolved when [`scan_dirs`] returns — the same
//! first-wins rule [`super::DesktopEntries`] applies at load time.

use std::{
    collections::{HashMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use super::{action::DesktopAction, entry::DesktopEntry, parse_exec};

/// `$XDG_DATA_HOME/applications` then each `$XDG_DATA_DIRS/applications`
/// (defaults `~/.local/share` and `/usr/local/share:/usr/share`).
pub fn applications_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let home = std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
    if let Some(home) = home {
        dirs.push(home.join("applications"));
    }
    for base in data_dirs() {
        dirs.push(base.join("applications"));
    }
    dirs
}

/// `$XDG_DATA_DIRS` split, defaulting per the XDG spec.
fn data_dirs() -> Vec<PathBuf> {
    let raw = std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
    raw.split(':').filter(|s| !s.is_empty()).map(PathBuf::from).collect()
}

/// Every application entry across `dirs`, first id winning.
pub fn scan_applications() -> Vec<DesktopEntry> {
    scan_dirs(&applications_dirs())
}

/// Scan explicit directories (unit tests pass their own). Directory order
/// is priority order; within one directory the walk order decides.
pub fn scan_dirs(dirs: &[PathBuf]) -> Vec<DesktopEntry> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        for (id, path) in collect_files(dir, 0) {
            if !seen.insert(id.clone()) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            if let Some(entry) = parse_desktop(&text, &id) {
                out.push(entry);
            }
        }
    }
    out
}

/// All `*.desktop` files under `dir`, mapped to their desktop-file ids
/// (subdirectories join with `-`, the spec's id form).
fn collect_files(dir: &Path, depth: usize) -> Vec<(String, PathBuf)> {
    if depth > 8 {
        return Vec::new();
    }
    let Ok(rd) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for item in rd.flatten() {
        let path = item.path();
        let name = item.file_name().to_string_lossy().into_owned();
        if path.is_dir() {
            for (sub_id, sub_path) in collect_files(&path, depth + 1) {
                out.push((format!("{name}-{sub_id}"), sub_path));
            }
        } else if name.ends_with(".desktop") {
            let id = name[..name.len() - ".desktop".len()].to_string();
            out.push((id, path));
        }
    }
    out
}

/// Parse one desktop file against the system locale. `None` when it isn't
/// a launchable application (wrong `Type`, no `Name`) — else optional.
pub fn parse_desktop(text: &str, id: &str) -> Option<DesktopEntry> {
    parse_localized(text, id, &system_locale())
}

/// [`parse_desktop`] with an explicit locale (`"fr_FR"`, `"de"`, …) — what
/// the locale-aware tests call. Localized keys (`Name[fr]`) win over the
/// bare ones when they match.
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
        if group == "Desktop Entry" {
            main.insert(key.to_string(), value.to_string());
        } else if let Some(action_id) = group.strip_prefix("Desktop Action ") {
            actions
                .entry(action_id.to_string())
                .or_default()
                .insert(key.to_string(), value.to_string());
        }
    }

    if main.get("Type").map(String::as_str) != Some("Application") {
        return None;
    }
    let name = unescape(&pick(&main, "Name", locale)?);
    if name.is_empty() {
        return None;
    }

    let list = |key: &str| -> Vec<String> {
        pick(&main, key, locale)
            .map(|v| split_list(&unescape(v)))
            .unwrap_or_default()
    };
    let flag = |key: &str| main.get(key).is_some_and(|v| v.trim() == "true");

    let mut entry = DesktopEntry {
        id: id.to_string(),
        name,
        generic_name: pick(&main, "GenericName", locale).map(|v| unescape(v)),
        comment: pick(&main, "Comment", locale).map(|v| unescape(v)),
        icon: pick(&main, "Icon", locale).map(|v| unescape(v)),
        working_directory: main.get("Path").map(PathBuf::from),
        startup_wm_class: main.get("StartupWMClass").map(|v| unescape(v)),
        categories: list("Categories"),
        keywords: list("Keywords"),
        only_show_in: list("OnlyShowIn"),
        not_show_in: list("NotShowIn"),
        try_exec: main.get("TryExec").map(|v| unescape(v)),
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

    let mut pending: HashMap<String, DesktopAction> = HashMap::new();
    for (action_id, keys) in actions {
        let (Some(action_name), Some(exec)) = (keys.get("Name"), keys.get("Exec")) else {
            continue;
        };
        let command: Vec<String> = parse_exec(exec).into_iter().filter(|t| !t.is_empty()).collect();
        if command.is_empty() {
            continue;
        }
        pending.insert(
            action_id.clone(),
            DesktopAction {
                id: action_id,
                name: unescape(action_name),
                icon: keys.get("Icon").map(|v| unescape(v)),
                command,
            },
        );
    }
    // `Actions=` defines the shown order and membership; without the key
    // (tolerated) every group shows, alphabetically.
    match main.get("Actions") {
        Some(order) => {
            for id in split_list(&unescape(order)) {
                if let Some(action) = pending.remove(&id) {
                    entry.actions.push(action);
                }
            }
        }
        None => {
            let mut all: Vec<DesktopAction> = pending.into_values().collect();
            all.sort_by(|a, b| a.id.cmp(&b.id));
            entry.actions = all;
        }
    }
    Some(entry)
}

/// `$LC_MESSAGES` (else `$LANG`) reduced to `language_TERRITORY`, codeset
/// and modifier dropped — what localized keys are matched against.
fn system_locale() -> String {
    let raw = std::env::var("LC_MESSAGES")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| std::env::var("LANG").ok().filter(|s| !s.is_empty()))
        .unwrap_or_default();
    let no_codeset = raw.split('.').next().unwrap_or("");
    match no_codeset.split_once('@') {
        Some((head, _)) => head.to_string(),
        None => no_codeset.to_string(),
    }
}

/// `key[<locale>]` exact, then `key[<language>]`, then bare `key`.
fn pick<'a>(map: &'a HashMap<String, String>, key: &str, locale: &str) -> Option<&'a String> {
    if !locale.is_empty() {
        if let Some(v) = map.get(&format!("{key}[{locale}]")) {
            return Some(v);
        }
        let lang = locale.split(['_', '@']).next().unwrap_or(locale);
        if lang != locale {
            if let Some(v) = map.get(&format!("{key}[{lang}]")) {
                return Some(v);
            }
        }
    }
    map.get(key)
}

/// Desktop-entry string escapes: `\s \n \t \r \\`.
fn unescape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('s') => out.push(' '),
            Some('n') => out.push('\n'),
            Some('t') => out.push('\t'),
            Some('r') => out.push('\r'),
            Some('\\') => out.push('\\'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// `;`-separated list with empty trailing slots dropped.
fn split_list(v: &str) -> Vec<String> {
    v.split(';').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = "\
[Desktop Entry]
Type=Application
Name=Firefox
Name[fr]=FenêFirefox
GenericName=Web Browser
Comment=Browse the Web\\nfast
Icon=firefox
Exec=firefox --new-window %u
TryExec=firefox
Path=/home/u
StartupWMClass=Navigator
Categories=Network;WebBrowser;
Keywords=internet;www;
OnlyShowIn=GNOME;
NotShowIn=KDE;
NoDisplay=false
Hidden=true
Terminal=false

[Desktop Action new-window]
Name=New Window
Exec=firefox --new-window

[Desktop Action private]
Name=Private Window
Exec=firefox --private-window
";

    #[test]
    fn parses_a_full_application() {
        let e = parse_localized(SAMPLE, "firefox", "en_US").expect("parses");
        assert_eq!(e.id, "firefox");
        assert_eq!(e.name, "Firefox");
        assert_eq!(e.generic_name.as_deref(), Some("Web Browser"));
        assert_eq!(e.comment.as_deref(), Some("Browse the Web\nfast"));
        assert_eq!(e.icon.as_deref(), Some("firefox"));
        assert_eq!(e.command, ["firefox", "--new-window"]);
        assert_eq!(e.try_exec.as_deref(), Some("firefox"));
        assert_eq!(e.working_directory.as_deref(), Some(Path::new("/home/u")));
        assert_eq!(e.startup_wm_class.as_deref(), Some("Navigator"));
        assert_eq!(e.categories, ["Network", "WebBrowser"]);
        assert_eq!(e.keywords, ["internet", "www"]);
        assert_eq!(e.only_show_in, ["GNOME"]);
        assert_eq!(e.not_show_in, ["KDE"]);
        assert!(!e.no_display);
        assert!(e.hidden);
        assert!(!e.run_in_terminal);
        assert_eq!(e.actions.len(), 2);
        assert_eq!(e.actions[0].id, "new-window");
        assert_eq!(e.actions[0].name, "New Window");
        assert_eq!(e.actions[1].id, "private");
        assert_eq!(e.actions[1].command, ["firefox", "--private-window"]);
    }

    #[test]
    fn localized_name_wins_for_matching_locale_only() {
        let en = parse_localized(SAMPLE, "firefox", "en_US").unwrap();
        assert_eq!(en.name, "Firefox");
        let fr = parse_localized(SAMPLE, "firefox", "fr").unwrap();
        assert_eq!(fr.name, "FenêFirefox");
        let fr_ca = parse_localized(SAMPLE, "firefox", "fr_CA").unwrap();
        assert_eq!(fr_ca.name, "FenêFirefox"); // falls back to Name[fr]
        let de = parse_localized(SAMPLE, "firefox", "de_DE").unwrap();
        assert_eq!(de.name, "Firefox"); // no de key → bare
    }

    #[test]
    fn actions_key_defines_order_and_membership() {
        let sample = "\
[Desktop Entry]
Type=Application
Name=App
Actions=new-window;private;vanish;
[Desktop Action new-window]
Name=New Window
Exec=app --new
[Desktop Action private]
Name=Private Window
Exec=app --private
[Desktop Action vanish]
Name=Third
Exec=app --third
[Desktop Action stray]
Name=Stray
Exec=app --stray
";
        let e = parse_localized(sample, "app", "").unwrap();
        let ids: Vec<&str> = e.actions.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["new-window", "private", "vanish"]); // Actions= order, stray dropped
    }

    #[test]
    fn no_actions_key_keeps_all_groups_alphabetically() {
        let sample = "\
[Desktop Entry]
Type=Application
Name=App
[Desktop Action zeta]
Name=Z
Exec=app z
[Desktop Action alpha]
Name=A
Exec=app a
";
        let e = parse_localized(sample, "app", "").unwrap();
        let ids: Vec<&str> = e.actions.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["alpha", "zeta"]);
    }

    #[test]
    fn rejects_non_applications_and_junk() {
        assert!(parse_desktop("[Desktop Entry]\nType=Link\nName=Site\n", "x").is_none());
        assert!(parse_desktop("[Desktop Entry]\nType=Application\n", "x").is_none());
        assert!(parse_desktop("", "x").is_none());
        assert!(parse_desktop("# just a comment\n", "x").is_none());
    }

    #[test]
    fn field_codes_and_escapes_survive() {
        let e = parse_desktop(
            "[Desktop Entry]\nType=Application\nName=A\\sB\nExec=env FOO=\"x y\" app %F %%\n",
            "a",
        )
        .unwrap();
        assert_eq!(e.name, "A B");
        assert_eq!(e.command, ["env", "FOO=x y", "app", "%"]);
    }

    #[test]
    fn scan_dirs_first_id_wins_and_ids_join_subdirs() {
        let base = std::env::temp_dir().join(format!("raven-scan-{}", std::process::id()));
        let a = base.join("a");
        let b = base.join("b");
        let sub = a.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&b).unwrap();
        let app = |name: &str| format!("[Desktop Entry]\nType=Application\nName={name}\nExec=run\n");
        fs::write(a.join("dup.desktop"), app("First")).unwrap();
        fs::write(b.join("dup.desktop"), app("Second")).unwrap();
        fs::write(sub.join("deep.desktop"), app("Deep")).unwrap();
        fs::write(a.join("link.desktop"), "[Desktop Entry]\nType=Link\nName=x\n").unwrap();

        let entries = scan_dirs(&[a, b]);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "First"); // dir a beats dir b
        assert_eq!(
            entries.iter().find(|e| e.id == "sub-deep").map(|e| e.name.as_str()),
            Some("Deep")
        );
        let _ = fs::remove_dir_all(&base);
    }
}
