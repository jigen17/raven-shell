//! XDG `.desktop` entry support: scanning, parsing, indexing, icons,
//! and launching. Split by phase:
//!
//! ```text
//! scanner (I/O) → parser (pure) → DesktopEntries (immutable index)
//!                                  → fuzzy_search / launch
//! ```

mod action;
mod entries;
mod entry;
mod error;
mod exec;
mod icon;
mod locale;
mod parser;
mod scanner;

pub use action::DesktopAction;
pub use entries::DesktopEntries;
pub use entry::DesktopEntry;
pub use error::LaunchError;
pub use exec::{parse_exec, spawn_process};
pub use icon::IconIndex;
pub use locale::{LocaleResolver, Unescaper};
pub use parser::DesktopParser;
pub use scanner::DesktopScanner;

/// Shorthand the rest of the workspace already uses.
pub fn scan_applications() -> Vec<DesktopEntry> {
    DesktopScanner::scan_applications()
}

/// Shorthand: parse one desktop file against the system locale.
pub fn parse_desktop(text: &str, id: &str) -> Option<DesktopEntry> {
    DesktopParser::parse_desktop(text, id)
}

/// Shorthand: XDG application directories.
pub fn applications_dirs() -> Vec<std::path::PathBuf> {
    raven_core::xdg::XdgDirs::applications_dirs()
}
