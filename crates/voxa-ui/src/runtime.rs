use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crossbeam_channel::{RecvTimeoutError, Sender, TryRecvError};
use slint::{ComponentHandle, Image, ModelRc, Rgb8Pixel, SharedPixelBuffer, VecModel, Weak};
use voxa_core::contracts::{
    AccountConfig, Config, MediaConfig, NatConfig, SessionSnapshot, UiIntent, UiViewUpdate,
};
use voxa_core::frame::FrameSlot;

use crate::viewmodel::{
    CallViewState, call_display, messages_for_selected_peer, parse_port, peer_label, peer_rows,
    registration_display,
};
use crate::{AppWindow, CallState, ConfigState, SessionState, UiChannels};

const STATE_POLL_INTERVAL: Duration = Duration::from_millis(50);

pub(crate) fn run(channels: UiChannels) -> Result<(), String> {
    let UiChannels {
        intent_tx,
        state_rx,
        local_video,
        remote_video,
    } = channels;

    let window =
        AppWindow::new().map_err(|error| format!("failed to create UI window: {error}"))?;
    let latest_config = Arc::new(Mutex::new(None::<Config>));
    let submitting_config = Arc::new(AtomicBool::new(false));

    wire_callbacks(&window, &intent_tx, &latest_config, &submitting_config);
    wire_close_request(&window, &intent_tx);

    window
        .show()
        .map_err(|error| format!("failed to show UI window: {error}"))?;

    wire_video_slot(
        Arc::clone(&local_video),
        window.as_weak(),
        VideoTarget::Local,
    );
    wire_video_slot(
        Arc::clone(&remote_video),
        window.as_weak(),
        VideoTarget::Remote,
    );

    let (stop_tx, stop_rx) = crossbeam_channel::bounded::<()>(1);
    let listener = match spawn_state_listener(
        state_rx,
        window.as_weak(),
        Arc::clone(&latest_config),
        Arc::clone(&submitting_config),
        stop_rx,
    ) {
        Ok(listener) => listener,
        Err(error) => {
            local_video.clear_on_frame();
            remote_video.clear_on_frame();
            let _ = window.hide();
            return Err(format!("failed to start UI state listener: {error}"));
        }
    };

    let run_result =
        slint::run_event_loop().map_err(|error| format!("UI event loop failed: {error}"));

    let _ = stop_tx.send(());
    let _ = listener.join();
    let _ = window.hide();
    local_video.clear_on_frame();
    remote_video.clear_on_frame();

    run_result
}

