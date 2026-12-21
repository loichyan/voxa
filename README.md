# Voxa

Linux-first 1v1 SIP audio/video and Markdown IM desktop softphone (`GPL-3.0-or-later`).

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

Voxa writes `config.toml` atomically with mode `0600`.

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
