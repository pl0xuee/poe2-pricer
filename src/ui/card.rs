//! The result card shared by the overlay and the fallback window: item header, spinner,
//! price summary, listings, notes, error/toast message, action buttons and the details
//! editor (stat filters + options + Search button).

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{glib, pango};

use super::logic::{self, ListingStatus, PlanEdits};
use crate::model::{Item, PriceResult, QueryPlan};

const LOADING_TEXT: &str = "Divining the price…";
const SLOW_LOADING_TEXT: &str = "Waiting for the trade site…";
/// Show [`SLOW_LOADING_TEXT`] when the spinner has run this long.
const SLOW_HINT_AFTER: Duration = Duration::from_secs(3);

/// What the card is currently showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardKind {
    Empty,
    Loading,
    Result,
    Error,
    Toast,
}

/// Actions the card cannot perform itself; the owner (overlay or window) decides.
pub(crate) struct CardCallbacks {
    /// "Details" button clicked.
    pub on_details: Box<dyn Fn(&Card)>,
    /// "Open trade site" clicked with the result's trade URL.
    pub on_open_url: Box<dyn Fn(String)>,
    /// "Search" clicked with a valid edited plan.
    pub on_search: Box<dyn Fn(Box<Item>, Box<QueryPlan>)>,
}

struct FilterRow {
    check: gtk::CheckButton,
    entry: gtk::Entry,
}

struct State {
    kind: CardKind,
    item: Option<Box<Item>>,
    /// Base plan for the editor (the plan actually used by the last result).
    plan: Option<QueryPlan>,
    trade_url: Option<String>,
    rows: Vec<FilterRow>,
    /// A details-view search was sent and no Result/Error has arrived yet.
    searching: bool,
    /// Editor shown.
    details: bool,
    /// Rate-limit countdown running.
    countdown: bool,
    /// Matches required, as set by the user with the spin button; None = automatic rule.
    count_override: Option<u32>,
    /// Value tier class of the shown result (see `logic::value_tier`).
    tier: Option<&'static str>,
}

pub(crate) struct Card {
    pub root: gtk::Box,
    title: gtk::Label,
    header: gtk::Box,
    subtitle: gtk::Label,
    hero: gtk::Box,
    tags: gtk::Box,
    chips: gtk::Box,
    loading: gtk::Box,
    loading_text: gtk::Label,
    /// Bumped whenever the spinner starts or stops; the "slow" hint only applies to the
    /// loading phase it was armed for.
    loading_gen: Rc<Cell<u64>>,
    was_loading: Cell<bool>,
    spinner: gtk::Spinner,
    message: gtk::Label,
    countdown: gtk::Label,
    result_box: gtk::Box,
    meta: gtk::Label,
    low_conf: gtk::Label,
    listings: gtk::Box,
    notes: gtk::Box,
    actions: gtk::Box,
    details_btn: gtk::Button,
    trade_btn: gtk::Button,
    editor: gtk::Box,
    filter_scroller: gtk::ScrolledWindow,
    filter_list: gtk::Box,
    count_label: gtk::Label,
    count_spin: gtk::SpinButton,
    /// The spin button is being set from code: don't take it as a user choice.
    count_syncing: Cell<bool>,
    ilvl_entry: gtk::Entry,
    corrupted_btns: Vec<(Option<bool>, gtk::ToggleButton)>,
    status_btns: Vec<(ListingStatus, gtk::ToggleButton)>,
    search_btn: gtk::Button,
    edit_error: gtk::Label,
    state: RefCell<State>,
    countdown_gen: Cell<u64>,
    callbacks: CardCallbacks,
    /// Self reference for signal handlers of widgets built later (editor rows).
    this: Weak<Card>,
}

fn label(text: &str, classes: &[&str]) -> gtk::Label {
    let l = gtk::Label::new(Some(text));
    l.set_xalign(0.0);
    l.set_wrap(true);
    l.set_wrap_mode(pango::WrapMode::WordChar);
    for c in classes {
        l.add_css_class(c);
    }
    l
}

