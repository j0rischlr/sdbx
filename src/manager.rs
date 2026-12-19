use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::{RwLock, mpsc};

use crate::backend::{
    BackendLaunchContext, BuildProgressEvent, SandboxBackend,
};
use crate::error::SdbxError;
use crate::model::{
    DisplayMode, LifecycleMode, LogLevel, SandboxConfig, SandboxInstance, SandboxStatus,
    sanitize_and_validate_config,
};
use crate::preflight::{PreflightReport, run_preflight};
use crate::terminal::{open_folder_on_host, open_host_terminal};
use crate::wayland::WaylandSession;

#[derive(Debug, Clone)]
#[allow(dead_code)]
pub enum ToastLevel {
    Info,
    Success,
    Warning,
    Error,
}

#[derive(Debug, Clone)]
pub enum ManagerEvent {
    PreflightUpdated(PreflightReport),
    SandboxListChanged,
    SandboxUpdated(#[allow(dead_code)] String),
    BuildProgress {
        sandbox_id: String,
        message: String,
    },
    Toast {
        level: ToastLevel,
        message: String,
    },
}

struct ManagedEntry {
    instance: SandboxInstance,
    wayland: Option<WaylandSession>,
}

pub struct SandboxManager {
    backend: Arc<dyn SandboxBackend>,
    entries: RwLock<HashMap<String, ManagedEntry>>,
    order: RwLock<Vec<String>>,
    events_tx: mpsc::UnboundedSender<ManagerEvent>,
    preferred_terminal: RwLock<Option<String>>,
}

impl SandboxManager {
    pub fn new(
        backend: Arc<dyn SandboxBackend>,
        events_tx: mpsc::UnboundedSender<ManagerEvent>,
        preferred_terminal: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            backend,
            entries: RwLock::new(HashMap::new()),
            order: RwLock::new(Vec::new()),
            events_tx,
            preferred_terminal: RwLock::new(preferred_terminal),
        })
    }

    pub async fn refresh_preflight(&self) -> PreflightReport {
        let report = run_preflight().await;
        let _ = self
            .events_tx
            .send(ManagerEvent::PreflightUpdated(report.clone()));
        report
    }

    pub async fn sync_existing_sandboxes(&self) {
        let Ok(managed) = self.backend.list_managed().await else {
            return;
        };

        let mut entries = self.entries.write().await;
        let mut order = self.order.write().await;
        for info in managed {
            if entries.contains_key(&info.id) {
                continue;
            }
            let mut cfg = SandboxConfig {
                name: info.name,
                preset: info.preset,
                network_enabled: info.network_enabled,
                display_mode: info.display_mode,
                lifecycle: info.lifecycle,
                exchange: info.exchange_host_path.map(|p| crate::model::ExchangeFolder {
                    host_path: p,
                    read_only: false,
                }),
                ..Default::default()
            };
            if cfg.name.is_empty() {
                cfg.name = format!("sdbx-{}", info.id);
            }
            let mut instance = SandboxInstance::new(info.id.clone(), cfg);
            instance.container_id = Some(info.container_id);
            instance.status = if info.running {
                SandboxStatus::Running
            } else {
                SandboxStatus::Stopped
            };
            instance.push_log(
                LogLevel::Info,
                "Sandbox existante détectée sur le moteur Podman.",
            );
            order.push(info.id.clone());
            entries.insert(
                info.id,
                ManagedEntry {
                    instance,
                    wayland: None,
                },
            );
        }
        drop(entries);
        drop(order);
        let _ = self.events_tx.send(ManagerEvent::SandboxListChanged);
    }

    pub async fn list_instances(&self) -> Vec<SandboxInstance> {
        let order = self.order.read().await;
        let entries = self.entries.read().await;
        order
            .iter()
            .rev()
            .filter_map(|id| entries.get(id).map(|e| e.instance.clone()))
            .collect()
    }

    #[cfg(test)]
    pub async fn get_instance(&self, id: &str) -> Option<SandboxInstance> {
        self.entries
            .read()
            .await
            .get(id)
            .map(|e| e.instance.clone())
    }

    pub async fn launch_sandbox(
        self: &Arc<Self>,
        mut config: SandboxConfig,
        auto_open_session: bool,
    ) -> Result<String, SdbxError> {
        let short_id = uuid::Uuid::new_v4().simple().to_string()[..6].to_string();
        sanitize_and_validate_config(&mut config, &short_id)?;

        let mut instance = SandboxInstance::new(short_id.clone(), config.clone());
        instance.status = SandboxStatus::PreparingImage;
        instance.build_step = Some("Vérification de l'image…".into());
        instance.push_log(
            LogLevel::Info,
            format!(
                "Initialisation de la sandbox `{}` ({})…",
                config.name,
                config.preset.name()
            ),
        );

        {
            let mut entries = self.entries.write().await;
            let mut order = self.order.write().await;
            order.push(short_id.clone());
            entries.insert(
                short_id.clone(),
                ManagedEntry {
                    instance,
                    wayland: None,
                },
            );
        }
        let _ = self.events_tx.send(ManagerEvent::SandboxListChanged);

        let image_tag = config.preset.image_tag().to_string();
        let image_label = config.preset.name();
        let containerfile = config.preset.containerfile();
        let (uid, gid) = current_uid_gid();
        let (prog_tx, mut prog_rx) = mpsc::unbounded_channel::<BuildProgressEvent>();

        let manager_weak = Arc::downgrade(self);
        let id_clone = short_id.clone();
        let log_task = tokio::spawn(async move {
            while let Some(ev) = prog_rx.recv().await {
                if let Some(mgr) = manager_weak.upgrade() {
                    match ev {
                        BuildProgressEvent::Step(step) => {
                            if let Some(entry) = mgr.entries.write().await.get_mut(&id_clone) {
                                entry.instance.build_step = Some(step.clone());
                                entry.instance.push_log(LogLevel::Info, &step);
                            }
                            let _ = mgr.events_tx.send(ManagerEvent::BuildProgress {
                                sandbox_id: id_clone.clone(),
                                message: step,
                            });
                            let _ = mgr
                                .events_tx
                                .send(ManagerEvent::SandboxUpdated(id_clone.clone()));
                        }
                        BuildProgressEvent::LogLine(line) => {
                            if let Some(entry) = mgr.entries.write().await.get_mut(&id_clone) {
                                entry.instance.push_log(LogLevel::Output, line);
                            }
                            let _ = mgr
                                .events_tx
                                .send(ManagerEvent::SandboxUpdated(id_clone.clone()));
                        }
                    }
                }
            }
        });

        let ensure_res = self
            .backend
            .ensure_image(&image_tag, image_label, containerfile, uid, gid, prog_tx)
            .await;
        let _ = log_task.await;

        if let Err(e) = ensure_res {
            self.mark_error(&short_id, e.to_string()).await;
            return Err(e);
        }

        let _ = self.refresh_preflight().await;

        self.update_status(&short_id, SandboxStatus::Starting, Some("Démarrage du conteneur…".into()))
            .await;

        let mut wayland_session: Option<WaylandSession> = None;
        let mut launch_ctx = BackendLaunchContext::default();

        if let DisplayMode::WaylandDesktop { width, height } = config.display_mode {
            self.push_log(
                &short_id,
                LogLevel::Info,
                format!("Démarrage du bureau Wayland imbriqué ({width}×{height})…"),
            )
            .await;
            match WaylandSession::start(&short_id, width, height).await {
                Ok(session) => {
                    launch_ctx.wayland_socket_host_path = Some(session.socket_host_path.clone());
                    wayland_session = Some(session);
                }
                Err(e) => {
                    self.mark_error(&short_id, e.to_string()).await;
                    return Err(e);
                }
            }
        }

        let cid = match self
            .backend
            .create_and_start(&short_id, &config, &launch_ctx)
            .await
        {
            Ok(cid) => cid,
            Err(e) => {
                if let Some(mut wl) = wayland_session {
                    wl.stop().await;
                }
                self.mark_error(&short_id, e.to_string()).await;
                return Err(e);
            }
        };

        if let Some(wl) = &wayland_session
            && let Err(e) = wl.set_container_id(&cid).await
        {
            self.push_log(
                &short_id,
                LogLevel::Warning,
                format!("Impossible d'écrire le container_id pour le lanceur Weston : {e}"),
            )
            .await;
        }

        {
            let mut entries = self.entries.write().await;
            if let Some(entry) = entries.get_mut(&short_id) {
                entry.instance.container_id = Some(cid.clone());
                entry.instance.status = SandboxStatus::Running;
                entry.instance.build_step = None;
                entry.instance.wayland_socket_path = wayland_session
                    .as_ref()
                    .map(|w| w.socket_host_path.clone());
                entry
                    .instance
                    .push_log(LogLevel::Success, format!("Sandbox prête (id: {:.12}).", cid));
                entry.wayland = wayland_session;
            }
        }
        let _ = self
            .events_tx
            .send(ManagerEvent::SandboxUpdated(short_id.clone()));
        let _ = self.events_tx.send(ManagerEvent::Toast {
            level: ToastLevel::Success,
            message: format!("Sandbox `{}` démarrée.", config.name),
        });

        if let Some(git_url) = &config.git_clone_url {
            let _ = self.clone_repo(&short_id, git_url).await;
        }

        if auto_open_session {
            match config.display_mode {
                DisplayMode::Cli => {
                    if let Err(e) = self.open_terminal(&short_id).await {
                        self.push_log(&short_id, LogLevel::Warning, e.to_string())
                            .await;
                    }
                }
                DisplayMode::WaylandDesktop { .. } => {
                    let _ = self
                        .backend
                        .exec_detached(&cid, &["foot".into()])
                        .await;
                }
            }
        }

        Ok(short_id)
    }

    pub async fn open_terminal(&self, id: &str) -> Result<(), SdbxError> {
        let (name, cid) = {
            let entries = self.entries.read().await;
            let entry = entries
                .get(id)
                .ok_or_else(|| SdbxError::SandboxNotFound(id.into()))?;
            let cid = entry
                .instance
                .container_id
                .clone()
                .ok_or_else(|| SdbxError::SandboxNotFound(id.into()))?;
            (entry.instance.config.name.clone(), cid)
        };

        let cmd = self.backend.interactive_shell_command(&cid);
        let pref = self.preferred_terminal.read().await.clone();
        open_host_terminal(pref.as_deref(), &name, &cmd).await?;
        self.push_log(id, LogLevel::Info, "Terminal système attaché à la sandbox.")
            .await;
        Ok(())
    }

    pub async fn open_wayland_terminal(&self, id: &str) -> Result<(), SdbxError> {
        let (cid, display_mode, needs_restart) = {
            let mut entries = self.entries.write().await;
            let entry = entries
                .get_mut(id)
                .ok_or_else(|| SdbxError::SandboxNotFound(id.into()))?;
            let cid = entry
                .instance
                .container_id
                .clone()
                .ok_or_else(|| SdbxError::SandboxNotFound(id.into()))?;
            let display_mode = entry.instance.config.display_mode.clone();
            let alive = entry.wayland.as_mut().is_some_and(|wl| wl.is_alive());
            (cid, display_mode, !alive)
        };

        if needs_restart
            && let DisplayMode::WaylandDesktop { width, height } = display_mode
        {
            let old_wl = {
                let mut entries = self.entries.write().await;
                entries.get_mut(id).and_then(|e| e.wayland.take())
            };
            if let Some(mut wl) = old_wl {
                wl.stop().await;
            }

            let session = WaylandSession::start(id, width, height).await?;
            let _ = session.set_container_id(&cid).await;
            {
                let mut entries = self.entries.write().await;
                if let Some(entry) = entries.get_mut(id) {
                    entry.instance.wayland_socket_path = Some(session.socket_host_path.clone());
                    entry.wayland = Some(session);
                }
            }
            self.push_log(
                id,
                LogLevel::Info,
                format!("Bureau Wayland relancé ({width}×{height})."),
            )
            .await;
        }

        self.backend.exec_detached(&cid, &["foot".into()]).await?;
        self.push_log(id, LogLevel::Info, "Terminal `foot` ouvert dans le bureau Wayland.")
            .await;
        Ok(())
    }

    pub async fn open_exchange_folder(&self, id: &str) -> Result<(), SdbxError> {
        let path = {
            let entries = self.entries.read().await;
            let entry = entries
                .get(id)
                .ok_or_else(|| SdbxError::SandboxNotFound(id.into()))?;
            entry
                .instance
                .config
                .exchange
                .as_ref()
                .map(|e| e.host_path.clone())
        };
        if let Some(p) = path {
            open_folder_on_host(&p).await?;
        }
        Ok(())
    }

    pub async fn run_quick_command(&self, id: &str, raw_cmd: &str) -> Result<i32, SdbxError> {
        let trimmed = raw_cmd.trim();
        if trimmed.is_empty() {
            return Ok(0);
        }
        let cid = {
            let entries = self.entries.read().await;
            let entry = entries
                .get(id)
                .ok_or_else(|| SdbxError::SandboxNotFound(id.into()))?;
            entry
                .instance
                .container_id
                .clone()
                .ok_or_else(|| SdbxError::SandboxNotFound(id.into()))?
        };

        self.push_log(id, LogLevel::Info, format!("$ {trimmed}"))
            .await;

        let (tx, mut rx) = mpsc::unbounded_channel::<String>();
        let events_tx = self.events_tx.clone();
        let id_owned = id.to_string();

        // Collect output lines and append progressively
        let shell_cmd = vec!["/bin/bash".into(), "-lc".into(), trimmed.to_string()];
        let exec_fut = self.backend.exec_command(&cid, &shell_cmd, tx);

        let entries_ref = &self.entries;
        let drain_fut = async {
            while let Some(line) = rx.recv().await {
                if let Some(entry) = entries_ref.write().await.get_mut(&id_owned) {
                    entry.instance.push_log(LogLevel::Output, line);
                }
                let _ = events_tx.send(ManagerEvent::SandboxUpdated(id_owned.clone()));
            }
        };

        let (res, _) = tokio::join!(exec_fut, drain_fut);
        match res {
            Ok(code) => {
                let lvl = if code == 0 {
                    LogLevel::Success
                } else {
                    LogLevel::Warning
                };
                self.push_log(id, lvl, format!("Commande terminée (code {code})."))
                    .await;
                Ok(code)
            }
            Err(e) => {
                self.push_log(id, LogLevel::Error, e.to_string()).await;
                Err(e)
            }
        }
    }

    pub async fn clone_repo(&self, id: &str, url: &str) -> Result<i32, SdbxError> {
        let escaped = url.replace('\'', "'\\''");
        let cmd = format!("git clone '{escaped}'");
        self.run_quick_command(id, &cmd).await
    }

    pub async fn start_stopped_sandbox(&self, id: &str) -> Result<(), SdbxError> {
        let cid = {
            let entries = self.entries.read().await;
            let entry = entries
                .get(id)
                .ok_or_else(|| SdbxError::SandboxNotFound(id.into()))?;
            entry
                .instance
                .container_id
                .clone()
                .ok_or_else(|| SdbxError::SandboxNotFound(id.into()))?
        };
        self.update_status(id, SandboxStatus::Starting, None).await;
        self.backend.start_existing(&cid).await?;
        self.update_status(id, SandboxStatus::Running, None).await;
        self.push_log(id, LogLevel::Success, "Sandbox redémarrée.").await;
        Ok(())
    }

    pub async fn stop_sandbox(&self, id: &str) -> Result<(), SdbxError> {
        let (cid, ephemeral, mut wayland) = {
            let mut entries = self.entries.write().await;
            let entry = entries
                .get_mut(id)
                .ok_or_else(|| SdbxError::SandboxNotFound(id.into()))?;
            entry.instance.status = SandboxStatus::Stopping;
            (
                entry.instance.container_id.clone(),
                entry.instance.config.lifecycle == LifecycleMode::Ephemeral,
                entry.wayland.take(),
            )
        };
        let _ = self.events_tx.send(ManagerEvent::SandboxUpdated(id.into()));

        if let Some(mut wl) = wayland.take() {
            wl.stop().await;
        }

        if let Some(cid) = cid {
            self.backend.stop(&cid, ephemeral).await?;
        }

        if ephemeral {
            self.entries.write().await.remove(id);
            self.order.write().await.retain(|item| item != id);
            let _ = self.events_tx.send(ManagerEvent::SandboxListChanged);
            let _ = self.events_tx.send(ManagerEvent::Toast {
                level: ToastLevel::Info,
                message: "Sandbox éphémère arrêtée et nettoyée.".into(),
            });
        } else {
            self.update_status(id, SandboxStatus::Stopped, None).await;
            self.push_log(id, LogLevel::Info, "Sandbox arrêtée (conservée).")
                .await;
        }

        Ok(())
    }

    pub async fn destroy_sandbox(&self, id: &str) -> Result<(), SdbxError> {
        let (cid, mut wayland) = {
            let mut entries = self.entries.write().await;
            let entry = entries
                .get_mut(id)
                .ok_or_else(|| SdbxError::SandboxNotFound(id.into()))?;
            (entry.instance.container_id.clone(), entry.wayland.take())
        };

        if let Some(mut wl) = wayland.take() {
            wl.stop().await;
        }

        if let Some(cid) = cid {
            self.backend.remove(&cid).await?;
        }

        self.entries.write().await.remove(id);
        self.order.write().await.retain(|item| item != id);
        let _ = self.events_tx.send(ManagerEvent::SandboxListChanged);
        let _ = self.events_tx.send(ManagerEvent::Toast {
            level: ToastLevel::Info,
            message: "Sandbox supprimée.".into(),
        });
        Ok(())
    }

    pub async fn clear_logs(&self, id: &str) {
        if let Some(entry) = self.entries.write().await.get_mut(id) {
            entry.instance.logs.clear();
        }
        let _ = self.events_tx.send(ManagerEvent::SandboxUpdated(id.into()));
    }

    pub async fn shutdown_all_ephemeral(&self) {
        let ephemeral_ids: Vec<String> = {
            let entries = self.entries.read().await;
            entries
                .iter()
                .filter(|(_, e)| e.instance.config.lifecycle == LifecycleMode::Ephemeral)
                .map(|(id, _)| id.clone())
                .collect()
        };

        for id in ephemeral_ids {
            let _ = self.stop_sandbox(&id).await;
        }
    }

    pub fn spawn_stats_loop(self: &Arc<Self>) {
        let mgr = Arc::clone(self);
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(2)).await;
                let running: Vec<(String, String)> = {
                    let entries = mgr.entries.read().await;
                    entries
                        .iter()
                        .filter_map(|(id, e)| {
                            if e.instance.status.is_running() {
                                e.instance
                                    .container_id
                                    .as_ref()
                                    .map(|cid| (id.clone(), cid.clone()))
                            } else {
                                None
                            }
                        })
                        .collect()
                };

                for (id, cid) in running {
                    if let Ok(stats) = mgr.backend.stats(&cid).await {
                        if let Some(entry) = mgr.entries.write().await.get_mut(&id) {
                            entry.instance.stats = stats;
                        }
                        let _ = mgr.events_tx.send(ManagerEvent::SandboxUpdated(id));
                    }
                }
            }
        });
    }

    async fn push_log(&self, id: &str, level: LogLevel, msg: impl Into<String>) {
        if let Some(entry) = self.entries.write().await.get_mut(id) {
            entry.instance.push_log(level, msg);
        }
        let _ = self.events_tx.send(ManagerEvent::SandboxUpdated(id.into()));
    }

    async fn update_status(&self, id: &str, status: SandboxStatus, step: Option<String>) {
        if let Some(entry) = self.entries.write().await.get_mut(id) {
            entry.instance.status = status;
            entry.instance.build_step = step;
        }
        let _ = self.events_tx.send(ManagerEvent::SandboxUpdated(id.into()));
    }

    async fn mark_error(&self, id: &str, err: String) {
        if let Some(entry) = self.entries.write().await.get_mut(id) {
            entry.instance.status = SandboxStatus::Error(err.clone());
            entry.instance.build_step = None;
            entry.instance.push_log(LogLevel::Error, &err);
        }
        let _ = self.events_tx.send(ManagerEvent::SandboxUpdated(id.into()));
        let _ = self.events_tx.send(ManagerEvent::Toast {
            level: ToastLevel::Error,
            message: err,
        });
    }
}

