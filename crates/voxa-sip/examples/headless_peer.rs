use std::env;
use std::io::{self, Write};
use std::process::ExitCode;
use std::time::{Duration, Instant};

use voxa_core::{
    AccountConfig, CallPhase, Config, FrameSlot, MediaConfig, NatConfig, SipBackend, SipCommand,
    SipEvent, SipTransport,
};
use voxa_sip::PjsipEngine;

struct PeerArgs {
    port: u16,
    peer_uri: Option<String>,
    mode: String,
    display_name: String,
    transport: SipTransport,
    timeout_secs: u64,
}

fn parse_args() -> Result<PeerArgs, String> {
    let mut port = env::var("VOXA_PEER_PORT").ok();
    let mut peer_uri = env::var("VOXA_PEER_URI").ok();
    let mut mode = env::var("VOXA_PEER_MODE").ok();
    let mut display_name = env::var("VOXA_PEER_NAME").ok();
    let mut transport = env::var("VOXA_PEER_TRANSPORT").ok();
    let mut timeout_secs = env::var("VOXA_PEER_TIMEOUT_SECS").ok();

    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        let (key, inline_value) = match arg.split_once('=') {
            Some((key, value)) => (key.to_string(), Some(value.to_string())),
            None => (arg, None),
        };
        let mut take_value = |name: &str| -> Result<String, String> {
            if let Some(value) = inline_value.clone() {
                return Ok(value);
            }
            args.next()
                .ok_or_else(|| format!("missing value for {name}"))
        };
        match key.as_str() {
            "--port" => port = Some(take_value("--port")?),
            "--peer" => peer_uri = Some(take_value("--peer")?),
            "--mode" => mode = Some(take_value("--mode")?),
            "--name" | "--display-name" => display_name = Some(take_value("--display-name")?),
            "--transport" => transport = Some(take_value("--transport")?),
            "--timeout-secs" => timeout_secs = Some(take_value("--timeout-secs")?),
            "--help" | "-h" => {
                return Err(
                    "usage: headless_peer --port <udp-port> [--peer <uri>] [--mode <mode>] \
[--display-name <name>] [--transport auto|udp|tcp] [--timeout-secs <secs>]"
                        .to_string(),
                );
            }
            other => return Err(format!("unknown argument: {other}")),
        }
    }

    let port = port
        .ok_or_else(|| "missing --port (or VOXA_PEER_PORT)".to_string())?
        .parse::<u16>()
        .map_err(|err| format!("invalid port: {err}"))?;
    let timeout_secs = timeout_secs
        .as_deref()
        .unwrap_or("60")
        .parse::<u64>()
        .map_err(|err| format!("invalid timeout: {err}"))?;

    let transport = match transport.as_deref().unwrap_or("auto") {
        "auto" => SipTransport::Auto,
        "udp" => SipTransport::Udp,
        "tcp" => SipTransport::Tcp,
        other => return Err(format!("invalid transport: {other} (expected auto|udp|tcp)")),
    };

    Ok(PeerArgs {
        port,
        peer_uri: peer_uri.filter(|value| !value.is_empty()),
        mode: mode.unwrap_or_else(|| "echo_answer_video".to_string()),
        display_name: display_name.unwrap_or_else(|| "voxa-peer".to_string()),
        transport,
        timeout_secs,
    })
}

fn say(args: std::fmt::Arguments<'_>) {
    let stdout = io::stdout();
    let mut out = stdout.lock();
    let _ = writeln!(out, "{args}");
    let _ = out.flush();
}

macro_rules! say {
    ($($arg:tt)*) => { say(format_args!($($arg)*)) };
}

