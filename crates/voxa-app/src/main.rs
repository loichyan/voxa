fn main() {
    let _ = (
        clap::Command::new("voxa"),
        crossbeam_channel::unbounded::<()>,
        tracing::Level::INFO,
        tracing_subscriber::fmt,
        voxa_core::Config::default,
        voxa_sip::PjsipEngine::start,
        voxa_ui::run_ui,
    );
    todo!("WP-app: implement CLI and application coordinator")
}