/// Decorative divider: line, diamond, line.
fn ornament() -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    b.add_css_class("ornament");
    let left = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    left.add_css_class("ornament-line");
    left.add_css_class("left");
    left.set_hexpand(true);
    left.set_valign(gtk::Align::Center);
    let gem = gtk::Label::new(Some("\u{25C6}"));
    gem.add_css_class("ornament-gem");
    let right = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    right.add_css_class("ornament-line");
    right.add_css_class("right");
    right.set_hexpand(true);
    right.set_valign(gtk::Align::Center);
    b.append(&left);
    b.append(&gem);
    b.append(&right);
    b
}

/// The currency as an icon when it is cached (see `crate::icons`), else its short name.
fn currency_widget(currency: &str, px: i32, classes: &[&str]) -> gtk::Widget {
    match crate::icons::cached(currency) {
        Some(path) => {
            let img = gtk::Image::from_file(&path);
            img.set_pixel_size(px);
            img.add_css_class("currency-icon");
            img.set_valign(gtk::Align::Center);
            img.set_tooltip_text(Some(logic::currency_short(currency)));
            img.upcast()
        }
        None => {
            let l = label(logic::currency_short(currency), classes);
            l.set_wrap(false);
            l.upcast()
        }
    }
}

/// "12 [icon]": an amount followed by its currency.
fn price_widget(amount: &str, currency: &str, px: i32, classes: &[&str]) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    b.add_css_class("price");
    b.set_valign(gtk::Align::Center);
    let a = label(amount, classes);
    a.set_wrap(false);
    b.append(&a);
    b.append(&currency_widget(currency, px, classes));
    b
}

/// "12 [icon] Exalted Orb": a price with the currency's full name after the icon.
fn named_price_widget(amount: &str, currency: &str, px: i32, classes: &[&str]) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    b.add_css_class("price");
    b.set_valign(gtk::Align::Center);
    let a = label(amount, classes);
    a.set_wrap(false);
    b.append(&a);
    if crate::icons::cached(currency).is_some() {
        b.append(&currency_widget(currency, px, classes));
    }
    let name = label(logic::currency_name(currency), &["currency-name"]);
    name.set_wrap(false);
    name.set_valign(gtk::Align::Center);
    b.append(&name);
    b
}

fn clear_box(b: &gtk::Box) {
    while let Some(child) = b.first_child() {
        b.remove(&child);
    }
}

/// A row of grouped toggle buttons acting like radio buttons.
fn toggle_group<T: Copy>(choices: &[(T, &str)]) -> (gtk::Box, Vec<(T, gtk::ToggleButton)>) {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.add_css_class("linked");
    let mut out: Vec<(T, gtk::ToggleButton)> = Vec::new();
    for (value, text) in choices {
        let b = gtk::ToggleButton::with_label(text);
        if let Some((_, first)) = out.first() {
            b.set_group(Some(first));
        }
        row.append(&b);
        out.push((*value, b));
    }
    (row, out)
}

fn option_row(title: &str, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    let l = label(title, &["muted"]);
    // Short fixed captions: never break them mid-word to make room for the control.
    l.set_wrap(false);
    l.set_hexpand(true);
    l.set_valign(gtk::Align::Center);
    row.append(&l);
    row.append(control);
    row
}

