//! Window of `poe2-pricer app` (the desktop launcher entry): the state of the price checker
//! with hotkey setup, the recent checks and the settings. Closing it, or pressing Quit,
//! stops poe2-pricer.

mod config_error;
mod recent;
mod settings;
// Display smoke test of the window, built like `ui::smoke` (see there).
#[cfg(all(test, poe2_pricer_display_tests))]
mod smoke;
pub(crate) mod state;
mod status;

pub(crate) use config_error::run as run_config_error;

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

use self::recent::RecentPage;
use self::settings::SettingsPage;
use self::state::{Action, Entry, Level};
use self::status::StatusPage;
use super::logic::now_unix;
use super::send_request;
use crate::config::{Config, TriggerMode};
use crate::desktop::setup::{self, SetupPaths};
use crate::protocol::{EngineState, Origin, StatusSnapshot, UiConfig, UiEvent, UiRequest};

/// Files the window reads and writes; the display tests point them at a temporary directory.
pub(crate) struct AppEnv {
    pub config_path: PathBuf,
    /// None when the home directory is unknown: hotkey setup is not offered then.
    pub setup_paths: Option<SetupPaths>,
    /// Cache with the trade league list (`trade_data_leagues.json`).
    pub cache_dir: PathBuf,
}

impl AppEnv {
    pub fn from_env() -> AppEnv {
        AppEnv {
            config_path: Config::path(),
            setup_paths: SetupPaths::from_env().ok(),
            cache_dir: Config::cache_dir(),
        }
    }

    /// Leagues from the cached trade league list, if it was downloaded.
    fn leagues(&self, realm: &str) -> Vec<String> {
        std::fs::read_to_string(self.cache_dir.join("trade_data_leagues.json"))
            .map(|json| state::league_choices(&json, realm))
            .unwrap_or_default()
    }
}

/// A label with CSS classes; wraps by default.
pub(super) fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    l.set_wrap(true);
    l.set_wrap_mode(gtk::pango::WrapMode::WordChar);
    for c in classes {
        l.add_css_class(c);
    }
    l
}

/// Swap the `level-*` class of a widget.
pub(super) fn set_level(w: &impl IsA<gtk::Widget>, level: Level) {
    for l in [Level::Ok, Level::Warn, Level::Fail, Level::Pending] {
        w.remove_css_class(l.css_class());
    }
    w.add_css_class(level.css_class());
}

/// Page names in the stack.
const STATUS: &str = "status";
const RECENT: &str = "recent";
const SETTINGS: &str = "settings";

pub(crate) struct AppWindow {
    pub window: gtk::ApplicationWindow,
    env: AppEnv,
    cfg: RefCell<Config>,
    snapshot: RefCell<Option<StatusSnapshot>>,
    pill: gtk::Label,
    banner: gtk::Revealer,
    banner_box: gtk::Box,
    banner_text: gtk::Label,
    banner_button: gtk::Button,
    banner_action: RefCell<Option<Action>>,
    stack: gtk::Stack,
    status: Rc<StatusPage>,
    recent: Rc<RecentPage>,
    settings: Rc<SettingsPage>,
    requests: async_channel::Sender<UiRequest>,
}

impl AppWindow {
    pub fn new(
        app: &gtk::Application,
        cfg: Config,
        requests: async_channel::Sender<UiRequest>,
        env: AppEnv,
    ) -> Rc<Self> {
        let window = gtk::ApplicationWindow::new(app);
        window.set_title(Some("poe2-pricer"));
        window.set_default_size(620, 700);
        window.set_size_request(520, 540);
        window.add_css_class("poe-app");

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);

        let header = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        header.add_css_class("app-header");
        let titles = gtk::Box::new(gtk::Orientation::Vertical, 0);
        titles.set_hexpand(true);
        titles.append(&label("poe2-pricer", &["app-title"]));
        titles.append(&label("Path of Exile 2 price checker", &["app-subtitle"]));
        header.append(&titles);
        let pill = label("Starting", &["status-pill", Level::Pending.css_class()]);
        pill.set_wrap(false);
        pill.set_valign(gtk::Align::Center);
        header.append(&pill);
        root.append(&header);

