//! Daemon: tokio runtime on a background thread, GTK on the main thread.
//!
//! The core loop owns all state (pricing engine, shown item, in-flight pricing task) and
//! handles socket `Command`s, `UiRequest`s from the UI and pricing results. It never panics on
//! bad input: parse/plan run under `catch_unwind`, pricing runs in its own task.
//!
//! Check flow (docs/ARCHITECTURE.md "Check flow"): active window must be the game (class match
//! or title contains), otherwise the hotkey is forwarded with `sendshortcut`. Then: save
//! clipboard (optional) → write a placeholder → `sendshortcut CTRL ALT, C` to the game → wait
//! for item text → restore → parse → `UiEvent::Loading` (+ submap "poe2-pricer" when a UI shows
//! the card) → price → `Result`/`Error`.

use crate::config::Config;
use crate::desktop::hypr::{self, ActiveWindow, CursorPos, Hypr, Monitor};
use crate::desktop::{backend, clip, ipc, report, setup};
use crate::model::{ErrorKind, Item, PriceResult, QueryPlan};
use crate::parser::ParseError;
use crate::pricing::{Engine, PriceError};
use crate::protocol::{Anchor, Command, Origin, Reply, UiEvent, UiRequest};
use crate::trade::TradeError;
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;

/// Name of the Hyprland submap written by `poe2-pricer setup`.
pub const SUBMAP: &str = "poe2-pricer";
/// Submap while the details view has the keyboard: only the mouse-click and hotkey binds.
pub const SUBMAP_DETAILS: &str = "poe2-pricer-details";
/// POE2 "advanced copy" shortcut.
const COPY_MODS: &str = "CTRL ALT";
const COPY_KEY: &str = "C";
/// Engine construction retry backoff.
const BACKOFF_START: Duration = Duration::from_secs(2);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// Prefix of the clipboard placeholder written before the copy keystroke.
pub const CLIPBOARD_SENTINEL: &str = "__POE2_PRICER_EMPTY_";

/// User-facing message for text that is not Path of Exile 2 item text.
pub fn not_an_item_message(item_header: &str) -> String {
    format!("Not a Path of Exile 2 item (item text starts with {:?})", item_header.trim())
}

/// Clipboard placeholder for the copy round-trip. Proton 10+ games sometimes never publish
/// their copy to the Wayland clipboard after it was cleared (awakened-poe-trade#1846), so the
/// clipboard is overwritten with this instead. It never starts with the item header.
fn clipboard_sentinel() -> String {
    let nanos =
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{CLIPBOARD_SENTINEL}{nanos}")
}

// ---------------------------------------------------------------------------------------------
// Abstractions over the engine and the desktop, so the core loop is testable without network,
// Hyprland or a Wayland clipboard.

/// Why item text could not be parsed.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum ParseFailure {
    /// The text is not Path of Exile 2 item text at all.
    NotAnItem,
    /// An item, but one we can't handle; the message says why.
    Other(String),
}

/// The parts of `pricing::Engine` the core uses.
pub(crate) trait Pricer: Send + Sync + 'static {
    fn parse(&self, text: &str) -> Result<Item, ParseFailure>;
    fn plan(&self, item: &Item) -> QueryPlan;
    fn price(
        &self,
        item: &Item,
        plan: &QueryPlan,
    ) -> impl Future<Output = Result<PriceResult, PriceError>> + Send;
}

impl Pricer for Engine {
    fn parse(&self, text: &str) -> Result<Item, ParseFailure> {
        Engine::parse(self, text).map_err(|e| match e {
            ParseError::NotAnItem => ParseFailure::NotAnItem,
            other => ParseFailure::Other(other.to_string()),
        })
    }
    fn plan(&self, item: &Item) -> QueryPlan {
        Engine::plan(self, item)
    }
    async fn price(&self, item: &Item, plan: &QueryPlan) -> Result<PriceResult, PriceError> {
        let result = Engine::price(self, item, plan).await?;
        // Fetch any currency icon this result shows that isn't cached yet (normally none:
        // the common ones are fetched at startup). Never hold the price up for long.
        if let Some(store) = crate::icons::global() {
            let ids = crate::icons::result_currencies(&result);
            let wait = std::time::Duration::from_millis(1500);
            let _ = tokio::time::timeout(wait, store.ensure(ids)).await;
        }
        Ok(result)
    }
}

/// Set up currency icons from the engine's cached trade data and fetch the common ones in
/// the background.
fn start_icons(engine: &Engine) {
    if crate::icons::global().is_some() {
        return;
    }
    let path = engine.trade_client().data_cache_path(crate::trade::DataKind::Static);
    let Ok(body) = std::fs::read_to_string(&path) else {
        tracing::debug!("no cached data/static; currency icons disabled");
        return;
    };
    let ua = engine.config().user_agent();
    match crate::icons::IconStore::new(crate::icons::icon_dir(), crate::icons::CDN, &body, &ua) {
        Ok(store) => {
            let store = crate::icons::install(store);
            tokio::spawn(store.ensure(crate::icons::COMMON.iter().copied()));
        }
        Err(e) => tracing::warn!("currency icons disabled: {e}"),
    }
}

