//! Icon lookup: map an `Icon=` name to a file on disk, once.
//!
//! A flat index of every raster/SVG file under the standard icon roots,
//! keyed by lowercased stem. Bigger beats smaller, scalable beats every
//! fixed size, PNG beats SVG (cheaper to decode); ties go to the earlier
//! root (user dirs come first). Themes' `index.theme` inheritance is not
//! walked — that only reshuffles which theme provides a name, and every
//! theme on the box is indexed anyway.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
};

/// Built once per process and shared by every panel. The index is a few
/// hundred thousand `PathBuf`s — building it once per panel that wants
/// icons would triple the launcher's startup cost for no gain.
static GLOBAL: OnceLock<IconIndex> = OnceLock::new();

/// The process-wide icon index, built on first use.
pub fn global_index() -> &'static IconIndex {
    GLOBAL.get_or_init(IconIndex::build)
}

#[derive(Default)]
pub struct IconIndex {
    map: HashMap<String, PathBuf>,
}

impl IconIndex {
    /// `$HOME/.local/share/icons`, `$HOME/.icons`, `<data dirs>/icons`
    /// and `<data dirs>/pixmaps`.
    pub fn build() -> Self {
        let mut roots = Vec::new();
        let home = std::env::var_os("HOME").map(PathBuf::from);
        if let Some(home) = &home {
            roots.push(home.join(".local/share/icons"));
            roots.push(home.join(".icons"));
        }
        let mut data: Vec<PathBuf> = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .map(|d| vec![d])
            .unwrap_or_else(|| home.iter().map(|h| h.join(".local/share")).collect());
        let dirs = std::env::var("XDG_DATA_DIRS")
            .unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        data.extend(dirs.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));
        for base in &data {
            roots.push(base.join("icons"));
            roots.push(base.join("pixmaps"));
        }
        Self::from_roots(&roots)
    }

    /// Index explicit roots (unit tests pass their own).
    pub fn from_roots(roots: &[PathBuf]) -> Self {
        let mut idx = Self::default();
        for root in roots {
            idx.walk(root, root, 0);
        }
        idx
    }

    pub fn get(&self, name: &str) -> Option<PathBuf> {
        self.map.get(&name.to_lowercase()).cloned()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// How many distinct icon names the index holds — for startup timing
    /// logs and for knowing the index actually found something.
    pub fn len(&self) -> usize {
        self.map.len()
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
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or_default()
        .eq_ignore_ascii_case("png");
    (size_score(root, path), ext)
}

/// Pixel size implied by the path (scalable = huge, flat pixmap roots are
/// assumed 128), from the directory component names under `root`.
fn size_score(root: &Path, path: &Path) -> i32 {
    let Ok(rel) = path.strip_prefix(root) else {
        return 0;
    };
    let mut score = 128; // a bare pixmaps-style file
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
        // flat pixmap-style root
        fs::write(base.join("flat.png"), []).unwrap();

        let idx = IconIndex::from_roots(&[r1.clone(), r2.clone(), base.clone()]);
        assert!(idx.get("pic").unwrap().ends_with("256x256/apps/pic.png"));
        // scalable outranks any fixed size, both roots considered
        assert!(idx.get("vector").unwrap().ends_with("scalable/apps/vector.svg"));
        assert!(idx.get("other").unwrap().ends_with("16x16/apps/other.png"));
        assert!(idx.get("flat").unwrap().ends_with("flat.png"));
        assert!(idx.get("missing").is_none());
        assert_eq!(
            idx.get("PIC").as_deref().and_then(Path::file_name),
            Some("pic.png".as_ref())
        );
        let _ = fs::remove_dir_all(&base);
    }
}
