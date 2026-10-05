use crate::local::wallpaper::config::TimeBasedWallpapers;
use chrono::{Local, Timelike};
use std::path::PathBuf;
use std::time::Duration;

/// Day periods for time-based wallpaper switching.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DayPeriod {
    Morning,
    Noon,
    Afternoon,
    Night,
}

/// Time boundaries for each period (hour, period).
const BOUNDARIES: [(u32, DayPeriod); 4] = [
    (5, DayPeriod::Morning),
    (11, DayPeriod::Noon),
    (15, DayPeriod::Afternoon),
    (19, DayPeriod::Night),
];

/// The period the current local hour falls into.
pub fn current_period() -> DayPeriod {
    let hour = Local::now().hour();
    BOUNDARIES
        .iter()
        .rev()
        .find(|(start, _)| hour >= *start)
        .map(|(_, p)| *p)
        .unwrap_or(DayPeriod::Night)
}

/// Duration from now until the next period boundary crossing.
pub fn duration_until_next_boundary() -> Duration {
    let now = Local::now();
    let today = now.date_naive();

    let mut candidates: Vec<chrono::NaiveDateTime> = BOUNDARIES
        .iter()
        .filter_map(|(h, _)| today.and_hms_opt(*h, 0, 0))
        .collect();

    if let Some(t) = today
        .succ_opt()
        .and_then(|d| d.and_hms_opt(BOUNDARIES[0].0, 0, 0))
    {
        candidates.push(t);
    }

    let naive_now = now.naive_local();
    let next = candidates
        .into_iter()
        .find(|t| *t > naive_now)
        .expect("always at least tomorrow's boundary");

    (next - naive_now)
        .to_std()
        .unwrap_or(Duration::from_secs(1))
}

/// Switches wallpaper by time of day. Only active when `time_based` is set.
pub struct TimeBasedScheduler {
    wallpapers: TimeBasedWallpapers,
}

impl TimeBasedScheduler {
    pub fn new(wallpapers: TimeBasedWallpapers) -> Self {
        Self { wallpapers }
    }

    /// Wallpaper path for the current period, if set and on disk.
    pub fn current_wallpaper(&self) -> Option<&PathBuf> {
        let path = self.wallpapers.path_for(current_period());
        path.exists().then_some(path)
    }

    /// How long until the period (and wallpaper) changes.
    pub fn next_change_duration(&self) -> Duration {
        duration_until_next_boundary()
    }
}
