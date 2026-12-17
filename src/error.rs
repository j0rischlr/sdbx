use thiserror::Error;

#[derive(Debug, Error)]
pub enum SdbxError {
    #[error("Moteur d'isolation indisponible : {0}")]
    BackendUnavailable(String),

    #[error("Session Wayland imbriquée indisponible : {0}")]
    WaylandUnavailable(String),

    #[error("Aucun émulateur de terminal système détecté sur l'hôte")]
    TerminalNotFound,

    #[error("Échec de construction de l'image (code {code}) : {details}")]
    ImageBuildFailed { code: i32, details: String },

    #[error("Échec d'exécution de `{command}` : {stderr}")]
    CommandFailed { command: String, stderr: String },

    #[error("Sandbox introuvable : {0}")]
    SandboxNotFound(String),

    #[error("Configuration invalide : {0}")]
    InvalidConfig(String),

    #[error("Erreur d'entrée/sortie : {0}")]
    Io(#[from] std::io::Error),
}
