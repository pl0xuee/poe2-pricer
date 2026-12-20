use super::*;
use crate::desktop::backend::copy_combo;
use std::io::{BufRead, BufReader};
use std::process::{Child, Command as Process, Stdio};
use x11rb::protocol::xproto::InputFocus;

fn combo(s: &str) -> KeyCombo {
    s.parse().unwrap()
}

#[test]
fn wm_class_prefers_the_class_part() {
    assert_eq!(wm_class(b"steam_app_2694490\0steam_app_2694490\0"), "steam_app_2694490");
    assert_eq!(wm_class(b"navigator\0firefox\0"), "firefox");
    assert_eq!(wm_class(b"only-instance\0"), "only-instance");
    assert_eq!(wm_class(b""), "");
}

#[test]
fn titles_from_either_property() {
    assert_eq!(window_title("Path of Exile 2".as_bytes(), b"ignored", true), "Path of Exile 2");
    // WM_NAME of type STRING is Latin-1: 0xe9 is 'é'.
    assert_eq!(window_title(b"", b"caf\xe9", true), "café");
    assert_eq!(window_title(b"", "café".as_bytes(), false), "café");
}

#[test]
fn focus_matching_uses_the_config() {
    let cfg = Config::default();
    let info = |class: &[u8], title: &str| WindowInfo {
        id: WindowRef::X11(1),
        class: wm_class(class),
        title: window_title(title.as_bytes(), b"", false),
        xwayland: false,
    };
    assert!(info(b"steam_app_2694490\0steam_app_2694490\0", "").is_game(&cfg));
    assert!(info(b"wine\0wine\0", "Path of Exile 2").is_game(&cfg));
    assert!(!info(b"navigator\0firefox\0", "Path of Exile 2 Trade").is_game(&cfg));
}

#[test]
fn keycodes_from_the_mapping() {
    // Two keysyms per keycode, starting at keycode 8.
    let map = Keymap { min_keycode: 8, per_keycode: 2, keysyms: vec![0, 0, 0x64, 0x44, 0xffe3, 0] };
    assert_eq!(map.keycode(0x64), Some(9)); // d
    assert_eq!(map.keycode(0x44), Some(9)); // D, same key
    assert_eq!(map.keycode(0xffe3), Some(10));
    assert_eq!(map.keycode(0x63), None);
    assert_eq!(Keymap::default().keycode(0x64), None);
}

#[test]
fn keycodes_prefer_the_first_layout_group() {
    // Layouts "us,de": keycode 29 is [y, Y, z, Z], keycode 52 is [z, Z, y, Y].
    let (y, upper_y, z, upper_z) = (0x79, 0x59, 0x7a, 0x5a);
    let mut keysyms = vec![0; 4 * (52 - 8 + 1)];
    keysyms[4 * (29 - 8)..4 * (29 - 8) + 4].copy_from_slice(&[y, upper_y, z, upper_z]);
    keysyms[4 * (52 - 8)..].copy_from_slice(&[z, upper_z, y, upper_y]);
    let map = Keymap { min_keycode: 8, per_keycode: 4, keysyms };
    assert_eq!(map.keycode(z), Some(52));
    assert_eq!(map.keycode(y), Some(29));
    // Only in the second group: still found.
    let map = Keymap { min_keycode: 8, per_keycode: 4, keysyms: vec![0x61, 0x41, 0x7f0, 0x7d0] };
    assert_eq!(map.keycode(0x7f0), Some(8));
}

#[test]
fn a_held_hotkey_fires_once() {
    let check = || Command::Check { forward: None };
    // Detectable auto-repeat: more presses, one release.
    let mut p = Presses { detectable_repeat: true, ..Presses::default() };
    p.press(40, 2000, check());
    p.press(40, 2600, check());
    p.press(40, 2640, check());
    assert_eq!(p.release(40, 2700), Some(check()));
    // Two quick taps are two presses.
    p.press(40, 2700, check());
    assert_eq!(p.release(40, 2710), Some(check()));

    // Without it: release + press pairs with the same time.
    let mut p = Presses::default();
    p.press(40, 3000, check());
    assert_eq!(p.release(40, 3600), Some(check()));
    p.press(40, 3600, check());
    assert_eq!(p.release(40, 3640), None);
    p.press(40, 3640, check());
    assert_eq!(p.release(40, 3900), None);
    // A real second press.
    p.press(40, 4200, check());
    assert_eq!(p.release(40, 4300), Some(check()));
    // A key that is not down.
    assert_eq!(p.release(41, 4400), None);
}

