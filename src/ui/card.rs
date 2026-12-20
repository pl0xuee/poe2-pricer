//! The result card shared by the overlay and the fallback window: item header, spinner,
//! price summary, listings, notes, error/toast message, action buttons and the details
//! editor (stat filters + options), with Search in the footer.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, glib, pango};

use super::logic::{self, BaseChoice, Field, ItemState, Level, ListingStatus, PlanEdits};
use crate::model::{ErrorKind, Item, Listing, Note, PriceResult, QueryPlan, StatFilter, Trend};

const LOADING_TEXT: &str = "Divining the price…";
const SLOW_LOADING_TEXT: &str = "Waiting for the trade site…";
/// Show [`SLOW_LOADING_TEXT`] when the spinner has run this long.
const SLOW_HINT_AFTER: Duration = Duration::from_secs(3);
/// Sparkline size (logical px).
const SPARK_W: i32 = 72;
const SPARK_H: i32 = 18;

/// What the card is currently showing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CardKind {
    Empty,
    Loading,
    Result,
    Error,
    Toast,
}

pub(crate) type RetryFn = dyn Fn(&Item, Option<&QueryPlan>);

/// Actions the card cannot perform itself; the owner (overlay or window) decides.
pub(crate) struct CardCallbacks {
    /// "Details" button clicked.
    pub on_details: Box<dyn Fn(&Card)>,
    /// "Open trade site" clicked with the result's trade URL.
    pub on_open_url: Box<dyn Fn(String)>,
    /// "Open trade site" clicked with edited filters: the plan to open instead.
    pub on_open_search: Box<dyn Fn(Box<QueryPlan>)>,
    /// "Search" clicked with a valid edited plan.
    pub on_search: Box<dyn Fn(Box<Item>, Box<QueryPlan>)>,
    /// "Retry" clicked on an error, with the shown item and the plan of its last result.
    pub on_retry: Box<RetryFn>,
}

thread_local! {
    /// Currency icons loaded so far, by currency id.
    static TEXTURES: RefCell<HashMap<String, gdk::Texture>> = RefCell::default();
}

/// The icon of a currency, once it is in the icon cache (see `crate::icons`).
fn currency_texture(id: &str) -> Option<gdk::Texture> {
    TEXTURES.with_borrow_mut(|cache| {
        if let Some(t) = cache.get(id) {
            return Some(t.clone());
        }
        let path = crate::icons::cached(id)?;
        match gdk::Texture::from_file(&gtk::gio::File::for_path(&path)) {
            Ok(t) => {
                cache.insert(id.to_string(), t.clone());
                Some(t)
            }
            Err(e) => {
                tracing::debug!(path = %path.display(), "currency icon not loaded: {e}");
                None
            }
        }
    })
}

/// One stat filter row of the editor.
struct FilterRow {
    check: gtk::CheckButton,
    min: gtk::Entry,
    max: gtk::Entry,
}

/// Any/Yes/No toggle group: the value each button stands for.
type TriButtons = Vec<(Option<bool>, gtk::ToggleButton)>;

/// Editor widgets built for the current plan.
#[derive(Default)]
struct Editor {
    rows: Vec<FilterRow>,
    map_rows: Vec<FilterRow>,
    levels: Vec<(Level, gtk::Entry)>,
    item_level_check: Option<gtk::CheckButton>,
    /// The base switch and its "Any <category>" button.
    base: Option<(BaseChoice, gtk::ToggleButton)>,
    states: Vec<(ItemState, TriButtons)>,
}

impl Editor {
    fn entries(&self) -> impl Iterator<Item = &gtk::Entry> {
        self.rows
            .iter()
            .chain(&self.map_rows)
            .flat_map(|r| [&r.min, &r.max])
            .chain(self.levels.iter().map(|(_, e)| e))
    }

    fn field_entry(&self, field: Field) -> Option<&gtk::Entry> {
        match field {
            Field::Min(i) => self.rows.get(i).map(|r| &r.min),
            Field::Max(i) => self.rows.get(i).map(|r| &r.max),
            Field::MapMin(i) => self.map_rows.get(i).map(|r| &r.min),
            Field::MapMax(i) => self.map_rows.get(i).map(|r| &r.max),
            Field::Level(l) => self.levels.iter().find(|(x, _)| *x == l).map(|(_, e)| e),
        }
    }
}

struct State {
    kind: CardKind,
    item: Option<Box<Item>>,
    /// Base plan for the editor (the plan actually used by the last result).
    plan: Option<QueryPlan>,
    /// The shown result, redrawn when currency icons arrive.
    result: Option<PriceResult>,
    trade_url: Option<String>,
    editor: Editor,
    /// A search or retry was sent and no Result/Error has arrived yet.
    searching: bool,
    /// Editor shown.
    details: bool,
    /// Rate-limit countdown running.
    countdown: bool,
    /// Seconds Search and Retry stay locked by the rate limit.
    lock_s: u64,
    /// The shown error may go away when the check runs again.
    retryable: bool,
    /// Matches required, as set by the user with the spin button; None = automatic rule.
    count_override: Option<u32>,
    /// Value tier class of the shown result (see `logic::result_tier`).
    tier: Option<&'static str>,
    /// Key hint line, as set by the owner.
    hints: Option<&'static str>,
}

