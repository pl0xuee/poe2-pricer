//! The result card shared by the overlay and the fallback window: item header, spinner,
//! price summary, listings, notes, error/toast message, action buttons and the details
//! editor (stat filters + options + Search button).

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{glib, pango};

use super::logic::{self, ListingStatus, PlanEdits};
use crate::model::{Item, PriceResult, QueryPlan};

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
}

pub(crate) struct Card {
    pub root: gtk::Box,
    title: gtk::Label,
    header: gtk::Box,
    subtitle: gtk::Label,
    hero: gtk::Box,
    chips: gtk::Box,
    loading: gtk::Box,
    spinner: gtk::Spinner,
    message: gtk::Label,
    countdown: gtk::Label,
    result_box: gtk::Box,
    estimate: gtk::Label,
    range: gtk::Label,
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
    ilvl_entry: gtk::Entry,
    corrupted_btns: Vec<(Option<bool>, gtk::ToggleButton)>,
    status_btns: Vec<(ListingStatus, gtk::ToggleButton)>,
    search_btn: gtk::Button,
    edit_error: gtk::Label,
    state: RefCell<State>,
    countdown_gen: Cell<u64>,
    callbacks: CardCallbacks,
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
        header.append(&title);
        header.append(&subtitle);
        root.append(&header);

        let loading = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        let spinner = gtk::Spinner::new();
        loading.append(&spinner);
        loading.append(&label("Checking prices…", &["muted"]));
        root.append(&loading);

        let message = label("", &[]);
        root.append(&message);
        let countdown = label("", &["warning"]);
        root.append(&countdown);

        // Result summary.
        let result_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        let estimate = label("", &["estimate"]);
        estimate.set_wrap(false);
        let range = label("", &["range"]);
        range.set_wrap(false);
        range.set_valign(gtk::Align::Baseline);
        let hero = gtk::Box::new(gtk::Orientation::Horizontal, 10);
        hero.add_css_class("hero");
        hero.set_halign(gtk::Align::Center);
        hero.append(&estimate);
        hero.append(&range);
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
        scroller.set_max_content_height(320);
        scroller.set_child(Some(&filter_list));
        editor.append(&scroller);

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

        let card = Rc::new(Card {
            root,
            title,
            header,
            subtitle,
            hero,
            chips,
            loading,
            spinner,
            message,
            countdown,
            result_box,
            estimate,
            range,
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
            }),
            countdown_gen: Cell::new(0),
            callbacks,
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

    /// Widgets the display smoke test drives directly: (search button, filter min entries,
    /// filter checks, editor box, edit error label, details button).
    #[cfg(all(test, poe_pc_display_tests))]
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
        self.sync();
    }

    pub fn show_result(&self, item: &Item, plan: &QueryPlan, result: &PriceResult) {
        self.stop_countdown();
        let base = result.plan.clone().unwrap_or_else(|| plan.clone());
        {
            let mut st = self.state.borrow_mut();
            st.kind = CardKind::Result;
            st.item = Some(Box::new(item.clone()));
            st.trade_url = result.trade_url.clone();
            st.searching = false;
        }
        self.set_title(item);
        self.render_result(result);
        self.build_editor(&base);
        self.state.borrow_mut().plan = Some(base);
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
        self.message
            .set_visible(matches!(kind, CardKind::Error | CardKind::Toast));
        self.countdown
            .set_visible(kind == CardKind::Error && st.countdown);
        self.result_box.set_visible(kind == CardKind::Result);
        let details_btn = kind == CardKind::Result && !st.details && st.plan.is_some();
        let trade_btn = kind == CardKind::Result && st.trade_url.is_some();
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
    }

    fn render_result(&self, result: &PriceResult) {
        let estimate = match &result.estimate {
            Some(p) => logic::format_estimate(p),
            None if result.total_listed == Some(0) => "No listings found".to_string(),
            None => "No price estimate".to_string(),
        };
        self.estimate.set_text(&estimate);

        let range = logic::format_range(result.low.as_ref(), result.high.as_ref());
        self.range.set_text(range.as_deref().unwrap_or(""));
        self.range.set_visible(range.is_some());

        let mut meta: Vec<String> = Vec::new();
        if let Some(listed) = logic::format_listed(result.total_listed) {
            meta.push(listed);
        }
        meta.push(logic::source_name(result.source).to_string());
        self.meta.set_text(&meta.join(" · "));
        let _ = (&self.hero, &self.chips);

        self.low_conf.set_visible(logic::is_low_confidence(result));

        clear_box(&self.listings);
        let now = logic::now_unix();
        for l in result.listings.iter().take(logic::MAX_LISTINGS) {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
            row.add_css_class("listing");
            let price = label(&logic::format_price(&l.price), &["listing-price"]);
            price.set_wrap(false);
            row.append(&price);
            if let Some(n) = logic::format_normalized(&l.price, l.normalized.as_ref()) {
                let n = label(&n, &["muted"]);
                n.set_wrap(false);
                row.append(&n);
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
        self.state.borrow_mut().rows = rows;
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
