//! Settings page: the config.toml values people change, checked while they type and saved
//! with Save (Ctrl+S).

use std::cell::{OnceCell, RefCell};
use std::rc::Rc;

use gtk::prelude::*;

use super::label;
use super::state::{self, Field, FieldError, SettingsForm};
use crate::config::Config;

pub(super) struct SettingsPage {
    pub root: gtk::Box,
    league: gtk::DropDown,
    pub(super) league_model: gtk::StringList,
    league_other: gtk::Entry,
    leagues: RefCell<Vec<String>>,
    display_currency: gtk::DropDown,
    divine_threshold: gtk::SpinButton,
    listing_status: gtk::DropDown,
    collapse: gtk::Switch,
    pub(super) tolerance: gtk::SpinButton,
    overlay_timeout: gtk::SpinButton,
    restore_clipboard: gtk::Switch,
    contact: gtk::Entry,
    trigger_mode: gtk::DropDown,
    pub(super) hotkey_check: gtk::Entry,
    pub(super) hotkey_details: gtk::Entry,
    game_window_class: gtk::Entry,
    game_window_title: gtk::Entry,
    item_header: gtk::Entry,
    /// Error line under each field that can be invalid.
    errors: Vec<(Field, gtk::Label)>,
    pub(super) message: gtk::Label,
    update_hotkeys: gtk::Button,
    revert: gtk::Button,
    pub(super) save: gtk::Button,
    /// The saved config the form started from.
    base: RefCell<Config>,
    on_save: OnceCell<Box<dyn Fn()>>,
    on_update_hotkeys: OnceCell<Box<dyn Fn()>>,
}

fn drop_down(labels: &[&str]) -> gtk::DropDown {
    let d = gtk::DropDown::from_strings(labels);
    d.set_valign(gtk::Align::Center);
    d
}

fn choices(list: &[(&str, &str)]) -> gtk::DropDown {
    drop_down(&list.iter().map(|(_, l)| *l).collect::<Vec<_>>())
}

fn spin(min: f64, max: f64, step: f64) -> gtk::SpinButton {
    let s = gtk::SpinButton::with_range(min, max, step);
    s.set_digits(0);
    s.set_numeric(true);
    s.set_valign(gtk::Align::Center);
    s
}

fn switch() -> gtk::Switch {
    let s = gtk::Switch::new();
    s.set_valign(gtk::Align::Center);
    s
}

fn entry(width: i32) -> gtk::Entry {
    let e = gtk::Entry::new();
    e.set_width_chars(width);
    e.set_valign(gtk::Align::Center);
    e
}

/// A group heading and the box its rows go in.
fn group(page: &gtk::Box, title: &str) -> gtk::Box {
    page.append(&label(title, &["group-title"]));
    let list = gtk::Box::new(gtk::Orientation::Vertical, 0);
    list.add_css_class("app-list");
    page.append(&list);
    list
}

/// One setting: title and help on the left, the control on the right. Returns the line for
/// field errors.
fn row(list: &gtk::Box, title: &str, help: &str, control: &impl IsA<gtk::Widget>) -> gtk::Label {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 16);
    row.add_css_class("setting-row");
    let text = gtk::Box::new(gtk::Orientation::Vertical, 2);
    text.set_hexpand(true);
    text.set_valign(gtk::Align::Center);
    let t = label(title, &["row-title"]);
    text.append(&t);
    if !help.is_empty() {
        text.append(&label(help, &["row-detail"]));
    }
    let error = label("", &["field-error"]);
    error.set_visible(false);
    text.append(&error);
    row.append(&text);
    row.append(control);
    if let Some(w) = control.dynamic_cast_ref::<gtk::Widget>() {
        t.set_mnemonic_widget(Some(w));
    }
    list.append(&row);
    error
}

impl SettingsPage {
    pub fn new(cfg: &Config, leagues: Vec<String>) -> Rc<SettingsPage> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let page = gtk::Box::new(gtk::Orientation::Vertical, 10);
        page.add_css_class("app-page");

