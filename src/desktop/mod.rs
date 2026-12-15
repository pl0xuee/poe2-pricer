//! Desktop integration (owner: desktop agent): Hyprland IPC, clipboard, unix socket,
//! daemon loop, `setup` installer.

pub mod clip;
pub mod daemon;
pub mod hypr;
pub mod ipc;
pub mod setup;
