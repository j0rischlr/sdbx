use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;

use slint::{ComponentHandle, ModelRc, SharedString, VecModel};
use tokio::runtime::Runtime;
use tokio::sync::{RwLock, mpsc};

use crate::config::{AppPreferences, default_config_path, save_preferences_to};
use crate::manager::{ManagerEvent, SandboxManager, ToastLevel};
use crate::model::{
    DisplayMode, ExchangeFolder, LifecycleMode, LogLevel, ResourceLimits, SandboxConfig,
    SandboxInstance, SandboxPreset, SandboxStatus,
};
use crate::preflight::PreflightReport;

use crate::{
    AppWindow, LogLineUi, PreflightStatusUi, PresetInfoUi, QuickConfigUi, SandboxSummaryUi,
};

pub fn setup_ui_bridge(
    app: &AppWindow,
    rt: Arc<Runtime>,
    manager: Arc<SandboxManager>,
    mut events_rx: mpsc::UnboundedReceiver<ManagerEvent>,
    prefs: AppPreferences,
) {
    let prefs_state = Arc::new(RwLock::new(prefs.clone()));
    let selected_id = Arc::new(RwLock::new(Option::<String>::None));

    app.set_dark_mode(prefs.dark_mode);
    app.set_presets(ModelRc::new(VecModel::from(presets_to_ui(&HashSet::new()))));
    app.set_quick_preset_idx(prefs.default_quick_preset.to_index());
    if let Some(last_cfg) = &prefs.last_quick_config {
        app.set_quick_config(config_to_ui(last_cfg));
    } else {
        app.set_quick_config(config_to_ui(&SandboxConfig::default()));
    }

    // Event loop forwarder: tokio -> Slint main thread
    let weak_app = app.as_weak();
    let mgr_for_events = Arc::clone(&manager);
    let sel_for_events = Arc::clone(&selected_id);
    rt.spawn(async move {
        while let Some(event) = events_rx.recv().await {
            match event {
                ManagerEvent::PreflightUpdated(report) => {
                    let ui_report = preflight_to_ui(&report);
                    let ui_presets = presets_to_ui(&report.cached_presets);
                    let _ = weak_app.upgrade_in_event_loop(move |win| {
                        win.set_preflight(ui_report);
                        win.set_presets(ModelRc::new(VecModel::from(ui_presets)));
                    });
                }
                ManagerEvent::SandboxListChanged | ManagerEvent::SandboxUpdated(_) => {
                    let instances = mgr_for_events.list_instances().await;
                    let mut sel = sel_for_events.write().await;
                    if sel.as_ref().is_none_or(|id| !instances.iter().any(|s| &s.id == id)) {
                        *sel = instances.first().map(|s| s.id.clone());
                    }
                    let current_sel = sel.clone();
                    drop(sel);
                    push_sandboxes_to_ui(&weak_app, &instances, current_sel.as_deref());
                }
                ManagerEvent::BuildProgress { sandbox_id, message } => {
                    let _ = sandbox_id;
                    let msg = SharedString::from(message);
                    let _ = weak_app.upgrade_in_event_loop(move |win| {
                        win.set_build_step_message(msg);
                    });
                }
                ManagerEvent::Toast { level, message } => {
                    let lvl_code = match level {
                        ToastLevel::Info => 0,
                        ToastLevel::Success => 1,
                        ToastLevel::Warning => 2,
                        ToastLevel::Error => 3,
                    };
                    let msg = SharedString::from(message);
                    let _ = weak_app.upgrade_in_event_loop(move |win| {
                        win.invoke_show_toast(msg, lvl_code);
                    });
                }
            }
        }
    });

    // Startup: preflight + sync existing Podman sandboxes + stats loop
    {
        let mgr = Arc::clone(&manager);
        rt.spawn(async move {
            mgr.refresh_preflight().await;
            mgr.sync_existing_sandboxes().await;
            mgr.spawn_stats_loop();
        });
    }

    // Theme toggle
    {
        let rt_c = Arc::clone(&rt);
        let prefs_c = Arc::clone(&prefs_state);
        let weak = app.as_weak();
        app.on_toggle_theme_clicked(move || {
            let Some(win) = weak.upgrade() else { return };
            let next_dark = !win.get_dark_mode();
            win.set_dark_mode(next_dark);
            let prefs_inner = Arc::clone(&prefs_c);
            rt_c.spawn(async move {
                let mut guard = prefs_inner.write().await;
                guard.dark_mode = next_dark;
                if let Some(path) = default_config_path() {
                    let _ = save_preferences_to(&path, &guard);
                }
            });
        });
    }

    // Recheck preflight
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        app.on_recheck_preflight_clicked(move || {
            let mgr_i = Arc::clone(&mgr);
            rt_c.spawn(async move {
                mgr_i.refresh_preflight().await;
            });
        });
    }

    // Quick preset selection change (persisted)
    {
        let rt_c = Arc::clone(&rt);
        let prefs_c = Arc::clone(&prefs_state);
        app.on_quick_preset_changed(move |preset_idx| {
            let preset = SandboxPreset::from_index(preset_idx);
            let prefs_inner = Arc::clone(&prefs_c);
            rt_c.spawn(async move {
                let mut guard = prefs_inner.write().await;
                guard.default_quick_preset = preset;
                if let Some(path) = default_config_path() {
                    let _ = save_preferences_to(&path, &guard);
                }
            });
        });
    }

    // Quick launch (selected preset in NewSandboxModal)
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        let sel = Arc::clone(&selected_id);
        let weak = app.as_weak();
        app.on_quick_launch_clicked(move |preset_idx| {
            if let Some(win) = weak.upgrade() {
                win.set_active_view(0);
            }
            let cfg = SandboxConfig::quick_launch(SandboxPreset::from_index(preset_idx));
            let mgr_i = Arc::clone(&mgr);
            let sel_i = Arc::clone(&sel);
            let weak_i = weak.clone();
            rt_c.spawn(async move {
                match mgr_i.launch_sandbox(cfg, true).await {
                    Ok(id) => {
                        *sel_i.write().await = Some(id);
                        let instances = mgr_i.list_instances().await;
                        let current_sel = sel_i.read().await.clone();
                        push_sandboxes_to_ui(&weak_i, &instances, current_sel.as_deref());
                    }
                    Err(e) => {
                        let msg = SharedString::from(e.to_string());
                        let _ = weak_i.upgrade_in_event_loop(move |win| {
                            win.invoke_show_toast(msg, 3);
                        });
                    }
                }
            });
        });
    }

    // Custom launch from QuickConfigView
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        let sel = Arc::clone(&selected_id);
        let prefs_c = Arc::clone(&prefs_state);
        let weak = app.as_weak();
        app.on_custom_launch_clicked(move |ui_cfg| {
            let cfg = ui_to_config(&ui_cfg);
            if let Some(win) = weak.upgrade() {
                win.set_active_view(0);
            }
            let mgr_i = Arc::clone(&mgr);
            let sel_i = Arc::clone(&sel);
            let prefs_i = Arc::clone(&prefs_c);
            let weak_i = weak.clone();
            let cfg_save = cfg.clone();
            rt_c.spawn(async move {
                {
                    let mut guard = prefs_i.write().await;
                    guard.last_quick_config = Some(cfg_save);
                    if let Some(path) = default_config_path() {
                        let _ = save_preferences_to(&path, &guard);
                    }
                }
                match mgr_i.launch_sandbox(cfg, true).await {
                    Ok(id) => {
                        *sel_i.write().await = Some(id);
                        let instances = mgr_i.list_instances().await;
                        let current_sel = sel_i.read().await.clone();
                        push_sandboxes_to_ui(&weak_i, &instances, current_sel.as_deref());
                    }
                    Err(e) => {
                        let msg = SharedString::from(e.to_string());
                        let _ = weak_i.upgrade_in_event_loop(move |win| {
                            win.invoke_show_toast(msg, 3);
                        });
                    }
                }
            });
        });
    }

    // Pick exchange folder via native XDG portal
    {
        let rt_c = Arc::clone(&rt);
        let weak = app.as_weak();
        app.on_pick_exchange_folder_clicked(move || {
            let weak_i = weak.clone();
            rt_c.spawn(async move {
                let picked = tokio::task::spawn_blocking(|| rfd::FileDialog::new().pick_folder())
                    .await
                    .ok()
                    .flatten();
                if let Some(path) = picked {
                    let path_str = SharedString::from(path.display().to_string());
                    let _ = weak_i.upgrade_in_event_loop(move |win| {
                        let mut cfg = win.get_quick_config();
                        cfg.exchange_enabled = true;
                        cfg.exchange_path = path_str;
                        win.set_quick_config(cfg);
                    });
                }
            });
        });
    }

    // Select sandbox in dashboard
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        let sel = Arc::clone(&selected_id);
        let weak = app.as_weak();
        app.on_select_sandbox_clicked(move |id| {
            let id_str = id.to_string();
            let mgr_i = Arc::clone(&mgr);
            let sel_i = Arc::clone(&sel);
            let weak_i = weak.clone();
            rt_c.spawn(async move {
                *sel_i.write().await = Some(id_str.clone());
                let instances = mgr_i.list_instances().await;
                push_sandboxes_to_ui(&weak_i, &instances, Some(&id_str));
            });
        });
    }

    // Open CLI terminal
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        let weak = app.as_weak();
        app.on_open_terminal_clicked(move |id| {
            let id_str = id.to_string();
            let mgr_i = Arc::clone(&mgr);
            let weak_i = weak.clone();
            rt_c.spawn(async move {
                if let Err(e) = mgr_i.open_terminal(&id_str).await {
                    let msg = SharedString::from(e.to_string());
                    let _ = weak_i.upgrade_in_event_loop(move |win| {
                        win.invoke_show_toast(msg, 3);
                    });
                }
            });
        });
    }

    // Open Wayland terminal inside nested Weston
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        let weak = app.as_weak();
        app.on_open_wayland_terminal_clicked(move |id| {
            let id_str = id.to_string();
            let mgr_i = Arc::clone(&mgr);
            let weak_i = weak.clone();
            rt_c.spawn(async move {
                if let Err(e) = mgr_i.open_wayland_terminal(&id_str).await {
                    let msg = SharedString::from(e.to_string());
                    let _ = weak_i.upgrade_in_event_loop(move |win| {
                        win.invoke_show_toast(msg, 3);
                    });
                }
            });
        });
    }

    // Open exchange folder on host
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        app.on_open_exchange_clicked(move |id| {
            let id_str = id.to_string();
            let mgr_i = Arc::clone(&mgr);
            rt_c.spawn(async move {
                let _ = mgr_i.open_exchange_folder(&id_str).await;
            });
        });
    }

    // Run quick command
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        app.on_run_quick_cmd_clicked(move |id, cmd| {
            let id_str = id.to_string();
            let cmd_str = cmd.to_string();
            let mgr_i = Arc::clone(&mgr);
            rt_c.spawn(async move {
                let _ = mgr_i.run_quick_command(&id_str, &cmd_str).await;
            });
        });
    }

    // Stop sandbox
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        app.on_stop_sandbox_clicked(move |id| {
            let id_str = id.to_string();
            let mgr_i = Arc::clone(&mgr);
            rt_c.spawn(async move {
                let _ = mgr_i.stop_sandbox(&id_str).await;
            });
        });
    }

    // Start stopped persistent sandbox
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        app.on_start_sandbox_clicked(move |id| {
            let id_str = id.to_string();
            let mgr_i = Arc::clone(&mgr);
            rt_c.spawn(async move {
                let _ = mgr_i.start_stopped_sandbox(&id_str).await;
            });
        });
    }

    // Destroy sandbox
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        app.on_destroy_sandbox_clicked(move |id| {
            let id_str = id.to_string();
            let mgr_i = Arc::clone(&mgr);
            rt_c.spawn(async move {
                let _ = mgr_i.destroy_sandbox(&id_str).await;
            });
        });
    }

    // Clear logs
    {
        let rt_c = Arc::clone(&rt);
        let mgr = Arc::clone(&manager);
        app.on_clear_logs_clicked(move |id| {
            let id_str = id.to_string();
            let mgr_i = Arc::clone(&mgr);
            rt_c.spawn(async move {
                mgr_i.clear_logs(&id_str).await;
            });
        });
    }
}