pub(crate) struct Card {
    pub root: gtk::Box,
    title: gtk::Label,
    header: gtk::Box,
    subtitle: gtk::Label,
    hero: gtk::Box,
    hero_sub: gtk::Box,
    tags: gtk::Box,
    chips: gtk::Box,
    trend: gtk::Box,
    loading: gtk::Box,
    loading_text: gtk::Label,
    /// Bumped whenever the spinner starts or stops; the "slow" hint only applies to the
    /// loading phase it was armed for.
    loading_gen: Rc<Cell<u64>>,
    was_loading: Cell<bool>,
    spinner: gtk::Spinner,
    message: gtk::Label,
    detail: gtk::Label,
    countdown: gtk::Label,
    result_box: gtk::Box,
    /// Ornament above the listings and notes; hidden when there are none.
    divider: gtk::Box,
    listings: gtk::Box,
    notes: gtk::Box,
    actions: gtk::Box,
    retry_btn: gtk::Button,
    details_btn: gtk::Button,
    trade_btn: gtk::Button,
    search_btn: gtk::Button,
    hints: gtk::Label,
    editor: gtk::Box,
    filter_scroller: gtk::ScrolledWindow,
    filter_list: gtk::Box,
    options: gtk::Box,
    count_label: gtk::Label,
    count_spin: gtk::SpinButton,
    /// Editor widgets are being set from code: don't take it as a user change.
    syncing: Cell<bool>,
    corrupted_btns: TriButtons,
    collapse_check: gtk::CheckButton,
    status_btns: Vec<(ListingStatus, gtk::ToggleButton)>,
    dirty_hint: gtk::Label,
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

/// A label that stays on one line.
fn word(text: &str, classes: &[&str]) -> gtk::Label {
    let l = label(text, classes);
    l.set_wrap(false);
    l.set_valign(gtk::Align::Center);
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

/// The currency as its icon (full name in the tooltip) when the icon is cached, else its
/// short name.
fn currency_widget(currency: &str, px: i32, classes: &[&str]) -> gtk::Widget {
    match currency_texture(currency) {
        Some(texture) => {
            let img = gtk::Image::from_paintable(Some(&texture));
            img.set_pixel_size(px);
            img.add_css_class("currency-icon");
            img.set_valign(gtk::Align::Center);
            img.set_tooltip_text(Some(logic::currency_name(currency)));
            img.upcast()
        }
        None => {
            let l = word(logic::currency_short(currency), classes);
            l.set_tooltip_text(Some(logic::currency_name(currency)));
            l.upcast()
        }
    }
}

/// "12 [icon]": an amount followed by its currency.
fn price_widget(amount: &str, currency: &str, px: i32, classes: &[&str]) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    b.add_css_class("price");
    b.set_valign(gtk::Align::Center);
    b.append(&word(amount, classes));
    b.append(&currency_widget(currency, px, classes));
    b
}

/// "12 [icon] Exalted Orb": a price with the currency's full name after the icon.
fn named_price_widget(amount: &str, currency: &str, px: i32, classes: &[&str]) -> gtk::Box {
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 3);
    b.add_css_class("price");
    b.set_valign(gtk::Align::Center);
    b.append(&word(amount, classes));
    if currency_texture(currency).is_some() {
        b.append(&currency_widget(currency, px, classes));
    }
    let name = word(logic::currency_name(currency), &["currency-name"]);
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

fn select<T: PartialEq>(buttons: &[(T, gtk::ToggleButton)], value: &T) {
    for (v, b) in buttons {
        if v == value {
            b.set_active(true);
        }
    }
}

fn selected<T: Copy>(buttons: &[(T, gtk::ToggleButton)]) -> Option<T> {
    buttons.iter().find(|(_, b)| b.is_active()).map(|(v, _)| *v)
}

fn option_row(title: &str, control: &impl IsA<gtk::Widget>) -> gtk::Box {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    // Short fixed captions: never break them mid-word to make room for the control.
    let l = word(title, &["muted"]);
    l.set_hexpand(true);
    row.append(&l);
    row.append(control);
    row
}

fn number_entry(text: &str, placeholder: &str) -> gtk::Entry {
    let entry = gtk::Entry::new();
    entry.set_width_chars(4);
    entry.set_max_width_chars(6);
    entry.set_placeholder_text(Some(placeholder));
    entry.set_input_purpose(gtk::InputPurpose::Number);
    entry.set_text(text);
    entry.set_valign(gtk::Align::Center);
    entry.add_css_class("num");
    entry
}

/// Small trend line of `trend`, coloured like its change.
fn sparkline(trend: &Trend) -> gtk::DrawingArea {
    let area = gtk::DrawingArea::new();
    area.set_content_width(SPARK_W);
    area.set_content_height(SPARK_H);
    area.set_valign(gtk::Align::Center);
    area.add_css_class("sparkline");
    let points = trend.points.clone();
    let (r, g, b) = match logic::trend_class(trend) {
        "trend-up" => (0.55, 0.80, 0.48),
        "trend-down" => (0.88, 0.44, 0.37),
        _ => (0.62, 0.58, 0.54),
    };
    area.set_draw_func(move |_, cr, w, h| {
        let pts = logic::sparkline_points(&points, f64::from(w) - 3.0, f64::from(h) - 3.0);
        let Some(((x0, y0), rest)) = pts.split_first() else {
            return;
        };
        cr.set_line_width(1.5);
        cr.set_line_join(gtk::cairo::LineJoin::Round);
        cr.set_source_rgb(r, g, b);
        cr.move_to(x0 + 1.5, y0 + 1.5);
        for (x, y) in rest {
            cr.line_to(x + 1.5, y + 1.5);
        }
        cr.stroke().ok();
        if let Some((x, y)) = pts.last() {
            cr.arc(x + 1.5, y + 1.5, 1.5, 0.0, std::f64::consts::TAU);
            cr.fill().ok();
        }
    });
    area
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
        let loading_text = word(LOADING_TEXT, &["loading-text"]);
        loading.append(&loading_text);
        root.append(&loading);

        // Toast text, or the error title with its detail and countdown below.
        let message = label("", &["message"]);
        root.append(&message);
        let detail = label("", &["muted", "small", "error-detail"]);
        root.append(&detail);
        let countdown = label("", &["muted", "small"]);
        root.append(&countdown);

        // Result summary.
        let result_box = gtk::Box::new(gtk::Orientation::Vertical, 4);
        result_box.add_css_class("result");
        // Rebuilt by render_result: estimate with its currency icon, then the range.
        let hero = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        hero.add_css_class("hero");
        hero.set_halign(gtk::Align::Center);
        let hero_sub = gtk::Box::new(gtk::Orientation::Horizontal, 3);
        hero_sub.add_css_class("hero-sub");
        hero_sub.set_halign(gtk::Align::Center);
        let chips = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        chips.add_css_class("chips");
        chips.set_halign(gtk::Align::Center);
        let trend = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        trend.add_css_class("trend");
        trend.set_halign(gtk::Align::Center);
        let listings = gtk::Box::new(gtk::Orientation::Vertical, 2);
        listings.add_css_class("listings");
        let notes = gtk::Box::new(gtk::Orientation::Vertical, 2);
        notes.add_css_class("notes");
        result_box.append(&hero);
        result_box.append(&hero_sub);
        result_box.append(&chips);
        result_box.append(&trend);
        let divider = ornament();
        result_box.append(&divider);
        result_box.append(&listings);
        result_box.append(&notes);
        root.append(&result_box);

        // Details editor.
        let editor = gtk::Box::new(gtk::Orientation::Vertical, 6);
        editor.add_css_class("editor");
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

        // Rows that depend on the plan (base switch, levels, item states).
        let options = gtk::Box::new(gtk::Orientation::Vertical, 6);
        editor.append(&options);

        let (corrupted_row, corrupted_btns) = toggle_group(&logic::TRI_STATE_CHOICES);
        editor.append(&option_row("Corrupted", &corrupted_row));

        let status_choices: Vec<(ListingStatus, &str)> =
            ListingStatus::ALL.iter().map(|s| (*s, s.label())).collect();
        let (status_row, status_btns) = toggle_group(&status_choices);
        for (s, b) in &status_btns {
            b.set_tooltip_text(Some(s.description()));
        }
        editor.append(&option_row("Listed", &status_row));
        let collapse_check = gtk::CheckButton::with_label("Collapse by seller");
        collapse_check.set_tooltip_text(Some("One listing per seller"));
        editor.append(&collapse_check);

        let dirty_hint = label("Filters changed, not searched yet", &["warning-soft", "small"]);
        editor.append(&dirty_hint);
        let edit_error = label("", &["error-text", "small"]);
        editor.append(&edit_error);
        root.append(&editor);

        // Footer: one row of actions, Search last on the right.
        let actions = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        actions.add_css_class("actions");
        actions.set_halign(gtk::Align::End);
        let retry_btn = gtk::Button::with_label("Retry");
        let details_btn = gtk::Button::with_label("Details");
        let trade_btn = gtk::Button::with_label("Open trade site");
        let search_btn = gtk::Button::with_label("Search");
        search_btn.add_css_class("suggested-action");
        actions.append(&retry_btn);
        actions.append(&details_btn);
        actions.append(&trade_btn);
        actions.append(&search_btn);
        root.append(&actions);

        let hints = word("", &["hints"]);
        hints.set_halign(gtk::Align::Center);
        root.append(&hints);

        let card = Rc::new_cyclic(|this: &Weak<Card>| Card {
            root,
            title,
            header,
            subtitle,
            hero,
            hero_sub,
            tags,
            chips,
            trend,
            loading,
            loading_text,
            loading_gen: Rc::new(Cell::new(0)),
            was_loading: Cell::new(false),
            spinner,
            message,
            detail,
            countdown,
            result_box,
            divider,
            listings,
            notes,
            actions,
            retry_btn,
            details_btn,
            trade_btn,
            search_btn,
            hints,
            editor,
            filter_scroller: scroller,
            filter_list,
            options,
            count_label,
            count_spin,
            syncing: Cell::new(false),
            corrupted_btns,
            collapse_check,
            status_btns,
            dirty_hint,
            edit_error,
            state: RefCell::new(State {
                kind: CardKind::Empty,
                item: None,
                plan: None,
                result: None,
                trade_url: None,
                editor: Editor::default(),
                searching: false,
                details: false,
                countdown: false,
                lock_s: 0,
                retryable: false,
                count_override: None,
                tier: None,
                hints: None,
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
                card.on_trade_clicked();
            }
        });
        let weak = Rc::downgrade(&card);
        card.search_btn.connect_clicked(move |_| {
            if let Some(card) = weak.upgrade() {
                card.on_search_clicked();
            }
        });
        let weak = Rc::downgrade(&card);
        card.retry_btn.connect_clicked(move |_| {
            if let Some(card) = weak.upgrade() {
                card.on_retry_clicked();
            }
        });
        let weak = Rc::downgrade(&card);
        card.count_spin.connect_value_changed(move |spin| {
            if let Some(card) = weak.upgrade()
                && !card.syncing.get()
            {
                let n = u32::try_from(spin.value_as_int()).unwrap_or(1);
                card.state.borrow_mut().count_override = Some(n);
                card.on_edit();
            }
        });
        for (_, b) in &card.corrupted_btns {
            b.connect_toggled(card.edit_handler());
        }
        for (_, b) in &card.status_btns {
            b.connect_toggled(card.edit_handler());
        }
        card.collapse_check.connect_toggled(card.edit_handler());

        // Ctrl+Enter searches from any editor widget. Capture phase, before entries and
        // buttons take the Enter.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&card);
        keys.connect_key_pressed(move |_, key, _, state| {
            let enter = key == gdk::Key::Return || key == gdk::Key::KP_Enter;
            if enter
                && state.contains(gdk::ModifierType::CONTROL_MASK)
                && let Some(card) = weak.upgrade()
                && card.editor.is_visible()
            {
                card.on_search_clicked();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        card.root.add_controller(keys);

        card.sync();
        card
    }

    /// Whether the filter list scrolls by itself (overlay) or grows to its full height so
    /// an enclosing ScrolledWindow scrolls the whole card (paste window).
    pub fn set_filters_scroll(&self, own_scroll: bool) {
        let v = if own_scroll { gtk::PolicyType::Automatic } else { gtk::PolicyType::Never };
        self.filter_scroller.set_policy(gtk::PolicyType::Never, v);
    }

    pub fn kind(&self) -> CardKind {
        self.state.borrow().kind
    }

    /// A price (loading) or a search/retry is outstanding.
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
        let (min, nat, _, _) = self.filter_scroller.measure(gtk::Orientation::Vertical, (card_w - 30).max(1));
        nat.max(min)
    }

    /// Key hint line under the card (None hides it).
    pub fn set_hints(&self, hints: Option<&'static str>) {
        self.state.borrow_mut().hints = hints;
        self.hints.set_text(hints.unwrap_or_default());
        self.sync();
    }

    /// Currency icons were downloaded: draw the shown result again with them.
    pub fn icons_ready(&self) {
        let result = self.state.borrow().result.clone();
        if let Some(result) = result {
            self.render_result(&result);
            self.sync();
        }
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

    /// Handler for editor widgets whose change needs no extra work.
    fn edit_handler<W>(&self) -> impl Fn(&W) + 'static {
        let weak = self.this.clone();
        move |_| {
            if let Some(card) = weak.upgrade() {
                card.on_edit();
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
        let st = self.state.borrow();
        st.editor.field_entry(Field::Level(Level::ItemLevel)).cloned().expect("item level row")
    }

    /// "Open trade site" button for the display smoke test.
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_trade_button(&self) -> gtk::Button {
        self.trade_btn.clone()
    }

    /// Error widgets for the display smoke test: (title, detail, countdown, retry button).
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_error_widgets(&self) -> (gtk::Label, gtk::Label, gtk::Label, gtk::Button) {
        (self.message.clone(), self.detail.clone(), self.countdown.clone(), self.retry_btn.clone())
    }

    /// Result box, dirty hint and key hint line for the display smoke test.
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_state_widgets(&self) -> (gtk::Box, gtk::Label, gtk::Label) {
        (self.result_box.clone(), self.dirty_hint.clone(), self.hints.clone())
    }

    /// Notes box for the display smoke test.
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_divider(&self) -> gtk::Box {
        self.divider.clone()
    }

    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_header(&self) -> gtk::Box {
        self.header.clone()
    }

    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_notes(&self) -> gtk::Box {
        self.notes.clone()
    }

    /// Max entries of the filter rows, for the display smoke test.
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_max_entries(&self) -> Vec<gtk::Entry> {
        self.state.borrow().editor.rows.iter().map(|r| r.max.clone()).collect()
    }

    /// Widgets the display smoke test drives directly: (search button, filter min entries,
    /// filter checks, editor box, edit error label, details button).
    #[cfg(all(test, poe2_pricer_display_tests))]
    #[allow(clippy::type_complexity)]
    pub(super) fn test_widgets(
        &self,
    ) -> (gtk::Button, Vec<gtk::Entry>, Vec<gtk::CheckButton>, gtk::Box, gtk::Label, gtk::Button) {
        let st = self.state.borrow();
        (
            self.search_btn.clone(),
            st.editor.rows.iter().map(|r| r.min.clone()).collect(),
            st.editor.rows.iter().map(|r| r.check.clone()).collect(),
            self.editor.clone(),
            self.edit_error.clone(),
            self.details_btn.clone(),
        )
    }

    /// A plan is loaded, for the display smoke test.
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn has_plan(&self) -> bool {
        self.state.borrow().plan.is_some()
    }

    /// True when the card shows a result whose details can be opened. An error keeps the
    /// plan of the result before it, but the details only open from the result itself.
    pub fn can_open_details(&self) -> bool {
        let st = self.state.borrow();
        st.kind == CardKind::Result && st.plan.is_some()
    }

    /// Same item as the one on the card (compared by its copied text).
    pub fn is_same_item(&self, item: &Item) -> bool {
        self.state.borrow().item.as_ref().is_some_and(|i| i.raw == item.raw)
    }

    fn set_title(&self, item: &Item) {
        // Two lines like the in-game tooltip: name over base for rares/uniques.
        let (top, sub) = match &item.name {
            Some(n) => (n.clone(), item.base_type.clone()),
            None => (item.base_type.clone(), String::new()),
        };
        self.title.set_text(&top);
        self.subtitle.set_text(&sub);
        self.subtitle.set_visible(!sub.is_empty());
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
                self.tags.append(&word("◆", &["tag-sep"]));
            }
            self.tags.append(&word(text, &["item-tag", class]));
        }
        self.tags.set_visible(!tags.is_empty());
    }

    fn stop_countdown(&self) {
        self.countdown_gen.set(self.countdown_gen.get().wrapping_add(1));
        let mut st = self.state.borrow_mut();
        st.countdown = false;
        st.lock_s = 0;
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
            st.result = None;
            if !same {
                st.plan = None;
                st.editor = Editor::default();
                st.details = false;
                st.searching = false;
            }
        }
        if !same {
            clear_box(&self.filter_list);
            clear_box(&self.options);
        }
        self.update_buttons();
        self.set_title(item);
        // A new check always restarts the "slow" hint, even if the card was already loading.
        self.was_loading.set(false);
        self.sync();
    }

    /// Forget the item shown before new text is checked: when the check fails before it
    /// starts (not an item, price data not loaded), the error must not appear under the old
    /// item, and Retry must not price it again.
    pub fn clear_item(&self) {
        let mut st = self.state.borrow_mut();
        st.item = None;
        st.plan = None;
        st.details = false;
    }

    pub fn show_result(&self, item: &Item, plan: &QueryPlan, result: &PriceResult) {
        self.stop_countdown();
        let base = result.plan.clone().unwrap_or_else(|| plan.clone());
        // Re-checking the same item with the editor open (not a search from the editor):
        // keep the user's edits instead of rebuilding the editor from the default plan.
        let keep_editor = {
            let st = self.state.borrow();
            st.details && !st.searching && st.plan.is_some() && self.is_same_item(item)
        };
        {
            let mut st = self.state.borrow_mut();
            st.kind = CardKind::Result;
            st.item = Some(Box::new(item.clone()));
            st.trade_url = result.trade_url.clone();
            st.result = Some(result.clone());
            st.searching = false;
        }
        self.set_title(item);
        self.render_result(result);
        if !keep_editor {
            self.state.borrow_mut().plan = Some(base.clone());
            self.build_editor(&base, item);
        }
        self.update_buttons();
        self.on_edit();
        self.sync();
    }

    pub fn show_error(
        self: &Rc<Self>,
        kind: ErrorKind,
        message: &str,
        detail: Option<&str>,
        retry_after_s: Option<u64>,
    ) {
        self.stop_countdown();
        {
            let mut st = self.state.borrow_mut();
            st.kind = CardKind::Error;
            st.searching = false;
            st.retryable = logic::is_retryable(kind);
        }
        let (title, second) = logic::error_lines(kind, message, detail, retry_after_s);
        self.message.set_text(&title);
        let rate_limited = kind == ErrorKind::RateLimited;
        self.message.remove_css_class(if rate_limited { "error-text" } else { "warning" });
        self.message.add_css_class(if rate_limited { "warning" } else { "error-text" });
        self.detail.set_text(second.as_deref().unwrap_or_default());
        if let Some(secs) = retry_after_s.filter(|s| *s > 0) {
            self.start_countdown(secs);
        }
        self.update_buttons();
        self.on_edit();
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
        self.message.remove_css_class("warning");
        self.detail.set_text("");
        self.update_buttons();
        self.sync();
    }

    /// Show or hide the editor. Returns false (and does nothing) when asked to show it
    /// without a plan. Opening it puts the keyboard focus on the first checked min entry.
    pub fn set_details(&self, on: bool) -> bool {
        let opened = {
            let mut st = self.state.borrow_mut();
            if on && st.plan.is_none() {
                return false;
            }
            on && !std::mem::replace(&mut st.details, on)
        };
        self.on_edit();
        self.sync();
        if opened {
            self.focus_first_field();
        }
        true
    }

    fn focus_first_field(&self) {
        let st = self.state.borrow();
        let first = st.editor.rows.iter().find(|r| r.check.is_active()).map(|r| &r.min);
        match first.or_else(|| st.editor.levels.first().map(|(_, e)| e)) {
            Some(entry) => {
                entry.grab_focus();
            }
            None => {
                self.search_btn.grab_focus();
            }
        }
    }

    /// Search and Retry: locked while searching and during the rate-limit countdown.
    fn update_buttons(&self) {
        let st = self.state.borrow();
        let free = !st.searching && st.lock_s == 0;
        self.search_btn.set_sensitive(free);
        self.search_btn.set_label(&if st.searching {
            "Searching…".to_string()
        } else {
            logic::locked_label("Search", st.lock_s)
        });
        self.retry_btn.set_sensitive(free);
        self.retry_btn.set_label(&logic::locked_label("Retry", st.lock_s));
    }

    fn start_countdown(self: &Rc<Self>, secs: u64) {
        let generation = self.countdown_gen.get().wrapping_add(1);
        self.countdown_gen.set(generation);
        {
            let mut st = self.state.borrow_mut();
            st.countdown = true;
            st.lock_s = secs;
        }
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
            let changed = std::mem::replace(&mut card.state.borrow_mut().lock_s, secs) != secs;
            if changed {
                card.update_buttons();
            }
            if secs == 0 { glib::ControlFlow::Break } else { glib::ControlFlow::Continue }
        });
    }

