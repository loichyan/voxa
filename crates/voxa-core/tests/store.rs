use voxa_core::store::SessionStore;
use voxa_core::{
    AccountConfig, ActiveCall, CallDirection, CallPhase, ChatSender, Config, ContactEntry,
    RegistrationState, SipCommand, SipEvent, UiIntent,
};

const LOCAL_URI: &str = "sip:local@127.0.0.1:5060";

fn direct_config() -> Config {
    Config::default()
}

fn registrar_config() -> Config {
    Config {
        account: AccountConfig::registrar("Example.COM", "alice", "secret"),
        ..Config::default()
    }
}

#[test]
fn initial_and_updated_registration_follow_account_mode() {
    let direct = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    assert_eq!(direct.snapshot().registration, RegistrationState::Disabled);

    let mut store = SessionStore::new(registrar_config(), LOCAL_URI.to_string());
    assert_eq!(
        store.snapshot().registration,
        RegistrationState::Registering
    );

    store.apply_sip_event(
        SipEvent::RegistrationChanged(RegistrationState::Registered),
        0,
    );
    assert_eq!(store.snapshot().registration, RegistrationState::Registered);

    store.set_config_and_local_uri(direct_config(), "sip:new@127.0.0.1:5060".to_string());
    let snapshot = store.snapshot();
    assert_eq!(snapshot.registration, RegistrationState::Disabled);
    assert_eq!(snapshot.local_uri, "sip:new@127.0.0.1:5060");
}

#[test]
fn incoming_call_flow_controls_media_and_rejects_when_idle() {
    let mut store = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    assert!(
        store
            .apply_ui_intent(UiIntent::HangupOrReject, 1)
            .is_empty()
    );
    assert!(
        store
            .apply_ui_intent(UiIntent::AcceptIncoming { with_video: true }, 1)
            .is_empty()
    );
    assert!(
        store
            .apply_ui_intent(UiIntent::SetMicMuted(true), 1)
            .is_empty()
    );

    store.apply_sip_event(
        SipEvent::IncomingCall {
            peer_uri: "\"Alice\" <sip:Alice@PBX>".to_string(),
            offer_has_video: true,
        },
        10,
    );
    let snapshot = store.snapshot();
    assert_eq!(snapshot.peers, vec!["sip:Alice@pbx:5060"]);
    assert_eq!(
        snapshot.selected_peer.as_deref(),
        Some("sip:Alice@pbx:5060")
    );
    assert_eq!(
        snapshot.peer_names.get("sip:Alice@pbx:5060").map(String::as_str),
        Some("Alice")
    );
    let call = snapshot
        .active_call
        .expect("incoming call should be active");
    assert_eq!(call.peer_uri, "sip:Alice@pbx:5060");
    assert_eq!(call.direction, CallDirection::Incoming);
    assert_eq!(call.phase, CallPhase::Ringing);
    assert!(call.has_video);
    assert!(call.camera_enabled);
    assert!(!call.mic_muted);

    assert_eq!(
        store.apply_ui_intent(UiIntent::AcceptIncoming { with_video: true }, 11),
        vec![SipCommand::AcceptIncoming { with_video: true }]
    );
    assert_eq!(
        store.apply_ui_intent(UiIntent::SetMicMuted(true), 12),
        vec![SipCommand::SetMicMuted(true)]
    );
    assert!(store.snapshot().active_call.unwrap().mic_muted);

    assert_eq!(
        store.apply_ui_intent(UiIntent::SetCameraEnabled(false), 13),
        vec![SipCommand::SetCameraEnabled(false)]
    );
    assert!(!store.snapshot().active_call.unwrap().camera_enabled);

    assert_eq!(
        store.apply_ui_intent(UiIntent::HangupOrReject, 14),
        vec![SipCommand::HangupOrReject]
    );

    store.apply_sip_event(
        SipEvent::CallStateChanged(Some(ActiveCall {
            peer_uri: "sip:Alice@PBX".to_string(),
            direction: CallDirection::Incoming,
            phase: CallPhase::Confirmed,
            has_video: true,
            mic_muted: true,
            camera_enabled: false,
        })),
        15,
    );
    assert_eq!(
        store.snapshot().active_call.unwrap().phase,
        CallPhase::Confirmed
    );

    store.apply_sip_event(
        SipEvent::CallEnded {
            peer_uri: "sip:Alice@pbx".to_string(),
            status_code: 200,
            reason: "OK".to_string(),
        },
        16,
    );
    let snapshot = store.snapshot();
    assert!(snapshot.active_call.is_none());
    assert!(snapshot.status_banner.is_none());
}