#[test]
fn grabs_follow_focus_and_mode() {
    let hotkeys = Hotkeys { check: Some(combo("Ctrl+D")), details: Some(combo("Ctrl+Alt+D")) };
    let keys = |mode, focused| -> Vec<String> {
        wanted_keys(mode, focused, &hotkeys).iter().map(|(k, _)| k.to_string()).collect()
    };
    assert!(keys(Mode::Off, false).is_empty());
    assert_eq!(keys(Mode::Off, true), ["Ctrl+D", "Ctrl+Alt+D"]);
    assert_eq!(keys(Mode::Card, false), ["Ctrl+D", "Ctrl+Alt+D", "Escape", "Return"]);
    assert_eq!(keys(Mode::Details, false), ["Ctrl+D", "Ctrl+Alt+D"]);
    let cmds: Vec<Command> = wanted_keys(Mode::Card, true, &hotkeys).into_iter().map(|(_, c)| c).collect();
    assert_eq!(
        cmds,
        [
            Command::Check { forward: None },
            Command::Details { forward: None },
            Command::Close,
            Command::Details { forward: None },
        ]
    );
    assert!(wanted_keys(Mode::Off, true, &Hotkeys::default()).is_empty());
}

#[test]
fn hotkeys_from_config() {
    let hk = Hotkeys::from_config(&Config::default());
    assert_eq!(hk.check, Some(combo("Ctrl+D")));
    assert_eq!(hk.details, Some(combo("Ctrl+Alt+D")));
    let bad = Config { hotkey_check: "CTRL, ".into(), ..Config::default() };
    assert_eq!(Hotkeys::from_config(&bad).check, None);
}

#[test]
fn lock_states_are_ignored() {
    let (ctrl, caps, num) = (Mods::CTRL.bits(), Mods::CAPS.bits(), Mods::MOD2.bits());
    assert_eq!(lock_variants(ctrl), [ctrl, ctrl | caps, ctrl | num, ctrl | caps | num]);
    assert_eq!(lock_variants(0), [0, caps, num, caps | num]);
    // A combo that uses a lock modifier keeps it.
    assert_eq!(lock_variants(ctrl | caps), [ctrl | caps, ctrl | caps | num]);

    assert!(mods_match(ctrl, ctrl));
    assert!(mods_match(ctrl, ctrl | caps | num));
    // Held mouse buttons (bits above 0xff) don't matter.
    assert!(mods_match(ctrl, ctrl | 0x100));
    assert!(!mods_match(ctrl, ctrl | Mods::ALT.bits()));
    assert!(!mods_match(ctrl, 0));
}

// -------------------------------------------------------------------------------------------
// Against a real X server: `cargo test x11 -- --ignored` with `Xvfb` on PATH.

struct Xvfb {
    child: Child,
    display: String,
}

impl Xvfb {
    fn start() -> Xvfb {
        let mut child = Process::new("Xvfb")
            .args(["-displayfd", "1", "-screen", "0", "1280x800x24", "-nolisten", "tcp"])
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("Xvfb on PATH");
        let mut line = String::new();
        BufReader::new(child.stdout.take().unwrap()).read_line(&mut line).unwrap();
        Xvfb { child, display: format!(":{}", line.trim()) }
    }

    fn bridge(&self) -> X11Bridge {
        X11Bridge::open(&Config::default(), Some(&self.display)).unwrap()
    }

    /// A second client: plays the game and the window manager.
    fn client(&self) -> Client {
        let (conn, screen) = x11rb::connect(Some(&self.display)).unwrap();
        let root = conn.setup().roots[screen].root;
        let keymap = Keymap::fetch(&conn).unwrap();
        Client { conn, root, keymap }
    }
}

impl Drop for Xvfb {
    /// SIGTERM, so Xvfb removes its socket and lock file.
    fn drop(&mut self) {
        let _ = Process::new("kill").arg(self.child.id().to_string()).status();
        let _ = self.child.wait();
    }
}

struct Client {
    conn: RustConnection,
    root: Window,
    keymap: Keymap,
}

impl Client {
    fn atom(&self, name: &str) -> Atom {
        self.conn.intern_atom(false, name.as_bytes()).unwrap().reply().unwrap().atom
    }

