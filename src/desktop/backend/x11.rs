//! X11 bridge: talks to the game through the X server it runs on. That is Xwayland on Wayland
//! desktops (Proton games are X11 clients unless `PROTON_ENABLE_WAYLAND=1`), or the X server of
//! an Xorg session.
//!
//! - Focus: `_NET_ACTIVE_WINDOW` on the root window, then `WM_CLASS` and `_NET_WM_NAME` of that
//!   window, kept current through `PropertyNotify`.
//! - Pointer: `QueryPointer` plus the RandR monitors.
//! - Keys: XTEST, so the game sees an ordinary key press.
//! - Clipboard: the `CLIPBOARD` selection; XFixes reports every change of owner.
//! - Hotkeys and modal keys: `XGrabKey` on the root window, held only while the game has focus
//!   (or a card is shown), so the same keys keep working in every other window.
//!
//! x11rb is blocking: calls that wait for a reply run on tokio's blocking pool, and one thread
//! reads the events.

use super::{
    BackendError, BackendResult, BoxFuture, Capabilities, ClipContent, Clipboard, Focus, HotkeySource, Keys,
    Modal, Mode, OverlayKind, Pointer, WindowInfo, WindowRef,
};
use crate::config::Config;
use crate::desktop::clip;
use crate::desktop::hypr::{self, CursorPos, Monitor};
use crate::keycombo::{KeyCombo, Mods};
use crate::protocol::{Anchor, Command};
use std::fmt;
use std::sync::mpsc as std_mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;
use tokio::sync::{mpsc, watch};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::randr::ConnectionExt as _;
use x11rb::protocol::xfixes::{ConnectionExt as _, SelectionEventMask};
use x11rb::protocol::xkb::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    Atom, AtomEnum, ChangeWindowAttributesAux, ConnectionExt as _, CreateWindowAux, EventMask, GrabMode,
    KEY_PRESS_EVENT, KEY_RELEASE_EVENT, Mapping, ModMask, PropMode, SELECTION_NOTIFY_EVENT,
    SelectionNotifyEvent, SelectionRequestEvent, Window, WindowClass,
};
use x11rb::protocol::xtest::ConnectionExt as _;
use x11rb::protocol::{ErrorKind as XErrorKind, Event};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;
use x11rb::x11_utils::X11Error;
use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME, NONE};

/// What an Xorg session offers: grabs for every key, XTEST without a prompt, and the card as
/// an override-redirect popup at the cursor. The details view takes the keyboard itself
/// (`ui::x11_popup::take_focus`). A click outside the card does not close it.
pub const XORG_CAPABILITIES: Capabilities = Capabilities {
    modal_keys: true,
    click_outside: false,
    cursor: true,
    overlay: OverlayKind::X11Popup,
    copy_needs_consent: false,
    can_forward: true,
};

/// How long the clipboard owner gets to answer a read.
const READ_TIMEOUT: Duration = Duration::from_millis(500);

/// Keysyms pressed for each modifier of a synthetic key press.
const MOD_KEYSYMS: [(Mods, u32); 4] = [
    (Mods::CTRL, 0xffe3),  // Control_L
    (Mods::SHIFT, 0xffe1), // Shift_L
    (Mods::ALT, 0xffe9),   // Alt_L
    (Mods::SUPER, 0xffeb), // Super_L
];

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        CLIPBOARD,
        TARGETS,
        INCR,
        UTF8_STRING,
        TEXT_PLAIN_UTF8: b"text/plain;charset=utf-8",
        NET_ACTIVE_WINDOW: b"_NET_ACTIVE_WINDOW",
        NET_WM_NAME: b"_NET_WM_NAME",
        TRANSFER: b"_POE2_PRICER_SELECTION",
    }
}

fn failed(e: impl fmt::Display) -> BackendError {
    BackendError::Failed(format!("X11: {e}"))
}

/// The keyboard mapping: keysyms per keycode, from `GetKeyboardMapping`.
#[derive(Debug, Clone, Default)]
struct Keymap {
    min_keycode: u8,
    per_keycode: u8,
    keysyms: Vec<u32>,
}

impl Keymap {
    fn fetch(conn: &RustConnection) -> BackendResult<Keymap> {
        let setup = conn.setup();
        let (min, max) = (setup.min_keycode, setup.max_keycode);
        let reply = conn.get_keyboard_mapping(min, max - min + 1).map_err(failed)?.reply().map_err(failed)?;
        Ok(Keymap { min_keycode: min, per_keycode: reply.keysyms_per_keycode, keysyms: reply.keysyms })
    }