    /// Apply widget visibility from the state.
    fn sync(&self) {
        let st = self.state.borrow();
        let kind = st.kind;
        let loading = kind == CardKind::Loading || (st.searching && kind != CardKind::Toast);
        self.header.set_visible(kind != CardKind::Toast && st.item.is_some());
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
        let error = kind == CardKind::Error && !st.searching;
        self.message.set_visible(error || kind == CardKind::Toast);
        self.detail.set_visible(error && !self.detail.text().is_empty());
        self.countdown.set_visible(error && st.countdown);
        self.result_box.set_visible(kind == CardKind::Result);
        if st.searching {
            self.result_box.add_css_class("stale");
        } else {
            self.result_box.remove_css_class("stale");
        }
        let mut minor = self.notes.first_child();
        let mut any_note = false;
        while let Some(note) = minor {
            let shown = st.details || !note.has_css_class("note-minor");
            note.set_visible(shown);
            any_note |= shown;
            minor = note.next_sibling();
        }
        self.notes.set_visible(any_note);
        self.divider.set_visible(any_note || self.listings.first_child().is_some());

        let editor = st.details && st.plan.is_some() && kind != CardKind::Toast;
        let retry_btn = error && !st.details && st.retryable && st.item.is_some();
        let details_btn = kind == CardKind::Result && !st.details && st.plan.is_some();
        let trade_btn = kind == CardKind::Result && !st.searching && st.trade_url.is_some();
        self.retry_btn.set_visible(retry_btn);
        self.details_btn.set_visible(details_btn);
        self.trade_btn.set_visible(trade_btn);
        self.search_btn.set_visible(editor);
        self.actions.set_visible(retry_btn || details_btn || trade_btn || editor);
        self.editor.set_visible(editor);
        self.hints.set_visible(st.hints.is_some() && !matches!(kind, CardKind::Toast | CardKind::Empty));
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
        clear_box(&self.hero_sub);
        let stack = logic::stack_total(result);
        match (stack, &result.estimate) {
            (Some((n, total)), Some(each)) => {
                let amount = format!("~{}", logic::format_amount(total.amount));
                self.hero.append(&named_price_widget(&amount, &total.currency, 34, &["estimate"]));
                let text = format!("Stack of {n} · {} each", logic::format_price(each));
                self.hero_sub.append(&word(&text, &["muted", "small"]));
            }
            (_, Some(p)) => {
                let amount = format!("~{}", logic::format_amount(p.amount));
                self.hero.append(&named_price_widget(&amount, &p.currency, 34, &["estimate"]));
                if let Some(eq) = &result.equivalent {
                    let amount = format!("≈ {}", logic::format_amount(eq.amount));
                    self.hero_sub.append(&word(&amount, &["equivalent"]));
                    if currency_texture(&eq.currency).is_some() {
                        self.hero_sub.append(&currency_widget(&eq.currency, 16, &["equivalent"]));
                    }
                    self.hero_sub.append(&word(logic::currency_name(&eq.currency), &["equivalent"]));
                }
            }
            (_, None) => {
                let text =
                    if result.total_listed == Some(0) { "No listings found" } else { "No price estimate" };
                self.hero.append(&label(text, &["estimate", "estimate-none"]));
            }
        }
        // Range only when it adds something (format_range is None when both ends match).
        if stack.is_none()
            && logic::format_range(result.low.as_ref(), result.high.as_ref()).is_some()
            && let (Some(lo), Some(hi)) = (&result.low, &result.high)
        {
            let range = gtk::Box::new(gtk::Orientation::Horizontal, 4);
            range.add_css_class("range-box");
            range.set_valign(gtk::Align::Center);
            if lo.currency == hi.currency {
                let text = format!("{}–{}", logic::format_amount(lo.amount), logic::format_amount(hi.amount));
                range.append(&price_widget(&text, &lo.currency, 16, &["range"]));
            } else {
                let lo_text = logic::format_amount(lo.amount);
                let hi_text = logic::format_amount(hi.amount);
                range.append(&price_widget(&lo_text, &lo.currency, 16, &["range"]));
                range.append(&word("–", &["range"]));
                range.append(&price_widget(&hi_text, &hi.currency, 16, &["range"]));
            }
            self.hero.append(&range);
        }
        self.hero_sub.set_visible(self.hero_sub.first_child().is_some());
        self.state.borrow_mut().tier = logic::result_tier(result);

        clear_box(&self.chips);
        let meta = word(&logic::meta_text(result), &["chip"]);
        meta.set_tooltip_text(logic::meta_tooltip(result).as_deref());
        self.chips.append(&meta);
        if let Some((text, class)) = logic::confidence_chip(&result.confidence) {
            let chip = word(text, &["chip", class]);
            chip.set_tooltip_text(logic::confidence_reasons(&result.confidence).as_deref());
            self.chips.append(&chip);
        }
        if let Some(note) = logic::widened_note(result) {
            let chip = word("Widened", &["chip", "chip-warn"]);
            chip.set_tooltip_text(Some(&logic::note_text(note)));
            self.chips.append(&chip);
        }

        clear_box(&self.trend);
        if let Some(t) = &result.trend
            && let Some(text) = logic::trend_text(t)
        {
            if !logic::sparkline_points(&t.points, 1.0, 1.0).is_empty() {
                self.trend.append(&sparkline(t));
            }
            self.trend.append(&word(&text, &["trend-change", logic::trend_class(t), "num"]));
            if let Some(volume) = result.estimate.as_ref().and_then(|e| logic::volume_text(t, &e.currency)) {
                self.trend.append(&word(&volume, &["muted", "small"]));
            }
        }
        self.trend.set_visible(self.trend.first_child().is_some());

        self.render_listings(result);

        clear_box(&self.notes);
        for note in &result.notes {
            if matches!(note, Note::StackTotal { .. } | Note::Widened { .. }) {
                continue;
            }
            let important = logic::is_important_note(note);
            let l = label(&logic::note_text(note), &["small", "note"]);
            l.add_css_class(if important { "note-important" } else { "note-minor" });
            if let Note::Unrecognised(lines) = note {
                l.set_tooltip_text(Some(&lines.join("\n")));
            }
            self.notes.append(&l);
        }
    }

