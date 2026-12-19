use std::path::{Path, PathBuf};

use directories::ProjectDirs;
use serde::{Deserialize, Serialize};

use crate::model::{SandboxConfig, SandboxPreset};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AppPreferences {
    pub dark_mode: bool,
    pub preferred_terminal: Option<String>,
    pub last_quick_config: Option<SandboxConfig>,
    #[serde(default)]
    pub default_quick_preset: SandboxPreset,
}

impl Default for AppPreferences {
    fn default() -> Self {
        Self {
            dark_mode: true,
            preferred_terminal: None,
            last_quick_config: None,
            default_quick_preset: SandboxPreset::UbuntuDev,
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
            last_quick_config: Some(SandboxConfig {
                preset: SandboxPreset::ArchDev,
                ..Default::default()
            }),
            default_quick_preset: SandboxPreset::AlpineDev,
        };

        save_preferences_to(&path, &prefs).unwrap();
        let loaded = load_preferences_from(&path);
        assert!(!loaded.dark_mode);
        assert_eq!(loaded.preferred_terminal.as_deref(), Some("kgx"));
        assert_eq!(loaded.default_quick_preset, SandboxPreset::AlpineDev);
        assert_eq!(
            loaded.last_quick_config.as_ref().map(|c| c.preset),
            Some(SandboxPreset::ArchDev)
        );

        prefs.dark_mode = true;
        save_preferences_to(&path, &prefs).unwrap();
        assert!(load_preferences_from(&path).dark_mode);
    }

    #[test]
    fn loads_legacy_preferences_without_default_quick_preset() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("legacy_prefs.json");
        std::fs::write(
            &path,
            r#"{"dark_mode":false,"preferred_terminal":null,"last_quick_config":null}"#,
        )
        .unwrap();
        let loaded = load_preferences_from(&path);
        assert!(!loaded.dark_mode);
        assert_eq!(loaded.default_quick_preset, SandboxPreset::UbuntuDev);
    }
}
