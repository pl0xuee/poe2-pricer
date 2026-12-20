//! Desktop backends: what the daemon needs from the session (focused window, cursor, key
//! presses, clipboard, modal keys, hotkeys, opening links), one trait per job so a backend
//! can mix sources, e.g. sway for modal keys and X11 for talking to an Xwayland game.
//!
//! Every method has a default that reports [`BackendError::Unsupported`] (or "nothing"), so a
//! backend implements only what its desktop can do; [`Capabilities`] tells the daemon and the
//! UI what to expect.

pub mod detect;
pub mod sway;

use crate::config::Config;
use crate::keycombo::{KeyCombo, Mods};
use crate::protocol::{Anchor, Command};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::str::FromStr;
use std::sync::Arc;
use tokio::sync::mpsc;

pub mod hyprland;
pub mod x11;

/// Boxed future returned by the backend traits (they are used as trait objects).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Why a backend operation did not happen.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum BackendError {
    #[error("not supported on this desktop")]
    Unsupported,
    #[error("{0}")]
    Failed(String),
}

/// Result of a backend operation.
pub type BackendResult<T> = Result<T, BackendError>;

fn unsupported<'a, T: Send + 'a>() -> BoxFuture<'a, BackendResult<T>> {
    Box::pin(std::future::ready(Err(BackendError::Unsupported)))
}

/// A window, in the id space of the backend that reported it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowRef {
    /// Hyprland window address, "0x55d5c8b3b1a0".
    Hypr(String),
    /// sway container id.
    SwayCon(i64),
    /// X11 window id.
    X11(u32),
    /// No way to address the window.
    None,
}

/// A top-level window.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowInfo {
    pub id: WindowRef,
    /// Window class (X11 `WM_CLASS`, Wayland app id).
    pub class: String,
    pub title: String,
    /// An X11 client running through Xwayland.
    pub xwayland: bool,
}

impl WindowInfo {
    /// Is this the game window (see [`is_game`])?
    pub fn is_game(&self, cfg: &Config) -> bool {
        is_game(cfg, &self.class, &self.title)
    }
}

/// Is a window with this class and title the game? The class must match exactly, or the
/// whole title (exact, so a browser tab named "Path of Exile 2 Trade" is not the game).
/// Empty config values never match.
pub fn is_game(cfg: &Config, class: &str, title: &str) -> bool {
    let want_class = cfg.game_window_class.trim();
    let want_title = cfg.game_window_title.trim();
    (!want_class.is_empty() && class == want_class) || (!want_title.is_empty() && title.trim() == want_title)
}

/// The game's "advanced copy" shortcut, Ctrl+Alt+C.
pub fn copy_combo() -> KeyCombo {
    KeyCombo { mods: Mods::CTRL | Mods::ALT, key: "C".into() }
}

/// Which window has the keyboard.
pub trait Focus: Send + Sync {
    /// The focused window; `Ok(None)` when no window has focus.
    fn focused(&self) -> BoxFuture<'_, BackendResult<Option<WindowInfo>>> {
        unsupported()
    }
}

/// Where the pointer is.
pub trait Pointer: Send + Sync {
    /// Overlay anchor at the cursor; None places the card on the default monitor.
    fn anchor(&self) -> BoxFuture<'_, Option<Anchor>> {
        Box::pin(std::future::ready(None))
    }
}

/// Synthetic key presses.
pub trait Keys: Send + Sync {
    /// Press `combo` once in `target`.
    fn send<'a>(&'a self, combo: &'a KeyCombo, target: &'a WindowRef) -> BoxFuture<'a, BackendResult<()>> {
        let _ = (combo, target);
        unsupported()
    }
}

/// What the clipboard holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClipContent {
    Empty,
    Text(String),
    /// Something that is not text (an image, files).
    Other,
}

/// The text clipboard.
pub trait Clipboard: Send + Sync {
    /// Current text; `Ok(None)` when the clipboard is empty or holds no text.
    fn read(&self) -> BoxFuture<'_, BackendResult<Option<String>>> {
        unsupported()
    }
    /// Replace the clipboard with `text`.
    fn write(&self, text: String) -> BoxFuture<'_, BackendResult<()>> {
        let _ = text;
        unsupported()
    }
    /// Empty the clipboard.
    fn clear(&self) -> BoxFuture<'_, BackendResult<()>> {
        unsupported()
    }
    /// Wait for copied text that starts with `header`; `Ok(None)` on timeout.
    fn wait_for_item<'a>(&'a self, header: &'a str) -> BoxFuture<'a, BackendResult<Option<String>>> {
        let _ = header;
        unsupported()
    }
    /// What the clipboard holds. The default can't see non-text content and reports it as
    /// empty.
    fn content(&self) -> BoxFuture<'_, BackendResult<ClipContent>> {
        Box::pin(async move {
            Ok(match self.read().await? {
                Some(text) => ClipContent::Text(text),
                None => ClipContent::Empty,
            })
        })
    }
    /// Every new clipboard text from now on; None when the clipboard can't be watched.
    fn watch(&self) -> Option<mpsc::Receiver<String>> {
        None
    }
}