#[test]
fn outgoing_dial_normalizes_target_and_blocks_second_call() {
    let mut store = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    let commands = store.apply_ui_intent(
        UiIntent::Dial {
            target: "Alice@PBX:5060".to_string(),
            with_video: true,
        },
        20,
    );
    assert_eq!(
        commands,
        vec![SipCommand::Dial {
            target_uri: "sip:Alice@pbx".to_string(),
            with_video: true,
        }]
    );
    let snapshot = store.snapshot();
    assert_eq!(snapshot.peers, vec!["sip:Alice@pbx:5060"]);
    assert_eq!(
        snapshot.selected_peer.as_deref(),
        Some("sip:Alice@pbx:5060")
    );
    let call = snapshot.active_call.unwrap();
    assert_eq!(call.peer_uri, "sip:Alice@pbx:5060");
    assert_eq!(call.direction, CallDirection::Outgoing);
    assert_eq!(call.phase, CallPhase::Dialing);
    assert!(call.has_video);
    assert!(call.camera_enabled);

    let blocked = store.apply_ui_intent(
        UiIntent::Dial {
            target: "sip:bob@pbx".to_string(),
            with_video: false,
        },
        21,
    );
    assert!(blocked.is_empty());
    assert!(store.snapshot().status_banner.is_some());
    assert_eq!(
        store.snapshot().active_call.unwrap().peer_uri,
        "sip:Alice@pbx:5060"
    );

    let mut invalid_store = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    let commands = invalid_store.apply_ui_intent(
        UiIntent::Dial {
            target: "1001".to_string(),
            with_video: false,
        },
        22,
    );
    assert!(commands.is_empty());
    assert!(invalid_store.snapshot().active_call.is_none());
    assert!(invalid_store.snapshot().status_banner.is_some());
}

#[test]
fn busy_rejection_preserves_active_call() {
    let mut store = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    store.apply_sip_event(
        SipEvent::IncomingCall {
            peer_uri: "sip:alice@pbx".to_string(),
            offer_has_video: false,
        },
        30,
    );
    let before = store.snapshot().active_call.unwrap();

    store.apply_sip_event(
        SipEvent::BusyRejectedIncoming {
            peer_uri: "\"Bob\" <sip:Bob@PBX>".to_string(),
        },
        31,
    );
    let snapshot = store.snapshot();
    assert_eq!(snapshot.active_call, Some(before));
    assert!(!snapshot.peers.contains(&"sip:Bob@pbx:5060".to_string()));
    let banner = snapshot.status_banner.unwrap();
    assert!(banner.contains("486 Busy Here"));
}

#[test]
fn failed_call_ending_sets_banner_and_dismiss_clears_it() {
    let mut store = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    store.apply_sip_event(
        SipEvent::CallEnded {
            peer_uri: "sip:Bob@PBX".to_string(),
            status_code: 486,
            reason: "Busy Here".to_string(),
        },
        40,
    );
    let snapshot = store.snapshot();
    assert!(snapshot.active_call.is_none());
    let banner = snapshot.status_banner.unwrap();
    assert!(banner.contains("486"));
    assert!(banner.contains("Busy Here"));

    assert!(
        store
            .apply_ui_intent(UiIntent::DismissBanner, 41)
            .is_empty()
    );
    assert!(store.snapshot().status_banner.is_none());
}

