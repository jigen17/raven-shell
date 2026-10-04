use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// Wallpaper fill mode (how image fits the screen).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum WallpaperFillMode {
    Stretch,
    Cover,
    Contain,
    Tile,
}

/// Wallpaper transition animation type.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum WallpaperAnimationType {
    Fade,
    Slide,
    Random,
    None,
}

/// Time-based wallpaper configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TimeBasedWallpapers {
    pub morning: PathBuf,
    pub noon: PathBuf,
    pub afternoon: PathBuf,
    pub night: PathBuf,
}

impl Default for TimeBasedWallpapers {
    fn default() -> Self {
        Self {
            morning: PathBuf::from(""),
            noon: PathBuf::from(""),
            afternoon: PathBuf::from(""),
            night: PathBuf::from(""),
        }
    }
}

impl TimeBasedWallpapers {
    pub fn path_for(&self, period: super::scheduler::DayPeriod) -> &PathBuf {
        match period {
            super::scheduler::DayPeriod::Morning => &self.morning,
            super::scheduler::DayPeriod::Noon => &self.noon,
            super::scheduler::DayPeriod::Afternoon => &self.afternoon,
            super::scheduler::DayPeriod::Night => &self.night,
        }
    }
}

/// Main wallpaper configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WallpaperConfig {
    /// Directory to search for wallpapers.
    pub dir: PathBuf,
    /// Current wallpaper path.
    pub wallpaper: PathBuf,
    /// Enable random wallpaper selection at intervals.
    pub randomized: bool,
    /// Interval in milliseconds for wallpaper changes.
    pub randomized_interval: u64,
    /// How the wallpaper fits the screen.
    pub fill_mode: WallpaperFillMode,
    /// Transition animation type.
    pub animation: WallpaperAnimationType,
    /// Enable time-based wallpaper switching.
    pub time_based: bool,
    /// Time-based wallpaper paths for each period.
    pub time_based_wallpapers: TimeBasedWallpapers,
}

impl Default for WallpaperConfig {
    fn default() -> Self {
        Self {
            dir: dirs::picture_dir()
                .unwrap_or_else(|| PathBuf::from("~"))
                .join("ravenshell"),
            wallpaper: PathBuf::from(""),
            randomized: false,
            randomized_interval: 3_600_000,
            fill_mode: WallpaperFillMode::Cover,
            animation: WallpaperAnimationType::Fade,
            time_based: false,
            time_based_wallpapers: TimeBasedWallpapers::default(),
        }
    }
}

impl WallpaperConfig {
    /// `~/.config/raven/wallpaper.json`
    pub fn config_path() -> PathBuf {
        let config_dir = dirs::config_dir().unwrap_or_else(|| PathBuf::from("~/.config"));
        config_dir.join("raven/wallpaper.json")
    }

    pub fn load() -> Result<Self, String> {
        let path = Self::config_path();
        if !path.exists() {
            return Ok(Self::default());
        }
        let content = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        serde_json::from_str(&content).map_err(|e| e.to_string())
    }

    pub fn save(&self) -> Result<(), String> {
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let json = serde_json::to_string_pretty(self).map_err(|e| e.to_string())?;
        fs::write(path, json).map_err(|e| e.to_string())
    }
}
