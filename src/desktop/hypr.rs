//! Hyprland IPC over $XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock
//! (fallback /tmp/hypr/... for older Hyprland). Requests: "j/activewindow", "j/cursorpos",
//! "j/monitors", "dispatch sendshortcut CTRL ALT, C, address:0x...", "dispatch submap poe-pc".