#[test]
fn chat_tracks_conversation_messages_and_delivery_failures() {
    let mut store = SessionStore::new(registrar_config(), LOCAL_URI.to_string());
    let commands = store.apply_ui_intent(
        UiIntent::SendChat {
            target: "1001".to_string(),
            markdown: "**hello**".to_string(),
        },
        100,
    );
    assert_eq!(
        commands,
        vec![SipCommand::SendMessage {
            target_uri: "sip:1001@example.com".to_string(),
            markdown: "**hello**".to_string(),
        }]
    );
    let snapshot = store.snapshot();
    assert_eq!(snapshot.peers, vec!["sip:1001@example.com:5060"]);
    assert_eq!(
        snapshot.selected_peer.as_deref(),
        Some("sip:1001@example.com:5060")
    );
    let conversation = &snapshot.conversations["sip:1001@example.com:5060"];
    assert_eq!(conversation.len(), 1);
    assert_eq!(conversation[0].id, 1);
    assert_eq!(conversation[0].sender, ChatSender::Local);
    assert_eq!(conversation[0].markdown, "**hello**");
    assert_eq!(conversation[0].timestamp_epoch_sec, 100);
    assert!(conversation[0].delivery_error.is_none());

    assert!(
        store
            .apply_ui_intent(
                UiIntent::SendChat {
                    target: "1001".to_string(),
                    markdown: "   ".to_string(),
                },
                101,
            )
            .is_empty()
    );
    assert_eq!(
        store.snapshot().conversations["sip:1001@example.com:5060"].len(),
        1
    );

    store.apply_sip_event(
        SipEvent::MessageReceived {
            peer_uri: "\"Bob\" <sip:1001@EXAMPLE.COM;ob>".to_string(),
            markdown: "pong".to_string(),
        },
        105,
    );
    let snapshot = store.snapshot();
    assert_eq!(
        snapshot
            .peer_names
            .get("sip:1001@example.com:5060")
            .map(String::as_str),
        Some("Bob")
    );
    let conversation = &snapshot.conversations["sip:1001@example.com:5060"];
    assert_eq!(conversation.len(), 2);
    assert_eq!(conversation[1].id, 2);
    assert_eq!(conversation[1].sender, ChatSender::Remote);
    assert_eq!(conversation[1].markdown, "pong");
    assert_eq!(conversation[1].timestamp_epoch_sec, 105);

    store.apply_sip_event(
        SipEvent::MessageDeliveryResult {
            target_uri: "SIP:1001@EXAMPLE.COM".to_string(),
            ok: false,
            status_code: 408,
            reason: "Request Timeout".to_string(),
        },
        106,
    );
    let snapshot = store.snapshot();
    let conversation = &snapshot.conversations["sip:1001@example.com:5060"];
    let local = conversation
        .iter()
        .find(|message| message.sender == ChatSender::Local)
        .unwrap();
    let error = local.delivery_error.as_deref().unwrap();
    assert!(error.contains("408"));
    assert!(error.contains("Request Timeout"));
    assert!(
        conversation
            .iter()
            .filter(|message| message.sender == ChatSender::Remote)
            .all(|message| message.delivery_error.is_none())
    );
    assert!(snapshot.status_banner.unwrap().contains("408"));

    store.apply_ui_intent(
        UiIntent::SendChat {
            target: "sip:1001@example.com".to_string(),
            markdown: "second".to_string(),
        },
        107,
    );
    store.apply_sip_event(
        SipEvent::MessageDeliveryResult {
            target_uri: "sip:1001@example.com".to_string(),
            ok: false,
            status_code: 503,
            reason: "Unavailable".to_string(),
        },
        108,
    );
    let snapshot = store.snapshot();
    let conversation = &snapshot.conversations["sip:1001@example.com:5060"];
    let local_messages: Vec<_> = conversation
        .iter()
        .filter(|message| message.sender == ChatSender::Local)
        .collect();
    assert!(
        local_messages[0]
            .delivery_error
            .as_deref()
            .unwrap()
            .contains("408")
    );
    assert!(
        local_messages[1]
            .delivery_error
            .as_deref()
            .unwrap()
            .contains("503")
    );
}