        let prices = group(&page, "Prices");
        let labels = state::league_labels(None, &leagues);
        let league_model = gtk::StringList::new(&labels.iter().map(String::as_str).collect::<Vec<_>>());
        let league = gtk::DropDown::new(Some(league_model.clone()), gtk::Expression::NONE);
        league.set_valign(gtk::Align::Center);
        let league_other = entry(18);
        league_other.set_placeholder_text(Some("League name"));
        let league_box = gtk::Box::new(gtk::Orientation::Vertical, 6);
        league_box.set_valign(gtk::Align::Center);
        league_box.append(&league);
        league_box.append(&league_other);
        let league_error = row(&prices, "League", "Trade league to search in.", &league_box);
        let display_currency = choices(&state::DISPLAY_CURRENCIES);
        row(&prices, "Show prices in", "", &display_currency);
        let divine_threshold = spin(0.0, state::MAX_DIVINE_THRESHOLD, 10.0);
        row(
            &prices,
            "Switch to divine from",
            "With Exalted: prices at or above this many exalted are shown in divine. 0 never switches.",
            &divine_threshold,
        );
        let listing_status = choices(&state::LISTING_STATUSES);
        row(&prices, "Listings", "Which sellers to include, as on the trade site.", &listing_status);
        let collapse = switch();
        row(&prices, "One listing per seller", "", &collapse);
        let tolerance = spin(0.0, 100.0, 5.0);
        row(
            &prices,
            "Stat tolerance (%)",
            "Searches ask for at least this share of each rolled value.",
            &tolerance,
        );

        let card = group(&page, "Price card");
        let overlay_timeout = spin(0.0, f64::from(state::MAX_OVERLAY_TIMEOUT_S), 1.0);
        row(&card, "Close after (seconds)", "0 keeps the card open until you close it.", &overlay_timeout);
        let restore_clipboard = switch();
        row(
            &card,
            "Restore the clipboard",
            "Put back what was on the clipboard after copying an item.",
            &restore_clipboard,
        );

        let keys = group(&page, "Hotkeys");
        let trigger_mode = choices(&state::TRIGGER_MODES);
        row(&keys, "Start a check with", "Takes effect after a restart.", &trigger_mode);
        let hotkey_check = entry(14);
        let check_error = row(&keys, "Price check", "Like Ctrl+D.", &hotkey_check);
        let hotkey_details = entry(14);
        let details_error =
            row(&keys, "Details view", "Opens the card with the search filters.", &hotkey_details);

        let trade = group(&page, "Trade site");
        let contact = entry(22);
        contact.set_placeholder_text(Some("Optional"));
        row(
            &trade,
            "Contact",
            "Added to the User-Agent of trade requests, for example an email address.",
            &contact,
        );

        let expander = gtk::Expander::new(Some("Game detection"));
        expander.add_css_class("group-expander");
        let game = gtk::Box::new(gtk::Orientation::Vertical, 0);
        game.add_css_class("app-list");
        let game_window_class = entry(18);
        row(&game, "Window class", "The game's window class.", &game_window_class);
        let game_window_title = entry(18);
        row(&game, "Window title", "Also matches a window with exactly this title.", &game_window_title);
        let item_header = entry(18);
        let header_error = row(
            &game,
            "Item text starts with",
            "First line of copied item text. Change it for other game languages.",
            &item_header,
        );
        expander.set_child(Some(&game));
        page.append(&expander);

        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_vexpand(true);
        scroll.set_child(Some(&page));
        root.append(&scroll);

        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        bar.add_css_class("action-bar");
        let message = label("", &["bar-message"]);
        message.set_hexpand(true);
        message.set_valign(gtk::Align::Center);
        let update_hotkeys = gtk::Button::with_label("Update hotkeys");
        update_hotkeys.set_visible(false);
        let revert = gtk::Button::with_label("Revert");
        revert.set_tooltip_text(Some("Go back to the saved settings"));
        let save = gtk::Button::with_label("Save");
        save.add_css_class("suggested-action");
        save.set_tooltip_text(Some("Save to config.toml (Ctrl+S)"));
        bar.append(&message);
        bar.append(&update_hotkeys);
        bar.append(&revert);
        bar.append(&save);
        root.append(&bar);

