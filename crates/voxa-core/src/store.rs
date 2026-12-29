use std::collections::BTreeMap;

use crate::contracts::{
    AccountMode, ActiveCall, CallDirection, CallPhase, ChatMessage, ChatSender, Config,
    ContactEntry, RegistrationState, SessionSnapshot, SipCommand, SipEvent, UiIntent,
};
use crate::uri::{canonical_peer_key, normalize_target_uri, parse_peer_display_name};

pub struct SessionStore {
    config: Config,
    local_uri: String,
    registration: RegistrationState,
    active_call: Option<ActiveCall>,
    selected_peer: Option<String>,
    peers: Vec<String>,
    peer_names: BTreeMap<String, String>,
    conversations: BTreeMap<String, Vec<ChatMessage>>,
    next_message_id: u64,
    status_banner: Option<String>,
}

impl SessionStore {
    pub fn new(config: Config, local_uri: String) -> Self {
        Self::with_contacts(config, local_uri, Vec::new())
    }

    pub fn with_contacts(config: Config, local_uri: String, contacts: Vec<ContactEntry>) -> Self {
        let registration = initial_registration(&config);
        let mut peers = Vec::new();
        let mut peer_names = BTreeMap::new();
        for entry in contacts {
            let uri = canonical_peer_key(&entry.uri);
            if uri.is_empty() || peers.iter().any(|existing| existing == &uri) {
                continue;
            }
            peers.push(uri.clone());
            if let Some(name) = entry
                .name
                .map(|value| value.trim().to_string())
                .filter(|value| !value.is_empty() && !value.chars().any(char::is_control))
            {
                peer_names.insert(uri, name);
            }
        }
        let selected_peer = peers.first().cloned();
        Self {
            config,
            local_uri,
            registration,
            active_call: None,
            selected_peer,
            peers,
            peer_names,
            conversations: BTreeMap::new(),
            next_message_id: 1,
            status_banner: None,
        }
    }

    pub fn contacts(&self) -> Vec<ContactEntry> {
        self.peers
            .iter()
            .map(|uri| ContactEntry {
                uri: uri.clone(),
                name: self.peer_names.get(uri).cloned(),
            })
            .collect()
    }

    pub fn set_config_and_local_uri(&mut self, config: Config, local_uri: String) {
        self.registration = initial_registration(&config);
        self.config = config;
        self.local_uri = local_uri;
        self.active_call = None;
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        SessionSnapshot {
            config: self.config.clone(),
            local_uri: self.local_uri.clone(),
            registration: self.registration.clone(),
            active_call: self.active_call.clone(),
            selected_peer: self.selected_peer.clone(),
            peers: self.peers.clone(),
            peer_names: self.peer_names.clone(),
            conversations: self.conversations.clone(),
            status_banner: self.status_banner.clone(),
        }
    }

