# Voxa Agent Instructions

Voxa is a 1v1 SIP audio/video and Markdown IM desktop softphone (`Slint 1.19.1` + Rust + `PJSIP 2.18`, `GPL-3.0-or-later`).

## Build & Test Commands

If `IN_NIX_SHELL` is unset, prefix `cargo` with `nix develop -c` (the flake provides video-enabled `pjproject`).

- Workspace check: `cargo check --workspace --all-targets`
- Workspace tests (single-threaded because `voxa-sip` uses the process-global `pjsua` singleton): `cargo test --workspace -- --test-threads=1`
- UI examples: `cargo build -p voxa-ui --examples`
- Portable Linux x86_64 bundle (`glibc >= 2.35`, outputs to `dist/`): `./scripts/build-portable.sh` (forwards extra `podman`/`docker` build flags such as `--network=host`)

## Reference Pointers

- Crate topology, threading rules, and `pjsua` / video invariants: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- User setup, dual-instance demo, Asterisk PBX compose, and `config.toml` schema: [README.md](README.md)
- Headless Slint UI layout audit, interaction testing, and screenshot review (requires `SLINT_EMIT_DEBUG_INFO=1` and `--features mcp`): [.agents/skills/slint-ui-verify/SKILL.md](.agents/skills/slint-ui-verify/SKILL.md)