fn current_uid_gid() -> (u32, u32) {
    let mut uid = 1000u32;
    let mut gid = 1000u32;
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(rest) = line.strip_prefix("Uid:")
                && let Some(val) = rest.split_whitespace().next()
                && let Ok(parsed) = val.parse::<u32>()
            {
                uid = parsed;
            } else if let Some(rest) = line.strip_prefix("Gid:")
                && let Some(val) = rest.split_whitespace().next()
                && let Ok(parsed) = val.parse::<u32>()
            {
                gid = parsed;
            }
        }
    }
    (uid, gid)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::{BoxFuture, ManagedContainerInfo};
    use crate::model::SandboxStats;
    use std::sync::Mutex;

    #[derive(Default)]
    struct MockBackend {
        calls: Mutex<Vec<String>>,
    }

    impl SandboxBackend for MockBackend {
        fn kind(&self) -> &'static str {
            "mock"
        }

        fn image_exists<'a>(&'a self, _image_tag: &'a str) -> BoxFuture<'a, Result<bool, SdbxError>> {
            Box::pin(async { Ok(true) })
        }

        fn ensure_image<'a>(
            &'a self,
            image_tag: &'a str,
            _image_label: &'a str,
            containerfile_content: &'a str,
            _uid: u32,
            _gid: u32,
            progress_tx: mpsc::UnboundedSender<BuildProgressEvent>,
        ) -> BoxFuture<'a, Result<(), SdbxError>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(format!(
                    "ensure:{image_tag}:len={}",
                    containerfile_content.len()
                ));
                let _ = progress_tx.send(BuildProgressEvent::Step("Image prête".into()));
                Ok(())
            })
        }

        fn create_and_start<'a>(
            &'a self,
            id: &'a str,
            _config: &'a SandboxConfig,
            _ctx: &'a BackendLaunchContext,
        ) -> BoxFuture<'a, Result<String, SdbxError>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(format!("create:{id}"));
                Ok(format!("cid-{id}"))
            })
        }

        fn start_existing<'a>(&'a self, container_id: &'a str) -> BoxFuture<'a, Result<(), SdbxError>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(format!("start:{container_id}"));
                Ok(())
            })
        }

        fn stop<'a>(
            &'a self,
            container_id: &'a str,
            remove: bool,
        ) -> BoxFuture<'a, Result<(), SdbxError>> {
            Box::pin(async move {
                self.calls
                    .lock()
                    .unwrap()
                    .push(format!("stop:{container_id}:rm={remove}"));
                Ok(())
            })
        }

        fn remove<'a>(&'a self, container_id: &'a str) -> BoxFuture<'a, Result<(), SdbxError>> {
            Box::pin(async move {
                self.calls.lock().unwrap().push(format!("rm:{container_id}"));
                Ok(())
            })
        }

        fn exec_command<'a>(
            &'a self,
            _container_id: &'a str,
            _command: &'a [String],
            output_tx: mpsc::UnboundedSender<String>,
        ) -> BoxFuture<'a, Result<i32, SdbxError>> {
            Box::pin(async move {
                let _ = output_tx.send("hello from mock".into());
                Ok(0)
            })
        }

        fn exec_detached<'a>(
            &'a self,
            _container_id: &'a str,
            _command: &'a [String],
        ) -> BoxFuture<'a, Result<(), SdbxError>> {
            Box::pin(async { Ok(()) })
        }

        fn stats<'a>(&'a self, _container_id: &'a str) -> BoxFuture<'a, Result<SandboxStats, SdbxError>> {
            Box::pin(async {
                Ok(SandboxStats {
                    cpu_percent: 5.0,
                    memory_used_mb: 100.0,
                    memory_limit_mb: 2048.0,
                    pids: 4,
                })
            })
        }

        fn list_managed(&self) -> BoxFuture<'_, Result<Vec<ManagedContainerInfo>, SdbxError>> {
            Box::pin(async { Ok(Vec::new()) })
        }

        fn interactive_shell_command(&self, container_id: &str) -> Vec<String> {
            vec!["mock".into(), container_id.into()]
        }
    }

    #[tokio::test]
    async fn ephemeral_sandbox_removes_on_stop() {
        let backend = Arc::new(MockBackend::default());
        let (tx, _rx) = mpsc::unbounded_channel();
        let mgr = SandboxManager::new(backend.clone(), tx, None);

        let id = mgr.launch_sandbox(SandboxConfig::default(), false).await.unwrap();
        assert_eq!(mgr.list_instances().await.len(), 1);

        let code = mgr.run_quick_command(&id, "echo hi").await.unwrap();
        assert_eq!(code, 0);

        mgr.stop_sandbox(&id).await.unwrap();
        assert_eq!(mgr.list_instances().await.len(), 0);

        let calls = backend.calls.lock().unwrap().clone();
        assert!(calls.iter().any(|c| c.ends_with(":rm=true")));
    }

    #[tokio::test]
    async fn persistent_sandbox_stays_stopped_and_can_restart() {
        let backend = Arc::new(MockBackend::default());
        let (tx, _rx) = mpsc::unbounded_channel();
        let mgr = SandboxManager::new(backend.clone(), tx, None);

        let cfg = SandboxConfig {
            lifecycle: LifecycleMode::Persistent,
            ..Default::default()
        };
        let id = mgr.launch_sandbox(cfg, false).await.unwrap();
        mgr.stop_sandbox(&id).await.unwrap();

        let inst = mgr.get_instance(&id).await.unwrap();
        assert_eq!(inst.status, SandboxStatus::Stopped);

        mgr.start_stopped_sandbox(&id).await.unwrap();
        let inst2 = mgr.get_instance(&id).await.unwrap();
        assert_eq!(inst2.status, SandboxStatus::Running);
    }

    #[tokio::test]
    async fn launch_sandbox_uses_selected_preset_image_and_containerfile() {
        use crate::model::SandboxPreset;
        let backend = Arc::new(MockBackend::default());
        let (tx, _rx) = mpsc::unbounded_channel();
        let mgr = SandboxManager::new(backend.clone(), tx, None);

        let cfg = SandboxConfig {
            preset: SandboxPreset::FedoraDev,
            ..Default::default()
        };
        mgr.launch_sandbox(cfg, false).await.unwrap();

        let calls = backend.calls.lock().unwrap().clone();
        let expected_prefix = format!(
            "ensure:{}:len={}",
            SandboxPreset::FedoraDev.image_tag(),
            SandboxPreset::FedoraDev.containerfile().len()
        );
        assert!(calls.iter().any(|c| c == &expected_prefix));
    }
}
