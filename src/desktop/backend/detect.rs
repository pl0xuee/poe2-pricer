//! Which desktop is running, what it offers, and how the backend for it is put together.
//!
//! Detection reads the environment in a fixed order: `HYPRLAND_INSTANCE_SIGNATURE`,
//! `SWAYSOCK`, `NIRI_SOCKET`, `XDG_CURRENT_DESKTOP`, then the session type (an Xorg session,
//! or another Wayland compositor). `backend` in config.toml overrides the result.
//!
//! The game runs under Xwayland (Proton's default), so on most desktops an X display is what
//! makes hotkeys and the copy keystroke possible; [`compose`] then takes the game's side from
//! the X11 bridge and keeps the desktop's own IPC for what only it can do (sway modes).

use super::{Backend, Capabilities, DesktopKind, OverlayKind};
use crate::config::Config;
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::time::Duration;

/// Environment variables detection looks at.
const VARS: [&str; 7] = [
    "HYPRLAND_INSTANCE_SIGNATURE",
    "SWAYSOCK",
    "NIRI_SOCKET",
    "XDG_CURRENT_DESKTOP",
    "XDG_SESSION_TYPE",
    "WAYLAND_DISPLAY",
    "DISPLAY",
];

/// Directory of the local X server sockets.
const X11_SOCKET_DIR: &str = "/tmp/.X11-unix";

/// The environment as detection sees it; tests build their own.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Env {
    vars: BTreeMap<String, String>,
}

impl Env {
    /// The variables of this process.
    pub fn from_process() -> Env {
        let vars = VARS.iter().filter_map(|k| Some((k.to_string(), std::env::var(k).ok()?))).collect();
        Env { vars }
    }

    pub fn from_pairs(pairs: &[(&str, &str)]) -> Env {
        Env { vars: pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect() }
    }

    /// A variable's value; unset and blank are the same.
    pub fn get(&self, name: &str) -> Option<&str> {
        self.vars.get(name).map(|v| v.trim()).filter(|v| !v.is_empty())
    }
}

/// Display protocol of the session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SessionType {
    Wayland,
    X11,
    Unknown,
}

impl SessionType {
    pub fn name(self) -> &'static str {
        match self {
            SessionType::Wayland => "Wayland",
            SessionType::X11 => "X11",
            SessionType::Unknown => "unknown",
        }
    }
}

/// What was found about the running desktop.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Detection {
    pub desktop: DesktopKind,
    /// `backend` in config.toml chose the desktop.
    pub configured: bool,
    pub session: SessionType,
    /// An X server (Xwayland or Xorg) is listening at `$DISPLAY`.
    pub x11: bool,
    /// The compositor offers a data-control clipboard; None when not probed.
    pub data_control: Option<bool>,
    /// The compositor offers layer-shell; None when not probed.
    pub layer_shell: Option<bool>,
}

impl Detection {
    /// A detection result with nothing probed and no X display.
    pub fn of(desktop: DesktopKind, session: SessionType) -> Detection {
        Detection { desktop, configured: false, session, x11: false, data_control: None, layer_shell: None }
    }
}

/// The desktop from the environment alone.
pub fn detect_desktop(env: &Env) -> DesktopKind {
    if env.get("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        return DesktopKind::Hyprland;
    }
    if env.get("SWAYSOCK").is_some() {
        return DesktopKind::Sway;
    }
    if env.get("NIRI_SOCKET").is_some() {
        return DesktopKind::Wlroots;
    }
    // A colon-separated list, e.g. "ubuntu:GNOME"; the first known name wins.
    for name in env.get("XDG_CURRENT_DESKTOP").unwrap_or("").split(':') {
        let kind = match name.trim().to_ascii_lowercase().as_str() {
            "hyprland" => DesktopKind::Hyprland,
            "sway" => DesktopKind::Sway,
            "kde" => DesktopKind::Kde,
            "gnome" => DesktopKind::Gnome,
            "xfce" => DesktopKind::Xfce,
            _ => continue,
        };
        return kind;
    }
    match session_type(env) {
        SessionType::X11 => DesktopKind::X11,
        SessionType::Wayland => DesktopKind::Wlroots,
        SessionType::Unknown => DesktopKind::Unknown,
    }
}

