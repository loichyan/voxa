use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use crossbeam_channel::{RecvTimeoutError, Sender, TryRecvError};
use slint::{
    ComponentHandle, GraphicsAPI, Image, ModelRc, RenderingState, Rgb8Pixel, SharedPixelBuffer,
    VecModel, Weak,
};
use voxa_core::contracts::{
    AccountConfig, AccountMode, Config, MediaConfig, NatConfig, SessionSnapshot, SipTransport,
    UiIntent, UiViewUpdate,
};
use voxa_core::frame::FrameSlot;

use crate::video_gpu::{
    GpuBackendInfo, GpuVideoPipeline, VideoTarget, format_fallback_backend_info,
    mirror_rgb8_in_place,
};
use crate::viewmodel::{
    CallViewState, call_display, messages_for_selected_peer, parse_port, peer_label, peer_rows,
    registration_display,
};
use crate::{AppWindow, CallState, ConfigState, SessionState, UiChannels};

const STATE_POLL_INTERVAL: Duration = Duration::from_millis(50);

#[derive(Clone)]
struct VideoUiContext {
    local_video: Arc<FrameSlot>,
    remote_video: Arc<FrameSlot>,
    local_seq: Arc<AtomicU64>,
    remote_seq: Arc<AtomicU64>,
    gpu_pipeline: Arc<Mutex<Option<GpuVideoPipeline>>>,
}

impl VideoUiContext {
    fn new(local_video: Arc<FrameSlot>, remote_video: Arc<FrameSlot>) -> Self {
        Self {
            local_video,
            remote_video,
            local_seq: Arc::new(AtomicU64::new(0)),
            remote_seq: Arc::new(AtomicU64::new(0)),
            gpu_pipeline: Arc::new(Mutex::new(None)),
        }
    }

    fn slot_and_seq(&self, target: VideoTarget) -> (&Arc<FrameSlot>, &Arc<AtomicU64>, &'static str) {
        match target {
            VideoTarget::Local => (&self.local_video, &self.local_seq, "local"),
            VideoTarget::Remote => (&self.remote_video, &self.remote_seq, "remote"),
        }
    }
}

pub(crate) fn run(channels: UiChannels) -> Result<(), String> {
    let UiChannels {
        intent_tx,
        state_rx,
        local_video,
        remote_video,
    } = channels;

    select_graphics_backend();

    let window =
        AppWindow::new().map_err(|error| format!("failed to create UI window: {error}"))?;
    let latest_config = Arc::new(Mutex::new(None::<Config>));
    let submitting_config = Arc::new(AtomicBool::new(false));
    let video = VideoUiContext::new(local_video, remote_video);

    wire_callbacks(&window, &intent_tx, &latest_config, &submitting_config);
    wire_close_request(&window, &intent_tx);
    register_video_renderer(&window, video.clone());

    window
        .show()
        .map_err(|error| format!("failed to show UI window: {error}"))?;

    wire_video_slot(window.as_weak(), video.clone(), VideoTarget::Local);
    wire_video_slot(window.as_weak(), video.clone(), VideoTarget::Remote);

    let (stop_tx, stop_rx) = crossbeam_channel::bounded::<()>(1);
    let listener = match spawn_state_listener(
        state_rx,
        window.as_weak(),
        Arc::clone(&latest_config),
        Arc::clone(&submitting_config),
        video.clone(),
        stop_rx,
    ) {
        Ok(listener) => listener,
        Err(error) => {
            video.local_video.clear_on_frame();
            video.remote_video.clear_on_frame();
            *video.gpu_pipeline.lock().unwrap_or_else(|e| e.into_inner()) = None;
            let _ = window.hide();
            return Err(format!("failed to start UI state listener: {error}"));
        }
    };

    let run_result =
        slint::run_event_loop().map_err(|error| format!("UI event loop failed: {error}"));

    let _ = stop_tx.send(());
    let _ = listener.join();
    let _ = window.hide();
    video.local_video.clear_on_frame();
    video.remote_video.clear_on_frame();
    *video.gpu_pipeline.lock().unwrap_or_else(|e| e.into_inner()) = None;

    run_result
}

