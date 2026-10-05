//! Wallpaper service: config, schedulers, current selection.
//!
//! Selecting a wallpaper *returns a path* — applying it (rendering the
//! transition) is the caller's job (the shell's wallpaper module). This crate
//! never renders and never shells out.

pub mod config;
pub mod scheduler;

pub use config::{
    AnimationStyle, ResolvedAnimation, WallpaperAnimationType, WallpaperConfig, EFFECT_MAX,
};
pub use scheduler::{DayPeriod, IntervalScheduler, TimeBasedScheduler};

use raven_providers::{LocalProvider, WallpaperItem};
use std::path::PathBuf;

#[derive(Debug, thiserror::Error)]
pub enum WallpaperError {
    #[error("wallpaper config: {0}")]
    Config(String),
    #[error("no wallpapers available")]
    NoWallpapers,
}

impl From<String> for WallpaperError {
    fn from(msg: String) -> Self {
        WallpaperError::Config(msg)
    }
}

pub struct WallpaperService {
    config: WallpaperConfig,
    interval: Option<IntervalScheduler>,
    time_scheduler: Option<TimeBasedScheduler>,
}

impl WallpaperService {
    /// Create the service, loading `~/.config/raven/wallpaper.json` if present.
    pub fn new() -> Result<Self, WallpaperError> {
        let config = WallpaperConfig::load()?;
        Ok(Self::with_config(config))
    }

    /// Create the service from an explicit config (useful for tests).
    pub fn with_config(config: WallpaperConfig) -> Self {
        let interval = config
            .randomized
            .then(|| IntervalScheduler::new(&config));
        let time_scheduler = config
            .time_based
            .then(|| TimeBasedScheduler::new(config.time_based_wallpapers.clone()));
        Self {
            config,
            interval,
            time_scheduler,
        }
    }

    pub fn config(&self) -> &WallpaperConfig {
        &self.config
    }

    pub fn provider(&self) -> LocalProvider {
        LocalProvider::new(self.config.dir.clone())
    }

    pub fn count_wallpapers(&self) -> usize {
        self.provider().count()
    }

    pub fn search(&self, query: &str) -> Vec<WallpaperItem> {
        self.provider().search(query)
    }

    /// Next path from the interval scheduler (random or sequential).
    pub fn next_interval(&mut self) -> Option<PathBuf> {
        self.interval
            .as_mut()
            .and_then(|s| s.next_wallpaper(&self.config))
    }

    /// Enable/disable interval scheduling; persists to the config file.
    pub fn set_interval_enabled(&mut self, enabled: bool, interval_ms: u64) -> Result<(), WallpaperError> {
        self.config.randomized = enabled;
        self.config.randomized_interval = interval_ms;
        self.config.save()?;
        self.interval = enabled.then(|| IntervalScheduler::new(&self.config));
        Ok(())
    }

    /// Wallpaper for the current time of day, if configured and on disk.
    pub fn time_wallpaper(&self) -> Option<PathBuf> {
        self.time_scheduler
            .as_ref()
            .and_then(|s| s.current_wallpaper().cloned())
    }

    pub fn current_period(&self) -> DayPeriod {
        scheduler::current_period()
    }

    /// Remember `path` as the current wallpaper and persist it.
    pub fn set_current(&mut self, path: PathBuf) -> Result<(), WallpaperError> {
        self.config.wallpaper = path;
        Ok(self.config.save()?)
    }

    /// Re-read the config file so manual edits apply without a restart.
    /// Returns `true` when the parsed config actually changed.
    pub fn reload(&mut self) -> Result<bool, WallpaperError> {
        let config = WallpaperConfig::load()?;
        let changed = serde_json::to_string(&self.config).ok()
            != serde_json::to_string(&config).ok();
        self.interval = config.randomized.then(|| IntervalScheduler::new(&config));
        self.time_scheduler = config
            .time_based
            .then(|| TimeBasedScheduler::new(config.time_based_wallpapers.clone()));
        self.config = config;
        Ok(changed)
    }
}