    pub fn apply_sip_event(&mut self, event: SipEvent, now_epoch_sec: u64) {
        match event {
            SipEvent::RegistrationChanged(state) => self.registration = state,
            SipEvent::IncomingCall {
                peer_uri,
                offer_has_video,
            } => {
                let peer = canonical_peer_key(&peer_uri);
                self.record_peer_name(&peer, &peer_uri);
                self.ensure_peer(&peer);
                self.select_if_none(&peer);
                self.active_call = Some(ActiveCall {
                    peer_uri: peer,
                    direction: CallDirection::Incoming,
                    phase: CallPhase::Ringing,
                    has_video: offer_has_video,
                    mic_muted: false,
                    camera_enabled: offer_has_video,
                });
            }
            SipEvent::CallStateChanged(call) => match call {
                Some(mut active) => {
                    let peer = canonical_peer_key(&active.peer_uri);
                    self.record_peer_name(&peer, &active.peer_uri);
                    active.peer_uri = peer;
                    self.ensure_peer(&active.peer_uri);
                    self.active_call = Some(active);
                }
                None => self.active_call = None,
            },
            SipEvent::CallEnded {
                peer_uri,
                status_code,
                reason,
            } => {
                self.active_call = None;
                if status_code >= 400 {
                    let peer = canonical_peer_key(&peer_uri);
                    let reason = reason.trim();
                    self.status_banner = Some(if reason.is_empty() {
                        format!("Call with {peer} ended: {status_code}")
                    } else {
                        format!("Call with {peer} ended: {status_code} {reason}")
                    });
                }
            }
            SipEvent::BusyRejectedIncoming { peer_uri } => {
                let peer = canonical_peer_key(&peer_uri);
                self.status_banner =
                    Some(format!("Rejected incoming call from {peer}: 486 Busy Here"));
            }
            SipEvent::MessageReceived { peer_uri, markdown } => {
                let peer = canonical_peer_key(&peer_uri);
                self.record_peer_name(&peer, &peer_uri);
                self.ensure_peer(&peer);
                self.select_if_none(&peer);
                self.push_message(&peer, ChatSender::Remote, markdown, now_epoch_sec);
            }
            SipEvent::MessageDeliveryResult {
                target_uri,
                ok,
                status_code,
                reason,
            } => {
                if !ok {
                    let peer = canonical_peer_key(&target_uri);
                    let error = format_delivery_error(status_code, reason.trim());
                    if let Some(conversation) = self.conversations.get_mut(&peer)
                        && let Some(message) = conversation
                            .iter_mut()
                            .rev()
                            .find(|m| m.sender == ChatSender::Local && m.delivery_error.is_none())
                    {
                        message.delivery_error = Some(error.clone());
                    }
                    self.status_banner =
                        Some(format!("Message delivery failed for {peer}: {error}"));
                }
            }
            SipEvent::EngineError(message) => self.status_banner = Some(message),
        }
    }

