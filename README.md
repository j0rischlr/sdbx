<img width="1040" height="700" alt="image" src="https://github.com/user-attachments/assets/c3ad020d-eb07-4d3c-9fc5-ab2c703fd0d5" />


# sdbx

Application desktop Linux écrite en **Rust** et **Slint** permettant de créer et gérer à la volée des sandboxes isolées pour tester des applications, exécuter des scripts ou cloner des dépôts Git sans compromettre la machine hôte.

## Fonctionnalités

- **Lancement rapide multi-distributions** : démarre en un clic une sandbox parmi 5 distributions Linux (**Ubuntu 24.04**, **Debian 12**, **Fedora**, **Arch Linux**, **Alpine**) préconfigurées (`git`, `curl`, `wget`, `python3`, `sudo`, `foot`, toolchain C/C++) et ouvre automatiquement votre terminal système attaché à l'environnement isolé.
- **Paramétrage rapide** :
  - **Sélecteur de distribution Linux** : choix de l'image de base avec indicateur de cache local.
  - **Réseau** : accès Internet via `pasta` (`ON`) ou isolation réseau stricte `--network=none` (`OFF`).
  - **Affichage** : mode **CLI (Terminal)** ou **Bureau Wayland imbriqué** (`weston` dans une fenêtre dédiée, `1280×800` ou `1600×900`, accélération `/dev/dri` optionnelle).
  - **Cycle de vie** : **Éphémère** par défaut (nettoyage automatique à l'arrêt et à la fermeture de l'application) ou **Persistante** (conservée et redémarrable).
  - **Dossier d'échange optionnel** : partage d'un unique répertoire hôte monté dans `/exchange` en lecture/écriture ou lecture seule.
  - **Ressources** : limites configurables de RAM (`1` à `8 Go`), CPU (`1` à `4`) et PIDs (`512`).
  - **Bootstrap Git** : clonage automatique d'un dépôt au démarrage.
- **Tableau de bord temps réel** : statut des sandboxes, métriques CPU / RAM / PIDs, exécution de commandes rapides et journal de sortie en direct.
- **Interface épurée & animée** : thème **Clair / Sombre** (*Clean Frost* / *Obsidian Slate*) persisté dans `$XDG_CONFIG_HOME/sdbx/prefs.json`.

## Isolation & Sécurité

- **Podman rootless** : exécution sans privilèges root (`--userns=keep-id`, `--init`, `--pids-limit=512`), abstrait derrière le trait `SandboxBackend` (`src/backend/mod.rs`).
- **Bureau Wayland imbriqué sécurisé** (`src/wayland.rs`) :
  - Le socket Wayland principal de l'hôte (`WAYLAND_DISPLAY`) n'est **jamais** monté dans la sandbox.
  - `sdbx` démarre une instance `weston` dédiée avec un socket isolé (`--socket=sdbx-<id>`) et ne monte que ce fichier socket dans le conteneur.
  - Un fichier `weston.ini` généré par sandbox remplace le lanceur par défaut de Weston afin que le bouton terminal du panneau ouvre `foot` à l'intérieur du conteneur (`podman exec -d ... foot`) et jamais sur l'hôte.

## Prérequis système

### Dépendances runtime (Arch Linux / EndeavourOS)

```bash
sudo pacman -S podman weston
```

Pour **Podman rootless**, vérifiez la présence des plages `subuid`/`subgid` pour votre utilisateur :

```bash
grep "^$USER:" /etc/subuid /etc/subgid
# Si absent :
sudo usermod --add-subuids 100000-165535 --add-subgids 100000-165535 "$USER"
podman system migrate
```

### Dépendances de compilation (Slint)

`rustc` / `cargo`, `pkg-config`, `wayland`, `fontconfig`, `freetype2`, `libxkbcommon`.

## Utilisation

```bash
# Lancer en développement
cargo run

# Compiler en release
cargo build --release

# Vérifier avec Clippy et exécuter les tests unitaires
cargo clippy --all-targets -- -D warnings
cargo test
```

> Au premier lancement d'une distribution, `sdbx` construit automatiquement l'image locale correspondante (`localhost/sdbx-<distro>-dev:v1`) à partir de `assets/Containerfile.<distro>-dev` et affiche la progression en direct.

## Structure du projet

```text
sdbx/
├── assets/
│   ├── Containerfile.ubuntu-dev   # Image préconfigurée Ubuntu 24.04
│   ├── Containerfile.debian-dev   # Image préconfigurée Debian 12
│   ├── Containerfile.fedora-dev   # Image préconfigurée Fedora
│   ├── Containerfile.arch-dev     # Image préconfigurée Arch Linux
│   └── Containerfile.alpine-dev   # Image préconfigurée Alpine
├── src/
│   ├── backend/
│   │   ├── mod.rs                 # Trait SandboxBackend
│   │   └── podman.rs              # Implémentation Podman rootless
│   ├── config.rs                  # Préférences utilisateur (thème, derniers réglages)
│   ├── error.rs                   # Erreurs typées (SdbxError)
│   ├── main.rs                    # Point d'entrée & arrêt propre des éphémères
│   ├── manager.rs                 # Orchestration du cycle de vie et métriques
│   ├── model.rs                   # Modèles métier & validation
│   ├── preflight.rs               # Diagnostic système au démarrage
│   ├── terminal.rs                # Détection et lancement du terminal hôte
│   ├── ui_bridge.rs               # Pont thread-safe Tokio ↔ Slint
│   └── wayland.rs                 # Session Weston isolée
└── ui/
    ├── app.slint                  # Fenêtre principale, header & navigation
    ├── theme.slint                # Tokens de thème Clair / Sombre
    ├── types.slint                # Structures partagées Rust ↔ Slint
    ├── components/                # Composants animés réutilisables
    └── views/                     # Accueil, Paramétrage rapide, Tableau de bord
```