    /// The keycode that produces `keysym`: preferably one whose first layout group has it (the
    /// first two keysyms of a row), else any.
    fn keycode(&self, keysym: u32) -> Option<u8> {
        let per = usize::from(self.per_keycode);
        if per == 0 {
            return None;
        }
        let rows = || self.keysyms.chunks(per);
        let i = rows()
            .position(|syms| syms.iter().take(2).any(|&s| s == keysym))
            .or_else(|| rows().position(|syms| syms.contains(&keysym)))?;
        u8::try_from(usize::from(self.min_keycode) + i).ok()
    }
}

/// The configured hotkeys; None when a value can't be parsed.
#[derive(Debug, Clone, Default, PartialEq)]
struct Hotkeys {
    check: Option<KeyCombo>,
    details: Option<KeyCombo>,
}

impl Hotkeys {
    fn from_config(cfg: &Config) -> Hotkeys {
        let parse = |name: &str, value: &str| match value.parse::<KeyCombo>() {
            Ok(combo) => Some(combo),
            Err(e) => {
                tracing::warn!("{name} {value:?} can't be used as an X11 hotkey: {e}");
                None
            }
        };
        Hotkeys {
            check: parse("hotkey_check", &cfg.hotkey_check),
            details: parse("hotkey_details", &cfg.hotkey_details),
        }
    }
}

/// The keys to grab and what each one sends. The hotkeys only while the game has focus or a
/// card is shown; Esc and Enter only while the compact card is shown (in the details view
/// they belong to the card's editor).
fn wanted_keys(mode: Mode, game_focused: bool, hotkeys: &Hotkeys) -> Vec<(KeyCombo, Command)> {
    let mut keys = Vec::new();
    if game_focused || mode != Mode::Off {
        if let Some(combo) = &hotkeys.check {
            keys.push((combo.clone(), Command::Check { forward: None }));
        }
        if let Some(combo) = &hotkeys.details {
            keys.push((combo.clone(), Command::Details { forward: None }));
        }
    }
    if mode == Mode::Card {
        let key = |name: &str| KeyCombo { mods: Mods::empty(), key: name.into() };
        keys.push((key("Escape"), Command::Close));
        keys.push((key("Return"), Command::Details { forward: None }));
    }
    keys
}

/// The lock modifiers (Caps Lock, Num Lock) a grab for `mods` must ignore.
fn ignored_locks(mods: u16) -> u16 {
    (Mods::CAPS | Mods::MOD2).bits() & !mods
}

/// `mods` with every combination of the ignored locks: X11 grabs match the modifier state
/// exactly, so one grab per lock state.
fn lock_variants(mods: u16) -> Vec<u16> {
    let locks = ignored_locks(mods);
    let mut out: Vec<u16> =
        [0, Mods::CAPS.bits(), Mods::MOD2.bits(), locks].into_iter().map(|l| mods | (l & locks)).collect();
    out.sort_unstable();
    out.dedup();
    out
}

/// Does the modifier state of a key event match a grab for `mods`?
fn mods_match(mods: u16, state: u16) -> bool {
    state & 0xff & !ignored_locks(mods) == mods
}

/// The class part of a `WM_CLASS` value ("instance\0class\0"), or the instance when the
/// class is missing.
fn wm_class(value: &[u8]) -> String {
    let mut parts = value.split(|b| *b == 0).filter(|p| !p.is_empty());
    let instance = parts.next().unwrap_or_default();
    String::from_utf8_lossy(parts.next().unwrap_or(instance)).into_owned()
}

fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| char::from(b)).collect()
}

/// Window title: `_NET_WM_NAME` (UTF-8), else `WM_NAME`, which is Latin-1 when its type is
/// `STRING`.
fn window_title(net_wm_name: &[u8], wm_name: &[u8], wm_name_is_latin1: bool) -> String {
    if !net_wm_name.is_empty() {
        String::from_utf8_lossy(net_wm_name).into_owned()
    } else if wm_name_is_latin1 {
        latin1(wm_name)
    } else {
        String::from_utf8_lossy(wm_name).into_owned()
    }
}

/// A grabbed key and what it sends.
#[derive(Debug, Clone)]
struct Grab {
    keycode: u8,
    mods: u16,
    cmd: Command,
}

impl Grab {
    fn same_key(&self, other: &Grab) -> bool {
        self.keycode == other.keycode && self.mods == other.mods
    }
}

/// Without detectable auto-repeat a held key repeats as a release and a press with the same
/// time; a press this close (ms) after the release of the same key is taken as one of those.
const REPEAT_GAP: u32 = 5;

/// Grabbed keys that are down. Their commands go out on release.
#[derive(Debug, Default)]
struct Presses {
    /// The server sends no release while a key repeats (XKB detectable auto-repeat).
    detectable_repeat: bool,
    /// Keycode and command; None for an auto-repeat press, which sends nothing.
    down: Vec<(u8, Option<Command>)>,
    /// Keycode and time of the last release.
    last_release: Option<(u8, u32)>,
}

