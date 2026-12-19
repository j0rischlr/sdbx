use std::path::{Path, PathBuf};
use std::process::Stdio;

use serde::Deserialize;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::Command;
use tokio::sync::mpsc;

use crate::backend::{
    BackendLaunchContext, BoxFuture, BuildProgressEvent, ManagedContainerInfo, SandboxBackend,
};
use crate::error::SdbxError;
use crate::model::{DisplayMode, LifecycleMode, SandboxConfig, SandboxPreset, SandboxStats};

#[derive(Debug, Default, Clone)]
pub struct PodmanBackend;

impl PodmanBackend {
    pub fn new() -> Self {
        Self
    }
}

pub fn is_selinux_enforcing() -> bool {
    Path::new("/sys/fs/selinux").exists()
}

pub fn build_run_args(
    id: &str,
    config: &SandboxConfig,
    ctx: &BackendLaunchContext,
    selinux_active: bool,
    dri_exists: bool,
) -> Vec<String> {
    let mut args = vec![
        "run".into(),
        "-d".into(),
        "--name".into(),
        format!("sdbx-{id}"),
        "--hostname".into(),
        config.name.clone(),
        "--init".into(),
        "--userns=keep-id".into(),
        "--label".into(),
        "sdbx.managed=true".into(),
        "--label".into(),
        format!("sdbx.id={id}"),
        "--label".into(),
        format!("sdbx.name={}", config.name),
        "--label".into(),
        format!("sdbx.preset={}", config.preset.id()),
        "--label".into(),
        format!(
            "sdbx.ephemeral={}",
            matches!(config.lifecycle, LifecycleMode::Ephemeral)
        ),
        "--label".into(),
        format!(
            "sdbx.display={}",
            match config.display_mode {
                DisplayMode::Cli => "cli",
                DisplayMode::WaylandDesktop { .. } => "wayland",
            }
        ),
        "--label".into(),
        format!("sdbx.network={}", config.network_enabled),
    ];

    if config.network_enabled {
        args.push("--network=pasta".into());
    } else {
        args.push("--network=none".into());
    }

    args.push(format!("--memory={}g", config.resources.memory_gb));
    args.push(format!("--cpus={}", config.resources.cpus));
    args.push(format!("--pids-limit={}", config.resources.pids_limit));
    if let Some(disk_gb) = config.resources.disk_gb {
        args.push("--storage-opt".into());
        args.push(format!("size={disk_gb}G"));
    }

    if let Some(exchange) = &config.exchange {
        let mode = if exchange.read_only { "ro" } else { "rw" };
        let suffix = if selinux_active {
            format!("{mode},Z")
        } else {
            mode.to_string()
        };
        args.push("--label".into());
        args.push(format!("sdbx.exchange={}", exchange.host_path.display()));
        args.push("-v".into());
        args.push(format!(
            "{}:/exchange:{}",
            exchange.host_path.display(),
            suffix
        ));
    }

    if let Some(socket_path) = &ctx.wayland_socket_host_path {
        args.extend([
            "-e".into(),
            "XDG_RUNTIME_DIR=/tmp/sdbx-runtime".into(),
            "-e".into(),
            "WAYLAND_DISPLAY=wayland-0".into(),
            "-e".into(),
            "GDK_BACKEND=wayland".into(),
            "-e".into(),
            "QT_QPA_PLATFORM=wayland".into(),
            "-e".into(),
            "SDL_VIDEODRIVER=wayland".into(),
            "-e".into(),
            "MOZ_ENABLE_WAYLAND=1".into(),
            "-e".into(),
            "ELECTRON_OZONE_PLATFORM_HINT=wayland".into(),
            "-v".into(),
            format!("{}:/tmp/sdbx-runtime/wayland-0:rw", socket_path.display()),
        ]);

        if config.resources.enable_gpu && dri_exists {
            args.extend([
                "--device".into(),
                "/dev/dri".into(),
                "--group-add".into(),
                "keep-groups".into(),
            ]);
        }
    }

    args.push(config.preset.image_tag().to_string());
    args.extend(["sleep".into(), "infinity".into()]);
    args
}

