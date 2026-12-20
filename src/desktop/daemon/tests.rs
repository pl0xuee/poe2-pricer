//! Core loop tests with a fake desktop backend (Hyprland-like) and a fake pricer.

use super::*;
use crate::desktop::backend::hyprland::{CAPABILITIES, submap_for};
use crate::desktop::backend::{
    BackendResult, BoxFuture, Clipboard, Focus, HotkeySource, Keys, Modal, Opener, Pointer, WindowRef,
};
use crate::desktop::clip::COPY_DEBOUNCE;
use crate::desktop::hypr::{self, CursorPos, Monitor};
use crate::model::{Confidence, MiscFlags, Note, Price, PriceSource, Rarity};
use std::sync::Mutex;

const GAME_ADDR: &str = "0x5a1b2c3d4e50";
const ITEM_TEXT: &str = "Item Class: Rings\nRarity: Rare\nHate Loop\nRuby Ring\n";
const ITEM_TEXT_2: &str = "Item Class: Amulets\nRarity: Rare\nVictory Beads\nJade Amulet\n";

fn window(class: &str, title: &str, addr: &str) -> WindowInfo {
    WindowInfo { id: WindowRef::Hypr(addr.into()), class: class.into(), title: title.into(), xwayland: true }
}

fn game() -> WindowInfo {
    window("steam_app_2694490", "Path of Exile 2", GAME_ADDR)
}

#[derive(Default)]
struct FakeState {
    window: Option<WindowInfo>,
    clipboard: Option<String>,
    /// The clipboard holds an image instead of `clipboard`, until something is written.
    image: bool,
    /// What the game puts on the clipboard when it receives Ctrl+Alt+C.
    on_copy: Option<String>,
    calls: Vec<String>,
    hypr_down: bool,
    /// sendshortcut is refused (e.g. old dispatch syntax on Hyprland 0.57).
    shortcut_refused: bool,
    /// Writing the clipboard fails (no seat, compositor refuses).
    clipboard_read_only: bool,
    /// Where the hotkey source sends its commands, once started.
    hotkeys: Option<mpsc::UnboundedSender<Command>>,
    /// The clipboard can be watched (the "copy" trigger mode).
    watchable: bool,
    /// Where the clipboard watch sends copied texts, once started.
    copies: Option<mpsc::Sender<String>>,
}

/// A Hyprland session: logs what the core asks for in Hyprland terms.
#[derive(Clone, Default)]
struct FakeDesktop(Arc<Mutex<FakeState>>);

impl FakeDesktop {
    fn with(window: Option<WindowInfo>, clipboard: Option<&str>, on_copy: Option<&str>) -> Self {
        let st = FakeState {
            window,
            clipboard: clipboard.map(Into::into),
            on_copy: on_copy.map(Into::into),
            ..Default::default()
        };
        Self(Arc::new(Mutex::new(st)))
    }
    fn backend(&self) -> Backend {
        let d = Arc::new(self.clone());
        Backend {
            desktop: DesktopKind::Hyprland,
            caps: CAPABILITIES,
            focus: d.clone(),
            pointer: d.clone(),
            keys: d.clone(),
            clipboard: d.clone(),
            modal: d.clone(),
            hotkeys: d.clone(),
            opener: d,
        }
    }
    fn calls(&self) -> Vec<String> {
        self.0.lock().unwrap().calls.clone()
    }
    fn clipboard(&self) -> Option<String> {
        self.0.lock().unwrap().clipboard.clone()
    }
    fn log(&self, s: String) {
        self.0.lock().unwrap().calls.push(s);
    }
    fn hypr(&self) -> BackendResult<()> {
        if self.0.lock().unwrap().hypr_down {
            Err(BackendError::Failed("Hyprland IPC: connection refused".into()))
        } else {
            Ok(())
        }
    }
}

fn ready<'a, T: Send + 'a>(v: T) -> BoxFuture<'a, T> {
    Box::pin(std::future::ready(v))
}

impl Focus for FakeDesktop {
    fn focused(&self) -> BoxFuture<'_, BackendResult<Option<WindowInfo>>> {
        ready(self.hypr().map(|()| self.0.lock().unwrap().window.clone()))
    }
}

impl Pointer for FakeDesktop {
    fn anchor(&self) -> BoxFuture<'_, Option<Anchor>> {
        let monitors = [
            Monitor {
                name: "DP-1".into(),
                x: 0,
                y: 0,
                width: 2560,
                height: 1440,
                scale: 1.0,
                transform: 0,
                focused: true,
            },
            Monitor {
                name: "DP-2".into(),
                x: 2560,
                y: 0,
                width: 1920,
                height: 1080,
                scale: 1.0,
                transform: 0,
                focused: false,
            },
        ];
        ready(hypr::anchor_for(CursorPos { x: 3000, y: 200 }, &monitors))
    }
}

impl Keys for FakeDesktop {
    fn send<'a>(&'a self, combo: &'a KeyCombo, target: &'a WindowRef) -> BoxFuture<'a, BackendResult<()>> {
        let r = self.hypr().and_then(|()| {
            let WindowRef::Hypr(addr) = target else { panic!("{target:?}") };
            self.log(format!("sendshortcut {}, {addr}", combo.hyprlang()));
            let mut st = self.0.lock().unwrap();
            if st.shortcut_refused {
                return Err(BackendError::Failed("Hyprland refused it".into()));
            }
            if *combo == backend::copy_combo()
                && let Some(t) = st.on_copy.clone()
            {
                st.clipboard = Some(t);
                st.image = false;
            }
            Ok(())
        });
        ready(r)
    }
}

impl Modal for FakeDesktop {
    fn set(&self, mode: Mode) -> BoxFuture<'_, BackendResult<()>> {
        let r = self.hypr().map(|()| self.log(format!("submap {}", submap_for(mode))));
        ready(r)
    }
}

impl HotkeySource for FakeDesktop {
    fn start(&self, tx: mpsc::UnboundedSender<Command>) -> BackendResult<()> {
        self.0.lock().unwrap().hotkeys = Some(tx);
        Ok(())
    }
    fn reconfigure(&self, cfg: &Config) -> BoxFuture<'static, BackendResult<()>> {
        self.log(format!("hotkeys {} {}", cfg.hotkey_check, cfg.hotkey_details));
        Box::pin(std::future::ready(Ok(())))
    }
}

impl Opener for FakeDesktop {
    fn open_url<'a>(&'a self, url: &'a str) -> BoxFuture<'a, BackendResult<()>> {
        self.log(format!("open {url}"));
        ready(Ok(()))
    }
}

