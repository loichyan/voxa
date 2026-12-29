use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, UdpSocket};
use std::path::PathBuf;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use voxa_core::{
    AccountConfig, CallPhase, Config, FrameSlot, MediaConfig, NatConfig, SipBackend, SipCommand,
    SipError, SipEvent, SipTransport,
};
use voxa_sip::PjsipEngine;

struct Peer {
    child: Child,
    lines: mpsc::Receiver<String>,
    stderr: Arc<Mutex<String>>,
}

impl Peer {
    fn spawn(port: u16, mode: &str, peer_uri: Option<&str>) -> Self {
        let exe = headless_peer_path();
        let mut command = Command::new(&exe);
        command
            .arg("--port")
            .arg(port.to_string())
            .arg("--mode")
            .arg(mode)
            .arg("--timeout-secs")
            .arg("45")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        if let Some(uri) = peer_uri {
            command.arg("--peer").arg(uri);
        }

        let mut child = command
            .spawn()
            .unwrap_or_else(|err| panic!("failed to spawn {}: {err}", exe.display()));
        let stdout = child.stdout.take().expect("child stdout");
        let stderr_pipe = child.stderr.take().expect("child stderr");

        let (tx, lines) = mpsc::channel();
        thread::spawn(move || {
            let reader = BufReader::new(stdout);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });

        let stderr = Arc::new(Mutex::new(String::new()));
        let stderr_sink = Arc::clone(&stderr);
        thread::spawn(move || {
            let reader = BufReader::new(stderr_pipe);
            for line in reader.lines() {
                let Ok(line) = line else { break };
                let mut guard = stderr_sink.lock().unwrap_or_else(|e| e.into_inner());
                guard.push_str(&line);
                guard.push('\n');
            }
        });

        Self {
            child,
            lines,
            stderr,
        }
    }

    fn stderr_text(&self) -> String {
        self.stderr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    fn wait_line_contains(&self, needle: &str, timeout: Duration) -> String {
        let deadline = Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                panic!(
                    "timed out waiting for peer line containing {needle:?}; stderr:\n{}",
                    self.stderr_text()
                );
            }
            match self.lines.recv_timeout(remaining) {
                Ok(line) => {
                    if line.contains(needle) {
                        return line;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    panic!(
                        "timed out waiting for peer line containing {needle:?}; stderr:\n{}",
                        self.stderr_text()
                    );
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    panic!(
                        "peer stdout closed while waiting for {needle:?}; stderr:\n{}",
                        self.stderr_text()
                    );
                }
            }
        }
    }

    fn local_uri(&self) -> String {
        let line = self.wait_line_contains("LOCAL_URI ", Duration::from_secs(5));
        line.split_once("LOCAL_URI ")
            .expect("LOCAL_URI line")
            .1
            .trim()
            .to_string()
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn headless_peer_path() -> PathBuf {
    let bin_name = format!("headless_peer{}", std::env::consts::EXE_SUFFIX);
    let mut candidates = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(deps_dir) = exe.parent()
        && let Some(profile_dir) = deps_dir.parent()
    {
        candidates.push(profile_dir.join("examples").join(&bin_name));
    }
    candidates.push(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("target")
            .join("debug")
            .join("examples")
            .join(&bin_name),
    );
    candidates
        .into_iter()
        .find(|path| path.is_file())
        .unwrap_or_else(|| {
            panic!(
                "headless_peer example binary not found; run `cargo test -p voxa-sip` so cargo builds examples"
            )
        })
}

fn free_udp_port() -> u16 {
    let socket = UdpSocket::bind(("127.0.0.1", 0)).expect("bind temporary UDP socket");
    socket.local_addr().expect("temporary socket addr").port()
}

fn test_config(port: u16) -> Config {
    Config {
        display_name: "voxa-sip-test".to_string(),
        bind_port: port,
        transport: SipTransport::Auto,
        account: AccountConfig::direct(),
        media: MediaConfig {
            null_audio: true,
            colorbar_video: true,
            video_enabled: true,
        },
        nat: NatConfig::default(),
    }
}

fn wait_event<F>(engine: &PjsipEngine, timeout: Duration, mut predicate: F) -> SipEvent
where
    F: FnMut(&SipEvent) -> bool,
{
    let deadline = Instant::now() + timeout;
    let mut seen = Vec::new();
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            panic!("timed out waiting for SIP event; seen: {seen:?}");
        }
        if let Some(event) = engine.recv_event_timeout(remaining.min(Duration::from_millis(250))) {
            if predicate(&event) {
                return event;
            }
            if let SipEvent::EngineError(message) = &event {
                panic!("SIP engine error while waiting for event: {message}");
            }
            seen.push(event);
        }
    }
}

