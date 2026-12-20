//! The window `poe2-pricer app` shows instead of starting when config.toml is invalid: the
//! error with its line and column, and ways to fix it.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gio, glib};

use super::{label, state};
use crate::config::Config;

pub(crate) struct ConfigErrorWindow {
    pub window: gtk::ApplicationWindow,
    path: PathBuf,
    title: gtk::Label,
    lead: gtk::Label,
    pub(super) error: gtk::Label,
    message: gtk::Label,
    pub(super) retry: gtk::Button,
    /// The config once it loads.
    pub(super) loaded: RefCell<Option<Config>>,
}

const ERROR_TITLE: &str = "The settings file has an error";
const ERROR_LEAD: &str = "poe2-pricer starts once config.toml can be read. Fix the line below and press \
                          Try again, or reset the file to the defaults.";

/// The parser's message without the "invalid config <path>: " prefix of `Config::load`.
fn error_text(path: &Path, error: &str) -> String {
    let prefix = format!("invalid config {}: ", path.display());
    error.strip_prefix(&prefix).unwrap_or(error).trim_end().to_string()
}

impl ConfigErrorWindow {
    pub fn new(app: &gtk::Application, path: &Path, error: &str) -> Rc<Self> {
        let window = gtk::ApplicationWindow::new(app);
        window.set_title(Some("poe2-pricer"));
        window.set_default_size(620, 0);
        window.set_size_request(520, -1);
        window.add_css_class("poe-app");

        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let header = gtk::Box::new(gtk::Orientation::Vertical, 0);
        header.add_css_class("app-header");
        header.append(&label("poe2-pricer", &["app-title"]));
        header.append(&label("Path of Exile 2 price checker", &["app-subtitle"]));
        root.append(&header);

        let page = gtk::Box::new(gtk::Orientation::Vertical, 12);
        page.add_css_class("app-page");
        let title = label(ERROR_TITLE, &["page-title", "level-fail"]);
        page.append(&title);
        let lead = label(ERROR_LEAD, &["app-lead"]);
        page.append(&lead);
        let file = label(&path.display().to_string(), &["muted", "small"]);
        file.set_selectable(true);
        page.append(&file);
        let error = label(&error_text(path, error), &["code", "config-error"]);
        error.set_selectable(true);
        error.set_wrap(true);
        page.append(&error);
        let message = label("", &["app-note"]);
        message.set_visible(false);
        page.append(&message);
        page.set_vexpand(true);
        root.append(&page);

        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bar.add_css_class("action-bar");
        let open = gtk::Button::with_label("Open config.toml");
        open.set_tooltip_text(Some("Open the file in your text editor"));
        let reset = gtk::Button::with_label("Reset to defaults");
        reset.set_tooltip_text(Some("Replace the file with the default settings; a copy is kept as .bak"));
        let spacer = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        spacer.set_hexpand(true);
        let quit = gtk::Button::with_label("Quit");
        let retry = gtk::Button::with_label("Try again");
        retry.add_css_class("suggested-action");
        for b in [
            open.upcast_ref::<gtk::Widget>(),
            reset.upcast_ref(),
            spacer.upcast_ref(),
            quit.upcast_ref(),
            retry.upcast_ref(),
        ] {
            bar.append(b);
        }
        root.append(&bar);
        window.set_child(Some(&root));
        window.set_default_widget(Some(&retry));

        let this = Rc::new(ConfigErrorWindow {
            window,
            path: path.to_path_buf(),
            title,
            lead,
            error,
            message,
            retry,
            loaded: RefCell::new(None),
        });

        let weak = Rc::downgrade(&this);
        this.retry.connect_clicked(move |_| {
            if let Some(w) = weak.upgrade() {
                w.try_again();
            }
        });
        let weak = Rc::downgrade(&this);
        reset.connect_clicked(move |_| {
            if let Some(w) = weak.upgrade() {
                w.reset();
            }
        });
        let weak = Rc::downgrade(&this);
        open.connect_clicked(move |_| {
            if let Some(w) = weak.upgrade() {
                w.open_file();
            }
        });
        let window = this.window.clone();
        quit.connect_clicked(move |_| window.close());
        this
    }

    fn say(&self, text: &str) {
        self.message.set_text(text);
        self.message.set_visible(!text.is_empty());
    }

    fn try_again(&self) {
        match Config::load_from(&self.path) {
            Ok(cfg) => {
                *self.loaded.borrow_mut() = Some(cfg);
                self.window.close();
            }
            Err(e) => {
                // The file can have a new error after a reset: show it as at the start.
                self.title.set_text(ERROR_TITLE);
                self.title.add_css_class("level-fail");
                self.lead.set_text(ERROR_LEAD);
                self.error.set_text(&error_text(&self.path, &format!("{e:#}")));
                self.error.set_visible(true);
                self.retry.set_label("Try again");
                self.say("The file still has an error.");
            }
        }
    }

    pub(super) fn reset(&self) {
        match state::reset_config(&self.path) {
            Ok(backup) => {
                let text = match backup {
                    Some(b) => format!("Reset to the defaults. The old file is saved as {}.", b.display()),
                    None => "Reset to the defaults.".to_string(),
                };
                self.title.set_text("Settings reset");
                self.title.remove_css_class("level-fail");
                self.lead.set_text("poe2-pricer can start with the default settings.");
                self.error.set_visible(false);
                self.say(&text);
                self.retry.set_label("Start");
            }
            Err(e) => self.say(&format!("Could not reset the file: {e:#}")),
        }
    }

    fn open_file(self: &Rc<Self>) {
        let uri = gio::File::for_path(&self.path).uri();
        let context = WidgetExt::display(&self.window).app_launch_context();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let result = gio::AppInfo::launch_default_for_uri_future(&uri, Some(&context)).await;
            if let (Err(e), Some(w)) = (result, weak.upgrade()) {
                w.say(&format!("Could not open the file: {e}"));
            }
        });
    }
}

/// Show the error for `path` until the config loads or the window is closed. Returns the
/// loaded config, None when the user quit, and an error when GTK cannot start.
pub(crate) fn run(path: &Path, error: &str) -> anyhow::Result<Option<Config>> {
    super::super::init_gtk()?;
    let app = gtk::Application::new(Some(super::super::APP_APP_ID), gio::ApplicationFlags::NON_UNIQUE);
    let shown: Rc<RefCell<Option<Rc<ConfigErrorWindow>>>> = Rc::new(RefCell::new(None));
    let slot = shown.clone();
    let (path, error) = (path.to_path_buf(), error.to_string());
    app.connect_startup(|_| super::super::load_css());
    app.connect_activate(move |app| {
        let mut slot = slot.borrow_mut();
        let w = slot.get_or_insert_with(|| ConfigErrorWindow::new(app, &path, &error));
        w.window.present();
    });
    app.run_with_args(&[] as &[&str]);
    let loaded = shown.borrow().as_ref().and_then(|w| w.loaded.borrow_mut().take());
    Ok(loaded)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_text_keeps_the_position_and_drops_the_path() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "league = \"Standard\"\nroll_tolerance = \n").unwrap();
        let err = format!("{:#}", Config::load_from(&path).unwrap_err());
        let text = error_text(&path, &err);
        assert!(text.contains("line 2, column"), "{text}");
        assert!(!text.contains("invalid config"), "{text}");
        assert_eq!(error_text(&path, "something else"), "something else");
    }
}