impl Clipboard for FakeDesktop {
    fn read(&self) -> BoxFuture<'_, BackendResult<Option<String>>> {
        self.log("clip read".into());
        ready(Ok(self.clipboard()))
    }
    fn write(&self, text: String) -> BoxFuture<'_, BackendResult<()>> {
        self.log(format!("clip write {text}"));
        let mut st = self.0.lock().unwrap();
        if st.clipboard_read_only {
            return ready(Err(BackendError::Failed("no seat".into())));
        }
        st.clipboard = Some(text);
        st.image = false;
        ready(Ok(()))
    }
    fn clear(&self) -> BoxFuture<'_, BackendResult<()>> {
        self.log("clip clear".into());
        let mut st = self.0.lock().unwrap();
        st.clipboard = None;
        st.image = false;
        ready(Ok(()))
    }
    fn content(&self) -> BoxFuture<'_, BackendResult<ClipContent>> {
        self.log("clip read".into());
        let st = self.0.lock().unwrap();
        let content = match (st.image, &st.clipboard) {
            (true, _) => ClipContent::Other,
            (false, Some(text)) => ClipContent::Text(text.clone()),
            (false, None) => ClipContent::Empty,
        };
        ready(Ok(content))
    }
    fn watch(&self) -> Option<mpsc::Receiver<String>> {
        let mut st = self.0.lock().unwrap();
        if !st.watchable {
            return None;
        }
        let (tx, rx) = mpsc::channel(8);
        st.copies = Some(tx);
        Some(rx)
    }
    fn wait_for_item<'a>(&'a self, header: &'a str) -> BoxFuture<'a, BackendResult<Option<String>>> {
        let st = self.0.clone();
        Box::pin(async move {
            clip::wait_for_item_with(
                move || {
                    let v = st.lock().unwrap().clipboard.clone();
                    async move { Ok(v) }
                },
                header,
                clip::ITEM_TIMEOUT,
                clip::ITEM_POLL,
            )
            .await
            .map_err(|e| BackendError::Failed(e.to_string()))
        })
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum PriceMode {
    Ok,
    RateLimited,
    Panic,
}

struct FakePricer {
    delay: Duration,
    mode: Arc<Mutex<PriceMode>>,
    /// Label and league of every search priced.
    searches: Arc<Mutex<Vec<String>>>,
    /// `fetch_icons` reports new icons.
    icons: bool,
    /// League of every config applied without a rebuild.
    applied: Arc<Mutex<Vec<String>>>,
}

impl FakePricer {
    fn new(delay: Duration, mode: PriceMode) -> Self {
        Self {
            delay,
            mode: Arc::new(Mutex::new(mode)),
            searches: Arc::default(),
            icons: false,
            applied: Arc::default(),
        }
    }
}

fn item_for(text: &str) -> Item {
    let lines: Vec<&str> = text.lines().collect();
    Item {
        item_class: lines[0].trim_start_matches("Item Class: ").into(),
        rarity: Rarity::Rare,
        name: Some(lines[2].into()),
        base_type: lines[3].into(),
        item_level: Some(80),
        quality: None,
        stack_size: None,
        gem_level: None,
        sockets: 0,
        map_tier: None,
        properties: vec![],
        mods: vec![],
        corrupted: false,
        unidentified: false,
        mirrored: false,
        unmodifiable: false,
        sanctified: false,
        twice_corrupted: false,
        foil: false,
        fractured: false,
        cultivated: false,
        unidentified_tier: None,
        raw: text.into(),
    }
}

fn plan_for(_item: &Item) -> QueryPlan {
    QueryPlan {
        league: "Test".into(),
        base_type: None,
        category: None,
        name: None,
        rarity: None,
        item_level_min: None,
        quality_min: None,
        gem_level_min: None,
        sockets_min: None,
        corrupted: None,
        identified: None,
        filters: vec![],
        count_min: None,
        listing_status: "online".into(),
        collapse: false,
        item_level_enabled: true,
        gem_sockets_min: None,
        unidentified_tier_min: None,
        misc: MiscFlags::default(),
        map: Vec::new(),
        edited: false,
    }
}

fn result_for(label: &str) -> PriceResult {
    PriceResult {
        source: PriceSource::Trade,
        estimate: Some(Price { amount: 12.0, currency: "exalted".into() }),
        low: None,
        high: None,
        total_listed: Some(3),
        listings: vec![],
        trade_url: None,
        notes: vec![Note::Other(label.to_string())],
        plan: None,
        confidence: Confidence::default(),
        equivalent: None,
        value_in_exalted: None,
        trend: None,
        data_age_s: None,
    }
}

impl Pricer for FakePricer {
    fn parse(&self, text: &str) -> Result<Item, ParseFailure> {
        if text.contains("PANIC") {
            panic!("parser bug");
        }
        if !text.starts_with("Item Class:") {
            Err(ParseFailure::NotAnItem)
        } else if text.lines().count() >= 4 {
            Ok(item_for(text))
        } else {
            Err(ParseFailure::Other("unsupported item: too short".into()))
        }
    }
    fn plan(&self, item: &Item) -> QueryPlan {
        plan_for(item)
    }
    fn price(
        &self,
        item: &Item,
        plan: &QueryPlan,
    ) -> impl Future<Output = Result<PriceResult, PriceError>> + Send {
        let (delay, mode, label) = (self.delay, *self.mode.lock().unwrap(), item.label());
        self.searches.lock().unwrap().push(format!("{label} in {}", plan.league));
        async move {
            tokio::time::sleep(delay).await;
            match mode {
                PriceMode::Ok => Ok(result_for(&label)),
                PriceMode::RateLimited => {
                    Err(PriceError::Trade(TradeError::RateLimited { retry_after_s: 42 }))
                }
                PriceMode::Panic => panic!("pricing bug"),
            }
        }
    }
    fn search_url(&self, plan: &QueryPlan) -> String {
        format!("https://trade.example/search/{}", plan.league)
    }
    fn league(&self) -> String {
        "Test".into()
    }
    fn fetch_icons(&self, _result: &PriceResult) -> impl Future<Output = bool> + Send {
        std::future::ready(self.icons)
    }
    /// Like the engine: other endpoints need a new one.
    fn apply_config(&self, cfg: &Config) -> bool {
        if cfg.endpoints != Config::default().endpoints {
            return false;
        }
        self.applied.lock().unwrap().push(cfg.league.clone());
        true
    }
    fn warm(&self) -> impl Future<Output = ()> + Send {
        std::future::ready(())
    }
}

type TestCore = Core<FakePricer>;

fn no_setup_check(_: &Config, _: DesktopKind) -> SetupState {
    SetupState::Current
}

fn core(cfg: Config, desktop: Option<&FakeDesktop>, ui: async_channel::Sender<UiEvent>) -> TestCore {
    let mut core = Core::new(cfg, desktop.map(FakeDesktop::backend), ui);
    core.setup_check = no_setup_check;
    core
}

fn setup(
    cfg: Config,
    desktop: Option<FakeDesktop>,
    mode: PriceMode,
    delay_ms: u64,
) -> (TestCore, async_channel::Receiver<UiEvent>) {
    let (tx, rx) = async_channel::unbounded();
    let mut core = core(cfg, desktop.as_ref(), tx);
    core.on_engine(EngineStatus::Ready(FakePricer::new(Duration::from_millis(delay_ms), mode)));
    drain(&rx);
    (core, rx)
}

async fn command(core: &mut TestCore, c: Command) -> Reply {
    let (tx, rx) = oneshot::channel();
    core.handle_command(c, tx).await;
    rx.await.unwrap()
}

/// Status reports go out after nearly everything; most tests look at the rest.
fn is_status(e: &UiEvent) -> bool {
    matches!(e, UiEvent::Status(_) | UiEvent::Capabilities(_))
}

fn drain(rx: &async_channel::Receiver<UiEvent>) -> Vec<UiEvent> {
    let mut v = Vec::new();
    while let Ok(e) = rx.try_recv() {
        if !is_status(&e) {
            v.push(e);
        }
    }
    v
}

async fn next_event(rx: &async_channel::Receiver<UiEvent>) -> UiEvent {
    loop {
        let e = rx.recv().await.unwrap();
        if !is_status(&e) {
            return e;
        }
    }
}

fn ok() -> Reply {
    Reply { ok: true, message: None, not_an_item: false }
}

fn check() -> Command {
    Command::Check { forward: None }
}

fn details() -> Command {
    Command::Details { forward: None }
}

fn is_sentinel_write(call: &str) -> bool {
    call.starts_with(&format!("clip write {CLIPBOARD_SENTINEL}"))
}

#[tokio::test(start_paused = true)]
async fn check_in_game_copies_and_prices() {
    let d = FakeDesktop::with(Some(game()), Some("old"), Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 100);
    assert_eq!(command(&mut core, check()).await, ok());
    let calls = d.calls();
    // The clipboard gets a placeholder, never cleared (Proton 10+ copy bug).
    assert!(is_sentinel_write(&calls[0]), "{calls:?}");
    assert_eq!(
        calls[1..],
        [format!("sendshortcut CTRL ALT, C, {GAME_ADDR}"), "submap poe2-pricer".to_string()]
    );
    assert!(!calls.iter().any(|c| c == "clip clear"), "{calls:?}");
    let ev = drain(&rx);
    assert_eq!(ev.len(), 1, "{ev:?}");
    match &ev[0] {
        UiEvent::Loading { item, anchor, .. } => {
            assert_eq!(item.label(), "Hate Loop Ruby Ring");
            let a = anchor.as_ref().unwrap();
            assert_eq!(a.monitor.as_deref(), Some("DP-2"));
            assert_eq!((a.x, a.y, a.monitor_width, a.monitor_height), (440, 200, 1920, 1080));
        }
        other => panic!("{other:?}"),
    }
    core.pump().await;
    let ev = drain(&rx);
    match ev.as_slice() {
        [UiEvent::Result { item, result, .. }] => {
            assert_eq!(item.label(), "Hate Loop Ruby Ring");
            assert_eq!(result.notes, vec![Note::Other("Hate Loop Ruby Ring".to_string())]);
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn non_game_window_gets_hotkey_forwarded() {
    let d = FakeDesktop::with(Some(window("firefox", "Mozilla Firefox", "0xf1")), None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    let check = Command::Check { forward: Some("CTRL, D".into()) };
    assert_eq!(command(&mut core, check).await, ok());
    assert_eq!(d.calls(), vec!["sendshortcut CTRL, D, 0xf1".to_string()]);
    assert!(drain(&rx).is_empty());
    // Details forwards its own hotkey.
    let details = Command::Details { forward: Some("CTRL ALT, D".into()) };
    assert_eq!(command(&mut core, details).await, ok());
    assert_eq!(d.calls()[1], "sendshortcut CTRL ALT, D, 0xf1");
    assert!(drain(&rx).is_empty());
}

#[tokio::test(start_paused = true)]
async fn no_active_window_does_nothing() {
    let d = FakeDesktop::with(None, None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    command(&mut core, check()).await;
    assert!(d.calls().is_empty());
    assert!(drain(&rx).is_empty());
}

#[tokio::test(start_paused = true)]
async fn title_match_when_class_differs() {
    // Proton's Wayland driver: different class, same title.
    let w = window("pathofexile2.exe", "Path of Exile 2", GAME_ADDR);
    let d = FakeDesktop::with(Some(w), None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    command(&mut core, check()).await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Loading { .. }]));
}

#[test]
fn game_window_matching() {
    let cfg = Config::default();
    assert!(game().is_game(&cfg));
    assert!(window("x", "Path of Exile 2", "0x1").is_game(&cfg));
    assert!(!window("firefox", "Path of Exile 2 Trade — Mozilla Firefox", "0x1").is_game(&cfg));
    assert!(!window("kitty", "nvim", "0x1").is_game(&cfg));
    let empty = Config { game_window_class: String::new(), game_window_title: " ".into(), ..cfg };
    assert!(!window("", "", "0x1").is_game(&empty));
}

#[tokio::test(start_paused = true)]
async fn nothing_copied_shows_toast() {
    let d = FakeDesktop::with(Some(game()), Some("previous"), None);
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    let start = tokio::time::Instant::now();
    command(&mut core, check()).await;
    assert!(start.elapsed() <= clip::ITEM_TIMEOUT);
    match drain(&rx).as_slice() {
        [UiEvent::Toast { message, anchor, .. }] => {
            assert_eq!(message, "No item under cursor");
            assert!(anchor.is_some());
        }
        other => panic!("{other:?}"),
    }
    // No submap without a card.
    assert!(!d.calls().iter().any(|c| c.starts_with("submap")));
    // The placeholder is not left on the clipboard.
    assert_eq!(d.clipboard(), None);
}

#[tokio::test(start_paused = true)]
async fn restore_clipboard() {
    let cfg = Config { restore_clipboard: true, ..Config::default() };
    let d = FakeDesktop::with(Some(game()), Some("my text"), Some(ITEM_TEXT));
    let (mut core, _rx) = setup(cfg.clone(), Some(d.clone()), PriceMode::Ok, 0);
    command(&mut core, check()).await;
    assert_eq!(d.clipboard().as_deref(), Some("my text"));
    assert_eq!(d.calls()[0], "clip read");
    assert!(is_sentinel_write(&d.calls()[1]), "{:?}", d.calls());
    assert!(d.calls().contains(&"clip write my text".to_string()));

    // Empty clipboard before → empty after.
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (mut core, _rx) = setup(cfg, Some(d.clone()), PriceMode::Ok, 0);
    command(&mut core, check()).await;
    assert_eq!(d.clipboard(), None);

    // Disabled (default) → the item text stays on the clipboard.
    let d = FakeDesktop::with(Some(game()), Some("my text"), Some(ITEM_TEXT));
    let (mut core, _rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    command(&mut core, check()).await;
    assert_eq!(d.clipboard().as_deref(), Some(ITEM_TEXT));
}

#[tokio::test(start_paused = true)]
async fn an_image_on_the_clipboard_is_not_cleared_or_faked() {
    let cfg = Config { restore_clipboard: true, ..Config::default() };
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    d.0.lock().unwrap().image = true;
    let (mut core, rx) = setup(cfg.clone(), Some(d.clone()), PriceMode::Ok, 0);
    command(&mut core, check()).await;
    // The item text stays: the image can't be put back.
    assert_eq!(d.clipboard().as_deref(), Some(ITEM_TEXT));
    assert!(!d.calls().contains(&"clip clear".to_string()), "{:?}", d.calls());
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Loading { .. }, ..]));

    // Nothing copied: the placeholder goes, and the toast says the image is gone.
    let d = FakeDesktop::with(Some(game()), None, None);
    d.0.lock().unwrap().image = true;
    let (mut core, rx) = setup(cfg, Some(d.clone()), PriceMode::Ok, 0);
    command(&mut core, check()).await;
    assert_eq!(d.clipboard(), None);
    match drain(&rx).as_slice() {
        [UiEvent::Toast { message, .. }] => {
            assert_eq!(message, &format!("No item under cursor. {}", clip::NOT_RESTORED));
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn new_check_aborts_previous_pricing() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 1000);
    command(&mut core, check()).await;
    d.0.lock().unwrap().on_copy = Some(ITEM_TEXT_2.into());
    command(&mut core, check()).await;
    core.pump().await;
    // Let any (wrongly) surviving first task finish too.
    tokio::time::sleep(Duration::from_secs(5)).await;
    while let Ok(done) = core.done_rx.try_recv() {
        core.on_done(done);
    }
    let ev = drain(&rx);
    let labels: Vec<String> = ev
        .iter()
        .map(|e| match e {
            UiEvent::Loading { item, .. } => format!("loading {}", item.label()),
            UiEvent::Result { item, .. } => format!("result {}", item.label()),
            other => format!("{other:?}"),
        })
        .collect();
    assert_eq!(
        labels,
        vec![
            "loading Hate Loop Ruby Ring",
            "loading Victory Beads Jade Amulet",
            "result Victory Beads Jade Amulet"
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn stale_results_are_dropped() {
    let (mut core, rx) = setup(Config::default(), None, PriceMode::Ok, 0);
    let origin = Origin::Overlay;
    let stale = core.generation(origin);
    core.cancel_pricing(origin);
    core.on_done(Done { origin, generation: stale, event: UiEvent::Close });
    assert!(drain(&rx).is_empty());
    core.on_done(Done { origin, generation: core.generation(origin), event: UiEvent::Close });
    assert_eq!(drain(&rx).len(), 1);
}

#[tokio::test(start_paused = true)]
async fn close_leaves_submap_and_cancels() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 1000);
    command(&mut core, check()).await;
    assert_eq!(command(&mut core, Command::Close).await, ok());
    assert_eq!(d.calls().last().unwrap(), "submap reset");
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(core.done_rx.try_recv().is_err(), "pricing was not aborted");
    let ev = drain(&rx);
    assert!(matches!(ev.as_slice(), [UiEvent::Loading { .. }, UiEvent::Close]), "{ev:?}");
    assert!(core.shown.is_none());
}

#[tokio::test(start_paused = true)]
async fn details_with_and_without_card() {
    // Without a card: copy + check, then ShowDetails.
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 10);
    command(&mut core, details()).await;
    let ev = drain(&rx);
    assert!(matches!(ev.as_slice(), [UiEvent::Loading { .. }, UiEvent::ShowDetails]), "{ev:?}");
    let copies = d.calls().iter().filter(|c| c.contains("CTRL ALT, C")).count();
    assert_eq!(copies, 1);
    // With a card: no second copy keystroke.
    command(&mut core, details()).await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::ShowDetails]));
    assert_eq!(d.calls().iter().filter(|c| c.contains("CTRL ALT, C")).count(), 1);
    // UI entered details mode → details submap (mouse clicks and hotkeys only).
    let seq = core.showing.load(Ordering::Relaxed);
    core.handle_request(UiRequest::DetailsOpened { seq }).await;
    assert_eq!(d.calls().last().unwrap(), "submap poe2-pricer-details");
    // Back to compact (a toast replaced the editor): the card submap again.
    core.handle_request(UiRequest::DetailsClosed { seq }).await;
    assert_eq!(d.calls().last().unwrap(), "submap poe2-pricer");
    // A late DetailsOpened after the card was closed is ignored (no submap without Esc).
    command(&mut core, Command::Close).await;
    let n = d.calls().len();
    core.handle_request(UiRequest::DetailsOpened { seq }).await;
    assert_eq!(d.calls().len(), n, "{:?}", d.calls());
    // One from an older showing too.
    command(&mut core, check()).await;
    core.handle_request(UiRequest::DetailsOpened { seq: seq.wrapping_sub(1) }).await;
    assert_ne!(d.calls().last().unwrap(), "submap poe2-pricer-details");
    // Nothing under the cursor → no ShowDetails.
    let d = FakeDesktop::with(Some(game()), None, None);
    let (mut core, rx) = setup(Config::default(), Some(d), PriceMode::Ok, 10);
    command(&mut core, details()).await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Toast { .. }]));
}

