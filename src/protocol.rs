//! Messages between the daemon core (tokio side), the GTK UI (main thread), and the
//! `poe2-pricer trigger` CLI (unix socket). Always compiled, independent of the `gui` feature.

use crate::config::{Config, TriggerMode};
use crate::desktop::backend::{Capabilities, DesktopKind};
use crate::desktop::setup::SetupState;
use crate::model::{ErrorKind, Item, PriceResult, QueryPlan};
use serde::{Deserialize, Serialize};

/// Socket command from `poe2-pricer trigger <cmd>`: one JSON line in, one JSON line (`Reply`) out.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum Command {
    /// Copy the hovered item and show the compact overlay. `forward` is the hotkey ("MODS,
    /// KEY") that fired the bind, passed on to non-game windows; None = `hotkey_check`.
    Check {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        forward: Option<String>,
    },
    /// Copy the hovered item (or reuse the shown one) and open the details view. `forward`
    /// as for `Check`; None = `hotkey_details`.
    Details {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        forward: Option<String>,
    },
    /// Close the overlay.
    Close,
    /// A mouse button was pressed somewhere (non-consuming bind in the overlay submaps): the
    /// overlay closes unless the pointer is over it.
    Click,
    /// Price this text directly (used by tests and `poe2-pricer trigger --text`).
    CheckText {
        text: String,
    },
    /// Bring the app window (`poe2-pricer app`) to the front. Fails (`ok: false`) when the
    /// running instance has no window (`poe2-pricer daemon`). `token` is the xdg-activation
    /// token the launcher gave the second `app` process (`XDG_ACTIVATION_TOKEN`), so the
    /// compositor lets the window take focus.
    Show {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        token: Option<String>,
    },
    /// Stop the running instance (daemon or app).
    Quit,
    Ping,
}

/// Answer to a socket `Command`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reply {
    pub ok: bool,
    #[serde(default)]
    pub message: Option<String>,
    /// Set on failure when the text was not a Path of Exile 2 item (`trigger` exits 2).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub not_an_item: bool,
}

/// Where to show the overlay: monitor-local logical coordinates of the cursor.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Anchor {
    /// Connector name, e.g. "DP-1" (matches GdkMonitor::connector()). None = default monitor.
    pub monitor: Option<String>,
    pub x: i32,
    pub y: i32,
    /// Logical size of that monitor, for clamping.
    pub monitor_width: i32,
    pub monitor_height: i32,
}

/// Which part of the UI a check started from, so its answer goes back there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Origin {
    /// The overlay card (hotkey or details view).
    #[default]
    Overlay,
    /// The app window.
    Window,
}

/// Engine state for the status view.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EngineState {
    /// Loading trade data.
    #[default]
    Loading,
    Ready,
    /// The last attempt failed with this message; retrying.
    Failed(String),
}

/// What the daemon knows about the session, for the app window's status view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatusSnapshot {
    pub desktop: DesktopKind,
    pub capabilities: Capabilities,
    pub trigger_mode: TriggerMode,
    /// Whether the desktop binds for the hotkeys are installed and current.
    pub hotkeys: SetupState,
    /// Last time the game window had focus (unix seconds).
    #[serde(default)]
    pub game_seen_unix: Option<u64>,
    #[serde(default)]
    pub engine: EngineState,
    /// Trade league in use, once known.
    #[serde(default)]
    pub league: Option<String>,
    /// Searches are blocked by the rate limit until then (unix seconds).
    #[serde(default)]
    pub rate_limited_until_unix: Option<u64>,
}

/// The config values the UI uses.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiConfig {
    pub overlay_timeout_s: u32,
    pub hotkey_check: String,
    pub hotkey_details: String,
}

impl From<&Config> for UiConfig {
    fn from(cfg: &Config) -> UiConfig {
        UiConfig {
            overlay_timeout_s: cfg.overlay_timeout_s,
            hotkey_check: cfg.hotkey_check.clone(),
            hotkey_details: cfg.hotkey_details.clone(),
        }
    }
}