fn push_sandboxes_to_ui(
    weak_app: &slint::Weak<AppWindow>,
    instances: &[SandboxInstance],
    selected_id: Option<&str>,
) {
    let summaries: Vec<SandboxSummaryUi> = instances
        .iter()
        .map(|s| summary_to_ui(s, selected_id == Some(s.id.as_str())))
        .collect();

    let selected_instance = selected_id
        .and_then(|id| instances.iter().find(|s| s.id == id))
        .or_else(|| instances.first());

    let detail = selected_instance
        .map(|s| summary_to_ui(s, true))
        .unwrap_or_default();

    let logs: Vec<LogLineUi> = selected_instance
        .map(|s| {
            s.logs
                .iter()
                .map(|l| LogLineUi {
                    timestamp: SharedString::from(&l.timestamp),
                    level: match l.level {
                        LogLevel::Info => 0,
                        LogLevel::Success => 1,
                        LogLevel::Warning => 2,
                        LogLevel::Error => 3,
                        LogLevel::Output => 4,
                    },
                    message: SharedString::from(&l.message),
                })
                .collect()
        })
        .unwrap_or_default();

    let count = instances.len() as i32;
    let _ = weak_app.upgrade_in_event_loop(move |win| {
        let model: ModelRc<SandboxSummaryUi> = ModelRc::new(VecModel::from(summaries));
        let log_model: ModelRc<LogLineUi> = ModelRc::new(VecModel::from(logs));
        win.set_sandboxes(model);
        win.set_sandbox_count(count);
        win.set_selected_sandbox(detail);
        win.set_selected_logs(log_model);
    });
}