fn wait_for_video_frames(engine: &PjsipEngine, timeout: Duration) -> (u64, u64) {
    let local = engine.local_video();
    let remote = engine.remote_video();
    let deadline = Instant::now() + timeout;
    loop {
        let local_seq = local.latest_seq();
        let remote_seq = remote.latest_seq();
        if local_seq > 0 && remote_seq > 0 && has_rgb_frame(&local) && has_rgb_frame(&remote) {
            return (local_seq, remote_seq);
        }
        if Instant::now() >= deadline {
            panic!(
                "timed out waiting for video frames (local_seq={local_seq}, remote_seq={remote_seq})"
            );
        }
        thread::sleep(Duration::from_millis(25));
    }
}

fn has_rgb_frame(slot: &FrameSlot) -> bool {
    matches!(
        slot.read_rgb8_if_newer(0),
        Some((_, Some(frame)))
            if frame.width > 0
                && frame.height > 0
                && !frame.pixels.is_empty()
                && frame.pixels.len()
                    == (frame.width as usize * frame.height as usize * 3)
    )
}

fn slot_cleared(slot: &FrameSlot) -> bool {
    match slot.read_rgb8_if_newer(0) {
        None | Some((_, None)) => true,
        Some((_, Some(_))) => false,
    }
}

fn confirmed_event(event: SipEvent) -> CallPhase {
    match event {
        SipEvent::CallStateChanged(Some(call)) => call.phase,
        other => panic!("expected call state change, got {other:?}"),
    }
}

#[test]
fn message_round_trip_delivers_markdown() {
    let child_port = free_udp_port();
    let peer = Peer::spawn(child_port, "receive_message", None);
    let peer_uri = peer.local_uri();

    let caller_port = free_udp_port();
    let engine = PjsipEngine::start(test_config(caller_port)).expect("start engine");
    let markdown = "**hello** _voxa_ `sip` [link](https://example.com)";
    engine
        .send(SipCommand::SendMessage {
            target_uri: peer_uri.clone(),
            markdown: markdown.to_string(),
        })
        .expect("send message command");

    let delivery = wait_event(&engine, Duration::from_secs(10), |event| {
        matches!(event, SipEvent::MessageDeliveryResult { .. })
    });
    match delivery {
        SipEvent::MessageDeliveryResult {
            target_uri,
            ok,
            status_code,
            ..
        } => {
            assert_eq!(target_uri, peer_uri);
            assert!(ok, "delivery should succeed");
            assert!((200..300).contains(&status_code), "status={status_code}");
        }
        _ => unreachable!(),
    }

    let line = peer.wait_line_contains("MESSAGE_RECEIVED ", Duration::from_secs(10));
    assert!(line.contains("voxa-sip-test"), "line was {line:?}");
    assert!(
        line.contains(&format!(":{caller_port}")),
        "expected non-default port :{caller_port} in {line:?}"
    );
    assert!(line.contains(markdown), "line was {line:?}");
}

