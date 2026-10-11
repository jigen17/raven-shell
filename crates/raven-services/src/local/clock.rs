use chrono::{DateTime, Local, Timelike};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClockState {
    pub time: String,
    pub date: String,
    pub weekday: String,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

pub struct Clock {
    state: ClockState,
}

impl Clock {
    pub fn new() -> Self {
        Self {
            state: Self::format_at(&Local::now()),
        }
    }

    pub fn tick(&mut self) {
        self.state = Self::format_at(&Local::now());
    }

    pub fn state(&self) -> &ClockState {
        &self.state
    }

    fn format_at(now: &DateTime<Local>) -> ClockState {
        ClockState {
            time: now.format("%H:%M").to_string(),
            date: now.format("%b %d").to_string(),
            weekday: now.format("%A").to_string(),
            hour: now.hour(),
            minute: now.minute(),
            second: now.second(),
        }
    }
}

impl Default for Clock {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn formats_a_pinned_wall_clock() {
        let now = Local.with_ymd_and_hms(2026, 10, 11, 14, 5, 9).unwrap();
        let state = Clock::format_at(&now);
        assert_eq!(state.time, "14:05");
        assert_eq!(state.date, "Oct 11");
        assert_eq!(state.weekday, "Sunday");
        assert_eq!(state.hour, 14);
        assert_eq!(state.minute, 5);
        assert_eq!(state.second, 9);
    }

    #[test]
    fn new_reads_a_well_formed_clock() {
        let clock = Clock::new();
        let s = clock.state();
        assert_eq!(s.time.len(), 5);
        assert!(!s.date.is_empty());
        assert!(!s.weekday.is_empty());
        assert!(s.second < 60);
    }
}
