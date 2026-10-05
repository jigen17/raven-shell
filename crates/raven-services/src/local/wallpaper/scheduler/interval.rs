use crate::local::wallpaper::config::WallpaperConfig;
use raven_providers::is_wallpaper;
use rand::Rng;
use std::path::PathBuf;
use std::time::Duration;

/// Picks wallpapers on a timer: random (reservoir sampling) or sequential.
pub struct IntervalScheduler {
    interval: Duration,
    randomized: bool,
    last_index: Option<usize>,
}

impl IntervalScheduler {
    pub fn new(config: &WallpaperConfig) -> Self {
        Self {
            interval: Duration::from_millis(config.randomized_interval),
            randomized: config.randomized,
            last_index: None,
        }
    }

    pub fn interval(&self) -> Duration {
        self.interval
    }

    /// Pick the next wallpaper without loading any image metadata.
    pub fn next_wallpaper(&mut self, config: &WallpaperConfig) -> Option<PathBuf> {
        let dir = &config.dir;
        if !dir.exists() {
            return None;
        }

        let mut selected = None;

        // Random: reservoir sampling — uniform pick in one pass, no counting.
        if self.randomized {
            let mut rng = rand::thread_rng();
            for (i, entry) in std::fs::read_dir(dir).ok()?.enumerate() {
                let entry = entry.ok()?;
                let path = entry.path();
                if is_wallpaper(&path) {
                    let j = rng.gen_range(0..=i as u32);
                    if j == 0 {
                        selected = Some(path);
                    }
                }
            }
            return selected;
        }

        // Sequential: collect, then step the index.
        let entries: Vec<PathBuf> = std::fs::read_dir(dir)
            .ok()?
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| is_wallpaper(p))
            .collect();

        if entries.is_empty() {
            return None;
        }

        let idx = match self.last_index {
            Some(last) => (last + 1) % entries.len(),
            None => 0,
        };
        self.last_index = Some(idx);
        Some(entries[idx].clone())
    }
}