/// Hyprland + clipboard operations used by the check flow.
pub(crate) trait Desktop: Send + Sync + 'static {
    async fn active_window(&self) -> Result<Option<ActiveWindow>, String>;
    async fn cursor_pos(&self) -> Result<CursorPos, String>;
    async fn monitors(&self) -> Result<Vec<Monitor>, String>;
    async fn send_shortcut(&self, mods: &str, key: &str, address: &str) -> Result<(), String>;
    async fn submap(&self, name: &str) -> Result<(), String>;
    /// Run a shell command through Hyprland (so it is not our child: a browser started from
    /// the overlay must not live in the daemon's systemd cgroup).
    async fn exec(&self, cmd: &str) -> Result<(), String>;
    async fn clip_read(&self) -> Result<Option<String>, String>;
    async fn clip_clear(&self) -> Result<(), String>;
    async fn clip_write(&self, text: String) -> Result<(), String>;
    /// Wait for copied text starting with `header`; `Ok(None)` on timeout.
    async fn wait_for_item(&self, header: &str) -> Result<Option<String>, String>;
}

/// Real desktop: Hyprland IPC + wl-clipboard-rs.
pub(crate) struct RealDesktop {
    hypr: Result<Hypr, String>,
}

impl RealDesktop {
    pub(crate) fn from_env() -> Self {
        let hypr = Hypr::from_env().map_err(|e| e.to_string());
        if let Err(e) = &hypr {
            tracing::warn!("{e}; hotkey checks will not work");
        }
        Self { hypr }
    }

    fn hypr(&self) -> Result<&Hypr, String> {
        self.hypr.as_ref().map_err(Clone::clone)
    }
}

impl Desktop for RealDesktop {
    async fn active_window(&self) -> Result<Option<ActiveWindow>, String> {
        self.hypr()?.active_window().await.map_err(|e| e.to_string())
    }
    async fn cursor_pos(&self) -> Result<CursorPos, String> {
        self.hypr()?.cursor_pos().await.map_err(|e| e.to_string())
    }
    async fn monitors(&self) -> Result<Vec<Monitor>, String> {
        self.hypr()?.monitors().await.map_err(|e| e.to_string())
    }
    async fn send_shortcut(&self, mods: &str, key: &str, address: &str) -> Result<(), String> {
        self.hypr()?.send_shortcut(mods, key, address).await.map_err(|e| e.to_string())
    }
    async fn submap(&self, name: &str) -> Result<(), String> {
        self.hypr()?.submap(name).await.map_err(|e| e.to_string())
    }
    async fn exec(&self, cmd: &str) -> Result<(), String> {
        self.hypr()?.exec(cmd).await.map_err(|e| e.to_string())
    }
    async fn clip_read(&self) -> Result<Option<String>, String> {
        clip::read_text().await.map_err(|e| e.to_string())
    }
    async fn clip_clear(&self) -> Result<(), String> {
        clip::clear().await.map_err(|e| e.to_string())
    }
    async fn clip_write(&self, text: String) -> Result<(), String> {
        clip::write_text(text).await.map_err(|e| e.to_string())
    }
    async fn wait_for_item(&self, header: &str) -> Result<Option<String>, String> {
        clip::wait_for_item(header, clip::ITEM_TIMEOUT, clip::ITEM_POLL).await.map_err(|e| e.to_string())
    }
}

// ---------------------------------------------------------------------------------------------

/// Engine construction progress, sent from the builder task to the core.
pub(crate) enum EngineStatus<P> {
    Ready(P),
    Failed(String),
}

enum PricerState<P> {
    Loading,
    Failed(String),
    Ready(Arc<P>),
}

/// Is this the game window? See [`backend::is_game`].
pub fn is_game_window(cfg: &Config, w: &ActiveWindow) -> bool {
    backend::is_game(cfg, &w.class, &w.title)
}

/// UI event for a failed pricing run.
pub fn price_error_event(e: &PriceError, origin: Origin) -> UiEvent {
    let retry_after_s = match e {
        PriceError::Trade(TradeError::RateLimited { retry_after_s }) => Some(*retry_after_s),
        _ => None,
    };
    let kind = match e {
        PriceError::Trade(t) => t.kind(),
        PriceError::Unsupported(_) => ErrorKind::Unsupported,
        PriceError::Other(_) => ErrorKind::Other,
    };
    UiEvent::Error { message: e.to_string(), retry_after_s, kind, detail: None, origin }
}

/// Monitor-local cursor anchor; None (default monitor) when Hyprland can't tell.
async fn anchor<D: Desktop>(d: &D) -> Option<Anchor> {
    let cursor = match d.cursor_pos().await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!("cursorpos failed: {e}");
            return None;
        }
    };
    let monitors = match d.monitors().await {
        Ok(m) => m,
        Err(e) => {
            tracing::warn!("monitors failed: {e}");
            return None;
        }
    };
    hypr::anchor_for(cursor, &monitors)
}

/// Aborts the wrapped task when dropped (so aborting the outer pricing task also stops the
/// inner one).
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) struct Core<P: Pricer, D: Desktop> {
    cfg: Config,
    /// None in fallback-window mode (no Hyprland calls at all).
    desktop: Option<D>,
    pricer: PricerState<P>,
    ui: async_channel::Sender<UiEvent>,
    /// Incremented whenever the current pricing run is superseded; results tagged with an
    /// older generation are dropped.
    generation: u64,
    pricing: Option<JoinHandle<()>>,
    done_tx: mpsc::UnboundedSender<(u64, UiEvent)>,
    done_rx: mpsc::UnboundedReceiver<(u64, UiEvent)>,
    /// Item currently shown in the overlay.
    shown: Option<Box<Item>>,
    /// Number of the last showing (`Loading`/`Toast`) sent to the UI; a `Closed` for an
    /// older one is stale.
    showing: AtomicU64,
    reported_engine_failure: bool,
    /// False for `daemon --no-gui`: nothing is shown and nothing would ever close it, so the
    /// Hyprland submap is never entered.
    has_ui: bool,
    /// `poe2-pricer app`: the UI has a window that `Command::Show` brings to the front.
    has_window: bool,
    /// `Command::Quit` arrived; the run loop ends after answering it.
    quit: bool,
}