fn slot_has_nonempty_rgb(slot: &FrameSlot) -> bool {
    if slot.latest_seq() == 0 {
        return false;
    }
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

fn main() -> ExitCode {
    let args = match parse_args() {
        Ok(args) => args,
        Err(message) => {
            eprintln!("{message}");
            return ExitCode::from(2);
        }
    };

    let config = Config {
        display_name: args.display_name,
        bind_port: args.port,
        transport: args.transport,
        account: AccountConfig::direct(),
        media: MediaConfig {
            null_audio: true,
            colorbar_video: true,
            video_enabled: true,
        },
        nat: NatConfig::default(),
    };
    let engine = match PjsipEngine::start(config) {
        Ok(engine) => engine,
        Err(err) => {
            eprintln!("INIT_FAILED {err}");
            return ExitCode::from(3);
        }
    };

    say!("LOCAL_URI {}", engine.local_uri());
    say!("READY mode={}", args.mode);

    let mode = args.mode.as_str();
    let answer_audio_only = mode == "answer_audio_only";
    let answer_force_video = mode == "answer_force_video";
    let auto_answer = answer_audio_only
        || answer_force_video
        || matches!(
            mode,
            "echo_answer_video" | "answer_hold_video" | "answer_video"
        );
    let expect_486 = mode == "dial_expect_486";

    if expect_486 {
        let Some(peer_uri) = args.peer_uri.clone() else {
            eprintln!("dial_expect_486 requires --peer");
            return ExitCode::from(2);
        };
        match engine.send(SipCommand::Dial {
            target_uri: peer_uri.clone(),
            with_video: false,
        }) {
            Ok(()) => say!("DIAL_SENT {peer_uri}"),
            Err(err) => {
                say!("DIAL_SEND_ERROR {err}");
                return ExitCode::from(4);
            }
        }
    }

    let deadline = Instant::now() + Duration::from_secs(args.timeout_secs);
    let mut call_confirmed = false;
    let mut current_has_video = false;
    let mut video_reported = false;

    loop {
        if Instant::now() >= deadline {
            say!("TIMEOUT");
            return ExitCode::from(5);
        }

        let event = engine.recv_event_timeout(Duration::from_millis(50));
        if let Some(event) = event {
            match event {
                SipEvent::RegistrationChanged(state) => say!("REG_STATE {state:?}"),
                SipEvent::IncomingCall {
                    peer_uri,
                    offer_has_video,
                } => {
                    say!("INCOMING_CALL {peer_uri} {offer_has_video}");
                    if auto_answer {
                        let accept_video =
                            answer_force_video || (!answer_audio_only && offer_has_video);
                        match engine.send(SipCommand::AcceptIncoming {
                            with_video: accept_video,
                        }) {
                            Ok(()) => say!("ACCEPT_SENT {accept_video}"),
                            Err(err) => say!("ACCEPT_ERROR {err}"),
                        }
                    }
                }
                SipEvent::CallStateChanged(Some(call)) => {
                    say!(
                        "CALL_STATE {:?} peer={} video={} mic_muted={} camera={}",
                        call.phase,
                        call.peer_uri,
                        call.has_video,
                        call.mic_muted,
                        call.camera_enabled
                    );
                    match call.phase {
                        CallPhase::Confirmed => {
                            call_confirmed = true;
                            current_has_video = call.has_video;
                            video_reported = false;
                            say!("CALL_CONFIRMED {}", call.peer_uri);
                            say!("CALL_CONFIRMED_VIDEO {}", call.has_video);
                            say!(
                                "LOCAL_VIDEO_CLEARED {}",
                                slot_cleared(&engine.local_video())
                            );
                        }
                        CallPhase::Dialing | CallPhase::Ringing => {
                            call_confirmed = false;
                            current_has_video = call.has_video;
                        }
                    }
                }
                SipEvent::CallStateChanged(None) => {
                    call_confirmed = false;
                    say!("CALL_STATE idle");
                }
                SipEvent::CallEnded {
                    peer_uri,
                    status_code,
                    reason,
                } => {
                    call_confirmed = false;
                    video_reported = false;
                    say!("CALL_ENDED {status_code} {reason} {peer_uri}");
                    let local_cleared = slot_cleared(&engine.local_video());
                    let remote_cleared = slot_cleared(&engine.remote_video());
                    say!("FRAMES_CLEARED {local_cleared} {remote_cleared}");
                    if expect_486 {
                        if status_code == 486 {
                            say!("DIAL_486");
                            return ExitCode::SUCCESS;
                        }
                        say!("DIAL_UNEXPECTED {status_code}");
                        return ExitCode::from(4);
                    }
                }
                SipEvent::BusyRejectedIncoming { peer_uri } => {
                    say!("BUSY_REJECTED {peer_uri}");
                }
                SipEvent::MessageReceived { peer_uri, markdown } => {
                    say!("MESSAGE_RECEIVED {peer_uri} {markdown}");
                }
                SipEvent::MessageDeliveryResult {
                    target_uri,
                    ok,
                    status_code,
                    reason,
                } => {
                    say!(
                        "MESSAGE_STATUS ok={ok} code={status_code} target={target_uri} reason={reason}"
                    );
                }
                SipEvent::EngineError(message) => {
                    say!("ENGINE_ERROR {message}");
                }
            }
        }

        if call_confirmed && current_has_video && !video_reported {
            let local_video = engine.local_video();
            let remote_video = engine.remote_video();
            let local_seq = local_video.latest_seq();
            let remote_seq = remote_video.latest_seq();
            if local_seq > 0
                && remote_seq > 0
                && slot_has_nonempty_rgb(&local_video)
                && slot_has_nonempty_rgb(&remote_video)
            {
                video_reported = true;
                say!("VIDEO_READY local={local_seq} remote={remote_seq} rgb=true");
            }
        }
    }
}