impl Card {
    pub fn new(callbacks: CardCallbacks) -> Rc<Card> {
        let root = gtk::Box::new(gtk::Orientation::Vertical, 6);
        root.add_css_class("poe-card");

        // Tooltip-style header band, tinted by rarity.
        let header = gtk::Box::new(gtk::Orientation::Vertical, 0);
        header.add_css_class("card-header");
        let title = label("", &["title"]);
        title.set_xalign(0.5);
        title.set_justify(gtk::Justification::Center);
        let subtitle = label("", &["subtitle"]);
        subtitle.set_xalign(0.5);
        subtitle.set_justify(gtk::Justification::Center);
        let tags = gtk::Box::new(gtk::Orientation::Horizontal, 0);
        tags.add_css_class("item-tags");
        tags.set_halign(gtk::Align::Center);
        header.append(&title);
        header.append(&subtitle);
        header.append(&tags);
        root.append(&header);

        let loading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let spinner = gtk::Spinner::new();
        loading.add_css_class("loading");
        loading.set_halign(gtk::Align::Center);
        loading.append(&spinner);
        let loading_text = label(LOADING_TEXT, &["loading-text"]);
        loading_text.set_wrap(false);
        loading.append(&loading_text);
        root.append(&loading);

        let message = label("", &[]);
        root.append(&message);
        let countdown = label("", &["warning"]);
        root.append(&countdown);

        // Result summary.
        let result_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        // Rebuilt by render_result: estimate with its currency icon, then the range.
        let hero = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        hero.add_css_class("hero");
        hero.set_halign(gtk::Align::Center);
        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        chips.add_css_class("chips");
        chips.set_halign(gtk::Align::Center);
        let meta = label("", &["chip"]);
        meta.set_wrap(false);
        let low_conf = label("Low confidence", &["chip", "chip-warn"]);
        low_conf.set_wrap(false);
        chips.append(&meta);
        chips.append(&low_conf);
        let listings = gtk::Box::new(gtk::Orientation::Vertical, 2);
        listings.add_css_class("listings");
        let notes = gtk::Box::new(gtk::Orientation::Vertical, 2);
        result_box.append(&ornament());
        result_box.append(&hero);
        result_box.append(&chips);
        result_box.append(&ornament());
        result_box.append(&listings);
        result_box.append(&notes);
        root.append(&result_box);

        // Details editor.
        let editor = gtk::Box::new(gtk::Orientation::Vertical, 6);
        editor.append(&gtk::Separator::new(gtk::Orientation::Horizontal));
        editor.append(&label("Search filters", &["editor-heading"]));
        let filter_list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        let scroller = gtk::ScrolledWindow::new();
        scroller.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroller.set_propagate_natural_height(true);
        scroller.set_max_content_height(logic::FILTER_LIST_MAX_H);
        scroller.set_child(Some(&filter_list));
        editor.append(&scroller);

        // How many of the checked mods must match (the trade "count" group).
        let count_label = label("", &["muted", "small"]);
        count_label.set_hexpand(true);
        count_label.set_valign(gtk::Align::Center);
        let count_spin = gtk::SpinButton::with_range(1.0, 1.0, 1.0);
        count_spin.set_digits(0);
        count_spin.set_numeric(true);
        count_spin.set_valign(gtk::Align::Center);
        count_spin.set_tooltip_text(Some("Checked mods that must match"));
        let count_row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        count_row.append(&count_label);
        count_row.append(&count_spin);
        editor.append(&count_row);

        let ilvl_entry = gtk::Entry::new();
        ilvl_entry.set_width_chars(4);
        ilvl_entry.set_max_width_chars(4);
        ilvl_entry.set_input_purpose(gtk::InputPurpose::Digits);
        ilvl_entry.set_placeholder_text(Some("any"));
        editor.append(&option_row("Item level at least", &ilvl_entry));

        let (corrupted_row, corrupted_btns) = toggle_group(&logic::CORRUPTED_CHOICES);
        editor.append(&option_row("Corrupted", &corrupted_row));

        let status_choices: Vec<(ListingStatus, &str)> =
            ListingStatus::ALL.iter().map(|s| (*s, s.label())).collect();
        let (status_row, status_btns) = toggle_group(&status_choices);
        editor.append(&option_row("Listed", &status_row));

        let edit_error = label("", &["error-text", "small"]);
        editor.append(&edit_error);

        let search_btn = gtk::Button::with_label("Search");
        search_btn.add_css_class("suggested-action");
        search_btn.set_halign(gtk::Align::End);
        editor.append(&search_btn);
        root.append(&editor);

        // Actions.
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.set_halign(gtk::Align::End);
        let details_btn = gtk::Button::with_label("Details");
        let trade_btn = gtk::Button::with_label("Open trade site");
        actions.append(&details_btn);
        actions.append(&trade_btn);
        root.append(&actions);

        let card = Rc::new_cyclic(|this: &Weak<Card>| Card {
            root,
            title,
            header,
            subtitle,
            hero,
            tags,
            chips,
            loading,
            loading_text,
            loading_gen: Rc::new(Cell::new(0)),
            was_loading: Cell::new(false),
            spinner,
            message,
            countdown,
            result_box,
            meta,
            low_conf,
            listings,
            notes,
            actions,
            details_btn,
            trade_btn,
            editor,
            filter_scroller: scroller,
            filter_list,
            count_label,
            count_spin,
            count_syncing: Cell::new(false),
            ilvl_entry,
            corrupted_btns,
            status_btns,
            search_btn,
            edit_error,
            state: RefCell::new(State {
                kind: CardKind::Empty,
                item: None,
                plan: None,
                trade_url: None,
                rows: Vec::new(),
                searching: false,
                details: false,
                countdown: false,
                count_override: None,
                tier: None,
            }),
            countdown_gen: Cell::new(0),
            callbacks,
            this: this.clone(),
        });

        let weak = Rc::downgrade(&card);
        card.details_btn.connect_clicked(move |_| {
            if let Some(card) = weak.upgrade() {
                (card.callbacks.on_details)(&card);
            }
        });
        let weak = Rc::downgrade(&card);
        card.trade_btn.connect_clicked(move |_| {
            if let Some(card) = weak.upgrade() {
                let url = card.state.borrow().trade_url.clone();
                if let Some(url) = url {
                    (card.callbacks.on_open_url)(url);
                }
            }
        });
        let weak = Rc::downgrade(&card);
        card.search_btn.connect_clicked(move |_| {
            if let Some(card) = weak.upgrade() {
                card.on_search_clicked();
            }
        });
        // Enter in the item level entry searches, like the filter min entries.
        card.ilvl_entry
            .connect_activate(card.search_on_activate());
        let weak = Rc::downgrade(&card);
        card.count_spin.connect_value_changed(move |spin| {
            if let Some(card) = weak.upgrade()
                && !card.count_syncing.get()
            {
                let n = u32::try_from(spin.value_as_int()).unwrap_or(1);
                card.state.borrow_mut().count_override = Some(n);
                card.update_count();
            }
        });

        card.sync();
        card
    }