pub fn parse_podman_stats_json(json_str: &str) -> Result<SandboxStats, SdbxError> {
    #[derive(Deserialize)]
    struct RawStats {
        #[serde(alias = "cpu_percent", alias = "CPU")]
        cpu: Option<String>,
        #[serde(alias = "mem_usage", alias = "MemUsage")]
        mem_usage: Option<String>,
        #[serde(alias = "pids", alias = "PIDS")]
        pids: Option<String>,
    }

    let entries: Vec<RawStats> = serde_json::from_str(json_str).map_err(|e| {
        SdbxError::CommandFailed {
            command: "podman stats".into(),
            stderr: e.to_string(),
        }
    })?;

    let Some(first) = entries.into_iter().next() else {
        return Ok(SandboxStats::default());
    };

    let cpu_percent = first
        .cpu
        .as_deref()
        .map(parse_percent)
        .unwrap_or(0.0);

    let (memory_used_mb, memory_limit_mb) = first
        .mem_usage
        .as_deref()
        .map(parse_mem_usage_pair)
        .unwrap_or((0.0, 0.0));

    let pids = first
        .pids
        .as_deref()
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);

    Ok(SandboxStats {
        cpu_percent,
        memory_used_mb,
        memory_limit_mb,
        pids,
    })
}

fn parse_percent(raw: &str) -> f32 {
    raw.trim()
        .trim_end_matches('%')
        .trim()
        .parse::<f32>()
        .unwrap_or(0.0)
}

fn parse_mem_usage_pair(raw: &str) -> (f32, f32) {
    let mut parts = raw.split('/');
    let used = parts.next().map(parse_size_mb).unwrap_or(0.0);
    let limit = parts.next().map(parse_size_mb).unwrap_or(0.0);
    (used, limit)
}

pub fn parse_size_mb(raw: &str) -> f32 {
    let s = raw.trim();
    let split_idx = s
        .find(|c: char| !c.is_ascii_digit() && c != '.')
        .unwrap_or(s.len());
    let num = s[..split_idx].trim().parse::<f32>().unwrap_or(0.0);
    let unit = s[split_idx..].trim().to_ascii_lowercase();

    match unit.as_str() {
        "b" => num / (1024.0 * 1024.0),
        "kb" => num / 1000.0,
        "kib" => num / 1024.0,
        "mb" => num,
        "mib" => num,
        "gb" => num * 1000.0,
        "gib" => num * 1024.0,
        _ => num,
    }
}

pub fn parse_podman_ps_json(json_str: &str) -> Result<Vec<ManagedContainerInfo>, SdbxError> {
    #[derive(Deserialize)]
    struct RawPs {
        #[serde(alias = "Id")]
        id: String,
        #[serde(alias = "State")]
        state: Option<String>,
        #[serde(alias = "Labels")]
        labels: Option<std::collections::HashMap<String, String>>,
    }

    let trimmed = json_str.trim();
    if trimmed.is_empty() || trimmed == "null" {
        return Ok(Vec::new());
    }

    let items: Vec<RawPs> = serde_json::from_str(trimmed).map_err(|e| SdbxError::CommandFailed {
        command: "podman ps".into(),
        stderr: e.to_string(),
    })?;

    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let labels = item.labels.unwrap_or_default();
        let sb_id = labels
            .get("sdbx.id")
            .cloned()
            .unwrap_or_else(|| item.id.chars().take(8).collect());
        let name = labels
            .get("sdbx.name")
            .cloned()
            .unwrap_or_else(|| format!("sdbx-{sb_id}"));
        let preset = labels
            .get("sdbx.preset")
            .and_then(|v| SandboxPreset::from_id(v))
            .unwrap_or(SandboxPreset::UbuntuDev);
        let ephemeral = labels
            .get("sdbx.ephemeral")
            .map(|v| v == "true")
            .unwrap_or(true);
        let network_enabled = labels
            .get("sdbx.network")
            .map(|v| v == "true")
            .unwrap_or(true);
        let display_mode = match labels.get("sdbx.display").map(String::as_str) {
            Some("wayland") => DisplayMode::WaylandDesktop {
                width: 1280,
                height: 800,
            },
            _ => DisplayMode::Cli,
        };
        let lifecycle = if ephemeral {
            LifecycleMode::Ephemeral
        } else {
            LifecycleMode::Persistent
        };
        let exchange_host_path = labels
            .get("sdbx.exchange")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let running = item
            .state
            .as_deref()
            .map(|s| s.eq_ignore_ascii_case("running"))
            .unwrap_or(false);

        out.push(ManagedContainerInfo {
            id: sb_id,
            container_id: item.id,
            name,
            preset,
            running,
            network_enabled,
            display_mode,
            lifecycle,
            exchange_host_path,
        });
    }
    Ok(out)
}