#[tokio::test(start_paused = true)]
async fn rate_limit_becomes_error_with_countdown() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d), PriceMode::RateLimited, 0);
    command(&mut core, check()).await;
    core.pump().await;
    match drain(&rx).as_slice() {
        [UiEvent::Loading { .. }, UiEvent::Error { retry_after_s, message, kind, origin, .. }] => {
            assert_eq!(*retry_after_s, Some(42));
            assert_eq!((*kind, *origin), (ErrorKind::RateLimited, Origin::Overlay));
            assert!(message.contains("rate limited"), "{message}");
        }
        other => panic!("{other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn panics_never_kill_the_core() {
    let d = FakeDesktop::with(Some(game()), None, Some("Item Class: PANIC\na\nb\nc"));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Panic, 0);
    command(&mut core, check()).await;
    match drain(&rx).as_slice() {
        [UiEvent::Toast { message, .. }] => assert!(message.contains("internal"), "{message}"),
        other => panic!("{other:?}"),
    }
    // Pricing panic → Error event.
    d.0.lock().unwrap().on_copy = Some(ITEM_TEXT.into());
    command(&mut core, check()).await;
    core.pump().await;
    match drain(&rx).as_slice() {
        [UiEvent::Loading { .. }, UiEvent::Error { message, .. }] => {
            assert!(message.contains("Internal error"), "{message}")
        }
        other => panic!("{other:?}"),
    }
    // Still answering.
    let r = command(&mut core, Command::Ping).await;
    assert!(r.ok);
}