#[test]
fn video_call_exchanges_frames_both_ways() {
    let peer_port = free_udp_port();
    let peer = Peer::spawn(peer_port, "answer_hold_video", None);
    let peer_uri = peer.local_uri();

    let caller_port = free_udp_port();
    let engine = PjsipEngine::start(test_config(caller_port)).expect("start engine");
    engine
        .send(SipCommand::Dial {
            target_uri: peer_uri,
            with_video: true,
        })
        .expect("send dial command");

    let state = wait_event(&engine, Duration::from_secs(20), |event| {
        matches!(
            event,
            SipEvent::CallStateChanged(Some(call)) if call.phase == CallPhase::Confirmed
        )
    });
    if let SipEvent::CallStateChanged(Some(call)) = &state {
        assert_eq!(
            voxa_core::uri::parse_peer_display_name(&call.peer_uri).as_deref(),
            Some("voxa-peer"),
            "caller should sync callee display name from Contact: {}",
            call.peer_uri
        );
        assert!(
            call.peer_uri.contains(&format!(":{peer_port}")),
            "caller peer URI should keep :{peer_port}: {}",
            call.peer_uri
        );
    }
    assert_eq!(confirmed_event(state), CallPhase::Confirmed);

    let incoming_line = peer.wait_line_contains("INCOMING_CALL ", Duration::from_secs(10));
    assert!(
        incoming_line.contains("voxa-sip-test"),
        "callee should see caller display name in {incoming_line:?}"
    );
    assert!(
        incoming_line.contains(&format!(":{caller_port}")),
        "callee should see caller port :{caller_port} in {incoming_line:?}"
    );

    let (local_seq, remote_seq) = wait_for_video_frames(&engine, Duration::from_secs(20));
    assert!(local_seq > 0);
    assert!(remote_seq > 0);

    let line = peer.wait_line_contains("VIDEO_READY ", Duration::from_secs(20));
    assert!(line.contains("rgb=true"), "line was {line:?}");
}

#[test]
fn busy_rejects_third_call_without_dropping_active_call() {
    let callee_port = free_udp_port();
    let callee = Peer::spawn(callee_port, "answer_hold_video", None);
    let callee_uri = callee.local_uri();

    let caller = PjsipEngine::start(test_config(free_udp_port())).expect("start caller");
    caller
        .send(SipCommand::Dial {
            target_uri: callee_uri.clone(),
            with_video: true,
        })
        .expect("dial callee");

    wait_event(&caller, Duration::from_secs(20), |event| {
        matches!(
            event,
            SipEvent::CallStateChanged(Some(call)) if call.phase == CallPhase::Confirmed
        )
    });
    let _ = wait_for_video_frames(&caller, Duration::from_secs(20));

    let third = Peer::spawn(free_udp_port(), "dial_expect_486", Some(&callee_uri));
    let _ = third.local_uri();
    let line = third.wait_line_contains("DIAL_486", Duration::from_secs(12));
    assert!(line.contains("DIAL_486"), "line was {line:?}");

    let busy_line = callee.wait_line_contains("BUSY_REJECTED ", Duration::from_secs(10));
    assert!(busy_line.contains("sip:"), "line was {busy_line:?}");

    caller
        .send(SipCommand::SetMicMuted(true))
        .expect("mute command");
    caller
        .send(SipCommand::SetMicMuted(false))
        .expect("unmute command");

    let quiet_deadline = Instant::now() + Duration::from_millis(500);
    loop {
        let remaining = quiet_deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        if let Some(event) = caller.recv_event_timeout(remaining.min(Duration::from_millis(100))) {
            assert!(
                !matches!(event, SipEvent::CallEnded { .. }),
                "original call ended after busy rejection: {event:?}"
            );
        }
    }

    let before_local = caller.local_video().latest_seq();
    let before_remote = caller.remote_video().latest_seq();
    thread::sleep(Duration::from_millis(200));
    assert!(
        caller.local_video().latest_seq() > before_local
            || caller.remote_video().latest_seq() > before_remote,
        "video frames stopped after busy rejection"
    );

    caller
        .send(SipCommand::HangupOrReject)
        .expect("hangup command");
    wait_event(&caller, Duration::from_secs(10), |event| {
        matches!(event, SipEvent::CallEnded { .. })
    });
    let callee_end = callee.wait_line_contains("CALL_ENDED ", Duration::from_secs(10));
    assert!(
        callee_end.contains("CALL_ENDED "),
        "line was {callee_end:?}"
    );
}