impl SandboxBackend for PodmanBackend {
    fn kind(&self) -> &'static str {
        "podman-rootless"
    }

    fn image_exists<'a>(&'a self, image_tag: &'a str) -> BoxFuture<'a, Result<bool, SdbxError>> {
        Box::pin(async move {
            let output = Command::new("podman")
                .args(["image", "exists", image_tag])
                .output()
                .await
                .map_err(|e| SdbxError::BackendUnavailable(e.to_string()))?;
            Ok(output.status.success())
        })
    }

    fn ensure_image<'a>(
        &'a self,
        image_tag: &'a str,
        image_label: &'a str,
        containerfile_content: &'a str,
        uid: u32,
        gid: u32,
        progress_tx: mpsc::UnboundedSender<BuildProgressEvent>,
    ) -> BoxFuture<'a, Result<(), SdbxError>> {
        Box::pin(async move {
            if self.image_exists(image_tag).await? {
                let _ = progress_tx.send(BuildProgressEvent::Step(
                    "Image prête dans le cache local.".into(),
                ));
                return Ok(());
            }

            let _ = progress_tx.send(BuildProgressEvent::Step(format!(
                "Construction initiale de l'image {image_label}…"
            )));

            let build_dir =
                std::env::temp_dir().join(format!("sdbx-build-{}", uuid::Uuid::new_v4()));
            tokio::fs::create_dir_all(&build_dir).await?;
            let cf_path = build_dir.join("Containerfile");
            tokio::fs::write(&cf_path, containerfile_content).await?;

            let mut child = Command::new("podman")
                .args([
                    "build",
                    "--build-arg",
                    &format!("USER_UID={uid}"),
                    "--build-arg",
                    &format!("USER_GID={gid}"),
                    "-t",
                    image_tag,
                    "-f",
                ])
                .arg(&cf_path)
                .arg(&build_dir)
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .map_err(|e| SdbxError::BackendUnavailable(e.to_string()))?;

            let stdout = child.stdout.take();
            let stderr = child.stderr.take();

            let tx_out = progress_tx.clone();
            let out_task = tokio::spawn(async move {
                if let Some(out) = stdout {
                    let mut lines = BufReader::new(out).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let _ = tx_out.send(BuildProgressEvent::LogLine(line));
                    }
                }
            });

            let tx_err = progress_tx.clone();
            let err_task = tokio::spawn(async move {
                let mut collected = Vec::new();
                if let Some(err) = stderr {
                    let mut lines = BufReader::new(err).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let _ = tx_err.send(BuildProgressEvent::LogLine(line.clone()));
                        if collected.len() > 20 {
                            collected.remove(0);
                        }
                        collected.push(line);
                    }
                }
                collected.join("\n")
            });

            let status = child.wait().await?;
            let _ = out_task.await;
            let last_stderr = err_task.await.unwrap_or_default();
            let _ = tokio::fs::remove_dir_all(&build_dir).await;

            if !status.success() {
                return Err(SdbxError::ImageBuildFailed {
                    code: status.code().unwrap_or(-1),
                    details: last_stderr,
                });
            }

            let _ = progress_tx.send(BuildProgressEvent::Step(format!(
                "Image {image_label} construite avec succès."
            )));
            Ok(())
        })
    }

    fn create_and_start<'a>(
        &'a self,
        id: &'a str,
        config: &'a SandboxConfig,
        ctx: &'a BackendLaunchContext,
    ) -> BoxFuture<'a, Result<String, SdbxError>> {
        Box::pin(async move {
            let args = build_run_args(
                id,
                config,
                ctx,
                is_selinux_enforcing(),
                Path::new("/dev/dri").exists(),
            );
            let output = Command::new("podman")
                .args(&args)
                .output()
                .await
                .map_err(|e| SdbxError::BackendUnavailable(e.to_string()))?;

            if !output.status.success() {
                return Err(SdbxError::CommandFailed {
                    command: "podman run".into(),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }

            let cid = String::from_utf8_lossy(&output.stdout).trim().to_string();
            Ok(cid)
        })
    }

    fn start_existing<'a>(
        &'a self,
        container_id: &'a str,
    ) -> BoxFuture<'a, Result<(), SdbxError>> {
        Box::pin(async move {
            let output = Command::new("podman")
                .args(["start", container_id])
                .output()
                .await?;
            if !output.status.success() {
                return Err(SdbxError::CommandFailed {
                    command: format!("podman start {container_id}"),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
            Ok(())
        })
    }

    fn stop<'a>(
        &'a self,
        container_id: &'a str,
        remove: bool,
    ) -> BoxFuture<'a, Result<(), SdbxError>> {
        Box::pin(async move {
            let output = Command::new("podman")
                .args(["stop", "-t", "3", container_id])
                .output()
                .await?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                if !stderr.contains("no such container") {
                    return Err(SdbxError::CommandFailed {
                        command: format!("podman stop {container_id}"),
                        stderr,
                    });
                }
            }
            if remove {
                self.remove(container_id).await?;
            }
            Ok(())
        })
    }

    fn remove<'a>(&'a self, container_id: &'a str) -> BoxFuture<'a, Result<(), SdbxError>> {
        Box::pin(async move {
            let output = Command::new("podman")
                .args(["rm", "-f", container_id])
                .output()
                .await?;
            if !output.status.success() {
                let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
                if !stderr.contains("no such container") {
                    return Err(SdbxError::CommandFailed {
                        command: format!("podman rm {container_id}"),
                        stderr,
                    });
                }
            }
            Ok(())
        })
    }

    fn exec_command<'a>(
        &'a self,
        container_id: &'a str,
        command: &'a [String],
        output_tx: mpsc::UnboundedSender<String>,
    ) -> BoxFuture<'a, Result<i32, SdbxError>> {
        Box::pin(async move {
            let mut cmd = Command::new("podman");
            cmd.args(["exec", "-w", "/home/sandbox/workspace", container_id]);
            cmd.args(command);
            cmd.stdout(Stdio::piped()).stderr(Stdio::piped());

            let mut child = cmd.spawn()?;
            let stdout = child.stdout.take();
            let stderr = child.stderr.take();

            let tx_out = output_tx.clone();
            let out_task = tokio::spawn(async move {
                if let Some(out) = stdout {
                    let mut lines = BufReader::new(out).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let _ = tx_out.send(line);
                    }
                }
            });

            let tx_err = output_tx.clone();
            let err_task = tokio::spawn(async move {
                if let Some(err) = stderr {
                    let mut lines = BufReader::new(err).lines();
                    while let Ok(Some(line)) = lines.next_line().await {
                        let _ = tx_err.send(line);
                    }
                }
            });

            let status = child.wait().await?;
            let _ = out_task.await;
            let _ = err_task.await;
            Ok(status.code().unwrap_or(-1))
        })
    }

    fn exec_detached<'a>(
        &'a self,
        container_id: &'a str,
        command: &'a [String],
    ) -> BoxFuture<'a, Result<(), SdbxError>> {
        Box::pin(async move {
            let mut cmd = Command::new("podman");
            cmd.args(["exec", "-d", "-w", "/home/sandbox/workspace", container_id]);
            cmd.args(command);
            let output = cmd.output().await?;
            if !output.status.success() {
                return Err(SdbxError::CommandFailed {
                    command: "podman exec -d".into(),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
            Ok(())
        })
    }

    fn stats<'a>(&'a self, container_id: &'a str) -> BoxFuture<'a, Result<SandboxStats, SdbxError>> {
        Box::pin(async move {
            let output = Command::new("podman")
                .args(["stats", "--no-stream", "--format", "json", container_id])
                .output()
                .await?;
            if !output.status.success() {
                return Err(SdbxError::CommandFailed {
                    command: "podman stats".into(),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
            parse_podman_stats_json(&String::from_utf8_lossy(&output.stdout))
        })
    }

    fn list_managed(&self) -> BoxFuture<'_, Result<Vec<ManagedContainerInfo>, SdbxError>> {
        Box::pin(async move {
            let output = Command::new("podman")
                .args([
                    "ps",
                    "-a",
                    "--filter",
                    "label=sdbx.managed=true",
                    "--format",
                    "json",
                ])
                .output()
                .await?;
            if !output.status.success() {
                return Err(SdbxError::CommandFailed {
                    command: "podman ps".into(),
                    stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
                });
            }
            parse_podman_ps_json(&String::from_utf8_lossy(&output.stdout))
        })
    }

    fn interactive_shell_command(&self, container_id: &str) -> Vec<String> {
        vec![
            "podman".into(),
            "exec".into(),
            "-it".into(),
            "-w".into(),
            "/home/sandbox/workspace".into(),
            container_id.to_string(),
            "/bin/bash".into(),
            "-l".into(),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ExchangeFolder, ResourceLimits, SandboxPreset};

    #[test]
    fn build_run_args_default_preset() {
        let cfg = SandboxConfig {
            name: "my-box".into(),
            preset: SandboxPreset::UbuntuDev,
            network_enabled: true,
            display_mode: DisplayMode::Cli,
            lifecycle: LifecycleMode::Ephemeral,
            exchange: None,
            resources: ResourceLimits::default(),
            git_clone_url: None,
        };
        let args = build_run_args("abcd", &cfg, &BackendLaunchContext::default(), false, false);
        assert!(args.contains(&"--network=pasta".into()));
        assert!(args.contains(&"--userns=keep-id".into()));
        assert!(args.contains(&"--memory=2g".into()));
        assert!(args.contains(&"--cpus=2".into()));
        assert!(args.contains(&"--pids-limit=512".into()));
        assert!(!args.iter().any(|a| a.contains("WAYLAND_DISPLAY")));
    }

    #[test]
    fn build_run_args_offline_and_exchange_ro_no_selinux() {
        let cfg = SandboxConfig {
            name: "offline".into(),
            network_enabled: false,
            exchange: Some(ExchangeFolder {
                host_path: PathBuf::from("/tmp/share"),
                read_only: true,
            }),
            ..Default::default()
        };
        let args = build_run_args("1234", &cfg, &BackendLaunchContext::default(), false, false);
        assert!(args.contains(&"--network=none".into()));
        assert!(args.contains(&"/tmp/share:/exchange:ro".into()));
        assert!(!args.iter().any(|a| a.contains(":Z")));
    }

    #[test]
    fn build_run_args_nested_wayland_mounts_only_isolated_socket() {
        let cfg = SandboxConfig {
            name: "gui-box".into(),
            display_mode: DisplayMode::WaylandDesktop {
                width: 1280,
                height: 800,
            },
            resources: ResourceLimits {
                enable_gpu: true,
                ..Default::default()
            },
            ..Default::default()
        };
        let ctx = BackendLaunchContext {
            wayland_socket_host_path: Some(PathBuf::from("/run/user/1000/sdbx-wl-99")),
        };
        let args = build_run_args("99", &cfg, &ctx, false, true);
        assert!(args.contains(&"/run/user/1000/sdbx-wl-99:/tmp/sdbx-runtime/wayland-0:rw".into()));
        assert!(!args.iter().any(|a| a.contains("wayland-0:/")));
        assert!(args.contains(&"GDK_BACKEND=wayland".into()));
        assert!(args.contains(&"MOZ_ENABLE_WAYLAND=1".into()));
        assert!(args.contains(&"/dev/dri".into()));
    }

    #[test]
    fn parses_podman_stats_json() {
        let sample = r#"[{"cpu_percent":"3.42%","mem_usage":"142.5MiB / 2GiB","pids":"12"}]"#;
        let stats = parse_podman_stats_json(sample).unwrap();
        assert!((stats.cpu_percent - 3.42).abs() < 0.01);
        assert!((stats.memory_used_mb - 142.5).abs() < 0.1);
        assert!((stats.memory_limit_mb - 2048.0).abs() < 0.1);
        assert_eq!(stats.pids, 12);
    }

    #[test]
    fn parses_podman_ps_json() {
        let sample = r#"[{"Id":"abc123def456","State":"running","Labels":{"sdbx.id":"1111","sdbx.name":"dev","sdbx.preset":"arch-dev","sdbx.ephemeral":"false","sdbx.network":"true","sdbx.display":"wayland"}}]"#;
        let list = parse_podman_ps_json(sample).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, "1111");
        assert_eq!(list[0].preset, SandboxPreset::ArchDev);
        assert!(list[0].running);
        assert_eq!(list[0].lifecycle, LifecycleMode::Persistent);
        assert!(matches!(list[0].display_mode, DisplayMode::WaylandDesktop { .. }));
    }

    #[test]
    fn build_run_args_includes_preset_label_and_image_tag() {
        let cfg = SandboxConfig {
            name: "alpine-box".into(),
            preset: SandboxPreset::AlpineDev,
            ..Default::default()
        };
        let args = build_run_args("a1", &cfg, &BackendLaunchContext::default(), false, false);
        assert!(args.contains(&"sdbx.preset=alpine-dev".into()));
        assert!(args.contains(&"localhost/sdbx-alpine-dev:v1".into()));
    }
}