#[tokio::test(start_paused = true)]
async fn not_an_item_text() {
    let (mut core, rx) = setup(Config::default(), None, PriceMode::Ok, 0);
    let r = command(&mut core, Command::CheckText { text: "hello".into() }).await;
    assert!(!r.ok);
    assert!(r.not_an_item);
    // Neutral wording: the text came from a file or the paste window, not the clipboard.
    assert_eq!(
        r.message.as_deref(),
        Some("Not a Path of Exile 2 item (item text starts with \"Item Class:\")")
    );
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Toast { .. }]));
    // An item we can't handle is a plain error, not "not an item".
    let r = command(&mut core, Command::CheckText { text: "Item Class: Rings\n".into() }).await;
    assert!(!r.ok && !r.not_an_item, "{r:?}");
    assert_eq!(r.message.as_deref(), Some("Unsupported item: too short"));
}

#[tokio::test(start_paused = true)]
async fn check_text_command_and_window_request() {
    // Socket CheckText in the daemon: anchor from the cursor, submap entered.
    let d = FakeDesktop::with(Some(game()), None, None);
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    let r = command(&mut core, Command::CheckText { text: ITEM_TEXT.into() }).await;
    assert_eq!(r, ok());
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Loading { anchor: Some(_), .. }]));
    assert_eq!(d.calls(), vec!["submap poe2-pricer".to_string()]);

    // Fallback window (no desktop): no anchor, no Hyprland calls.
    let (mut core, rx) = setup(Config::default(), None, PriceMode::Ok, 0);
    core.handle_request(UiRequest::CheckText { text: ITEM_TEXT.into(), origin: Origin::Window }).await;
    core.pump().await;
    let ev = drain(&rx);
    assert!(
        matches!(
            ev.as_slice(),
            [
                UiEvent::Loading { anchor: None, origin: Origin::Window, .. },
                UiEvent::Result { origin: Origin::Window, .. }
            ]
        ),
        "{ev:?}"
    );
}

#[tokio::test(start_paused = true)]
async fn window_searches_leave_details_to_the_hovered_item() {
    // App window on Hyprland: no submap (it would swallow Esc and every other bind while
    // nothing is shown), no card state.
    let d = FakeDesktop::with(Some(game()), None, None);
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    core.handle_request(UiRequest::CheckText { text: ITEM_TEXT.into(), origin: Origin::Window }).await;
    core.pump().await;
    let ev = drain(&rx);
    assert!(
        matches!(
            ev.as_slice(),
            [UiEvent::Loading { origin: Origin::Window, .. }, UiEvent::Result { origin: Origin::Window, .. }]
        ),
        "{ev:?}"
    );
    assert!(core.shown.is_none());

    let item = Box::new(item_for(ITEM_TEXT_2));
    let plan = Box::new(plan_for(&item));
    core.handle_request(UiRequest::Search { item, plan, origin: Origin::Window }).await;
    core.pump().await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Result { origin: Origin::Window, .. }]));
    assert!(core.shown.is_none());
    assert!(!d.calls().iter().any(|c| c.starts_with("submap")), "{:?}", d.calls());

    // Ctrl+Alt+D in the game then prices the hovered item instead of opening an empty card.
    d.0.lock().unwrap().on_copy = Some(ITEM_TEXT.into());
    command(&mut core, details()).await;
    assert!(matches!(
        drain(&rx).as_slice(),
        [UiEvent::Loading { origin: Origin::Overlay, .. }, UiEvent::ShowDetails]
    ));
}

#[tokio::test(start_paused = true)]
async fn window_check_keeps_the_open_card_closable() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    command(&mut core, check()).await;
    let seq = match drain(&rx).as_slice() {
        [UiEvent::Loading { seq, .. }] => *seq,
        other => panic!("{other:?}"),
    };
    core.handle_request(UiRequest::CheckText { text: ITEM_TEXT_2.into(), origin: Origin::Window }).await;
    assert!(core.shown.is_some());
    core.handle_request(UiRequest::Closed { seq }).await;
    assert!(core.shown.is_none());
    assert_eq!(d.calls().last().unwrap(), "submap reset");
}