/// Keyboard state while the overlay is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    /// No card: the desktop's normal keys.
    Off,
    /// A card is shown: Esc closes it, Enter opens details.
    Card,
    /// The details view has the keyboard: only the hotkeys and mouse clicks are taken.
    Details,
}

/// Modal key handling while a card is shown (Hyprland submaps, sway modes, X11 grabs).
pub trait Modal: Send + Sync {
    /// Switch to the key handling for `mode`.
    fn set(&self, mode: Mode) -> BoxFuture<'_, BackendResult<()>> {
        let _ = mode;
        unsupported()
    }
}

/// A hotkey source the daemon owns (X11 grabs), as opposed to binds the desktop runs.
pub trait HotkeySource: Send + Sync {
    /// Start sending `Command::Check` / `Command::Details` on `tx` when the hotkeys fire.
    fn start(&self, tx: mpsc::UnboundedSender<Command>) -> BackendResult<()> {
        let _ = tx;
        Err(BackendError::Unsupported)
    }
    /// Take up the hotkeys and the game window match of a changed config.
    fn reconfigure(&self, cfg: &Config) -> BoxFuture<'static, BackendResult<()>> {
        let _ = cfg;
        Box::pin(std::future::ready(Ok(())))
    }
}

/// Opens links in the user's browser.
pub trait Opener: Send + Sync {
    /// Open an http(s) URL. The default runs `xdg-open`.
    fn open_url<'a>(&'a self, url: &'a str) -> BoxFuture<'a, BackendResult<()>> {
        Box::pin(std::future::ready(xdg_open(url)))
    }
}

/// Run `xdg-open url` detached from the daemon's process group. Needs a tokio runtime.
pub fn xdg_open(url: &str) -> BackendResult<()> {
    let mut cmd = tokio::process::Command::new("xdg-open");
    cmd.arg(url)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .process_group(0);
    match cmd.spawn() {
        Ok(mut child) => {
            // Reap it so it doesn't linger as a zombie.
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
            Ok(())
        }
        Err(e) => Err(BackendError::Failed(format!("Could not run xdg-open: {e}"))),
    }
}

/// How the overlay card is shown.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKind {
    /// wlr layer-shell surface above the game.
    #[default]
    LayerShell,
    /// X11 override-redirect popup at the cursor.
    X11Popup,
    /// A normal window the compositor places.
    PlainWindow,
}

/// What the current backend can do. The default: a layer-shell card on the default monitor
/// and nothing else.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Capabilities {
    /// Esc / Enter work while a card is shown.
    pub modal_keys: bool,
    /// A click outside the card closes it.
    pub click_outside: bool,
    /// The card opens at the cursor.
    pub cursor: bool,
    pub overlay: OverlayKind,
    /// Sending the copy keystroke asks the user for permission first.
    pub copy_needs_consent: bool,
    /// A hotkey pressed outside the game reaches that window.
    pub can_forward: bool,
}

/// Desktop session kinds; also the values of the `backend` config key besides "auto".
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DesktopKind {
    Hyprland,
    Sway,
    Kde,
    Gnome,
    Xfce,
    /// Another wlroots compositor.
    Wlroots,
    /// An Xorg session.
    X11,
    Unknown,
}

impl DesktopKind {
    /// Every kind a user can choose, as written in the config.
    pub const NAMES: [&str; 7] = ["hyprland", "sway", "kde", "gnome", "xfce", "wlroots", "x11"];

    /// Config name, e.g. "hyprland".
    pub fn name(self) -> &'static str {
        match self {
            DesktopKind::Hyprland => "hyprland",
            DesktopKind::Sway => "sway",
            DesktopKind::Kde => "kde",
            DesktopKind::Gnome => "gnome",
            DesktopKind::Xfce => "xfce",
            DesktopKind::Wlroots => "wlroots",
            DesktopKind::X11 => "x11",
            DesktopKind::Unknown => "unknown",
        }
    }
}

impl fmt::Display for DesktopKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for DesktopKind {
    type Err = String;

    /// One of [`DesktopKind::NAMES`], case-insensitive.
    fn from_str(s: &str) -> Result<DesktopKind, String> {
        let s = s.trim().to_ascii_lowercase();
        Ok(match s.as_str() {
            "hyprland" => DesktopKind::Hyprland,
            "sway" => DesktopKind::Sway,
            "kde" => DesktopKind::Kde,
            "gnome" => DesktopKind::Gnome,
            "xfce" => DesktopKind::Xfce,
            "wlroots" => DesktopKind::Wlroots,
            "x11" => DesktopKind::X11,
            _ => return Err(format!("unknown desktop {s:?} (one of {})", DesktopKind::NAMES.join(", "))),
        })
    }
}

