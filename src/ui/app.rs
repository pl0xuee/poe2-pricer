//! Window of `poe2-pricer app` (the desktop launcher entry): says the price checker is running
//! and how to use it. Closing it, or pressing Quit, stops poe2-pricer.

use gtk::prelude::*;
use gtk::{gdk, glib};

use super::logic::format_hotkey;
use crate::config::Config;

pub(crate) struct AppWindow {
    pub window: gtk::ApplicationWindow,
}

/// Are the Hyprland binds written by `poe2-pricer setup` installed?
fn binds_installed() -> bool {
    match crate::desktop::setup::SetupPaths::from_env() {
        Ok(p) => p.snippet.exists() || p.snippet_lua.exists(),
        // Unknown: don't nag.
        Err(_) => true,
    }
}

fn label(text: &str, class: &str) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    l.set_wrap(true);
    l.add_css_class(class);
    l
}

impl AppWindow {
    pub fn new(app: &gtk::Application, cfg: &Config) -> Self {
        let window = gtk::ApplicationWindow::new(app);
        window.set_title(Some("poe2-pricer"));
        window.set_default_size(420, -1);
        window.set_resizable(false);
        window.add_css_class("poe-window");
        window.add_css_class("poe-app");

        let outer = gtk::Box::new(gtk::Orientation::Vertical, 10);
        outer.set_margin_top(18);
        outer.set_margin_bottom(14);
        outer.set_margin_start(18);
        outer.set_margin_end(18);

        outer.append(&label("poe2-pricer is running", "app-title"));
        outer.append(&label(
            &format!(
                "Hover an item in Path of Exile 2 and press {} to price it; {} opens the details view.",
                format_hotkey(&cfg.hotkey_check),
                format_hotkey(&cfg.hotkey_details)
            ),
            "app-text",
        ));
        if !binds_installed() {
            outer.append(&label(
                "The hotkeys are not set up yet: run `poe2-pricer setup` once in a terminal.",
                "app-warning",
            ));
        }
        outer.append(&label(
            "You can move this window to another workspace. Closing it stops poe2-pricer.",
            "paste-hint",
        ));

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.set_halign(gtk::Align::End);
        let quit = gtk::Button::with_label("Quit");
        quit.add_css_class("suggested-action");
        buttons.append(&quit);
        outer.append(&buttons);
        window.set_child(Some(&outer));

        let a = app.clone();
        quit.connect_clicked(move |_| a.quit());
        // Closing the window stops the app (it is held alive for the overlay otherwise).
        let a = app.clone();
        window.connect_close_request(move |_| {
            a.quit();
            glib::Propagation::Proceed
        });
        // Ctrl+Q quits too.
        let keys = gtk::EventControllerKey::new();
        let a = app.clone();
        keys.connect_key_pressed(move |_, key, _, state| {
            if state.contains(gdk::ModifierType::CONTROL_MASK) && matches!(key, gdk::Key::q | gdk::Key::Q) {
                a.quit();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(keys);

        AppWindow { window }
    }
}
