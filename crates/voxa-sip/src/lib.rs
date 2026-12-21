use std::sync::Arc;
use std::time::Duration;

use voxa_core::{Config, FrameSlot, SipBackend, SipCommand, SipError, SipEvent};

pub struct PjsipEngine {
    _private: (),
}

impl PjsipEngine {
    pub fn start(config: Config) -> Result<Self, SipError> {
        Self::start_with_slots(config, FrameSlot::new(), FrameSlot::new())
    }

    pub fn start_with_slots(
        config: Config,
        local_video: Arc<FrameSlot>,
        remote_video: Arc<FrameSlot>,
    ) -> Result<Self, SipError> {
        let _ = (config, local_video, remote_video);
        todo!("WP-sip: implement SipActor and PJSIP 2.18 C shim integration")
    }
}

impl SipBackend for PjsipEngine {
    fn local_uri(&self) -> &str {
        todo!("WP-sip: return bound local SIP URI")
    }

    fn send(&self, cmd: SipCommand) -> Result<(), SipError> {
        let _ = cmd;
        todo!("WP-sip: send command to SipActor")
    }

    fn recv_event_timeout(&self, timeout: Duration) -> Option<SipEvent> {
        let _ = timeout;
        todo!("WP-sip: receive event from SipActor")
    }

    fn local_video(&self) -> Arc<FrameSlot> {
        todo!("WP-sip: return local video FrameSlot")
    }

    fn remote_video(&self) -> Arc<FrameSlot> {
        todo!("WP-sip: return remote video FrameSlot")
    }
}
