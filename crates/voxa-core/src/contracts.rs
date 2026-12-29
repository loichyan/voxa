use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::frame::FrameSlot;

// === Configuration ===

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SipTransport {
    #[default]
    Auto,
    Udp,
    Tcp,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Config {
    pub display_name: String,
    pub bind_port: u16,
    #[serde(default)]
    pub transport: SipTransport,
    pub account: AccountConfig,
    pub media: MediaConfig,
    pub nat: NatConfig,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            display_name: "voxa-user".to_string(),
            bind_port: 5060,
            transport: SipTransport::Auto,
            account: AccountConfig::default(),
            media: MediaConfig::default(),
            nat: NatConfig::default(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountMode {
    #[default]
    Direct,
    Registrar,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct AccountConfig {
    #[serde(default)]
    pub mode: AccountMode,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub domain: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub username: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub password: String,
}

impl AccountConfig {
    pub fn direct() -> Self {
        Self::default()
    }

    pub fn registrar(
        domain: impl Into<String>,
        username: impl Into<String>,
        password: impl Into<String>,
    ) -> Self {
        Self {
            mode: AccountMode::Registrar,
            domain: domain.into(),
            username: username.into(),
            password: password.into(),
        }
    }

    pub fn is_registrar(&self) -> bool {
        self.mode == AccountMode::Registrar
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContactEntry {
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MediaConfig {
    pub null_audio: bool,
    pub colorbar_video: bool,
    pub video_enabled: bool,
}

impl Default for MediaConfig {
    fn default() -> Self {
        Self {
            null_audio: false,
            colorbar_video: false,
            video_enabled: true,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct NatConfig {
    pub ice_enabled: bool,
    pub stun_server: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigLoadOutcome {
    Loaded(Config),
    NeedsOnboarding { target_path: PathBuf },
}

#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("config I/O error at {path}: {source}")]
    Io {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("malformed TOML in {path}: {message}")]
    Parse { path: PathBuf, message: String },
    #[error("invalid configuration: {0}")]
    Validation(String),
}

// === Session State ===

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RegistrationState {
    Disabled,
    Registering,
    Registered,
    Failed { code: u16, reason: String },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallDirection {
    Outgoing,
    Incoming,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallPhase {
    Dialing,
    Ringing,
    Confirmed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveCall {
    pub peer_uri: String,
    pub direction: CallDirection,
    pub phase: CallPhase,
    pub has_video: bool,
    pub mic_muted: bool,
    pub camera_enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChatSender {
    Local,
    Remote,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChatMessage {
    pub id: u64,
    pub peer_uri: String,
    pub sender: ChatSender,
    pub markdown: String,
    pub timestamp_epoch_sec: u64,
    pub delivery_error: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub config: Config,
    pub local_uri: String,
    pub registration: RegistrationState,
    pub active_call: Option<ActiveCall>,
    pub selected_peer: Option<String>,
    pub peers: Vec<String>,
    pub peer_names: BTreeMap<String, String>,
    pub conversations: BTreeMap<String, Vec<ChatMessage>>,
    pub status_banner: Option<String>,
}

// === SIP Engine Boundary ===

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SipCommand {
    Dial {
        target_uri: String,
        with_video: bool,
    },
    AcceptIncoming {
        with_video: bool,
    },
    HangupOrReject,
    SetMicMuted(bool),
    SetCameraEnabled(bool),
    SendMessage {
        target_uri: String,
        markdown: String,
    },
    Shutdown,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SipEvent {
    RegistrationChanged(RegistrationState),
    IncomingCall {
        peer_uri: String,
        offer_has_video: bool,
    },
    CallStateChanged(Option<ActiveCall>),
    CallEnded {
        peer_uri: String,
        status_code: u16,
        reason: String,
    },
    BusyRejectedIncoming {
        peer_uri: String,
    },
    MessageReceived {
        peer_uri: String,
        markdown: String,
    },
    MessageDeliveryResult {
        target_uri: String,
        ok: bool,
        status_code: u16,
        reason: String,
    },
    EngineError(String),
}

#[derive(Debug, Error)]
pub enum SipError {
    #[error("PJSIP initialization failed: {0}")]
    InitFailed(String),
    #[error("failed to bind SIP transport on port {port}: {detail}")]
    TransportBindFailed { port: u16, detail: String },
    #[error("invalid SIP target: {0}")]
    InvalidTarget(String),
    #[error("SIP engine channel closed")]
    ChannelClosed,
    #[error("SIP runtime error: {0}")]
    Runtime(String),
}

pub trait SipBackend: Send {
    fn local_uri(&self) -> &str;
    fn send(&self, cmd: SipCommand) -> Result<(), SipError>;
    fn recv_event_timeout(&self, timeout: Duration) -> Option<SipEvent>;
    fn local_video(&self) -> Arc<FrameSlot>;
    fn remote_video(&self) -> Arc<FrameSlot>;
}

// === UI Boundary ===

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiIntent {
    SubmitConfig(Config),
    OpenSettings,
    CloseSettings,
    SelectPeer(String),
    AddPeer {
        target: String,
        name: Option<String>,
    },
    UpdatePeer {
        original_uri: String,
        target: String,
        name: Option<String>,
    },
    RemovePeer(String),
    Dial { target: String, with_video: bool },
    AcceptIncoming { with_video: bool },
    HangupOrReject,
    SetMicMuted(bool),
    SetCameraEnabled(bool),
    SendChat { target: String, markdown: String },
    DismissBanner,
    Quit,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UiViewUpdate {
    ShowOnboarding {
        initial: Config,
        error: Option<String>,
    },
    SyncSession(SessionSnapshot),
    ShowSettingsError(String),
    Shutdown,
}