fn spawn_state_listener(
    state_rx: crossbeam_channel::Receiver<UiViewUpdate>,
    window: Weak<AppWindow>,
    latest_config: Arc<Mutex<Option<Config>>>,
    submitting_config: Arc<AtomicBool>,
    stop_rx: crossbeam_channel::Receiver<()>,
) -> std::io::Result<thread::JoinHandle<()>> {
    thread::Builder::new()
        .name("voxa-ui-state".to_string())
        .spawn(move || {
            loop {
                match stop_rx.try_recv() {
                    Ok(()) | Err(TryRecvError::Disconnected) => break,
                    Err(TryRecvError::Empty) => {}
                }
                match state_rx.recv_timeout(STATE_POLL_INTERVAL) {
                    Ok(update) => {
                        if !handle_update(update, &window, &latest_config, &submitting_config) {
                            break;
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => {
                        close_window_in_event_loop(&window);
                        break;
                    }
                }
            }
        })
}

fn handle_update(
    update: UiViewUpdate,
    window: &Weak<AppWindow>,
    latest_config: &Arc<Mutex<Option<Config>>>,
    submitting_config: &Arc<AtomicBool>,
) -> bool {
    match update {
        UiViewUpdate::ShowOnboarding { initial, error } => {
            submitting_config.store(false, Ordering::Release);
            set_latest_config(latest_config, initial.clone());
            let _ = window.upgrade_in_event_loop(move |window| {
                let cfg_state = window.global::<ConfigState>();
                fill_form(&cfg_state, &initial);
                cfg_state.set_error_text(error.unwrap_or_default().into());
                cfg_state.set_show_onboarding(true);
                cfg_state.set_settings_open(false);
                cfg_state.set_settings_can_cancel(false);
            });
        }
        UiViewUpdate::SyncSession(snapshot) => {
            let close_settings = submitting_config.swap(false, Ordering::AcqRel);
            set_latest_config(latest_config, snapshot.config.clone());
            let _ = window.upgrade_in_event_loop(move |window| {
                let cfg_state = window.global::<ConfigState>();
                apply_session(&window, &snapshot);
                cfg_state.set_show_onboarding(false);
                if close_settings {
                    cfg_state.set_settings_open(false);
                    cfg_state.set_settings_can_cancel(false);
                }
                if !cfg_state.get_settings_open() {
                    fill_form(&cfg_state, &snapshot.config);
                    cfg_state.set_error_text("".into());
                }
            });
        }
        UiViewUpdate::ShowSettingsError(error) => {
            submitting_config.store(false, Ordering::Release);
            let _ = window.upgrade_in_event_loop(move |window| {
                let cfg_state = window.global::<ConfigState>();
                cfg_state.set_error_text(error.into());
                if !cfg_state.get_show_onboarding() {
                    cfg_state.set_settings_open(true);
                    cfg_state.set_settings_can_cancel(true);
                }
            });
        }
        UiViewUpdate::Shutdown => {
            close_window_in_event_loop(window);
            return false;
        }
    }
    true
}

fn close_window_in_event_loop(window: &Weak<AppWindow>) {
    let _ = window.upgrade_in_event_loop(|window| {
        let _ = window.hide();
        let _ = slint::quit_event_loop();
    });
}

fn set_latest_config(latest_config: &Arc<Mutex<Option<Config>>>, config: Config) {
    *latest_config
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(config);
}

fn current_config(latest_config: &Arc<Mutex<Option<Config>>>) -> Option<Config> {
    latest_config
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone()
}

fn wire_callbacks(
    window: &AppWindow,
    intent_tx: &Sender<UiIntent>,
    latest_config: &Arc<Mutex<Option<Config>>>,
    submitting_config: &Arc<AtomicBool>,
) {
    let cfg_state = window.global::<ConfigState>();
    let session = window.global::<SessionState>();
    let call_state = window.global::<CallState>();

    let weak = window.as_weak();
    let tx = intent_tx.clone();
    let latest = Arc::clone(latest_config);
    cfg_state.on_open_settings(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let cfg_state = window.global::<ConfigState>();
        if let Some(config) = current_config(&latest) {
            fill_form(&cfg_state, &config);
        }
        cfg_state.set_settings_open(true);
        cfg_state.set_settings_can_cancel(true);
        cfg_state.set_error_text("".into());
        let _ = tx.send(UiIntent::OpenSettings);
    });

    let weak = window.as_weak();
    let tx = intent_tx.clone();
    let latest = Arc::clone(latest_config);
    let submitting = Arc::clone(submitting_config);
    cfg_state.on_cancel_settings(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        submitting.store(false, Ordering::Release);
        let cfg_state = window.global::<ConfigState>();
        if let Some(config) = current_config(&latest) {
            fill_form(&cfg_state, &config);
        }
        cfg_state.set_settings_open(false);
        cfg_state.set_settings_can_cancel(false);
        cfg_state.set_error_text("".into());
        let _ = tx.send(UiIntent::CloseSettings);
    });

    let weak = window.as_weak();
    let tx = intent_tx.clone();
    let submitting = Arc::clone(submitting_config);
    cfg_state.on_submit(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let cfg_state = window.global::<ConfigState>();
        let bind_port = match parse_port(&cfg_state.get_bind_port()) {
            Ok(port) => port,
            Err(message) => {
                cfg_state.set_error_text(message.into());
                return;
            }
        };

        let account = if cfg_state.get_registrar() {
            AccountConfig::Registrar {
                domain: cfg_state.get_domain().trim().to_string(),
                username: cfg_state.get_username().trim().to_string(),
                password: cfg_state.get_password().to_string(),
            }
        } else {
            AccountConfig::Direct
        };
        let stun_server = {
            let trimmed = cfg_state.get_stun_server().trim().to_string();
            (!trimmed.is_empty()).then_some(trimmed)
        };
        let config = Config {
            display_name: cfg_state.get_display_name().trim().to_string(),
            bind_port,
            account,
            media: MediaConfig {
                null_audio: cfg_state.get_null_audio(),
                colorbar_video: cfg_state.get_colorbar_video(),
                video_enabled: cfg_state.get_video_enabled(),
            },
            nat: NatConfig {
                ice_enabled: cfg_state.get_ice_enabled(),
                stun_server,
            },
        };

        cfg_state.set_error_text("".into());
        submitting.store(true, Ordering::Release);
        let _ = tx.send(UiIntent::SubmitConfig(config));
    });

    let tx = intent_tx.clone();
    session.on_select_peer(move |uri| {
        if !uri.is_empty() {
            let _ = tx.send(UiIntent::SelectPeer(uri.to_string()));
        }
    });

    let weak = window.as_weak();
    let tx = intent_tx.clone();
    session.on_dial_audio(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let target = dial_target(&window.global::<SessionState>());
        if !target.is_empty() {
            let _ = tx.send(UiIntent::Dial {
                target,
                with_video: false,
            });
        }
    });

    let weak = window.as_weak();
    let tx = intent_tx.clone();
    session.on_dial_video(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let target = dial_target(&window.global::<SessionState>());
        if !target.is_empty() {
            let _ = tx.send(UiIntent::Dial {
                target,
                with_video: true,
            });
        }
    });

    let tx = intent_tx.clone();
    call_state.on_accept_audio(move || {
        let _ = tx.send(UiIntent::AcceptIncoming { with_video: false });
    });

    let tx = intent_tx.clone();
    call_state.on_accept_video(move || {
        let _ = tx.send(UiIntent::AcceptIncoming { with_video: true });
    });

    let tx = intent_tx.clone();
    call_state.on_hangup_or_reject(move || {
        let _ = tx.send(UiIntent::HangupOrReject);
    });

    let weak = window.as_weak();
    let tx = intent_tx.clone();
    call_state.on_toggle_mic(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let call_state = window.global::<CallState>();
        let muted = !call_state.get_mic_muted();
        call_state.set_mic_muted(muted);
        let _ = tx.send(UiIntent::SetMicMuted(muted));
    });

    let weak = window.as_weak();
    let tx = intent_tx.clone();
    call_state.on_toggle_camera(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let call_state = window.global::<CallState>();
        let enabled = !call_state.get_camera_enabled();
        call_state.set_camera_enabled(enabled);
        let _ = tx.send(UiIntent::SetCameraEnabled(enabled));
    });

    let weak = window.as_weak();
    let tx = intent_tx.clone();
    session.on_send_chat(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        let session = window.global::<SessionState>();
        let target = session.get_selected_peer().to_string();
        let markdown = session.get_chat_input().trim().to_string();
        if target.is_empty() || markdown.is_empty() {
            return;
        }
        let _ = tx.send(UiIntent::SendChat { target, markdown });
        session.set_chat_input("".into());
    });

    let tx = intent_tx.clone();
    session.on_dismiss_banner(move || {
        let _ = tx.send(UiIntent::DismissBanner);
    });
}