#[test]
fn invalid_chat_target_sets_banner_without_appending() {
    let mut store = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    let commands = store.apply_ui_intent(
        UiIntent::SendChat {
            target: "1001".to_string(),
            markdown: "hello".to_string(),
        },
        120,
    );
    assert!(commands.is_empty());
    let snapshot = store.snapshot();
    assert!(snapshot.status_banner.is_some());
    assert!(snapshot.peers.is_empty());
    assert!(snapshot.conversations.is_empty());
}

#[test]
fn select_peer_and_engine_errors_update_visible_state() {
    let mut store = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    assert!(
        store
            .apply_ui_intent(
                UiIntent::SelectPeer("\"Zoe\" <sip:Zoe@PBX>".to_string()),
                130
            )
            .is_empty()
    );
    let snapshot = store.snapshot();
    assert_eq!(snapshot.peers, vec!["sip:Zoe@pbx:5060"]);
    assert_eq!(snapshot.selected_peer.as_deref(), Some("sip:Zoe@pbx:5060"));
    assert_eq!(
        snapshot.peer_names.get("sip:Zoe@pbx:5060").map(String::as_str),
        Some("Zoe")
    );

    store.apply_sip_event(SipEvent::EngineError("engine offline".to_string()), 131);
    assert_eq!(
        store.snapshot().status_banner.as_deref(),
        Some("engine offline")
    );
}

#[test]
fn select_peer_normalizes_targets_and_rejects_bare_user_in_direct_mode() {
    let mut reg_store = SessionStore::new(registrar_config(), LOCAL_URI.to_string());
    assert!(
        reg_store
            .apply_ui_intent(UiIntent::SelectPeer("1002".to_string()), 132)
            .is_empty()
    );
    assert_eq!(
        reg_store.snapshot().peers,
        vec!["sip:1002@example.com:5060"]
    );
    assert_eq!(
        reg_store.snapshot().selected_peer.as_deref(),
        Some("sip:1002@example.com:5060")
    );
    let _ = reg_store.apply_ui_intent(
        UiIntent::SendChat {
            target: "1002".to_string(),
            markdown: "hi".to_string(),
        },
        133,
    );
    assert_eq!(
        reg_store.snapshot().peers,
        vec!["sip:1002@example.com:5060"]
    );

    let mut direct_store = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    assert!(
        direct_store
            .apply_ui_intent(UiIntent::SelectPeer("127.0.0.1:5062".to_string()), 134)
            .is_empty()
    );
    assert_eq!(direct_store.snapshot().peers, vec!["sip:127.0.0.1:5062"]);
    assert_eq!(
        direct_store.snapshot().selected_peer.as_deref(),
        Some("sip:127.0.0.1:5062")
    );

    let mut bare_direct = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    assert!(
        bare_direct
            .apply_ui_intent(UiIntent::SelectPeer("1002".to_string()), 135)
            .is_empty()
    );
    assert!(bare_direct.snapshot().peers.is_empty());
    assert!(bare_direct.snapshot().status_banner.is_some());
}

#[test]
fn reconfiguring_resets_registration_and_call_but_keeps_chat_state() {
    let mut store = SessionStore::new(registrar_config(), LOCAL_URI.to_string());
    store.apply_ui_intent(
        UiIntent::SendChat {
            target: "1001".to_string(),
            markdown: "hello".to_string(),
        },
        140,
    );
    store.apply_sip_event(
        SipEvent::IncomingCall {
            peer_uri: "sip:1001@example.com".to_string(),
            offer_has_video: false,
        },
        141,
    );

    store.set_config_and_local_uri(direct_config(), LOCAL_URI.to_string());
    let snapshot = store.snapshot();
    assert_eq!(snapshot.registration, RegistrationState::Disabled);
    assert!(snapshot.active_call.is_none());
    assert_eq!(snapshot.peers, vec!["sip:1001@example.com:5060"]);
    assert_eq!(snapshot.conversations.len(), 1);
}