impl Presses {
    /// `cmd` is what the grab for this key sends.
    fn press(&mut self, keycode: u8, time: u32, cmd: Command) {
        if self.down.iter().any(|(k, _)| *k == keycode) {
            return; // auto-repeat without releases
        }
        let repeat = !self.detectable_repeat
            && self.last_release.is_some_and(|(k, t)| k == keycode && time.wrapping_sub(t) <= REPEAT_GAP);
        self.down.push((keycode, (!repeat).then_some(cmd)));
    }

    /// The command to send for this release, if any.
    fn release(&mut self, keycode: u8, time: u32) -> Option<Command> {
        let i = self.down.iter().position(|(k, _)| *k == keycode)?;
        self.last_release = Some((keycode, time));
        self.down.remove(i).1
    }
}

/// A change of the `CLIPBOARD` owner.
#[derive(Debug, Clone, Copy, Default)]
struct OwnerChange {
    serial: u64,
    owner: Window,
}

struct State {
    /// For the game window match and the hotkeys.
    cfg: Config,
    hotkeys: Hotkeys,
    /// Set by [`HotkeySource::start`]; no keys are grabbed before.
    tx: Option<mpsc::UnboundedSender<Command>>,
    mode: Mode,
    active: Option<Window>,
    game_focused: bool,
    keymap: Keymap,
    grabs: Vec<Grab>,
    presses: Presses,
    /// The text we own the `CLIPBOARD` selection with.
    owned: Option<Arc<[u8]>>,
    /// A read waiting for its `SelectionNotify`: the target asked for, and where the answer
    /// (the property, or NONE when refused) goes.
    pending: Option<(Atom, std_mpsc::Sender<Atom>)>,
}

struct Inner {
    conn: RustConnection,
    atoms: Atoms,
    root: Window,
    /// An invisible window of ours: it owns the selection we write and receives the ones we
    /// read.
    window: Window,
    xwayland: bool,
    randr: bool,
    state: Mutex<State>,
    /// One selection read at a time (they share the transfer property).
    read_lock: Mutex<()>,
    changes: watch::Sender<OwnerChange>,
}

/// Connection to the X server, implementing the backend traits. Cheap to clone.
#[derive(Clone)]
pub struct X11Bridge {
    inner: Arc<Inner>,
}

impl X11Bridge {
    /// Connect to the X server in `DISPLAY` and start reading its events. Needs the XFixes
    /// and XTEST extensions; RandR is optional (without it the card is not placed at the
    /// cursor).
    pub fn connect(cfg: &Config) -> BackendResult<X11Bridge> {
        X11Bridge::open(cfg, None)
    }

    fn open(cfg: &Config, display: Option<&str>) -> BackendResult<X11Bridge> {
        let (conn, screen) = x11rb::connect(display)
            .map_err(|e| BackendError::Failed(format!("Cannot connect to the X server: {e}")))?;
        let root = conn.setup().roots[screen].root;
        let atoms = Atoms::new(&conn).map_err(failed)?.reply().map_err(failed)?;
        let require = |name: &'static str| -> BackendResult<()> {
            match conn.extension_information(name).map_err(failed)? {
                Some(_) => Ok(()),
                None => Err(BackendError::Failed(format!("The X server has no {name} extension"))),
            }
        };
        require("XFIXES")?;
        require("XTEST")?;
        conn.xfixes_query_version(5, 0).map_err(failed)?.reply().map_err(failed)?;
        let randr = match conn.randr_query_version(1, 5).map(|c| c.reply()) {
            Ok(Ok(v)) => (v.major_version, v.minor_version) >= (1, 5),
            _ => false,
        };
        let xwayland = conn.extension_information("XWAYLAND").map_err(failed)?.is_some();

