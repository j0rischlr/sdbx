pub mod podman;

use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;

use tokio::sync::mpsc;

use crate::error::SdbxError;
use crate::model::{DisplayMode, LifecycleMode, SandboxConfig, SandboxPreset, SandboxStats};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, Default)]
pub struct BackendLaunchContext {
    pub wayland_socket_host_path: Option<PathBuf>,
}

#[derive(Debug, Clone)]
pub enum BuildProgressEvent {
    Step(String),
    LogLine(String),
}

#[derive(Debug, Clone)]
pub struct ManagedContainerInfo {
    pub id: String,
    pub container_id: String,
    pub name: String,
    pub preset: SandboxPreset,
    pub running: bool,
    pub network_enabled: bool,
    pub display_mode: DisplayMode,
    pub lifecycle: LifecycleMode,
    pub exchange_host_path: Option<PathBuf>,
}

pub trait SandboxBackend: Send + Sync {
    #[allow(dead_code)]
    fn kind(&self) -> &'static str;

    #[allow(dead_code)]
    fn image_exists<'a>(&'a self, image_tag: &'a str) -> BoxFuture<'a, Result<bool, SdbxError>>;

    fn ensure_image<'a>(
        &'a self,
        image_tag: &'a str,
        image_label: &'a str,
        containerfile_content: &'a str,
        uid: u32,
        gid: u32,
        progress_tx: mpsc::UnboundedSender<BuildProgressEvent>,
    ) -> BoxFuture<'a, Result<(), SdbxError>>;

    fn create_and_start<'a>(
        &'a self,
        id: &'a str,
        config: &'a SandboxConfig,
        ctx: &'a BackendLaunchContext,
    ) -> BoxFuture<'a, Result<String, SdbxError>>;

    fn start_existing<'a>(
        &'a self,
        container_id: &'a str,
    ) -> BoxFuture<'a, Result<(), SdbxError>>;

    fn stop<'a>(
        &'a self,
        container_id: &'a str,
        remove: bool,
    ) -> BoxFuture<'a, Result<(), SdbxError>>;

    fn remove<'a>(&'a self, container_id: &'a str) -> BoxFuture<'a, Result<(), SdbxError>>;

    fn exec_command<'a>(
        &'a self,
        container_id: &'a str,
        command: &'a [String],
        output_tx: mpsc::UnboundedSender<String>,
    ) -> BoxFuture<'a, Result<i32, SdbxError>>;

    fn exec_detached<'a>(
        &'a self,
        container_id: &'a str,
        command: &'a [String],
    ) -> BoxFuture<'a, Result<(), SdbxError>>;

    fn stats<'a>(&'a self, container_id: &'a str) -> BoxFuture<'a, Result<SandboxStats, SdbxError>>;

    fn list_managed(&self) -> BoxFuture<'_, Result<Vec<ManagedContainerInfo>, SdbxError>>;

    fn interactive_shell_command(&self, container_id: &str) -> Vec<String>;
}