/// Core → UI.
#[derive(Debug, Clone)]
pub enum UiEvent {
    /// Item parsed, pricing in progress. Show compact card with spinner. `seq` numbers the
    /// showing (see `UiRequest::Closed`).
    Loading { item: Box<Item>, anchor: Option<Anchor>, seq: u64, origin: Origin },
    /// Pricing finished (also sent after a details-view re-search).
    Result { item: Box<Item>, plan: Box<QueryPlan>, result: Box<PriceResult>, origin: Origin },
    /// Pricing failed or was rate limited. `message` is the whole text, `kind` the short
    /// title and `detail` the line under it. `retry_after_s` set when rate limited.
    Error {
        message: String,
        retry_after_s: Option<u64>,
        kind: ErrorKind,
        detail: Option<String>,
        origin: Origin,
    },
    /// Short message with no item (e.g. "No item under cursor"). `seq` as for `Loading`.
    Toast { message: String, anchor: Option<Anchor>, seq: u64 },
    /// Switch the current card to details mode (keyboard exclusive).
    ShowDetails,
    /// A mouse click happened somewhere while the card was up: close it unless the pointer
    /// is over the card.
    Click,
    /// Bring the app window to the front (a second `poe2-pricer app` was launched), with the
    /// launcher's activation token when there is one.
    ShowWindow { token: Option<String> },
    /// The core already closed the card (pricing cancelled, submap left); the UI hides it
    /// without answering `Closed`.
    Close,
    /// Session status changed.
    Status(Box<StatusSnapshot>),
    /// What the desktop backend can do (sent once at start).
    Capabilities(Capabilities),
    /// Currency icons finished downloading; redraw prices that lacked them.
    IconsReady,
    /// The config the UI uses changed.
    Config(UiConfig),
}

/// UI → core.
#[derive(Debug, Clone)]
pub enum UiRequest {
    /// Re-run pricing with an edited plan (details view Search button).
    Search { item: Box<Item>, plan: Box<QueryPlan>, origin: Origin },
    /// Fallback window: user pasted text and pressed Check.
    CheckText { text: String, origin: Origin },
    /// Price the last search of `origin` again with its plan (after an error).
    Retry { origin: Origin },
    /// Open the trade site with this plan's search. A failure goes to `origin`.
    OpenSearch { plan: Box<QueryPlan>, origin: Origin },
    /// Use this config from now on (settings were saved).
    ApplyConfig(Box<Config>),
    /// Open a URL in the default browser (core runs `xdg-open`). A failure goes to `origin`.
    OpenUrl { url: String, origin: Origin },
    /// Overlay was closed by the user or timeout; core leaves the Hyprland submap. `seq` is
    /// the one of the last `Loading`/`Toast` the UI saw: a `Closed` that crossed a newer
    /// showing (sent before the UI got it) is stale and ignored by the core.
    Closed { seq: u64 },
    /// UI entered details mode (keyboard exclusive) for showing `seq`; core switches to the
    /// details submap (mouse clicks and the hotkeys only, so typed keys reach the editor).
    DetailsOpened { seq: u64 },
    /// UI left details mode but still shows a card (a toast or message replaced it): core
    /// goes back to the card submap, where Esc closes it.
    DetailsClosed { seq: u64 },
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::desktop::backend::OverlayKind;

    fn round_trip<T: Serialize + serde::de::DeserializeOwned + PartialEq + std::fmt::Debug>(v: &T) {
        let json = serde_json::to_string(v).unwrap();
        assert_eq!(&serde_json::from_str::<T>(&json).unwrap(), v, "{json}");
    }

    #[test]
    fn status_round_trip() {
        let status = StatusSnapshot {
            desktop: DesktopKind::Sway,
            capabilities: Capabilities {
                modal_keys: true,
                cursor: true,
                overlay: OverlayKind::X11Popup,
                copy_needs_consent: true,
                ..Capabilities::default()
            },
            trigger_mode: TriggerMode::Copy,
            hotkeys: SetupState::Unsupported("setup does not support sway".into()),
            game_seen_unix: Some(1_700_000_000),
            engine: EngineState::Failed("no connection".into()),
            league: Some("Standard".into()),
            rate_limited_until_unix: None,
        };
        round_trip(&status);
        for hotkeys in [SetupState::Missing, SetupState::Outdated, SetupState::Current] {
            round_trip(&StatusSnapshot { hotkeys, engine: EngineState::Ready, ..status.clone() });
        }
    }

    #[test]
    fn status_optional_fields_default() {
        let json = r#"{"desktop":"hyprland","capabilities":{"modal_keys":true,"click_outside":true,
            "cursor":true,"overlay":"layer_shell","copy_needs_consent":false,"can_forward":true},
            "trigger_mode":"hotkey","hotkeys":"current"}"#;
        let s: StatusSnapshot = serde_json::from_str(json).unwrap();
        assert_eq!(s.engine, EngineState::Loading);
        assert_eq!((s.game_seen_unix, s.league, s.rate_limited_until_unix), (None, None, None));
    }

    #[test]
    fn small_types_round_trip() {
        round_trip(&Origin::Overlay);
        round_trip(&Origin::Window);
        assert_eq!(serde_json::to_string(&Origin::Window).unwrap(), "\"window\"");
        round_trip(&UiConfig::from(&Config::default()));
        round_trip(&Command::Check { forward: Some("CTRL, D".into()) });
        round_trip(&Command::Show { token: None });
    }
}
