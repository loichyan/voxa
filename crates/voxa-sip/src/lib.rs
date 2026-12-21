mod actor;
mod ffi;

use std::sync::Arc;
use std::thread::JoinHandle;
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use voxa_core::{Config, FrameSlot, SipBackend, SipCommand, SipError, SipEvent};

pub struct PjsipEngine {
    local_uri: String,
    cmd_tx: Sender<SipCommand>,
    event_rx: Receiver<SipEvent>,
    local_video: Arc<FrameSlot>,
    remote_video: Arc<FrameSlot>,
    actor: Option<JoinHandle<()>>,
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
        let started =
            actor::spawn_actor(config, Arc::clone(&local_video), Arc::clone(&remote_video))?;
        Ok(Self {
            local_uri: started.local_uri,
            cmd_tx: started.cmd_tx,
            event_rx: started.event_rx,
            local_video,
            remote_video,
            actor: Some(started.join),
        })
    }
}

impl Drop for PjsipEngine {
    fn drop(&mut self) {
        let _ = self.cmd_tx.send(SipCommand::Shutdown);
        if let Some(handle) = self.actor.take() {
            let _ = handle.join();
        }
        actor::release_engine();
    }
}

impl SipBackend for PjsipEngine {
    fn local_uri(&self) -> &str {
        &self.local_uri
    }

    fn send(&self, cmd: SipCommand) -> Result<(), SipError> {
        self.cmd_tx.send(cmd).map_err(|_| SipError::ChannelClosed)
    }

    fn recv_event_timeout(&self, timeout: Duration) -> Option<SipEvent> {
        self.event_rx.recv_timeout(timeout).ok()
    }

    fn local_video(&self) -> Arc<FrameSlot> {
        Arc::clone(&self.local_video)
    }

    fn remote_video(&self) -> Arc<FrameSlot> {
        Arc::clone(&self.remote_video)
    }
}