    /// Listing rows in columns: seller dot, amount, currency icon, normalized price, age.
    fn render_listings(&self, result: &PriceResult) {
        clear_box(&self.listings);
        let shown: Vec<&Listing> = result.listings.iter().take(logic::MAX_LISTINGS).collect();
        let any_status = shown.iter().any(|l| l.seller_online.is_some());
        let amounts = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
        let currencies = gtk::SizeGroup::new(gtk::SizeGroupMode::Horizontal);
        let now = logic::now_unix();
        for l in shown {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            row.add_css_class("listing");
            let outlier = logic::is_outlier(l, result.low.as_ref());
            if outlier {
                row.add_css_class("outlier");
                row.set_tooltip_text(Some("Not in the estimate: suspiciously cheap"));
            }
            if any_status {
                let dot = gtk::Box::new(gtk::Orientation::Horizontal, 0);
                dot.add_css_class("seller-dot");
                dot.set_valign(gtk::Align::Center);
                if let Some((class, tooltip)) = logic::seller_status(l) {
                    dot.add_css_class(class);
                    dot.set_tooltip_text(Some(tooltip));
                }
                row.append(&dot);
            }
            let amount = logic::format_amount(l.price.amount);
            let amount =
                word(&if l.negotiable { format!("~{amount}") } else { amount }, &["listing-price", "num"]);
            amount.set_xalign(1.0);
            if l.negotiable {
                amount.add_css_class("negotiable");
                amount.set_tooltip_text(Some("Negotiable price (~price)"));
            }
            amounts.add_widget(&amount);
            row.append(&amount);
            let currency = currency_widget(&l.price.currency, 18, &["listing-currency"]);
            currency.set_halign(gtk::Align::Start);
            currencies.add_widget(&currency);
            row.append(&currency);
            if let Some(n) = l.normalized.as_ref().filter(|n| n.currency != l.price.currency) {
                let amount = format!("≈{}", logic::format_amount(n.amount));
                row.append(&price_widget(&amount, &n.currency, 14, &["muted", "num"]));
            }
            if outlier {
                row.append(&word("ignored", &["muted", "small", "outlier-tag"]));
            }
            let age =
                word(&logic::listing_age(l.indexed.as_deref(), now).unwrap_or_default(), &["muted", "num"]);
            age.set_hexpand(true);
            age.set_xalign(1.0);
            row.append(&age);
            self.listings.append(&row);
        }
        self.listings.set_visible(!result.listings.is_empty());
    }