    fn window(&self, class: &[u8], title: &str) -> Window {
        let w = self.conn.generate_id().unwrap();
        let aux = CreateWindowAux::new().event_mask(EventMask::KEY_PRESS);
        self.conn
            .create_window(
                COPY_DEPTH_FROM_PARENT,
                w,
                self.root,
                0,
                0,
                100,
                100,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &aux,
            )
            .unwrap()
            .check()
            .unwrap();
        self.conn
            .change_property8(PropMode::REPLACE, w, AtomEnum::WM_CLASS, AtomEnum::STRING, class)
            .unwrap();
        let (name, utf8) = (self.atom("_NET_WM_NAME"), self.atom("UTF8_STRING"));
        self.conn.change_property8(PropMode::REPLACE, w, name, utf8, title.as_bytes()).unwrap();
        self.conn.map_window(w).unwrap().check().unwrap();
        w
    }

    /// Make `w` the active window, as a window manager would.
    fn activate(&self, w: Window) {
        let active = self.atom("_NET_ACTIVE_WINDOW");
        self.conn.change_property32(PropMode::REPLACE, self.root, active, AtomEnum::WINDOW, &[w]).unwrap();
        self.conn.set_input_focus(InputFocus::POINTER_ROOT, w, CURRENT_TIME).unwrap().check().unwrap();
    }

    /// Does `w` get a press of `keycode` soon?
    fn gets_key_press(&self, w: Window, keycode: u8) -> bool {
        let end = std::time::Instant::now() + Duration::from_millis(500);
        while std::time::Instant::now() < end {
            match self.conn.poll_for_event().unwrap() {
                Some(Event::KeyPress(e)) if e.event == w && e.detail == keycode => return true,
                Some(_) => {}
                None => std::thread::sleep(Duration::from_millis(10)),
            }
        }
        false
    }

    /// Tap `combo` through XTEST.
    fn tap(&self, combo: &KeyCombo) {
        let code = |sym| self.keymap.keycode(sym).unwrap();
        let mods: Vec<u8> =
            MOD_KEYSYMS.iter().filter(|(m, _)| combo.mods.contains(*m)).map(|(_, s)| code(*s)).collect();
        let key = code(combo.x11_keysym().unwrap());
        let fake = |kind, k| self.conn.xtest_fake_input(kind, k, CURRENT_TIME, self.root, 0, 0, 0).unwrap();
        for &m in &mods {
            fake(KEY_PRESS_EVENT, m);
        }
        fake(KEY_PRESS_EVENT, key);
        fake(KEY_RELEASE_EVENT, key);
        for &m in mods.iter().rev() {
            fake(KEY_RELEASE_EVENT, m);
        }
        self.conn.flush().unwrap();
    }
}

