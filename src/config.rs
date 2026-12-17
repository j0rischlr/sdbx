use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::model::SandboxConfig;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppPreferences {
    pub dark_mode: bool,
    pub preferred_terminal: Option<String>,
    pub last_quick_config: Option<SandboxConfig>,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            dark_mode: true,
            preferred_terminal: None,
            last_quick_config: None,
        }
    }
}

pub fn default_config_path() -> Option<PathBuf> {
    ProjectDirs::from("io", "sdbx", "sdbx").map(|dirs| dirs.config_dir().join("prefs.json"))
}

pub fn load_preferences_from(path: &Path) -> AppPreferences {
    match std::fs::read_to_string(path) {
        Ok(content) => serde_json::from_str(&content).unwrap_or_default(),
        Err(_) => AppPreferences::default(),
    }
}

pub fn save_preferences_to(path: &Path, prefs: &AppPreferences) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string_pretty(prefs)
        .map_err(std::io::Error::other)?;
    std::fs::write(path, json)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn roundtrip_preferences_dark_mode_and_quick_config() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("prefs.json");

        let mut prefs = AppPreferences {
            dark_mode: false,
            preferred_terminal: Some("kgx".into()),
            last_quick_config: Some(SandboxConfig::default()),
        };

        save_preferences_to(&path, &prefs).unwrap();
        let loaded = load_preferences_from(&path);
        assert!(!loaded.dark_mode);
        assert_eq!(loaded.preferred_terminal.as_deref(), Some("kgx"));
        assert!(loaded.last_quick_config.is_some());

        prefs.dark_mode = true;
        save_preferences_to(&path, &prefs).unwrap();
        assert!(load_preferences_from(&path).dark_mode);
    }
}
