# Voxa

1v1 SIP audio/video and Markdown IM desktop softphone (`GPL-3.0-or-later`).

## Prerequisites and build

Use the Nix development shell, which builds PJSIP 2.18 with video support:

```bash
nix develop -c cargo run -p voxa-app
```

For a reusable Fedora build environment, build and run `deploy/Containerfile`:

```bash
podman build -f deploy/Containerfile -t voxa-dev .
podman run --rm -it --network host -v "$PWD":/workspace voxa-dev
```

To build a portable Linux `x86_64` bundle (`glibc >= 2.35`, output under `dist/`):

```bash
./scripts/build-portable.sh
```

Cross-platform bundles for Linux `x86_64`, macOS `arm64`, and Windows `x86_64` are built by [.github/workflows/release.yml](.github/workflows/release.yml) on `v*` tags (creates or updates a GitHub Release) or manual `workflow_dispatch`. macOS builds are ad-hoc signed; run `xattr -cr Voxa.app` once if Gatekeeper blocks the downloaded app.

CLI flags are documented by `voxa --help`; `--config PATH` overrides the default `config.toml` path. An unreadable or malformed config prints an error to stderr and exits with status `2`.

## Local dual-instance demo

Run two direct-mode instances (`alice` on port 5061 and `bob` on port 5062):

```bash
./scripts/run-pair.sh
```

Run the same pair against the bundled Asterisk PBX as extensions `1001`/`1002`:

```bash
podman compose -f deploy/compose.yaml up -d
./scripts/run-pair.sh --pbx
podman compose -f deploy/compose.yaml down
```

The PBX defines extensions `1001`, `1002`, and `1003` with passwords `voxa1001`, `voxa1002`, and `voxa1003`.

## Configuration

Voxa writes `config.toml` atomically (mode `0600` on Unix). Default paths:

- Linux: `$XDG_CONFIG_HOME/voxa/config.toml` (fallback: `$HOME/.config/voxa/config.toml`)
- macOS: `$XDG_CONFIG_HOME/voxa/config.toml` (fallback: `$HOME/Library/Application Support/voxa/config.toml`)
- Windows: `%APPDATA%\voxa\config.toml` (fallback: `%USERPROFILE%\.config\voxa\config.toml`)

Direct mode:

```toml
display_name = "alice"
bind_port = 5061

[account]
mode = "direct"

[media]
null_audio = true
colorbar_video = true
video_enabled = true

[nat]
ice_enabled = false
# stun_server = "stun.example.org:3478"
```

Registrar mode:

```toml
display_name = "alice"
bind_port = 5061

[account]
mode = "registrar"
domain = "127.0.0.1:5060"
username = "1001"
password = "voxa1001"

[media]
null_audio = true
colorbar_video = true
video_enabled = true

[nat]
ice_enabled = false
```

Internal architecture and invariants: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).
