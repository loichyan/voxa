use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender};
use voxa_core::{FrameSlot, UiIntent, UiViewUpdate};

slint::include_modules!();

pub struct UiChannels {
    pub intent_tx: Sender<UiIntent>,
    pub state_rx: Receiver<UiViewUpdate>,
    pub local_video: Arc<FrameSlot>,
    pub remote_video: Arc<FrameSlot>,
}

pub fn run_ui(channels: UiChannels) -> Result<(), String> {
    let _ = (channels, AppWindow::new);
    todo!("WP-ui: implement Slint UI runtime")
}