/// A check that showed a toast instead of a card.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CheckFailed {
    message: String,
    /// The text was not item text at all (`trigger check --text` exits 2).
    not_an_item: bool,
}

/// A check that failed before pricing started, and where to report it.
struct Failure {
    message: String,
    /// Reported to the app window; the overlay gets a toast.
    kind: ErrorKind,
    not_an_item: bool,
    anchor: Option<Anchor>,
    /// An overlay card was open before this check, so the submap must be left.
    had_card: bool,
    origin: Origin,
}

/// Why the core loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Exit {
    Signal,
    /// The UI ended (window closed) or the caller stopped the core.
    Requested,
    /// `Command::Quit` over the socket: the UI is still running and must be stopped.
    Quit,
}

/// Which UI consumes the core's events.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum UiMode {
    /// `daemon --no-gui`: events are only logged.
    Headless,
    /// `daemon`: the layer-shell overlay only.
    Overlay,
    /// `gui`: the paste window.
    Window,
    /// `app`: the overlay plus a window; closing the window stops everything.
    App,
}

impl<P: Pricer, D: Desktop> Core<P, D> {
    pub(crate) fn new(cfg: Config, desktop: Option<D>, ui: async_channel::Sender<UiEvent>) -> Self {
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        Self {
            cfg,
            desktop,
            pricer: PricerState::Loading,
            ui,
            generation: 0,
            pricing: None,
            done_tx,
            done_rx,
            shown: None,
            showing: AtomicU64::new(0),
            reported_engine_failure: false,
            has_ui: true,
            has_window: false,
            quit: false,
        }
    }

    /// The UI has an app window (`poe2-pricer app`).
    pub(crate) fn with_window(mut self) -> Self {
        self.has_window = true;
        self
    }

    /// No UI consumes the events (`daemon --no-gui`).
    pub(crate) fn without_ui(mut self) -> Self {
        self.has_ui = false;
        self
    }

    fn send(&self, ev: UiEvent) {
        // The UI may be gone during shutdown; nothing useful to do then.
        if self.ui.try_send(ev).is_err() {
            tracing::debug!("UI channel closed; event dropped");
        }
    }

    /// Number a new showing.
    fn next_showing(&self) -> u64 {
        self.showing.fetch_add(1, Ordering::Relaxed) + 1
    }

    fn toast(&self, message: impl Into<String>, anchor: Option<Anchor>) {
        let seq = self.next_showing();
        self.send(UiEvent::Toast { message: message.into(), anchor, seq });
    }

    fn error(&self, kind: ErrorKind, message: impl Into<String>, origin: Origin) {
        let message = message.into();
        self.send(UiEvent::Error { message, retry_after_s: None, kind, detail: None, origin });
    }

    pub(crate) fn on_engine(&mut self, st: EngineStatus<P>) {
        match st {
            EngineStatus::Ready(p) => {
                tracing::info!("price engine ready");
                self.pricer = PricerState::Ready(Arc::new(p));
            }
            EngineStatus::Failed(msg) => {
                if matches!(self.pricer, PricerState::Ready(_)) {
                    return;
                }
                if !self.reported_engine_failure {
                    self.reported_engine_failure = true;
                    let msg = format!("Could not load price data (retrying): {msg}");
                    self.error(ErrorKind::NotReady, msg, Origin::Overlay);
                }
                self.pricer = PricerState::Failed(msg);
            }
        }
    }

    /// The engine, or the user-facing reason it isn't available.
    fn ready(&self) -> Result<Arc<P>, String> {
        match &self.pricer {
            PricerState::Ready(p) => Ok(p.clone()),
            PricerState::Loading => Err("Price data is still loading, try again in a moment".into()),
            PricerState::Failed(e) => Err(format!("Price data unavailable: {e}")),
        }
    }

    fn cancel_pricing(&mut self) {
        if let Some(h) = self.pricing.take() {
            h.abort();
        }
        self.generation = self.generation.wrapping_add(1);
    }

    /// Forward a finished pricing event if it belongs to the current generation.
    pub(crate) fn on_done(&mut self, generation: u64, ev: UiEvent) {
        if generation == self.generation {
            self.pricing = None;
            self.send(ev);
        } else {
            tracing::debug!("dropping stale pricing result");
        }
    }

    fn spawn_pricing(&mut self, pricer: Arc<P>, item: Box<Item>, plan: Box<QueryPlan>, origin: Origin) {
        self.cancel_pricing();
        let generation = self.generation;
        let tx = self.done_tx.clone();
        self.pricing = Some(tokio::spawn(async move {
            let inner = {
                let (item, plan) = (item.clone(), plan.clone());
                tokio::spawn(async move { pricer.price(&item, &plan).await })
            };
            let mut inner = AbortOnDrop(inner);
            let ev = match (&mut inner.0).await {
                Ok(Ok(result)) => UiEvent::Result { item, plan, result: Box::new(result), origin },
                Ok(Err(e)) => {
                    tracing::warn!("pricing failed: {e}");
                    price_error_event(&e, origin)
                }
                Err(e) if e.is_panic() => {
                    tracing::error!("pricing task panicked");
                    UiEvent::Error {
                        message: "Internal error while pricing this item".into(),
                        retry_after_s: None,
                        kind: ErrorKind::Internal,
                        detail: None,
                        origin,
                    }
                }
                Err(_) => return, // cancelled
            };
            let _ = tx.send((generation, ev));
        }));
    }