fn wire_close_request(window: &AppWindow, intent_tx: &Sender<UiIntent>) {
    let tx = intent_tx.clone();
    window.window().on_close_requested(move || {
        let _ = tx.send(UiIntent::Quit);
        slint::CloseRequestResponse::HideWindow
    });
}

fn dial_target(session: &SessionState<'_>) -> String {
    let entered = session.get_dial_target().trim().to_string();
    if entered.is_empty() {
        session.get_selected_peer().trim().to_string()
    } else {
        entered
    }
}

fn fill_form(cfg_state: &ConfigState<'_>, config: &Config) {
    cfg_state.set_registrar(matches!(&config.account, AccountConfig::Registrar { .. }));
    cfg_state.set_display_name(config.display_name.clone().into());
    cfg_state.set_bind_port(config.bind_port.to_string().into());
    match &config.account {
        AccountConfig::Direct => {
            cfg_state.set_domain("".into());
            cfg_state.set_username("".into());
            cfg_state.set_password("".into());
        }
        AccountConfig::Registrar {
            domain,
            username,
            password,
        } => {
            cfg_state.set_domain(domain.clone().into());
            cfg_state.set_username(username.clone().into());
            cfg_state.set_password(password.clone().into());
        }
    }
    cfg_state.set_video_enabled(config.media.video_enabled);
    cfg_state.set_colorbar_video(config.media.colorbar_video);
    cfg_state.set_null_audio(config.media.null_audio);
    cfg_state.set_ice_enabled(config.nat.ice_enabled);
    cfg_state.set_stun_server(config.nat.stun_server.clone().unwrap_or_default().into());
}