    /// Whether the filter list scrolls by itself (overlay) or grows to its full height so
    /// an enclosing ScrolledWindow scrolls the whole card (paste window).
    pub fn set_filters_scroll(&self, own_scroll: bool) {
        let v = if own_scroll {
            gtk::PolicyType::Automatic
        } else {
            gtk::PolicyType::Never
        };
        self.filter_scroller.set_policy(gtk::PolicyType::Never, v);
    }

    pub fn kind(&self) -> CardKind {
        self.state.borrow().kind
    }

    /// A price (loading) or a details-view search is outstanding.
    pub fn is_pending(&self) -> bool {
        let st = self.state.borrow();
        st.kind == CardKind::Loading || (st.searching && st.kind != CardKind::Toast)
    }

    /// Cap the filter list height (logical px), e.g. to fit a small monitor.
    pub fn set_filter_max_height(&self, px: i32) {
        if self.filter_scroller.max_content_height() != px {
            self.filter_scroller.set_max_content_height(px);
        }
    }

    /// Height the filter list currently takes in a card `card_w` wide.
    pub fn filter_list_height(&self, card_w: i32) -> i32 {
        // Card padding + border (style.css): 2 * (14 + 1).
        let (min, nat, _, _) = self
            .filter_scroller
            .measure(gtk::Orientation::Vertical, (card_w - 30).max(1));
        nat.max(min)
    }

