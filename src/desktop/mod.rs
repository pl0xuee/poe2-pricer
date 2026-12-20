//! Desktop integration: backend traits, desktop detection, Hyprland and sway IPC, clipboard,
//! unix socket, daemon loop, `setup` installer, `doctor`, CLI report formatting.

pub mod backend;
pub mod clip;
pub mod daemon;
pub mod doctor;
pub mod hypr;
pub mod ipc;
pub mod report;
pub mod setup;