#[test]
fn hangup_ends_call_and_clears_frame_slots() {
    let peer_port = free_udp_port();
    let peer = Peer::spawn(peer_port, "answer_hold_video", None);
    let peer_uri = peer.local_uri();

    let engine = PjsipEngine::start(test_config(free_udp_port())).expect("start engine");
    engine
        .send(SipCommand::Dial {
            target_uri: peer_uri,
            with_video: true,
        })
        .expect("dial command");

    wait_event(&engine, Duration::from_secs(20), |event| {
        matches!(
            event,
            SipEvent::CallStateChanged(Some(call)) if call.phase == CallPhase::Confirmed
        )
    });
    let _ = wait_for_video_frames(&engine, Duration::from_secs(20));

    engine
        .send(SipCommand::HangupOrReject)
        .expect("hangup command");
    wait_event(&engine, Duration::from_secs(10), |event| {
        matches!(event, SipEvent::CallEnded { .. })
    });

    assert!(slot_cleared(&engine.local_video()));
    assert!(slot_cleared(&engine.remote_video()));

    let line = peer.wait_line_contains("FRAMES_CLEARED ", Duration::from_secs(10));
    assert!(
        line.contains("FRAMES_CLEARED true true"),
        "line was {line:?}"
    );
}

#[test]
fn transport_bind_failure_maps_to_port_error_and_engine_restarts() {
    let occupied = UdpSocket::bind(("0.0.0.0", 0)).expect("occupy a UDP port");
    let occupied_port = occupied.local_addr().expect("occupied socket addr").port();

    let err = PjsipEngine::start(test_config(occupied_port))
        .err()
        .expect("binding an occupied port must fail");
    match err {
        SipError::TransportBindFailed { port, detail } => {
            assert_eq!(port, occupied_port);
            assert!(!detail.trim().is_empty());
        }
        other => panic!("expected TransportBindFailed, got {other:?}"),
    }
    drop(occupied);

    let engine = PjsipEngine::start(test_config(free_udp_port()))
        .expect("start after failed initialization");
    let second_err = PjsipEngine::start(test_config(free_udp_port()))
        .err()
        .expect("second concurrent engine must fail");
    match second_err {
        SipError::InitFailed(message) => {
            assert_eq!(
                message,
                "another PjsipEngine is already active in this process"
            );
        }
        other => panic!("expected InitFailed, got {other:?}"),
    }
    drop(engine);

    let restarted = PjsipEngine::start(test_config(free_udp_port()))
        .expect("start after previous engine dropped");
    drop(restarted);
}

#[test]
fn audio_only_answer_to_video_offer_reports_no_video_on_both_ends() {
    let peer = Peer::spawn(free_udp_port(), "answer_audio_only", None);
    let peer_uri = peer.local_uri();

    let engine = PjsipEngine::start(test_config(free_udp_port())).expect("start engine");
    engine
        .send(SipCommand::Dial {
            target_uri: peer_uri,
            with_video: true,
        })
        .expect("dial with video");

    let first_confirmed = wait_event(&engine, Duration::from_secs(20), |event| {
        matches!(
            event,
            SipEvent::CallStateChanged(Some(call)) if call.phase == CallPhase::Confirmed
        )
    });
    let callee_line = peer.wait_line_contains("CALL_CONFIRMED_VIDEO ", Duration::from_secs(10));
    assert!(
        callee_line.contains("CALL_CONFIRMED_VIDEO false"),
        "callee line was {callee_line:?}"
    );

    let already_audio_only = matches!(
        first_confirmed,
        SipEvent::CallStateChanged(Some(call)) if !call.has_video
    );
    if !already_audio_only {
        wait_event(&engine, Duration::from_secs(10), |event| {
            matches!(
                event,
                SipEvent::CallStateChanged(Some(call))
                    if call.phase == CallPhase::Confirmed && !call.has_video
            )
        });
    }

    assert!(
        slot_cleared(&engine.local_video()),
        "caller local preview should be cleared after downgrade to audio-only"
    );
    thread::sleep(Duration::from_millis(150));
    assert!(
        slot_cleared(&engine.local_video()),
        "caller local preview should remain stopped after downgrade to audio-only"
    );

    engine
        .send(SipCommand::HangupOrReject)
        .expect("hangup command");
    wait_event(&engine, Duration::from_secs(10), |event| {
        matches!(event, SipEvent::CallEnded { .. })
    });
}

