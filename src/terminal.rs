use std::path::Path;

use tokio::process::Command;

use crate::error::SdbxError;
use crate::preflight::command_exists;

const TERMINAL_CANDIDATES: &[&str] = &[
    "kgx",
    "gnome-terminal",
    "ptyxis",
    "alacritty",
    "kitty",
    "foot",
    "wezterm",
    "konsole",
    "xterm",
];

pub async fn detect_host_terminal() -> Option<String> {
    for candidate in TERMINAL_CANDIDATES {
        if command_exists(candidate).await {
            return Some((*candidate).to_string());
        }
    }
    None
}

pub fn build_terminal_invocation(
    terminal: &str,
    title: &str,
    inner_command: &[String],
) -> Vec<String> {
    let mut args = match terminal {
        "kgx" => vec![
            terminal.into(),
            "--title".into(),
            title.into(),
            "--".into(),
        ],
        "gnome-terminal" => vec![
            terminal.into(),
            format!("--title={title}"),
            "--".into(),
        ],
        "ptyxis" => vec![
            terminal.into(),
            "--title".into(),
            title.into(),
            "--".into(),
        ],
        "alacritty" => vec![
            terminal.into(),
            "--title".into(),
            title.into(),
            "-e".into(),
        ],
        "kitty" => vec![
            terminal.into(),
            "--title".into(),
            title.into(),
        ],
        "foot" => vec![
            terminal.into(),
            "--title".into(),
            title.into(),
        ],
        "wezterm" => vec![
            terminal.into(),
            "start".into(),
            "--".into(),
        ],
        "konsole" => vec![
            terminal.into(),
            "-e".into(),
        ],
        _ => vec![
            terminal.into(),
            "-T".into(),
            title.into(),
            "-e".into(),
        ],
    };

    args.extend(inner_command.iter().cloned());
    args
}

pub async fn open_host_terminal(
    preferred: Option<&str>,
    sandbox_name: &str,
    inner_command: &[String],
) -> Result<(), SdbxError> {
    let terminal = match preferred {
        Some(t) if command_exists(t).await => t.to_string(),
        _ => detect_host_terminal()
            .await
            .ok_or(SdbxError::TerminalNotFound)?,
    };

    let title = format!("sdbx · {sandbox_name}");
    let full_args = build_terminal_invocation(&terminal, &title, inner_command);

    Command::new(&full_args[0])
        .args(&full_args[1..])
        .spawn()
        .map_err(|e| SdbxError::CommandFailed {
            command: terminal,
            stderr: e.to_string(),
        })?;

    Ok(())
}

pub async fn open_folder_on_host(path: &Path) -> Result<(), SdbxError> {
    Command::new("xdg-open")
        .arg(path)
        .spawn()
        .map_err(|e| SdbxError::CommandFailed {
            command: "xdg-open".into(),
            stderr: e.to_string(),
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_kgx_and_gnome_terminal_invocations() {
        let inner = vec!["podman".into(), "exec".into(), "-it".into(), "cid".into(), "bash".into()];
        let kgx = build_terminal_invocation("kgx", "sdbx · test", &inner);
        assert_eq!(kgx[0], "kgx");
        assert_eq!(kgx[1], "--title");
        assert_eq!(kgx[3], "--");
        assert_eq!(kgx[4], "podman");

        let gt = build_terminal_invocation("gnome-terminal", "sdbx · test", &inner);
        assert_eq!(gt[0], "gnome-terminal");
        assert_eq!(gt[1], "--title=sdbx · test");
        assert_eq!(gt[2], "--");
    }

    #[test]
    fn builds_alacritty_and_xterm_invocations() {
        let inner = vec!["podman".into(), "exec".into(), "-it".into(), "cid".into(), "bash".into()];
        let ala = build_terminal_invocation("alacritty", "sdbx · test", &inner);
        assert_eq!(ala[3], "-e");

        let xt = build_terminal_invocation("xterm", "sdbx · test", &inner);
        assert_eq!(xt[1], "-T");
        assert_eq!(xt[3], "-e");
    }
}
