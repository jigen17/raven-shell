use std::{io, path::Path};

use super::spawn;

/// A `[Desktop Action <id>]` group from a .desktop file (e.g. "new-window").
#[derive(Debug, Clone)]
pub struct DesktopAction {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    /// Parsed argv with field codes (%u, %F, ...) already stripped.
    pub command: Vec<String>,
}

impl DesktopAction {
    /// Actions inherit cwd + terminal behaviour from their parent entry,
    /// so those get passed in. Usually you call `DesktopEntry::execute_action`.
    pub fn execute(&self, working_directory: Option<&Path>, terminal: bool) -> io::Result<()> {
        spawn(&self.command, working_directory, terminal)
    }
}
