//! raven-providers — wallpaper sources: local (wallhaven, konachan later).

use std::path::{Path, PathBuf};

pub const EXTENSIONS: &[&str] = &["jpg", "jpeg", "png", "webp", "bmp"];

/// Is this path a wallpaper file we know how to show?
pub fn is_wallpaper(path: &Path) -> bool {
    path.is_file()
        && path
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| EXTENSIONS.contains(&e.to_lowercase().as_str()))
            .unwrap_or(false)
}

/// A wallpaper entry: where it lives and what we call it.
#[derive(Debug, Clone)]
pub struct WallpaperItem {
    pub name: String,
    pub path: PathBuf,
}

impl WallpaperItem {
    pub fn new(path: PathBuf) -> Self {
        let name = path
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_string();
        Self { name, path }
    }
}

/// Local filesystem wallpaper source.
pub struct LocalProvider {
    pub dir: PathBuf,
}

impl LocalProvider {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    /// All wallpapers in the directory (non-recursive).
    pub fn list(&self) -> Vec<WallpaperItem> {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return Vec::new();
        };
        entries
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| is_wallpaper(p))
            .map(WallpaperItem::new)
            .collect()
    }

    /// Count wallpapers without building the full list.
    pub fn count(&self) -> usize {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return 0;
        };
        entries
            .filter_map(|e| e.ok())
            .filter(|e| is_wallpaper(&e.path()))
            .count()
    }

    /// Case-insensitive substring search by file name.
    pub fn search(&self, query: &str) -> Vec<WallpaperItem> {
        let query = query.to_lowercase();
        self.list()
            .into_iter()
            .filter(|item| item.name.to_lowercase().contains(&query))
            .collect()
    }
}
