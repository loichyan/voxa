use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use voxa_core::config::{
    contacts_path_for_config, load_contacts, save_config_atomic, save_contacts_atomic,
};
use voxa_core::store::SessionStore;
use voxa_core::{
    Config, ConfigLoadOutcome, ContactEntry, FrameSlot, SipBackend, SipCommand, SipError, SipEvent,
    UiIntent, UiViewUpdate,
};

const ENGINE_POLL_TIMEOUT: Duration = Duration::from_millis(20);

pub struct Coordinator {
    config_path: PathBuf,
    outcome: ConfigLoadOutcome,
    local_video: Arc<FrameSlot>,
    remote_video: Arc<FrameSlot>,
}

impl Coordinator {
    pub fn new(
        config_path: PathBuf,
        outcome: ConfigLoadOutcome,
        local_video: Arc<FrameSlot>,
        remote_video: Arc<FrameSlot>,
    ) -> Self {
        Self {
            config_path,
            outcome,
            local_video,
            remote_video,
        }
    }

    pub fn run<F>(
        self,
        intent_rx: Receiver<UiIntent>,
        view_tx: Sender<UiViewUpdate>,
        engine_factory: F,
    ) where
        F: Fn(Config, Arc<FrameSlot>, Arc<FrameSlot>) -> Result<Box<dyn SipBackend>, SipError>
            + Send
            + 'static,
    {
        let contacts_path = contacts_path_for_config(&self.config_path);
        let mut runtime = RuntimeState {
            config_path: self.config_path,
            contacts_path,
            local_video: self.local_video,
            remote_video: self.remote_video,
            engine: None,
            store: None,
            last_saved_contacts: Vec::new(),
            onboarded: false,
        };

        match self.outcome {
            ConfigLoadOutcome::NeedsOnboarding { .. } => {
                send_view(
                    &view_tx,
                    UiViewUpdate::ShowOnboarding {
                        initial: voxa_core::config::onboarding_default_config(),
                        error: None,
                    },
                );
            }
            ConfigLoadOutcome::Loaded(config) => {
                match replace_engine(
                    &mut runtime.engine,
                    config.clone(),
                    runtime.local_video.clone(),
                    runtime.remote_video.clone(),
                    &engine_factory,
                ) {
                    Ok(engine) => {
                        let local_uri = engine.local_uri().to_string();
                        let initial_contacts = load_initial_contacts(&runtime.contacts_path);
                        let store = SessionStore::with_contacts(config, local_uri, initial_contacts);
                        let snapshot = store.snapshot();
                        runtime.last_saved_contacts = store.contacts();
                        runtime.engine = Some(engine);
                        runtime.store = Some(store);
                        runtime.onboarded = true;
                        send_view(&view_tx, UiViewUpdate::SyncSession(snapshot));
                    }
                    Err(err) => {
                        tracing::warn!(%err, "failed to start SIP engine");
                        send_view(
                            &view_tx,
                            UiViewUpdate::ShowOnboarding {
                                initial: config,
                                error: Some(err.to_string()),
                            },
                        );
                    }
                }
            }
        }

        loop {
            if runtime.drain_intents(&intent_rx, &view_tx, &engine_factory) {
                break;
            }

            if let Some(engine) = runtime.engine.as_ref() {
                if let Some(event) = engine.recv_event_timeout(ENGINE_POLL_TIMEOUT) {
                    runtime.handle_sip_event(event, &view_tx);
                }
            } else {
                match intent_rx.recv_timeout(ENGINE_POLL_TIMEOUT) {
                    Ok(UiIntent::Quit) => break,
                    Ok(intent) => runtime.handle_ui_intent(intent, &view_tx, &engine_factory),
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
        }

        shutdown_engine(&mut runtime.engine, &view_tx);
    }
}

struct RuntimeState {
    config_path: PathBuf,
    contacts_path: PathBuf,
    local_video: Arc<FrameSlot>,
    remote_video: Arc<FrameSlot>,
    engine: Option<Box<dyn SipBackend>>,
    store: Option<SessionStore>,
    last_saved_contacts: Vec<ContactEntry>,
    onboarded: bool,
}

impl RuntimeState {
    fn drain_intents<F>(
        &mut self,
        intent_rx: &Receiver<UiIntent>,
        view_tx: &Sender<UiViewUpdate>,
        engine_factory: &F,
    ) -> bool
    where
        F: Fn(Config, Arc<FrameSlot>, Arc<FrameSlot>) -> Result<Box<dyn SipBackend>, SipError>,
    {
        loop {
            match intent_rx.try_recv() {
                Ok(UiIntent::Quit) => return true,
                Ok(intent) => self.handle_ui_intent(intent, view_tx, engine_factory),
                Err(TryRecvError::Empty) => return false,
                Err(TryRecvError::Disconnected) => return true,
            }
        }
    }

    fn handle_ui_intent<F>(
        &mut self,
        intent: UiIntent,
        view_tx: &Sender<UiViewUpdate>,
        engine_factory: &F,
    ) where
        F: Fn(Config, Arc<FrameSlot>, Arc<FrameSlot>) -> Result<Box<dyn SipBackend>, SipError>,
    {
        match intent {
            UiIntent::SubmitConfig(config) => self.submit_config(config, view_tx, engine_factory),
            UiIntent::Quit => {}
            intent => self.handle_domain_intent(intent, view_tx),
        }
    }

    fn submit_config<F>(
        &mut self,
        config: Config,
        view_tx: &Sender<UiViewUpdate>,
        engine_factory: &F,
    ) where
        F: Fn(Config, Arc<FrameSlot>, Arc<FrameSlot>) -> Result<Box<dyn SipBackend>, SipError>,
    {
        if let Err(err) = save_config_atomic(&self.config_path, &config) {
            tracing::warn!(%err, "failed to save configuration");
            self.report_config_error(config, err.to_string(), view_tx);
            return;
        }

        match replace_engine(
            &mut self.engine,
            config.clone(),
            self.local_video.clone(),
            self.remote_video.clone(),
            engine_factory,
        ) {
            Ok(engine) => {
                let local_uri = engine.local_uri().to_string();
                let snapshot = match self.store.as_mut() {
                    Some(store) => {
                        store.set_config_and_local_uri(config, local_uri);
                        store.snapshot()
                    }
                    None => {
                        let initial_contacts = load_initial_contacts(&self.contacts_path);
                        let store = SessionStore::with_contacts(config, local_uri, initial_contacts);
                        let snapshot = store.snapshot();
                        self.last_saved_contacts = store.contacts();
                        self.store = Some(store);
                        snapshot
                    }
                };
                self.engine = Some(engine);
                self.onboarded = true;
                send_view(view_tx, UiViewUpdate::SyncSession(snapshot));
            }
            Err(err) => {
                tracing::warn!(%err, "failed to start SIP engine after configuration change");
                self.onboarded = false;
                self.local_video.clear();
                self.remote_video.clear();
                if let Some(store) = self.store.as_mut() {
                    store.set_config_and_local_uri(config.clone(), String::new());
                }
                send_view(
                    view_tx,
                    UiViewUpdate::ShowOnboarding {
                        initial: config,
                        error: Some(err.to_string()),
                    },
                );
            }
        }
    }

    fn handle_domain_intent(&mut self, intent: UiIntent, view_tx: &Sender<UiViewUpdate>) {
        let Some(store) = self.store.as_mut() else {
            return;
        };
        let now = now_epoch_sec();
        let Some(engine) = self.engine.as_ref() else {
            store.apply_sip_event(
                SipEvent::EngineError("SIP engine is not running".to_string()),
                now,
            );
            send_view(view_tx, UiViewUpdate::SyncSession(store.snapshot()));
            return;
        };
        let commands = store.apply_ui_intent(intent, now);
        for command in commands {
            if let Err(err) = engine.send(command) {
                tracing::warn!(%err, "failed to send SIP command");
                store.apply_sip_event(SipEvent::EngineError(err.to_string()), now);
            }
        }

        let snapshot = store.snapshot();
        self.persist_contacts_if_changed();
        send_view(view_tx, UiViewUpdate::SyncSession(snapshot));
    }

    fn handle_sip_event(&mut self, event: SipEvent, view_tx: &Sender<UiViewUpdate>) {
        let Some(store) = self.store.as_mut() else {
            return;
        };
        store.apply_sip_event(event, now_epoch_sec());
        let snapshot = store.snapshot();
        self.persist_contacts_if_changed();
        send_view(view_tx, UiViewUpdate::SyncSession(snapshot));
    }

    fn persist_contacts_if_changed(&mut self) {
        let Some(store) = self.store.as_ref() else {
            return;
        };
        let current = store.contacts();
        if current == self.last_saved_contacts {
            return;
        }
        match save_contacts_atomic(&self.contacts_path, &current) {
            Ok(()) => self.last_saved_contacts = current,
            Err(err) => tracing::warn!(%err, path = %self.contacts_path.display(), "failed to save contacts"),
        }
    }

    fn report_config_error(&self, config: Config, error: String, view_tx: &Sender<UiViewUpdate>) {
        let update = if self.onboarded {
            UiViewUpdate::ShowSettingsError(error)
        } else {
            UiViewUpdate::ShowOnboarding {
                initial: config,
                error: Some(error),
            }
        };
        send_view(view_tx, update);
    }
}

fn load_initial_contacts(path: &std::path::Path) -> Vec<ContactEntry> {
    match load_contacts(path) {
        Ok(contacts) => contacts,
        Err(err) => {
            tracing::warn!(%err, path = %path.display(), "failed to load contacts; starting with empty list");
            Vec::new()
        }
    }
}

fn replace_engine<F>(
    engine: &mut Option<Box<dyn SipBackend>>,
    config: Config,
    local_video: Arc<FrameSlot>,
    remote_video: Arc<FrameSlot>,
    engine_factory: &F,
) -> Result<Box<dyn SipBackend>, SipError>
where
    F: Fn(Config, Arc<FrameSlot>, Arc<FrameSlot>) -> Result<Box<dyn SipBackend>, SipError>,
{
    // pjsua keeps process-global state: the old engine (and its SipActor) must
    // be fully dropped before initializing its replacement.
    drop(engine.take());
    engine_factory(config, local_video, remote_video)
}

fn shutdown_engine(engine: &mut Option<Box<dyn SipBackend>>, view_tx: &Sender<UiViewUpdate>) {
    send_view(view_tx, UiViewUpdate::Shutdown);
    if let Some(engine) = engine.take() {
        let _ = engine.send(SipCommand::Shutdown);
        drop(engine);
    }
}

fn send_view(view_tx: &Sender<UiViewUpdate>, update: UiViewUpdate) {
    let _ = view_tx.send(update);
}

fn now_epoch_sec() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use crossbeam_channel::unbounded;

    use super::*;

    struct FakeEngine {
        label: &'static str,
        commands: Arc<Mutex<Vec<SipCommand>>>,
        events: Arc<Mutex<Vec<String>>>,
        local_video: Arc<FrameSlot>,
        remote_video: Arc<FrameSlot>,
    }

    impl FakeEngine {
        fn new(
            label: &'static str,
            commands: Arc<Mutex<Vec<SipCommand>>>,
            events: Arc<Mutex<Vec<String>>>,
            local_video: Arc<FrameSlot>,
            remote_video: Arc<FrameSlot>,
        ) -> Self {
            Self {
                label,
                commands,
                events,
                local_video,
                remote_video,
            }
        }
    }

    impl SipBackend for FakeEngine {
        fn local_uri(&self) -> &str {
            "sip:fake@127.0.0.1"
        }

        fn send(&self, cmd: SipCommand) -> Result<(), SipError> {
            self.commands.lock().unwrap().push(cmd);
            Ok(())
        }

        fn recv_event_timeout(&self, _timeout: Duration) -> Option<SipEvent> {
            None
        }

        fn local_video(&self) -> Arc<FrameSlot> {
            self.local_video.clone()
        }

        fn remote_video(&self) -> Arc<FrameSlot> {
            self.remote_video.clone()
        }
    }

    impl Drop for FakeEngine {
        fn drop(&mut self) {
            self.events
                .lock()
                .unwrap()
                .push(format!("drop:{}", self.label));
        }
    }

    fn fake_engine(
        label: &'static str,
        commands: Arc<Mutex<Vec<SipCommand>>>,
        events: Arc<Mutex<Vec<String>>>,
        local_video: Arc<FrameSlot>,
        remote_video: Arc<FrameSlot>,
    ) -> Box<dyn SipBackend> {
        Box::new(FakeEngine::new(
            label,
            commands,
            events,
            local_video,
            remote_video,
        ))
    }

    #[test]
    fn replace_engine_drops_old_before_starting_new() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let local_video = FrameSlot::new();
        let remote_video = FrameSlot::new();
        let mut engine = Some(fake_engine(
            "old",
            Arc::new(Mutex::new(Vec::new())),
            events.clone(),
            local_video.clone(),
            remote_video.clone(),
        ));

        let factory_events = events.clone();
        let factory = move |_config: Config,
                            local_video: Arc<FrameSlot>,
                            remote_video: Arc<FrameSlot>|
              -> Result<Box<dyn SipBackend>, SipError> {
            factory_events.lock().unwrap().push("start:new".to_string());
            Ok(fake_engine(
                "new",
                Arc::new(Mutex::new(Vec::new())),
                factory_events.clone(),
                local_video,
                remote_video,
            ))
        };

        let new_engine = replace_engine(
            &mut engine,
            Config::default(),
            local_video,
            remote_video,
            &factory,
        )
        .unwrap();

        assert!(engine.is_none());
        assert_eq!(
            *events.lock().unwrap(),
            vec!["drop:old".to_string(), "start:new".to_string()]
        );
        drop(new_engine);
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "drop:old".to_string(),
                "start:new".to_string(),
                "drop:new".to_string()
            ]
        );
    }

    #[test]
    fn replace_engine_drops_old_when_new_engine_fails() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let local_video = FrameSlot::new();
        let remote_video = FrameSlot::new();
        let mut engine = Some(fake_engine(
            "old",
            Arc::new(Mutex::new(Vec::new())),
            events.clone(),
            local_video.clone(),
            remote_video.clone(),
        ));

        let factory_events = events.clone();
        let factory = move |_config: Config,
                            _local_video: Arc<FrameSlot>,
                            _remote_video: Arc<FrameSlot>|
              -> Result<Box<dyn SipBackend>, SipError> {
            factory_events
                .lock()
                .unwrap()
                .push("start:fail".to_string());
            Err(SipError::InitFailed("boom".to_string()))
        };

        let result = replace_engine(
            &mut engine,
            Config::default(),
            local_video,
            remote_video,
            &factory,
        );

        assert!(result.is_err());
        assert!(engine.is_none());
        assert_eq!(
            *events.lock().unwrap(),
            vec!["drop:old".to_string(), "start:fail".to_string()]
        );
    }

    #[test]
    fn shutdown_sends_command_and_drops_engine() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let mut engine = Some(fake_engine(
            "active",
            commands.clone(),
            events.clone(),
            FrameSlot::new(),
            FrameSlot::new(),
        ));
        let (view_tx, view_rx) = unbounded();

        shutdown_engine(&mut engine, &view_tx);

        assert!(engine.is_none());
        assert_eq!(view_rx.try_recv().unwrap(), UiViewUpdate::Shutdown);
        assert_eq!(*commands.lock().unwrap(), vec![SipCommand::Shutdown]);
        assert_eq!(*events.lock().unwrap(), vec!["drop:active".to_string()]);
    }

    #[test]
    fn coordinator_reports_engine_start_failure_as_onboarding_error() {
        let (intent_tx, intent_rx) = unbounded();
        let (view_tx, view_rx) = unbounded();
        let config = Config {
            bind_port: 5077,
            ..Config::default()
        };
        let coordinator = Coordinator::new(
            PathBuf::from("/tmp/unused-voxa-config.toml"),
            ConfigLoadOutcome::Loaded(config.clone()),
            FrameSlot::new(),
            FrameSlot::new(),
        );
        intent_tx.send(UiIntent::Quit).unwrap();

        let expected_config = config.clone();
        let factory = move |received: Config,
                            _local_video: Arc<FrameSlot>,
                            _remote_video: Arc<FrameSlot>|
              -> Result<Box<dyn SipBackend>, SipError> {
            assert_eq!(received, expected_config);
            Err(SipError::TransportBindFailed {
                port: 5077,
                detail: "in use".to_string(),
            })
        };

        coordinator.run(intent_rx, view_tx, factory);

        match view_rx.try_recv().unwrap() {
            UiViewUpdate::ShowOnboarding { initial, error } => {
                assert_eq!(initial, config);
                assert_eq!(
                    error.as_deref(),
                    Some("failed to bind SIP transport on port 5077: in use")
                );
            }
            other => panic!("unexpected update: {other:?}"),
        }
        assert_eq!(view_rx.try_recv().unwrap(), UiViewUpdate::Shutdown);
        assert!(view_rx.try_recv().is_err());
    }

    #[test]
    fn coordinator_shows_onboarding_and_shuts_down_when_intents_disconnect() {
        let (intent_tx, intent_rx) = unbounded();
        drop(intent_tx);
        let (view_tx, view_rx) = unbounded();
        let coordinator = Coordinator::new(
            PathBuf::from("/tmp/unused-voxa-config.toml"),
            ConfigLoadOutcome::NeedsOnboarding {
                target_path: PathBuf::from("/tmp/unused-voxa-config.toml"),
            },
            FrameSlot::new(),
            FrameSlot::new(),
        );

        coordinator.run(
            intent_rx,
            view_tx,
            |_, _, _| -> Result<Box<dyn SipBackend>, SipError> {
                panic!("engine factory must not run during onboarding")
            },
        );

        assert_eq!(
            view_rx.try_recv().unwrap(),
            UiViewUpdate::ShowOnboarding {
                initial: voxa_core::config::onboarding_default_config(),
                error: None,
            }
        );
        assert_eq!(view_rx.try_recv().unwrap(), UiViewUpdate::Shutdown);
        assert!(view_rx.try_recv().is_err());
    }

    struct TempConfigPath(PathBuf);

    impl TempConfigPath {
        fn new(name: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let seq = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Self(std::env::temp_dir().join(format!(
                "voxa-app-test-{}-{seq}-{name}.toml",
                std::process::id()
            )))
        }
    }

    impl Drop for TempConfigPath {
        fn drop(&mut self) {
            let _ = std::fs::remove_file(&self.0);
            let _ = std::fs::remove_file(contacts_path_for_config(&self.0));
        }
    }

    #[test]
    fn submit_config_validation_error_preserves_running_engine() {
        let temp = TempConfigPath::new("validation");
        let events = Arc::new(Mutex::new(Vec::new()));
        let commands = Arc::new(Mutex::new(Vec::new()));
        let (intent_tx, intent_rx) = unbounded();
        let (view_tx, view_rx) = unbounded();

        let valid = Config {
            bind_port: 5081,
            ..Config::default()
        };
        let invalid = Config {
            bind_port: 0,
            ..Config::default()
        };
        intent_tx.send(UiIntent::SubmitConfig(invalid)).unwrap();
        intent_tx
            .send(UiIntent::Dial {
                target: "sip:127.0.0.1:5099".to_string(),
                with_video: false,
            })
            .unwrap();
        intent_tx.send(UiIntent::Quit).unwrap();

        let coordinator = Coordinator::new(
            temp.0.clone(),
            ConfigLoadOutcome::Loaded(valid),
            FrameSlot::new(),
            FrameSlot::new(),
        );
        let events_factory = events.clone();
        let commands_factory = commands.clone();
        coordinator.run(intent_rx, view_tx, move |_, local, remote| {
            events_factory.lock().unwrap().push("start:old".to_string());
            Ok(fake_engine(
                "old",
                commands_factory.clone(),
                events_factory.clone(),
                local,
                remote,
            ))
        });

        let updates: Vec<_> = view_rx.try_iter().collect();
        assert!(matches!(updates[0], UiViewUpdate::SyncSession(_)));
        assert!(matches!(updates[1], UiViewUpdate::ShowSettingsError(_)));
        assert!(matches!(updates.last(), Some(UiViewUpdate::Shutdown)));
        assert_eq!(
            *events.lock().unwrap(),
            vec!["start:old".to_string(), "drop:old".to_string()]
        );
        assert!(commands.lock().unwrap().iter().any(|cmd| matches!(
            cmd,
            SipCommand::Dial { target_uri, with_video: false }
                if target_uri == "sip:127.0.0.1:5099"
        )));
    }

    #[test]
    fn submit_config_engine_bind_failure_switches_to_onboarding_until_recovered() {
        let temp = TempConfigPath::new("bind-fail");
        let (intent_tx, intent_rx) = unbounded();
        let (view_tx, view_rx) = unbounded();

        let initial = Config {
            bind_port: 5082,
            ..Config::default()
        };
        let conflicting = Config {
            bind_port: 5083,
            ..Config::default()
        };
        let recovered = Config {
            bind_port: 5084,
            ..Config::default()
        };
        intent_tx
            .send(UiIntent::SubmitConfig(conflicting.clone()))
            .unwrap();
        intent_tx
            .send(UiIntent::SubmitConfig(recovered.clone()))
            .unwrap();
        intent_tx.send(UiIntent::Quit).unwrap();

        let coordinator = Coordinator::new(
            temp.0.clone(),
            ConfigLoadOutcome::Loaded(initial),
            FrameSlot::new(),
            FrameSlot::new(),
        );
        coordinator.run(intent_rx, view_tx, move |cfg, local, remote| {
            if cfg.bind_port == 5083 {
                return Err(SipError::TransportBindFailed {
                    port: 5083,
                    detail: "in use".to_string(),
                });
            }
            let label = if cfg.bind_port == 5082 {
                "initial"
            } else {
                "recovered"
            };
            Ok(fake_engine(
                label,
                Arc::new(Mutex::new(Vec::new())),
                Arc::new(Mutex::new(Vec::new())),
                local,
                remote,
            ))
        });

        let updates: Vec<_> = view_rx.try_iter().collect();
        assert!(matches!(updates[0], UiViewUpdate::SyncSession(_)));
        assert!(matches!(
            &updates[1],
            UiViewUpdate::ShowOnboarding { initial, error: Some(_) } if *initial == conflicting
        ));
        assert!(matches!(
            &updates[2],
            UiViewUpdate::SyncSession(snapshot) if snapshot.config == recovered
        ));
        assert_eq!(updates[3], UiViewUpdate::Shutdown);
    }

    #[test]
    fn coordinator_persists_reloads_and_removes_contacts() {
        let temp = TempConfigPath::new("contacts");
        let contacts_path = contacts_path_for_config(&temp.0);
        let cfg = Config {
            bind_port: 5085,
            account: voxa_core::AccountConfig::registrar("pbx.example.com", "1001", "pw"),
            ..Config::default()
        };

        let (intent_tx, intent_rx) = unbounded();
        let (view_tx, view_rx) = unbounded();
        intent_tx
            .send(UiIntent::AddPeer {
                target: "1002".to_string(),
                name: Some("Bob".to_string()),
            })
            .unwrap();
        intent_tx.send(UiIntent::Quit).unwrap();
        let coordinator = Coordinator::new(
            temp.0.clone(),
            ConfigLoadOutcome::Loaded(cfg.clone()),
            FrameSlot::new(),
            FrameSlot::new(),
        );
        coordinator.run(intent_rx, view_tx, |_, local, remote| {
            Ok(fake_engine(
                "run1",
                Arc::new(Mutex::new(Vec::new())),
                Arc::new(Mutex::new(Vec::new())),
                local,
                remote,
            ))
        });
        let _ = view_rx.try_iter().count();
        assert_eq!(
            load_contacts(&contacts_path).unwrap(),
            vec![ContactEntry {
                uri: "sip:1002@pbx.example.com:5060".to_string(),
                name: Some("Bob".to_string()),
            }]
        );

        let (intent_tx, intent_rx) = unbounded();
        let (view_tx, view_rx) = unbounded();
        intent_tx
            .send(UiIntent::RemovePeer(
                "sip:1002@pbx.example.com:5060".to_string(),
            ))
            .unwrap();
        intent_tx.send(UiIntent::Quit).unwrap();
        let coordinator = Coordinator::new(
            temp.0.clone(),
            ConfigLoadOutcome::Loaded(cfg),
            FrameSlot::new(),
            FrameSlot::new(),
        );
        coordinator.run(intent_rx, view_tx, |_, local, remote| {
            Ok(fake_engine(
                "run2",
                Arc::new(Mutex::new(Vec::new())),
                Arc::new(Mutex::new(Vec::new())),
                local,
                remote,
            ))
        });
        let updates: Vec<_> = view_rx.try_iter().collect();
        assert!(matches!(
            &updates[0],
            UiViewUpdate::SyncSession(snapshot)
                if snapshot.peers == vec!["sip:1002@pbx.example.com:5060"]
                    && snapshot.peer_names.get("sip:1002@pbx.example.com:5060").map(String::as_str) == Some("Bob")
        ));
        assert!(load_contacts(&contacts_path).unwrap().is_empty());
    }
}