/// Wayland or X11: `XDG_SESSION_TYPE` when it says, else which display variables are set.
pub fn session_type(env: &Env) -> SessionType {
    match env.get("XDG_SESSION_TYPE").map(str::to_ascii_lowercase).as_deref() {
        Some("wayland") => return SessionType::Wayland,
        Some("x11") => return SessionType::X11,
        _ => {}
    }
    if env.get("WAYLAND_DISPLAY").is_some() {
        SessionType::Wayland
    } else if env.get("DISPLAY").is_some() {
        SessionType::X11
    } else {
        SessionType::Unknown
    }
}

/// Socket of a local X display: ":0", "unix:0" and ":1.0" map to `/tmp/.X11-unix/X<n>`.
/// None for remote displays ("host:0") and malformed values.
pub fn x11_socket(display: &str) -> Option<PathBuf> {
    let (host, rest) = display.trim().rsplit_once(':')?;
    if !(host.is_empty() || host == "unix") {
        return None;
    }
    let number = rest.split('.').next()?;
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(PathBuf::from(X11_SOCKET_DIR).join(format!("X{number}")))
}

/// Is an X server listening at `$DISPLAY`? A remote display is taken on trust.
pub fn x11_reachable(env: &Env) -> bool {
    let Some(display) = env.get("DISPLAY") else { return false };
    match x11_socket(display) {
        Some(socket) => socket.exists(),
        None => display.contains(':'),
    }
}

/// Detect the desktop of this process: the configured `backend`, else the environment. Only
/// the X display is probed here; see [`probe_data_control`] for the clipboard.
pub fn detect(cfg: &Config) -> Detection {
    detect_in(cfg, &Env::from_process())
}

/// [`detect`] with a given environment.
pub fn detect_in(cfg: &Config, env: &Env) -> Detection {
    match cfg.backend_kind() {
        Some(desktop) => Detection { configured: true, ..for_desktop(desktop, env) },
        None => for_desktop(detect_desktop(env), env),
    }
}

/// What `env` offers when running `desktop`.
pub fn for_desktop(desktop: DesktopKind, env: &Env) -> Detection {
    Detection { x11: x11_reachable(env), ..Detection::of(desktop, session_type(env)) }
}

/// The desktop's name for people, for use within a sentence.
pub fn desktop_title(desktop: DesktopKind) -> &'static str {
    match desktop {
        DesktopKind::Hyprland => "Hyprland",
        DesktopKind::Sway => "sway",
        DesktopKind::Kde => "KDE Plasma",
        DesktopKind::Gnome => "GNOME",
        DesktopKind::Xfce => "XFCE",
        DesktopKind::Wlroots => "this Wayland compositor",
        DesktopKind::X11 => "this X11 desktop",
        DesktopKind::Unknown => "this desktop",
    }
}

/// The desktop as a noun on its own, as in "Desktop: KDE Plasma".
pub fn desktop_label(desktop: DesktopKind) -> &'static str {
    match desktop {
        DesktopKind::Wlroots => "another Wayland compositor",
        DesktopKind::X11 => "an Xorg desktop",
        DesktopKind::Unknown => "an unrecognised desktop",
        named => desktop_title(named),
    }
}