#[test]
fn direct_peer_with_and_without_default_port_merge_and_record_name() {
    let mut store = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    let commands = store.apply_ui_intent(
        UiIntent::SendChat {
            target: "sip:172.30.0.233".to_string(),
            markdown: "ping".to_string(),
        },
        200,
    );
    assert_eq!(
        commands,
        vec![SipCommand::SendMessage {
            target_uri: "sip:172.30.0.233".to_string(),
            markdown: "ping".to_string(),
        }]
    );

    store.apply_sip_event(
        SipEvent::MessageReceived {
            peer_uri: "\"Bob\" <sip:172.30.0.233:5060>".to_string(),
            markdown: "pong".to_string(),
        },
        205,
    );

    let snapshot = store.snapshot();
    assert_eq!(snapshot.peers, vec!["sip:172.30.0.233:5060"]);
    assert_eq!(
        snapshot
            .peer_names
            .get("sip:172.30.0.233:5060")
            .map(String::as_str),
        Some("Bob")
    );
    assert_eq!(snapshot.conversations.len(), 1);
    assert_eq!(snapshot.conversations["sip:172.30.0.233:5060"].len(), 2);
}

#[test]
fn incoming_audio_only_call_clamps_accept_video_and_ignores_camera_toggle() {
    let mut store = SessionStore::new(direct_config(), LOCAL_URI.to_string());
    store.apply_sip_event(
        SipEvent::IncomingCall {
            peer_uri: "\"Bob\" <sip:172.30.0.233:5060>".to_string(),
            offer_has_video: false,
        },
        300,
    );
    assert_eq!(
        store.apply_ui_intent(UiIntent::AcceptIncoming { with_video: true }, 301),
        vec![SipCommand::AcceptIncoming { with_video: false }]
    );
    assert!(
        store
            .apply_ui_intent(UiIntent::SetCameraEnabled(true), 302)
            .is_empty()
    );
    assert!(!store.snapshot().active_call.unwrap().camera_enabled);
}

#[test]
fn contacts_load_add_and_remove_preserve_active_call() {
    let mut store = SessionStore::with_contacts(
        registrar_config(),
        LOCAL_URI.to_string(),
        vec![ContactEntry {
            uri: "sip:1002@EXAMPLE.COM".to_string(),
            name: Some("Bob".to_string()),
        }],
    );
    assert_eq!(store.snapshot().peers, vec!["sip:1002@example.com:5060"]);
    assert_eq!(
        store.snapshot().selected_peer.as_deref(),
        Some("sip:1002@example.com:5060")
    );

    assert!(
        store
            .apply_ui_intent(
                UiIntent::AddPeer {
                    target: "sip:1003;transport=tcp".to_string(),
                    name: Some("Carol".to_string()),
                },
                400,
            )
            .is_empty()
    );
    assert_eq!(
        store.contacts(),
        vec![
            ContactEntry {
                uri: "sip:1002@example.com:5060".to_string(),
                name: Some("Bob".to_string()),
            },
            ContactEntry {
                uri: "sip:1003@example.com:5060".to_string(),
                name: Some("Carol".to_string()),
            },
        ]
    );
    assert_eq!(
        store.snapshot().selected_peer.as_deref(),
        Some("sip:1003@example.com:5060")
    );

    assert!(
        store
            .apply_ui_intent(
                UiIntent::AddPeer {
                    target: "sip:1004@pbx:0".to_string(),
                    name: None,
                },
                401,
            )
            .is_empty()
    );
    assert!(store.snapshot().status_banner.is_some());

    store.apply_ui_intent(
        UiIntent::SendChat {
            target: "1003".to_string(),
            markdown: "hi".to_string(),
        },
        402,
    );
    store.apply_sip_event(
        SipEvent::IncomingCall {
            peer_uri: "sip:1003@example.com".to_string(),
            offer_has_video: false,
        },
        403,
    );
    assert!(
        store
            .apply_ui_intent(
                UiIntent::RemovePeer("sip:1003@example.com:5060".to_string()),
                404
            )
            .is_empty()
    );

    let snapshot = store.snapshot();
    assert_eq!(snapshot.peers, vec!["sip:1002@example.com:5060"]);
    assert!(!snapshot.peer_names.contains_key("sip:1003@example.com:5060"));
    assert!(!snapshot.conversations.contains_key("sip:1003@example.com:5060"));
    assert_eq!(
        snapshot.selected_peer.as_deref(),
        Some("sip:1002@example.com:5060")
    );
    assert!(snapshot.active_call.is_some());
}

