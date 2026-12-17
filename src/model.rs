use std::collections::VecDeque;
use std::path::PathBuf;

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::SdbxError;

pub const DEFAULT_IMAGE_TAG: &str = "localhost/sdbx-ubuntu-dev:v1";
pub const MAX_LOG_LINES: usize = 500;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum DisplayMode {
    Cli,
    WaylandDesktop { width: u32, height: u32 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum LifecycleMode {
    Ephemeral,
    Persistent,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExchangeFolder {
    pub host_path: PathBuf,
    pub read_only: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResourceLimits {
    pub memory_gb: u32,
    pub cpus: u32,
    pub pids_limit: u32,
    pub enable_gpu: bool,
}

impl Default for ResourceLimits {
    fn default() -> Self {
        Self {
            memory_gb: 2,
            cpus: 2,
            pids_limit: 512,
            enable_gpu: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SandboxPreset {
    UbuntuDev,
}

impl SandboxPreset {
    #[allow(dead_code)]
    pub fn label(&self) -> &'static str {
        match self {
            Self::UbuntuDev => "Dev & Apps (Ubuntu 24.04)",
        }
    }

    pub fn image_tag(&self) -> &'static str {
        match self {
            Self::UbuntuDev => DEFAULT_IMAGE_TAG,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SandboxConfig {
    pub name: String,
    pub preset: SandboxPreset,
    pub network_enabled: bool,
    pub display_mode: DisplayMode,
    pub lifecycle: LifecycleMode,
    pub exchange: Option<ExchangeFolder>,
    pub resources: ResourceLimits,
    pub git_clone_url: Option<String>,
}

impl Default for SandboxConfig {
    fn default() -> Self {
        Self {
            name: String::new(),
            preset: SandboxPreset::UbuntuDev,
            network_enabled: true,
            display_mode: DisplayMode::Cli,
            lifecycle: LifecycleMode::Ephemeral,
            exchange: None,
            resources: ResourceLimits::default(),
            git_clone_url: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxStatus {
    PreparingImage,
    Starting,
    Running,
    Stopping,
    Stopped,
    Error(String),
}

impl SandboxStatus {
    pub fn label(&self) -> &str {
        match self {
            Self::PreparingImage => "Préparation de l'image",
            Self::Starting => "Démarrage",
            Self::Running => "En cours",
            Self::Stopping => "Arrêt en cours",
            Self::Stopped => "Arrêtée",
            Self::Error(_) => "Erreur",
        }
    }

    pub fn is_pulsing(&self) -> bool {
        matches!(self, Self::PreparingImage | Self::Starting | Self::Running)
    }

    pub fn is_running(&self) -> bool {
        matches!(self, Self::Running)
    }
}

#[derive(Debug, Clone, Default)]
pub struct SandboxStats {
    pub cpu_percent: f32,
    pub memory_used_mb: f32,
    pub memory_limit_mb: f32,
    pub pids: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Success,
    Warning,
    Error,
    Output,
}

#[derive(Debug, Clone)]
pub struct LogEntry {
    pub timestamp: String,
    pub level: LogLevel,
    pub message: String,
}

#[derive(Debug, Clone)]
pub struct SandboxInstance {
    pub id: String,
    pub container_id: Option<String>,
    pub config: SandboxConfig,
    pub status: SandboxStatus,
    #[allow(dead_code)]
    pub created_at: DateTime<Utc>,
    pub stats: SandboxStats,
    pub logs: VecDeque<LogEntry>,
    pub wayland_socket_path: Option<PathBuf>,
    pub build_step: Option<String>,
}

impl SandboxInstance {
    pub fn new(id: String, config: SandboxConfig) -> Self {
        Self {
            id,
            container_id: None,
            config,
            status: SandboxStatus::Starting,
            created_at: Utc::now(),
            stats: SandboxStats::default(),
            logs: VecDeque::with_capacity(MAX_LOG_LINES),
            wayland_socket_path: None,
            build_step: None,
        }
    }

    pub fn push_log(&mut self, level: LogLevel, message: impl Into<String>) {
        let now = chrono::Local::now().format("%H:%M:%S").to_string();
        if self.logs.len() >= MAX_LOG_LINES {
            self.logs.pop_front();
        }
        self.logs.push_back(LogEntry {
            timestamp: now,
            level,
            message: message.into(),
        });
    }
}

pub fn generate_default_name(short_id: &str) -> String {
    format!("sdbx-{}", short_id)
}

pub fn sanitize_and_validate_config(config: &mut SandboxConfig, short_id: &str) -> Result<(), SdbxError> {
    let trimmed = config.name.trim().to_string();
    if trimmed.is_empty() {
        config.name = generate_default_name(short_id);
    } else {
        if trimmed.len() > 40 {
            return Err(SdbxError::InvalidConfig(
                "Le nom de la sandbox ne doit pas dépasser 40 caractères.".into(),
            ));
        }
        if !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
        {
            return Err(SdbxError::InvalidConfig(
                "Le nom ne peut contenir que des lettres, chiffres, '-' et '_'.".into(),
            ));
        }
        config.name = trimmed;
    }

    if !(1..=64).contains(&config.resources.memory_gb) {
        return Err(SdbxError::InvalidConfig(
            "La mémoire doit être comprise entre 1 Go et 64 Go.".into(),
        ));
    }

    if !(1..=32).contains(&config.resources.cpus) {
        return Err(SdbxError::InvalidConfig(
            "Le nombre de CPU doit être compris entre 1 et 32.".into(),
        ));
    }

    if config.resources.pids_limit < 32 {
        return Err(SdbxError::InvalidConfig(
            "La limite de processus doit être d'au moins 32.".into(),
        ));
    }

    if let Some(exchange) = &config.exchange {
        if !exchange.host_path.exists() {
            return Err(SdbxError::InvalidConfig(format!(
                "Le dossier d'échange n'existe pas : {}",
                exchange.host_path.display()
            )));
        }
        if !exchange.host_path.is_dir() {
            return Err(SdbxError::InvalidConfig(format!(
                "Le chemin d'échange n'est pas un dossier : {}",
                exchange.host_path.display()
            )));
        }
    }

    if let Some(url) = &config.git_clone_url {
        let trimmed_url = url.trim().to_string();
        if trimmed_url.is_empty() {
            config.git_clone_url = None;
        } else if !config.network_enabled {
            return Err(SdbxError::InvalidConfig(
                "Le clonage Git au démarrage nécessite que le réseau soit activé (ON).".into(),
            ));
        } else {
            config.git_clone_url = Some(trimmed_url);
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_validates_and_generates_name() {
        let mut cfg = SandboxConfig::default();
        sanitize_and_validate_config(&mut cfg, "a1b2").unwrap();
        assert_eq!(cfg.name, "sdbx-a1b2");
    }

    #[test]
    fn rejects_invalid_characters_in_name() {
        let mut cfg = SandboxConfig {
            name: "mon test!".into(),
            ..Default::default()
        };
        let err = sanitize_and_validate_config(&mut cfg, "a1b2").unwrap_err();
        assert!(matches!(err, SdbxError::InvalidConfig(_)));
    }

    #[test]
    fn rejects_git_clone_when_network_off() {
        let mut cfg = SandboxConfig {
            network_enabled: false,
            git_clone_url: Some("https://github.com/example/repo.git".into()),
            ..Default::default()
        };
        let err = sanitize_and_validate_config(&mut cfg, "a1b2").unwrap_err();
        assert!(matches!(err, SdbxError::InvalidConfig(_)));
    }

    #[test]
    fn rejects_nonexistent_exchange_folder() {
        let mut cfg = SandboxConfig {
            exchange: Some(ExchangeFolder {
                host_path: PathBuf::from("/tmp/definitely_missing_sdbx_dir_12345"),
                read_only: true,
            }),
            ..Default::default()
        };
        let err = sanitize_and_validate_config(&mut cfg, "a1b2").unwrap_err();
        assert!(matches!(err, SdbxError::InvalidConfig(_)));
    }
}
