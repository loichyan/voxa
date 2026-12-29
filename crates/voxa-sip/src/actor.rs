use std::ffi::{CString, c_char, c_int, c_void};
use std::ptr;
use std::slice;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crossbeam_channel::{Receiver, Sender, TryRecvError, TrySendError, bounded, unbounded};
use voxa_core::{
    AccountMode, ActiveCall, CallDirection, CallPhase, Config, FrameSlot, RegistrationState,
    SipCommand, SipError, SipEvent, SipTransport,
};

use crate::ffi;

static ENGINE_ACTIVE: AtomicBool = AtomicBool::new(false);

pub(crate) struct ActorStart {
    pub local_uri: String,
    pub cmd_tx: Sender<SipCommand>,
    pub event_rx: Receiver<SipEvent>,
    pub join: JoinHandle<()>,
}

pub(crate) fn release_engine() {
    ENGINE_ACTIVE.store(false, Ordering::Release);
}

pub(crate) fn spawn_actor(
    config: Config,
    local_video: Arc<FrameSlot>,
    remote_video: Arc<FrameSlot>,
) -> Result<ActorStart, SipError> {
    if ENGINE_ACTIVE
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return Err(SipError::InitFailed(
            "another PjsipEngine is already active in this process".into(),
        ));
    }

    let (cmd_tx, cmd_rx) = unbounded();
    let (event_tx, event_rx) = bounded(256);
    let (init_tx, init_rx) = bounded(1);

    let thread_local_video = Arc::clone(&local_video);
    let thread_remote_video = Arc::clone(&remote_video);
    let join = match thread::Builder::new()
        .name("voxa-sip".into())
        .spawn(move || {
            actor_thread(
                config,
                thread_local_video,
                thread_remote_video,
                cmd_rx,
                event_tx,
                init_tx,
            );
        }) {
        Ok(join) => join,
        Err(err) => {
            release_engine();
            return Err(SipError::InitFailed(format!(
                "failed to spawn SipActor thread: {err}"
            )));
        }
    };

    match init_rx.recv() {
        Ok(Ok(local_uri)) => Ok(ActorStart {
            local_uri,
            cmd_tx,
            event_rx,
            join,
        }),
        Ok(Err(err)) => {
            let _ = join.join();
            release_engine();
            Err(err)
        }
        Err(_) => {
            let _ = join.join();
            release_engine();
            Err(SipError::InitFailed(
                "SipActor thread exited during initialization".into(),
            ))
        }
    }
}

#[derive(Clone, Copy, Default)]
struct VideoGate {
    local_active: bool,
    remote_active: bool,
}

struct CallbackContext {
    event_tx: Sender<SipEvent>,
    local_video: Arc<FrameSlot>,
    remote_video: Arc<FrameSlot>,
    video_enabled: bool,
    incoming_offer_has_video: AtomicBool,
    call_active: AtomicBool,
    mic_muted: AtomicBool,
    camera_enabled: AtomicBool,
    video_gate: Mutex<VideoGate>,
}