const GAME_CLASS: &[u8] = b"steam_app_2694490\0steam_app_2694490\0";

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let end = tokio::time::Instant::now() + Duration::from_secs(3);
    while !done() {
        assert!(tokio::time::Instant::now() < end, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

/// Wait until the server has handled the bridge's requests (its key grabs).
fn sync(bridge: &X11Bridge) {
    bridge.inner.conn.get_input_focus().unwrap().reply().unwrap();
}

async fn next(rx: &mut mpsc::UnboundedReceiver<Command>) -> Option<Command> {
    tokio::time::timeout(Duration::from_millis(500), rx.recv()).await.ok().flatten()
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Xvfb"]
async fn focus_and_hotkeys() {
    let x = Xvfb::start();
    let bridge = x.bridge();
    let client = x.client();
    assert!(!bridge.is_xwayland());
    let (tx, mut rx) = mpsc::unbounded_channel();
    bridge.start(tx).unwrap();

    let game = client.window(GAME_CLASS, "Path of Exile 2");
    let term = client.window(b"xterm\0XTerm\0", "~");
    client.activate(game);
    until("game focus", || bridge.inner.state().game_focused).await;
    sync(&bridge);
    let info = bridge.focused().await.unwrap().unwrap();
    assert_eq!(info.id, WindowRef::X11(game));
    assert_eq!((info.class.as_str(), info.title.as_str()), ("steam_app_2694490", "Path of Exile 2"));

    client.tap(&combo("Ctrl+D"));
    assert_eq!(next(&mut rx).await, Some(Command::Check { forward: None }));
    client.tap(&combo("Ctrl+Alt+D"));
    assert_eq!(next(&mut rx).await, Some(Command::Details { forward: None }));
    // Esc is only grabbed while a card is shown.
    client.tap(&combo("Escape"));
    assert_eq!(next(&mut rx).await, None);
    bridge.set(Mode::Card).await.unwrap();
    sync(&bridge);
    client.tap(&combo("Escape"));
    assert_eq!(next(&mut rx).await, Some(Command::Close));
    bridge.set(Mode::Off).await.unwrap();
    sync(&bridge);

    // Outside the game the keys are not taken.
    client.activate(term);
    until("focus to leave the game", || !bridge.inner.state().game_focused).await;
    sync(&bridge);
    client.tap(&combo("Ctrl+D"));
    assert_eq!(next(&mut rx).await, None);
    assert_eq!(bridge.focused().await.unwrap().map(|w| w.class), Some("XTerm".into()));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Xvfb"]
async fn new_hotkeys_replace_the_old_ones() {
    let x = Xvfb::start();
    let bridge = x.bridge();
    let client = x.client();
    let (tx, mut rx) = mpsc::unbounded_channel();
    bridge.start(tx).unwrap();
    let game = client.window(GAME_CLASS, "Path of Exile 2");
    client.activate(game);
    until("game focus", || bridge.inner.state().game_focused).await;

    let cfg = Config { hotkey_check: "F5".into(), ..Config::default() };
    bridge.reconfigure(&cfg).await.unwrap();
    sync(&bridge);
    client.tap(&combo("F5"));
    assert_eq!(next(&mut rx).await, Some(Command::Check { forward: None }));
    // The old hotkey reaches the game again.
    client.tap(&combo("Ctrl+D"));
    assert_eq!(next(&mut rx).await, None);
    assert!(client.gets_key_press(game, client.keymap.keycode(0x64).unwrap()));

    // Another game window match: the same window is no longer the game.
    let cfg = Config { game_window_class: "other".into(), game_window_title: String::new(), ..cfg };
    bridge.reconfigure(&cfg).await.unwrap();
    assert!(!bridge.inner.state().game_focused);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Xvfb"]
async fn hotkeys_are_released_when_nobody_listens() {
    let x = Xvfb::start();
    let bridge = x.bridge();
    let client = x.client();
    let (tx, rx) = mpsc::unbounded_channel();
    bridge.start(tx).unwrap();
    let game = client.window(GAME_CLASS, "Path of Exile 2");
    client.activate(game);
    until("game focus", || bridge.inner.state().game_focused).await;

    // The daemon switched to the copy trigger and dropped the receiver.
    drop(rx);
    bridge.set(Mode::Off).await.unwrap();
    sync(&bridge);
    client.tap(&combo("Ctrl+D"));
    assert!(client.gets_key_press(game, client.keymap.keycode(0x64).unwrap()));
    assert!(bridge.inner.state().grabs.is_empty());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Xvfb"]
async fn copy_keystroke_reaches_the_focused_window() {
    let x = Xvfb::start();
    let bridge = x.bridge();
    let client = x.client();
    let game = client.window(GAME_CLASS, "Path of Exile 2");
    client.activate(game);

    bridge.send(&copy_combo(), &WindowRef::X11(game)).await.unwrap();
    let c = client.keymap.keycode(0x63).unwrap();
    let press = loop {
        if let Event::KeyPress(e) = client.conn.wait_for_event().unwrap()
            && e.detail == c
        {
            break e;
        }
    };
    assert_eq!(press.event, game);
    let want = (Mods::CTRL | Mods::ALT).bits();
    assert_eq!(u16::from(press.state) & want, want);

    let other = client.window(b"xterm\0XTerm\0", "~");
    assert!(bridge.send(&copy_combo(), &WindowRef::X11(other)).await.is_err());
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Xvfb"]
async fn anchor_at_the_pointer() {
    let x = Xvfb::start();
    let bridge = x.bridge();
    let client = x.client();
    client.conn.warp_pointer(NONE, client.root, 0, 0, 0, 0, 300, 200).unwrap().check().unwrap();
    let a = bridge.anchor().await.unwrap();
    assert!(a.monitor.is_some());
    assert_eq!((a.x, a.y, a.monitor_width, a.monitor_height), (300, 200, 1280, 800));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Xvfb"]
async fn clipboard_between_clients() {
    let x = Xvfb::start();
    let (ours, theirs) = (x.bridge(), x.bridge());
    assert_eq!(theirs.content().await.unwrap(), ClipContent::Empty);
    assert_eq!(theirs.read().await.unwrap(), None);

    let item = "Item Class: Rings\nRarity: Rare\nTest Ring\n";
    ours.write(item.into()).await.unwrap();
    assert_eq!(theirs.read().await.unwrap().as_deref(), Some(item));
    assert_eq!(theirs.content().await.unwrap(), ClipContent::Text(item.into()));
    // Our own text comes back without asking the server.
    assert_eq!(ours.read().await.unwrap().as_deref(), Some(item));

    let mut watched = ours.watch().unwrap();
    theirs.write("élan".into()).await.unwrap();
    let got = tokio::time::timeout(Duration::from_secs(2), watched.recv()).await.unwrap();
    assert_eq!(got.as_deref(), Some("élan"));
    // Our own writes are not reported.
    ours.write("ours".into()).await.unwrap();
    assert!(tokio::time::timeout(Duration::from_millis(300), watched.recv()).await.is_err());

    // wait_for_item sees text that arrives while it waits.
    let writer = theirs.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        writer.write(item.into()).await.unwrap();
    });
    assert_eq!(ours.wait_for_item("Item Class:").await.unwrap().as_deref(), Some(item));

    theirs.clear().await.unwrap();
    assert_eq!(ours.content().await.unwrap(), ClipContent::Empty);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Xvfb"]
async fn clipboard_without_text_is_other() {
    let x = Xvfb::start();
    let bridge = x.bridge();
    // An owner that refuses every target, as one holding only an image does for text.
    let client = x.client();
    let owner = client.window(b"viewer\0Viewer\0", "picture");
    let clipboard = client.atom("CLIPBOARD");
    client.conn.set_selection_owner(owner, clipboard, CURRENT_TIME).unwrap().check().unwrap();
    std::thread::spawn(move || {
        while let Ok(event) = client.conn.wait_for_event() {
            if let Event::SelectionRequest(e) = event {
                let refused = SelectionNotifyEvent {
                    response_type: SELECTION_NOTIFY_EVENT,
                    sequence: 0,
                    time: e.time,
                    requestor: e.requestor,
                    selection: e.selection,
                    target: e.target,
                    property: NONE,
                };
                client.conn.send_event(false, e.requestor, EventMask::NO_EVENT, refused).unwrap();
                client.conn.flush().unwrap();
            }
        }
    });
    assert_eq!(bridge.content().await.unwrap(), ClipContent::Other);
    assert_eq!(bridge.read().await.unwrap(), None);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Xvfb"]
async fn our_clipboard_lists_its_targets() {
    let x = Xvfb::start();
    let bridge = x.bridge();
    bridge.write("Item Class: Rings\n".into()).await.unwrap();

    let client = x.client();
    let requestor = client.window(b"reader\0Reader\0", "reader");
    let (clipboard, targets, prop) = (client.atom("CLIPBOARD"), client.atom("TARGETS"), client.atom("OUT"));
    client.conn.convert_selection(requestor, clipboard, targets, prop, CURRENT_TIME).unwrap();
    client.conn.flush().unwrap();
    let notify = loop {
        if let Event::SelectionNotify(e) = client.conn.wait_for_event().unwrap() {
            break e;
        }
    };
    assert_eq!((notify.target, notify.property), (targets, prop));
    let reply =
        client.conn.get_property(true, requestor, prop, AtomEnum::ATOM, 0, 64).unwrap().reply().unwrap();
    let got: Vec<Atom> = reply.value32().unwrap().collect();
    let want = [targets, client.atom("UTF8_STRING"), client.atom("text/plain;charset=utf-8")];
    assert_eq!(got, want);
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs Xvfb"]
async fn copy_watch_over_x11() {
    let x = Xvfb::start();
    let (game, watcher) = (x.bridge(), x.bridge());
    let mut texts = watcher.watch().unwrap();
    async fn next(texts: &mut mpsc::Receiver<String>) -> Option<String> {
        tokio::time::timeout(Duration::from_millis(500), texts.recv()).await.ok().flatten()
    }

    let item = "Item Class: Rings\nRarity: Rare\nTest Ring\n";
    game.write("not an item".into()).await.unwrap();
    assert_eq!(next(&mut texts).await.as_deref(), Some("not an item"));
    game.write(item.into()).await.unwrap();
    assert_eq!(next(&mut texts).await.as_deref(), Some(item));
    // The watcher's own writes are not reported.
    watcher.write("ours".into()).await.unwrap();
    assert_eq!(next(&mut texts).await, None);
}
