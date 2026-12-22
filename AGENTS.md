# Voxa Agent Instructions

Voxa is a Linux-first 1v1 SIP audio/video and Markdown IM desktop softphone (`Slint 1.19.1` + Rust + `PJSIP 2.18`, `GPL-3.0-or-later`).

## Build & Test Commands

Run every `cargo` command inside `nix develop -c ...` (distro and Nixpkgs `pjproject` packages disable video).

- Workspace check: `nix develop -c cargo check --workspace --all-targets`
- Workspace tests (single-threaded because `voxa-sip` uses the process-global `pjsua` singleton): `nix develop -c cargo test --workspace -- --test-threads=1`
- UI examples: `nix develop -c cargo build -p voxa-ui --examples`
- Portable Linux x86_64 bundle (`glibc >= 2.35`, outputs to `dist/`): `./scripts/build-portable.sh` (forwards extra `podman`/`docker` build flags such as `--network=host`)

## Reference Pointers

- Crate topology, threading rules, and `pjsua` / video invariants: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- User setup, dual-instance demo, Asterisk PBX compose, and `config.toml` schema: [README.md](README.md)
- Headless Slint UI layout audit, interaction testing, and screenshot review (requires `SLINT_EMIT_DEBUG_INFO=1` and `--features mcp`): [.agents/skills/slint-ui-verify/SKILL.md](.agents/skills/slint-ui-verify/SKILL.md)