    /// One stat filter row: check, min, max, label, source pill and tier tag.
    fn filter_row(&self, f: &StatFilter, e: &logic::FilterEdit, tier: Option<u32>) -> (gtk::Box, FilterRow) {
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        row.add_css_class("filter-row");
        if f.is_property() {
            row.add_css_class("property-row");
        }
        let check = gtk::CheckButton::new();
        check.set_active(e.enabled);
        check.set_valign(gtk::Align::Center);
        let min = number_entry(&e.min_text, "min");
        let max = number_entry(&e.max_text, "max");
        for entry in [&min, &max] {
            entry.connect_activate(self.search_on_activate());
            entry.connect_changed(self.edit_handler());
        }
        let weak = self.this.clone();
        check.connect_toggled(move |_| {
            if let Some(card) = weak.upgrade() {
                // A different set of mods: back to the automatic count for it.
                card.state.borrow_mut().count_override = None;
                card.on_edit();
            }
        });
        let text = label(&f.label, &[]);
        text.set_hexpand(true);
        text.set_valign(gtk::Align::Center);
        row.append(&check);
        row.append(&min);
        row.append(&max);
        row.append(&text);
        if let Some(tag) = logic::mod_source_tag(&f.stat_id) {
            row.append(&word(tag, &["pill"]));
        }
        if let Some(t) = tier {
            let tag = word(&format!("T{t}"), &["tier-tag"]);
            tag.set_tooltip_text(Some("Tier of the mod on this item"));
            row.append(&tag);
        }
        (row, FilterRow { check, min, max })
    }

