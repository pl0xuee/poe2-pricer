//! GTK4 UI. Compiled only with the `gui` feature.
//!
//! Contract used by the daemon:
//!   pub fn run_overlay(cfg: Config, events: async_channel::Receiver<UiEvent>,
//!                      requests: async_channel::Sender<UiRequest>) -> anyhow::Result<()>
//!     Runs the GTK main loop on the calling (main) thread until the channel closes.
//!   pub fn run_window(cfg: Config, events: async_channel::Receiver<UiEvent>,
//!                     requests: async_channel::Sender<UiRequest>) -> anyhow::Result<()>
//!     Fallback paste window, same protocol (sends UiRequest::CheckText).
//!   pub fn run_app(...same...) -> anyhow::Result<()>
//!     The overlay plus the `poe2-pricer app` window; returns when that window is closed.
//!   pub fn run_config_error(path: &Path, error: &str) -> anyhow::Result<Option<Config>>
//!     Window for an invalid config.toml; returns the config once it loads.
//!
//! Layout: `logic` is display-independent (formatting, placement, plan editing) and unit
//! tested; `card` is the result widget shared by `overlay` (layer-shell card), `window`
//! (paste window) and `app` (the app window's recent checks). `x11_popup` turns the overlay
//! window into an X11 popup on Xorg sessions.

// `poe2_pricer_display_tests` gates the display smoke test (smoke.rs).
#![allow(unexpected_cfgs)]

mod app;
mod card;
mod fonts;
pub mod logic;
mod overlay;
// Display smoke test, compiled only with `RUSTFLAGS="--cfg poe2_pricer_display_tests"` so the
// normal test binary does not link GTK at all (see smoke.rs).
#[cfg(all(test, poe2_pricer_display_tests))]
mod showcase;
#[cfg(all(test, poe2_pricer_display_tests))]
mod smoke;
mod window;
pub mod x11_popup;

use std::cell::RefCell;
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, gio, glib};

use crate::config::Config;
use crate::model::{Item, QueryPlan};
use crate::protocol::{Origin, UiEvent, UiRequest};

const OVERLAY_APP_ID: &str = "dev.poe2-pricer.Overlay";
const WINDOW_APP_ID: &str = "dev.poe2-pricer.Window";
/// Also `StartupWMClass` of the desktop entry (`setup::desktop_entry`).
const APP_APP_ID: &str = "dev.poe2-pricer.App";
const STYLE: &str = include_str!("style.css");
const APP_STYLE: &str = include_str!("app.css");

/// Send a request to the core without blocking the GTK main loop. If a bounded channel is
/// full the send is finished asynchronously; a closed channel is only logged.
pub(crate) fn send_request(tx: &async_channel::Sender<UiRequest>, req: UiRequest) {
    match tx.try_send(req) {
        Ok(()) => {}
        Err(async_channel::TrySendError::Full(req)) => {
            let tx = tx.clone();
            glib::spawn_future_local(async move {
                if tx.send(req).await.is_err() {
                    tracing::warn!("UI request dropped: core channel closed");
                }
            });
        }
        Err(async_channel::TrySendError::Closed(_)) => {
            tracing::warn!("UI request dropped: core channel closed");
        }
    }
}

/// Retry for a card in a window: ask again for its own item (the core keeps no search for a
/// check that failed before pricing started).
fn retry_in_window(tx: async_channel::Sender<UiRequest>) -> Box<dyn Fn(&Item, Option<&QueryPlan>)> {
    Box::new(move |item, plan| {
        let request = match plan {
            Some(plan) => UiRequest::Search {
                item: Box::new(item.clone()),
                plan: Box::new(plan.clone()),
                origin: Origin::Window,
            },
            None => UiRequest::CheckText { text: item.raw.clone(), origin: Origin::Window },
        };
        send_request(&tx, request);
    })
}

fn load_css() {
    fonts::register();
    let Some(display) = gdk::Display::default() else {
        tracing::warn!("no default display; styles not loaded");
        return;
    };
    // The card is always dark; make entries/buttons/checks match it.
    gtk::Settings::for_display(&display).set_gtk_application_prefer_dark_theme(true);
    for style in [STYLE, APP_STYLE] {
        let provider = gtk::CssProvider::new();
        provider.load_from_data(style);
        gtk::style_context_add_provider_for_display(
            &display,
            &provider,
            gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
        );
    }
}

/// Initialize GTK ourselves so a missing display is an error instead of GTK exiting the
/// process from inside `Application::run`.
fn init_gtk() -> anyhow::Result<()> {
    gtk::init().map_err(|e| anyhow::anyhow!("cannot initialize GTK (no display?): {e}"))
}

fn exit_result(code: glib::ExitCode, what: &str) -> anyhow::Result<()> {
    if code == glib::ExitCode::SUCCESS {
        Ok(())
    } else {
        anyhow::bail!("{what} exited with status {}", code.get())
    }
}

/// Feed UI events to `handle` on the GTK main thread; when the channel closes call
/// `finish` and quit `app`.
fn spawn_event_loop(
    app: &gtk::Application,
    events: async_channel::Receiver<UiEvent>,
    handle: impl Fn(UiEvent) + 'static,
    finish: impl FnOnce() + 'static,
) {
    let app = app.clone();
    glib::spawn_future_local(async move {
        while let Ok(event) = events.recv().await {
            handle(event);
        }
        tracing::debug!("UI event channel closed; quitting GTK");
        finish();
        app.quit();
    });
}

