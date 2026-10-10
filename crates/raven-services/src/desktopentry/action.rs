/// A `[Desktop Action <id>]` group from a .desktop file (e.g. "new-window").
#[derive(Debug, Clone, PartialEq)]
pub struct DesktopAction {
    pub id: String,
    pub name: String,
    pub icon: Option<String>,
    /// Parsed argv with field codes (%u, %F, ...) already stripped.
    pub command: Vec<String>,
}