impl CallbackContext {
    fn snapshot_video_gate(&self) -> VideoGate {
        *self.video_gate.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn apply_video_gate(&self, next: VideoGate) {
        let mut gate = self.video_gate.lock().unwrap_or_else(|e| e.into_inner());
        *gate = next;
        if !next.local_active {
            self.local_video.clear();
        }
        if !next.remote_active {
            self.remote_video.clear();
        }
    }

    fn set_local_video_active(&self, active: bool) {
        let mut gate = self.video_gate.lock().unwrap_or_else(|e| e.into_inner());
        gate.local_active = active;
        if !active {
            self.local_video.clear();
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn push_frame_if_active(
        &self,
        slot_kind: c_int,
        width: u32,
        height: u32,
        y: &[u8],
        u: &[u8],
        v: &[u8],
        y_stride: usize,
        u_stride: usize,
        v_stride: usize,
    ) {
        let gate = self.video_gate.lock().unwrap_or_else(|e| e.into_inner());
        let slot = match slot_kind {
            ffi::VOXA_SLOT_LOCAL if gate.local_active => &self.local_video,
            ffi::VOXA_SLOT_REMOTE if gate.remote_active => &self.remote_video,
            _ => return,
        };
        let _ = slot.push_i420(width, height, y, u, v, y_stride, u_stride, v_stride);
    }
}

struct PreparedConfig {
    display_name: CString,
    domain: CString,
    username: CString,
    password: CString,
    stun_server: Option<CString>,
    is_registrar: c_int,
}

impl PreparedConfig {
    fn from_config(config: &Config) -> Result<Self, SipError> {
        let display_name =
            ffi::to_cstring("display_name", &config.display_name).map_err(SipError::InitFailed)?;
        let (is_registrar, domain, username, password) = match config.account.mode {
            AccountMode::Direct => (
                0,
                CString::default(),
                CString::default(),
                CString::default(),
            ),
            AccountMode::Registrar => (
                1,
                ffi::to_cstring("domain", &config.account.domain).map_err(SipError::InitFailed)?,
                ffi::to_cstring("username", &config.account.username)
                    .map_err(SipError::InitFailed)?,
                ffi::to_cstring("password", &config.account.password)
                    .map_err(SipError::InitFailed)?,
            ),
        };
        let stun_server = match config.nat.stun_server.as_deref() {
            Some(value) if !value.is_empty() => {
                Some(ffi::to_cstring("stun_server", value).map_err(SipError::InitFailed)?)
            }
            _ => None,
        };

        Ok(Self {
            display_name,
            domain,
            username,
            password,
            stun_server,
            is_registrar,
        })
    }

    fn as_ffi(&self, config: &Config) -> ffi::VoxaShimConfig {
        let transport_mode = match config.transport {
            SipTransport::Auto => ffi::VOXA_TRANSPORT_AUTO,
            SipTransport::Udp => ffi::VOXA_TRANSPORT_UDP,
            SipTransport::Tcp => ffi::VOXA_TRANSPORT_TCP,
        };
        ffi::VoxaShimConfig {
            display_name: self.display_name.as_ptr(),
            bind_port: config.bind_port,
            transport_mode,
            is_registrar: self.is_registrar,
            domain: self.domain.as_ptr(),
            username: self.username.as_ptr(),
            password: self.password.as_ptr(),
            null_audio: c_int::from(config.media.null_audio),
            colorbar_video: c_int::from(config.media.colorbar_video),
            video_enabled: c_int::from(config.media.video_enabled),
            ice_enabled: c_int::from(config.nat.ice_enabled),
            stun_server: self
                .stun_server
                .as_ref()
                .map_or(ptr::null(), |value| value.as_ptr()),
        }
    }
}

fn actor_thread(
    config: Config,
    local_video: Arc<FrameSlot>,
    remote_video: Arc<FrameSlot>,
    cmd_rx: Receiver<SipCommand>,
    event_tx: Sender<SipEvent>,
    init_tx: Sender<Result<String, SipError>>,
) {
    let context = Box::new(CallbackContext {
        event_tx,
        local_video: Arc::clone(&local_video),
        remote_video: Arc::clone(&remote_video),
        video_enabled: config.media.video_enabled,
        incoming_offer_has_video: AtomicBool::new(false),
        call_active: AtomicBool::new(false),
        mic_muted: AtomicBool::new(false),
        camera_enabled: AtomicBool::new(true),
        video_gate: Mutex::new(VideoGate::default()),
    });

    let prepared = match PreparedConfig::from_config(&config) {
        Ok(prepared) => prepared,
        Err(err) => {
            let _ = init_tx.send(Err(err));
            return;
        }
    };

    let ffi_cfg = prepared.as_ffi(&config);
    let mut shim: *mut ffi::VoxaShim = ptr::null_mut();
    let mut local_uri_buf = [0 as c_char; 256];
    let mut err_buf = [0 as c_char; 512];
    let user_data = (&*context as *const CallbackContext)
        .cast_mut()
        .cast::<c_void>();

    // SAFETY: All pointers stay valid for the duration of the call; the shim copies config strings
    // into PJSIP-owned pools and retains `user_data` only until shutdown.
    let rc = unsafe {
        ffi::voxa_shim_init(
            &ffi_cfg,
            voxa_on_event,
            voxa_on_frame,
            user_data,
            &mut shim,
            local_uri_buf.as_mut_ptr(),
            local_uri_buf.len(),
            err_buf.as_mut_ptr(),
            err_buf.len(),
        )
    };
    if rc != 0 || shim.is_null() {
        let detail = ffi::c_buf_to_string(&err_buf);
        let _ = init_tx.send(Err(map_init_error(&config, &detail)));
        return;
    }

    let local_uri = ffi::c_buf_to_string(&local_uri_buf);
    if init_tx.send(Ok(local_uri)).is_err() {
        context.apply_video_gate(VideoGate::default());
        unsafe { ffi::voxa_shim_shutdown(shim) };
        local_video.clear();
        remote_video.clear();
        return;
    }

    loop {
        let mut stop = false;
        loop {
            match cmd_rx.try_recv() {
                Ok(SipCommand::Shutdown) => {
                    stop = true;
                    break;
                }
                Ok(command) => dispatch_command(shim, &context, command),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    stop = true;
                    break;
                }
            }
        }
        if stop {
            break;
        }
        // SAFETY: Called exclusively on this pinned SipActor thread.
        unsafe { ffi::voxa_shim_poll(shim, 10) };
    }

    context.apply_video_gate(VideoGate::default());
    // SAFETY: `shim` was returned by `voxa_shim_init` and is owned by this thread.
    unsafe { ffi::voxa_shim_shutdown(shim) };
    local_video.clear();
    remote_video.clear();
}

fn map_init_error(config: &Config, detail: &str) -> SipError {
    let detail = detail.trim();
    if detail.is_empty() {
        return SipError::InitFailed("PJSIP initialization failed".into());
    }
    let lower = detail.to_ascii_lowercase();
    if lower.contains("transport bind failed")
        || lower.contains("bind failed")
        || lower.contains("address already in use")
        || lower.contains("eaddrinuse")
    {
        SipError::TransportBindFailed {
            port: config.bind_port,
            detail: detail.to_string(),
        }
    } else {
        SipError::InitFailed(detail.to_string())
    }
}

fn dispatch_command(shim: *mut ffi::VoxaShim, context: &CallbackContext, command: SipCommand) {
    match command {
        SipCommand::Shutdown => {}
        SipCommand::Dial {
            target_uri,
            with_video,
        } => {
            let target = match ffi::to_cstring("target_uri", &target_uri) {
                Ok(target) => target,
                Err(detail) => {
                    report_command_error(context, "dial", detail);
                    if !context.call_active.load(Ordering::Acquire) {
                        try_send_event(context, SipEvent::CallStateChanged(None));
                    }
                    return;
                }
            };
            let effective_video = with_video && context.video_enabled;
            let prev_gate = context.snapshot_video_gate();
            let prev_mic = context.mic_muted.swap(false, Ordering::AcqRel);
            let prev_cam = context
                .camera_enabled
                .swap(effective_video, Ordering::AcqRel);
            context.apply_video_gate(VideoGate {
                local_active: effective_video,
                remote_active: effective_video,
            });
            let ok = run_command(context, "dial", |err_buf, err_cap| {
                // SAFETY: `shim` is valid on this thread; strings outlive the call.
                unsafe {
                    ffi::voxa_shim_dial(
                        shim,
                        target.as_ptr(),
                        c_int::from(with_video),
                        err_buf,
                        err_cap,
                    )
                }
            });
            if !ok {
                context.mic_muted.store(prev_mic, Ordering::Release);
                context.camera_enabled.store(prev_cam, Ordering::Release);
                context.apply_video_gate(prev_gate);
            }
        }
        SipCommand::AcceptIncoming { with_video } => {
            let effective_video = with_video
                && context.video_enabled
                && context.incoming_offer_has_video.load(Ordering::Acquire);
            let prev_gate = context.snapshot_video_gate();
            let prev_cam = context
                .camera_enabled
                .swap(effective_video, Ordering::AcqRel);
            context.apply_video_gate(VideoGate {
                local_active: effective_video,
                remote_active: effective_video,
            });
            let ok = run_command(context, "accept", |err_buf, err_cap| {
                // SAFETY: `shim` is valid on this thread.
                unsafe { ffi::voxa_shim_accept(shim, c_int::from(with_video), err_buf, err_cap) }
            });
            if !ok {
                context.camera_enabled.store(prev_cam, Ordering::Release);
                context.apply_video_gate(prev_gate);
            }
        }
        SipCommand::HangupOrReject => {
            run_command(context, "hangup_or_reject", |err_buf, err_cap| {
                // SAFETY: `shim` is valid on this thread.
                unsafe { ffi::voxa_shim_hangup_or_reject(shim, err_buf, err_cap) }
            });
        }
        SipCommand::SetMicMuted(muted) => {
            let ok = run_command(context, "set_mic_muted", |err_buf, err_cap| {
                // SAFETY: `shim` is valid on this thread.
                unsafe { ffi::voxa_shim_set_mic_muted(shim, c_int::from(muted), err_buf, err_cap) }
            });
            if ok {
                context.mic_muted.store(muted, Ordering::Release);
            }
        }
        SipCommand::SetCameraEnabled(enabled) => {
            if enabled {
                let prev_gate = context.snapshot_video_gate();
                if prev_gate.remote_active && context.video_enabled {
                    context.set_local_video_active(true);
                }
                let ok = run_command(context, "set_camera_enabled", |err_buf, err_cap| {
                    // SAFETY: `shim` is valid on this thread.
                    unsafe { ffi::voxa_shim_set_camera_enabled(shim, 1, err_buf, err_cap) }
                });
                if ok {
                    context.camera_enabled.store(true, Ordering::Release);
                } else {
                    context.apply_video_gate(prev_gate);
                }
            } else {
                let ok = run_command(context, "set_camera_enabled", |err_buf, err_cap| {
                    // SAFETY: `shim` is valid on this thread.
                    unsafe { ffi::voxa_shim_set_camera_enabled(shim, 0, err_buf, err_cap) }
                });
                if ok {
                    context.camera_enabled.store(false, Ordering::Release);
                    context.set_local_video_active(false);
                }
            }
        }
        SipCommand::SendMessage {
            target_uri,
            markdown,
        } => {
            let target = match ffi::to_cstring("target_uri", &target_uri) {
                Ok(target) => target,
                Err(detail) => {
                    report_command_error(context, "send_message", detail);
                    return;
                }
            };
            let body = match ffi::to_cstring("markdown", &markdown) {
                Ok(body) => body,
                Err(detail) => {
                    report_command_error(context, "send_message", detail);
                    return;
                }
            };
            run_command(context, "send_message", |err_buf, err_cap| {
                // SAFETY: `shim` is valid on this thread; strings outlive the call.
                unsafe {
                    ffi::voxa_shim_send_message(
                        shim,
                        target.as_ptr(),
                        body.as_ptr(),
                        err_buf,
                        err_cap,
                    )
                }
            });
        }
    }
}

fn run_command<F>(context: &CallbackContext, label: &str, call: F) -> bool
where
    F: FnOnce(*mut c_char, usize) -> c_int,
{
    let mut err_buf = [0 as c_char; 512];
    let rc = call(err_buf.as_mut_ptr(), err_buf.len());
    if rc == 0 {
        return true;
    }
    let detail = ffi::c_buf_to_string(&err_buf);
    let detail = if detail.trim().is_empty() {
        "unknown error".to_string()
    } else {
        detail
    };
    report_command_error(context, label, detail);
    false
}

fn report_command_error(context: &CallbackContext, label: &str, detail: String) {
    tracing::warn!(command = label, error = %detail, "SIP command failed");
    try_send_event(
        context,
        SipEvent::EngineError(format!("{label} failed: {detail}")),
    );
}

fn try_send_event(context: &CallbackContext, event: SipEvent) {
    match context.event_tx.try_send(event) {
        Ok(()) => {}
        Err(TrySendError::Full(event)) => {
            tracing::warn!(?event, "SIP event queue full; dropping event");
        }
        Err(TrySendError::Disconnected(event)) => {
            tracing::debug!(?event, "SIP event receiver disconnected; dropping event");
        }
    }
}

fn clamp_status(code: c_int) -> u16 {
    u16::try_from(code.max(0)).unwrap_or(u16::MAX)
}

unsafe extern "C" fn voxa_on_event(
    user_data: *mut c_void,
    event_kind: c_int,
    code: c_int,
    flag_a: c_int,
    flag_b: c_int,
    peer_or_target: *const c_char,
    text: *const c_char,
) {
    if user_data.is_null() {
        return;
    }
    // SAFETY: `user_data` points to the actor thread's `CallbackContext`, which outlives the shim.
    let context = unsafe { &*(user_data as *const CallbackContext) };
    let peer = ffi::cstr_to_string(peer_or_target);
    let text = ffi::cstr_to_string(text);

    match event_kind {
        ffi::VOXA_EV_REG_STATE => {
            let state = match code {
                ffi::VOXA_REG_DISABLED => RegistrationState::Disabled,
                ffi::VOXA_REG_REGISTERING => RegistrationState::Registering,
                ffi::VOXA_REG_REGISTERED => RegistrationState::Registered,
                ffi::VOXA_REG_FAILED => RegistrationState::Failed {
                    code: clamp_status(flag_a),
                    reason: text,
                },
                _ => RegistrationState::Disabled,
            };
            try_send_event(context, SipEvent::RegistrationChanged(state));
        }
        ffi::VOXA_EV_INCOMING_CALL => {
            let offer_has_video = flag_a != 0;
            context.call_active.store(true, Ordering::Release);
            context
                .incoming_offer_has_video
                .store(offer_has_video, Ordering::Release);
            context.mic_muted.store(false, Ordering::Release);
            context.camera_enabled.store(true, Ordering::Release);
            context.apply_video_gate(VideoGate::default());
            try_send_event(
                context,
                SipEvent::IncomingCall {
                    peer_uri: peer,
                    offer_has_video,
                },
            );
        }
        ffi::VOXA_EV_CALL_STATE => {
            let event = if code == ffi::VOXA_CALL_IDLE {
                context.call_active.store(false, Ordering::Release);
                context.apply_video_gate(VideoGate::default());
                SipEvent::CallStateChanged(None)
            } else {
                let phase = match code {
                    ffi::VOXA_CALL_DIALING => CallPhase::Dialing,
                    ffi::VOXA_CALL_RINGING => CallPhase::Ringing,
                    ffi::VOXA_CALL_CONFIRMED => CallPhase::Confirmed,
                    _ => return,
                };
                context.call_active.store(true, Ordering::Release);
                let direction = if flag_b != 0 {
                    CallDirection::Outgoing
                } else {
                    CallDirection::Incoming
                };
                let has_video = flag_a != 0;
                if phase == CallPhase::Confirmed && !has_video {
                    context.camera_enabled.store(false, Ordering::Release);
                    context.apply_video_gate(VideoGate::default());
                } else if has_video {
                    let local_active =
                        context.video_enabled && context.camera_enabled.load(Ordering::Acquire);
                    context.apply_video_gate(VideoGate {
                        local_active,
                        remote_active: true,
                    });
                }
                SipEvent::CallStateChanged(Some(ActiveCall {
                    peer_uri: peer,
                    direction,
                    phase,
                    has_video,
                    mic_muted: context.mic_muted.load(Ordering::Acquire),
                    camera_enabled: has_video && context.camera_enabled.load(Ordering::Acquire),
                }))
            };
            try_send_event(context, event);
        }
        ffi::VOXA_EV_CALL_ENDED => {
            context.call_active.store(false, Ordering::Release);
            context
                .incoming_offer_has_video
                .store(false, Ordering::Release);
            context.mic_muted.store(false, Ordering::Release);
            context.camera_enabled.store(true, Ordering::Release);
            context.apply_video_gate(VideoGate::default());
            try_send_event(
                context,
                SipEvent::CallEnded {
                    peer_uri: peer,
                    status_code: clamp_status(code),
                    reason: text,
                },
            );
        }
        ffi::VOXA_EV_BUSY_REJECTED => {
            try_send_event(context, SipEvent::BusyRejectedIncoming { peer_uri: peer });
        }
        ffi::VOXA_EV_MESSAGE_RECEIVED => {
            try_send_event(
                context,
                SipEvent::MessageReceived {
                    peer_uri: peer,
                    markdown: text,
                },
            );
        }
        ffi::VOXA_EV_MESSAGE_STATUS => {
            try_send_event(
                context,
                SipEvent::MessageDeliveryResult {
                    target_uri: peer,
                    ok: flag_a != 0,
                    status_code: clamp_status(code),
                    reason: text,
                },
            );
        }
        ffi::VOXA_EV_ERROR => {
            try_send_event(context, SipEvent::EngineError(text));
        }
        _ => {}
    }
}

unsafe extern "C" fn voxa_on_frame(
    user_data: *mut c_void,
    slot_kind: c_int,
    width: u32,
    height: u32,
    y_plane: *const u8,
    u_plane: *const u8,
    v_plane: *const u8,
    y_stride: usize,
    u_stride: usize,
    v_stride: usize,
) {
    if user_data.is_null()
        || y_plane.is_null()
        || u_plane.is_null()
        || v_plane.is_null()
        || width == 0
        || height == 0
        || !width.is_multiple_of(2)
        || !height.is_multiple_of(2)
    {
        return;
    }
    // SAFETY: `user_data` points to the actor thread's `CallbackContext`, which outlives the shim.
    let context = unsafe { &*(user_data as *const CallbackContext) };
    if !matches!(slot_kind, ffi::VOXA_SLOT_LOCAL | ffi::VOXA_SLOT_REMOTE) {
        return;
    }

    let w = width as usize;
    let h = height as usize;
    let cw = w / 2;
    let ch = h / 2;
    if y_stride < w || u_stride < cw || v_stride < cw {
        return;
    }
    let Some(y_len) = plane_len(h, y_stride, w) else {
        return;
    };
    let Some(u_len) = plane_len(ch, u_stride, cw) else {
        return;
    };
    let Some(v_len) = plane_len(ch, v_stride, cw) else {
        return;
    };

    // SAFETY: PJSIP guarantees the plane pointers remain readable for the callback duration and the
    // computed lengths cover the last row's addressed bytes.
    let (y, u, v) = unsafe {
        (
            slice::from_raw_parts(y_plane, y_len),
            slice::from_raw_parts(u_plane, u_len),
            slice::from_raw_parts(v_plane, v_len),
        )
    };
    context.push_frame_if_active(
        slot_kind, width, height, y, u, v, y_stride, u_stride, v_stride,
    );
}

fn plane_len(rows: usize, stride: usize, row_bytes: usize) -> Option<usize> {
    if rows == 0 {
        return Some(0);
    }
    (rows - 1)
        .checked_mul(stride)
        .and_then(|offset| offset.checked_add(row_bytes))
}