    async fn enter_submap(&self) {
        self.enter(SUBMAP).await;
    }

    async fn enter(&self, name: &str) {
        if !self.has_ui {
            return;
        }
        if let Some(d) = &self.desktop
            && let Err(e) = d.submap(name).await
        {
            tracing::warn!("entering submap {name} failed (re-run `poe2-pricer setup`?): {e}");
        }
    }

    async fn leave_submap(&self) {
        if let Some(d) = &self.desktop
            && let Err(e) = d.submap("reset").await
        {
            tracing::warn!("leaving submap failed: {e}");
        }
    }

    /// Parse `text`, show it with a spinner and start pricing. On failure the reason is shown
    /// (a toast for the overlay, an error for the app window) and returned.
    ///
    /// Checks from the app window leave the overlay's state alone: no card, no submap.
    async fn start_check(
        &mut self,
        text: &str,
        anchor: Option<Anchor>,
        enter_submap: bool,
        origin: Origin,
    ) -> Result<(), CheckFailed> {
        let overlay = origin == Origin::Overlay;
        let had_card = overlay && self.shown.take().is_some();
        self.cancel_pricing();
        let failed = |message: String, kind: ErrorKind, not_an_item: bool| Failure {
            message,
            kind,
            not_an_item,
            anchor: anchor.clone(),
            had_card,
            origin,
        };
        let pricer = match self.ready() {
            Ok(p) => p,
            Err(msg) => return self.check_failed(failed(msg, ErrorKind::NotReady, false)).await,
        };
        let item = match catch_unwind(AssertUnwindSafe(|| pricer.parse(text))) {
            Ok(Ok(item)) => item,
            Ok(Err(ParseFailure::NotAnItem)) => {
                let msg = not_an_item_message(&self.cfg.item_header);
                return self.check_failed(failed(msg, ErrorKind::Unsupported, true)).await;
            }
            Ok(Err(ParseFailure::Other(msg))) => {
                return self.check_failed(failed(capitalize(&msg), ErrorKind::Unsupported, false)).await;
            }
            Err(_) => {
                tracing::error!("item parser panicked");
                let msg = "Could not read this item (internal parser error)".to_string();
                return self.check_failed(failed(msg, ErrorKind::Internal, false)).await;
            }
        };
        let plan = match catch_unwind(AssertUnwindSafe(|| pricer.plan(&item))) {
            Ok(plan) => plan,
            Err(_) => {
                tracing::error!("query planner panicked");
                let msg = "Could not build a search for this item (internal error)".to_string();
                return self.check_failed(failed(msg, ErrorKind::Internal, false)).await;
            }
        };
        tracing::info!("checking {}", item.label());
        let item = Box::new(item);
        // A window check must not bump the showing number either, or the overlay's `Closed`
        // for a card still open would look stale and the submap would never be left.
        let seq = if overlay {
            self.shown = Some(item.clone());
            self.next_showing()
        } else {
            self.showing.load(Ordering::Relaxed)
        };
        self.send(UiEvent::Loading { item: item.clone(), anchor: anchor.clone(), seq, origin });
        if enter_submap && overlay {
            self.enter_submap().await;
        }
        self.spawn_pricing(pricer, item, Box::new(plan), origin);
        Ok(())
    }

    async fn check_failed(&self, f: Failure) -> Result<(), CheckFailed> {
        tracing::info!("check failed: {}", f.message);
        match f.origin {
            Origin::Overlay => self.toast(f.message.clone(), f.anchor),
            Origin::Window => self.error(f.kind, f.message.clone(), Origin::Window),
        }
        if f.had_card {
            self.leave_submap().await;
        }
        Err(CheckFailed { message: f.message, not_an_item: f.not_an_item })
    }

    /// Hotkey check flow. `forward` is the hotkey to pass on when the game is not focused.
    /// Returns true when an item is now shown.
    ///
    /// Failures here are shown as toasts, not `UiEvent::Error`: no card is open for them, and
    /// the overlay drops errors after a card was dismissed.
    async fn hotkey_check(&mut self, forward: &str) -> bool {
        let Some(d) = &self.desktop else {
            tracing::warn!("hotkey check without Hyprland integration");
            return false;
        };
        let win = match d.active_window().await {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!("activewindow failed: {e}");
                self.toast(format!("Hyprland IPC failed: {e}"), None);
                return false;
            }
        };
        let win = match win {
            Some(w) if is_game_window(&self.cfg, &w) => w,
            Some(w) => {
                tracing::debug!("not the game ({} / {}), forwarding {forward}", w.class, w.title);
                match hypr::split_hotkey(forward) {
                    Some((mods, key)) => {
                        if let Err(e) = d.send_shortcut(&mods, &key, &w.address).await {
                            tracing::warn!("forwarding {forward} failed: {e}");
                        }
                    }
                    None => tracing::warn!("cannot forward invalid hotkey {forward:?}"),
                }
                return false;
            }
            None => {
                tracing::debug!("no active window");
                return false;
            }
        };

        if let Err(msg) = self.ready() {
            let a = anchor(d).await;
            self.toast(msg, a);
            return false;
        }

