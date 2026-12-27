mod runtime;
mod video_gpu;
mod viewmodel;

use std::sync::Arc;

use crossbeam_channel::{Receiver, Sender};
use voxa_core::contracts::{UiIntent, UiViewUpdate};
use voxa_core::frame::FrameSlot;

slint::include_modules!();

pub struct UiChannels {
    pub intent_tx: Sender<UiIntent>,
    pub state_rx: Receiver<UiViewUpdate>,
    pub local_video: Arc<FrameSlot>,
    pub remote_video: Arc<FrameSlot>,
}

pub fn run_ui(channels: UiChannels) -> Result<(), String> {
    runtime::run(channels)
}