#[tokio::test(start_paused = true)]
async fn window_check_failures_go_to_the_window() {
    let d = FakeDesktop::with(Some(game()), None, None);
    let (tx, rx) = async_channel::unbounded();
    let mut core = core(Config::default(), Some(&d), tx);
    core.handle_request(UiRequest::CheckText { text: ITEM_TEXT.into(), origin: Origin::Window }).await;
    match drain(&rx).as_slice() {
        [UiEvent::Error { message, kind: ErrorKind::NotReady, origin: Origin::Window, .. }] => {
            assert!(message.contains("still loading"))
        }
        other => panic!("{other:?}"),
    }

    core.on_engine(EngineStatus::Ready(FakePricer::new(Duration::ZERO, PriceMode::Ok)));
    core.handle_request(UiRequest::CheckText { text: "hello".into(), origin: Origin::Window }).await;
    assert!(matches!(
        drain(&rx).as_slice(),
        [UiEvent::Error { kind: ErrorKind::Unsupported, origin: Origin::Window, .. }]
    ));
    assert!(d.calls().is_empty(), "{:?}", d.calls());
}

#[tokio::test(start_paused = true)]
async fn search_request_reprices() {
    let (mut core, rx) = setup(Config::default(), None, PriceMode::Ok, 0);
    let item = Box::new(item_for(ITEM_TEXT_2));
    let plan = Box::new(plan_for(&item));
    core.handle_request(UiRequest::Search { item, plan, origin: Origin::Overlay }).await;
    core.pump().await;
    match drain(&rx).as_slice() {
        [UiEvent::Result { item, .. }] => assert_eq!(item.label(), "Victory Beads Jade Amulet"),
        other => panic!("{other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn engine_not_ready() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (tx, rx) = async_channel::unbounded();
    let mut core = core(Config::default(), Some(&d), tx);
    command(&mut core, check()).await;
    match drain(&rx).as_slice() {
        [UiEvent::Toast { message, .. }] => assert!(message.contains("still loading")),
        other => panic!("{other:?}"),
    }
    // No copy keystroke while the engine is missing.
    assert!(!d.calls().iter().any(|c| c.contains("CTRL ALT, C")));

    core.on_engine(EngineStatus::Failed("network down".into()));
    match drain(&rx).as_slice() {
        [UiEvent::Error { message, .. }] => assert!(message.contains("network down")),
        other => panic!("{other:?}"),
    }
    // Reported once only.
    core.on_engine(EngineStatus::Failed("network down".into()));
    assert!(drain(&rx).is_empty());
    // A hotkey press then shows a toast: an Error would be dropped by an overlay whose last
    // card (e.g. the startup error above) was dismissed.
    command(&mut core, check()).await;
    match drain(&rx).as_slice() {
        [UiEvent::Toast { message, anchor: Some(_), .. }] => assert!(message.contains("network down")),
        other => panic!("{other:?}"),
    }

    core.on_engine(EngineStatus::Ready(FakePricer::new(Duration::ZERO, PriceMode::Ok)));
    command(&mut core, check()).await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Loading { .. }]));
}

#[tokio::test(start_paused = true)]
async fn hyprland_down_is_reported() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    d.0.lock().unwrap().hypr_down = true;
    let (mut core, rx) = setup(Config::default(), Some(d), PriceMode::Ok, 0);
    assert_eq!(command(&mut core, check()).await, ok());
    match drain(&rx).as_slice() {
        [UiEvent::Toast { message, .. }] => assert!(message.contains("Hyprland")),
        other => panic!("{other:?}"),
    }
}

#[tokio::test(start_paused = true)]
async fn refused_copy_keystroke_is_a_toast() {
    let d = FakeDesktop::with(Some(game()), Some("mine"), Some(ITEM_TEXT));
    d.0.lock().unwrap().shortcut_refused = true;
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    command(&mut core, check()).await;
    match drain(&rx).as_slice() {
        [UiEvent::Toast { message, anchor: Some(_), .. }] => {
            assert!(message.contains("copy keystroke"), "{message}")
        }
        other => panic!("{other:?}"),
    }
    // The placeholder was removed again.
    assert_eq!(d.clipboard(), None);
}

#[tokio::test(start_paused = true)]
async fn forward_comes_from_the_trigger_not_the_startup_config() {
    // The daemon started with CTRL, D; the user changed the bind to SUPER, P and re-ran setup.
    let d = FakeDesktop::with(Some(window("kitty", "zsh", "0xf1")), None, None);
    let (mut core, _rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    command(&mut core, Command::Check { forward: Some("SUPER, P".into()) }).await;
    command(&mut core, Command::Details { forward: Some("SUPER SHIFT, P".into()) }).await;
    assert_eq!(d.calls(), vec!["sendshortcut SUPER, P, 0xf1", "sendshortcut SHIFT SUPER, P, 0xf1"]);
}

#[tokio::test(start_paused = true)]
async fn without_ui_the_submap_is_never_entered() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    let mut core = core.without_ui();
    command(&mut core, check()).await;
    command(&mut core, Command::CheckText { text: ITEM_TEXT_2.into() }).await;
    core.pump().await;
    assert!(!d.calls().iter().any(|c| c == "submap poe2-pricer"), "{:?}", d.calls());
    // Still priced (and logged by the no-GUI daemon).
    assert!(drain(&rx).iter().any(|e| matches!(e, UiEvent::Result { .. })));
}

#[tokio::test(start_paused = true)]
async fn closed_request_and_open_url_validation() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 1000);
    command(&mut core, check()).await;
    let seq = match drain(&rx).as_slice() {
        [UiEvent::Loading { seq, .. }] => *seq,
        other => panic!("{other:?}"),
    };
    core.handle_request(UiRequest::Closed { seq }).await;
    assert!(core.shown.is_none());
    assert_eq!(d.calls().last().unwrap(), "submap reset");
    drain(&rx);
    // Non-web URLs are refused (and nothing is spawned).
    core.handle_request(UiRequest::OpenUrl { url: "file:///etc/passwd".into(), origin: Origin::Overlay })
        .await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Error { .. }]));
}

#[tokio::test(start_paused = true)]
async fn stale_closed_does_not_cancel_the_next_check() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 100);
    command(&mut core, check()).await;
    let first = match drain(&rx).as_slice() {
        [UiEvent::Loading { seq, .. }] => *seq,
        other => panic!("{other:?}"),
    };
    // The UI's auto-close for the first card is queued while the next check runs.
    d.0.lock().unwrap().on_copy = Some(ITEM_TEXT_2.into());
    command(&mut core, check()).await;
    let second = match drain(&rx).as_slice() {
        [UiEvent::Loading { seq, .. }] => *seq,
        other => panic!("{other:?}"),
    };
    assert_ne!(first, second);
    core.handle_request(UiRequest::Closed { seq: first }).await;
    assert!(core.shown.is_some(), "stale Closed must not close the new card");
    core.pump().await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Result { .. }]));
    core.handle_request(UiRequest::Closed { seq: second }).await;
    assert!(core.shown.is_none());
    assert_eq!(d.calls().last().unwrap(), "submap reset");
}