#[test]
fn audio_offer_forced_video_answer_stays_audio_only_without_preview() {
    let peer = Peer::spawn(free_udp_port(), "answer_force_video", None);
    let peer_uri = peer.local_uri();

    let engine = PjsipEngine::start(test_config(free_udp_port())).expect("start engine");
    engine
        .send(SipCommand::Dial {
            target_uri: peer_uri,
            with_video: false,
        })
        .expect("dial audio-only");

    let confirmed = wait_event(&engine, Duration::from_secs(20), |event| {
        matches!(
            event,
            SipEvent::CallStateChanged(Some(call)) if call.phase == CallPhase::Confirmed
        )
    });
    match confirmed {
        SipEvent::CallStateChanged(Some(call)) => {
            assert!(!call.has_video, "audio offer must stay audio-only");
            assert!(!call.camera_enabled, "camera must stay off on audio call");
        }
        other => panic!("unexpected event: {other:?}"),
    }

    let callee_video = peer.wait_line_contains("CALL_CONFIRMED_VIDEO ", Duration::from_secs(10));
    assert!(
        callee_video.contains("CALL_CONFIRMED_VIDEO false"),
        "callee line was {callee_video:?}"
    );
    let callee_cleared = peer.wait_line_contains("LOCAL_VIDEO_CLEARED ", Duration::from_secs(10));
    assert!(
        callee_cleared.contains("LOCAL_VIDEO_CLEARED true"),
        "callee preview was not cleared: {callee_cleared:?}"
    );
    thread::sleep(Duration::from_millis(150));
    assert!(slot_cleared(&engine.local_video()));
    assert!(slot_cleared(&engine.remote_video()));

    engine
        .send(SipCommand::HangupOrReject)
        .expect("hangup command");
    wait_event(&engine, Duration::from_secs(10), |event| {
        matches!(event, SipEvent::CallEnded { .. })
    });
}

#[test]
fn mute_and_camera_state_reset_for_next_call() {
    let peer = Peer::spawn(free_udp_port(), "answer_hold_video", None);
    let peer_uri = peer.local_uri();

    let engine = PjsipEngine::start(test_config(free_udp_port())).expect("start engine");
    engine
        .send(SipCommand::Dial {
            target_uri: peer_uri.clone(),
            with_video: true,
        })
        .expect("dial first call");
    wait_event(&engine, Duration::from_secs(20), |event| {
        matches!(
            event,
            SipEvent::CallStateChanged(Some(call)) if call.phase == CallPhase::Confirmed
        )
    });
    let _ = wait_for_video_frames(&engine, Duration::from_secs(20));

    engine
        .send(SipCommand::SetMicMuted(true))
        .expect("mute mic");
    engine
        .send(SipCommand::SetCameraEnabled(false))
        .expect("disable camera");
    let clear_deadline = Instant::now() + Duration::from_secs(5);
    while !slot_cleared(&engine.local_video()) {
        assert!(
            Instant::now() < clear_deadline,
            "timed out waiting for local video slot to clear after disabling camera"
        );
        thread::sleep(Duration::from_millis(20));
    }
    thread::sleep(Duration::from_millis(100));
    assert!(
        slot_cleared(&engine.local_video()),
        "local video preview should stay cleared while camera is disabled"
    );
    engine
        .send(SipCommand::HangupOrReject)
        .expect("hangup first call");
    wait_event(&engine, Duration::from_secs(10), |event| {
        matches!(event, SipEvent::CallEnded { .. })
    });
    let _ = peer.wait_line_contains("CALL_ENDED ", Duration::from_secs(10));

    engine
        .send(SipCommand::Dial {
            target_uri: peer_uri,
            with_video: true,
        })
        .expect("dial second call");
    let event = wait_event(&engine, Duration::from_secs(20), |event| {
        matches!(
            event,
            SipEvent::CallStateChanged(Some(call)) if call.phase == CallPhase::Confirmed
        )
    });
    match event {
        SipEvent::CallStateChanged(Some(call)) => {
            assert!(!call.mic_muted, "mic_muted leaked into next call");
            assert!(call.camera_enabled, "camera_enabled leaked into next call");
        }
        other => panic!("unexpected event: {other:?}"),
    }
    let (local_seq, remote_seq) = wait_for_video_frames(&engine, Duration::from_secs(20));
    assert!(local_seq > 0);
    assert!(remote_seq > 0);
}