    /// Rebuild the editor widgets from `plan`.
    fn build_editor(&self, plan: &QueryPlan, item: &Item) {
        self.syncing.set(true);
        clear_box(&self.filter_list);
        clear_box(&self.options);
        let edits = logic::edits_from_plan(plan);
        let mut ed = Editor::default();
        for (f, e) in plan.filters.iter().zip(&edits.filters) {
            let (row, widgets) = self.filter_row(f, e, logic::mod_tier(item, &f.stat_id));
            self.filter_list.append(&row);
            ed.rows.push(widgets);
        }
        if plan.filters.is_empty() {
            self.filter_list.append(&label("No stat filters for this item", &["muted", "small"]));
        }
        if !plan.map.is_empty() {
            self.filter_list.append(&label("Map", &["muted", "small", "list-heading"]));
            for (f, e) in plan.map.iter().zip(&edits.map) {
                let (row, widgets) = self.filter_row(f, e, None);
                self.filter_list.append(&row);
                ed.map_rows.push(widgets);
            }
        }
        let unrecognised = crate::parser::unrecognised_mods(item);
        if !unrecognised.is_empty() {
            self.filter_list
                .append(&label("Not recognised, not searched", &["muted", "small", "list-heading"]));
            for line in &unrecognised {
                self.filter_list.append(&label(line, &["small", "unrecognised"]));
            }
        }

        if let Some(choice) = logic::base_choice(plan, item) {
            let (row, buttons) =
                toggle_group(&[(false, choice.base.as_str()), (true, choice.any_label.as_str())]);
            select(&buttons, &choice.any);
            for (_, b) in &buttons {
                b.connect_toggled(self.edit_handler());
            }
            self.options.append(&option_row("Base", &row));
            if let Some((_, any)) = buttons.into_iter().find(|(v, _)| *v) {
                ed.base = Some((choice, any));
            }
        }
        for level in logic::offered_levels(item, plan) {
            let text =
                edits.levels.iter().find(|(l, _)| *l == level).map(|(_, t)| t.as_str()).unwrap_or_default();
            let entry = number_entry(text, "any");
            entry.set_input_purpose(gtk::InputPurpose::Digits);
            entry.connect_activate(self.search_on_activate());
            entry.connect_changed(self.edit_handler());
            let control = gtk::Box::new(gtk::Orientation::Horizontal, 6);
            if level == Level::ItemLevel {
                let check = gtk::CheckButton::new();
                check.set_active(edits.item_level_enabled);
                check.set_valign(gtk::Align::Center);
                check.set_tooltip_text(Some("Search with the item level"));
                check.connect_toggled(self.edit_handler());
                control.append(&check);
                ed.item_level_check = Some(check);
            }
            control.append(&entry);
            self.options.append(&option_row(&format!("{} at least", level.label()), &control));
            ed.levels.push((level, entry));
        }
        for state in logic::offered_states(item, plan) {
            let (row, buttons) = toggle_group(&logic::TRI_STATE_CHOICES);
            select(&buttons, &state.get(&edits.misc));
            for (_, b) in &buttons {
                b.connect_toggled(self.edit_handler());
            }
            self.options.append(&option_row(state.label(), &row));
            ed.states.push((state, buttons));
        }
        self.options.set_visible(self.options.first_child().is_some());

        select(&self.corrupted_btns, &edits.corrupted);
        select(&self.status_btns, &edits.listing_status);
        self.collapse_check.set_active(edits.collapse);
        self.edit_error.set_visible(false);
        {
            let mut st = self.state.borrow_mut();
            st.editor = ed;
            st.count_override = None;
        }
        self.syncing.set(false);
    }

