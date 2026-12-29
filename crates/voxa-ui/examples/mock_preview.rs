use std::collections::BTreeMap;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use crossbeam_channel::{Receiver, RecvTimeoutError, Sender, unbounded};
use voxa_core::contracts::{
    ActiveCall, CallDirection, CallPhase, ChatMessage, ChatSender, Config, RegistrationState,
    SessionSnapshot, UiIntent, UiViewUpdate,
};
use voxa_core::frame::FrameSlot;
use voxa_ui::{UiChannels, run_ui};

const FRAME_INTERVAL: Duration = Duration::from_millis(33);
const FRAME_WIDTH: usize = 320;
const FRAME_HEIGHT: usize = 180;

fn main() {
    let (intent_tx, intent_rx) = unbounded::<UiIntent>();
    let (state_tx, state_rx) = unbounded::<UiViewUpdate>();
    let local_video = FrameSlot::new();
    let remote_video = FrameSlot::new();

    let backend_local = Arc::clone(&local_video);
    let backend_remote = Arc::clone(&remote_video);
    let backend = thread::spawn(move || {
        run_mock_backend(intent_rx, state_tx, backend_local, backend_remote);
    });

    let channels = UiChannels {
        intent_tx,
        state_rx,
        local_video,
        remote_video,
    };
    let ui_result = run_ui(channels);
    let _ = backend.join();

    if let Err(error) = ui_result {
        eprintln!("mock_preview UI error: {error}");
        std::process::exit(1);
    }
}