    /// Handler for `activate` (Enter) on editor entries: run the search.
    fn search_on_activate(&self) -> impl Fn(&gtk::Entry) + 'static {
        let weak = self.this.clone();
        move |_| {
            if let Some(card) = weak.upgrade() {
                card.on_search_clicked();
            }
        }
    }

    /// Count widgets for the display smoke test: (rule label, spin button).
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_count_widgets(&self) -> (gtk::Label, gtk::SpinButton) {
        (self.count_label.clone(), self.count_spin.clone())
    }

    /// Listing rows for the display smoke test.
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_listings(&self) -> gtk::Box {
        self.listings.clone()
    }

    /// Item level entry for the display smoke test.
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_ilvl_entry(&self) -> gtk::Entry {
        self.ilvl_entry.clone()
    }

    /// "Open trade site" button for the display smoke test.
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_trade_button(&self) -> gtk::Button {
        self.trade_btn.clone()
    }

    /// Widgets the display smoke test drives directly: (search button, filter min entries,
    /// filter checks, editor box, edit error label, details button).
    #[cfg(all(test, poe2_pricer_display_tests))]
    #[allow(clippy::type_complexity)]
    pub(super) fn test_widgets(
        &self,
    ) -> (
        gtk::Button,
        Vec<gtk::Entry>,
        Vec<gtk::CheckButton>,
        gtk::Box,
        gtk::Label,
        gtk::Button,
    ) {
        let st = self.state.borrow();
        (
            self.search_btn.clone(),
            st.rows.iter().map(|r| r.entry.clone()).collect(),
            st.rows.iter().map(|r| r.check.clone()).collect(),
            self.editor.clone(),
            self.edit_error.clone(),
            self.details_btn.clone(),
        )
    }

    /// True when the editor can be shown (a result with a plan is loaded).
    pub fn has_plan(&self) -> bool {
        self.state.borrow().plan.is_some()
    }

    /// Same item as the one on the card (compared by its copied text).
    pub fn is_same_item(&self, item: &Item) -> bool {
        self.state
            .borrow()
            .item
            .as_ref()
            .is_some_and(|i| i.raw == item.raw)
    }

    fn set_title(&self, item: &Item) {
        // Two lines like the in-game tooltip: name over base for rares/uniques.
        let (top, sub) = match &item.name {
            Some(n) => (n.clone(), item.base_type.clone()),
            None => (item.base_type.clone(), String::new()),
        };
        self.title.set_text(&top);
        let mut extra: Vec<String> = Vec::new();
        if !sub.is_empty() {
            extra.push(sub);
        }
        self.subtitle.set_text(&extra.join(" "));
        self.subtitle.set_visible(!extra.is_empty());
        for c in logic::RARITY_CLASSES {
            self.title.remove_css_class(c);
            self.subtitle.remove_css_class(c);
            self.header.remove_css_class(c);
        }
        let rc = logic::rarity_class(item.rarity);
        self.title.add_css_class(rc);
        self.subtitle.add_css_class(rc);
        self.header.add_css_class(rc);

        clear_box(&self.tags);
        let tags = logic::item_tags(item);
        for (i, (text, class)) in tags.iter().enumerate() {
            if i > 0 {
                let sep = label("◆", &["tag-sep"]);
                sep.set_wrap(false);
                self.tags.append(&sep);
            }
            let t = label(text, &["item-tag", class]);
            t.set_wrap(false);
            self.tags.append(&t);
        }
        self.tags.set_visible(!tags.is_empty());
    }

    fn stop_countdown(&self) {
        self.countdown_gen
            .set(self.countdown_gen.get().wrapping_add(1));
        self.state.borrow_mut().countdown = false;
    }

    /// Item parsed, price pending. A different item drops the previous plan and editor; the
    /// same item (details re-search) keeps them.
    pub fn show_loading(&self, item: &Item) {
        self.stop_countdown();
        let same = self.is_same_item(item);
        {
            let mut st = self.state.borrow_mut();
            st.kind = CardKind::Loading;
            st.item = Some(Box::new(item.clone()));
            st.trade_url = None;
            if !same {
                st.plan = None;
                st.rows.clear();
                st.details = false;
                st.searching = false;
            }
        }
        if !same {
            clear_box(&self.filter_list);
            self.reset_search_button();
        }
        self.set_title(item);
        // A new check always restarts the "slow" hint, even if the card was already loading.
        self.was_loading.set(false);
        self.sync();
    }

    pub fn show_result(&self, item: &Item, plan: &QueryPlan, result: &PriceResult) {
        self.stop_countdown();
        let base = result.plan.clone().unwrap_or_else(|| plan.clone());
        // Re-checking the same item with the editor open (not a search from the editor):
        // keep the user's edits instead of rebuilding the editor from the default plan.
        let keep_editor = {
            let st = self.state.borrow();
            st.details && !st.searching && !st.rows.is_empty() && self.is_same_item(item)
        };
        {
            let mut st = self.state.borrow_mut();
            st.kind = CardKind::Result;
            st.item = Some(Box::new(item.clone()));
            st.trade_url = result.trade_url.clone();
            st.searching = false;
        }
        self.set_title(item);
        self.render_result(result);
        if !keep_editor {
            self.state.borrow_mut().plan = Some(base.clone());
            self.build_editor(&base);
        }
        self.reset_search_button();
        self.sync();
    }

    pub fn show_error(self: &Rc<Self>, message: &str, retry_after_s: Option<u64>) {
        self.stop_countdown();
        {
            let mut st = self.state.borrow_mut();
            st.kind = CardKind::Error;
            st.searching = false;
        }
        self.message.set_text(message);
        self.message.add_css_class("error-text");
        self.reset_search_button();
        if let Some(secs) = retry_after_s {
            self.start_countdown(secs);
        }
        self.sync();
    }

    pub fn show_toast(&self, message: &str) {
        self.stop_countdown();
        {
            let mut st = self.state.borrow_mut();
            st.kind = CardKind::Toast;
            st.details = false;
        }
        self.message.set_text(message);
        self.message.remove_css_class("error-text");
        self.sync();
    }

    /// Show or hide the editor. Returns false (and does nothing) when asked to show it
    /// without a plan.
    pub fn set_details(&self, on: bool) -> bool {
        {
            let mut st = self.state.borrow_mut();
            if on && st.plan.is_none() {
                return false;
            }
            st.details = on;
        }
        self.sync();
        true
    }

    fn reset_search_button(&self) {
        let searching = self.state.borrow().searching;
        self.search_btn.set_sensitive(!searching);
        self.search_btn
            .set_label(if searching { "Searching…" } else { "Search" });
    }

    fn start_countdown(self: &Rc<Self>, secs: u64) {
        let generation = self.countdown_gen.get().wrapping_add(1);
        self.countdown_gen.set(generation);
        self.state.borrow_mut().countdown = true;
        let deadline = Instant::now() + Duration::from_secs(secs);
        self.countdown.set_text(&logic::format_retry(secs));
        let weak = Rc::downgrade(self);
        glib::timeout_add_local(Duration::from_millis(250), move || {
            let Some(card) = weak.upgrade() else {
                return glib::ControlFlow::Break;
            };
            if card.countdown_gen.get() != generation {
                return glib::ControlFlow::Break;
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let secs = left.as_secs() + u64::from(left.subsec_nanos() > 0);
            card.countdown.set_text(&logic::format_retry(secs));
            if secs == 0 {
                glib::ControlFlow::Break
            } else {
                glib::ControlFlow::Continue
            }
        });
    }

    /// Apply widget visibility from the state.
    fn sync(&self) {
        let st = self.state.borrow();
        let kind = st.kind;
        let loading = kind == CardKind::Loading || (st.searching && kind != CardKind::Toast);
        self.header
            .set_visible(kind != CardKind::Toast && st.item.is_some());
        self.loading.set_visible(loading);
        self.spinner.set_spinning(loading);
        if loading != self.was_loading.replace(loading) {
            let generation = self.loading_gen.get().wrapping_add(1);
            self.loading_gen.set(generation);
            if loading {
                // Still spinning after a few seconds: usually the trade site's rate limit
                // (short waits are slept through), so say so.
                self.loading_text.set_text(LOADING_TEXT);
                let (gen_cell, text) = (self.loading_gen.clone(), self.loading_text.clone());
                glib::timeout_add_local_once(SLOW_HINT_AFTER, move || {
                    if gen_cell.get() == generation {
                        text.set_text(SLOW_LOADING_TEXT);
                    }
                });
            }
        }
        self.message
            .set_visible(matches!(kind, CardKind::Error | CardKind::Toast));
        self.countdown
            .set_visible(kind == CardKind::Error && st.countdown);
        self.result_box.set_visible(kind == CardKind::Result);
        let details_btn = kind == CardKind::Result && !st.details && st.plan.is_some();
        let trade_btn = kind == CardKind::Result && !st.searching && st.trade_url.is_some();
        self.details_btn.set_visible(details_btn);
        self.trade_btn.set_visible(trade_btn);
        self.actions.set_visible(details_btn || trade_btn);
        self.editor
            .set_visible(st.details && st.plan.is_some() && kind != CardKind::Toast);
        if kind == CardKind::Toast {
            self.root.add_css_class("toast");
        } else {
            self.root.remove_css_class("toast");
        }
        let tier = if kind == CardKind::Result { st.tier } else { None };
        for c in logic::TIER_CLASSES {
            if Some(c) != tier {
                self.root.remove_css_class(c);
            }
        }
        if let Some(c) = tier {
            self.root.add_css_class(c);
        }
    }

    fn render_result(&self, result: &PriceResult) {
        clear_box(&self.hero);
        match &result.estimate {
            Some(p) => {
                let amount = format!("~{}", logic::format_amount(p.amount));
                self.hero.append(&named_price_widget(&amount, &p.currency, 34, &["estimate"]));
            }
            None => {
                let text = if result.total_listed == Some(0) {
                    "No listings found"
                } else {
                    "No price estimate"
                };
                self.hero.append(&label(text, &["estimate", "estimate-none"]));
            }
        }
        // Range only when it adds something (format_range is None when both ends match).
        if logic::format_range(result.low.as_ref(), result.high.as_ref()).is_some()
            && let (Some(lo), Some(hi)) = (&result.low, &result.high)
        {
            let range = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            range.add_css_class("range-box");
            range.set_valign(gtk::Align::Center);
            if lo.currency == hi.currency {
                let text = format!(
                    "{}–{}",
                    logic::format_amount(lo.amount),
                    logic::format_amount(hi.amount)
                );
                range.append(&price_widget(&text, &lo.currency, 16, &["range"]));
            } else {
                let lo_text = logic::format_amount(lo.amount);
                let hi_text = logic::format_amount(hi.amount);
                range.append(&price_widget(&lo_text, &lo.currency, 16, &["range"]));
                range.append(&label("–", &["range"]));
                range.append(&price_widget(&hi_text, &hi.currency, 16, &["range"]));
            }
            self.hero.append(&range);
        }
        self.state.borrow_mut().tier = logic::value_tier(result.estimate.as_ref());

        let mut meta: Vec<String> = Vec::new();
        if let Some(listed) = logic::format_listed(result.total_listed) {
            meta.push(listed);
        }
        meta.push(logic::source_name(result.source).to_string());
        self.meta.set_text(&meta.join(" · "));
        let _ = &self.chips;

        self.low_conf.set_visible(logic::is_low_confidence(result));

        clear_box(&self.listings);
        let now = logic::now_unix();
        for l in result.listings.iter().take(logic::MAX_LISTINGS) {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("listing");
            let outlier = logic::is_outlier(l, result.low.as_ref());
            if outlier {
                row.add_css_class("outlier");
                row.set_tooltip_text(Some("Not in the estimate: suspiciously cheap"));
            }
            let amount = logic::format_amount(l.price.amount);
            row.append(&named_price_widget(&amount, &l.price.currency, 18, &["listing-price"]));
            if let Some(n) = l.normalized.as_ref().filter(|n| n.currency != l.price.currency) {
                let amount = format!("≈{}", logic::format_amount(n.amount));
                row.append(&price_widget(&amount, &n.currency, 14, &["muted"]));
            }
            if outlier {
                let tag = label("ignored", &["muted", "small", "outlier-tag"]);
                tag.set_wrap(false);
                row.append(&tag);
            }
            let age = label(
                &logic::listing_age(l.indexed.as_deref(), now).unwrap_or_default(),
                &["muted"],
            );
            age.set_wrap(false);
            age.set_hexpand(true);
            age.set_xalign(1.0);
            row.append(&age);
            self.listings.append(&row);
        }
        self.listings.set_visible(!result.listings.is_empty());

        clear_box(&self.notes);
        for note in &result.notes {
            self.notes.append(&label(note, &["muted", "small"]));
        }
        self.notes.set_visible(!result.notes.is_empty());
    }

    /// Rebuild the editor widgets from `plan`.
    fn build_editor(&self, plan: &QueryPlan) {
        clear_box(&self.filter_list);
        let edits = logic::edits_from_plan(plan);
        let mut rows = Vec::with_capacity(plan.filters.len());
        for (f, e) in plan.filters.iter().zip(&edits.filters) {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.add_css_class("filter-row");
            if f.is_property() {
                row.add_css_class("property-row");
            }
            let check = gtk::CheckButton::new();
            check.set_active(e.enabled);
            check.set_valign(gtk::Align::Center);
            let entry = gtk::Entry::new();
            entry.set_width_chars(5);
            entry.set_max_width_chars(7);
            entry.set_placeholder_text(Some("min"));
            entry.set_input_purpose(gtk::InputPurpose::Number);
            entry.set_text(&e.min_text);
            entry.set_valign(gtk::Align::Center);
            entry.connect_activate(self.search_on_activate());
            let weak = self.this.clone();
            check.connect_toggled(move |_| {
                if let Some(card) = weak.upgrade() {
                    // A different set of mods: back to the automatic count for it.
                    card.state.borrow_mut().count_override = None;
                    card.update_count();
                }
            });
            let text = match f.max {
                Some(max) => format!("{} (max {})", f.label, logic::format_min(Some(max))),
                None => f.label.clone(),
            };
            let l = label(&text, &[]);
            l.set_hexpand(true);
            l.set_valign(gtk::Align::Center);
            row.append(&check);
            row.append(&entry);
            row.append(&l);
            self.filter_list.append(&row);
            rows.push(FilterRow { check, entry });
        }
        if plan.filters.is_empty() {
            self.filter_list
                .append(&label("No stat filters for this item", &["muted", "small"]));
        }
        self.ilvl_entry.set_text(&edits.item_level_text);
        self.ilvl_entry.remove_css_class("error");
        for (value, b) in &self.corrupted_btns {
            if *value == edits.corrupted {
                b.set_active(true);
            }
        }
        for (value, b) in &self.status_btns {
            if *value == edits.listing_status {
                b.set_active(true);
            }
        }
        self.edit_error.set_visible(false);
        {
            let mut st = self.state.borrow_mut();
            st.rows = rows;
            st.count_override = None;
        }
        self.update_count();
    }

    /// Show the count rule for the checked mods (same function the search uses) and set the
    /// spin button to it.
    fn update_count(&self) {
        let (count, enabled) = {
            let st = self.state.borrow();
            let Some(base) = st.plan.as_ref() else {
                return;
            };
            let edits = self.collect_edits(&st);
            let count = logic::effective_count(base, &edits);
            (count, logic::enabled_count(base, &edits))
        };
        self.count_label
            .set_text(&logic::count_rule_text(count, enabled));
        self.count_syncing.set(true);
        let m = f64::from(enabled.max(1));
        self.count_spin.set_range(1.0, m);
        self.count_spin
            .set_value(f64::from(count.unwrap_or(enabled).clamp(1, enabled.max(1))));
        self.count_syncing.set(false);
        self.count_spin.set_visible(enabled >= 2);
    }

    /// Read the editor widgets.
    fn collect_edits(&self, st: &State) -> PlanEdits {
        let filters = st
            .rows
            .iter()
            .map(|r| logic::FilterEdit {
                enabled: r.check.is_active(),
                min_text: r.entry.text().to_string(),
            })
            .collect();
        let corrupted = self
            .corrupted_btns
            .iter()
            .find(|(_, b)| b.is_active())
            .map(|(v, _)| *v)
            .unwrap_or(None);
        let listing_status = self
            .status_btns
            .iter()
            .find(|(_, b)| b.is_active())
            .map(|(v, _)| *v)
            .unwrap_or(ListingStatus::Online);
        PlanEdits {
            filters,
            item_level_text: self.ilvl_entry.text().to_string(),
            corrupted,
            listing_status,
            count_override: st.count_override,
        }
    }

    fn on_search_clicked(&self) {
        let (item, base, edits) = {
            let st = self.state.borrow();
            if st.searching {
                return;
            }
            let (Some(item), Some(base)) = (st.item.clone(), st.plan.clone()) else {
                return;
            };
            (item, base, self.collect_edits(&st))
        };
        {
            let st = self.state.borrow();
            for r in &st.rows {
                r.entry.remove_css_class("error");
            }
        }
        self.ilvl_entry.remove_css_class("error");

        let plan = match logic::apply_edits(&base, &edits) {
            Ok(plan) => plan,
            Err(e) => {
                if let logic::EditError::InvalidMin(bad) = &e {
                    let st = self.state.borrow();
                    for i in bad {
                        if let Some(r) = st.rows.get(*i) {
                            r.entry.add_css_class("error");
                        }
                    }
                }
                if e == logic::EditError::InvalidItemLevel {
                    self.ilvl_entry.add_css_class("error");
                }
                self.edit_error.set_text(&e.to_string());
                self.edit_error.set_visible(true);
                return;
            }
        };
        self.edit_error.set_visible(false);
        self.state.borrow_mut().searching = true;
        self.reset_search_button();
        self.sync();
        (self.callbacks.on_search)(item, Box::new(plan));
    }
}
