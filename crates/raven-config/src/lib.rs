//! raven-config — shell config: TOML schema, defaults, hot reload.
//!
//! `~/.config/raven/config.toml` is optional and every key is optional:
//! a missing file loads [`Config::default`], a hand edit reloads through
//! [`watch`] → the app's calloop channel, never a poll.

mod palette;
mod theme;

pub use palette::{find_palette, load_palette, load_palette_for_style, parse_palette, PaletteError, PaletteFile, StyleForm};
pub use theme::ThemePatch;

use std::path::{Path, PathBuf};

use notify::Watcher;
use serde::Deserialize;

/// Shell-wide configuration.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    /// Look preset: `default`, `material`, `nothing` or `oneui` (aliases
    /// like `material-you` / `one-ui` also work). Unknown names fall back
    /// to the default with a warning; `[theme]` overrides apply on top.
    pub style: Option<String>,
    pub theme: ThemePatch,
}

/// Where the shell reads its config from.
pub fn path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("raven")
        .join("config.toml")
}

/// Load `path`; a missing file is the default config, not an error.
pub fn load(path: &Path) -> Result<Config, ConfigError> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            log::debug!("no config at {}, using defaults", path.display());
            return Ok(Config::default());
        }
        Err(source) => {
            return Err(ConfigError::Read {
                path: path.display().to_string(),
                source,
            });
        }
    };
    toml::from_str(&content).map_err(|source| ConfigError::Parse {
        path: path.display().to_string(),
        source,
    })
}

/// Keep a `notify` watcher alive over the config's directory; dropping the
/// returned handle stops watching. `on_change` receives a freshly parsed
/// [`Config`] on the watcher's thread — the app forwards it into its event
/// channel. Editors fire bursts of events for one save; applying twice is
/// harmless, a broken file logs and keeps the previous config.
pub fn watch(
    path: &Path,
    mut on_change: impl FnMut(Config) + Send + 'static,
) -> Result<ConfigWatch, ConfigError> {
    let target = path.to_path_buf();
    let file_name = target.file_name().map(std::ffi::OsStr::to_os_string);
    let dir = target.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();
    let mut watcher =
        notify::recommended_watcher(move |res: notify::Result<notify::Event>| {
            let Ok(event) = res else { return };
            let hit = event
                .paths
                .iter()
                .any(|p| file_name.as_deref().is_some_and(|n| p.file_name() == Some(n)));
            if !hit {
                return;
            }
            match load(&target) {
                Ok(cfg) => on_change(cfg),
                Err(e) => log::warn!("config reload: {e}"),
            }
        })
        .map_err(|source| ConfigError::Watch {
            path: dir.display().to_string(),
            source,
        })?;
    watcher
        .watch(&dir, notify::RecursiveMode::NonRecursive)
        .map_err(|source| ConfigError::Watch {
            path: dir.display().to_string(),
            source,
        })?;
    Ok(ConfigWatch {
        _watcher: watcher,
    })
}

/// Keeps the notify watcher (and its thread) running.
pub struct ConfigWatch {
    _watcher: notify::RecommendedWatcher,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("read {path}: {source}")]
    Read {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("parse {path}: {source}")]
    Parse {
        path: String,
        #[source]
        source: toml::de::Error,
    },
    #[error("watch {path}: {source}")]
    Watch {
        path: String,
        #[source]
        source: notify::Error,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_file_is_default() {
        let path = std::env::temp_dir().join("raven-config-test-missing.toml");
        let _ = std::fs::remove_file(&path);
        let cfg = load(&path).unwrap();
        assert!(cfg.theme.accent.is_none());
    }

    #[test]
    fn full_document_parses() {
        let cfg: Config = toml::from_str(
            r##"
            [theme]
            accent = "#ff0000"
            background = "#000000"
            font_size = 16.0
            gap = 12.0
            "##,
        )
        .unwrap();
        assert_eq!(cfg.theme.accent.unwrap().to_rgba8(), [255, 0, 0, 255]);
        assert_eq!(cfg.theme.font_size, Some(16.0));
        assert_eq!(cfg.theme.gap, Some(12.0));
    }

    #[test]
    fn empty_document_is_default() {
        let cfg: Config = toml::from_str("").unwrap();
        assert!(cfg.theme.accent.is_none());
        assert!(cfg.theme.font_size.is_none());
        assert!(cfg.style.is_none());
    }

    #[test]
    fn style_key_parses() {
        let cfg: Config = toml::from_str("style = \"nothing\"").unwrap();
        assert_eq!(cfg.style.as_deref(), Some("nothing"));
        assert!(cfg.theme.accent.is_none());
    }

    #[test]
    fn syntax_error_reports_path() {
        let path = std::env::temp_dir().join("raven-config-test-broken.toml");
        std::fs::write(&path, "theme = [unclosed").unwrap();
        let err = load(&path).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("raven-config-test-broken.toml"), "got: {msg}");
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn unknown_section_rejected() {
        let res: Result<Config, _> = toml::from_str("[bar]\nheight = 30");
        assert!(res.is_err());
    }
}
