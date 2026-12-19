use std::collections::HashSet;
use std::path::Path;

use tokio::process::Command;

use crate::model::SandboxPreset;
use crate::terminal::detect_host_terminal;

#[derive(Debug, Clone, Default)]
pub struct PreflightReport {
    pub podman_installed: bool,
    pub podman_version: Option<String>,
    pub podman_rootless_ready: bool,
    pub weston_installed: bool,
    pub host_wayland_active: bool,
    pub dri_available: bool,
    pub detected_terminal: Option<String>,
    pub base_image_cached: bool,
    pub cached_presets: HashSet<SandboxPreset>,
}

impl PreflightReport {
    pub fn is_core_ready(&self) -> bool {
        self.podman_installed && self.podman_rootless_ready
    }

    pub fn is_wayland_ready(&self) -> bool {
        self.weston_installed && self.host_wayland_active
    }

    pub fn install_hint(&self) -> Option<String> {
        let mut packages = Vec::new();
        if !self.podman_installed {
            packages.push("podman");
        }
        if !self.weston_installed {
            packages.push("weston");
        }
        if packages.is_empty() {
            None
        } else {
            Some(format!("sudo pacman -S {}", packages.join(" ")))
        }
    }

    pub fn summary_message(&self) -> String {
        if !self.podman_installed {
            return "Podman est requis pour créer des sandboxes isolées.".into();
        }
        if !self.podman_rootless_ready {
            return "Podman est installé mais le mode rootless (subuid/subgid) n'est pas encore prêt.".into();
        }
        if !self.weston_installed {
            return "Système prêt en mode CLI. Installez `weston` pour activer le bureau Wayland imbriqué.".into();
        }
        "Environnement prêt (Podman rootless + Weston Wayland).".into()
    }
}

pub async fn run_preflight() -> PreflightReport {
    let mut report = PreflightReport::default();

    if let Ok(output) = Command::new("podman").arg("--version").output().await
        && output.status.success()
    {
        report.podman_installed = true;
        let ver = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if !ver.is_empty() {
            report.podman_version = Some(ver);
        }
    }

    if report.podman_installed {
        if let Ok(output) = Command::new("podman")
            .args(["info", "--format", "json"])
            .output()
            .await
            && output.status.success()
            && let Ok(val) = serde_json::from_slice::<serde_json::Value>(&output.stdout)
        {
            report.podman_rootless_ready = val
                .pointer("/host/security/rootless")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
        }

        if let Ok(output) = Command::new("podman")
            .args(["images", "--format", "{{.Repository}}:{{.Tag}}"])
            .output()
            .await
            && output.status.success()
        {
            let stdout = String::from_utf8_lossy(&output.stdout);
            report.cached_presets = parse_cached_presets(&stdout);
            report.base_image_cached = report.cached_presets.contains(&SandboxPreset::UbuntuDev);
        }
    }

    report.weston_installed = command_exists("weston").await;
    report.host_wayland_active = check_host_wayland_active();
    report.dri_available = Path::new("/dev/dri").exists();
    report.detected_terminal = detect_host_terminal().await;

    report
}

pub async fn command_exists(bin: &str) -> bool {
    Command::new("which")
        .arg(bin)
        .output()
        .await
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn check_host_wayland_active() -> bool {
    let Ok(display) = std::env::var("WAYLAND_DISPLAY") else {
        return false;
    };
    let Ok(runtime_dir) = std::env::var("XDG_RUNTIME_DIR") else {
        return false;
    };
    Path::new(&runtime_dir).join(display).exists()
}

pub fn parse_cached_presets(podman_images_stdout: &str) -> HashSet<SandboxPreset> {
    let present: HashSet<&str> = podman_images_stdout
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();

    SandboxPreset::ALL
        .iter()
        .copied()
        .filter(|p| present.contains(p.image_tag()))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cached_presets_from_podman_images_output() {
        let stdout = "\
docker.io/library/ubuntu:24.04
localhost/sdbx-ubuntu-dev:v1
localhost/sdbx-alpine-dev:v1
<none>:<none>
";
        let cached = parse_cached_presets(stdout);
        assert!(cached.contains(&SandboxPreset::UbuntuDev));
        assert!(cached.contains(&SandboxPreset::AlpineDev));
        assert!(!cached.contains(&SandboxPreset::FedoraDev));
        assert!(!cached.contains(&SandboxPreset::DebianDev));
        assert!(!cached.contains(&SandboxPreset::ArchDev));
    }
}
