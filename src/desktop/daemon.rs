//! Daemon: tokio runtime on a background thread, GTK on the main thread.
//!
//! The core loop owns all state (pricing engine, shown item, in-flight pricing tasks) and
//! handles socket `Command`s, `UiRequest`s from the UI and pricing results. It never panics on
//! bad input: parse/plan run under `catch_unwind`, pricing runs in its own task. Everything it
//! needs from the desktop goes through a [`Backend`].
//!
//! Check flow (docs/ARCHITECTURE.md "Check flow"): the focused window must be the game (class
//! or title match); otherwise the hotkey the bind passed with `--forward` is sent on to that
//! window, and nothing else happens. Then: save clipboard (optional) → write a placeholder →
//! Ctrl+Alt+C to the game → wait for item text → restore → parse → `UiEvent::Loading` (+ the
//! card's modal keys when a UI shows it) → price → `Result`/`Error` → `IconsReady` when
//! missing currency icons arrived.

use crate::config::{Config, TriggerMode};
use crate::desktop::backend::detect::{self, SessionType};
use crate::desktop::backend::sway::{Sway, SwayBackend};
use crate::desktop::backend::x11::{X11Bridge, XORG_CAPABILITIES};
use crate::desktop::backend::{
    self, Backend, BackendError, Capabilities, ClipContent, DesktopKind, Mode, WindowInfo,
};
use crate::desktop::clip::CopyFilter;
use crate::desktop::setup::{self, SetupState};
use crate::desktop::{clip, ipc, report};
use crate::keycombo::KeyCombo;
use crate::model::{ErrorKind, Item, PriceResult, QueryPlan};
use crate::parser::ParseError;
use crate::pricing::{Engine, PriceError, query};
use crate::protocol::{
    Anchor, Command, EngineState, Origin, Reply, StatusSnapshot, UiConfig, UiEvent, UiRequest,
};
use crate::trade::ratelimit::RateLimiters;
use crate::trade::{TradeClient, TradeError};
use std::future::Future;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;

/// Engine construction retry backoff.
const BACKOFF_START: Duration = Duration::from_secs(2);
const BACKOFF_MAX: Duration = Duration::from_secs(60);
/// How often an engine's league is compared with the one last reported.
const LEAGUE_POLL: Duration = Duration::from_secs(60);
/// Prefix of the clipboard placeholder written before the copy keystroke.
pub const CLIPBOARD_SENTINEL: &str = "__POE2_PRICER_EMPTY_";
/// Toast when the placeholder can't be written: the copy round-trip would read stale text.
const CLIPBOARD_NOT_WRITABLE: &str = "Clipboard not writable";
/// How long the copy watch may take to report the clipboard changes of a copy round-trip.
const OWN_COPIES_WINDOW: Duration = Duration::from_secs(2);

/// User-facing message for text that is not Path of Exile 2 item text.
pub fn not_an_item_message(item_header: &str) -> String {
    format!("Not a Path of Exile 2 item (item text starts with {:?})", item_header.trim())
}

/// Clipboard placeholder for the copy round-trip. Proton 10+ games sometimes never publish
/// their copy to the Wayland clipboard after it was cleared (awakened-poe-trade#1846), so the
/// clipboard is overwritten with this instead. It never starts with the item header.
fn clipboard_sentinel() -> String {
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
    format!("{CLIPBOARD_SENTINEL}{nanos}")
}

fn unix_now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

/// The desktop backend for this session (see [`detect::detect`]): the desktop's own IPC and,
/// except on Hyprland, the X11 bridge for the game when an X server is reachable. None when
/// the desktop is not recognised.
pub async fn session_backend(cfg: &Config) -> Option<Backend> {
    let mut det = detect::detect(cfg);
    let native = match det.desktop {
        DesktopKind::Unknown => return None,
        DesktopKind::Hyprland => return Some(backend::hyprland::backend()),
        DesktopKind::Sway => match Sway::from_env() {
            Some(ipc) => SwayBackend::backend(ipc),
            None => {
                tracing::warn!("SWAYSOCK is not set; sway modes are not used");
                Backend::unsupported(DesktopKind::Sway)
            }
        },
        other => Backend::unsupported(other),
    };
    let native = match det.session {
        SessionType::Wayland => Backend { clipboard: Arc::new(clip::WlClipboard), ..native },
        _ => native,
    };
    if det.session == SessionType::Wayland {
        det.data_control = detect::probe_data_control().await;
    }
    let x11 = if det.x11 {
        let bridge_cfg = cfg.clone();
        let connected = tokio::task::spawn_blocking(move || X11Bridge::connect(&bridge_cfg)).await;
        match connected.map_err(|e| e.to_string()).and_then(|r| r.map_err(|e| e.to_string())) {
            Ok(bridge) => Some(x11_backend(det.desktop, bridge)),
            Err(e) => {
                tracing::warn!("no X11 bridge: {e}");
                None
            }
        }
    } else {
        None
    };
    Some(detect::compose(&det, native, x11))
}

/// Every part of the backend from the X11 bridge.
fn x11_backend(desktop: DesktopKind, bridge: X11Bridge) -> Backend {
    let x = Arc::new(bridge);
    Backend {
        desktop,
        caps: XORG_CAPABILITIES,
        focus: x.clone(),
        pointer: x.clone(),
        keys: x.clone(),
        clipboard: x.clone(),
        modal: x.clone(),
        hotkeys: x,
        ..Backend::unsupported(desktop)
    }
}

