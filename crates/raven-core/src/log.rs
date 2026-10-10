//! Tiny contextual logger: `[UserService][error]: something happened`.
//!
//! Levels, most to least severe: error, warn, event, info, debug.
//! Pick the minimum with `LOG_LEVEL=debug` (default: info).

use std::{
    error::Error,
    fmt::{self, Arguments},
    io::{self, Write},
    str::FromStr,
    sync::OnceLock,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Error,
    Warn,
    Event,
    Info,
    Debug,
}

impl Level {
    fn as_str(self) -> &'static str {
        match self {
            Level::Error => "error",
            Level::Warn => "warn",
            Level::Event => "event",
            Level::Info => "info",
            Level::Debug => "debug",
        }
    }
}

impl fmt::Display for Level {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Level {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s.trim().to_ascii_lowercase().as_str() {
            "error" => Ok(Level::Error),
            "warn" => Ok(Level::Warn),
            "event" => Ok(Level::Event),
            "info" => Ok(Level::Info),
            "debug" => Ok(Level::Debug),
            other => Err(format!("unknown log level '{other}'")),
        }
    }
}

pub struct Logger {
    context: &'static str,
}

impl Logger {
    const ENV_VAR: &'static str = "LOG_LEVEL";
    const DEFAULT_LEVEL: Level = Level::Info;

    /// `const` so it can live in an associated const:
    /// `const LOG: Logger = Logger::new("DesktopScanner");`
    pub const fn new(context: &'static str) -> Self {
        Self { context }
    }

    pub fn error(&self, args: Arguments<'_>) {
        self.log(Level::Error, args);
    }

    pub fn warn(&self, args: Arguments<'_>) {
        self.log(Level::Warn, args);
    }

    pub fn event(&self, args: Arguments<'_>) {
        self.log(Level::Event, args);
    }

    pub fn info(&self, args: Arguments<'_>) {
        self.log(Level::Info, args);
    }

    pub fn debug(&self, args: Arguments<'_>) {
        self.log(Level::Debug, args);
    }

    /// Error line followed by the whole cause chain:
    /// `[X][error]: launch failed: outer <- inner <- root`
    pub fn error_chain(&self, args: Arguments<'_>, err: &dyn Error) {
        let mut msg = format!("{args}: {err}");
        let mut cause = err.source();
        while let Some(c) = cause {
            msg.push_str(&format!(" <- {c}"));
            cause = c.source();
        }
        self.log(Level::Error, format_args!("{msg}"));
    }

    /// The exact line that gets printed. Pure, so it's easy to test.
    pub fn format(&self, level: Level, args: Arguments<'_>) -> String {
        format!("[{}][{}]: {}", self.context, level, args)
    }

    fn log(&self, level: Level, args: Arguments<'_>) {
        if level > Self::min_level() {
            return;
        }
        let line = self.format(level, args);
        // Lock for the whole line so threads never interleave mid-line, and
        // ignore write errors: a logger must never panic (println! can).
        let _ = writeln!(io::stderr().lock(), "{line}");
    }

    /// Read once from `$LOG_LEVEL`, cached for the life of the process.
    fn min_level() -> Level {
        static MIN: OnceLock<Level> = OnceLock::new();
        *MIN.get_or_init(|| {
            std::env::var(Self::ENV_VAR)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(Self::DEFAULT_LEVEL)
        })
    }
}

// Macros so you can write `log_error!(LOG, "failed {id}")`
// instead of `LOG.error(format_args!("failed {id}"))`.
// `#[macro_export]` makes them available from every crate as
// `raven_core::log_error!(...)`.
#[macro_export]
macro_rules! log_error {
    ($log:expr, $($arg:tt)*) => { $log.error(format_args!($($arg)*)) };
}
#[macro_export]
macro_rules! log_warn {
    ($log:expr, $($arg:tt)*) => { $log.warn(format_args!($($arg)*)) };
}
#[macro_export]
macro_rules! log_event {
    ($log:expr, $($arg:tt)*) => { $log.event(format_args!($($arg)*)) };
}
#[macro_export]
macro_rules! log_info {
    ($log:expr, $($arg:tt)*) => { $log.info(format_args!($($arg)*)) };
}
#[macro_export]
macro_rules! log_debug {
    ($log:expr, $($arg:tt)*) => { $log.debug(format_args!($($arg)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_format_matches_the_js_style() {
        let log = Logger::new("UserService");
        assert_eq!(
            log.format(Level::Error, format_args!("this happened")),
            "[UserService][error]: this happened"
        );
        assert_eq!(
            log.format(Level::Event, format_args!("user {} logged in", 7)),
            "[UserService][event]: user 7 logged in"
        );
    }

    #[test]
    fn severity_order() {
        assert!(Level::Error < Level::Warn);
        assert!(Level::Warn < Level::Event);
        assert!(Level::Event < Level::Info);
        assert!(Level::Info < Level::Debug);
    }

    #[test]
    fn parses_levels_case_insensitively() {
        assert_eq!("WARN".parse::<Level>(), Ok(Level::Warn));
        assert_eq!(" debug ".parse::<Level>(), Ok(Level::Debug));
        assert!("loud".parse::<Level>().is_err());
    }
}
