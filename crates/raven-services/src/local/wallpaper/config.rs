use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

/// Wallpaper fill mode (how image fits the screen).
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub enum WallpaperFillMode {
    Stretch,
    Cover,
    Contain,
    Tile,
}

/// Wallpaper transition style.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AnimationStyle {
    Fade,
    Slide,
    Random,
    None,
}

/// Highest effect index understood by the transition shader (0..=19).
pub const EFFECT_MAX: u32 = 19;

/// Configured transition: a named style, or an explicit effect number.
/// Serialized untagged, so old configs keep working: `"Fade"` or `7`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum WallpaperAnimationType {
    Style(AnimationStyle),
    Effect(u32),
}

impl Default for WallpaperAnimationType {
    fn default() -> Self {
        Self::Style(AnimationStyle::Fade)
    }
}

/// What one wallpaper change actually runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResolvedAnimation {
    /// Shader effect `0..=19`.
    Effect(u32),
    /// Swap instantly — no transition frames.
    Instant,
}

impl WallpaperAnimationType {
    /// Pick the effect for one change: an explicit `wall set <mode>` always
    /// wins over the configured style; `Random` draws a fresh effect each time.
    pub fn resolve(&self, explicit: Option<u32>) -> ResolvedAnimation {
        if let Some(m) = explicit {
            return ResolvedAnimation::Effect(m.min(EFFECT_MAX));
        }
        match self {
            Self::Effect(m) => ResolvedAnimation::Effect((*m).min(EFFECT_MAX)),
            Self::Style(AnimationStyle::Fade) => ResolvedAnimation::Effect(0),
            Self::Style(AnimationStyle::Slide) => ResolvedAnimation::Effect(1),
            Self::Style(AnimationStyle::Random) => {
                use rand::Rng;
                ResolvedAnimation::Effect(rand::thread_rng().gen_range(0..=EFFECT_MAX))
            }
            Self::Style(AnimationStyle::None) => ResolvedAnimation::Instant,
        }
    }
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

/// Expand a leading `~/` against the home directory; anything else passes through.
pub fn expand_tilde(path: &Path) -> PathBuf {
    let s = path.to_string_lossy();
    if s == "~" {
        if let Some(home) = dirs::home_dir() {
            return home;
        }
    }
    if let Some(rest) = s.strip_prefix("~/") {
        if let Some(home) = dirs::home_dir() {
            return home.join(rest);
        }
    }
    path.to_path_buf()
}

impl Default for WallpaperConfig {
    fn default() -> Self {
        Self {
            dir: dirs::picture_dir()
                .or_else(|| dirs::home_dir().map(|h| h.join("Pictures")))
                .unwrap_or_else(|| PathBuf::from("~"))
                .join("ravenshell"),
            wallpaper: PathBuf::from(""),
            randomized: false,
            randomized_interval: 3_600_000,
            fill_mode: WallpaperFillMode::Cover,
            animation: WallpaperAnimationType::Style(AnimationStyle::Fade),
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
            let mut c = Self::default();
            c.dir = expand_tilde(&c.dir);
            return Ok(c);
        }
        let content = fs::read_to_string(&path).map_err(|e| e.to_string())?;
        let mut config: Self = serde_json::from_str(&content).map_err(|e| e.to_string())?;
        config.dir = expand_tilde(&config.dir);
        config.wallpaper = expand_tilde(&config.wallpaper);
        Ok(config)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_legacy_string_animation() {
        let a: WallpaperAnimationType = serde_json::from_str("\"Fade\"").unwrap();
        assert_eq!(a, WallpaperAnimationType::Style(AnimationStyle::Fade));
        let a: WallpaperAnimationType = serde_json::from_str("\"None\"").unwrap();
        assert_eq!(a, WallpaperAnimationType::Style(AnimationStyle::None));
    }

    #[test]
    fn parses_effect_number() {
        let a: WallpaperAnimationType = serde_json::from_str("7").unwrap();
        assert_eq!(a, WallpaperAnimationType::Effect(7));
    }

    #[test]
    fn serializes_untagged() {
        let a = WallpaperAnimationType::Style(AnimationStyle::Random);
        assert_eq!(serde_json::to_string(&a).unwrap(), "\"Random\"");
        let a = WallpaperAnimationType::Effect(3);
        assert_eq!(serde_json::to_string(&a).unwrap(), "3");
    }

    #[test]
    fn explicit_mode_wins() {
        let a = WallpaperAnimationType::Style(AnimationStyle::None);
        assert_eq!(a.resolve(Some(5)), ResolvedAnimation::Effect(5));
        let a = WallpaperAnimationType::Effect(9);
        assert_eq!(a.resolve(Some(2)), ResolvedAnimation::Effect(2));
    }

    #[test]
    fn explicit_mode_clamped_to_effect_range() {
        let a = WallpaperAnimationType::Style(AnimationStyle::Fade);
        assert_eq!(a.resolve(Some(99)), ResolvedAnimation::Effect(EFFECT_MAX));
    }

    #[test]
    fn styles_map_to_effects() {
        let fade = WallpaperAnimationType::Style(AnimationStyle::Fade);
        assert_eq!(fade.resolve(None), ResolvedAnimation::Effect(0));
        let slide = WallpaperAnimationType::Style(AnimationStyle::Slide);
        assert_eq!(slide.resolve(None), ResolvedAnimation::Effect(1));
        let none = WallpaperAnimationType::Style(AnimationStyle::None);
        assert_eq!(none.resolve(None), ResolvedAnimation::Instant);
        let eff = WallpaperAnimationType::Effect(7);
        assert_eq!(eff.resolve(None), ResolvedAnimation::Effect(7));
    }

    #[test]
    fn random_stays_in_range() {
        let a = WallpaperAnimationType::Style(AnimationStyle::Random);
        for _ in 0..32 {
            match a.resolve(None) {
                ResolvedAnimation::Effect(m) => assert!(m <= EFFECT_MAX),
                ResolvedAnimation::Instant => panic!("random must pick an effect"),
            }
        }
    }

    #[test]
    fn default_resolves_to_fade() {
        assert_eq!(
            WallpaperAnimationType::default().resolve(None),
            ResolvedAnimation::Effect(0)
        );
    }

    #[test]
    fn expands_tilde_against_home() {
        let home = match dirs::home_dir() {
            Some(h) => h,
            None => return,
        };
        assert_eq!(expand_tilde(&PathBuf::from("~")), home);
        assert_eq!(
            expand_tilde(&PathBuf::from("~/Pictures/ravenshell")),
            home.join("Pictures/ravenshell")
        );
        assert_eq!(
            expand_tilde(&PathBuf::from("/abs/x")),
            PathBuf::from("/abs/x")
        );
        assert_eq!(expand_tilde(&PathBuf::from("")), PathBuf::from(""));
    }
}