        let window = conn.generate_id().map_err(failed)?;
        conn.create_window(
            COPY_DEPTH_FROM_PARENT,
            window,
            root,
            -1,
            -1,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(failed)?
        .check()
        .map_err(failed)?;
        conn.change_window_attributes(
            root,
            &ChangeWindowAttributesAux::new().event_mask(EventMask::PROPERTY_CHANGE),
        )
        .map_err(failed)?
        .check()
        .map_err(failed)?;
        let selection_events = SelectionEventMask::SET_SELECTION_OWNER
            | SelectionEventMask::SELECTION_WINDOW_DESTROY
            | SelectionEventMask::SELECTION_CLIENT_CLOSE;
        conn.xfixes_select_selection_input(window, atoms.CLIPBOARD, selection_events)
            .map_err(failed)?
            .check()
            .map_err(failed)?;
        // Without this a held key repeats as release + press pairs, and each release would
        // start a check.
        let repeat = xkb::PerClientFlag::DETECTABLE_AUTO_REPEAT;
        let detectable =
            conn.xkb_use_extension(1, 0).ok().and_then(|c| c.reply().ok()).is_some_and(|r| r.supported)
                && conn
                    .xkb_per_client_flags(
                        xkb::ID::USE_CORE_KBD.into(),
                        repeat,
                        repeat,
                        0u32.into(),
                        0u32.into(),
                        0u32.into(),
                    )
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .is_some_and(|r| r.value.contains(repeat));
        if !detectable {
            tracing::warn!("XKB detectable auto-repeat is not available; holding a hotkey repeats it");
        }
        let keymap = Keymap::fetch(&conn)?;

        let bridge = X11Bridge {
            inner: Arc::new(Inner {
                conn,
                atoms,
                root,
                window,
                xwayland,
                randr,
                state: Mutex::new(State {
                    cfg: cfg.clone(),
                    hotkeys: Hotkeys::from_config(cfg),
                    tx: None,
                    mode: Mode::Off,
                    active: None,
                    game_focused: false,
                    keymap,
                    grabs: Vec::new(),
                    presses: Presses { detectable_repeat: detectable, ..Presses::default() },
                    owned: None,
                    pending: None,
                }),
                read_lock: Mutex::new(()),
                changes: watch::Sender::new(OwnerChange::default()),
            }),
        };
        bridge.inner.refresh_focus()?;
        let inner = bridge.inner.clone();
        std::thread::Builder::new()
            .name("x11-events".into())
            .spawn(move || inner.run_events())
            .map_err(|e| BackendError::Failed(format!("Cannot start the X11 event thread: {e}")))?;
        Ok(bridge)
    }

    /// Take up a changed config: the hotkeys and how the game window is recognised.
    pub fn reconfigure(&self, cfg: &Config) -> BoxFuture<'static, BackendResult<()>> {
        let cfg = cfg.clone();
        self.blocking(move |inner| inner.reconfigure(&cfg))
    }

    /// The X server is Xwayland (a Wayland desktop), not an Xorg session.
    pub fn is_xwayland(&self) -> bool {
        self.inner.xwayland
    }

    /// Run `f` on tokio's blocking pool.
    fn blocking<T, F>(&self, f: F) -> BoxFuture<'static, BackendResult<T>>
    where
        T: Send + 'static,
        F: FnOnce(&Inner) -> BackendResult<T> + Send + 'static,
    {
        let inner = self.inner.clone();
        Box::pin(async move { tokio::task::spawn_blocking(move || f(&inner)).await.map_err(failed)? })
    }
}

impl Inner {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn active_window(&self) -> BackendResult<Option<Window>> {
        let reply = self
            .conn
            .get_property(false, self.root, self.atoms.NET_ACTIVE_WINDOW, AtomEnum::WINDOW, 0, 1)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        Ok(reply.value32().and_then(|mut v| v.next()).filter(|&w| w != NONE))
    }

    fn window_info(&self, window: Window) -> BackendResult<WindowInfo> {
        let get =
            |property: Atom, type_: Atom| self.conn.get_property(false, window, property, type_, 0, 1024);
        let class = get(AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into()).map_err(failed)?;
        let net_name = get(self.atoms.NET_WM_NAME, self.atoms.UTF8_STRING).map_err(failed)?;
        let name = get(AtomEnum::WM_NAME.into(), AtomEnum::ANY.into()).map_err(failed)?;
        let class = class.reply().map_err(failed)?;
        let net_name = net_name.reply().map_err(failed)?;
        let name = name.reply().map_err(failed)?;
        let latin1 = name.type_ == u32::from(AtomEnum::STRING);
        Ok(WindowInfo {
            id: WindowRef::X11(window),
            class: wm_class(&class.value),
            title: window_title(&net_name.value, &name.value, latin1),
            xwayland: self.xwayland,
        })
    }

    fn focused(&self) -> BackendResult<Option<WindowInfo>> {
        match self.active_window()? {
            Some(w) => self.window_info(w).map(Some),
            None => Ok(None),
        }
    }

    /// Re-read the active window; follow its property changes and update the grabs when the
    /// game gains or loses focus.
    fn refresh_focus(&self) -> BackendResult<()> {
        let active = self.active_window()?;
        // A window that is already gone is not the game.
        let info = active.and_then(|w| self.window_info(w).ok());
        let mut st = self.state();
        let game = info.is_some_and(|info| info.is_game(&st.cfg));
        if st.active != active {
            let select = |w: Window, mask: EventMask| {
                self.conn.change_window_attributes(w, &ChangeWindowAttributesAux::new().event_mask(mask))
            };
            if let Some(old) = st.active {
                select(old, EventMask::NO_EVENT).map_err(failed)?;
            }
            if let Some(new) = active {
                select(new, EventMask::PROPERTY_CHANGE).map_err(failed)?;
            }
            st.active = active;
        }
        if st.game_focused != game {
            tracing::debug!(game, "X11 focus changed");
            st.game_focused = game;
            self.sync_grabs(&mut st);
        }
        self.conn.flush().map_err(failed)
    }