#[tokio::test(start_paused = true)]
async fn run_loop_handles_channels_and_shutdown() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (ev_tx, ev_rx) = async_channel::unbounded();
    let core = core(Config::default(), Some(&d), ev_tx);
    let (cmd_tx, cmd_rx) = mpsc::channel(4);
    let (req_tx, req_rx) = async_channel::unbounded();
    let (eng_tx, eng_rx) = mpsc::channel(4);
    let (stop_tx, stop_rx) = oneshot::channel::<()>();
    let task = tokio::spawn(core.run(cmd_rx, req_rx, eng_rx, async {
        let _ = stop_rx.await;
        Exit::Requested
    }));
    eng_tx.send(EngineStatus::Ready(FakePricer::new(Duration::from_millis(5), PriceMode::Ok))).await.unwrap();
    // Let the loop take the engine before the command (select! picks ready branches randomly).
    tokio::time::sleep(Duration::from_millis(1)).await;
    let (rtx, rrx) = oneshot::channel();
    cmd_tx.send((check(), rtx)).await.unwrap();
    assert!(rrx.await.unwrap().ok);
    // Loading then Result, delivered by the loop itself.
    assert!(matches!(next_event(&ev_rx).await, UiEvent::Loading { .. }));
    assert!(matches!(next_event(&ev_rx).await, UiEvent::Result { .. }));
    // Closing the UI-request and engine channels must not end or spin the loop.
    drop(req_tx);
    drop(eng_tx);
    let (rtx, rrx) = oneshot::channel();
    cmd_tx.send((Command::Ping, rtx)).await.unwrap();
    assert!(rrx.await.unwrap().ok);
    stop_tx.send(()).unwrap();
    assert_eq!(task.await.unwrap(), Exit::Requested);
    // Card was shown → closed on shutdown, submap reset (first call is the startup reset).
    assert!(matches!(next_event(&ev_rx).await, UiEvent::Close));
    let calls = d.calls();
    assert_eq!(calls.first().unwrap(), "submap reset");
    assert_eq!(calls.last().unwrap(), "submap reset");
}

#[tokio::test(start_paused = true)]
async fn click_is_passed_to_the_ui_which_decides() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 10);
    command(&mut core, check()).await;
    drain(&rx);
    let r = command(&mut core, Command::Click).await;
    assert!(r.ok);
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Click]));
    // The core itself does not close or leave the submap on a click.
    assert_ne!(d.calls().last().map(String::as_str), Some("submap reset"));
}

#[tokio::test(start_paused = true)]
async fn show_needs_the_app_window() {
    let (mut core, rx) = setup(Config::default(), None, PriceMode::Ok, 0);
    let r = command(&mut core, Command::Show { token: None }).await;
    assert!(!r.ok);
    assert_eq!(r.message.as_deref(), Some(super::NO_WINDOW));
    assert!(drain(&rx).is_empty());
    let (core, rx) = setup(Config::default(), None, PriceMode::Ok, 0);
    let mut core = core.with_window();
    assert!(command(&mut core, Command::Show { token: Some("t1".into()) }).await.ok);
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::ShowWindow { token: Some(t) }] if t == "t1"));
}

#[tokio::test(start_paused = true)]
async fn quit_ends_the_run_loop() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (ev_tx, _ev_rx) = async_channel::unbounded();
    let core = core(Config::default(), Some(&d), ev_tx);
    let (cmd_tx, cmd_rx) = mpsc::channel(4);
    let (_req_tx, req_rx) = async_channel::unbounded();
    let (_eng_tx, eng_rx) = mpsc::channel(4);
    let task = tokio::spawn(core.run(cmd_rx, req_rx, eng_rx, std::future::pending()));
    let (rtx, rrx) = oneshot::channel();
    cmd_tx.send((Command::Quit, rtx)).await.unwrap();
    assert!(rrx.await.unwrap().ok);
    assert_eq!(task.await.unwrap(), Exit::Quit);
    assert_eq!(d.calls().last().unwrap(), "submap reset");
}

/// A core with `pricer` loaded; the handles of the pricer stay with the caller.
fn setup_with(
    desktop: Option<&FakeDesktop>,
    pricer: FakePricer,
) -> (TestCore, async_channel::Receiver<UiEvent>) {
    let (tx, rx) = async_channel::unbounded();
    let mut core = core(Config::default(), desktop, tx);
    core.on_engine(EngineStatus::Ready(pricer));
    drain(&rx);
    (core, rx)
}

#[tokio::test(start_paused = true)]
async fn unwritable_clipboard_never_prices_the_previous_item() {
    // The clipboard still holds an item from an earlier copy and can't be overwritten.
    let d = FakeDesktop::with(Some(game()), Some(ITEM_TEXT_2), Some(ITEM_TEXT));
    d.0.lock().unwrap().clipboard_read_only = true;
    let pricer = FakePricer::new(Duration::ZERO, PriceMode::Ok);
    let searches = pricer.searches.clone();
    let (mut core, rx) = setup_with(Some(&d), pricer);
    assert_eq!(command(&mut core, check()).await, ok());
    match drain(&rx).as_slice() {
        [UiEvent::Toast { message, anchor: Some(_), .. }] => assert_eq!(message, "Clipboard not writable"),
        other => panic!("{other:?}"),
    }
    let calls = d.calls();
    assert!(!calls.iter().any(|c| c.starts_with("sendshortcut")), "{calls:?}");
    assert!(searches.lock().unwrap().is_empty());
    assert!(core.shown.is_none());
}

#[tokio::test(start_paused = true)]
async fn retry_prices_the_shown_search_again() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let pricer = FakePricer::new(Duration::ZERO, PriceMode::RateLimited);
    let (mode, searches) = (pricer.mode.clone(), pricer.searches.clone());
    let (mut core, rx) = setup_with(Some(&d), pricer);
    command(&mut core, check()).await;
    core.pump().await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Loading { .. }, UiEvent::Error { .. }]));

    // Still blocked: the retry asks the pricer (and so its rate limiter) again.
    core.handle_request(UiRequest::Retry { origin: Origin::Overlay }).await;
    core.pump().await;
    assert!(matches!(
        drain(&rx).as_slice(),
        [UiEvent::Error { kind: ErrorKind::RateLimited, retry_after_s: Some(42), .. }]
    ));
    *mode.lock().unwrap() = PriceMode::Ok;
    core.handle_request(UiRequest::Retry { origin: Origin::Overlay }).await;
    core.pump().await;
    match drain(&rx).as_slice() {
        [UiEvent::Result { item, origin: Origin::Overlay, .. }] => {
            assert_eq!(item.label(), "Hate Loop Ruby Ring")
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(searches.lock().unwrap().len(), 3);

    // Nothing to retry once the card is closed.
    command(&mut core, Command::Close).await;
    drain(&rx);
    core.handle_request(UiRequest::Retry { origin: Origin::Overlay }).await;
    assert_eq!(searches.lock().unwrap().len(), 3);
}

#[tokio::test(start_paused = true)]
async fn engine_start_waits_for_retry_after() {
    let (tx, mut rx) = mpsc::channel(8);
    let start = Instant::now();
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let log = attempts.clone();
    let built = retry_build(
        move || {
            let n = {
                let mut log = log.lock().unwrap();
                log.push(start.elapsed());
                log.len()
            };
            async move {
                match n {
                    1 => Err(anyhow::Error::new(TradeError::RateLimited { retry_after_s: 120 })
                        .context("loading the trade leagues")),
                    2 => Err(anyhow::anyhow!("connection reset")),
                    _ => Ok(n),
                }
            }
        },
        &tx,
    )
    .await;
    assert_eq!(built, Some(3));
    let at = attempts.lock().unwrap().clone();
    // Retry-After beats the 2 s backoff; the plain failure after it waits the next backoff.
    assert!(at[1] - at[0] >= Duration::from_secs(120), "{at:?}");
    assert!(at[1] - at[0] < Duration::from_secs(121), "{at:?}");
    assert_eq!(at[2] - at[1], BACKOFF_START * 2);
    for _ in 0..2 {
        assert!(matches!(rx.try_recv(), Ok(EngineStatus::Failed(_))));
    }
}

#[tokio::test(start_paused = true)]
async fn window_check_leaves_the_overlay_alone() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    core.handle_request(UiRequest::CheckText { text: ITEM_TEXT_2.into(), origin: Origin::Window }).await;
    core.pump().await;
    assert!(matches!(
        drain(&rx).as_slice(),
        [
            UiEvent::Loading { origin: Origin::Window, seq: 0, .. },
            UiEvent::Result { origin: Origin::Window, .. }
        ]
    ));
    assert!(d.calls().is_empty(), "{:?}", d.calls());
    assert!(core.shown.is_none());

    // With a card shown, a window check neither replaces it nor touches its keys.
    command(&mut core, check()).await;
    let seq = match drain(&rx).as_slice() {
        [UiEvent::Loading { seq, .. }] => *seq,
        other => panic!("{other:?}"),
    };
    let before = d.calls();
    core.handle_request(UiRequest::CheckText { text: ITEM_TEXT_2.into(), origin: Origin::Window }).await;
    core.handle_request(UiRequest::CheckText { text: "not an item".into(), origin: Origin::Window }).await;
    assert_eq!(d.calls(), before);
    assert_eq!(core.shown.as_ref().map(|i| i.label()).as_deref(), Some("Hate Loop Ruby Ring"));
    assert_eq!(core.showing.load(Ordering::Relaxed), seq);
}

