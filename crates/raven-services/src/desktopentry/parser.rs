//! Pure `&str → Option<DesktopEntry>` parser. No I/O, so it's trivially
//! testable and trivially parallel. The locale is a parameter — the
//! scanner resolves it once and passes it down.

use std::{collections::HashMap, path::PathBuf};

use super::{
    action::DesktopAction,
    entry::DesktopEntry,
    exec::parse_exec,
    locale::{LocaleResolver, Unescaper},
};

pub struct DesktopParser;

impl DesktopParser {
    /// Parse one desktop file against the system locale.
    pub fn parse_desktop(text: &str, id: &str) -> Option<DesktopEntry> {
        Self::parse_localized(text, id, &LocaleResolver::system_locale())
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
            generic_name: LocaleResolver::pick(&main, "GenericName", locale)
                .map(|v| Unescaper::unescape(v)),
            comment: LocaleResolver::pick(&main, "Comment", locale).map(|v| Unescaper::unescape(v)),
            icon: LocaleResolver::pick(&main, "Icon", locale).map(|v| Unescaper::unescape(v)),
            working_directory: main.get("Path").map(PathBuf::from),
            startup_wm_class: LocaleResolver::pick(&main, "StartupWMClass", locale)
                .map(|v| Unescaper::unescape(v)),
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

        let mut pending: HashMap<String, DesktopAction> = HashMap::new();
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
                DesktopAction {
                    id: action_id,
                    name: Unescaper::unescape(action_name),
                    icon: keys.get("Icon").map(|v| Unescaper::unescape(v)),
                    command,
                },
            );
        }
        // `Actions=` defines the shown order and membership; without the key
        // (tolerated) every group shows, alphabetically.
        match main.get("Actions") {
            Some(order) => {
                for id in Unescaper::split_list(&Unescaper::unescape(order)) {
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
        let e = DesktopParser::parse_localized(SAMPLE, "firefox", "en_US").expect("parses");
        assert_eq!(e.id, "firefox");
        assert_eq!(e.name, "Firefox");
        assert_eq!(e.generic_name.as_deref(), Some("Web Browser"));
        assert_eq!(e.comment.as_deref(), Some("Browse the Web\nfast"));
        assert_eq!(e.icon.as_deref(), Some("firefox"));
        assert_eq!(e.command, ["firefox", "--new-window"]);
        assert_eq!(e.try_exec.as_deref(), Some("firefox"));
        assert_eq!(e.working_directory.as_deref(), Some(std::path::Path::new("/home/u")));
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
        let en = DesktopParser::parse_localized(SAMPLE, "firefox", "en_US").unwrap();
        assert_eq!(en.name, "Firefox");
        let fr = DesktopParser::parse_localized(SAMPLE, "firefox", "fr").unwrap();
        assert_eq!(fr.name, "FenêFirefox");
        let fr_ca = DesktopParser::parse_localized(SAMPLE, "firefox", "fr_CA").unwrap();
        assert_eq!(fr_ca.name, "FenêFirefox");
        let de = DesktopParser::parse_localized(SAMPLE, "firefox", "de_DE").unwrap();
        assert_eq!(de.name, "Firefox");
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
        let e = DesktopParser::parse_localized(sample, "app", "").unwrap();
        let ids: Vec<&str> = e.actions.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["new-window", "private", "vanish"]);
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
        let e = DesktopParser::parse_localized(sample, "app", "").unwrap();
        let ids: Vec<&str> = e.actions.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(ids, ["alpha", "zeta"]);
    }

    #[test]
    fn rejects_non_applications_and_junk() {
        assert!(
            DesktopParser::parse_desktop("[Desktop Entry]\nType=Link\nName=Site\n", "x").is_none()
        );
        assert!(DesktopParser::parse_desktop("[Desktop Entry]\nType=Application\n", "x").is_none());
        assert!(DesktopParser::parse_desktop("", "x").is_none());
        assert!(DesktopParser::parse_desktop("# just a comment\n", "x").is_none());
    }

    #[test]
    fn field_codes_and_escapes_survive() {
        let e = DesktopParser::parse_desktop(
            "[Desktop Entry]\nType=Application\nName=A\\sB\nExec=env FOO=\"x y\" app %F %%\n",
            "a",
        )
        .unwrap();
        assert_eq!(e.name, "A B");
        assert_eq!(e.command, ["env", "FOO=x y", "app", "%"]);
    }
}
