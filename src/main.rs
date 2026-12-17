mod backend;
mod config;
mod error;
mod manager;
mod model;
mod preflight;
mod terminal;
mod ui_bridge;
mod wayland;

use std::sync::Arc;

use tokio::runtime::Runtime;
use tokio::sync::mpsc;

use crate::backend::podman::PodmanBackend;
use crate::config::{default_config_path, load_preferences_from};
use crate::manager::SandboxManager;
use crate::ui_bridge::setup_ui_bridge;

slint::include_modules!();

fn main() -> Result<(), slint::PlatformError> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let rt = Arc::new(
        Runtime::new().expect("Impossible d'initialiser le runtime asynchrone Tokio"),
    );

    let prefs = default_config_path()
        .map(|p| load_preferences_from(&p))
        .unwrap_or_default();

    let (events_tx, events_rx) = mpsc::unbounded_channel();
    let backend = Arc::new(PodmanBackend::new());
    let manager = SandboxManager::new(backend, events_tx, prefs.preferred_terminal.clone());

    let app = AppWindow::new()?;
    setup_ui_bridge(&app, Arc::clone(&rt), Arc::clone(&manager), events_rx, prefs);

    app.run()?;

    // Clean shutdown of all ephemeral sandboxes & nested Weston sessions on window close
    rt.block_on(async {
        manager.shutdown_all_ephemeral().await;
    });

    Ok(())
}