/// Does the Wayland compositor offer a data-control clipboard? None without a Wayland
/// connection. Blocks for at most a second.
pub async fn probe_data_control() -> Option<bool> {
    use wl_clipboard_rs::paste::{self, ClipboardType, Error, Seat};
    let task = tokio::task::spawn_blocking(|| {
        match paste::get_mime_types(ClipboardType::Regular, Seat::Unspecified) {
            Ok(_) | Err(Error::NoSeats | Error::ClipboardEmpty | Error::NoMimeType | Error::SeatNotFound) => {
                Some(true)
            }
            Err(Error::MissingProtocol { .. }) => Some(false),
            Err(_) => None,
        }
    });
    tokio::time::timeout(Duration::from_secs(1), task).await.ok()?.ok()?
}

/// What a desktop can do, from the cross-desktop table in docs/desktops.md.
pub fn capabilities(det: &Detection) -> Capabilities {
    let x11 = det.x11;
    let layer_shell = det.layer_shell != Some(false);
    if det.desktop == DesktopKind::Hyprland {
        return Capabilities {
            modal_keys: true,
            click_outside: true,
            cursor: true,
            overlay: OverlayKind::LayerShell,
            copy_needs_consent: false,
            can_forward: true,
        };
    }
    if det.session == SessionType::X11 {
        if !x11 {
            // Without the X server nothing reaches the game, and there is no layer-shell.
            return Capabilities { overlay: OverlayKind::PlainWindow, ..Capabilities::default() };
        }
        // Any Xorg session: grabs, XTEST and an override-redirect popup.
        return Capabilities {
            modal_keys: true,
            click_outside: false,
            cursor: true,
            overlay: OverlayKind::X11Popup,
            copy_needs_consent: false,
            can_forward: true,
        };
    }
    let overlay = |kind: OverlayKind| if layer_shell { kind } else { OverlayKind::PlainWindow };
    match det.desktop {
        DesktopKind::Sway => Capabilities {
            modal_keys: true,
            click_outside: false,
            cursor: x11,
            overlay: overlay(OverlayKind::LayerShell),
            copy_needs_consent: false,
            // X11 grabs only take the keys while the game is focused; sway binds take them
            // everywhere.
            can_forward: x11,
        },
        DesktopKind::Kde => Capabilities {
            modal_keys: x11,
            click_outside: false,
            cursor: x11,
            overlay: overlay(OverlayKind::LayerShell),
            copy_needs_consent: x11,
            can_forward: x11,
        },
        // Mutter has no layer-shell: the card is a normal window it places.
        DesktopKind::Gnome => Capabilities {
            modal_keys: false,
            click_outside: false,
            cursor: false,
            overlay: OverlayKind::PlainWindow,
            copy_needs_consent: x11,
            can_forward: x11,
        },
        DesktopKind::Xfce | DesktopKind::Wlroots | DesktopKind::X11 => Capabilities {
            modal_keys: x11,
            click_outside: false,
            cursor: x11,
            overlay: overlay(OverlayKind::LayerShell),
            copy_needs_consent: false,
            can_forward: x11,
        },
        DesktopKind::Hyprland | DesktopKind::Unknown => {
            Capabilities { overlay: overlay(OverlayKind::LayerShell), ..Capabilities::default() }
        }
    }
}