fn presets_to_ui(cached: &HashSet<SandboxPreset>) -> Vec<PresetInfoUi> {
    SandboxPreset::ALL
        .iter()
        .enumerate()
        .map(|(idx, preset)| {
            let (r, g, b) = preset.accent_rgb();
            PresetInfoUi {
                index: idx as i32,
                id: SharedString::from(preset.id()),
                name: SharedString::from(preset.name()),
                short_name: SharedString::from(preset.short_name()),
                tagline: SharedString::from(preset.tagline()),
                description: SharedString::from(preset.description()),
                pkg_manager: SharedString::from(preset.package_manager()),
                accent_color: slint::Color::from_rgb_u8(r, g, b),
                cached: cached.contains(preset),
            }
        })
        .collect()
}

fn preflight_to_ui(r: &PreflightReport) -> PreflightStatusUi {
    PreflightStatusUi {
        core_ready: r.is_core_ready(),
        podman_installed: r.podman_installed,
        podman_rootless_ready: r.podman_rootless_ready,
        weston_installed: r.weston_installed,
        wayland_ready: r.is_wayland_ready(),
        dri_available: r.dri_available,
        base_image_cached: r.base_image_cached,
        terminal_name: SharedString::from(
            r.detected_terminal
                .as_deref()
                .unwrap_or("Non détecté"),
        ),
        install_hint: SharedString::from(r.install_hint().unwrap_or_default()),
        summary: SharedString::from(r.summary_message()),
    }
}

