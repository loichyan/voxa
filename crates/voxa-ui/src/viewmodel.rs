use std::collections::{BTreeMap, HashSet};

use slint::StyledText;
use voxa_core::contracts::{
    ActiveCall, CallDirection, CallPhase, ChatMessage, ChatSender, RegistrationState,
    SessionSnapshot,
};
use voxa_core::uri::{format_peer_address, peer_uri_user};

use crate::{ChatMessageView, PeerRow};

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PeerLabel {
    pub title: String,
    pub subtitle: String,
}

pub(crate) const INVALID_PORT_MESSAGE: &str = "绑定端口必须是 1-65535 的整数";

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct RegistrationDisplay {
    pub label: String,
    pub tone: &'static str,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CallViewState {
    Idle,
    Incoming,
    Active,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct CallDisplay {
    pub state: CallViewState,
    pub phase_label: String,
    pub peer_uri: String,
    pub peer_title: String,
    pub peer_subtitle: String,
    pub has_video: bool,
    pub mic_muted: bool,
    pub camera_enabled: bool,
}

pub(crate) fn peer_label(peer_uri: &str, peer_names: &BTreeMap<String, String>) -> PeerLabel {
    let address = format_peer_address(peer_uri);
    if let Some(name) = peer_names
        .get(peer_uri)
        .map(|name| name.trim())
        .filter(|name| !name.is_empty())
    {
        return PeerLabel {
            title: name.to_string(),
            subtitle: if name == address {
                String::new()
            } else {
                address
            },
        };
    }

    if let Some(user) = peer_uri_user(peer_uri) {
        return PeerLabel {
            title: user.to_string(),
            subtitle: if user == address {
                String::new()
            } else {
                address
            },
        };
    }

    PeerLabel {
        title: address,
        subtitle: String::new(),
    }
}

pub(crate) fn parse_port(input: &str) -> Result<u16, String> {
    match input.trim().parse::<u16>() {
        Ok(port) if port > 0 => Ok(port),
        _ => Err(INVALID_PORT_MESSAGE.to_string()),
    }
}

pub(crate) fn markdown_to_styled(markdown: &str) -> StyledText {
    StyledText::from_markdown(markdown).unwrap_or_else(|_| StyledText::from_plain_text(markdown))
}

pub(crate) fn format_timestamp(epoch_sec: u64) -> String {
    let seconds_of_day = epoch_sec % 86_400;
    let hours = seconds_of_day / 3_600;
    let minutes = (seconds_of_day % 3_600) / 60;
    format!("{hours:02}:{minutes:02}")
}

pub(crate) fn registration_display(state: &RegistrationState) -> RegistrationDisplay {
    match state {
        RegistrationState::Disabled => RegistrationDisplay {
            label: "直连".to_string(),
            tone: "idle",
        },
        RegistrationState::Registering => RegistrationDisplay {
            label: "注册中...".to_string(),
            tone: "info",
        },
        RegistrationState::Registered => RegistrationDisplay {
            label: "已注册".to_string(),
            tone: "ok",
        },
        RegistrationState::Failed { code, reason } => RegistrationDisplay {
            label: if reason.trim().is_empty() {
                format!("注册失败（{code}）")
            } else {
                format!("注册失败（{code}）：{}", reason.trim())
            },
            tone: "error",
        },
    }
}

pub(crate) fn call_display(
    call: Option<&ActiveCall>,
    peer_names: &BTreeMap<String, String>,
) -> CallDisplay {
    let Some(call) = call else {
        return CallDisplay {
            state: CallViewState::Idle,
            phase_label: "等待拨号或来电".to_string(),
            peer_uri: String::new(),
            peer_title: String::new(),
            peer_subtitle: String::new(),
            has_video: false,
            mic_muted: false,
            camera_enabled: false,
        };
    };

    let state = if call.direction == CallDirection::Incoming && call.phase == CallPhase::Ringing {
        CallViewState::Incoming
    } else {
        CallViewState::Active
    };

    let phase_label = match (call.direction, call.phase) {
        (CallDirection::Outgoing, CallPhase::Dialing) => "拨号中...",
        (CallDirection::Outgoing, CallPhase::Ringing) => "对方振铃中...",
        (CallDirection::Incoming, CallPhase::Ringing) => "来电振铃",
        (CallDirection::Incoming, CallPhase::Dialing) => "来电",
        (_, CallPhase::Confirmed) => "通话中",
    };

    let label = peer_label(&call.peer_uri, peer_names);
    CallDisplay {
        state,
        phase_label: phase_label.to_string(),
        peer_uri: call.peer_uri.clone(),
        peer_title: label.title,
        peer_subtitle: label.subtitle,
        has_video: call.has_video,
        mic_muted: call.mic_muted,
        camera_enabled: call.camera_enabled,
    }
}

pub(crate) fn peer_rows(snapshot: &SessionSnapshot) -> Vec<PeerRow> {
    let mut seen = HashSet::new();
    snapshot
        .peers
        .iter()
        .filter(|uri| seen.insert((*uri).clone()))
        .map(|uri| {
            let label = peer_label(uri, &snapshot.peer_names);
            let address = format_peer_address(uri);
            let edit_target = if address.is_empty() {
                uri.clone()
            } else {
                format!("sip:{address}")
            };
            let name = snapshot.peer_names.get(uri).cloned().unwrap_or_default();
            PeerRow {
                uri: uri.clone().into(),
                name: name.into(),
                edit_target: edit_target.into(),
                title: label.title.into(),
                subtitle: label.subtitle.into(),
                selected: snapshot.selected_peer.as_deref() == Some(uri.as_str()),
            }
        })
        .collect()
}

pub(crate) fn chat_message_view(message: &ChatMessage) -> ChatMessageView {
    let (sender, is_local) = match message.sender {
        ChatSender::Local => ("我", true),
        ChatSender::Remote => ("对方", false),
    };

    ChatMessageView {
        sender: sender.into(),
        timestamp: format_timestamp(message.timestamp_epoch_sec).into(),
        body: markdown_to_styled(&message.markdown),
        delivery_error: message.delivery_error.clone().unwrap_or_default().into(),
        is_local,
    }
}

pub(crate) fn messages_for_selected_peer(snapshot: &SessionSnapshot) -> Vec<ChatMessageView> {
    let Some(peer) = snapshot.selected_peer.as_deref() else {
        return Vec::new();
    };
    let Some(conversation) = snapshot.conversations.get(peer) else {
        return Vec::new();
    };

    conversation
        .iter()
        .filter(|message| message.peer_uri == peer)
        .map(chat_message_view)
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use voxa_core::contracts::Config;

    use super::*;

    fn snapshot_with_messages() -> SessionSnapshot {
        let mut conversations = BTreeMap::new();
        conversations.insert(
            "1001".to_string(),
            vec![
                ChatMessage {
                    id: 1,
                    peer_uri: "1001".to_string(),
                    sender: ChatSender::Local,
                    markdown: "**hello**".to_string(),
                    timestamp_epoch_sec: 3_661,
                    delivery_error: None,
                },
                ChatMessage {
                    id: 2,
                    peer_uri: "1001".to_string(),
                    sender: ChatSender::Remote,
                    markdown: "*reply*".to_string(),
                    timestamp_epoch_sec: 7_320,
                    delivery_error: Some("503 busy".to_string()),
                },
                ChatMessage {
                    id: 3,
                    peer_uri: "9999".to_string(),
                    sender: ChatSender::Remote,
                    markdown: "stale".to_string(),
                    timestamp_epoch_sec: 0,
                    delivery_error: None,
                },
            ],
        );
        conversations.insert(
            "1002".to_string(),
            vec![ChatMessage {
                id: 4,
                peer_uri: "1002".to_string(),
                sender: ChatSender::Remote,
                markdown: "other peer".to_string(),
                timestamp_epoch_sec: 60,
                delivery_error: None,
            }],
        );

        SessionSnapshot {
            config: Config::default(),
            local_uri: "sip:alice@192.168.1.10:5060".to_string(),
            registration: RegistrationState::Disabled,
            active_call: None,
            selected_peer: Some("1001".to_string()),
            peers: vec!["1001".to_string(), "1002".to_string()],
            peer_names: BTreeMap::new(),
            conversations,
            status_banner: None,
        }
    }

    #[test]
    fn markdown_converts_and_falls_back_to_plain_text() {
        let supported = "**bold** and `code`";
        assert_eq!(
            markdown_to_styled(supported),
            StyledText::from_markdown(supported).unwrap()
        );

        let unsupported = "# heading";
        assert!(StyledText::from_markdown(unsupported).is_err());
        assert_eq!(
            markdown_to_styled(unsupported),
            StyledText::from_plain_text(unsupported)
        );
    }

    #[test]
    fn timestamps_format_as_short_utc_hh_mm() {
        let cases = [
            (0, "00:00"),
            (59, "00:00"),
            (3_600, "01:00"),
            (3_661, "01:01"),
            (86_399, "23:59"),
            (90_120, "01:02"),
        ];
        for (epoch, expected) in cases {
            assert_eq!(format_timestamp(epoch), expected, "epoch {epoch}");
        }
    }

    #[test]
    fn port_parsing_accepts_only_nonzero_u16() {
        let valid = [("5060", 5060), (" 65535 ", 65535), ("1", 1)];
        for (input, expected) in valid {
            assert_eq!(parse_port(input), Ok(expected), "input {input:?}");
        }

        for input in ["", "   ", "0", "65536", "-1", "5060x", "abc"] {
            assert!(parse_port(input).is_err(), "input {input:?} should fail");
        }
    }

    #[test]
    fn peer_rows_highlight_selected_peer_and_format_labels() {
        let mut snapshot = snapshot_with_messages();
        snapshot.peers = vec![
            "sip:172.30.0.233:5060".to_string(),
            "sip:172.30.0.234:5062".to_string(),
            "sip:172.30.0.235:5060".to_string(),
            "sip:1001@pbx:5060".to_string(),
        ];
        snapshot
            .peer_names
            .insert("sip:172.30.0.233:5060".to_string(), "Bob".to_string());
        snapshot
            .peer_names
            .insert("sip:172.30.0.234:5062".to_string(), "Carol".to_string());
        snapshot.selected_peer = Some("sip:172.30.0.233:5060".to_string());

        let rows = peer_rows(&snapshot);
        assert_eq!(rows.len(), 4);

        assert_eq!(rows[0].uri, "sip:172.30.0.233:5060");
        assert_eq!(rows[0].name, "Bob");
        assert_eq!(rows[0].edit_target, "sip:172.30.0.233");
        assert_eq!(rows[0].title, "Bob");
        assert_eq!(rows[0].subtitle, "172.30.0.233");
        assert!(rows[0].selected);

        assert_eq!(rows[1].uri, "sip:172.30.0.234:5062");
        assert_eq!(rows[1].name, "Carol");
        assert_eq!(rows[1].edit_target, "sip:172.30.0.234:5062");
        assert_eq!(rows[1].title, "Carol");
        assert_eq!(rows[1].subtitle, "172.30.0.234:5062");
        assert!(!rows[1].selected);

        assert_eq!(rows[2].uri, "sip:172.30.0.235:5060");
        assert_eq!(rows[2].name, "");
        assert_eq!(rows[2].edit_target, "sip:172.30.0.235");
        assert_eq!(rows[2].title, "172.30.0.235");
        assert_eq!(rows[2].subtitle, "");
        assert!(!rows[2].selected);

        assert_eq!(rows[3].uri, "sip:1001@pbx:5060");
        assert_eq!(rows[3].name, "");
        assert_eq!(rows[3].edit_target, "sip:1001@pbx");
        assert_eq!(rows[3].title, "1001");
        assert_eq!(rows[3].subtitle, "1001@pbx");
        assert!(!rows[3].selected);
    }

    #[test]
    fn messages_filter_by_selected_peer() {
        let snapshot = snapshot_with_messages();
        let messages = messages_for_selected_peer(&snapshot);
        assert_eq!(messages.len(), 2);
        assert_eq!(messages[0].sender, "我");
        assert_eq!(messages[0].timestamp, "01:01");
        assert_eq!(
            messages[0].body,
            StyledText::from_markdown("**hello**").unwrap()
        );
        assert_eq!(messages[0].delivery_error, "");
        assert!(messages[0].is_local);
        assert_eq!(messages[1].sender, "对方");
        assert_eq!(messages[1].timestamp, "02:02");
        assert_eq!(
            messages[1].body,
            StyledText::from_markdown("*reply*").unwrap()
        );
        assert_eq!(messages[1].delivery_error, "503 busy");
        assert!(!messages[1].is_local);

        let mut no_selection = snapshot.clone();
        no_selection.selected_peer = None;
        assert!(messages_for_selected_peer(&no_selection).is_empty());
    }

    #[test]
    fn registration_states_map_to_labels_and_tones() {
        let cases = [
            (RegistrationState::Disabled, "直连", "idle"),
            (RegistrationState::Registering, "注册中...", "info"),
            (RegistrationState::Registered, "已注册", "ok"),
        ];
        for (state, label, tone) in cases {
            let display = registration_display(&state);
            assert_eq!(display.label, label);
            assert_eq!(display.tone, tone);
        }

        let failed = registration_display(&RegistrationState::Failed {
            code: 401,
            reason: "Unauthorized".to_string(),
        });
        assert_eq!(failed.label, "注册失败（401）：Unauthorized");
        assert_eq!(failed.tone, "error");
    }

    #[test]
    fn active_call_maps_to_stage_state_and_phase_text() {
        let mut peer_names = BTreeMap::new();
        peer_names.insert("sip:bob@host:5060".to_string(), "Bob".to_string());

        let idle = call_display(None, &peer_names);
        assert_eq!(idle.state, CallViewState::Idle);
        assert_eq!(idle.phase_label, "等待拨号或来电");

        let cases = [
            (
                CallDirection::Incoming,
                CallPhase::Ringing,
                CallViewState::Incoming,
                "来电振铃",
            ),
            (
                CallDirection::Outgoing,
                CallPhase::Dialing,
                CallViewState::Active,
                "拨号中...",
            ),
            (
                CallDirection::Outgoing,
                CallPhase::Ringing,
                CallViewState::Active,
                "对方振铃中...",
            ),
            (
                CallDirection::Outgoing,
                CallPhase::Confirmed,
                CallViewState::Active,
                "通话中",
            ),
            (
                CallDirection::Incoming,
                CallPhase::Confirmed,
                CallViewState::Active,
                "通话中",
            ),
        ];
        for (direction, phase, expected_state, expected_label) in cases {
            let call = ActiveCall {
                peer_uri: "sip:bob@host:5060".to_string(),
                direction,
                phase,
                has_video: true,
                mic_muted: true,
                camera_enabled: false,
            };
            let display = call_display(Some(&call), &peer_names);
            assert_eq!(display.state, expected_state);
            assert_eq!(display.phase_label, expected_label);
            assert_eq!(display.peer_uri, "sip:bob@host:5060");
            assert_eq!(display.peer_title, "Bob");
            assert_eq!(display.peer_subtitle, "bob@host");
            assert!(display.has_video);
            assert!(display.mic_muted);
            assert!(!display.camera_enabled);
        }
    }
}
