//! Messages between the daemon core (tokio side), the GTK UI (main thread), and the
//! `poe2-pricer trigger` CLI (unix socket). Always compiled, independent of the `gui` feature.

use crate::model::{Item, PriceResult, QueryPlan};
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

/// Core → UI.
#[derive(Debug, Clone)]
pub enum UiEvent {
    /// Item parsed, pricing in progress. Show compact card with spinner. `seq` numbers the
    /// showing (see `UiRequest::Closed`).
    Loading { item: Box<Item>, anchor: Option<Anchor>, seq: u64 },
    /// Pricing finished (also sent after a details-view re-search).
    Result { item: Box<Item>, plan: Box<QueryPlan>, result: Box<PriceResult> },
    /// Pricing failed or was rate limited. `retry_after_s` set when rate limited.
    Error { message: String, retry_after_s: Option<u64> },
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
}

/// UI → core.
#[derive(Debug, Clone)]
pub enum UiRequest {
    /// Re-run pricing with an edited plan (details view Search button).
    Search { item: Box<Item>, plan: Box<QueryPlan> },
    /// Fallback window: user pasted text and pressed Check.
    CheckText { text: String },
    /// Open a URL in the default browser (core runs `xdg-open`).
    OpenUrl { url: String },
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