    /// Grab the keys [`wanted_keys`] asks for and release the others. Nothing is grabbed once
    /// the receiver of the hotkey commands is gone (the daemon switched to the copy trigger).
    fn sync_grabs(&self, st: &mut State) {
        if st.tx.as_ref().is_some_and(|tx| tx.is_closed()) {
            st.tx = None;
        }
        let wanted =
            if st.tx.is_some() { wanted_keys(st.mode, st.game_focused, &st.hotkeys) } else { Vec::new() };
        let mut grabs = Vec::new();
        for (combo, cmd) in wanted {
            match combo.x11_keysym().and_then(|sym| st.keymap.keycode(sym)) {
                Some(keycode) => grabs.push(Grab { keycode, mods: combo.x11_mask(), cmd }),
                None => tracing::warn!("{combo} has no key on this keyboard"),
            }
        }
        let mut sent = Ok(());
        for old in st.grabs.iter().filter(|old| !grabs.iter().any(|g| g.same_key(old))) {
            for mods in lock_variants(old.mods) {
                sent = sent.and(self.conn.ungrab_key(old.keycode, self.root, ModMask::from(mods)).map(drop));
            }
        }
        for new in grabs.iter().filter(|new| !st.grabs.iter().any(|g| g.same_key(new))) {
            for mods in lock_variants(new.mods) {
                let grab = self.conn.grab_key(
                    false,
                    self.root,
                    ModMask::from(mods),
                    new.keycode,
                    GrabMode::ASYNC,
                    GrabMode::ASYNC,
                );
                sent = sent.and(grab.map(drop));
            }
        }
        if let Err(e) = sent.and(self.conn.flush()) {
            tracing::warn!("updating X11 key grabs failed: {e}");
        }
        st.presses.down.retain(|(k, _)| grabs.iter().any(|g| g.keycode == *k));
        st.grabs = grabs;
    }

    fn reconfigure(&self, cfg: &Config) -> BackendResult<()> {
        {
            let mut st = self.state();
            st.cfg = cfg.clone();
            st.hotkeys = Hotkeys::from_config(cfg);
            self.sync_grabs(&mut st);
        }
        // The game may be matched differently now.
        self.refresh_focus()
    }

    fn set_mode(&self, mode: Mode) {
        let mut st = self.state();
        st.mode = mode;
        self.sync_grabs(&mut st);
    }

    fn start_hotkeys(&self, tx: mpsc::UnboundedSender<Command>) {
        let mut st = self.state();
        st.tx = Some(tx);
        self.sync_grabs(&mut st);
    }

    fn run_events(&self) {
        loop {
            match self.conn.wait_for_event() {
                Ok(event) => self.handle_event(event),
                Err(e) => {
                    tracing::warn!("X11 connection lost: {e}");
                    return;
                }
            }
        }
    }

    fn handle_event(&self, event: Event) {
        let a = &self.atoms;
        match event {
            Event::PropertyNotify(e) => {
                let ours = if e.window == self.root {
                    e.atom == a.NET_ACTIVE_WINDOW
                } else {
                    Some(e.window) == self.state().active
                        && [AtomEnum::WM_CLASS.into(), AtomEnum::WM_NAME.into(), a.NET_WM_NAME]
                            .contains(&e.atom)
                };
                if ours && let Err(e) = self.refresh_focus() {
                    tracing::debug!("reading the active window failed: {e}");
                }
            }
            Event::KeyPress(e) => self.key_pressed(e.detail, e.state.into(), e.time),
            Event::KeyRelease(e) => self.key_released(e.detail, e.time),
            Event::MappingNotify(e) if e.request != Mapping::POINTER => match Keymap::fetch(&self.conn) {
                Ok(keymap) => {
                    let mut st = self.state();
                    st.keymap = keymap;
                    // Keycodes may have moved: grab everything anew.
                    let old = std::mem::take(&mut st.grabs);
                    for g in &old {
                        for mods in lock_variants(g.mods) {
                            let _ = self.conn.ungrab_key(g.keycode, self.root, ModMask::from(mods));
                        }
                    }
                    self.sync_grabs(&mut st);
                }
                Err(e) => tracing::warn!("reading the new keyboard mapping failed: {e}"),
            },
            Event::XfixesSelectionNotify(e) if e.selection == a.CLIPBOARD => {
                self.changes.send_modify(|c| {
                    c.serial += 1;
                    c.owner = e.owner;
                });
            }
            Event::SelectionNotify(e) if e.requestor == self.window => {
                let mut st = self.state();
                if st.pending.as_ref().is_some_and(|(target, _)| *target == e.target)
                    && let Some((_, tx)) = st.pending.take()
                {
                    let _ = tx.send(e.property);
                }
            }
            Event::SelectionRequest(e) => self.serve(e),
            Event::SelectionClear(e) if e.selection == a.CLIPBOARD => self.state().owned = None,
            Event::Error(e) => log_x_error(&e),
            _ => {}
        }
    }