#[tokio::test(start_paused = true)]
async fn open_search_opens_the_trade_site() {
    let d = FakeDesktop::with(Some(game()), None, None);
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    let plan = Box::new(plan_for(&item_for(ITEM_TEXT)));
    core.handle_request(UiRequest::OpenSearch { plan, origin: Origin::Overlay }).await;
    assert_eq!(d.calls(), vec!["open https://trade.example/search/Test".to_string()]);
    assert!(drain(&rx).is_empty());
}

#[tokio::test(start_paused = true)]
async fn a_link_that_fails_to_open_is_reported_where_it_was_clicked() {
    let (mut core, rx) = setup(Config::default(), None, PriceMode::Ok, 0);
    for origin in [Origin::Window, Origin::Overlay] {
        // Not a web URL, so it fails before anything is opened.
        let url = "file:///etc/passwd".to_string();
        core.handle_request(UiRequest::OpenUrl { url, origin }).await;
        match drain(&rx).as_slice() {
            [UiEvent::Error { origin: o, .. }] => assert_eq!(*o, origin),
            other => panic!("{other:?}"),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn icons_follow_the_result() {
    let mut pricer = FakePricer::new(Duration::ZERO, PriceMode::Ok);
    pricer.icons = true;
    let (mut core, rx) = setup_with(None, pricer);
    core.handle_request(UiRequest::CheckText { text: ITEM_TEXT.into(), origin: Origin::Overlay }).await;
    core.pump().await;
    core.pump().await;
    assert!(matches!(
        drain(&rx).as_slice(),
        [UiEvent::Loading { .. }, UiEvent::Result { .. }, UiEvent::IconsReady]
    ));
}

#[tokio::test(start_paused = true)]
async fn hotkey_outside_the_game_without_forward_does_nothing() {
    let d =
        FakeDesktop::with(Some(window("firefox", "Mozilla Firefox", "0xf1")), Some("mine"), Some(ITEM_TEXT));
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    command(&mut core, check()).await;
    command(&mut core, details()).await;
    assert!(d.calls().is_empty(), "{:?}", d.calls());
    assert!(drain(&rx).is_empty());
    assert_eq!(core.status().game_seen_unix, None);
}

#[tokio::test(start_paused = true)]
async fn copied_item_text_is_priced_only_in_the_game() {
    let d = FakeDesktop::with(Some(window("firefox", "Mozilla Firefox", "0xf1")), None, None);
    let (mut core, rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    core.copied(ITEM_TEXT.into()).await;
    assert!(drain(&rx).is_empty());
    d.0.lock().unwrap().window = Some(game());
    core.copied("some text".into()).await;
    assert!(drain(&rx).is_empty());
    core.copied(ITEM_TEXT.into()).await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Loading { anchor: Some(_), .. }]));
    // The copy came from the game: no keystroke, no clipboard writes.
    assert_eq!(d.calls(), vec!["submap poe2-pricer".to_string()]);
    assert!(core.status().game_seen_unix.is_some());
}

#[tokio::test(start_paused = true)]
async fn status_reports_engine_game_and_rate_limit() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let (ev_tx, ev_rx) = async_channel::unbounded();
    let core = core(Config::default(), Some(&d), ev_tx);
    let (cmd_tx, cmd_rx) = mpsc::channel(4);
    let (_req_tx, req_rx) = async_channel::unbounded();
    let (eng_tx, eng_rx) = mpsc::channel(4);
    let task = tokio::spawn(core.run(cmd_rx, req_rx, eng_rx, std::future::pending()));

    async fn status(rx: &async_channel::Receiver<UiEvent>) -> StatusSnapshot {
        loop {
            match rx.recv().await.unwrap() {
                UiEvent::Status(s) => return *s,
                UiEvent::Capabilities(c) => assert_eq!(c, CAPABILITIES),
                _ => {}
            }
        }
    }
    let s = status(&ev_rx).await;
    assert_eq!(
        (s.desktop, s.engine, s.league, s.hotkeys),
        (DesktopKind::Hyprland, EngineState::Loading, None, SetupState::Current)
    );
    assert_eq!(s.game_seen_unix, None);

    eng_tx.send(EngineStatus::Ready(FakePricer::new(Duration::ZERO, PriceMode::RateLimited))).await.unwrap();
    let s = status(&ev_rx).await;
    assert_eq!((s.engine, s.league.as_deref()), (EngineState::Ready, Some("Test")));

    let (rtx, rrx) = oneshot::channel();
    cmd_tx.send((check(), rtx)).await.unwrap();
    rrx.await.unwrap();
    assert!(status(&ev_rx).await.game_seen_unix.is_some());
    // The rate-limited result, then the block's end.
    let s = status(&ev_rx).await;
    let until = s.rate_limited_until_unix.expect("rate limited");
    assert!(until >= unix_now() + 41, "{until}");
    let blocked = Instant::now();
    let s = status(&ev_rx).await;
    assert_eq!(s.rate_limited_until_unix, None);
    assert_eq!(blocked.elapsed(), Duration::from_secs(42));
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn apply_config_updates_the_ui_and_reloads_price_data() {
    let (tx, rx) = async_channel::unbounded();
    let (rebuild_tx, mut rebuild) = mpsc::unbounded_channel();
    let mut core = core(Config::default(), None, tx).with_rebuild(rebuild_tx);
    let pricer = FakePricer::new(Duration::ZERO, PriceMode::Ok);
    let applied = pricer.applied.clone();
    core.on_engine(EngineStatus::Ready(pricer));
    drain(&rx);
    applied.lock().unwrap().clear();

    let mut cfg = Config::default();
    cfg.overlay_timeout_s += 5;
    core.handle_request(UiRequest::ApplyConfig(Box::new(cfg.clone()))).await;
    match drain(&rx).as_slice() {
        [UiEvent::Config(ui)] => assert_eq!(ui.overlay_timeout_s, cfg.overlay_timeout_s),
        other => panic!("{other:?}"),
    }
    // Only the UI reads that one.
    assert!(rebuild.try_recv().is_err());

    // The engine takes a league change itself.
    cfg.league = "Hardcore".into();
    core.handle_request(UiRequest::ApplyConfig(Box::new(cfg.clone()))).await;
    assert!(drain(&rx).is_empty());
    assert!(rebuild.try_recv().is_err());
    assert_eq!(*applied.lock().unwrap(), ["Hardcore"]);

    // Other endpoints need a new engine, and so does every change until it is ready.
    cfg.endpoints.trade_api = "https://trade.example/api".into();
    core.handle_request(UiRequest::ApplyConfig(Box::new(cfg.clone()))).await;
    assert_eq!(rebuild.try_recv().unwrap().endpoints, cfg.endpoints);
    cfg.league = "Standard".into();
    core.handle_request(UiRequest::ApplyConfig(Box::new(cfg.clone()))).await;
    assert_eq!(rebuild.try_recv().unwrap().league, "Standard");
    assert_eq!(*applied.lock().unwrap(), ["Hardcore"]);
    assert_eq!(core.cfg, cfg);
    // The old engine keeps pricing until the new one is ready.
    core.handle_request(UiRequest::CheckText { text: ITEM_TEXT.into(), origin: Origin::Window }).await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Loading { .. }]));
    core.on_engine(EngineStatus::Failed("network down".into()));
    assert!(drain(&rx).is_empty());
    assert!(core.ready().is_ok());
}