fn spawn_state_listener(
    state_rx: crossbeam_channel::Receiver<UiViewUpdate>,
    window: Weak<AppWindow>,
    latest_config: Arc<Mutex<Option<Config>>>,
    submitting_config: Arc<AtomicBool>,
    video: VideoUiContext,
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
                        if !handle_update(
                            update,
                            &window,
                            &latest_config,
                            &submitting_config,
                            &video,
                        ) {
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
    video: &VideoUiContext,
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
            let video = video.clone();
            let _ = window.upgrade_in_event_loop(move |window| {
                let cfg_state = window.global::<ConfigState>();
                apply_session(&window, &snapshot, &video);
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

        let account = AccountConfig {
            mode: if cfg_state.get_registrar() {
                AccountMode::Registrar
            } else {
                AccountMode::Direct
            },
            domain: cfg_state.get_domain().trim().to_string(),
            username: cfg_state.get_username().trim().to_string(),
            password: cfg_state.get_password().to_string(),
        };
        let transport = match cfg_state.get_transport().as_str() {
            "udp" => SipTransport::Udp,
            "tcp" => SipTransport::Tcp,
            _ => SipTransport::Auto,
        };
        let stun_server = {
            let trimmed = cfg_state.get_stun_server().trim().to_string();
            (!trimmed.is_empty()).then_some(trimmed)
        };
        let config = Config {
            display_name: cfg_state.get_display_name().trim().to_string(),
            bind_port,
            transport,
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

    let tx = intent_tx.clone();
    session.on_add_peer(move |target, name| {
        let target = target.trim().to_string();
        if target.is_empty() {
            return;
        }
        let trimmed_name = name.trim();
        let name = (!trimmed_name.is_empty()).then(|| trimmed_name.to_string());
        let _ = tx.send(UiIntent::AddPeer { target, name });
    });

    let tx = intent_tx.clone();
    session.on_update_peer(move |original_uri, target, name| {
        let original_uri = original_uri.trim().to_string();
        let target = target.trim().to_string();
        if original_uri.is_empty() || target.is_empty() {
            return;
        }
        let trimmed_name = name.trim();
        let name = (!trimmed_name.is_empty()).then(|| trimmed_name.to_string());
        let _ = tx.send(UiIntent::UpdatePeer {
            original_uri,
            target,
            name,
        });
    });

    let tx = intent_tx.clone();
    session.on_remove_peer(move |uri| {
        if !uri.is_empty() {
            let _ = tx.send(UiIntent::RemovePeer(uri.to_string()));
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
    cfg_state.set_registrar(config.account.is_registrar());
    cfg_state.set_transport(
        match config.transport {
            SipTransport::Auto => "auto",
            SipTransport::Udp => "udp",
            SipTransport::Tcp => "tcp",
        }
        .into(),
    );
    cfg_state.set_display_name(config.display_name.clone().into());
    cfg_state.set_bind_port(config.bind_port.to_string().into());
    cfg_state.set_domain(config.account.domain.clone().into());
    cfg_state.set_username(config.account.username.clone().into());
    cfg_state.set_password(config.account.password.clone().into());
    cfg_state.set_video_enabled(config.media.video_enabled);
    cfg_state.set_colorbar_video(config.media.colorbar_video);
    cfg_state.set_null_audio(config.media.null_audio);
    cfg_state.set_ice_enabled(config.nat.ice_enabled);
    cfg_state.set_stun_server(config.nat.stun_server.clone().unwrap_or_default().into());
}

fn apply_session(window: &AppWindow, snapshot: &SessionSnapshot, video: &VideoUiContext) {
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
        video.local_seq.store(0, Ordering::Release);
        video.remote_seq.store(0, Ordering::Release);
    } else {
        if !call_state.get_local_video_ready() && video.local_video.latest_seq() > 0 {
            video.local_seq.store(0, Ordering::Release);
            refresh_video_slot(window, video, VideoTarget::Local);
        }
        if !call_state.get_remote_video_ready() && video.remote_video.latest_seq() > 0 {
            video.remote_seq.store(0, Ordering::Release);
            refresh_video_slot(window, video, VideoTarget::Remote);
        }
    }
}

fn select_graphics_backend() {
    if std::env::var_os("SLINT_BACKEND").is_some_and(|value| !value.is_empty()) {
        return;
    }

    if let Err(err) = slint::BackendSelector::new()
        .require_wgpu_30(default_wgpu_configuration())
        .select()
    {
        tracing::warn!(
            error = %err,
            "WGPU backend unavailable; falling back to default Slint renderer"
        );
    }
}

fn default_wgpu_configuration() -> slint::wgpu_30::WGPUConfiguration {
    #[cfg_attr(not(target_os = "windows"), allow(unused_mut))]
    let mut settings = slint::wgpu_30::WGPUSettings::default();

    #[cfg(target_os = "windows")]
    {
        // Prefer DX12 on Windows to avoid buggy legacy Vulkan ICDs crashing in vkCreateDevice,
        // and use HWND swapchains since Voxa does not use transparent windows.
        if slint::wgpu_30::wgpu::Backends::from_env().is_none() {
            settings.backends = slint::wgpu_30::wgpu::Backends::DX12;
        }
        if slint::wgpu_30::wgpu::Dx12SwapchainKind::from_env().is_none() {
            settings.backend_options.dx12.presentation_system =
                slint::wgpu_30::wgpu::Dx12SwapchainKind::DxgiFromHwnd;
        }
    }

    slint::wgpu_30::WGPUConfiguration::Automatic(settings)
}

fn register_video_renderer(window: &AppWindow, video: VideoUiContext) {
    let weak = window.as_weak();
    let notifier_video = video.clone();
    let notifier_result = window.window().set_rendering_notifier(move |state, api| {
        match state {
            RenderingState::RenderingSetup => match api {
                GraphicsAPI::WGPU30 { device, queue, .. } => {
                    let pipeline = GpuVideoPipeline::new(device.clone(), queue.clone());
                    let info = pipeline.info().clone();
                    *notifier_video
                        .gpu_pipeline
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = Some(pipeline);
                    tracing::info!(
                        backend = %info.label,
                        detail = %info.detail,
                        "GPU video pipeline active"
                    );
                    if let Some(window) = weak.upgrade() {
                        apply_gpu_backend_info(&window, &info);
                    }
                    let catchup_weak = weak.clone();
                    let catchup_video = notifier_video.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        let Some(window) = catchup_weak.upgrade() else {
                            return;
                        };
                        refresh_video_slot(&window, &catchup_video, VideoTarget::Local);
                        refresh_video_slot(&window, &catchup_video, VideoTarget::Remote);
                    });
                }
                GraphicsAPI::NativeOpenGL { .. } => {
                    *notifier_video
                        .gpu_pipeline
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    if let Some(window) = weak.upgrade() {
                        apply_gpu_backend_info(&window, &format_fallback_backend_info("OpenGL"));
                    }
                }
                _ => {
                    *notifier_video
                        .gpu_pipeline
                        .lock()
                        .unwrap_or_else(|e| e.into_inner()) = None;
                    if let Some(window) = weak.upgrade() {
                        apply_gpu_backend_info(&window, &format_fallback_backend_info("Software"));
                    }
                }
            },
            RenderingState::RenderingTeardown => {
                *notifier_video
                    .gpu_pipeline
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = None;
            }
            _ => {}
        }
    });

    if let Err(err) = notifier_result {
        tracing::info!(
            error = %err,
            "rendering notifier unavailable; using CPU I420 video path"
        );
        apply_gpu_backend_info(window, &format_fallback_backend_info("Software"));
    }
}

fn refresh_video_slot(window: &AppWindow, video: &VideoUiContext, target: VideoTarget) {
    let (slot, last_seq, target_name) = video.slot_and_seq(target);
    let prev_seq = last_seq.load(Ordering::Acquire);

    let gpu_outcome = {
        let mut guard = video.gpu_pipeline.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(pipe) = guard.as_mut() {
            let outcome = match slot.read_i420_if_newer(prev_seq) {
                Some((new_seq, Some(frame))) => {
                    last_seq.store(new_seq, Ordering::Release);
                    match pipe.render_frame(target, &frame) {
                        Ok(image) => {
                            if prev_seq == 0 {
                                tracing::info!(
                                    target = target_name,
                                    width = frame.width,
                                    height = frame.height,
                                    backend = %pipe.info().label,
                                    "first GPU video frame rendered"
                                );
                            }
                            Some(Some(image))
                        }
                        Err(err) => {
                            tracing::warn!(
                                target = target_name,
                                error = %err,
                                "failed to render GPU video frame"
                            );
                            None
                        }
                    }
                }
                Some((new_seq, None)) => {
                    last_seq.store(new_seq, Ordering::Release);
                    pipe.clear(target);
                    Some(None)
                }
                None => None,
            };
            Some(outcome)
        } else {
            None
        }
    };

    if let Some(outcome) = gpu_outcome {
        if let Some(maybe_image) = outcome {
            apply_video_frame(window, target, maybe_image);
        }
        return;
    }

    match slot.read_rgb8_if_newer(prev_seq) {
        Some((new_seq, Some(mut rgb))) => {
            last_seq.store(new_seq, Ordering::Release);
            if target == VideoTarget::Local {
                mirror_rgb8_in_place(&mut rgb.pixels, rgb.width, rgb.height);
            }
            if prev_seq == 0 {
                tracing::info!(
                    target = target_name,
                    width = rgb.width,
                    height = rgb.height,
                    "first CPU video frame rendered"
                );
            }
            let buffer =
                SharedPixelBuffer::<Rgb8Pixel>::clone_from_slice(&rgb.pixels, rgb.width, rgb.height);
            apply_video_frame(window, target, Some(Image::from_rgb8(buffer)));
        }
        Some((new_seq, None)) => {
            last_seq.store(new_seq, Ordering::Release);
            apply_video_frame(window, target, None);
        }
        None => {}
    }
}

fn apply_gpu_backend_info(window: &AppWindow, info: &GpuBackendInfo) {
    let session = window.global::<SessionState>();
    session.set_gpu_backend_label(info.label.clone().into());
    session.set_gpu_backend_detail(info.detail.clone().into());
    session.set_gpu_accelerated(info.accelerated);
}

fn wire_video_slot(window: Weak<AppWindow>, video: VideoUiContext, target: VideoTarget) {
    let pending = Arc::new(AtomicBool::new(false));
    let (slot, _, _) = video.slot_and_seq(target);
    let slot = Arc::clone(slot);

    let pending_cb = Arc::clone(&pending);
    let video_cb = video.clone();
    let window_cb = window;

    slot.set_on_frame(move || {
        if !pending_cb.swap(true, Ordering::AcqRel) {
            let pending = Arc::clone(&pending_cb);
            let video = video_cb.clone();
            let window = window_cb.clone();
            let _ = slint::invoke_from_event_loop(move || {
                pending.store(false, Ordering::Release);
                let Some(window) = window.upgrade() else {
                    return;
                };
                refresh_video_slot(&window, &video, target);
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