        // `Some(prev)` = restore `prev` (None = clipboard was empty) afterwards.
        let saved: Option<Option<String>> = if self.cfg.restore_clipboard {
            match d.clip_read().await {
                Ok(prev) => Some(prev),
                Err(e) => {
                    tracing::warn!("cannot save clipboard: {e}");
                    None
                }
            }
        } else {
            None
        };
        // A placeholder instead of clearing: see `clipboard_sentinel`.
        if let Err(e) = d.clip_write(clipboard_sentinel()).await {
            tracing::warn!("resetting clipboard failed: {e}");
        }
        let copied = match d.send_shortcut(COPY_MODS, COPY_KEY, &win.address).await {
            Err(e) => Err(format!("Could not send the copy keystroke: {e}")),
            Ok(()) => {
                let (text, a) = tokio::join!(d.wait_for_item(&self.cfg.item_header), anchor(d));
                Ok((text, a))
            }
        };
        let got_item = matches!(copied, Ok((Ok(Some(_)), _)));
        let restore = match saved {
            Some(prev) => Some(prev),
            // Don't leave the placeholder behind when nothing was copied.
            None if !got_item => Some(None),
            None => None,
        };
        if let Some(prev) = restore {
            let r = match prev {
                Some(t) => d.clip_write(t).await,
                None => d.clip_clear().await,
            };
            if let Err(e) = r {
                tracing::warn!("restoring clipboard failed: {e}");
            }
        }
        let (text, a) = match copied {
            Ok(v) => v,
            Err(msg) => {
                tracing::warn!("{msg}");
                let a = anchor(d).await;
                self.toast(msg, a);
                return false;
            }
        };
        match text {
            Ok(Some(text)) => self.start_check(&text, a, true, Origin::Overlay).await.is_ok(),
            Ok(None) => {
                tracing::info!("no item under cursor");
                self.no_item(a, "No item under cursor").await;
                false
            }
            Err(e) => {
                tracing::warn!("clipboard unavailable: {e}");
                self.no_item(a, &format!("Clipboard unavailable: {e}")).await;
                false
            }
        }
    }

    /// A check produced nothing: the old card is replaced by a toast.
    async fn no_item(&mut self, a: Option<Anchor>, msg: &str) {
        let had_card = self.shown.take().is_some();
        self.cancel_pricing();
        self.toast(msg, a);
        if had_card {
            self.leave_submap().await;
        }
    }

    async fn close(&mut self, notify_ui: bool) {
        self.cancel_pricing();
        self.shown = None;
        if notify_ui {
            self.send(UiEvent::Close);
        }
        self.leave_submap().await;
    }

    pub(crate) async fn handle_command(&mut self, cmd: Command, reply: oneshot::Sender<Reply>) {
        let ok = Reply { ok: true, message: None, not_an_item: false };
        match cmd {
            Command::Ping => {
                let _ = reply.send(ipc::ping_reply());
            }
            Command::Check { forward } => {
                // Answer first: the trigger process should not wait for the copy round-trip.
                let _ = reply.send(ok);
                // The bind passes the key that fired it; the config may have changed since the
                // daemon started.
                let hk = forward.unwrap_or_else(|| self.cfg.hotkey_check.clone());
                self.hotkey_check(&hk).await;
            }
            Command::Details { forward } => {
                let _ = reply.send(ok);
                if self.shown.is_some() {
                    self.send(UiEvent::ShowDetails);
                } else {
                    let hk = forward.unwrap_or_else(|| self.cfg.hotkey_details.clone());
                    if self.hotkey_check(&hk).await {
                        self.send(UiEvent::ShowDetails);
                    }
                }
            }
            Command::Close => {
                let _ = reply.send(ok);
                self.close(true).await;
            }
            Command::Click => {
                let _ = reply.send(ok);
                // Only the UI knows whether the pointer is over the card; it answers with
                // `Closed` when it closes.
                if self.has_ui {
                    self.send(UiEvent::Click);
                }
            }
            Command::Show { token } => {
                let r = if self.has_window {
                    self.send(UiEvent::ShowWindow { token });
                    ok
                } else {
                    Reply { ok: false, message: Some(NO_WINDOW.into()), not_an_item: false }
                };
                let _ = reply.send(r);
            }
            Command::Quit => {
                tracing::info!("quit requested");
                let _ = reply.send(ok);
                self.quit = true;
            }
            Command::CheckText { text } => {
                let a = match &self.desktop {
                    Some(d) => anchor(d).await,
                    None => None,
                };
                let enter = self.desktop.is_some();
                let r = match self.start_check(&text, a, enter, Origin::Overlay).await {
                    Ok(()) => ok,
                    Err(f) => Reply { ok: false, message: Some(f.message), not_an_item: f.not_an_item },
                };
                let _ = reply.send(r);
            }
        }
    }

    /// Open a web URL: through Hyprland's exec when available (the browser then belongs to
    /// the session, not to the daemon's service), else `xdg-open` directly.
    async fn open_url(&self, url: &str) -> Result<(), String> {
        let u = web_url(url)?;
        if let Some(d) = &self.desktop {
            let cmd = format!("xdg-open {}", setup::shell_quote(u));
            match d.exec(&cmd).await {
                Ok(()) => return Ok(()),
                Err(e) => tracing::debug!("exec through Hyprland failed ({e}); running xdg-open"),
            }
        }
        open_url(u)
    }

    pub(crate) async fn handle_request(&mut self, req: UiRequest) {
        match req {
            UiRequest::Search { item, plan, origin } => match self.ready() {
                Ok(p) => {
                    if origin == Origin::Overlay {
                        self.shown = Some(item.clone());
                    }
                    self.spawn_pricing(p, item, plan, origin);
                }
                Err(msg) => self.error(ErrorKind::NotReady, msg, origin),
            },
            UiRequest::CheckText { text, origin } => {
                let enter = self.desktop.is_some();
                let _ = self.start_check(&text, None, enter, origin).await;
            }
            UiRequest::OpenUrl { url } => {
                if let Err(e) = self.open_url(&url).await {
                    tracing::warn!("{e}");
                    self.error(ErrorKind::Other, e, Origin::Overlay);
                }
            }
            UiRequest::Retry | UiRequest::OpenSearch { .. } | UiRequest::ApplyConfig(_) => {
                tracing::debug!("ignoring {req:?}")
            }
            UiRequest::Closed { seq } if seq == self.showing.load(Ordering::Relaxed) => {
                self.close(false).await
            }
            UiRequest::Closed { seq } => tracing::debug!(seq, "ignoring Closed for an older showing"),
            // Stale (the card it belonged to was closed or replaced): ignore, or the user would
            // sit in a submap without Esc while nothing is shown.
            UiRequest::DetailsOpened { seq } | UiRequest::DetailsClosed { seq }
                if seq != self.showing.load(Ordering::Relaxed) =>
            {
                tracing::debug!(seq, "ignoring details mode change for an older showing")
            }
            UiRequest::DetailsOpened { .. } => {
                if self.shown.is_some() {
                    self.enter(SUBMAP_DETAILS).await;
                }
            }
            UiRequest::DetailsClosed { .. } => {
                if self.shown.is_some() {
                    self.enter_submap().await;
                } else {
                    self.leave_submap().await;
                }
            }
        }
    }

    /// Receive and forward the next pricing event (tests).
    #[cfg(test)]
    async fn pump(&mut self) {
        if let Some((g, ev)) = self.done_rx.recv().await {
            self.on_done(g, ev);
        }
    }

    /// Main loop. Ends on `shutdown`.
    pub(crate) async fn run(
        mut self,
        mut commands: mpsc::Receiver<ipc::Request>,
        requests: async_channel::Receiver<UiRequest>,
        mut engine: mpsc::Receiver<EngineStatus<P>>,
        shutdown: impl Future<Output = Exit>,
    ) -> Exit {
        if self.desktop.is_some() {
            // A previous instance may have died inside the submap.
            self.leave_submap().await;
        }
        tokio::pin!(shutdown);
        let (mut cmd_open, mut req_open, mut engine_open) = (true, true, true);
        let exit = loop {
            tokio::select! {
                exit = &mut shutdown => break exit,
                c = commands.recv(), if cmd_open => match c {
                    Some((cmd, reply)) => {
                        self.handle_command(cmd, reply).await;
                        if self.quit {
                            break Exit::Quit;
                        }
                    }
                    None => cmd_open = false,
                },
                r = requests.recv(), if req_open => match r {
                    Ok(req) => self.handle_request(req).await,
                    Err(_) => req_open = false,
                },
                s = engine.recv(), if engine_open => match s {
                    Some(st) => self.on_engine(st),
                    None => engine_open = false,
                },
                Some((g, ev)) = self.done_rx.recv() => self.on_done(g, ev),
            }
        };
        self.cancel_pricing();
        if self.shown.is_some() {
            self.send(UiEvent::Close);
        }
        if self.desktop.is_some() {
            self.leave_submap().await;
        }
        exit
    }
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    match c.next() {
        Some(f) => f.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// The URL if it is http(s), else the error to show.
fn web_url(url: &str) -> Result<&str, String> {
    let u = url.trim();
    if u.starts_with("https://") || u.starts_with("http://") {
        Ok(u)
    } else {
        Err(format!("Refusing to open non-web URL {u:?}"))
    }
}

/// Open an http(s) URL with `xdg-open`, detached from the daemon's process group.
fn open_url(url: &str) -> Result<(), String> {
    backend::xdg_open(web_url(url)?).map_err(|e| e.to_string())
}

/// Build the engine, retrying with exponential backoff until it works.
async fn build_engine(cfg: Config, tx: mpsc::Sender<EngineStatus<Engine>>) {
    let mut delay = BACKOFF_START;
    loop {
        // Own task so a panic inside the engine becomes a retryable failure.
        let attempt = tokio::spawn(Engine::new(cfg.clone())).await;
        let err = match attempt {
            Ok(Ok(engine)) => {
                start_icons(&engine);
                let _ = tx.send(EngineStatus::Ready(engine)).await;
                return;
            }
            Ok(Err(e)) => format!("{e:#}"),
            Err(e) if e.is_panic() => "internal error while loading price data".to_string(),
            Err(_) => return, // runtime shutting down
        };
        tracing::warn!("loading price data failed: {err}; retrying in {}s", delay.as_secs());
        if tx.send(EngineStatus::Failed(err)).await.is_err() {
            return;
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(BACKOFF_MAX);
    }
}

/// Resolves on SIGINT/SIGTERM. If signal handlers can't be installed it never resolves (the
/// daemon then simply runs until killed).
async fn wait_for_signal() {
    use tokio::signal::unix::{SignalKind, signal};
    let int = signal(SignalKind::interrupt());
    let term = signal(SignalKind::terminate());
    match (int, term) {
        (Ok(mut i), Ok(mut t)) => {
            tokio::select! {
                _ = i.recv() => {},
                _ = t.recv() => {},
            }
        }
        (Ok(mut i), Err(e)) | (Err(e), Ok(mut i)) => {
            tracing::warn!("cannot install a signal handler: {e}");
            i.recv().await;
        }
        (Err(e), Err(_)) => {
            tracing::warn!("cannot install signal handlers: {e}");
            std::future::pending::<()>().await;
        }
    }
}

/// Resolves when `stop` fires (or its sender is dropped) or on a signal.
async fn shutdown_future(stop: oneshot::Receiver<()>) -> Exit {
    tokio::select! {
        _ = wait_for_signal() => {
            tracing::info!("signal received, shutting down");
            Exit::Signal
        }
        _ = stop => Exit::Requested,
    }
}

/// Everything that runs on the tokio side of the daemon.
async fn core_main<D: Desktop>(
    cfg: Config,
    desktop: Option<D>,
    server: Option<ipc::IpcServer>,
    (ui, mode): (async_channel::Sender<UiEvent>, UiMode),
    requests: async_channel::Receiver<UiRequest>,
    stop: oneshot::Receiver<()>,
) -> Exit {
    let (engine_tx, engine_rx) = mpsc::channel(4);
    let builder = tokio::spawn(build_engine(cfg.clone(), engine_tx));
    let (cmd_tx, cmd_rx) = mpsc::channel::<ipc::Request>(16);
    let mut core: Core<Engine, D> = Core::new(cfg, desktop, ui);
    match mode {
        UiMode::Headless => core = core.without_ui(),
        UiMode::App => core = core.with_window(),
        UiMode::Overlay | UiMode::Window => {}
    }
    let exit = match &server {
        Some(server) => {
            tracing::info!("listening on {}", server.path().display());
            let serve = server.serve(cmd_tx);
            let run = core.run(cmd_rx, requests, engine_rx, shutdown_future(stop));
            tokio::pin!(run);
            tokio::select! {
                exit = &mut run => exit,
                r = serve => {
                    // serve() only returns on a fatal error; keep the core alive regardless.
                    tracing::error!("IPC server stopped: {r:?}");
                    run.await
                }
            }
        }
        None => {
            drop(cmd_tx);
            core.run(cmd_rx, requests, engine_rx, shutdown_future(stop)).await
        }
    };
    builder.abort();
    // Dropping the server removes the socket file.
    drop(server);
    exit
}

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread().enable_all().thread_name("poe2-pricer-core").build()?)
}