#[tokio::test(start_paused = true)]
async fn apply_config_hands_new_hotkeys_to_the_hotkey_source() {
    let d = FakeDesktop::with(Some(game()), None, None);
    let (mut core, _rx) = setup(Config::default(), Some(d.clone()), PriceMode::Ok, 0);
    let cfg = Config { overlay_timeout_s: 30, ..Config::default() };
    core.handle_request(UiRequest::ApplyConfig(Box::new(cfg.clone()))).await;
    assert!(!d.calls().iter().any(|c| c.starts_with("hotkeys")), "{:?}", d.calls());

    let cfg = Config { hotkey_check: "F5".into(), ..cfg };
    core.handle_request(UiRequest::ApplyConfig(Box::new(cfg))).await;
    assert_eq!(
        d.calls().iter().filter(|c| c.starts_with("hotkeys")).collect::<Vec<_>>(),
        ["hotkeys F5 CTRL ALT, D"]
    );
}

fn trigger(mode: &str) -> Config {
    Config { trigger_mode: mode.into(), ..Config::default() }
}

#[tokio::test(start_paused = true)]
async fn listen_starts_the_trigger_of_the_mode() {
    let d = FakeDesktop::with(Some(game()), None, None);
    d.0.lock().unwrap().watchable = true;
    let (mut core, _rx) = setup(trigger("hotkey"), Some(d.clone()), PriceMode::Ok, 0);
    core.listen();
    assert!(core.hotkey_rx.is_some() && core.copies_rx.is_none());
    assert!(d.0.lock().unwrap().copies.is_none());

    let d = FakeDesktop::with(Some(game()), None, None);
    d.0.lock().unwrap().watchable = true;
    let (mut core, _rx) = setup(trigger("copy"), Some(d.clone()), PriceMode::Ok, 0);
    core.listen();
    assert!(core.hotkey_rx.is_none() && core.copies_rx.is_some());
    assert!(d.0.lock().unwrap().hotkeys.is_none());

    // Copy mode where the clipboard can't be watched: nothing to listen to.
    let d = FakeDesktop::with(Some(game()), None, None);
    let (mut core, _rx) = setup(trigger("copy"), Some(d.clone()), PriceMode::Ok, 0);
    core.listen();
    assert!(core.hotkey_rx.is_none() && core.copies_rx.is_none());
    assert!(d.0.lock().unwrap().hotkeys.is_none());
}

#[tokio::test(start_paused = true)]
async fn run_loop_prices_from_the_hotkey_source_and_the_copy_watch() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    d.0.lock().unwrap().watchable = true;
    let (ev_tx, ev_rx) = async_channel::unbounded();
    let mut core = core(trigger("hotkey"), Some(&d), ev_tx);
    core.on_engine(EngineStatus::Ready(FakePricer::new(Duration::ZERO, PriceMode::Ok)));
    core.listen();
    let (_cmd_tx, cmd_rx) = mpsc::channel(4);
    let (req_tx, req_rx) = async_channel::unbounded();
    let (_eng_tx, eng_rx) = mpsc::channel(4);
    let task = tokio::spawn(core.run(cmd_rx, req_rx, eng_rx, std::future::pending()));

    let hotkeys = d.0.lock().unwrap().hotkeys.clone().expect("hotkey source started");
    hotkeys.send(check()).unwrap();
    assert!(matches!(next_event(&ev_rx).await, UiEvent::Loading { .. }));
    assert!(matches!(next_event(&ev_rx).await, UiEvent::Result { .. }));

    // Switching to the copy mode drops the hotkey source and watches the clipboard.
    req_tx.send(UiRequest::ApplyConfig(Box::new(trigger("copy")))).await.unwrap();
    let copies = loop {
        tokio::time::sleep(Duration::from_millis(1)).await;
        if let Some(tx) = d.0.lock().unwrap().copies.clone() {
            break tx;
        }
    };
    assert!(hotkeys.is_closed());
    copies.send(ITEM_TEXT_2.into()).await.unwrap();
    loop {
        match next_event(&ev_rx).await {
            UiEvent::Loading { item, .. } => break assert_eq!(item.label(), "Victory Beads Jade Amulet"),
            UiEvent::Config(_) => {}
            other => panic!("{other:?}"),
        }
    }
    task.abort();
}

#[tokio::test(start_paused = true)]
async fn the_copy_watch_does_not_price_the_hotkey_checks_own_copies() {
    let cfg = Config { restore_clipboard: true, ..trigger("copy") };
    // The clipboard held another item before the check.
    let d = FakeDesktop::with(Some(game()), Some(ITEM_TEXT_2), Some(ITEM_TEXT));
    d.0.lock().unwrap().watchable = true;
    let pricer = FakePricer::new(Duration::ZERO, PriceMode::Ok);
    let searches = pricer.searches.clone();
    let (mut core, rx) = setup_with(Some(&d), pricer);
    core.cfg = cfg;
    core.listen();
    command(&mut core, check()).await;
    core.pump().await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Loading { .. }, UiEvent::Result { .. }]));
    assert_eq!(d.clipboard().as_deref(), Some(ITEM_TEXT_2));

    // The watch reports the copy and the restored text: neither is priced.
    core.copied(ITEM_TEXT.into()).await;
    core.copied(ITEM_TEXT_2.into()).await;
    assert!(drain(&rx).is_empty());
    assert_eq!(searches.lock().unwrap().len(), 1);

    // Copied again later, it is the user's copy.
    tokio::time::sleep(OWN_COPIES_WINDOW).await;
    core.copied(ITEM_TEXT_2.into()).await;
    core.pump().await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Loading { .. }, UiEvent::Result { .. }]));
    assert_eq!(searches.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn the_same_item_copied_twice_is_priced_once() {
    let d = FakeDesktop::with(Some(game()), None, None);
    let pricer = FakePricer::new(Duration::ZERO, PriceMode::Ok);
    let searches = pricer.searches.clone();
    let (mut core, rx) = setup_with(Some(&d), pricer);
    core.copied(ITEM_TEXT.into()).await;
    core.pump().await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Loading { .. }, UiEvent::Result { .. }]));
    // A clipboard manager taking the selection over reports the same text again.
    core.copied(ITEM_TEXT.into()).await;
    assert!(drain(&rx).is_empty());
    assert_eq!(searches.lock().unwrap().len(), 1);

    tokio::time::sleep(COPY_DEBOUNCE).await;
    core.copied(ITEM_TEXT.into()).await;
    core.pump().await;
    assert!(matches!(drain(&rx).as_slice(), [UiEvent::Loading { .. }, UiEvent::Result { .. }]));
    assert_eq!(searches.lock().unwrap().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn retry_prices_the_search_of_its_own_origin() {
    let d = FakeDesktop::with(Some(game()), None, Some(ITEM_TEXT));
    let pricer = FakePricer::new(Duration::ZERO, PriceMode::RateLimited);
    let searches = pricer.searches.clone();
    let (mut core, rx) = setup_with(Some(&d), pricer);
    command(&mut core, check()).await;
    core.pump().await;
    core.handle_request(UiRequest::CheckText { text: ITEM_TEXT_2.into(), origin: Origin::Window }).await;
    core.pump().await;
    drain(&rx);
    searches.lock().unwrap().clear();

    core.handle_request(UiRequest::Retry { origin: Origin::Overlay }).await;
    core.pump().await;
    core.handle_request(UiRequest::Retry { origin: Origin::Window }).await;
    core.pump().await;
    assert!(matches!(
        drain(&rx).as_slice(),
        [UiEvent::Error { origin: Origin::Overlay, .. }, UiEvent::Error { origin: Origin::Window, .. }]
    ));
    assert_eq!(
        *searches.lock().unwrap(),
        ["Hate Loop Ruby Ring in Test", "Victory Beads Jade Amulet in Test"]
    );
}
