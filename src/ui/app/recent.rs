//! Recent page: the last checks (from the hotkey or from this window), each one opened in an
//! embedded price card, and "Check clipboard".

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gtk::glib;
use gtk::prelude::*;

use super::label;
use super::state::{self, Entry, Recent};
use crate::model::{ErrorKind, Item, PriceResult, QueryPlan};
use crate::protocol::{Origin, UiRequest};
use crate::ui::card::{Card, CardCallbacks};
use crate::ui::logic::{self, now_unix};
use crate::ui::{retry_in_window, send_request};

const NO_ITEM_TEXT: &str =
    "The clipboard has no item text. In the game, hover an item and press Ctrl+Alt+C, then try again.";

pub(super) struct RecentPage {
    pub root: gtk::Stack,
    recent: RefCell<Recent>,
    list: gtk::ListBox,
    /// Relative-time labels of the list rows with their check times.
    times: RefCell<Vec<(gtk::Label, i64)>>,
    pub(super) message: gtk::Label,
    card: Rc<Card>,
    age: gtk::Label,
    pub(super) search_again: gtk::Button,
    /// Item text of the check shown in the card.
    shown: RefCell<Option<String>>,
    /// A check started here has not answered yet.
    pending: Cell<bool>,
    item_header: RefCell<String>,
    requests: async_channel::Sender<UiRequest>,
}

/// "Checked 5 min ago".
fn checked_text(checked_unix: i64, now: i64) -> String {
    format!("Checked {}", state::ago(now - checked_unix))
}

/// Price of a result for the list: "12 [icon]", or "No price".
fn price_widget(result: &PriceResult) -> gtk::Widget {
    let Some(p) = &result.estimate else {
        let l = label("No price", &["muted", "row-price"]);
        l.set_wrap(false);
        return l.upcast();
    };
    let b = gtk::Box::new(gtk::Orientation::Horizontal, 4);
    b.set_valign(gtk::Align::Center);
    let amount = label(&logic::format_amount(p.amount), &["row-price"]);
    amount.set_wrap(false);
    b.append(&amount);
    match crate::icons::cached(&p.currency) {
        Some(path) => {
            let img = gtk::Image::from_file(&path);
            img.set_pixel_size(18);
            img.set_tooltip_text(Some(logic::currency_name(&p.currency)));
            b.append(&img);
        }
        None => {
            let c = label(logic::currency_short(&p.currency), &["row-price"]);
            c.set_wrap(false);
            b.append(&c);
        }
    }
    b.upcast()
}