pub fn run_overlay(
    cfg: Config,
    events: async_channel::Receiver<UiEvent>,
    requests: async_channel::Sender<UiRequest>,
) -> anyhow::Result<()> {
    run_overlay_app(cfg, events, requests, false)
}

/// `poe2-pricer app`: the overlay plus a window; GTK quits when the window is closed.
pub fn run_app(
    cfg: Config,
    events: async_channel::Receiver<UiEvent>,
    requests: async_channel::Sender<UiRequest>,
) -> anyhow::Result<()> {
    run_overlay_app(cfg, events, requests, true)
}

fn run_overlay_app(
    cfg: Config,
    events: async_channel::Receiver<UiEvent>,
    requests: async_channel::Sender<UiRequest>,
    with_window: bool,
) -> anyhow::Result<()> {
    init_gtk()?;
    let id = if with_window { APP_APP_ID } else { OVERLAY_APP_ID };
    let app = gtk::Application::new(Some(id), gio::ApplicationFlags::NON_UNIQUE);
    let setup = RefCell::new(Some((cfg, events, requests)));
    let app_window: Rc<RefCell<Option<Rc<app::AppWindow>>>> = Rc::new(RefCell::new(None));
    let shown = app_window.clone();
    app.connect_startup(move |app| {
        let Some((cfg, events, requests)) = setup.borrow_mut().take() else {
            return;
        };
        load_css();
        let overlay = overlay::Overlay::new(app, cfg.overlay_timeout_s, requests.clone());
        let window = overlay.window();
        let main = with_window.then(|| app::AppWindow::new(app, cfg, requests, app::AppEnv::from_env()));
        *shown.borrow_mut() = main.clone();
        spawn_event_loop(
            app,
            events,
            move |ev| match &main {
                Some(main) => route(main, &overlay, ev),
                None => overlay.handle(ev),
            },
            move || window.destroy(),
        );
    });
    // Without the app window nothing happens on activation: the overlay is shown by events.
    // A handler is still needed so GApplication doesn't warn.
    app.connect_activate(move |_| {
        if let Some(w) = app_window.borrow().as_ref() {
            w.present(None);
        }
    });
    // Stay alive with no window shown until the event channel closes (or, for the app, until
    // its window is closed).
    let _hold = app.hold();
    let code = app.run_with_args(&[] as &[&str]);
    exit_result(code, if with_window { "app" } else { "overlay" })
}

/// Hand an event to the app window, the overlay, or both: checks started in the window are
/// answered there; finished overlay checks are also added to the window's recent list.
fn route(main: &app::AppWindow, overlay: &Rc<overlay::Overlay>, ev: UiEvent) {
    if app::for_window(&ev) {
        main.handle_window_event(ev);
        return;
    }
    match ev {
        UiEvent::ShowWindow { token } => main.present(token.as_deref()),
        UiEvent::Status(snapshot) => main.set_status(*snapshot),
        UiEvent::Config(ui) => {
            main.set_ui_config(&ui);
            overlay.handle(UiEvent::Config(ui));
        }
        UiEvent::IconsReady => {
            main.icons_ready();
            overlay.handle(UiEvent::IconsReady);
        }
        UiEvent::Result { item, plan, result, origin } => {
            main.record(app::state::Entry {
                item: item.clone(),
                plan: plan.clone(),
                result: result.clone(),
                checked_unix: logic::now_unix(),
            });
            overlay.handle(UiEvent::Result { item, plan, result, origin });
        }
        ev => overlay.handle(ev),
    }
}

/// `poe2-pricer app` with an invalid config.toml: show the error until the file loads (the
/// config is returned) or the window is closed (None). Fails when GTK cannot start.
pub fn run_config_error(path: &std::path::Path, error: &str) -> anyhow::Result<Option<Config>> {
    app::run_config_error(path, error)
}

pub fn run_window(
    _cfg: Config,
    events: async_channel::Receiver<UiEvent>,
    requests: async_channel::Sender<UiRequest>,
) -> anyhow::Result<()> {
    init_gtk()?;
    let app = gtk::Application::new(Some(WINDOW_APP_ID), gio::ApplicationFlags::NON_UNIQUE);
    let setup = RefCell::new(Some((events, requests)));
    let built: Rc<RefCell<Option<Rc<window::PasteWindow>>>> = Rc::new(RefCell::new(None));
    app.connect_startup(|_| load_css());
    app.connect_activate(move |app| {
        if let Some(w) = built.borrow().as_ref() {
            w.window.present();
            return;
        }
        let Some((events, requests)) = setup.borrow_mut().take() else {
            return;
        };
        let w = window::PasteWindow::new(app, requests);
        let handler = w.clone();
        let window = w.window.clone();
        spawn_event_loop(app, events, move |ev| handler.handle(ev), move || window.destroy());
        w.window.present();
        *built.borrow_mut() = Some(w);
    });
    let code = app.run_with_args(&[] as &[&str]);
    exit_result(code, "window")
}
