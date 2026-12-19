use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use tokio::process::{Child, Command};

use crate::error::SdbxError;

pub struct WaylandSession {
    #[allow(dead_code)]
    pub socket_name: String,
    pub socket_host_path: PathBuf,
    runtime_dir: PathBuf,
    container_id_file: PathBuf,
    child: Child,
}

pub fn render_weston_ini(launcher_script_path: &Path) -> String {
    let icon_line = if Path::new("/usr/share/icons/hicolor/24x24/apps/utilities-terminal.png").exists() {
        "icon=/usr/share/icons/hicolor/24x24/apps/utilities-terminal.png\n"
    } else {
        ""
    };

    format!(
        "[core]\n\
shell=desktop-shell.so\n\
idle-time=0\n\
\n\
[shell]\n\
panel-position=top\n\
locking=false\n\
background-color=0xff0f172a\n\
panel-color=0xff1e293b\n\
clock-format=minutes\n\
\n\
[launcher]\n\
{icon_line}path={}\n",
        launcher_script_path.display()
    )
}

pub fn render_launcher_script(container_id_file: &Path) -> String {
    format!(
        "#!/bin/sh\n\
CID=$(cat \"{}\" 2>/dev/null)\n\
if [ -n \"$CID\" ]; then\n\
    exec podman exec -d -w /home/sandbox/workspace \"$CID\" foot\n\
fi\n",
        container_id_file.display()
    )
}

impl WaylandSession {
    pub async fn start(short_id: &str, width: u32, height: u32) -> Result<Self, SdbxError> {
        let host_runtime = std::env::var("XDG_RUNTIME_DIR")
            .map(PathBuf::from)
            .map_err(|_| SdbxError::WaylandUnavailable("XDG_RUNTIME_DIR non défini".into()))?;

        let runtime_dir = std::env::temp_dir().join(format!("sdbx-wl-{short_id}"));
        tokio::fs::create_dir_all(&runtime_dir).await?;
        std::fs::set_permissions(&runtime_dir, std::fs::Permissions::from_mode(0o700))?;

        let container_id_file = runtime_dir.join("container_id");
        let launcher_script = runtime_dir.join("launch-sandbox-term.sh");
        tokio::fs::write(&launcher_script, render_launcher_script(&container_id_file)).await?;
        std::fs::set_permissions(&launcher_script, std::fs::Permissions::from_mode(0o755))?;

        let weston_ini = runtime_dir.join("weston.ini");
        tokio::fs::write(&weston_ini, render_weston_ini(&launcher_script)).await?;

        let socket_name = format!("sdbx-{short_id}");
        let socket_host_path = host_runtime.join(&socket_name);
        if socket_host_path.exists() {
            let _ = tokio::fs::remove_file(&socket_host_path).await;
        }

        let child = Command::new("weston")
            .args([
                "--backend=wayland",
                &format!("--config={}", weston_ini.display()),
                &format!("--socket={socket_name}"),
                &format!("--width={width}"),
                &format!("--height={height}"),
            ])
            .spawn()
            .map_err(|e| SdbxError::WaylandUnavailable(format!("Impossible de lancer weston : {e}")))?;

        for _ in 0..100 {
            if socket_host_path.exists() {
                return Ok(Self {
                    socket_name,
                    socket_host_path,
                    runtime_dir,
                    container_id_file,
                    child,
                });
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }

        let mut session = Self {
            socket_name,
            socket_host_path,
            runtime_dir,
            container_id_file,
            child,
        };
        session.stop().await;
        Err(SdbxError::WaylandUnavailable(
            "Le socket Wayland isolé de Weston n'est pas apparu dans le délai imparti.".into(),
        ))
    }

    pub fn is_alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    pub async fn set_container_id(&self, container_id: &str) -> Result<(), SdbxError> {
        tokio::fs::write(&self.container_id_file, container_id).await?;
        Ok(())
    }

    pub async fn stop(&mut self) {
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        if self.socket_host_path.exists() {
            let _ = tokio::fs::remove_file(&self.socket_host_path).await;
        }
        let _ = tokio::fs::remove_dir_all(&self.runtime_dir).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn weston_ini_overrides_default_host_terminal_launcher() {
        let ini = render_weston_ini(Path::new("/tmp/sdbx-wl-123/launch-sandbox-term.sh"));
        assert!(ini.contains("[launcher]"));
        assert!(ini.contains("path=/tmp/sdbx-wl-123/launch-sandbox-term.sh"));
        assert!(!ini.contains("weston-terminal"));
    }

    #[test]
    fn launcher_script_uses_podman_exec_foot() {
        let script = render_launcher_script(Path::new("/tmp/sdbx-wl-123/container_id"));
        assert!(script.contains("podman exec -d"));
        assert!(script.contains("foot"));
    }
}
