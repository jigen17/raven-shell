use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

use raven_core::error::LaunchError;

use super::{Launch, action::DesktopAction};

#[derive(Debug, Clone, Default, PartialEq)]
pub struct DesktopEntry {
    /// Desktop file ID: filename without ".desktop" (subdirs joined with '-').
    pub id: String,
    pub name: String,
    pub generic_name: Option<String>,
    pub comment: Option<String>,
    pub icon: Option<String>,
    pub working_directory: Option<PathBuf>,
    /// `StartupWMClass=`; handy for matching a window's app_id to an entry.
    pub startup_wm_class: Option<String>,

    pub categories: Vec<String>,
    pub keywords: Vec<String>,
    /// `OnlyShowIn=` / `NotShowIn=` (compared against $XDG_CURRENT_DESKTOP).
    pub only_show_in: Vec<String>,
    pub not_show_in: Vec<String>,
    pub try_exec: Option<String>,

    pub no_display: bool,
    pub hidden: bool,
    pub run_in_terminal: bool,

    /// Parsed argv with field codes stripped. No raw Exec string kept.
    pub command: Vec<String>,
    pub actions: Vec<DesktopAction>,
}

impl DesktopEntry {
    /// Should this show up in a launcher on the given desktop(s)?
    /// Call once at load time, not on every search.
    pub fn is_visible(&self, current_desktops: &[String]) -> bool {
        if self.no_display || self.hidden {
            return false;
        }
        if !self.only_show_in.is_empty()
            && !self
                .only_show_in
                .iter()
                .any(|d| current_desktops.contains(d))
        {
            return false;
        }
        if self
            .not_show_in
            .iter()
            .any(|d| current_desktops.contains(d))
        {
            return false;
        }
        self.try_exec.as_deref().is_none_or(try_exec_exists)
    }

    pub fn execute_action(&self, action_id: &str) -> Result<(), LaunchError> {
        let action = self
            .actions
            .iter()
            .find(|a| a.id == action_id)
            .ok_or_else(|| LaunchError::ActionNotFound {
                entry_id: self.id.clone(),
                action_id: action_id.to_string(),
            })?;
        Launch::new(
            &action.command,
            self.working_directory.as_deref(),
            self.run_in_terminal,
        )
        .run()
    }

    pub fn execute(&self) -> Result<(), LaunchError> {
        Launch::new(
            &self.command,
            self.working_directory.as_deref(),
            self.run_in_terminal,
        )
        .run()
    }
}

fn is_executable(p: &Path) -> bool {
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

fn try_exec_exists(try_exec: &str) -> bool {
    if try_exec.contains('/') {
        return is_executable(Path::new(try_exec));
    }
    std::env::var_os("PATH")
        .map(|paths| std::env::split_paths(&paths).any(|dir| is_executable(&dir.join(try_exec))))
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    fn entry() -> DesktopEntry {
        DesktopEntry::default()
    }

    fn desks(names: &[&str]) -> Vec<String> {
        names.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn nodisplay_and_hidden_never_show() {
        let mut e = entry();
        e.no_display = true;
        assert!(!e.is_visible(&[]));
        e.no_display = false;
        e.hidden = true;
        assert!(!e.is_visible(&[]));
    }

    #[test]
    fn only_show_in_requires_a_matching_desktop() {
        let mut e = entry();
        e.only_show_in = vec!["KDE".into()];
        assert!(!e.is_visible(&[]));
        assert!(!e.is_visible(&desks(&["GNOME"])));
        assert!(e.is_visible(&desks(&["KDE"])));
        assert!(e.is_visible(&desks(&["GNOME", "KDE"])));
    }

    #[test]
    fn not_show_in_hides_for_that_desktop_only() {
        let mut e = entry();
        e.not_show_in = vec!["GNOME".into()];
        assert!(!e.is_visible(&desks(&["GNOME"])));
        assert!(e.is_visible(&desks(&["KDE"])));
        assert!(e.is_visible(&[]));
    }

    #[cfg(unix)]
    #[test]
    fn try_exec_absolute_path_must_be_an_executable_file() {
        let mut e = entry();
        e.try_exec = Some("/bin/sh".into());
        assert!(e.is_visible(&[]));
        e.try_exec = Some("/bin/raven-definitely-not-here".into());
        assert!(!e.is_visible(&[]));
        e.try_exec = Some(std::env::temp_dir().to_string_lossy().into_owned());
        assert!(!e.is_visible(&[]));
    }

    #[cfg(unix)]
    #[test]
    fn try_exec_bare_name_is_looked_up_on_path() {
        let mut e = entry();
        e.try_exec = Some("sh".into());
        assert!(e.is_visible(&[]));
        e.try_exec = Some("raven-no-such-binary-xyz".into());
        assert!(!e.is_visible(&[]));
    }

    #[cfg(unix)]
    #[test]
    fn non_executable_file_fails_try_exec() {
        let p = std::env::temp_dir().join(format!("raven-de-test-{}", std::process::id()));
        fs::write(&p, b"#!/bin/sh\n").unwrap();
        fs::set_permissions(&p, fs::Permissions::from_mode(0o644)).unwrap();
        assert!(!is_executable(&p));
        let mut e = entry();
        e.try_exec = Some(p.to_string_lossy().into_owned());
        assert!(!e.is_visible(&[]));
        fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(is_executable(&p));
        assert!(e.is_visible(&[]));
        fs::remove_file(&p).unwrap();
    }

    #[test]
    fn execute_action_with_unknown_id_is_action_not_found() {
        let e = entry();
        let err = e.execute_action("new-window").unwrap_err();
        assert!(matches!(err, LaunchError::ActionNotFound { .. }));
    }

    #[test]
    fn execute_with_empty_command_is_empty_command() {
        let e = entry();
        let err = e.execute().unwrap_err();
        assert!(matches!(err, LaunchError::EmptyCommand));
    }

    #[test]
    fn execute_spawns_a_real_process() {
        let mut e = entry();
        e.command = vec!["sh".into(), "-c".into(), "exit 0".into()];
        e.execute().expect("spawn should succeed");
    }
}