fn summary_to_ui(s: &SandboxInstance, selected: bool) -> SandboxSummaryUi {
    let mem_limit = if s.stats.memory_limit_mb > 0.0 {
        s.stats.memory_limit_mb
    } else {
        (s.config.resources.memory_gb * 1024) as f32
    };
    let mem_pct = if mem_limit > 0.0 {
        (s.stats.memory_used_mb / mem_limit).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let cpu_pct = (s.stats.cpu_percent / 100.0).clamp(0.0, 1.0);

    let (status_code, status_label) = match &s.status {
        SandboxStatus::PreparingImage => (0, s.status.label().to_string()),
        SandboxStatus::Starting => (1, s.status.label().to_string()),
        SandboxStatus::Running => (2, s.status.label().to_string()),
        SandboxStatus::Stopping => (3, s.status.label().to_string()),
        SandboxStatus::Stopped => (4, s.status.label().to_string()),
        SandboxStatus::Error(err) => (5, format!("Erreur: {err}")),
    };

    SandboxSummaryUi {
        id: SharedString::from(&s.id),
        name: SharedString::from(&s.config.name),
        preset_name: SharedString::from(s.config.preset.name()),
        pkg_manager: SharedString::from(s.config.preset.package_manager()),
        status_code,
        status_label: SharedString::from(status_label),
        is_pulsing: s.status.is_pulsing(),
        is_running: s.status.is_running(),
        is_stopped: matches!(s.status, SandboxStatus::Stopped),
        is_preparing: matches!(
            s.status,
            SandboxStatus::PreparingImage | SandboxStatus::Starting
        ),
        is_wayland: matches!(s.config.display_mode, DisplayMode::WaylandDesktop { .. }),
        network_enabled: s.config.network_enabled,
        is_ephemeral: s.config.lifecycle == LifecycleMode::Ephemeral,
        has_exchange: s.config.exchange.is_some(),
        exchange_path: SharedString::from(
            s.config
                .exchange
                .as_ref()
                .map(|e| e.host_path.display().to_string())
                .unwrap_or_default(),
        ),
        cpu_ratio: cpu_pct,
        cpu_text: SharedString::from(format!("{:.1}%", s.stats.cpu_percent)),
        mem_ratio: mem_pct,
        mem_text: SharedString::from(format!(
            "{:.0} / {:.0} MiB",
            s.stats.memory_used_mb, mem_limit
        )),
        pids_text: SharedString::from(format!("{}", s.stats.pids)),
        disk_text: SharedString::from(match s.config.resources.disk_gb {
            Some(gb) => format!("{gb} Go"),
            None => "Auto".to_string(),
        }),
        build_step: SharedString::from(s.build_step.as_deref().unwrap_or("")),
        selected,
    }
}

fn config_to_ui(c: &SandboxConfig) -> QuickConfigUi {
    let (display_idx, res_idx) = match c.display_mode {
        DisplayMode::Cli => (0, 0),
        DisplayMode::WaylandDesktop { width, .. } => {
            if width >= 1600 {
                (1, 1)
            } else {
                (1, 0)
            }
        }
    };
    let mem_idx = match c.resources.memory_gb {
        1 => 0,
        2 => 1,
        4 => 2,
        _ => 3,
    };
    let cpu_idx = match c.resources.cpus {
        1 => 0,
        2 => 1,
        _ => 2,
    };
    let disk_idx = match c.resources.disk_gb {
        None => 0,
        Some(5) => 1,
        Some(10) => 2,
        Some(20) => 3,
        Some(_) => 4,
    };

    QuickConfigUi {
        name: SharedString::from(&c.name),
        preset_idx: c.preset.to_index(),
        network_enabled: c.network_enabled,
        display_mode: display_idx,
        resolution_idx: res_idx,
        lifecycle_mode: if c.lifecycle == LifecycleMode::Ephemeral {
            0
        } else {
            1
        },
        exchange_enabled: c.exchange.is_some(),
        exchange_path: SharedString::from(
            c.exchange
                .as_ref()
                .map(|e| e.host_path.display().to_string())
                .unwrap_or_default(),
        ),
        exchange_read_only: c.exchange.as_ref().map(|e| e.read_only).unwrap_or(false),
        memory_idx: mem_idx,
        cpu_idx,
        disk_idx,
        enable_gpu: c.resources.enable_gpu,
        git_url: SharedString::from(c.git_clone_url.as_deref().unwrap_or("")),
    }
}

fn ui_to_config(u: &QuickConfigUi) -> SandboxConfig {
    let display_mode = if u.display_mode == 1 {
        if u.resolution_idx == 1 {
            DisplayMode::WaylandDesktop {
                width: 1600,
                height: 900,
            }
        } else {
            DisplayMode::WaylandDesktop {
                width: 1280,
                height: 800,
            }
        }
    } else {
        DisplayMode::Cli
    };

    let memory_gb = match u.memory_idx {
        0 => 1,
        1 => 2,
        2 => 4,
        _ => 8,
    };
    let cpus = match u.cpu_idx {
        0 => 1,
        1 => 2,
        _ => 4,
    };
    let disk_gb = match u.disk_idx {
        1 => Some(5),
        2 => Some(10),
        3 => Some(20),
        4 => Some(50),
        _ => None,
    };

    let exchange_str = u.exchange_path.trim().to_string();
    let exchange = if u.exchange_enabled && !exchange_str.is_empty() {
        Some(ExchangeFolder {
            host_path: PathBuf::from(exchange_str),
            read_only: u.exchange_read_only,
        })
    } else {
        None
    };

    let git_trimmed = u.git_url.trim().to_string();
    let git_clone_url = if git_trimmed.is_empty() {
        None
    } else {
        Some(git_trimmed)
    };

    SandboxConfig {
        name: u.name.to_string(),
        preset: SandboxPreset::from_index(u.preset_idx),
        network_enabled: u.network_enabled,
        display_mode,
        lifecycle: if u.lifecycle_mode == 0 {
            LifecycleMode::Ephemeral
        } else {
            LifecycleMode::Persistent
        },
        exchange,
        resources: ResourceLimits {
            memory_gb,
            cpus,
            pids_limit: 512,
            enable_gpu: u.enable_gpu,
            disk_gb,
        },
        git_clone_url,
    }
}
