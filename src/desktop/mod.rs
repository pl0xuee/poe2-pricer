//! Desktop integration (owner: desktop agent): Hyprland IPC, clipboard, unix socket,
//! daemon loop, `setup` installer, CLI report formatting.

pub mod clip;
pub mod daemon;
pub mod hypr;
pub mod ipc;
pub mod report;
pub mod setup;