/// Put the daemon's backend together from the desktop's own IPC (`native`) and the X11
/// bridge, if it connected.
///
/// Hyprland does everything itself. Elsewhere the bridge handles the Xwayland game: focus,
/// pointer, the copy keystroke and the hotkey grabs. Modal keys stay with sway's modes, the
/// clipboard with data-control when the compositor has it.
pub fn compose(det: &Detection, native: Backend, x11: Option<Backend>) -> Backend {
    let det = Detection { x11: x11.is_some(), ..det.clone() };
    let caps = capabilities(&det);
    let Some(x) = x11.filter(|_| det.desktop != DesktopKind::Hyprland) else {
        return Backend { desktop: det.desktop, caps, ..native };
    };
    Backend {
        desktop: det.desktop,
        caps,
        focus: x.focus,
        pointer: x.pointer,
        keys: x.keys,
        clipboard: if det.data_control == Some(true) { native.clipboard } else { x.clipboard },
        modal: if det.desktop == DesktopKind::Sway { native.modal } else { x.modal },
        hotkeys: x.hotkeys,
        opener: native.opener,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::backend::{BackendError, BackendResult, BoxFuture, Focus, Modal, Mode, WindowInfo};
    use std::sync::Arc;

    fn env(pairs: &[(&str, &str)]) -> Env {
        Env::from_pairs(pairs)
    }

    #[test]
    fn desktop_detection_table() {
        let wl = ("WAYLAND_DISPLAY", "wayland-1");
        let x = ("DISPLAY", ":0");
        let cases: &[(&[(&str, &str)], DesktopKind)] = &[
            (
                &[("HYPRLAND_INSTANCE_SIGNATURE", "abc_123"), ("XDG_CURRENT_DESKTOP", "Hyprland"), wl],
                DesktopKind::Hyprland,
            ),
            // Hyprland's signature wins over everything after it.
            (
                &[("HYPRLAND_INSTANCE_SIGNATURE", "abc"), ("SWAYSOCK", "/run/user/1000/sway-ipc.sock")],
                DesktopKind::Hyprland,
            ),
            (
                &[("SWAYSOCK", "/run/user/1000/sway-ipc.1000.42.sock"), ("XDG_CURRENT_DESKTOP", "sway"), wl],
                DesktopKind::Sway,
            ),
            (
                &[("NIRI_SOCKET", "/run/user/1000/niri.sock"), ("XDG_CURRENT_DESKTOP", "niri"), wl],
                DesktopKind::Wlroots,
            ),
            (&[("XDG_CURRENT_DESKTOP", "KDE"), ("XDG_SESSION_TYPE", "wayland"), wl, x], DesktopKind::Kde),
            (&[("XDG_CURRENT_DESKTOP", "ubuntu:GNOME"), wl], DesktopKind::Gnome),
            (&[("XDG_CURRENT_DESKTOP", "GNOME-Classic:GNOME"), wl], DesktopKind::Gnome),
            (&[("XDG_CURRENT_DESKTOP", "XFCE"), ("XDG_SESSION_TYPE", "x11"), x], DesktopKind::Xfce),
            // Plasma on Xorg is still KDE; the session type tells them apart.
            (&[("XDG_CURRENT_DESKTOP", "KDE"), ("XDG_SESSION_TYPE", "x11"), x], DesktopKind::Kde),
            (&[("XDG_CURRENT_DESKTOP", "i3"), x], DesktopKind::X11),
            (&[("XDG_CURRENT_DESKTOP", "X-Cinnamon"), ("XDG_SESSION_TYPE", "x11"), x], DesktopKind::X11),
            (&[("XDG_CURRENT_DESKTOP", "labwc:wlroots"), wl, x], DesktopKind::Wlroots),
            (&[wl], DesktopKind::Wlroots),
            (&[x], DesktopKind::X11),
            // Blank values count as unset.
            (&[("HYPRLAND_INSTANCE_SIGNATURE", " "), ("SWAYSOCK", "")], DesktopKind::Unknown),
            (&[], DesktopKind::Unknown),
        ];
        for (vars, want) in cases {
            assert_eq!(detect_desktop(&env(vars)), *want, "{vars:?}");
        }
    }

    #[test]
    fn session_types() {
        assert_eq!(session_type(&env(&[("XDG_SESSION_TYPE", "wayland")])), SessionType::Wayland);
        assert_eq!(
            session_type(&env(&[("XDG_SESSION_TYPE", "x11"), ("WAYLAND_DISPLAY", "w")])),
            SessionType::X11
        );
        assert_eq!(session_type(&env(&[("XDG_SESSION_TYPE", "tty"), ("DISPLAY", ":0")])), SessionType::X11);
        assert_eq!(
            session_type(&env(&[("WAYLAND_DISPLAY", "wayland-0"), ("DISPLAY", ":0")])),
            SessionType::Wayland
        );
        assert_eq!(session_type(&env(&[])), SessionType::Unknown);
    }

    #[test]
    fn config_backend_overrides_detection() {
        let e = env(&[("HYPRLAND_INSTANCE_SIGNATURE", "abc"), ("WAYLAND_DISPLAY", "wayland-1")]);
        let det = detect_in(&Config::default(), &e);
        assert_eq!(
            (det.desktop, det.configured, det.session),
            (DesktopKind::Hyprland, false, SessionType::Wayland)
        );
        let cfg = Config { backend: "sway".into(), ..Config::default() };
        let det = detect_in(&cfg, &e);
        assert_eq!((det.desktop, det.configured), (DesktopKind::Sway, true));
    }

    #[test]
    fn x11_display_sockets() {
        assert_eq!(x11_socket(":0"), Some(PathBuf::from("/tmp/.X11-unix/X0")));
        assert_eq!(x11_socket(":12.0"), Some(PathBuf::from("/tmp/.X11-unix/X12")));
        assert_eq!(x11_socket("unix:1"), Some(PathBuf::from("/tmp/.X11-unix/X1")));
        assert_eq!(x11_socket("remote:0"), None);
        assert_eq!(x11_socket(":"), None);
        assert_eq!(x11_socket(":x"), None);
        assert_eq!(x11_socket("0"), None);
        assert!(!x11_reachable(&env(&[])));
        assert!(!x11_reachable(&env(&[("DISPLAY", ":98765")])));
        assert!(x11_reachable(&env(&[("DISPLAY", "remote:0")])));
    }

    #[test]
    fn desktop_names() {
        assert_eq!(desktop_label(DesktopKind::Kde), "KDE Plasma");
        assert_eq!(desktop_label(DesktopKind::Wlroots), "another Wayland compositor");
        assert_eq!(desktop_label(DesktopKind::X11), "an Xorg desktop");
        assert_eq!(desktop_title(DesktopKind::X11), "this X11 desktop");
    }

    fn det(desktop: DesktopKind, session: SessionType, x11: bool) -> Detection {
        Detection { x11, ..Detection::of(desktop, session) }
    }

    #[test]
    fn capability_table() {
        use DesktopKind::{Gnome, Hyprland, Kde, Sway, Wlroots, Xfce};
        use SessionType::Wayland;
        let caps = |d, s, x| capabilities(&det(d, s, x));

        let hypr = caps(Hyprland, Wayland, false);
        assert!(hypr.modal_keys && hypr.click_outside && hypr.cursor && hypr.can_forward);
        assert_eq!(hypr.overlay, OverlayKind::LayerShell);

        let sway = caps(Sway, Wayland, true);
        assert!(sway.modal_keys && sway.cursor && sway.can_forward && !sway.click_outside);
        let sway = caps(Sway, Wayland, false);
        assert!(sway.modal_keys && !sway.cursor && !sway.can_forward);

        let kde = caps(Kde, Wayland, true);
        assert!(kde.modal_keys && kde.copy_needs_consent && !kde.click_outside);
        assert_eq!(kde.overlay, OverlayKind::LayerShell);

        let gnome = caps(Gnome, Wayland, true);
        assert_eq!(gnome.overlay, OverlayKind::PlainWindow);
        assert!(!gnome.modal_keys && !gnome.cursor && gnome.copy_needs_consent);

        for d in [DesktopKind::X11, Xfce, Kde, Gnome] {
            let xorg = caps(d, SessionType::X11, true);
            assert_eq!(xorg.overlay, OverlayKind::X11Popup, "{d}");
            assert!(xorg.modal_keys && xorg.cursor && !xorg.copy_needs_consent && !xorg.click_outside, "{d}");
            let lost = caps(d, SessionType::X11, false);
            assert_eq!(
                lost,
                Capabilities { overlay: OverlayKind::PlainWindow, ..Capabilities::default() },
                "{d}"
            );
        }

        let wlr = caps(Wlroots, Wayland, false);
        assert!(!wlr.modal_keys && !wlr.cursor);
        let no_layer_shell = Detection { layer_shell: Some(false), ..det(Wlroots, Wayland, true) };
        assert_eq!(capabilities(&no_layer_shell).overlay, OverlayKind::PlainWindow);
        assert_eq!(caps(DesktopKind::Unknown, SessionType::Unknown, false), Capabilities::default());
    }

    /// Reports which source answered.
    struct Named(&'static str);

    impl Focus for Named {
        fn focused(&self) -> BoxFuture<'_, BackendResult<Option<WindowInfo>>> {
            Box::pin(std::future::ready(Err(BackendError::Failed(self.0.into()))))
        }
    }

    impl Modal for Named {
        fn set(&self, _mode: Mode) -> BoxFuture<'_, BackendResult<()>> {
            Box::pin(std::future::ready(Err(BackendError::Failed(self.0.into()))))
        }
    }

    fn named(desktop: DesktopKind, name: &'static str) -> Backend {
        let n = Arc::new(Named(name));
        Backend { focus: n.clone(), modal: n, ..Backend::unsupported(desktop) }
    }

    async fn sources(b: &Backend) -> (String, String) {
        let name = |r: Result<_, BackendError>| match r {
            Err(BackendError::Failed(n)) => n,
            other => format!("{other:?}"),
        };
        (name(b.focus.focused().await.map(|_| ())), name(b.modal.set(Mode::Card).await))
    }

    #[tokio::test]
    async fn compose_picks_one_source_per_job() {
        let sway = det(DesktopKind::Sway, SessionType::Wayland, true);
        let b = compose(&sway, named(DesktopKind::Sway, "sway"), Some(named(DesktopKind::X11, "x11")));
        assert_eq!(sources(&b).await, ("x11".into(), "sway".into()));
        assert_eq!(b.desktop, DesktopKind::Sway);
        assert!(b.caps.cursor);

        // No bridge: sway alone, and the capabilities say so.
        let b = compose(&sway, named(DesktopKind::Sway, "sway"), None);
        assert_eq!(sources(&b).await, ("sway".into(), "sway".into()));
        assert!(!b.caps.cursor && !b.caps.can_forward);

        let kde = det(DesktopKind::Kde, SessionType::Wayland, true);
        let b = compose(&kde, Backend::unsupported(DesktopKind::Kde), Some(named(DesktopKind::X11, "x11")));
        assert_eq!(sources(&b).await, ("x11".into(), "x11".into()));

        let hypr = det(DesktopKind::Hyprland, SessionType::Wayland, true);
        let b = compose(&hypr, named(DesktopKind::Hyprland, "hypr"), Some(named(DesktopKind::X11, "x11")));
        assert_eq!(sources(&b).await, ("hypr".into(), "hypr".into()));

        let none = compose(&kde, Backend::unsupported(DesktopKind::Kde), None);
        assert_eq!(none.focus.focused().await, Err(BackendError::Unsupported));

        // An Xorg session whose X server could not be reached offers nothing.
        let xorg = det(DesktopKind::Xfce, SessionType::X11, true);
        let b = compose(&xorg, Backend::unsupported(DesktopKind::Xfce), None);
        assert_eq!(b.focus.focused().await, Err(BackendError::Unsupported));
        assert!(!b.caps.modal_keys && !b.caps.cursor && !b.caps.can_forward);
        assert_eq!(b.caps.overlay, OverlayKind::PlainWindow);
        let b = compose(&xorg, Backend::unsupported(DesktopKind::Xfce), Some(named(DesktopKind::X11, "x11")));
        assert_eq!(sources(&b).await, ("x11".into(), "x11".into()));
        assert_eq!(b.caps.overlay, OverlayKind::X11Popup);
    }
}