        let page = Rc::new(SettingsPage {
            root,
            league,
            league_model,
            league_other,
            leagues: RefCell::new(leagues),
            display_currency,
            divine_threshold,
            listing_status,
            collapse,
            tolerance,
            overlay_timeout,
            restore_clipboard,
            contact,
            trigger_mode,
            hotkey_check,
            hotkey_details,
            game_window_class,
            game_window_title,
            item_header,
            errors: vec![
                (Field::League, league_error),
                (Field::HotkeyCheck, check_error),
                (Field::HotkeyDetails, details_error),
                (Field::ItemHeader, header_error),
            ],
            message,
            update_hotkeys,
            revert,
            save,
            base: RefCell::new(cfg.clone()),
            on_save: OnceCell::new(),
            on_update_hotkeys: OnceCell::new(),
        });
        page.fill(&SettingsForm::from_config(cfg));
        page.connect();
        page
    }

    fn connect(self: &Rc<Self>) {
        let changed = {
            let weak = Rc::downgrade(self);
            move || {
                if let Some(p) = weak.upgrade() {
                    p.changed();
                }
            }
        };
        for d in [&self.league, &self.display_currency, &self.listing_status, &self.trigger_mode] {
            let f = changed.clone();
            d.connect_selected_notify(move |_| f());
        }
        for s in [&self.divine_threshold, &self.tolerance, &self.overlay_timeout] {
            let f = changed.clone();
            s.connect_value_changed(move |_| f());
        }
        for s in [&self.collapse, &self.restore_clipboard] {
            let f = changed.clone();
            s.connect_active_notify(move |_| f());
        }
        for e in [
            &self.league_other,
            &self.contact,
            &self.hotkey_check,
            &self.hotkey_details,
            &self.game_window_class,
            &self.game_window_title,
            &self.item_header,
        ] {
            let f = changed.clone();
            e.connect_changed(move |_| f());
            // Enter in a field saves, like the Save button.
            let weak = Rc::downgrade(self);
            e.connect_activate(move |_| {
                if let Some(p) = weak.upgrade() {
                    p.request_save();
                }
            });
        }

        let weak = Rc::downgrade(self);
        self.save.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.request_save();
            }
        });
        let weak = Rc::downgrade(self);
        self.revert.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                let form = SettingsForm::from_config(&p.base.borrow());
                p.fill(&form);
                p.message.set_text("");
            }
        });
        let weak = Rc::downgrade(self);
        self.update_hotkeys.connect_clicked(move |b| {
            b.set_visible(false);
            if let Some(p) = weak.upgrade()
                && let Some(f) = p.on_update_hotkeys.get()
            {
                f();
            }
        });
    }

    pub fn set_on_save(&self, f: impl Fn() + 'static) {
        let _ = self.on_save.set(Box::new(f));
    }

    pub fn set_on_update_hotkeys(&self, f: impl Fn() + 'static) {
        let _ = self.on_update_hotkeys.set(Box::new(f));
    }

    /// Save, when the form has valid changes.
    pub fn request_save(&self) {
        if !self.save.is_sensitive() {
            return;
        }
        if let Some(f) = self.on_save.get() {
            f();
        }
    }

    fn fill(&self, form: &SettingsForm) {
        let (index, other) =
            state::league_selection(form.league.as_deref().unwrap_or_default(), &self.leagues.borrow());
        self.league.set_selected(index as u32);
        self.league_other.set_text(&other);
        self.display_currency
            .set_selected(state::choice_index(&state::DISPLAY_CURRENCIES, &form.display_currency) as u32);
        self.divine_threshold.set_value(form.divine_threshold_exalted);
        self.listing_status
            .set_selected(state::choice_index(&state::LISTING_STATUSES, &form.listing_status) as u32);
        self.collapse.set_active(form.collapse_listings);
        self.tolerance.set_value(form.tolerance_pct);
        self.overlay_timeout.set_value(f64::from(form.overlay_timeout_s));
        self.restore_clipboard.set_active(form.restore_clipboard);
        self.contact.set_text(&form.contact);
        self.trigger_mode.set_selected(state::choice_index(&state::TRIGGER_MODES, &form.trigger_mode) as u32);
        self.hotkey_check.set_text(&form.hotkey_check);
        self.hotkey_details.set_text(&form.hotkey_details);
        self.game_window_class.set_text(&form.game_window_class);
        self.game_window_title.set_text(&form.game_window_title);
        self.item_header.set_text(&form.item_header);
        self.changed();
    }

    /// The values on the page.
    pub fn read(&self) -> SettingsForm {
        let pick = |choices: &[(&str, &str)], d: &gtk::DropDown| {
            choices.get(d.selected() as usize).map(|(v, _)| v.to_string()).unwrap_or_default()
        };
        SettingsForm {
            league: state::league_value(
                self.league.selected() as usize,
                &self.leagues.borrow(),
                &self.league_other.text(),
            ),
            display_currency: pick(&state::DISPLAY_CURRENCIES, &self.display_currency),
            divine_threshold_exalted: self.divine_threshold.value(),
            listing_status: pick(&state::LISTING_STATUSES, &self.listing_status),
            collapse_listings: self.collapse.is_active(),
            tolerance_pct: self.tolerance.value(),
            overlay_timeout_s: self.overlay_timeout.value_as_int().max(0) as u32,
            restore_clipboard: self.restore_clipboard.is_active(),
            contact: self.contact.text().to_string(),
            trigger_mode: pick(&state::TRIGGER_MODES, &self.trigger_mode),
            hotkey_check: self.hotkey_check.text().to_string(),
            hotkey_details: self.hotkey_details.text().to_string(),
            game_window_class: self.game_window_class.text().to_string(),
            game_window_title: self.game_window_title.text().to_string(),
            item_header: self.item_header.text().to_string(),
        }
    }

    /// Check the form after every edit: field errors, and Save only for valid changes.
    fn changed(&self) {
        let other = self.league.selected() as usize == self.leagues.borrow().len() + 1;
        self.league_other.set_visible(other);
        self.divine_threshold.set_sensitive(self.read().display_currency == "exalted");
        let base = self.base.borrow().clone();
        let result = self.read().apply(&base);
        let errors = result.as_ref().err().cloned().unwrap_or_default();
        self.show_errors(&errors);
        let dirty = result.as_ref().map_or(true, |cfg| *cfg != base);
        self.save.set_sensitive(result.is_ok() && dirty);
        self.revert.set_sensitive(dirty);
        if dirty {
            self.message.set_text("");
            self.update_hotkeys.set_visible(false);
        }
    }

    pub fn show_errors(&self, errors: &[FieldError]) {
        for (field, line) in &self.errors {
            let msg = errors.iter().find(|e| e.field == *field).map(|e| e.message.as_str());
            line.set_text(msg.unwrap_or_default());
            line.set_visible(msg.is_some());
        }
        for (field, entry) in [
            (Field::League, &self.league_other),
            (Field::HotkeyCheck, &self.hotkey_check),
            (Field::HotkeyDetails, &self.hotkey_details),
            (Field::ItemHeader, &self.item_header),
        ] {
            if errors.iter().any(|e| e.field == field) {
                entry.add_css_class("error");
            } else {
                entry.remove_css_class("error");
            }
        }
    }

    /// `cfg` was saved. `note` says what else to do; `update_hotkeys` offers to rewrite the
    /// desktop binds.
    pub fn show_saved(&self, cfg: &Config, note: Option<&str>, update_hotkeys: bool) {
        *self.base.borrow_mut() = cfg.clone();
        self.fill(&SettingsForm::from_config(cfg));
        let text = match note {
            Some(n) => format!("Saved. {n}"),
            None => "Saved.".to_string(),
        };
        self.message.set_text(&text);
        self.message.remove_css_class("level-fail");
        self.update_hotkeys.set_visible(update_hotkeys);
    }

    pub fn show_failed(&self, message: &str) {
        self.message.set_text(message);
        self.message.add_css_class("level-fail");
    }

    /// The trade league list changed (it is downloaded with the price data): offer the new
    /// list and keep the league the form has.
    pub fn set_leagues(&self, leagues: Vec<String>) {
        if *self.leagues.borrow() == leagues {
            return;
        }
        let current = self.read().league;
        *self.leagues.borrow_mut() = leagues;
        let labels = state::league_labels(None, &self.leagues.borrow());
        let tail: Vec<&str> = labels[1..].iter().map(String::as_str).collect();
        self.league_model.splice(1, self.league_model.n_items() - 1, &tail);
        let (index, other) = match current {
            Some(l) => state::league_selection(&l, &self.leagues.borrow()),
            None => (self.leagues.borrow().len() + 1, String::new()),
        };
        self.league.set_selected(index as u32);
        self.league_other.set_text(&other);
        self.changed();
    }

    /// The league "auto" resolves to, for the first drop-down entry.
    pub fn set_auto_league(&self, league: Option<&str>) {
        let label = &state::league_labels(league, &[])[0];
        if self.league_model.string(0).as_deref() == Some(label.as_str()) {
            return;
        }
        let selected = self.league.selected();
        self.league_model.splice(0, 1, &[label.as_str()]);
        self.league.set_selected(selected);
    }
}
