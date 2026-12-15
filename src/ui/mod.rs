//! GTK4 UI (owner: ui agent). Compiled only with the `gui` feature.
//!
//! Contract used by the daemon:
//!   pub fn run_overlay(cfg: Config, events: async_channel::Receiver<UiEvent>,
//!                      requests: async_channel::Sender<UiRequest>) -> anyhow::Result<()>
//!     Runs the GTK main loop on the calling (main) thread until the channel closes.
//!   pub fn run_window(cfg: Config, events: async_channel::Receiver<UiEvent>,
//!                     requests: async_channel::Sender<UiRequest>) -> anyhow::Result<()>
//!     Fallback paste window, same protocol (sends UiRequest::CheckText).

use crate::config::Config;
use crate::protocol::{UiEvent, UiRequest};

pub fn run_overlay(
    _cfg: Config,
    _events: async_channel::Receiver<UiEvent>,
    _requests: async_channel::Sender<UiRequest>,
) -> anyhow::Result<()> {
    todo!("ui agent")
}

pub fn run_window(
    _cfg: Config,
    _events: async_channel::Receiver<UiEvent>,
    _requests: async_channel::Sender<UiRequest>,
) -> anyhow::Result<()> {
    todo!("ui agent")
}