impl RecentPage {
    pub fn new(requests: async_channel::Sender<UiRequest>, item_header: String) -> Rc<RecentPage> {
        let root = gtk::Stack::new();
        root.set_transition_type(gtk::StackTransitionType::SlideLeftRight);

        // List of checks.
        let page = gtk::Box::new(gtk::Orientation::Vertical, 14);
        page.add_css_class("app-page");
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        let intro = label(
            &format!(
                "The last {} checks, newest first. They are not saved when poe2-pricer stops.",
                state::HISTORY_LEN
            ),
            &["app-lead"],
        );
        intro.set_hexpand(true);
        intro.set_valign(gtk::Align::Center);
        let check = gtk::Button::with_label("Check clipboard");
        check.set_tooltip_text(Some("Price the item text on the clipboard (Ctrl+V)"));
        check.set_valign(gtk::Align::Center);
        bar.append(&intro);
        bar.append(&check);
        page.append(&bar);
        let message = label("", &["app-note", "level-warn"]);
        message.set_visible(false);
        page.append(&message);
        let list = gtk::ListBox::new();
        list.add_css_class("app-list");
        list.add_css_class("recent-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        list.set_activate_on_single_click(true);
        let empty = label(
            "No checks yet. Price an item in the game, or copy one and press Check clipboard.",
            &["muted", "list-empty"],
        );
        empty.set_xalign(0.5);
        empty.set_justify(gtk::Justification::Center);
        list.set_placeholder(Some(&empty));
        page.append(&list);
        let scroll = gtk::ScrolledWindow::new();
        scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        scroll.set_child(Some(&page));
        root.add_named(&scroll, Some("list"));

        // One check in a card.
        let detail = gtk::Box::new(gtk::Orientation::Vertical, 0);
        let bar = gtk::Box::new(gtk::Orientation::Horizontal, 12);
        bar.add_css_class("detail-bar");
        let back = gtk::Button::with_label("‹ Recent");
        back.set_tooltip_text(Some("Back to the list (Esc)"));
        let age = label("", &["muted", "small"]);
        age.set_hexpand(true);
        age.set_valign(gtk::Align::Center);
        let search_again = gtk::Button::with_label("Search again");
        search_again.set_tooltip_text(Some("Price this item again with the same search"));
        bar.append(&back);
        bar.append(&age);
        bar.append(&search_again);
        detail.append(&bar);

        let weak_req = requests.clone();
        let req_search = requests.clone();
        let req_open = requests.clone();
        let card = Card::new(CardCallbacks {
            on_details: Box::new(|card: &Card| {
                card.set_details(true);
            }),
            on_open_url: Box::new(move |url| {
                send_request(&weak_req, UiRequest::OpenUrl { url, origin: Origin::Window })
            }),
            on_open_search: Box::new(move |plan| {
                send_request(&req_open, UiRequest::OpenSearch { plan, origin: Origin::Window })
            }),
            on_search: Box::new(move |item, plan| {
                send_request(&req_search, UiRequest::Search { item, plan, origin: Origin::Window })
            }),
            on_retry: retry_in_window(requests.clone()),
        });
        card.set_filters_scroll(false);
        card.root.set_halign(gtk::Align::Center);
        card.root.set_valign(gtk::Align::Start);
        card.root.set_size_request(logic::DETAILS_WIDTH, -1);
        let card_scroll = gtk::ScrolledWindow::new();
        card_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        card_scroll.set_vexpand(true);
        card_scroll.set_child(Some(&card.root));
        detail.append(&card_scroll);
        root.add_named(&detail, Some("detail"));
        root.set_visible_child_name("list");

        let page = Rc::new(RecentPage {
            root,
            recent: RefCell::new(Recent::new(requests.clone())),
            list,
            times: RefCell::new(Vec::new()),
            message,
            card,
            age,
            search_again,
            shown: RefCell::new(None),
            pending: Cell::new(false),
            item_header: RefCell::new(item_header),
            requests,
        });

        let weak = Rc::downgrade(&page);
        page.list.connect_row_activated(move |_, row| {
            if let Some(p) = weak.upgrade()
                && let Ok(i) = usize::try_from(row.index())
            {
                p.open(i);
            }
        });
        let weak = Rc::downgrade(&page);
        check.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.check_clipboard();
            }
        });
        let weak = Rc::downgrade(&page);
        back.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.back();
            }
        });
        let weak = Rc::downgrade(&page);
        page.search_again.connect_clicked(move |_| {
            if let Some(p) = weak.upgrade() {
                p.search_shown_again();
            }
        });
        page
    }

    pub fn set_item_header(&self, header: &str) {
        *self.item_header.borrow_mut() = header.to_string();
    }

    /// Add a finished check and redraw the list.
    pub fn record(&self, entry: Entry) {
        let shown = self.shown.borrow().as_deref() == Some(entry.item.raw.as_str());
        let checked = entry.checked_unix;
        self.recent.borrow_mut().record(entry);
        self.redraw();
        if shown && !self.pending.get() {
            self.age.set_text(&checked_text(checked, now_unix()));
        }
    }

    /// Rebuild the list rows (after a new check, or when currency icons arrive).
    pub fn redraw(&self) {
        while let Some(row) = self.list.row_at_index(0) {
            self.list.remove(&row);
        }
        let now = now_unix();
        let mut times = Vec::new();
        for e in self.recent.borrow().history().iter() {
            let row = gtk::Box::new(gtk::Orientation::Horizontal, 12);
            row.add_css_class("recent-row");
            let name =
                label(e.item.name.as_deref().unwrap_or(&e.item.base_type), &["row-title", "item-name"]);
            name.add_css_class(logic::rarity_class(e.item.rarity));
            name.set_wrap(false);
            name.set_ellipsize(gtk::pango::EllipsizeMode::End);
            name.set_hexpand(true);
            name.set_valign(gtk::Align::Center);
            row.append(&name);
            row.append(&price_widget(&e.result));
            let listed =
                label(&logic::format_listed(e.result.total_listed).unwrap_or_default(), &["muted", "small"]);
            listed.set_wrap(false);
            listed.set_width_chars(10);
            listed.set_xalign(1.0);
            listed.set_valign(gtk::Align::Center);
            row.append(&listed);
            let time = label(&state::ago(now - e.checked_unix), &["muted", "small"]);
            time.set_wrap(false);
            time.set_width_chars(10);
            time.set_xalign(1.0);
            time.set_valign(gtk::Align::Center);
            row.append(&time);
            times.push((time, e.checked_unix));
            let list_row = gtk::ListBoxRow::new();
            list_row.set_child(Some(&row));
            list_row.set_tooltip_text(Some("Open the price card"));
            self.list.append(&list_row);
        }
        *self.times.borrow_mut() = times;
    }

    /// Move the relative times on.
    pub fn tick(&self) {
        let now = now_unix();
        for (label, checked) in self.times.borrow().iter() {
            let text = state::ago(now - checked);
            if label.text() != text {
                label.set_text(&text);
            }
        }
        if self.pending.get() {
            return;
        }
        let shown = self.shown.borrow();
        if let Some(raw) = shown.as_deref()
            && let Some(e) = self.recent.borrow().history().iter().find(|e| e.item.raw == raw)
        {
            let text = checked_text(e.checked_unix, now);
            if self.age.text() != text {
                self.age.set_text(&text);
            }
        }
    }

    /// Show entry `index` of the list in the card.
    pub(super) fn open(&self, index: usize) {
        let recent = self.recent.borrow();
        let Some(e) = recent.history().get(index) else { return };
        self.pending.set(false);
        *self.shown.borrow_mut() = Some(e.item.raw.clone());
        self.card.show_result(&e.item, &e.plan, &e.result);
        self.age.set_text(&checked_text(e.checked_unix, now_unix()));
        self.search_again.set_sensitive(true);
        self.root.set_visible_child_name("detail");
    }

    fn search_shown_again(&self) {
        let shown = self.shown.borrow().clone();
        let recent = self.recent.borrow();
        let Some(index) = shown.and_then(|raw| recent.history().iter().position(|e| e.item.raw == raw))
        else {
            return;
        };
        if recent.search_again(index) {
            self.pending.set(true);
            self.search_again.set_sensitive(false);
            self.age.set_text("Checking…");
        }
    }

    /// A check started here is running.
    pub fn show_loading(&self, item: &Item) {
        self.pending.set(true);
        *self.shown.borrow_mut() = Some(item.raw.clone());
        self.message.set_visible(false);
        self.card.show_loading(item);
        self.age.set_text("Checking…");
        self.search_again.set_sensitive(false);
        self.root.set_visible_child_name("detail");
    }

    pub fn show_result(&self, item: &Item, plan: &QueryPlan, result: &PriceResult) {
        self.pending.set(false);
        *self.shown.borrow_mut() = Some(item.raw.clone());
        self.card.show_result(item, plan, result);
        self.search_again.set_sensitive(true);
        self.root.set_visible_child_name("detail");
    }

    pub fn show_error(
        &self,
        kind: ErrorKind,
        message: &str,
        detail: Option<&str>,
        retry_after_s: Option<u64>,
    ) {
        self.pending.set(false);
        self.card.show_error(kind, message, detail, retry_after_s);
        self.age.set_text("");
        self.search_again.set_sensitive(self.shown.borrow().is_some());
        self.root.set_visible_child_name("detail");
    }

    /// Price the item text on the clipboard. Only item text is sent to the core.
    pub fn check_clipboard(self: &Rc<Self>) {
        let clipboard = self.root.clipboard();
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            let text = clipboard.read_text_future().await.ok().flatten();
            let Some(p) = weak.upgrade() else { return };
            match text {
                Some(t) if t.trim_start().starts_with(p.item_header.borrow().as_str()) => {
                    p.message.set_visible(false);
                    p.card.clear_item();
                    send_request(
                        &p.requests,
                        UiRequest::CheckText { text: t.to_string(), origin: Origin::Window },
                    );
                }
                _ => {
                    p.root.set_visible_child_name("list");
                    p.message.set_text(NO_ITEM_TEXT);
                    p.message.set_visible(true);
                }
            }
        });
    }

    /// Leave the card for the list; false when the list is already shown.
    pub fn back(&self) -> bool {
        if self.root.visible_child_name().as_deref() != Some("detail") {
            return false;
        }
        self.root.set_visible_child_name("list");
        true
    }
}