#[test]
fn update_peer_renames_clears_migrates_merges_and_rejects_invalid() {
    let mut store = SessionStore::with_contacts(
        registrar_config(),
        LOCAL_URI.to_string(),
        vec![
            ContactEntry {
                uri: "sip:1002@example.com:5060".to_string(),
                name: Some("Bob".to_string()),
            },
            ContactEntry {
                uri: "sip:1003@example.com:5060".to_string(),
                name: Some("Carol".to_string()),
            },
        ],
    );
    let _ = store.apply_ui_intent(
        UiIntent::SendChat {
            target: "1002".to_string(),
            markdown: "msg1".to_string(),
        },
        10,
    );
    let _ = store.apply_ui_intent(
        UiIntent::SendChat {
            target: "1003".to_string(),
            markdown: "msg2".to_string(),
        },
        11,
    );

    // Rename in-place preserving order.
    let _ = store.apply_ui_intent(
        UiIntent::UpdatePeer {
            original_uri: "sip:1002@example.com:5060".to_string(),
            target: "1002".to_string(),
            name: Some("Robert".to_string()),
        },
        12,
    );
    assert_eq!(
        store.contacts(),
        vec![
            ContactEntry {
                uri: "sip:1002@example.com:5060".to_string(),
                name: Some("Robert".to_string()),
            },
            ContactEntry {
                uri: "sip:1003@example.com:5060".to_string(),
                name: Some("Carol".to_string()),
            },
        ]
    );

    // Clear display name.
    let _ = store.apply_ui_intent(
        UiIntent::UpdatePeer {
            original_uri: "sip:1002@example.com:5060".to_string(),
            target: "1002".to_string(),
            name: None,
        },
        13,
    );
    assert!(
        !store
            .snapshot()
            .peer_names
            .contains_key("sip:1002@example.com:5060")
    );

    // Change URI in-place and migrate conversation + selected_peer.
    let _ = store.apply_ui_intent(
        UiIntent::UpdatePeer {
            original_uri: "sip:1002@example.com:5060".to_string(),
            target: "sip:1004;transport=tcp".to_string(),
            name: Some("Dave".to_string()),
        },
        14,
    );
    let snap = store.snapshot();
    assert_eq!(
        snap.peers,
        vec!["sip:1004@example.com:5060", "sip:1003@example.com:5060"]
    );
    assert_eq!(snap.selected_peer.as_deref(), Some("sip:1004@example.com:5060"));
    assert_eq!(snap.conversations["sip:1004@example.com:5060"].len(), 1);
    assert_eq!(
        snap.conversations["sip:1004@example.com:5060"][0].peer_uri,
        "sip:1004@example.com:5060"
    );

    // Invalid target sets banner and keeps original contact untouched.
    let _ = store.apply_ui_intent(
        UiIntent::UpdatePeer {
            original_uri: "sip:1004@example.com:5060".to_string(),
            target: "sip:bad:0".to_string(),
            name: Some("Ignored".to_string()),
        },
        15,
    );
    assert!(store.snapshot().status_banner.is_some());
    assert_eq!(
        store.snapshot().peers,
        vec!["sip:1004@example.com:5060", "sip:1003@example.com:5060"]
    );

    // Merge into existing contact keeps both messages sorted by id.
    let _ = store.apply_ui_intent(
        UiIntent::UpdatePeer {
            original_uri: "sip:1004@example.com:5060".to_string(),
            target: "1003".to_string(),
            name: Some("Merged".to_string()),
        },
        16,
    );
    let snap = store.snapshot();
    assert_eq!(snap.peers, vec!["sip:1003@example.com:5060"]);
    assert_eq!(
        snap.peer_names
            .get("sip:1003@example.com:5060")
            .map(String::as_str),
        Some("Merged")
    );
    let conv = &snap.conversations["sip:1003@example.com:5060"];
    assert_eq!(conv.len(), 2);
    assert_eq!(conv[0].markdown, "msg1");
    assert_eq!(conv[1].markdown, "msg2");
}