    fn key_pressed(&self, keycode: u8, state: u16, time: u32) {
        let mut st = self.state();
        if let Some(g) = st.grabs.iter().find(|g| g.keycode == keycode && mods_match(g.mods, state)) {
            let cmd = g.cmd.clone();
            st.presses.press(keycode, time, cmd);
        }
    }

    /// Commands go out when the key is released: until then the X server keeps the keyboard
    /// grabbed for us, and the copy keystroke sent through XTEST would come back to us instead
    /// of reaching the game.
    fn key_released(&self, keycode: u8, time: u32) {
        let mut st = self.state();
        if let Some(cmd) = st.presses.release(keycode, time) {
            tracing::debug!(?cmd, "X11 hotkey");
            if st.tx.as_ref().is_some_and(|tx| tx.send(cmd).is_err()) {
                self.sync_grabs(&mut st);
            }
        }
    }

    /// Press `combo` once through XTEST. It goes to the window with keyboard focus; when
    /// `target` is an X11 window, only while that window is still the active one.
    fn send_keys(&self, combo: &KeyCombo, target: &WindowRef) -> BackendResult<()> {
        if let WindowRef::X11(id) = target
            && self.active_window()? != Some(*id)
        {
            return Err(BackendError::Failed("The game window no longer has focus".into()));
        }
        let pressable = MOD_KEYSYMS.iter().fold(Mods::empty(), |m, (flag, _)| m | *flag);
        if !pressable.contains(combo.mods) {
            return Err(BackendError::Failed(format!("Cannot press {combo} through XTEST")));
        }
        let (mods, key) = {
            let st = self.state();
            let code = |sym: u32| {
                st.keymap
                    .keycode(sym)
                    .ok_or_else(|| BackendError::Failed(format!("{combo} has no key on this keyboard")))
            };
            let mods = MOD_KEYSYMS
                .iter()
                .filter(|(flag, _)| combo.mods.contains(*flag))
                .map(|(_, sym)| code(*sym))
                .collect::<BackendResult<Vec<u8>>>()?;
            let sym = combo
                .x11_keysym()
                .ok_or_else(|| BackendError::Failed(format!("Unknown key {}", combo.key)))?;
            let key = code(sym)?;
            (mods, key)
        };
        let fake = |kind: u8, keycode: u8| {
            self.conn
                .xtest_fake_input(kind, keycode, CURRENT_TIME, self.root, 0, 0, 0)
                .map_err(failed)?
                .check()
                .map_err(failed)
        };
        for &m in &mods {
            fake(KEY_PRESS_EVENT, m)?;
        }
        fake(KEY_PRESS_EVENT, key)?;
        fake(KEY_RELEASE_EVENT, key)?;
        for &m in mods.iter().rev() {
            fake(KEY_RELEASE_EVENT, m)?;
        }
        Ok(())
    }

    /// The cursor in X pixels. GTK's logical pixels differ when it scales its UI
    /// (`GDK_SCALE`); on Xorg the card converts with `ui::x11_popup::logical_anchor`.
    fn anchor(&self) -> BackendResult<Option<Anchor>> {
        if !self.randr {
            return Ok(None);
        }
        let pointer = self.conn.query_pointer(self.root).map_err(failed)?.reply().map_err(failed)?;
        if !pointer.same_screen {
            return Ok(None);
        }
        let reply = self.conn.randr_get_monitors(self.root, true).map_err(failed)?.reply().map_err(failed)?;
        let mut monitors = Vec::with_capacity(reply.monitors.len());
        for m in reply.monitors {
            let name = self.conn.get_atom_name(m.name).map_err(failed)?.reply().map_err(failed)?;
            monitors.push(Monitor {
                name: String::from_utf8_lossy(&name.name).into_owned(),
                x: m.x.into(),
                y: m.y.into(),
                width: m.width.into(),
                height: m.height.into(),
                scale: 1.0,
                transform: 0,
                focused: m.primary,
            });
        }
        let cursor = CursorPos { x: pointer.root_x.into(), y: pointer.root_y.into() };
        Ok(hypr::anchor_for(cursor, &monitors))
    }