// ---------------------------------------------------------------------------------------------
// The engine behind a trait, so the core loop is testable without network.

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
    /// Trade site link that runs the search of `plan`.
    fn search_url(&self, plan: &QueryPlan) -> String;
    /// Trade league in use.
    fn league(&self) -> String;
    /// Download the currency icons `result` shows that are not cached yet; true when any
    /// arrived.
    fn fetch_icons(&self, result: &PriceResult) -> impl Future<Output = bool> + Send;
    /// Use the price settings of `cfg` without a rebuild; false when it needs a new engine.
    fn apply_config(&self, cfg: &Config) -> bool;
    /// Load what the first check would otherwise wait for.
    fn warm(&self) -> impl Future<Output = ()> + Send;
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
        Engine::price(self, item, plan).await
    }
    fn search_url(&self, plan: &QueryPlan) -> String {
        self.trade_client().site_url_for_query(&plan.league, &query::to_search_json(plan))
    }
    fn league(&self) -> String {
        Engine::league(self)
    }
    fn apply_config(&self, cfg: &Config) -> bool {
        Engine::apply_config(self, cfg)
    }
    async fn warm(&self) {
        Engine::warm(self).await
    }
    async fn fetch_icons(&self, result: &PriceResult) -> bool {
        let Some(store) = crate::icons::global() else { return false };
        let missing: Vec<String> = crate::icons::result_currencies(result)
            .into_iter()
            .filter(|id| store.knows(id) && crate::icons::cached(id).is_none())
            .map(str::to_owned)
            .collect();
        if missing.is_empty() {
            return false;
        }
        store.ensure(missing.iter().map(String::as_str)).await;
        missing.iter().any(|id| crate::icons::cached(id).is_some())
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

/// Toast for a hotkey press when the focused window is unknown.
fn focus_error_message(e: &BackendError) -> String {
    match e {
        BackendError::Unsupported => {
            "poe2-pricer can't see the focused window on this desktop; run `poe2-pricer doctor`".into()
        }
        BackendError::Failed(m) => format!("Could not get the focused window: {m}"),
    }
}

/// Whether the installed hotkey binds match `cfg` (the real check reads the desktop config).
type SetupCheck = fn(&Config, DesktopKind) -> SetupState;

fn installed_binds(cfg: &Config, desktop: DesktopKind) -> SetupState {
    match setup::SetupPaths::from_env() {
        Ok(paths) => setup::setup_state(&paths, cfg, desktop),
        Err(e) => SetupState::Unsupported(e.to_string()),
    }
}

/// The settings the price engine is built from: everything but what only the daemon and the
/// UI read.
fn engine_settings(cfg: &Config) -> Config {
    let d = Config::default();
    Config {
        game_window_class: d.game_window_class,
        game_window_title: d.game_window_title,
        restore_clipboard: d.restore_clipboard,
        overlay_timeout_s: d.overlay_timeout_s,
        hotkey_check: d.hotkey_check,
        hotkey_details: d.hotkey_details,
        backend: d.backend,
        trigger_mode: d.trigger_mode,
        ..cfg.clone()
    }
}

/// What a daemon-owned hotkey source works from.
fn hotkey_settings(cfg: &Config) -> [&str; 4] {
    [&cfg.hotkey_check, &cfg.hotkey_details, &cfg.game_window_class, &cfg.game_window_title]
}

/// Aborts the wrapped task when dropped (so aborting the outer pricing task also stops the
/// inner one).
struct AbortOnDrop<T>(JoinHandle<T>);

impl<T> Drop for AbortOnDrop<T> {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// A finished pricing run (or its icons), tagged with where it started.
#[derive(Debug)]
pub(crate) struct Done {
    origin: Origin,
    generation: u64,
    event: UiEvent,
}

/// The pricing run of one origin: overlay checks and window checks don't cancel each other.
#[derive(Default)]
struct Slot {
    /// Incremented whenever the run is superseded; results of an older generation are dropped.
    generation: u64,
    task: Option<JoinHandle<()>>,
    /// Last search started, for `UiRequest::Retry`.
    search: Option<Search>,
}

fn slot_index(origin: Origin) -> usize {
    match origin {
        Origin::Overlay => 0,
        Origin::Window => 1,
    }
}

#[derive(Clone)]
struct Search {
    item: Box<Item>,
    plan: Box<QueryPlan>,
}

/// Clipboard texts the hotkey check itself put there (the copied item, the restored text):
/// the copy watch reports them too, and they must not be priced again.
struct OwnCopies {
    texts: Vec<String>,
    until: Instant,
}

pub(crate) struct Core<P: Pricer> {
    cfg: Config,
    /// None in the paste window (`poe2-pricer gui`): no desktop calls at all.
    backend: Option<Backend>,
    pricer: PricerState<P>,
    ui: async_channel::Sender<UiEvent>,
    slots: [Slot; 2],
    done_tx: mpsc::UnboundedSender<Done>,
    done_rx: mpsc::UnboundedReceiver<Done>,
    /// Item currently shown in the overlay.
    shown: Option<Box<Item>>,
    /// Number of the last overlay showing (`Loading`/`Toast`) sent to the UI; a `Closed` for
    /// an older one is stale.
    showing: AtomicU64,
    reported_engine_failure: bool,
    /// False for `daemon --no-gui`: nothing is shown and nothing would ever close it, so the
    /// card's modal keys are never switched on.
    has_ui: bool,
    /// `poe2-pricer app`: the UI has a window that `Command::Show` brings to the front.
    has_window: bool,
    /// `Command::Quit` arrived; the run loop ends after answering it.
    quit: bool,
    setup_check: SetupCheck,
    /// State of the hotkey binds, checked again after a config change.
    hotkeys: Option<SetupState>,
    game_seen_unix: Option<u64>,
    /// Searches are blocked by the rate limit until then.
    rate_limited_until: Option<Instant>,
    /// League in the last status sent.
    reported_league: Option<String>,
    /// Asks the engine builder for an engine built from a new config.
    rebuild: Option<mpsc::UnboundedSender<Config>>,
    /// A new engine was asked for and has not arrived yet.
    rebuilding: bool,
    /// Commands from a hotkey source the daemon runs itself (X11 grabs).
    hotkey_rx: Option<mpsc::UnboundedReceiver<Command>>,
    /// Clipboard texts, in the "copy" trigger mode.
    copies_rx: Option<mpsc::Receiver<String>>,
    own_copies: Option<OwnCopies>,
    copy_filter: CopyFilter,
}

/// A check that showed a toast instead of a card.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct CheckFailed {
    message: String,
    /// The text was not item text at all (`trigger check --text` exits 2).
    not_an_item: bool,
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

impl<P: Pricer> Core<P> {
    pub(crate) fn new(cfg: Config, backend: Option<Backend>, ui: async_channel::Sender<UiEvent>) -> Self {
        let (done_tx, done_rx) = mpsc::unbounded_channel();
        let copy_filter = CopyFilter::new(&cfg.item_header);
        Self {
            cfg,
            backend,
            pricer: PricerState::Loading,
            ui,
            slots: Default::default(),
            done_tx,
            done_rx,
            shown: None,
            showing: AtomicU64::new(0),
            reported_engine_failure: false,
            has_ui: true,
            has_window: false,
            quit: false,
            setup_check: installed_binds,
            hotkeys: None,
            game_seen_unix: None,
            rate_limited_until: None,
            reported_league: None,
            rebuild: None,
            rebuilding: false,
            hotkey_rx: None,
            copies_rx: None,
            own_copies: None,
            copy_filter,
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

    /// Send configs that need a new engine to the engine builder.
    pub(crate) fn with_rebuild(mut self, tx: mpsc::UnboundedSender<Config>) -> Self {
        self.rebuild = Some(tx);
        self
    }

    /// Start the backend's own trigger: its hotkey source in the hotkey mode, the clipboard
    /// watch in the copy mode. Whatever was started before is dropped.
    pub(crate) fn listen(&mut self) {
        self.hotkey_rx = None;
        self.copies_rx = None;
        self.own_copies = None;
        self.copy_filter = CopyFilter::new(&self.cfg.item_header);
        let Some(b) = &self.backend else { return };
        match self.cfg.trigger_mode(b.desktop) {
            TriggerMode::Hotkey => {
                let (tx, rx) = mpsc::unbounded_channel();
                match b.hotkeys.start(tx) {
                    Ok(()) => self.hotkey_rx = Some(rx),
                    Err(BackendError::Unsupported) => {}
                    Err(e) => tracing::warn!("hotkeys unavailable: {e}"),
                }
            }
            TriggerMode::Copy => match b.clipboard.watch() {
                Some(rx) => self.copies_rx = Some(rx),
                None => tracing::warn!(
                    "trigger_mode \"copy\" needs a clipboard this desktop lets poe2-pricer watch; \
                     use trigger_mode = \"hotkey\""
                ),
            },
        }
    }

    fn send(&self, ev: UiEvent) {
        // The UI may be gone during shutdown; nothing useful to do then.
        if self.ui.try_send(ev).is_err() {
            tracing::debug!("UI channel closed; event dropped");
        }
    }

    /// Number a new overlay showing.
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

    fn status(&mut self) -> StatusSnapshot {
        let (desktop, capabilities) = match &self.backend {
            Some(b) => (b.desktop, b.caps),
            None => (DesktopKind::Unknown, Capabilities::default()),
        };
        let check = self.setup_check;
        let hotkeys = self.hotkeys.get_or_insert_with(|| check(&self.cfg, desktop)).clone();
        let (engine, league) = match &self.pricer {
            PricerState::Loading => (EngineState::Loading, None),
            PricerState::Failed(e) => (EngineState::Failed(e.clone()), None),
            PricerState::Ready(p) => (EngineState::Ready, Some(p.league())),
        };
        let rate_limited_until_unix = self.rate_limited_until.map(|t| {
            let left = t.saturating_duration_since(Instant::now());
            unix_now() + left.as_secs() + u64::from(left.subsec_nanos() > 0)
        });
        StatusSnapshot {
            desktop,
            capabilities,
            trigger_mode: self.cfg.trigger_mode(desktop),
            hotkeys,
            game_seen_unix: self.game_seen_unix,
            engine,
            league,
            rate_limited_until_unix,
        }
    }

    fn send_status(&mut self) {
        let status = self.status();
        self.reported_league = status.league.clone();
        self.send(UiEvent::Status(Box::new(status)));
    }

    /// Report a league change (an "auto" league is re-resolved while running).
    fn check_league(&mut self) {
        if let PricerState::Ready(p) = &self.pricer
            && self.reported_league.as_deref() != Some(p.league().as_str())
        {
            self.send_status();
        }
    }

    pub(crate) fn on_engine(&mut self, st: EngineStatus<P>) {
        match st {
            EngineStatus::Ready(p) => {
                tracing::info!("price engine ready");
                let p = Arc::new(p);
                // Settings applied while it was built. When it can't take them, the engine
                // built from them is still to come.
                self.rebuilding = !p.apply_config(&self.cfg);
                self.pricer = PricerState::Ready(p.clone());
                tokio::spawn(async move { p.warm().await });
            }
            EngineStatus::Failed(msg) => {
                // A rebuild that fails keeps the engine that works.
                if matches!(self.pricer, PricerState::Ready(_)) {
                    tracing::warn!("reloading price data failed: {msg}");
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
        self.send_status();
    }

    /// The engine, or the user-facing reason it isn't available.
    fn ready(&self) -> Result<Arc<P>, String> {
        match &self.pricer {
            PricerState::Ready(p) => Ok(p.clone()),
            PricerState::Loading => Err("Price data is still loading, try again in a moment".into()),
            PricerState::Failed(e) => Err(format!("Price data unavailable: {e}")),
        }
    }

    fn generation(&self, origin: Origin) -> u64 {
        self.slots[slot_index(origin)].generation
    }

    fn cancel_pricing(&mut self, origin: Origin) {
        let slot = &mut self.slots[slot_index(origin)];
        if let Some(h) = slot.task.take() {
            h.abort();
        }
        slot.generation = slot.generation.wrapping_add(1);
    }

    /// Forward a finished pricing event if it belongs to the current run of its origin.
    /// Icons are always welcome: they help whatever result is shown.
    pub(crate) fn on_done(&mut self, done: Done) {
        if matches!(done.event, UiEvent::IconsReady) {
            self.send(done.event);
            return;
        }
        let slot = &mut self.slots[slot_index(done.origin)];
        if done.generation != slot.generation {
            tracing::debug!("dropping stale pricing result");
            return;
        }
        slot.task = None;
        if let UiEvent::Error { kind: ErrorKind::RateLimited, retry_after_s: Some(s), .. } = &done.event {
            self.rate_limited_until = Some(Instant::now() + Duration::from_secs(*s));
        }
        self.send(done.event);
        self.send_status();
    }

    fn spawn_pricing(&mut self, pricer: Arc<P>, item: Box<Item>, plan: Box<QueryPlan>, origin: Origin) {
        self.cancel_pricing(origin);
        self.slots[slot_index(origin)].search = Some(Search { item: item.clone(), plan: plan.clone() });
        let generation = self.generation(origin);
        let tx = self.done_tx.clone();
        let task = tokio::spawn(async move {
            let inner = {
                let (pricer, item, plan) = (pricer.clone(), item.clone(), plan.clone());
                tokio::spawn(async move { pricer.price(&item, &plan).await })
            };
            let mut inner = AbortOnDrop(inner);
            let event = match (&mut inner.0).await {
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
            // The result goes out first; missing icons follow when they arrive.
            let shown = match &event {
                UiEvent::Result { result, .. } => Some(result.clone()),
                _ => None,
            };
            let _ = tx.send(Done { origin, generation, event });
            if let Some(result) = shown
                && pricer.fetch_icons(&result).await
            {
                let _ = tx.send(Done { origin, generation, event: UiEvent::IconsReady });
            }
        });
        self.slots[slot_index(origin)].task = Some(task);
    }

    /// Switch the card's key handling (Hyprland submaps); only while a UI shows the card.
    async fn set_mode(&self, mode: Mode) {
        if mode != Mode::Off && !self.has_ui {
            return;
        }
        let Some(b) = &self.backend else { return };
        match b.modal.set(mode).await {
            Ok(()) | Err(BackendError::Unsupported) => {}
            Err(e) if mode == Mode::Off => tracing::warn!("leaving the card's key mode failed: {e}"),
            Err(e) => tracing::warn!("switching to {mode:?} keys failed (re-run `poe2-pricer setup`?): {e}"),
        }
    }

    /// Parse `text`, show it with a spinner and start pricing. On failure the reason is shown
    /// (a toast for the overlay, an error in the window) and returned.
    async fn start_check(
        &mut self,
        text: &str,
        anchor: Option<Anchor>,
        origin: Origin,
    ) -> Result<(), CheckFailed> {
        let had_card = origin == Origin::Overlay && self.shown.take().is_some();
        self.cancel_pricing(origin);
        let fail = |message: String, kind: ErrorKind| (message, kind, false);
        let pricer = match self.ready() {
            Ok(p) => p,
            Err(msg) => {
                return self.check_failed(fail(msg, ErrorKind::NotReady), anchor, had_card, origin).await;
            }
        };
        let item = match catch_unwind(AssertUnwindSafe(|| pricer.parse(text))) {
            Ok(Ok(item)) => item,
            Ok(Err(ParseFailure::NotAnItem)) => {
                let msg = not_an_item_message(&self.cfg.item_header);
                return self
                    .check_failed((msg, ErrorKind::Unsupported, true), anchor, had_card, origin)
                    .await;
            }
            Ok(Err(ParseFailure::Other(msg))) => {
                let f = fail(capitalize(&msg), ErrorKind::Unsupported);
                return self.check_failed(f, anchor, had_card, origin).await;
            }
            Err(_) => {
                tracing::error!("item parser panicked");
                let f = fail("Could not read this item (internal parser error)".into(), ErrorKind::Internal);
                return self.check_failed(f, anchor, had_card, origin).await;
            }
        };
        let plan = match catch_unwind(AssertUnwindSafe(|| pricer.plan(&item))) {
            Ok(plan) => plan,
            Err(_) => {
                tracing::error!("query planner panicked");
                let msg = "Could not build a search for this item (internal error)".into();
                return self.check_failed(fail(msg, ErrorKind::Internal), anchor, had_card, origin).await;
            }
        };
        tracing::info!("checking {}", item.label());
        let item = Box::new(item);
        // A window check leaves the overlay's card, showing number and keys alone.
        let seq = match origin {
            Origin::Overlay => {
                self.shown = Some(item.clone());
                self.next_showing()
            }
            Origin::Window => self.showing.load(Ordering::Relaxed),
        };
        self.send(UiEvent::Loading { item: item.clone(), anchor, seq, origin });
        if origin == Origin::Overlay {
            self.set_mode(Mode::Card).await;
        }
        self.spawn_pricing(pricer, item, Box::new(plan), origin);
        Ok(())
    }

    async fn check_failed(
        &self,
        (message, kind, not_an_item): (String, ErrorKind, bool),
        anchor: Option<Anchor>,
        had_card: bool,
        origin: Origin,
    ) -> Result<(), CheckFailed> {
        tracing::info!("check failed: {message}");
        match origin {
            Origin::Overlay => {
                self.toast(message.clone(), anchor);
                if had_card {
                    self.set_mode(Mode::Off).await;
                }
            }
            Origin::Window => self.error(kind, message.clone(), origin),
        }
        Err(CheckFailed { message, not_an_item })
    }

    /// Send `hotkey` (the bind's own key) on to `win`, when the desktop can.
    async fn forward(&self, b: &Backend, hotkey: &str, win: &WindowInfo) {
        if !b.caps.can_forward {
            return;
        }
        match hotkey.parse::<KeyCombo>() {
            Ok(combo) => {
                if let Err(e) = b.keys.send(&combo, &win.id).await {
                    tracing::warn!("forwarding {hotkey} failed: {e}");
                }
            }
            Err(e) => tracing::warn!("cannot forward {hotkey:?}: {e}"),
        }
    }

    /// Hotkey check flow. Outside the game nothing happens besides passing `forward` (the
    /// key that fired the bind) on to the focused window. Returns true when an item is now
    /// shown.
    ///
    /// Failures here are shown as toasts, not `UiEvent::Error`: no card is open for them, and
    /// the overlay drops errors after a card was dismissed.
    async fn hotkey_check(&mut self, forward: Option<&str>) -> bool {
        let Some(b) = self.backend.clone() else {
            tracing::warn!("hotkey check without desktop integration");
            return false;
        };
        let win = match b.focus.focused().await {
            Ok(Some(w)) => w,
            Ok(None) => {
                tracing::debug!("no focused window");
                return false;
            }
            Err(e) => {
                tracing::warn!("focused window unknown: {e}");
                self.toast(focus_error_message(&e), None);
                return false;
            }
        };
        if !win.is_game(&self.cfg) {
            tracing::debug!("not the game ({} / {})", win.class, win.title);
            if let Some(hk) = forward {
                self.forward(&b, hk, &win).await;
            }
            return false;
        }
        self.game_seen_unix = Some(unix_now());

        if let Err(msg) = self.ready() {
            let a = b.pointer.anchor().await;
            self.toast(msg, a);
            return false;
        }

        let saved = if self.cfg.restore_clipboard {
            match b.clipboard.content().await {
                Ok(content) => Some(content),
                Err(e) => {
                    tracing::warn!("cannot save clipboard: {e}");
                    None
                }
            }
        } else {
            None
        };
        // A placeholder instead of clearing: see `clipboard_sentinel`. Without it the
        // previous clipboard text could be taken for the copy.
        if let Err(e) = b.clipboard.write(clipboard_sentinel()).await {
            tracing::warn!("writing the clipboard placeholder failed: {e}");
            let a = b.pointer.anchor().await;
            self.no_item(a, CLIPBOARD_NOT_WRITABLE).await;
            return false;
        }
        let copied = match b.keys.send(&backend::copy_combo(), &win.id).await {
            Err(e) => Err(format!("Could not send the copy keystroke: {e}")),
            Ok(()) => Ok(tokio::join!(b.clipboard.wait_for_item(&self.cfg.item_header), b.pointer.anchor())),
        };
        let got_item = matches!(copied, Ok((Ok(Some(_)), _)));
        if self.copies_rx.is_some() {
            let item = match &copied {
                Ok((Ok(Some(t)), _)) => Some(t.clone()),
                _ => None,
            };
            let restored = match &saved {
                Some(ClipContent::Text(t)) => Some(t.clone()),
                _ => None,
            };
            let texts = item.into_iter().chain(restored).collect();
            self.own_copies = Some(OwnCopies { texts, until: Instant::now() + OWN_COPIES_WINDOW });
        }
        let not_restored = clip::restore(&*b.clipboard, saved, got_item).await;
        // The card of an item would hide a toast; without one it goes with the failure.
        let failed = |msg: String| match not_restored {
            Some(lost) => format!("{msg}. {lost}"),
            None => msg,
        };
        let (text, a) = match copied {
            Ok(v) => v,
            Err(msg) => {
                tracing::warn!("{msg}");
                let a = b.pointer.anchor().await;
                self.toast(failed(msg), a);
                return false;
            }
        };
        match text {
            Ok(Some(text)) => {
                if let Some(lost) = not_restored {
                    tracing::warn!("{lost}");
                }
                self.start_check(&text, a, Origin::Overlay).await.is_ok()
            }
            Ok(None) => {
                tracing::info!("no item under cursor");
                self.no_item(a, &failed("No item under cursor".into())).await;
                false
            }
            Err(e) => {
                tracing::warn!("clipboard unavailable: {e}");
                self.no_item(a, &failed(format!("Clipboard unavailable: {e}"))).await;
                false
            }
        }
    }

    /// Item text seen on the clipboard (the "copy" trigger mode): priced when it is item
    /// text, no other window than the game has focus, and it is not the item just priced
    /// copied again (a double key press, or a clipboard manager taking the selection over).
    async fn copied(&mut self, text: String) {
        if clip::match_item_header(&text, &self.cfg.item_header).is_none() {
            return;
        }
        if self.is_own_copy(&text) {
            tracing::debug!("ignoring the clipboard change of the hotkey check");
            return;
        }
        let Some(b) = self.backend.clone() else { return };
        match b.focus.focused().await {
            Ok(Some(w)) if !w.is_game(&self.cfg) => {
                tracing::debug!("item text copied outside the game ({} / {})", w.class, w.title);
                return;
            }
            Ok(Some(_)) => self.game_seen_unix = Some(unix_now()),
            Ok(None) | Err(_) => {}
        }
        let Some(text) = self.copy_filter.accept(&text, Instant::now()) else {
            tracing::debug!("ignoring the same item copied again");
            return;
        };
        let a = b.pointer.anchor().await;
        let _ = self.start_check(&text, a, Origin::Overlay).await;
        self.send_status();
    }

    /// Whether `text` is one of the hotkey check's own clipboard writes (each counts once).
    fn is_own_copy(&mut self, text: &str) -> bool {
        let Some(own) = &mut self.own_copies else { return false };
        if Instant::now() >= own.until {
            self.own_copies = None;
            return false;
        }
        match own.texts.iter().position(|t| t == text) {
            Some(i) => {
                own.texts.swap_remove(i);
                true
            }
            None => false,
        }
    }

    /// A check produced nothing: the old card is replaced by a toast.
    async fn no_item(&mut self, a: Option<Anchor>, msg: &str) {
        let had_card = self.shown.take().is_some();
        self.cancel_pricing(Origin::Overlay);
        self.toast(msg, a);
        if had_card {
            self.set_mode(Mode::Off).await;
        }
    }

    async fn close(&mut self, notify_ui: bool) {
        self.cancel_pricing(Origin::Overlay);
        self.shown = None;
        if notify_ui {
            self.send(UiEvent::Close);
        }
        self.set_mode(Mode::Off).await;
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
                self.hotkey_check(forward.as_deref()).await;
                self.send_status();
            }
            Command::Details { forward } => {
                let _ = reply.send(ok);
                if self.shown.is_some() || self.hotkey_check(forward.as_deref()).await {
                    self.send(UiEvent::ShowDetails);
                }
                self.send_status();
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
                let a = match &self.backend {
                    Some(b) => b.pointer.anchor().await,
                    None => None,
                };
                let r = match self.start_check(&text, a, Origin::Overlay).await {
                    Ok(()) => ok,
                    Err(f) => Reply { ok: false, message: Some(f.message), not_an_item: f.not_an_item },
                };
                let _ = reply.send(r);
            }
        }
    }

    /// Open a web URL with the backend's opener (or `xdg-open` without one).
    async fn open_url(&self, url: &str) -> Result<(), String> {
        let u = web_url(url)?;
        let opened = match &self.backend {
            Some(b) => b.opener.open_url(u).await,
            None => backend::xdg_open(u),
        };
        opened.map_err(|e| e.to_string())
    }

    /// Price the last search of `origin` again (after an error). It goes through the trade
    /// client's rate limiter like any search, so a Retry while blocked answers with the time
    /// left.
    fn retry(&mut self, origin: Origin) {
        let Some(s) = self.slots[slot_index(origin)].search.clone() else {
            tracing::debug!("nothing to retry");
            return;
        };
        if origin == Origin::Overlay && self.shown.is_none() {
            tracing::debug!("the card to retry was closed");
            return;
        }
        match self.ready() {
            Ok(p) => self.spawn_pricing(p, s.item, s.plan, origin),
            Err(msg) => self.error(ErrorKind::NotReady, msg, origin),
        }
    }

    /// Use a new config: tell the UI what it reads, give changed price settings to the engine
    /// (or rebuild it when it can't take them; the old engine keeps working until the new one
    /// is ready), hand new hotkeys to the backend's hotkey source, switch the trigger when its
    /// mode changed and check the hotkey binds again.
    fn apply_config(&mut self, cfg: Config) {
        let old = std::mem::replace(&mut self.cfg, cfg);
        if let Some(b) = &self.backend
            && hotkey_settings(&old) != hotkey_settings(&self.cfg)
        {
            let done = b.hotkeys.reconfigure(&self.cfg);
            tokio::spawn(async move {
                if let Err(e) = done.await {
                    tracing::warn!("cannot switch the hotkeys: {e}");
                }
            });
        }
        if let Some(desktop) = self.backend.as_ref().map(|b| b.desktop)
            && old.trigger_mode(desktop) != self.cfg.trigger_mode(desktop)
        {
            tracing::info!("trigger mode changed to {:?}", self.cfg.trigger_mode(desktop));
            self.listen();
        }
        let ui = UiConfig::from(&self.cfg);
        if UiConfig::from(&old) != ui {
            self.send(UiEvent::Config(ui));
        }
        if engine_settings(&old) != engine_settings(&self.cfg) {
            // While a rebuild is under way, the engine it brings must get these settings too.
            let applied = !self.rebuilding
                && matches!(&self.pricer, PricerState::Ready(p) if p.apply_config(&self.cfg));
            if !applied && let Some(tx) = &self.rebuild {
                tracing::info!("price settings changed; reloading price data");
                let _ = tx.send(self.cfg.clone());
                self.rebuilding = true;
            }
        }
        self.hotkeys = None;
        self.send_status();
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
                let _ = self.start_check(&text, None, origin).await;
                self.send_status();
            }
            UiRequest::Retry { origin } => self.retry(origin),
            UiRequest::OpenSearch { plan } => {
                let opened = match self.ready() {
                    Ok(p) => self.open_url(&p.search_url(&plan)).await,
                    Err(msg) => Err(msg),
                };
                if let Err(e) = opened {
                    tracing::warn!("{e}");
                    self.error(ErrorKind::Other, e, Origin::Overlay);
                }
            }
            UiRequest::ApplyConfig(cfg) => self.apply_config(*cfg),
            UiRequest::OpenUrl { url } => {
                if let Err(e) = self.open_url(&url).await {
                    tracing::warn!("{e}");
                    self.error(ErrorKind::Other, e, Origin::Overlay);
                }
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
                    self.set_mode(Mode::Details).await;
                }
            }
            UiRequest::DetailsClosed { .. } => {
                let mode = if self.shown.is_some() { Mode::Card } else { Mode::Off };
                self.set_mode(mode).await;
            }
        }
    }

    /// Receive and forward the next pricing event (tests).
    #[cfg(test)]
    async fn pump(&mut self) {
        if let Some(done) = self.done_rx.recv().await {
            self.on_done(done);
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
        if let Some(b) = &self.backend {
            self.send(UiEvent::Capabilities(b.caps));
            // A previous instance may have died while a card was shown.
            self.set_mode(Mode::Off).await;
        }
        self.send_status();
        let mut league_poll = tokio::time::interval_at(Instant::now() + LEAGUE_POLL, LEAGUE_POLL);
        tokio::pin!(shutdown);
        let (mut cmd_open, mut req_open, mut engine_open) = (true, true, true);
        let exit = loop {
            let unblocked = self.rate_limited_until.unwrap_or_else(Instant::now);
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
                c = recv_unbounded(&mut self.hotkey_rx), if self.hotkey_rx.is_some() => match c {
                    Some(cmd) => {
                        let (reply, _) = oneshot::channel();
                        self.handle_command(cmd, reply).await;
                    }
                    None => self.hotkey_rx = None,
                },
                t = recv_bounded(&mut self.copies_rx), if self.copies_rx.is_some() => match t {
                    Some(text) => self.copied(text).await,
                    None => self.copies_rx = None,
                },
                r = requests.recv(), if req_open => match r {
                    Ok(req) => self.handle_request(req).await,
                    Err(_) => req_open = false,
                },
                s = engine.recv(), if engine_open => match s {
                    Some(st) => self.on_engine(st),
                    None => engine_open = false,
                },
                Some(done) = self.done_rx.recv() => self.on_done(done),
                _ = tokio::time::sleep_until(unblocked), if self.rate_limited_until.is_some() => {
                    self.rate_limited_until = None;
                    self.send_status();
                }
                _ = league_poll.tick() => self.check_league(),
            }
        };
        self.cancel_pricing(Origin::Overlay);
        self.cancel_pricing(Origin::Window);
        if self.shown.is_some() {
            self.send(UiEvent::Close);
        }
        if self.backend.is_some() {
            self.set_mode(Mode::Off).await;
        }
        exit
    }
}

async fn recv_unbounded<T>(rx: &mut Option<mpsc::UnboundedReceiver<T>>) -> Option<T> {
    match rx {
        Some(rx) => rx.recv().await,
        None => None,
    }
}

async fn recv_bounded<T>(rx: &mut Option<mpsc::Receiver<T>>) -> Option<T> {
    match rx {
        Some(rx) => rx.recv().await,
        None => None,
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

/// How long a failed engine start asks to wait: the Retry-After of a rate limit.
fn retry_after(e: &anyhow::Error) -> Option<Duration> {
    e.chain().find_map(|cause| match cause.downcast_ref::<TradeError>() {
        Some(TradeError::RateLimited { retry_after_s }) => Some(Duration::from_secs(*retry_after_s)),
        _ => None,
    })
}

/// Run `attempt` until it succeeds, reporting each failure on `tx`. The waits between
/// attempts grow from 2 s to 60 s and are never shorter than a rate limit's Retry-After.
/// None when nobody listens any more.
async fn retry_build<P, F, Fut>(mut attempt: F, tx: &mpsc::Sender<EngineStatus<P>>) -> Option<P>
where
    P: Send + 'static,
    F: FnMut() -> Fut,
    Fut: Future<Output = anyhow::Result<P>> + Send + 'static,
{
    let mut delay = BACKOFF_START;
    loop {
        // Own task so a panic inside the engine becomes a retryable failure.
        let mut task = AbortOnDrop(tokio::spawn(attempt()));
        let (err, wait) = match (&mut task.0).await {
            Ok(Ok(built)) => return Some(built),
            Ok(Err(e)) => (format!("{e:#}"), retry_after(&e).map_or(delay, |r| r.max(delay))),
            Err(e) if e.is_panic() => ("internal error while loading price data".to_string(), delay),
            Err(_) => return None, // runtime shutting down
        };
        tracing::warn!("loading price data failed: {err}; retrying in {}s", wait.as_secs());
        if tx.send(EngineStatus::Failed(err)).await.is_err() {
            return None;
        }
        tokio::time::sleep(wait).await;
        delay = (delay * 2).min(BACKOFF_MAX);
    }
}

/// Build the engine, then a new one for every config that arrives on `rebuild`. The trade
/// client is made once (again only when the endpoints or the User-Agent change), and its rate
/// limiters are kept as long as the API stays the same, so they see every attempt and every
/// engine.
async fn build_engines(
    mut cfg: Config,
    mut rebuild: mpsc::UnboundedReceiver<Config>,
    tx: mpsc::Sender<EngineStatus<Engine>>,
) {
    let mut client: Option<Arc<TradeClient>> = None;
    let mut limiters: Option<Arc<RateLimiters>> = None;
    loop {
        if client.is_none() {
            let cache_dir = Config::cache_dir();
            if let Err(e) = std::fs::create_dir_all(&cache_dir) {
                tracing::warn!("cannot create cache dir {}: {e}", cache_dir.display());
            }
            let made = match &limiters {
                Some(l) => TradeClient::with_limiters(&cfg, cache_dir, l.clone()),
                None => TradeClient::new(&cfg, cache_dir),
            };
            match made {
                Ok(c) => {
                    limiters = Some(c.limiters().clone());
                    client = Some(Arc::new(c));
                }
                Err(e) => {
                    let msg = format!("cannot create the trade client: {e}");
                    if tx.send(EngineStatus::Failed(msg)).await.is_err() {
                        return;
                    }
                }
            }
        }
        let next = match client.clone() {
            Some(c) => {
                let attempt_cfg = cfg.clone();
                let attempts = retry_build(move || Engine::with_client(attempt_cfg.clone(), c.clone()), &tx);
                tokio::select! {
                    built = attempts => {
                        let Some(engine) = built else { return };
                        start_icons(&engine);
                        if tx.send(EngineStatus::Ready(engine)).await.is_err() {
                            return;
                        }
                        rebuild.recv().await
                    }
                    // New settings while the start keeps failing: try those instead.
                    new = rebuild.recv() => new,
                }
            }
            None => rebuild.recv().await,
        };
        let Some(mut new) = next else { return };
        while let Ok(newer) = rebuild.try_recv() {
            new = newer;
        }
        if new.endpoints != cfg.endpoints || new.user_agent() != cfg.user_agent() {
            client = None;
        }
        if new.endpoints.trade_api != cfg.endpoints.trade_api {
            limiters = None;
        }
        cfg = new;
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
async fn core_main(
    cfg: Config,
    backend: Option<Backend>,
    server: Option<ipc::IpcServer>,
    (ui, mode): (async_channel::Sender<UiEvent>, UiMode),
    requests: async_channel::Receiver<UiRequest>,
    stop: oneshot::Receiver<()>,
) -> Exit {
    let (engine_tx, engine_rx) = mpsc::channel(4);
    let (rebuild_tx, rebuild_rx) = mpsc::unbounded_channel();
    let builder = tokio::spawn(build_engines(cfg.clone(), rebuild_rx, engine_tx));
    let (cmd_tx, cmd_rx) = mpsc::channel::<ipc::Request>(16);
    let mut core: Core<Engine> = Core::new(cfg, backend, ui).with_rebuild(rebuild_tx);
    core.listen();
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

/// Two workers are enough for the core loop and its few tasks; blocking calls (clipboard, X11)
/// run on tokio's separate blocking pool.
fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .thread_name("poe2-pricer-core")
        .build()?)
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

/// `poe2-pricer daemon`: IPC socket + desktop backend + core loop; GTK overlay on the calling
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
    let backend =
        rt.block_on(session_backend(&cfg)).unwrap_or_else(|| Backend::unsupported(DesktopKind::Unknown));
    if !gui {
        let (ev_tx, ev_rx) = async_channel::unbounded::<UiEvent>();
        let (req_tx, req_rx) = async_channel::unbounded::<UiRequest>();
        let (stop_tx, stop_rx) = oneshot::channel::<()>();
        drop(req_tx);
        rt.spawn(log_events(ev_rx));
        let exit = rt.block_on(core_main(
            cfg,
            Some(backend),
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
    run_with_ui(rt, cfg, Some(backend), Some(server), UiMode::Overlay)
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
    let backend =
        rt.block_on(session_backend(&cfg)).unwrap_or_else(|| Backend::unsupported(DesktopKind::Unknown));
    run_with_ui(rt, cfg, Some(backend), Some(server), UiMode::App)?;
    Ok(AppOutcome::Ran)
}

/// `poe2-pricer gui`: fallback paste window with the same core loop, no desktop calls, no socket.
pub fn run_window(cfg: Config) -> anyhow::Result<()> {
    no_gui_feature("use `poe2-pricer check`")?;
    let rt = runtime()?;
    run_with_ui(rt, cfg, None, None, UiMode::Window)
}

#[cfg_attr(not(feature = "gui"), allow(unused_variables))]
fn run_with_ui(
    rt: tokio::runtime::Runtime,
    cfg: Config,
    backend: Option<Backend>,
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
            let exit = rt.block_on(core_main(core_cfg, backend, server, (ev_tx, mode), req_rx, stop_rx));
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
        drop((rt, cfg, backend, server, mode));
        anyhow::bail!("this poe2-pricer was built without the \"gui\" feature")
    }
}

#[cfg(test)]
mod tests;