        let stack = gtk::Stack::new();
        stack.set_transition_type(gtk::StackTransitionType::Crossfade);
        stack.set_vexpand(true);
        let switcher = gtk::StackSwitcher::new();
        switcher.set_stack(Some(&stack));
        switcher.add_css_class("app-tabs");
        let tabs = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        tabs.add_css_class("app-tabbar");
        tabs.append(&switcher);
        root.append(&tabs);

        let banner_box = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        banner_box.add_css_class("app-banner");
        let banner_text = label("", &["banner-text"]);
        banner_text.set_hexpand(true);
        banner_text.set_valign(gtk::Align::Center);
        let banner_button = gtk::Button::with_label("");
        banner_button.add_css_class("suggested-action");
        banner_button.set_valign(gtk::Align::Center);
        banner_box.append(&banner_text);
        banner_box.append(&banner_button);
        let banner = gtk::Revealer::new();
        banner.set_transition_type(gtk::RevealerTransitionType::SlideDown);
        banner.set_child(Some(&banner_box));
        root.append(&banner);

        let status = StatusPage::new();
        let recent = RecentPage::new(requests.clone(), cfg.item_header.clone());
        let settings = SettingsPage::new(&cfg, env.leagues(&cfg.endpoints.realm));
        stack.add_titled(&status.root, Some(STATUS), "Status");
        stack.add_titled(&recent.root, Some(RECENT), "Recent");
        stack.add_titled(&settings.root, Some(SETTINGS), "Settings");
        root.append(&stack);

        let footer = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        footer.add_css_class("app-footer");
        let about = label(
            &format!("Version {} · Not affiliated with Grinding Gear Games", env!("CARGO_PKG_VERSION")),
            &["footer-text"],
        );
        about.set_hexpand(true);
        about.set_valign(gtk::Align::Center);
        let quit = gtk::Button::with_label("Quit");
        quit.set_tooltip_text(Some("Stop poe2-pricer (Ctrl+Q)"));
        footer.append(&about);
        footer.append(&quit);
        root.append(&footer);
        window.set_child(Some(&root));

