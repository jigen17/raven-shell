//! Icon lookup: map an `Icon=` name to a file on disk, once.
//!
//! A flat index of every raster/SVG file under the standard icon roots,
//! keyed by lowercased stem. Bigger beats smaller, scalable beats every
//! fixed size, PNG beats SVG (cheaper to decode); ties go to the earlier
//! root (user dirs come first).

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use raven_core::xdg::XdgDirs;

#[derive(Default)]
pub struct IconIndex {
    map: HashMap<String, PathBuf>,
}

impl IconIndex {
    /// Build from the standard XDG icon roots.
    pub fn build() -> Self {
        Self::from_roots(&XdgDirs::icon_roots())
    }

    /// Index explicit roots (unit tests pass their own).
    pub fn from_roots(roots: &[PathBuf]) -> Self {
        let mut idx = Self::default();
        for root in roots {
            idx.walk(root, root, 0);
        }
        idx
    }

    /// Resolve an icon name to a path. Absolute paths (`Icon=/foo/bar.png`)
    /// are returned directly; everything else is looked up by lowercased
    /// stem in the index. Returns an owned `PathBuf` because the absolute
    /// path case borrows from `name`, not from `self`.
    pub fn get(&self, name: &str) -> Option<PathBuf> {
        // Absolute path in Icon= — use it directly.
        if name.starts_with('/') {
            let p = PathBuf::from(name);
            return p.exists().then_some(p);
        }
        self.map.get(&name.to_lowercase()).cloned()
    }

    fn walk(&mut self, root: &Path, dir: &Path, depth: usize) {
        if depth > 8 {
            return;
        }
        let Ok(rd) = fs::read_dir(dir) else {
            return;
        };
        for item in rd.flatten() {
            let path = item.path();
            let name = item.file_name().to_string_lossy().into_owned();
            if path.is_dir() {
                if name != "cursors" {
                    self.walk(root, &path, depth + 1);
                }
                continue;
            }
            let ext = Path::new(&name)
                .extension()
                .and_then(|e| e.to_str())
                .unwrap_or_default()
                .to_ascii_lowercase();
            if ext != "png" && ext != "svg" {
                continue;
            }
            let stem = Path::new(&name)
                .file_stem()
                .map(|s| s.to_string_lossy().to_lowercase())
                .unwrap_or_default();
            if stem.is_empty() {
                continue;
            }
            let score = (size_score(root, &path), ext == "png");
            match self.map.get(&stem) {
                Some(existing) if score_for(root, existing) >= score => {}
                _ => {
                    self.map.insert(stem, path);
                }
            }
        }
    }
}

fn score_for(root: &Path, path: &Path) -> (i32, bool) {
    let is_png = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .eq_ignore_ascii_case("png");
    (size_score(root, path), is_png)
}

/// Pixel size implied by the path (scalable = huge, flat pixmap roots are
/// assumed 128), from the directory component names under `root`.
fn size_score(root: &Path, path: &Path) -> i32 {
    let Ok(rel) = path.strip_prefix(root) else {
        return 0;
    };
    let mut score = 128;
    for part in rel.parent().into_iter().flat_map(Path::components) {
        let part = part.as_os_str().to_string_lossy().to_lowercase();
        if part == "scalable" {
            return 10_000;
        }
        let base = part.split('@').next().unwrap_or(&part);
        if let Some((w, h)) = base.split_once('x') {
            if let (Ok(w), Ok(h)) = (w.parse::<i32>(), h.parse::<i32>()) {
                score = w.max(h);
            }
        }
    }
    score
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bigger_png_wins_then_scalable_svg_wins() {
        let base = std::env::temp_dir().join(format!("raven-icons-{}", std::process::id()));
        let r1 = base.join("r1");
        let r2 = base.join("r2");
        for p in [
            r1.join("48x48/apps"),
            r1.join("256x256/apps"),
            r1.join("scalable/apps"),
            r2.join("16x16/apps"),
        ] {
            fs::create_dir_all(&p).unwrap();
        }
        fs::write(r1.join("48x48/apps/pic.png"), []).unwrap();
        fs::write(r1.join("256x256/apps/pic.png"), []).unwrap();
        fs::write(r1.join("scalable/apps/vector.svg"), []).unwrap();
        fs::write(r2.join("16x16/apps/other.png"), []).unwrap();
        fs::write(base.join("flat.png"), []).unwrap();

        let idx = IconIndex::from_roots(&[r1.clone(), r2.clone(), base.clone()]);
        assert!(idx.get("pic").unwrap().ends_with("256x256/apps/pic.png"));
        assert!(idx.get("vector").unwrap().ends_with("scalable/apps/vector.svg"));
        assert!(idx.get("other").unwrap().ends_with("16x16/apps/other.png"));
        assert!(idx.get("flat").unwrap().ends_with("flat.png"));
        assert!(idx.get("missing").is_none());
        assert_eq!(
            idx.get("PIC").and_then(|p| p.file_name().map(|f| f.to_os_string())),
            Some("pic.png".into())
        );
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn absolute_path_icon_is_returned_directly() {
        let idx = IconIndex::default();
        // A real file that exists
        assert!(idx.get("/bin/sh").is_some());
        // A path that doesn't exist returns None
        assert!(idx.get("/nonexistent/icon.png").is_none());
    }
}