#[test]
fn failed_dial_and_idle_hangup_emit_idle_call_state() {
    let engine = PjsipEngine::start(test_config(free_udp_port())).expect("start engine");

    engine
        .send(SipCommand::Dial {
            target_uri: "not-a-valid-sip-uri".to_string(),
            with_video: false,
        })
        .expect("send invalid dial");

    let deadline = Instant::now() + Duration::from_secs(5);
    let mut saw_error = false;
    let mut saw_idle = false;
    while !(saw_error && saw_idle) {
        let remaining = deadline.saturating_duration_since(Instant::now());
        assert!(
            !remaining.is_zero(),
            "timed out waiting for dial failure reset (saw_error={saw_error}, saw_idle={saw_idle})"
        );
        if let Some(event) = engine.recv_event_timeout(remaining.min(Duration::from_millis(100))) {
            match event {
                SipEvent::EngineError(_) => saw_error = true,
                SipEvent::CallStateChanged(None) => saw_idle = true,
                _ => {}
            }
        }
    }

    engine
        .send(SipCommand::HangupOrReject)
        .expect("send idle hangup");
    wait_event(&engine, Duration::from_secs(5), |event| {
        matches!(event, SipEvent::CallStateChanged(None))
    });
}

#[test]
fn tcp_transport_and_pai_display_name_sync() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind mock TCP UAS");
    let mock_port = listener.local_addr().expect("mock UAS addr").port();
    let server = thread::spawn(move || {
        let (mut stream, _) = listener.accept().expect("accept TCP INVITE");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("set read timeout");
        let mut buf = vec![0u8; 4096];
        let mut raw = String::new();
        while !raw.contains("\r\n\r\n") {
            let n = stream.read(&mut buf).expect("read INVITE bytes");
            assert!(n > 0, "unexpected EOF reading INVITE");
            raw.push_str(&String::from_utf8_lossy(&buf[..n]));
        }
        let header_value = |long: &str, short: &str| -> String {
            raw.lines()
                .find_map(|line| {
                    let (name, val) = line.split_once(':')?;
                    if name.trim().eq_ignore_ascii_case(long)
                        || (!short.is_empty() && name.trim().eq_ignore_ascii_case(short))
                    {
                        Some(val.trim().to_string())
                    } else {
                        None
                    }
                })
                .unwrap_or_default()
        };
        let via = header_value("Via", "v");
        let from = header_value("From", "f");
        let to = header_value("To", "t");
        let call_id = header_value("Call-ID", "i");
        let cseq = header_value("CSeq", "");
        let resp = format!(
            "SIP/2.0 180 Ringing\r\n\
Via: {via}\r\n\
From: {from}\r\n\
To: {to};tag=mock-uas\r\n\
Call-ID: {call_id}\r\n\
CSeq: {cseq}\r\n\
Contact: <sip:127.0.0.1:{mock_port};transport=tcp>\r\n\
P-Asserted-Identity: \"Bob PAI\" <sip:1002@127.0.0.1>\r\n\
Content-Length: 0\r\n\
\r\n"
        );
        stream.write_all(resp.as_bytes()).expect("write 180 Ringing");
        stream.flush().expect("flush 180 Ringing");
        thread::sleep(Duration::from_millis(200));
    });

    let mut cfg = test_config(free_udp_port());
    cfg.transport = SipTransport::Tcp;
    let engine = PjsipEngine::start(cfg).expect("start TCP engine");
    engine
        .send(SipCommand::Dial {
            target_uri: format!("sip:1002@127.0.0.1:{mock_port}"),
            with_video: false,
        })
        .expect("send TCP dial");

    let event = wait_event(&engine, Duration::from_secs(10), |ev| {
        matches!(
            ev,
            SipEvent::CallStateChanged(Some(call))
                if call.phase == CallPhase::Ringing && call.peer_uri.contains("Bob PAI")
        )
    });
    assert!(matches!(
        event,
        SipEvent::CallStateChanged(Some(call)) if call.peer_uri.contains("Bob PAI")
    ));
    let _ = engine.send(SipCommand::HangupOrReject);
    drop(engine);
    server.join().expect("mock UAS thread");
}