        let this = Rc::new(AppWindow {
            window,
            env,
            cfg: RefCell::new(cfg),
            snapshot: RefCell::new(None),
            pill,
            banner,
            banner_box,
            banner_text,
            banner_button,
            banner_action: RefCell::new(None),
            stack,
            status,
            recent,
            settings,
            requests,
        });
        this.connect(app, &quit);
        this.refresh();
        this
    }

    fn connect(self: &Rc<Self>, app: &gtk::Application, quit: &gtk::Button) {
        let a = app.clone();
        quit.connect_clicked(move |_| a.quit());
        // Closing the window stops the app (it is held alive for the overlay otherwise).
        let a = app.clone();
        self.window.connect_close_request(move |_| {
            a.quit();
            glib::Propagation::Proceed
        });

        let weak = Rc::downgrade(self);
        self.banner_button.connect_clicked(move |_| {
            if let Some(w) = weak.upgrade() {
                let action = *w.banner_action.borrow();
                if let Some(action) = action {
                    w.run_action(action);
                }
            }
        });
        let weak = Rc::downgrade(self);
        self.status.set_on_action(move |action| {
            if let Some(w) = weak.upgrade() {
                w.run_action(action);
            }
        });
        let weak = Rc::downgrade(self);
        self.status.set_on_setup_closed(move || {
            if let Some(w) = weak.upgrade() {
                w.recheck_hotkeys();
            }
        });
        let weak = Rc::downgrade(self);
        self.settings.set_on_update_hotkeys(move || {
            if let Some(w) = weak.upgrade() {
                w.run_action(Action::UpdateHotkeys);
            }
        });
        let weak = Rc::downgrade(self);
        self.settings.set_on_save(move || {
            if let Some(w) = weak.upgrade() {
                w.save_settings();
            }
        });

        // The binds may have been changed elsewhere (setup in a terminal): look again
        // whenever the window comes back to the front.
        let weak = Rc::downgrade(self);
        self.window.connect_is_active_notify(move |win| {
            if win.is_active()
                && let Some(w) = weak.upgrade()
            {
                w.recheck_hotkeys();
            }
        });

        // Countdowns and "seen 5 min ago" move on by themselves.
        let weak = Rc::downgrade(self);
        glib::timeout_add_seconds_local(1, move || {
            let Some(w) = weak.upgrade() else { return glib::ControlFlow::Break };
            if w.window.is_visible() {
                w.refresh();
                w.recent.tick();
            }
            glib::ControlFlow::Continue
        });

        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        let a = app.clone();
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(w) = weak.upgrade() else { return glib::Propagation::Proceed };
            if w.on_key(&a, key, state) { glib::Propagation::Stop } else { glib::Propagation::Proceed }
        });
        self.window.add_controller(keys);
    }

    /// Window shortcuts: Ctrl+Q quits, Ctrl+V checks the clipboard, Ctrl+S saves the
    /// settings, Esc leaves an opened check. True when the key was used.
    fn on_key(&self, app: &gtk::Application, key: gdk::Key, state: gdk::ModifierType) -> bool {
        let ctrl = state.contains(gdk::ModifierType::CONTROL_MASK);
        let page = self.stack.visible_child_name();
        let page = page.as_deref().unwrap_or_default();
        match key.to_lower() {
            gdk::Key::q if ctrl => app.quit(),
            gdk::Key::v if ctrl && !self.typing() => {
                self.stack.set_visible_child_name(RECENT);
                self.recent.check_clipboard();
            }
            gdk::Key::s if ctrl && page == SETTINGS => self.settings.request_save(),
            gdk::Key::Escape if page == RECENT && !self.typing() => return self.recent.back(),
            gdk::Key::Escape if page == STATUS => return self.status.cancel_setup(),
            _ => return false,
        }
        true
    }

    /// Does a text field have the keyboard (Ctrl+V and Esc belong to it then)?
    fn typing(&self) -> bool {
        GtkWindowExt::focus(&self.window).is_some_and(|f| f.is::<gtk::Text>() || f.is::<gtk::TextView>())
    }

    /// Bring the window to the front, with the launcher's activation token when there is one.
    pub fn present(&self, token: Option<&str>) {
        if let Some(t) = token {
            self.window.set_startup_id(t);
        }
        self.window.present();
    }

    pub fn set_status(&self, mut snapshot: StatusSnapshot) {
        self.settings.set_auto_league(snapshot.league.as_deref());
        let was_ready = self.snapshot.borrow().as_ref().is_some_and(|s| s.engine == EngineState::Ready);
        if snapshot.engine == EngineState::Ready && !was_ready {
            // On a first run the league list is downloaded with the price data.
            self.settings.set_leagues(self.env.leagues(&self.cfg.borrow().endpoints.realm));
        }
        // Setup run from this window changes the binds after the core took its snapshot, so
        // they are checked here again.
        if let Some(paths) = &self.env.setup_paths {
            snapshot.hotkeys = setup::setup_state(paths, &self.cfg.borrow(), snapshot.desktop);
        }
        *self.snapshot.borrow_mut() = Some(snapshot);
        self.refresh();
    }

    /// The core applied a config.
    pub fn set_ui_config(&self, ui: &UiConfig) {
        {
            let mut cfg = self.cfg.borrow_mut();
            cfg.overlay_timeout_s = ui.overlay_timeout_s;
            cfg.hotkey_check = ui.hotkey_check.clone();
            cfg.hotkey_details = ui.hotkey_details.clone();
        }
        self.refresh();
    }

    /// Redraw the header pill, the banner and the checklist.
    fn refresh(&self) {
        let now = now_unix();
        let snapshot = self.snapshot.borrow();
        let cfg = self.cfg.borrow();
        let (level, text) = state::status_pill(snapshot.as_ref(), now);
        self.pill.set_text(text);
        set_level(&self.pill, level);
        let banner = snapshot.as_ref().and_then(|s| state::setup_banner(&s.hotkeys, s.trigger_mode));
        if let Some(b) = &banner {
            self.banner_text.set_text(b.text);
            set_level(&self.banner_box, b.level);
            self.banner_button.set_visible(b.action.is_some());
            if let Some(a) = b.action {
                self.banner_button.set_label(a.label());
            }
        }
        *self.banner_action.borrow_mut() = banner.as_ref().and_then(|b| b.action);
        // No banner pointing at the setup view while it is open.
        self.banner.set_reveal_child(banner.is_some() && !self.status.in_setup());
        match snapshot.as_ref() {
            Some(s) => self.status.show_rows(&state::status_rows(s, &cfg, now), s.trigger_mode, &cfg),
            None => self.status.show_waiting(&cfg),
        }
    }

    /// Look at the installed binds again.
    fn recheck_hotkeys(&self) {
        let Some(paths) = self.env.setup_paths.as_ref() else { return };
        {
            let mut snapshot = self.snapshot.borrow_mut();
            let Some(s) = snapshot.as_mut() else { return };
            s.hotkeys = setup::setup_state(paths, &self.cfg.borrow(), s.desktop);
        }
        self.refresh();
    }

    fn run_action(&self, action: Action) {
        match action {
            Action::SetUpHotkeys | Action::UpdateHotkeys => {
                let Some(paths) = self.env.setup_paths.clone() else { return };
                let Some(desktop) = self.snapshot.borrow().as_ref().map(|s| s.desktop) else { return };
                self.stack.set_visible_child_name(STATUS);
                self.status.start_setup(paths, desktop);
                self.refresh();
            }
        }
    }

    fn save_settings(&self) {
        let old = self.cfg.borrow().clone();
        let new = match self.settings.read().apply(&old) {
            Ok(c) => c,
            Err(errors) => {
                self.settings.show_errors(&errors);
                return;
            }
        };
        if new == old {
            return;
        }
        let new = match new.save_changes(&old, &self.env.config_path) {
            Ok(saved) => saved,
            Err(e) => {
                self.settings.show_failed(&format!("Could not save: {e:#}"));
                return;
            }
        };
        send_request(&self.requests, UiRequest::ApplyConfig(Box::new(new.clone())));
        let restart =
            state::needs_restart(&old, &new).then_some("Restart poe2-pricer to switch the trigger mode.");
        let hotkeys = state::hotkeys_changed(&old, &new);
        self.recent.set_item_header(&new.item_header);
        let offer_update = hotkeys
            && self.env.setup_paths.is_some()
            && self.snapshot.borrow().as_ref().is_some_and(|s| s.trigger_mode == TriggerMode::Hotkey);
        self.settings.show_saved(&new, restart, offer_update);
        *self.cfg.borrow_mut() = new;
        if hotkeys {
            self.recheck_hotkeys();
        }
        self.refresh();
    }

    /// A finished check from the overlay or this window: add it to the recent list.
    pub fn record(&self, entry: Entry) {
        self.recent.record(entry);
    }

    /// Events of checks started in this window.
    pub fn handle_window_event(&self, event: UiEvent) {
        match event {
            UiEvent::Loading { item, .. } => {
                self.stack.set_visible_child_name(RECENT);
                self.recent.show_loading(&item);
            }
            UiEvent::Result { item, plan, result, .. } => {
                self.recent.show_result(&item, &plan, &result);
                self.record(Entry { item, plan, result, checked_unix: now_unix() });
            }
            UiEvent::Error { message, retry_after_s, kind, detail, .. } => {
                self.recent.show_error(kind, &message, detail.as_deref(), retry_after_s)
            }
            _ => {}
        }
    }

    /// Currency icons arrived: draw them in the recent list.
    pub fn icons_ready(&self) {
        self.recent.redraw();
    }
}

/// Is this event the answer to a check started in the app window?
pub(crate) fn for_window(event: &UiEvent) -> bool {
    matches!(
        event,
        UiEvent::Loading { origin: Origin::Window, .. }
            | UiEvent::Result { origin: Origin::Window, .. }
            | UiEvent::Error { origin: Origin::Window, .. }
    )
}