    fn selection_owner(&self) -> BackendResult<Window> {
        let reply =
            self.conn.get_selection_owner(self.atoms.CLIPBOARD).map_err(failed)?.reply().map_err(failed)?;
        Ok(reply.owner)
    }

    fn read_text(&self) -> BackendResult<Option<String>> {
        let _one_at_a_time = self.read_lock.lock().unwrap_or_else(|e| e.into_inner());
        let owner = self.selection_owner()?;
        if owner == NONE {
            return Ok(None);
        }
        if owner == self.window {
            return Ok(self.state().owned.as_deref().map(|b| String::from_utf8_lossy(b).into_owned()));
        }
        if let Some(bytes) = self.convert(self.atoms.UTF8_STRING)? {
            return Ok(Some(String::from_utf8_lossy(&bytes).into_owned()));
        }
        Ok(self.convert(AtomEnum::STRING.into())?.map(|bytes| latin1(&bytes)))
    }

    /// Ask the selection owner for the clipboard as `target`; None when it refuses.
    fn convert(&self, target: Atom) -> BackendResult<Option<Vec<u8>>> {
        let (tx, rx) = std_mpsc::channel();
        self.state().pending = Some((target, tx));
        let a = &self.atoms;
        self.conn
            .convert_selection(self.window, a.CLIPBOARD, target, a.TRANSFER, CURRENT_TIME)
            .map_err(failed)?;
        self.conn.flush().map_err(failed)?;
        let Ok(property) = rx.recv_timeout(READ_TIMEOUT) else {
            self.state().pending = None;
            return Err(BackendError::Failed("The program that owns the clipboard did not answer".into()));
        };
        if property == NONE {
            return Ok(None);
        }
        let reply = self
            .conn
            .get_property(true, self.window, property, AtomEnum::ANY, 0, u32::MAX / 4)
            .map_err(failed)?
            .reply()
            .map_err(failed)?;
        if reply.type_ == a.INCR {
            return Err(BackendError::Failed("The clipboard text is too large".into()));
        }
        Ok(Some(reply.value))
    }

    fn content(&self) -> BackendResult<ClipContent> {
        if self.selection_owner()? == NONE {
            return Ok(ClipContent::Empty);
        }
        // An owner that has no text to give holds something else.
        Ok(self.read_text()?.map_or(ClipContent::Other, ClipContent::Text))
    }

    fn write_text(&self, text: String) -> BackendResult<()> {
        self.state().owned = Some(text.into_bytes().into());
        self.conn.set_selection_owner(self.window, self.atoms.CLIPBOARD, CURRENT_TIME).map_err(failed)?;
        if self.selection_owner()? != self.window {
            self.state().owned = None;
            return Err(BackendError::Failed("Could not take over the clipboard".into()));
        }
        Ok(())
    }

    fn clear(&self) -> BackendResult<()> {
        self.state().owned = None;
        self.conn
            .set_selection_owner(NONE, self.atoms.CLIPBOARD, CURRENT_TIME)
            .map_err(failed)?
            .check()
            .map_err(failed)
    }

    /// Answer another client's request for the text we own.
    fn serve(&self, e: SelectionRequestEvent) {
        // Obsolete clients leave the property unset and expect the target name.
        let property = if e.property == NONE { e.target } else { e.property };
        let owned = self.state().owned.clone();
        let answered = match owned {
            Some(text) if e.selection == self.atoms.CLIPBOARD => {
                self.answer(e.requestor, property, e.target, &text)
            }
            _ => false,
        };
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: e.time,
            requestor: e.requestor,
            selection: e.selection,
            target: e.target,
            property: if answered { property } else { NONE },
        };
        let sent = self.conn.send_event(false, e.requestor, EventMask::NO_EVENT, notify).map(drop);
        if let Err(e) = sent.and(self.conn.flush()) {
            tracing::debug!("answering a clipboard request failed: {e}");
        }
    }

    fn answer(&self, requestor: Window, property: Atom, target: Atom, text: &[u8]) -> bool {
        let a = &self.atoms;
        let sent = if target == a.TARGETS {
            let targets = [a.TARGETS, a.UTF8_STRING, a.TEXT_PLAIN_UTF8];
            self.conn.change_property32(PropMode::REPLACE, requestor, property, AtomEnum::ATOM, &targets)
        } else if target == a.UTF8_STRING || target == a.TEXT_PLAIN_UTF8 {
            // Larger texts would need the INCR protocol; item texts are a few KiB.
            if text.len() + 32 > self.conn.maximum_request_bytes() {
                return false;
            }
            self.conn.change_property8(PropMode::REPLACE, requestor, property, target, text)
        } else {
            return false;
        };
        sent.is_ok()
    }
}

