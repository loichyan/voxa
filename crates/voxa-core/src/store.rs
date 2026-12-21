use crate::contracts::{Config, SessionSnapshot, SipCommand, SipEvent, UiIntent};

pub struct SessionStore {
    _private: (),
}

impl SessionStore {
    pub fn new(config: Config, local_uri: String) -> Self {
        let _ = (config, local_uri);
        todo!("WP-core: implement 1v1 session and chat reducer")
    }

    pub fn set_config_and_local_uri(&mut self, config: Config, local_uri: String) {
        let _ = (config, local_uri);
        todo!("WP-core: implement 1v1 session and chat reducer")
    }

    pub fn snapshot(&self) -> SessionSnapshot {
        todo!("WP-core: implement 1v1 session and chat reducer")
    }

    pub fn apply_sip_event(&mut self, event: SipEvent, now_epoch_sec: u64) {
        let _ = (event, now_epoch_sec);
        todo!("WP-core: implement 1v1 session and chat reducer")
    }

    pub fn apply_ui_intent(&mut self, intent: UiIntent, now_epoch_sec: u64) -> Vec<SipCommand> {
        let _ = (intent, now_epoch_sec);
        todo!("WP-core: implement 1v1 session and chat reducer")
    }
}