    /// An editor widget changed: recount and update the dirty hint.
    fn on_edit(&self) {
        if self.syncing.get() {
            return;
        }
        let (count, enabled, dirty) = {
            let st = self.state.borrow();
            let Some(base) = st.plan.as_ref() else {
                return;
            };
            let edits = self.collect_edits(&st, base);
            let count = logic::effective_count(base, &edits);
            let dirty = st.details && !st.searching && logic::is_dirty(base, &edits);
            (count, logic::enabled_count(base, &edits), dirty)
        };
        self.count_label.set_text(&logic::count_rule_text(count, enabled));
        self.syncing.set(true);
        let m = f64::from(enabled.max(1));
        self.count_spin.set_range(1.0, m);
        self.count_spin.set_value(f64::from(count.unwrap_or(enabled).clamp(1, enabled.max(1))));
        self.syncing.set(false);
        self.count_spin.set_visible(enabled >= 2);
        self.dirty_hint.set_visible(dirty);
    }

    /// Read the editor widgets.
    fn collect_edits(&self, st: &State, base: &QueryPlan) -> PlanEdits {
        let ed = &st.editor;
        let read = |rows: &[FilterRow]| {
            rows.iter()
                .map(|r| logic::FilterEdit {
                    enabled: r.check.is_active(),
                    min_text: r.min.text().to_string(),
                    max_text: r.max.text().to_string(),
                })
                .collect()
        };
        let (base_type, any_base) = match &ed.base {
            Some((choice, any)) => (Some(choice.base.clone()), any.is_active()),
            None => (base.base_type.clone(), false),
        };
        let mut misc = base.misc.clone();
        for (state, buttons) in &ed.states {
            state.set(&mut misc, selected(buttons).flatten());
        }
        PlanEdits {
            filters: read(&ed.rows),
            map: read(&ed.map_rows),
            levels: ed.levels.iter().map(|(l, e)| (*l, e.text().to_string())).collect(),
            item_level_enabled: ed
                .item_level_check
                .as_ref()
                .map_or(base.item_level_enabled, |c| c.is_active()),
            base_type,
            any_base,
            corrupted: selected(&self.corrupted_btns).flatten(),
            misc,
            collapse: self.collapse_check.is_active(),
            listing_status: selected(&self.status_btns).unwrap_or(ListingStatus::Online),
            count_override: st.count_override,
        }
    }