fn apply_session(window: &AppWindow, snapshot: &SessionSnapshot) {
    let session = window.global::<SessionState>();
    let call_state = window.global::<CallState>();

    session.set_local_display_name(snapshot.config.display_name.clone().into());
    session.set_local_uri(snapshot.local_uri.clone().into());

    let registration = registration_display(&snapshot.registration);
    session.set_registration_label(registration.label.into());
    session.set_registration_tone(registration.tone.into());
    session.set_status_banner(snapshot.status_banner.clone().unwrap_or_default().into());

    let selected = snapshot.selected_peer.as_deref().unwrap_or("");
    session.set_selected_peer(selected.into());
    if selected.is_empty() {
        session.set_selected_peer_title("".into());
        session.set_selected_peer_subtitle("".into());
    } else {
        let label = peer_label(selected, &snapshot.peer_names);
        session.set_selected_peer_title(label.title.into());
        session.set_selected_peer_subtitle(label.subtitle.into());
    }
    let peers = peer_rows(snapshot);
    session.set_peers(ModelRc::new(VecModel::from(peers)));
    let messages = messages_for_selected_peer(snapshot);
    session.set_messages(ModelRc::new(VecModel::from(messages)));

    let call = call_display(snapshot.active_call.as_ref(), &snapshot.peer_names);
    let incoming = call.state == CallViewState::Incoming;
    let active = call.state == CallViewState::Active;
    call_state.set_show_incoming(incoming);
    call_state.set_show_active_call(active);
    call_state.set_show_idle(call.state == CallViewState::Idle);
    call_state.set_peer_uri(call.peer_uri.into());
    call_state.set_peer_title(call.peer_title.into());
    call_state.set_peer_subtitle(call.peer_subtitle.into());
    call_state.set_phase_label(call.phase_label.into());
    call_state.set_has_video(call.has_video);
    call_state.set_mic_muted(call.mic_muted);
    call_state.set_camera_enabled(call.camera_enabled);

    if !active || !call.has_video {
        call_state.set_remote_video_image(Image::default());
        call_state.set_local_video_image(Image::default());
        call_state.set_remote_video_ready(false);
        call_state.set_local_video_ready(false);
    }
}

#[derive(Clone, Copy)]
enum VideoTarget {
    Local,
    Remote,
}

fn wire_video_slot(slot: Arc<FrameSlot>, window: Weak<AppWindow>, target: VideoTarget) {
    let pending = Arc::new(AtomicBool::new(false));
    let last_seq = Arc::new(AtomicU64::new(0));

    let slot_cb = Arc::clone(&slot);
    let pending_cb = Arc::clone(&pending);
    let last_seq_cb = Arc::clone(&last_seq);
    let window_cb = window.clone();

    slot.set_on_frame(move || {
        if !pending_cb.swap(true, Ordering::AcqRel) {
            let slot = Arc::clone(&slot_cb);
            let pending = Arc::clone(&pending_cb);
            let last_seq = Arc::clone(&last_seq_cb);
            let window = window_cb.clone();
            let _ = slint::invoke_from_event_loop(move || {
                pending.store(false, Ordering::Release);
                let Some(window) = window.upgrade() else {
                    return;
                };
                let seq = last_seq.load(Ordering::Acquire);
                match slot.read_rgb8_if_newer(seq) {
                    Some((new_seq, Some(rgb))) => {
                        last_seq.store(new_seq, Ordering::Release);
                        let buffer = SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(
                            &rgb.pixels,
                            rgb.width,
                            rgb.height,
                        );
                        apply_video_frame(&window, target, Some(Image::from_rgb8(buffer)));
                    }
                    Some((new_seq, None)) => {
                        last_seq.store(new_seq, Ordering::Release);
                        apply_video_frame(&window, target, None);
                    }
                    None => {}
                }
            });
        }
    });
}

fn apply_video_frame(window: &AppWindow, target: VideoTarget, image: Option<Image>) {
    let ready = image.is_some();
    let image = image.unwrap_or_default();
    let call_state = window.global::<CallState>();
    match target {
        VideoTarget::Local => {
            call_state.set_local_video_image(image);
            call_state.set_local_video_ready(ready);
        }
        VideoTarget::Remote => {
            call_state.set_remote_video_image(image);
            call_state.set_remote_video_ready(ready);
        }
    }
}