/// Log UI events (daemon without GUI).
async fn log_events(events: async_channel::Receiver<UiEvent>) {
    while let Ok(ev) = events.recv().await {
        match ev {
            UiEvent::Loading { item, anchor, .. } => {
                tracing::info!("checking {} (anchor {anchor:?})", item.label())
            }
            UiEvent::Result { item, result, .. } => {
                tracing::info!("{}", report::summary_line(&item, &result))
            }
            UiEvent::Error { message, retry_after_s, .. } => match retry_after_s {
                Some(s) => tracing::warn!("{message} (retry in {s}s)"),
                None => tracing::warn!("{message}"),
            },
            UiEvent::Toast { message, .. } => tracing::info!("{message}"),
            UiEvent::ShowDetails => tracing::info!("details requested"),
            UiEvent::Close => tracing::info!("overlay closed"),
            UiEvent::Click
            | UiEvent::ShowWindow { .. }
            | UiEvent::Status(_)
            | UiEvent::Capabilities(_)
            | UiEvent::IconsReady
            | UiEvent::Config(_) => {}
        }
    }
}

/// Bind the instance socket. `Ok(None)`: another instance owns it.
fn bind_socket(rt: &tokio::runtime::Runtime) -> anyhow::Result<Option<ipc::IpcServer>> {
    match rt.block_on(ipc::IpcServer::bind(&ipc::socket_path())) {
        Ok(s) => Ok(Some(s)),
        Err(ipc::IpcError::AlreadyRunning(_)) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn no_gui_feature(hint: &str) -> anyhow::Result<()> {
    if cfg!(feature = "gui") {
        Ok(())
    } else {
        anyhow::bail!("this poe2-pricer was built without the \"gui\" feature; {hint}")
    }
}

/// `poe2-pricer daemon`: IPC socket + Hyprland + clipboard + core loop; GTK overlay on the calling
/// (main) thread when `gui`, else results are logged.
pub fn run(cfg: Config, gui: bool) -> anyhow::Result<()> {
    if gui {
        no_gui_feature("run `poe2-pricer daemon --no-gui`")?;
    }
    let rt = runtime()?;
    let Some(server) = bind_socket(&rt)? else {
        // Not a failure: the instance the user wants is running (e.g. both the systemd unit
        // and Hyprland's autostart started one). Exit 0 so systemd doesn't restart-loop.
        tracing::info!("poe2-pricer is already running; nothing to do");
        return Ok(());
    };
    let desktop = RealDesktop::from_env();
    if !gui {
        let (ev_tx, ev_rx) = async_channel::unbounded::<UiEvent>();
        let (req_tx, req_rx) = async_channel::unbounded::<UiRequest>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        drop(req_tx);
        rt.spawn(log_events(ev_rx));
        let exit = rt.block_on(core_main(
            cfg,
            Some(desktop),
            Some(server),
            (ev_tx, UiMode::Headless),
            req_rx,
            stop_rx,
        ));
        drop(stop_tx);
        tracing::info!("daemon stopped ({exit:?})");
        rt.shutdown_timeout(Duration::from_secs(1));
        return Ok(());
    }
    run_with_ui(rt, cfg, Some(desktop), Some(server), UiMode::Overlay)
}

/// Message of a failed `Command::Show`: the running instance has no window.
pub const NO_WINDOW: &str = "poe2-pricer is running without a window (`poe2-pricer daemon`)";

/// How long `app` waits for a windowless instance to quit before giving up.
const TAKEOVER_TIMEOUT: Duration = Duration::from_secs(3);

/// What `poe2-pricer app` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AppOutcome {
    /// Ran until the user quit.
    Ran,
    /// Another app instance was running; its window was brought to the front.
    ShowedRunning,
}

/// `poe2-pricer app` (the desktop launcher): the daemon with the overlay plus a window; it
/// runs until that window is closed. Launched again while running, it brings the running
/// window to the front instead. A windowless `poe2-pricer daemon` (old autostart, systemd
/// unit) is asked to quit so the launcher always gives a window.
pub fn run_app(cfg: Config) -> anyhow::Result<AppOutcome> {
    no_gui_feature("run `poe2-pricer daemon --no-gui`")?;
    let rt = runtime()?;
    let path = ipc::socket_path();
    let show = Command::Show { token: std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty()) };
    let deadline = std::time::Instant::now() + TAKEOVER_TIMEOUT;
    // Reply to the last quit request, for the error message.
    let mut quit: Option<Result<Reply, ipc::IpcError>> = None;
    let mut last_show: Option<String> = None;
    let server = loop {
        if let Some(s) = bind_socket(&rt)? {
            break s;
        }
        match rt.block_on(ipc::send(&path, &show, Duration::from_secs(2))) {
            Ok(r) if r.ok => return Ok(AppOutcome::ShowedRunning),
            // A windowless daemon (or an older version that doesn't know `show`): ask it to
            // quit once and take over.
            Ok(r) => {
                if quit.is_none() {
                    tracing::info!(
                        "{}; asking it to quit",
                        r.message.as_deref().unwrap_or("running instance has no window")
                    );
                    quit = Some(rt.block_on(ipc::send(&path, &Command::Quit, Duration::from_secs(2))));
                }
            }
            // Still starting (e.g. another launch is binding a stale socket) or busy: ask
            // again until the deadline, never quit it.
            Err(e) => last_show = Some(e.to_string()),
        }
        if std::time::Instant::now() >= deadline {
            let why = match quit {
                Some(Ok(r)) if r.ok => "it did not stop".to_string(),
                Some(Ok(r)) => r.message.unwrap_or_else(|| "it refused to quit".into()),
                Some(Err(e)) => e.to_string(),
                None => last_show.unwrap_or_else(|| "it did not answer".into()),
            };
            anyhow::bail!(
                "another poe2-pricer is already running and could not be stopped ({why}); \
                 stop it with `pkill -x poe2-pricer` and start the app again"
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    };
    let desktop = RealDesktop::from_env();
    run_with_ui(rt, cfg, Some(desktop), Some(server), UiMode::App)?;
    Ok(AppOutcome::Ran)
}

/// `poe2-pricer gui`: fallback paste window with the same core loop, no Hyprland, no socket.
pub fn run_window(cfg: Config) -> anyhow::Result<()> {
    no_gui_feature("use `poe2-pricer check`")?;
    let rt = runtime()?;
    run_with_ui::<RealDesktop>(rt, cfg, None, None, UiMode::Window)
}

#[cfg_attr(not(feature = "gui"), allow(unused_variables))]
fn run_with_ui<D: Desktop>(
    rt: tokio::runtime::Runtime,
    cfg: Config,
    desktop: Option<D>,
    server: Option<ipc::IpcServer>,
    mode: UiMode,
) -> anyhow::Result<()> {
    #[cfg(feature = "gui")]
    {
        let (ev_tx, ev_rx) = async_channel::unbounded::<UiEvent>();
        let (req_tx, req_rx) = async_channel::unbounded::<UiRequest>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        let core_cfg = cfg.clone();
        let core = std::thread::Builder::new().name("poe2-pricer-core".into()).spawn(move || {
            let exit = rt.block_on(core_main(core_cfg, desktop, server, (ev_tx, mode), req_rx, stop_rx));
            rt.shutdown_timeout(Duration::from_secs(1));
            if matches!(exit, Exit::Signal | Exit::Quit) {
                // The UI quits when the event channel closes; if it doesn't, don't hang.
                std::thread::spawn(|| {
                    std::thread::sleep(Duration::from_secs(3));
                    tracing::warn!("UI did not exit after shutdown; exiting");
                    std::process::exit(0);
                });
            }
        })?;
        let ui = match mode {
            UiMode::Window => crate::ui::run_window(cfg, ev_rx, req_tx),
            UiMode::App => crate::ui::run_app(cfg, ev_rx, req_tx),
            UiMode::Overlay | UiMode::Headless => crate::ui::run_overlay(cfg, ev_rx, req_tx),
        };
        let _ = stop_tx.send(());
        if core.join().is_err() {
            tracing::error!("core thread panicked");
        }
        ui
    }
    #[cfg(not(feature = "gui"))]
    {
        drop((rt, cfg, desktop, server, mode));
        anyhow::bail!("this poe2-pricer was built without the \"gui\" feature")
    }
}

#[cfg(test)]
mod tests;