/// Backend with nothing implemented, for parts of a desktop no source covers.
pub struct Unsupported;

impl Focus for Unsupported {}
impl Pointer for Unsupported {}
impl Keys for Unsupported {}
impl Clipboard for Unsupported {}
impl Modal for Unsupported {}
impl HotkeySource for Unsupported {}
impl Opener for Unsupported {}

/// Everything the daemon uses from the desktop.
#[derive(Clone)]
pub struct Backend {
    pub desktop: DesktopKind,
    pub caps: Capabilities,
    pub focus: Arc<dyn Focus>,
    pub pointer: Arc<dyn Pointer>,
    pub keys: Arc<dyn Keys>,
    pub clipboard: Arc<dyn Clipboard>,
    pub modal: Arc<dyn Modal>,
    pub hotkeys: Arc<dyn HotkeySource>,
    pub opener: Arc<dyn Opener>,
}

impl Backend {
    /// A backend that can only open links (`xdg-open`).
    pub fn unsupported(desktop: DesktopKind) -> Backend {
        let none = Arc::new(Unsupported);
        Backend {
            desktop,
            caps: Capabilities::default(),
            focus: none.clone(),
            pointer: none.clone(),
            keys: none.clone(),
            clipboard: none.clone(),
            modal: none.clone(),
            hotkeys: none.clone(),
            opener: none,
        }
    }
}

impl fmt::Debug for Backend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Backend").field("desktop", &self.desktop).field("caps", &self.caps).finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(class: &str, title: &str) -> WindowInfo {
        WindowInfo { id: WindowRef::X11(0x3c00007), class: class.into(), title: title.into(), xwayland: true }
    }

    #[test]
    fn game_window_matching() {
        let cfg = Config::default();
        assert!(window(&cfg.game_window_class, "").is_game(&cfg));
        assert!(window("x", &cfg.game_window_title).is_game(&cfg));
        assert!(!window("firefox", &format!("{} Trade", cfg.game_window_title)).is_game(&cfg));
        let empty = Config { game_window_class: String::new(), game_window_title: String::new(), ..cfg };
        assert!(!window("", "").is_game(&empty));
    }

    #[tokio::test]
    async fn defaults_report_unsupported() {
        let b = Backend::unsupported(DesktopKind::Unknown);
        assert_eq!(b.focus.focused().await, Err(BackendError::Unsupported));
        assert_eq!(b.pointer.anchor().await, None);
        assert_eq!(b.keys.send(&copy_combo(), &WindowRef::None).await, Err(BackendError::Unsupported));
        assert_eq!(b.clipboard.read().await, Err(BackendError::Unsupported));
        assert_eq!(b.clipboard.content().await, Err(BackendError::Unsupported));
        assert_eq!(b.clipboard.wait_for_item("Item Class:").await, Err(BackendError::Unsupported));
        assert!(b.clipboard.watch().is_none());
        assert_eq!(b.modal.set(Mode::Card).await, Err(BackendError::Unsupported));
        let (tx, _rx) = mpsc::unbounded_channel();
        assert_eq!(b.hotkeys.start(tx), Err(BackendError::Unsupported));
        assert_eq!(copy_combo().to_string(), "Ctrl+Alt+C");
    }

    #[test]
    fn desktop_names_round_trip() {
        for name in DesktopKind::NAMES {
            let kind: DesktopKind = name.parse().unwrap();
            assert_eq!(kind.to_string(), name);
            assert_eq!(serde_json::to_string(&kind).unwrap(), format!("\"{name}\""));
        }
        assert_eq!("Hyprland".parse::<DesktopKind>(), Ok(DesktopKind::Hyprland));
        assert!("unknown".parse::<DesktopKind>().is_err());
    }

    #[test]
    fn capabilities_and_windows_round_trip() {
        let caps = Capabilities {
            modal_keys: true,
            click_outside: false,
            cursor: true,
            overlay: OverlayKind::X11Popup,
            copy_needs_consent: true,
            can_forward: false,
        };
        let json = serde_json::to_string(&caps).unwrap();
        assert_eq!(serde_json::from_str::<Capabilities>(&json).unwrap(), caps);
        assert_eq!(serde_json::from_str::<Capabilities>("{}").unwrap(), Capabilities::default());
        for id in
            [WindowRef::Hypr("0x5a1b".into()), WindowRef::SwayCon(42), WindowRef::X11(7), WindowRef::None]
        {
            let w = WindowInfo { id, ..window("game", "game") };
            let json = serde_json::to_string(&w).unwrap();
            assert_eq!(serde_json::from_str::<WindowInfo>(&json).unwrap(), w);
        }
    }
}
