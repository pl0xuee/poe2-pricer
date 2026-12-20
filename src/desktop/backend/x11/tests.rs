use super::*;
use crate::desktop::backend::copy_combo;
use crate::desktop::clip::CopyWatch;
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
async fn copy_watch_over_x11() {
    let x = Xvfb::start();
    let (game, watcher) = (x.bridge(), x.bridge());
    let (tx, mut rx) = mpsc::unbounded_channel();
    CopyWatch::new(Arc::new(watcher), "Item Class:").start(tx).unwrap();

    let item = "Item Class: Rings\nRarity: Rare\nTest Ring\n";
    game.write(format!("{}123", crate::desktop::daemon::CLIPBOARD_SENTINEL)).await.unwrap();
    game.write("not an item".into()).await.unwrap();
    game.write(item.into()).await.unwrap();
    assert_eq!(next(&mut rx).await, Some(Command::CheckText { text: item.into() }));
    // The same copy again right away is ignored.
    game.write(item.into()).await.unwrap();
    assert_eq!(next(&mut rx).await, None);
}
