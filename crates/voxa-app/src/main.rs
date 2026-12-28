#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod coordinator;
mod platform;

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;

use clap::Parser;
use coordinator::Coordinator;
use crossbeam_channel::unbounded;
use tracing_subscriber::EnvFilter;
use voxa_core::{
    Config, ConfigError, ConfigLoadOutcome, FrameSlot, SipBackend, SipError, UiIntent, UiViewUpdate,
};
use voxa_sip::PjsipEngine;
use voxa_ui::{UiChannels, run_ui};

#[derive(Debug, Parser)]
#[command(
    name = "voxa",
    version,
    about = "1v1 SIP audio/video and Markdown IM softphone"
)]
struct Cli {
    /// Path to config.toml
    #[arg(long, value_name = "PATH")]
    config: Option<PathBuf>,
}

fn main() {
    platform::attach_parent_console();

    let cli = Cli::parse();
    init_logging();
    platform::install_panic_hook();

    let (config_path, outcome) = match load_startup_config(cli.config.as_deref()) {
        Ok(loaded) => loaded,
        Err(err) => {
            let message = err.to_string();
            eprintln!("{message}");
            platform::notify_gui_fatal_error("Voxa configuration error", &message);
            std::process::exit(2);
        }
    };

    let local_video = FrameSlot::new();
    let remote_video = FrameSlot::new();

    let (intent_tx, intent_rx) = unbounded::<UiIntent>();
    let (view_tx, state_rx) = unbounded::<UiViewUpdate>();
    let shutdown_tx = intent_tx.clone();

    let coordinator = Coordinator::new(
        config_path,
        outcome,
        local_video.clone(),
        remote_video.clone(),
    );
    let engine_factory = |config: Config,
                          local_video: Arc<FrameSlot>,
                          remote_video: Arc<FrameSlot>|
     -> Result<Box<dyn SipBackend>, SipError> {
        Ok(Box::new(PjsipEngine::start_with_slots(
            config,
            local_video,
            remote_video,
        )?))
    };

    let coordinator_thread = thread::Builder::new()
        .name("voxa-coordinator".to_string())
        .spawn(move || coordinator.run(intent_rx, view_tx, engine_factory))
        .unwrap_or_else(|err| {
            let message = format!("failed to spawn coordinator thread: {err}");
            eprintln!("{message}");
            platform::notify_gui_fatal_error("Voxa failed to start", &message);
            std::process::exit(1);
        });

    let ui_result = run_ui(UiChannels {
        intent_tx,
        state_rx,
        local_video,
        remote_video,
    });
    if let Err(ref err) = ui_result {
        tracing::error!(error = %err, "UI exited with error");
        eprintln!("{err}");
    }

    let _ = shutdown_tx.send(UiIntent::Quit);
    let coordinator_panicked = coordinator_thread.join().is_err();
    if coordinator_panicked {
        tracing::error!("coordinator thread panicked");
        eprintln!("coordinator thread panicked");
    }

    if let Err(err) = ui_result {
        platform::notify_gui_fatal_error("Voxa failed to start", &err);
        std::process::exit(1);
    }
    if coordinator_panicked {
        platform::notify_gui_fatal_error(
            "Voxa encountered an internal error",
            "coordinator thread panicked",
        );
        std::process::exit(1);
    }
}

fn init_logging() {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,wgpu_hal=off,wgpu_core=warn"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

fn load_startup_config(
    cli_override: Option<&Path>,
) -> Result<(PathBuf, ConfigLoadOutcome), ConfigError> {
    let path = voxa_core::config::resolve_config_path(cli_override)?;
    let outcome = voxa_core::config::load_config(&path)?;
    Ok((path, outcome))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_parses_optional_config_path() {
        let cli = Cli::try_parse_from(["voxa"]).unwrap();
        assert_eq!(cli.config, None);

        let cli = Cli::try_parse_from(["voxa", "--config", "/path/to/a.toml"]).unwrap();
        assert_eq!(cli.config, Some(PathBuf::from("/path/to/a.toml")));
    }

    #[test]
    fn cli_rejects_unknown_arguments() {
        assert!(Cli::try_parse_from(["voxa", "--unknown"]).is_err());
    }
}
