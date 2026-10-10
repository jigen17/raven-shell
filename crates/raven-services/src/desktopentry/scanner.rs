//! Directory walking and file reading — all the disk I/O lives here.
//!
//! The locale is resolved **once** per scan, not per file.

use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
};

use raven_core::xdg::XdgDirs;

use super::{entry::DesktopEntry, locale::LocaleResolver, parser::DesktopParser};

pub struct DesktopScanner;

impl DesktopScanner {
    /// Every application entry across the XDG application dirs.
    pub fn scan_applications() -> Vec<DesktopEntry> {
        Self::scan_dirs(&XdgDirs::applications_dirs())
    }

    /// Scan explicit directories (unit tests pass their own). Directory
    /// order is priority order; within one directory the walk order decides.
    pub fn scan_dirs(dirs: &[PathBuf]) -> Vec<DesktopEntry> {
        // Resolve the locale once for the whole scan.
        let locale = LocaleResolver::system_locale();
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        for dir in dirs {
            for (id, path) in Self::collect_files(dir, 0) {
                if !seen.insert(id.clone()) {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&path) else {
                    continue;
                };
                if let Some(entry) = DesktopParser::parse_localized(&text, &id, &locale) {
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
                for (sub_id, sub_path) in Self::collect_files(&path, depth + 1) {
                    out.push((format!("{name}-{sub_id}"), sub_path));
                }
            } else if name.ends_with(".desktop") {
                let id = name[..name.len() - ".desktop".len()].to_string();
                out.push((id, path));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_dirs_first_id_wins_and_ids_join_subdirs() {
        let base = std::env::temp_dir().join(format!("raven-scan-{}", std::process::id()));
        let a = base.join("a");
        let b = base.join("b");
        let sub = a.join("sub");
        fs::create_dir_all(&sub).unwrap();
        fs::create_dir_all(&b).unwrap();
        let app =
            |name: &str| format!("[Desktop Entry]\nType=Application\nName={name}\nExec=run\n");
        fs::write(a.join("dup.desktop"), app("First")).unwrap();
        fs::write(b.join("dup.desktop"), app("Second")).unwrap();
        fs::write(sub.join("deep.desktop"), app("Deep")).unwrap();
        fs::write(
            a.join("link.desktop"),
            "[Desktop Entry]\nType=Link\nName=x\n",
        )
        .unwrap();

        let entries = DesktopScanner::scan_dirs(&[a, b]);
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].name, "First");
        assert_eq!(
            entries
                .iter()
                .find(|e| e.id == "sub-deep")
                .map(|e| e.name.as_str()),
            Some("Deep")
        );
        let _ = fs::remove_dir_all(&base);
    }
}