    /// The plan the editor describes, or None after showing why it is invalid.
    fn edited_plan(&self) -> Option<(Box<Item>, QueryPlan, QueryPlan)> {
        let (item, base, result) = {
            let st = self.state.borrow();
            let (Some(item), Some(base)) = (st.item.clone(), st.plan.clone()) else {
                return None;
            };
            for entry in st.editor.entries() {
                entry.remove_css_class("error");
            }
            let result = logic::apply_edits(&base, &self.collect_edits(&st, &base));
            (item, base, result)
        };
        match result {
            Ok(plan) => {
                self.edit_error.set_visible(false);
                Some((item, base, plan))
            }
            Err(e) => {
                if let logic::EditError::Invalid(fields) = &e {
                    let st = self.state.borrow();
                    for entry in fields.iter().filter_map(|f| st.editor.field_entry(*f)) {
                        entry.add_css_class("error");
                    }
                }
                self.edit_error.set_text(&e.to_string());
                self.edit_error.set_visible(true);
                None
            }
        }
    }

    fn on_search_clicked(&self) {
        {
            let st = self.state.borrow();
            if st.searching || st.lock_s > 0 {
                return;
            }
        }
        let Some((item, _, plan)) = self.edited_plan() else {
            return;
        };
        self.state.borrow_mut().searching = true;
        self.update_buttons();
        self.on_edit();
        self.sync();
        (self.callbacks.on_search)(item, Box::new(plan));
    }

    /// Open the shown search, or the edited one when the editor has changes.
    fn on_trade_clicked(&self) {
        let (url, details) = {
            let st = self.state.borrow();
            (st.trade_url.clone(), st.details)
        };
        if details {
            let Some((_, base, plan)) = self.edited_plan() else {
                return;
            };
            if plan != base {
                (self.callbacks.on_open_search)(Box::new(plan));
                return;
            }
        }
        if let Some(url) = url {
            (self.callbacks.on_open_url)(url);
        }
    }

    fn on_retry_clicked(&self) {
        let (item, plan) = {
            let mut st = self.state.borrow_mut();
            if st.searching || st.lock_s > 0 {
                return;
            }
            let Some(item) = st.item.clone() else {
                return;
            };
            st.searching = true;
            (item, st.plan.clone())
        };
        self.update_buttons();
        self.on_edit();
        self.sync();
        (self.callbacks.on_retry)(&item, plan.as_ref());
    }
}
