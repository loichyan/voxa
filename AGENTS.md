# Voxa Agent Instructions

Voxa is a Linux-first 1v1 SIP audio/video and Markdown IM desktop softphone (`Slint 1.19.1` + Rust + `PJSIP 2.18`, `GPL-3.0-or-later`).

## Required Build & Test Runner

Run every `cargo` command inside `nix develop -c ...`. The host Fedora Silverblue environment lacks system C headers, and distro/Nixpkgs `pjproject` packages disable video.

- Workspace check: `nix develop -c cargo check --workspace --all-targets`
- Core gate: `nix develop -c cargo test -p voxa-core`
- SIP gate: `nix develop -c cargo test -p voxa-sip -- --test-threads=1`
- UI gate: `nix develop -c cargo test -p voxa-ui && nix develop -c cargo build -p voxa-ui --examples`
- App gate: `nix develop -c cargo test -p voxa-app && nix develop -c cargo check --workspace --all-targets`

## Worktree & Crate Ownership

| Branch / Worktree | Owned Paths |
| :--- | :--- |
| `core` (`../voxa-core`) | `crates/voxa-core/src/{config.rs,uri.rs,store.rs}`, `crates/voxa-core/tests/**` |
| `sip` (`../voxa-sip`) | `crates/voxa-sip/csrc/voxa_pjsip.c`, `crates/voxa-sip/src/**` (keep `lib.rs` public API), `crates/voxa-sip/examples/**`, `crates/voxa-sip/tests/**` |
| `ui` (`../voxa-ui`) | `crates/voxa-ui/ui/**`, `crates/voxa-ui/src/**` (keep `lib.rs` public API), `crates/voxa-ui/examples/**`, `crates/voxa-ui/tests/**` |
| `app` (`../voxa-app`) | `crates/voxa-app/**`, `deploy/**`, `scripts/**`, `README.md` |

## Frozen Contract Guardrails

Treat these files and signatures as read-only across all four worktrees:

- `Cargo.toml`, `Cargo.lock`, `flake.nix`, `flake.lock`, `.gitignore`, `AGENTS.md`, `docs/ARCHITECTURE.md`
- `crates/voxa-core/src/contracts.rs`, `crates/voxa-core/src/frame.rs`, `crates/voxa-core/src/lib.rs`
- `crates/voxa-sip/csrc/voxa_pjsip.h`, `crates/voxa-sip/build.rs`, and the public `PjsipEngine` signatures in `crates/voxa-sip/src/lib.rs`
- `crates/voxa-ui/build.rs`, and the public `UiChannels` / `run_ui` signatures in `crates/voxa-ui/src/lib.rs`

If implementation hits a genuine contract defect in a frozen file, stop and report the exact mismatch instead of editing frozen files.

## Reference Pointers

- Subsystem invariants, threading rules, and `pjsua` constraints: [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md)
- User setup, dual-instance demo, Asterisk compose, and `config.toml` schema: `README.md` (owned by `app`)