fn log_x_error(e: &X11Error) {
    if e.error_kind == XErrorKind::Access && e.request_name == Some("GrabKey") {
        tracing::warn!("a hotkey is already taken by another program; pick another in config.toml");
    } else {
        // Mostly windows that closed between an event and our request.
        tracing::debug!(?e, "X11 error");
    }
}

impl Focus for X11Bridge {
    fn focused(&self) -> BoxFuture<'_, BackendResult<Option<WindowInfo>>> {
        self.blocking(Inner::focused)
    }
}

impl Pointer for X11Bridge {
    fn anchor(&self) -> BoxFuture<'_, Option<Anchor>> {
        let anchor = self.blocking(Inner::anchor);
        Box::pin(async move {
            anchor.await.unwrap_or_else(|e| {
                tracing::warn!("reading the X11 pointer failed: {e}");
                None
            })
        })
    }
}

impl Keys for X11Bridge {
    fn send<'a>(&'a self, combo: &'a KeyCombo, target: &'a WindowRef) -> BoxFuture<'a, BackendResult<()>> {
        let (combo, target) = (combo.clone(), target.clone());
        self.blocking(move |inner| inner.send_keys(&combo, &target))
    }
}

impl Clipboard for X11Bridge {
    fn read(&self) -> BoxFuture<'_, BackendResult<Option<String>>> {
        self.blocking(Inner::read_text)
    }

    fn write(&self, text: String) -> BoxFuture<'_, BackendResult<()>> {
        self.blocking(move |inner| inner.write_text(text))
    }

    fn clear(&self) -> BoxFuture<'_, BackendResult<()>> {
        self.blocking(Inner::clear)
    }

    fn content(&self) -> BoxFuture<'_, BackendResult<ClipContent>> {
        self.blocking(Inner::content)
    }

    /// Reads the clipboard now and after every change of owner, until `header` text shows up
    /// or [`clip::ITEM_TIMEOUT`] passes. Errors only when every read failed.
    fn wait_for_item<'a>(&'a self, header: &'a str) -> BoxFuture<'a, BackendResult<Option<String>>> {
        Box::pin(async move {
            let mut changes = self.inner.changes.subscribe();
            changes.borrow_and_update();
            let deadline = tokio::time::Instant::now() + clip::ITEM_TIMEOUT;
            let mut last_err = None;
            let mut any_ok = false;
            loop {
                match self.read().await {
                    Ok(Some(text)) => {
                        any_ok = true;
                        if let Some(item) = clip::match_item_header(&text, header) {
                            return Ok(Some(item.to_string()));
                        }
                    }
                    Ok(None) => any_ok = true,
                    Err(e) => {
                        tracing::debug!("clipboard read failed while waiting: {e}");
                        last_err = Some(e);
                    }
                }
                if !matches!(tokio::time::timeout_at(deadline, changes.changed()).await, Ok(Ok(()))) {
                    break;
                }
            }
            match last_err {
                Some(e) if !any_ok => Err(e),
                _ => Ok(None),
            }
        })
    }

    /// Text of every new clipboard owner other than us.
    fn watch(&self) -> Option<mpsc::Receiver<String>> {
        let runtime = tokio::runtime::Handle::try_current().ok()?;
        let (tx, rx) = mpsc::channel(8);
        let bridge = self.clone();
        let mut changes = self.inner.changes.subscribe();
        changes.borrow_and_update();
        runtime.spawn(async move {
            while changes.changed().await.is_ok() {
                let owner = changes.borrow_and_update().owner;
                if owner == NONE || owner == bridge.inner.window {
                    continue;
                }
                match bridge.read().await {
                    Ok(Some(text)) => {
                        if tx.send(text).await.is_err() {
                            break;
                        }
                    }
                    Ok(None) => {}
                    Err(e) => tracing::debug!("reading the new clipboard failed: {e}"),
                }
            }
        });
        Some(rx)
    }
}

impl Modal for X11Bridge {
    fn set(&self, mode: Mode) -> BoxFuture<'_, BackendResult<()>> {
        self.inner.set_mode(mode);
        Box::pin(std::future::ready(Ok(())))
    }
}

impl HotkeySource for X11Bridge {
    fn start(&self, tx: mpsc::UnboundedSender<Command>) -> BackendResult<()> {
        self.inner.start_hotkeys(tx);
        Ok(())
    }
    fn reconfigure(&self, cfg: &Config) -> BoxFuture<'static, BackendResult<()>> {
        X11Bridge::reconfigure(self, cfg)
    }
}

#[cfg(test)]
mod tests;
