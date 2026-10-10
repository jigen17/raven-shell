use std::path::PathBuf;

pub struct XdgDirs;

impl XdgDirs {
    pub fn data_home() -> PathBuf {
        std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| Self::home().join(".local/share"))
    }

    pub fn data_dirs() -> Vec<PathBuf> {
        let raw =
            std::env::var("XDG_DATA_DIRS").unwrap_or_else(|_| "/usr/local/share:/usr/share".into());
        raw.split(':')
            .filter(|s| !s.is_empty())
            .map(PathBuf::from)
            .collect()
    }

    pub fn applications_dirs() -> Vec<PathBuf> {
        let mut dirs = vec![Self::data_home().join("applications")];
        for base in Self::data_dirs() {
            dirs.push(base.join("applications"));
        }
        dirs
    }

    pub fn icon_roots() -> Vec<PathBuf> {
        let home = Self::home();
        let mut roots = vec![
            home.join(".local/share/icons"),
            home.join(".icons"),
        ];
        let mut data = vec![Self::data_home()];
        data.extend(Self::data_dirs());
        for base in &data {
            roots.push(base.join("icons"));
            roots.push(base.join("pixmaps"));
        }
        roots
    }

    pub fn runtime_dir() -> PathBuf {
        std::env::var_os("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"))
    }

    pub fn config_home() -> PathBuf {
        std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| Self::home().join(".config"))
    }

    pub fn cache_home() -> PathBuf {
        std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| Self::home().join(".cache"))
    }

    fn home() -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"))
    }
}