    pub fn apply_ui_intent(&mut self, intent: UiIntent, now_epoch_sec: u64) -> Vec<SipCommand> {
        match intent {
            UiIntent::SelectPeer(target) => {
                let trimmed = target.trim();
                if trimmed.is_empty() {
                    return Vec::new();
                }
                let candidate_key = canonical_peer_key(trimmed);
                if self.peers.iter().any(|existing| existing == &candidate_key) {
                    self.record_peer_name(&candidate_key, trimmed);
                    self.selected_peer = Some(candidate_key);
                    return Vec::new();
                }
                match normalize_target_uri(&candidate_key, &self.config) {
                    Ok(normalized) => {
                        let peer = canonical_peer_key(&normalized);
                        self.record_peer_name(&peer, trimmed);
                        self.ensure_peer(&peer);
                        self.selected_peer = Some(peer);
                    }
                    Err(error) => {
                        self.status_banner = Some(error.to_string());
                    }
                }
                Vec::new()
            }
            UiIntent::AddPeer { target, name } => {
                let trimmed = target.trim();
                let candidate = if trimmed.contains('<') && trimmed.contains('>') {
                    canonical_peer_key(trimmed)
                } else {
                    trimmed.to_string()
                };
                match normalize_target_uri(&candidate, &self.config) {
                    Ok(normalized) => {
                        let peer = canonical_peer_key(&normalized);
                        self.ensure_peer(&peer);
                        if let Some(explicit_name) = name
                            .map(|value| value.trim().to_string())
                            .filter(|value| {
                                !value.is_empty() && !value.chars().any(char::is_control)
                            })
                        {
                            self.peer_names.insert(peer.clone(), explicit_name);
                        } else {
                            self.record_peer_name(&peer, trimmed);
                        }
                        self.selected_peer = Some(peer);
                    }
                    Err(error) => {
                        self.status_banner = Some(error.to_string());
                    }
                }
                Vec::new()
            }
            UiIntent::RemovePeer(target) => {
                let peer = canonical_peer_key(target.trim());
                if !peer.is_empty() {
                    self.peers.retain(|existing| existing != &peer);
                    self.peer_names.remove(&peer);
                    self.conversations.remove(&peer);
                    if self.selected_peer.as_deref() == Some(peer.as_str()) {
                        self.selected_peer = self.peers.first().cloned();
                    }
                }
                Vec::new()
            }
            UiIntent::Dial { target, with_video } => {
                if self.active_call.is_some() {
                    self.status_banner = Some("Cannot dial while a call is active".to_string());
                    return Vec::new();
                }
                let target_uri = match normalize_target_uri(&target, &self.config) {
                    Ok(uri) => uri,
                    Err(error) => {
                        self.status_banner = Some(error.to_string());
                        return Vec::new();
                    }
                };
                let peer = canonical_peer_key(&target_uri);
                self.ensure_peer(&peer);
                self.selected_peer = Some(peer.clone());
                self.active_call = Some(ActiveCall {
                    peer_uri: peer,
                    direction: CallDirection::Outgoing,
                    phase: CallPhase::Dialing,
                    has_video: with_video,
                    mic_muted: false,
                    camera_enabled: with_video,
                });
                vec![SipCommand::Dial {
                    target_uri,
                    with_video,
                }]
            }
            UiIntent::AcceptIncoming { with_video } => {
                if let Some(call) = &self.active_call
                    && call.direction == CallDirection::Incoming
                    && call.phase == CallPhase::Ringing
                {
                    let effective_video = with_video && call.has_video;
                    vec![SipCommand::AcceptIncoming {
                        with_video: effective_video,
                    }]
                } else {
                    Vec::new()
                }
            }
            UiIntent::HangupOrReject => {
                if self.active_call.is_some() {
                    vec![SipCommand::HangupOrReject]
                } else {
                    Vec::new()
                }
            }
            UiIntent::SetMicMuted(muted) => {
                if let Some(call) = self.active_call.as_mut() {
                    call.mic_muted = muted;
                    vec![SipCommand::SetMicMuted(muted)]
                } else {
                    Vec::new()
                }
            }
            UiIntent::SetCameraEnabled(enabled) => {
                if let Some(call) = self.active_call.as_mut()
                    && call.has_video
                {
                    call.camera_enabled = enabled;
                    vec![SipCommand::SetCameraEnabled(enabled)]
                } else {
                    Vec::new()
                }
            }
            UiIntent::SendChat { target, markdown } => {
                if markdown.trim().is_empty() {
                    return Vec::new();
                }
                let target_uri = match normalize_target_uri(&target, &self.config) {
                    Ok(uri) => uri,
                    Err(error) => {
                        self.status_banner = Some(error.to_string());
                        return Vec::new();
                    }
                };
                let peer = canonical_peer_key(&target_uri);
                self.ensure_peer(&peer);
                self.selected_peer = Some(peer.clone());
                self.push_message(&peer, ChatSender::Local, markdown.clone(), now_epoch_sec);
                vec![SipCommand::SendMessage {
                    target_uri,
                    markdown,
                }]
            }
            UiIntent::DismissBanner => {
                self.status_banner = None;
                Vec::new()
            }
            UiIntent::SubmitConfig(_)
            | UiIntent::OpenSettings
            | UiIntent::CloseSettings
            | UiIntent::Quit => Vec::new(),
        }
    }

    fn ensure_peer(&mut self, peer: &str) {
        if !self.peers.iter().any(|existing| existing == peer) {
            self.peers.push(peer.to_string());
        }
    }

    fn record_peer_name(&mut self, peer_key: &str, raw_uri: &str) {
        if let Some(name) = parse_peer_display_name(raw_uri) {
            self.peer_names.insert(peer_key.to_string(), name);
        }
    }

    fn select_if_none(&mut self, peer: &str) {
        if self.selected_peer.is_none() {
            self.selected_peer = Some(peer.to_string());
        }
    }

    fn push_message(
        &mut self,
        peer: &str,
        sender: ChatSender,
        markdown: String,
        now_epoch_sec: u64,
    ) {
        let id = self.next_message_id;
        self.next_message_id += 1;
        self.conversations
            .entry(peer.to_string())
            .or_default()
            .push(ChatMessage {
                id,
                peer_uri: peer.to_string(),
                sender,
                markdown,
                timestamp_epoch_sec: now_epoch_sec,
                delivery_error: None,
            });
    }
}

fn initial_registration(config: &Config) -> RegistrationState {
    match config.account.mode {
        AccountMode::Direct => RegistrationState::Disabled,
        AccountMode::Registrar => RegistrationState::Registering,
    }
}

fn format_delivery_error(status_code: u16, reason: &str) -> String {
    if reason.is_empty() {
        status_code.to_string()
    } else {
        format!("{status_code}: {reason}")
    }
}