fn run_mock_backend(
    intent_rx: Receiver<UiIntent>,
    state_tx: Sender<UiViewUpdate>,
    local_video: Arc<FrameSlot>,
    remote_video: Arc<FrameSlot>,
) {
    let initial = Config {
        display_name: "Alice".to_string(),
        ..Config::default()
    };
    let mut snapshot = initial_snapshot(&initial);
    let mut next_message_id = 10u64;
    let mut video_active = false;
    let mut frame_index = 0u64;
    let mut last_frame_at = Instant::now();

    if state_tx
        .send(UiViewUpdate::ShowOnboarding {
            initial,
            error: None,
        })
        .is_err()
    {
        return;
    }

    loop {
        if video_active && last_frame_at.elapsed() >= FRAME_INTERVAL {
            push_colorbar_frame(&local_video, frame_index);
            push_colorbar_frame(&remote_video, frame_index + 3);
            frame_index = frame_index.wrapping_add(1);
            last_frame_at = Instant::now();
        }

        let timeout = if video_active {
            Duration::from_millis(5)
        } else {
            Duration::from_millis(50)
        };
        let intent = match intent_rx.recv_timeout(timeout) {
            Ok(intent) => intent,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        };

        match intent {
            UiIntent::SubmitConfig(config) => {
                snapshot.config = config;
                refresh_identity(&mut snapshot);
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::OpenSettings | UiIntent::CloseSettings => {}
            UiIntent::SelectPeer(peer) => {
                if !snapshot.peers.iter().any(|known| known == &peer) {
                    snapshot.peers.push(peer.clone());
                }
                snapshot.selected_peer = Some(peer);
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::AddPeer { target, name } => {
                let uri = match voxa_core::uri::normalize_target_uri(&target, &snapshot.config) {
                    Ok(normalized) => voxa_core::uri::canonical_peer_key(&normalized),
                    Err(err) => {
                        snapshot.status_banner = Some(err.to_string());
                        if !send_snapshot(&state_tx, &snapshot) {
                            break;
                        }
                        continue;
                    }
                };
                if !snapshot.peers.iter().any(|known| known == &uri) {
                    snapshot.peers.push(uri.clone());
                }
                if let Some(name) = name.filter(|n| !n.trim().is_empty()) {
                    snapshot.peer_names.insert(uri.clone(), name);
                }
                snapshot.selected_peer = Some(uri);
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::UpdatePeer {
                original_uri,
                target,
                name,
            } => {
                let old_uri = voxa_core::uri::canonical_peer_key(&original_uri);
                let new_uri = match voxa_core::uri::normalize_target_uri(&target, &snapshot.config) {
                    Ok(normalized) => voxa_core::uri::canonical_peer_key(&normalized),
                    Err(err) => {
                        snapshot.status_banner = Some(err.to_string());
                        if !send_snapshot(&state_tx, &snapshot) {
                            break;
                        }
                        continue;
                    }
                };
                let cleaned_name = name
                    .map(|n| n.trim().to_string())
                    .filter(|n| !n.is_empty());

                if new_uri != old_uri {
                    if snapshot.peers.iter().any(|known| known == &new_uri) {
                        snapshot.peers.retain(|known| known != &old_uri);
                    } else if let Some(slot) =
                        snapshot.peers.iter_mut().find(|known| **known == old_uri)
                    {
                        *slot = new_uri.clone();
                    } else {
                        snapshot.peers.push(new_uri.clone());
                    }
                    if let Some(old_conv) = snapshot.conversations.remove(&old_uri) {
                        let target_conv =
                            snapshot.conversations.entry(new_uri.clone()).or_default();
                        for mut msg in old_conv {
                            msg.peer_uri = new_uri.clone();
                            target_conv.push(msg);
                        }
                        target_conv.sort_by_key(|m| m.id);
                    }
                }
                snapshot.peer_names.remove(&old_uri);
                match cleaned_name {
                    Some(n) => {
                        snapshot.peer_names.insert(new_uri.clone(), n);
                    }
                    None => {
                        snapshot.peer_names.remove(&new_uri);
                    }
                }
                snapshot.selected_peer = Some(new_uri);
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::RemovePeer(target) => {
                let uri = voxa_core::uri::canonical_peer_key(&target);
                snapshot.peers.retain(|known| known != &uri);
                snapshot.peer_names.remove(&uri);
                snapshot.conversations.remove(&uri);
                if snapshot.selected_peer.as_deref() == Some(uri.as_str()) {
                    snapshot.selected_peer = snapshot.peers.first().cloned();
                }
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::Dial { target, with_video } => {
                snapshot.active_call = Some(ActiveCall {
                    peer_uri: target,
                    direction: CallDirection::Outgoing,
                    phase: CallPhase::Confirmed,
                    has_video: with_video,
                    mic_muted: false,
                    camera_enabled: with_video,
                });
                video_active = with_video;
                if with_video {
                    last_frame_at = Instant::now() - FRAME_INTERVAL;
                    push_colorbar_frame(&local_video, frame_index);
                    push_colorbar_frame(&remote_video, frame_index + 3);
                    frame_index = frame_index.wrapping_add(1);
                } else {
                    local_video.clear();
                    remote_video.clear();
                }
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::AcceptIncoming { with_video } => {
                let effective_video = if let Some(call) = snapshot.active_call.as_mut() {
                    let effective = with_video && call.has_video;
                    call.phase = CallPhase::Confirmed;
                    call.has_video = effective;
                    call.camera_enabled = effective;
                    effective
                } else {
                    false
                };
                video_active = effective_video;
                if effective_video {
                    last_frame_at = Instant::now() - FRAME_INTERVAL;
                } else {
                    local_video.clear();
                    remote_video.clear();
                }
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::HangupOrReject => {
                video_active = false;
                local_video.clear();
                remote_video.clear();
                snapshot.active_call = None;
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::SetMicMuted(muted) => {
                if let Some(call) = snapshot.active_call.as_mut() {
                    call.mic_muted = muted;
                }
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::SetCameraEnabled(enabled) => {
                if let Some(call) = snapshot.active_call.as_mut() {
                    call.camera_enabled = enabled;
                }
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::SendChat { target, markdown } => {
                let timestamp = unix_epoch_secs();
                next_message_id += 1;
                snapshot
                    .conversations
                    .entry(target.clone())
                    .or_default()
                    .push(ChatMessage {
                        id: next_message_id,
                        peer_uri: target.clone(),
                        sender: ChatSender::Local,
                        markdown: markdown.clone(),
                        timestamp_epoch_sec: timestamp,
                        delivery_error: None,
                    });

                next_message_id += 1;
                let reply = format!(
                    "**收到！** 这是模拟后端的 Markdown 回复：\n\n- 原文长度：`{}` 字符\n- 状态：*已送达*\n\n[Slint 文档](https://slint.dev)",
                    markdown.chars().count()
                );
                snapshot
                    .conversations
                    .entry(target.clone())
                    .or_default()
                    .push(ChatMessage {
                        id: next_message_id,
                        peer_uri: target,
                        sender: ChatSender::Remote,
                        markdown: reply,
                        timestamp_epoch_sec: timestamp,
                        delivery_error: None,
                    });
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::DismissBanner => {
                snapshot.status_banner = None;
                if !send_snapshot(&state_tx, &snapshot) {
                    break;
                }
            }
            UiIntent::Quit => break,
        }
    }

    local_video.clear();
    remote_video.clear();
}

fn initial_snapshot(config: &Config) -> SessionSnapshot {
    let bob = "sip:172.30.0.233:5060".to_string();
    let carol = "sip:172.30.0.234:5062".to_string();
    let unnamed = "sip:172.30.0.235:5060".to_string();

    let mut conversations = BTreeMap::new();
    conversations.insert(
        bob.clone(),
        vec![
            ChatMessage {
                id: 1,
                peer_uri: bob.clone(),
                sender: ChatSender::Remote,
                markdown: "你好！这是包含 **粗体**、*斜体*、`行内代码` 的 Markdown 消息。\n\n- 第一项\n- 第二项\n\n[Slint 官网](https://slint.dev)".to_string(),
                timestamp_epoch_sec: 1_735_689_600,
                delivery_error: None,
            },
            ChatMessage {
                id: 2,
                peer_uri: bob.clone(),
                sender: ChatSender::Local,
                markdown: "收到，**Markdown** 渲染正常。".to_string(),
                timestamp_epoch_sec: 1_735_689_660,
                delivery_error: None,
            },
        ],
    );
    conversations.insert(
        carol.clone(),
        vec![ChatMessage {
            id: 3,
            peer_uri: carol.clone(),
            sender: ChatSender::Remote,
            markdown: "*第二条会话* 的消息。".to_string(),
            timestamp_epoch_sec: 1_735_689_720,
            delivery_error: None,
        }],
    );

    let mut peer_names = BTreeMap::new();
    peer_names.insert(bob.clone(), "Bob".to_string());
    peer_names.insert(carol.clone(), "Carol".to_string());

    let mut snapshot = SessionSnapshot {
        config: config.clone(),
        local_uri: String::new(),
        registration: RegistrationState::Disabled,
        active_call: None,
        selected_peer: Some(bob.clone()),
        peers: vec![bob, carol, unnamed],
        peer_names,
        conversations,
        status_banner: Some("模拟后端：点击“视频”拨号可预览 30fps 彩条画面。".to_string()),
    };
    refresh_identity(&mut snapshot);
    snapshot
}

fn refresh_identity(snapshot: &mut SessionSnapshot) {
    snapshot.local_uri = if snapshot.config.account.is_registrar() {
        format!(
            "sip:{}@{}",
            snapshot.config.account.username, snapshot.config.account.domain
        )
    } else {
        format!("sip:192.168.1.20:{}", snapshot.config.bind_port)
    };
    snapshot.registration = if snapshot.config.account.is_registrar() {
        RegistrationState::Registered
    } else {
        RegistrationState::Disabled
    };
}

fn send_snapshot(state_tx: &Sender<UiViewUpdate>, snapshot: &SessionSnapshot) -> bool {
    state_tx
        .send(UiViewUpdate::SyncSession(snapshot.clone()))
        .is_ok()
}

fn unix_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs())
        .unwrap_or(0)
}

fn push_colorbar_frame(slot: &FrameSlot, frame_index: u64) {
    let palette = [
        (255, 255, 255),
        (255, 255, 0),
        (0, 255, 255),
        (0, 255, 0),
        (255, 0, 255),
        (255, 0, 0),
        (0, 0, 255),
        (16, 16, 16),
    ];
    let yuv_palette = palette.map(|(r, g, b)| rgb_to_yuv(r, g, b));

    let chroma_width = FRAME_WIDTH / 2;
    let chroma_height = FRAME_HEIGHT / 2;
    let mut y_plane = vec![16u8; FRAME_WIDTH * FRAME_HEIGHT];
    let mut u_plane = vec![128u8; chroma_width * chroma_height];
    let mut v_plane = vec![128u8; chroma_width * chroma_height];

    let bar_width = FRAME_WIDTH / yuv_palette.len();
    let shift = (frame_index as usize * 3) % FRAME_WIDTH;
    for row in 0..FRAME_HEIGHT {
        for col in 0..FRAME_WIDTH {
            let shifted_col = (col + shift) % FRAME_WIDTH;
            let bar = (shifted_col / bar_width).min(yuv_palette.len() - 1);
            let (y, u, v) = yuv_palette[bar];
            y_plane[row * FRAME_WIDTH + col] = y;
            if row % 2 == 0 && col % 2 == 0 {
                let chroma_index = (row / 2) * chroma_width + (col / 2);
                u_plane[chroma_index] = u;
                v_plane[chroma_index] = v;
            }
        }
    }

    let _ = slot.push_i420(
        FRAME_WIDTH as u32,
        FRAME_HEIGHT as u32,
        &y_plane,
        &u_plane,
        &v_plane,
        FRAME_WIDTH,
        chroma_width,
        chroma_width,
    );
}

fn rgb_to_yuv(r: i32, g: i32, b: i32) -> (u8, u8, u8) {
    let y = 16 + (66 * r + 129 * g + 25 * b + 128) / 256;
    let u = 128 + (-38 * r - 74 * g + 112 * b + 128) / 256;
    let v = 128 + (112 * r - 94 * g - 18 * b + 128) / 256;
    (clamp_u8(y), clamp_u8(u), clamp_u8(v))
}

fn clamp_u8(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}
