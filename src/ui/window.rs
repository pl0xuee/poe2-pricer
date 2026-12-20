//! Fallback window: paste item text, press Check (or Ctrl+Enter), see the same card.

use std::rc::Rc;

use gtk::prelude::*;
use gtk::{gdk, glib};

use super::card::{Card, CardCallbacks};
use super::send_request;
use crate::protocol::{Origin, UiEvent, UiRequest};

pub(crate) struct PasteWindow {
    pub window: gtk::ApplicationWindow,
    card: Rc<Card>,
}

impl PasteWindow {
    pub fn new(app: &gtk::Application, requests: async_channel::Sender<UiRequest>) -> Rc<Self> {
        let window = gtk::ApplicationWindow::new(app);
        window.set_title(Some("poe2-pricer"));
        window.set_default_size(520, 720);
        window.add_css_class("poe-window");

        let (r1, r2, r3, r4) = (requests.clone(), requests.clone(), requests.clone(), requests.clone());
        let card = Card::new(CardCallbacks {
            // Details button: open the editor in place.
            on_details: Box::new(|card: &Card| {
                card.set_details(true);
            }),
            on_open_url: Box::new(move |url| send_request(&r1, UiRequest::OpenUrl { url })),
            on_open_search: Box::new(move |plan| send_request(&r3, UiRequest::OpenSearch { plan })),
            on_search: Box::new(move |item, plan| {
                send_request(&r2, UiRequest::Search { item, plan, origin: Origin::Window })
            }),
            // `Retry` carries no origin, so ask again for this window's own item.
            on_retry: Box::new(move |item, plan| {
                let request = match plan {
                    Some(plan) => UiRequest::Search {
                        item: Box::new(item.clone()),
                        plan: Box::new(plan.clone()),
                        origin: Origin::Window,
                    },
                    None => UiRequest::CheckText { text: item.raw.clone(), origin: Origin::Window },
                };
                send_request(&r4, request);
            }),
        });

        let outer = gtk::Box::new(gtk::Orientation::Vertical, 8);
        outer.set_margin_top(10);
        outer.set_margin_bottom(10);
        outer.set_margin_start(10);
        outer.set_margin_end(10);

        let hint = gtk::Label::new(Some(
            "Paste item text copied in game (Ctrl+Alt+C), then press Check (Ctrl+Enter).",
        ));
        hint.set_xalign(0.0);
        hint.set_wrap(true);
        hint.add_css_class("paste-hint");
        outer.append(&hint);

        let text = gtk::TextView::new();
        text.set_monospace(true);
        text.set_wrap_mode(gtk::WrapMode::WordChar);
        text.set_accepts_tab(false);
        let text_scroll = gtk::ScrolledWindow::new();
        text_scroll.set_min_content_height(140);
        text_scroll.set_policy(gtk::PolicyType::Automatic, gtk::PolicyType::Automatic);
        text_scroll.set_child(Some(&text));
        text_scroll.add_css_class("poe-paste");
        text_scroll.set_has_frame(true);
        outer.append(&text_scroll);

        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 6);
        buttons.set_halign(gtk::Align::End);
        let clear = gtk::Button::with_label("Clear");
        let check = gtk::Button::with_label("Check");
        check.add_css_class("suggested-action");
        buttons.append(&clear);
        buttons.append(&check);
        outer.append(&buttons);

        // One scroller for the whole card; the editor's own filter scroller is turned off,
        // since a nested one would only get its minimum height.
        card.set_filters_scroll(false);
        let card_scroll = gtk::ScrolledWindow::new();
        card_scroll.set_policy(gtk::PolicyType::Never, gtk::PolicyType::Automatic);
        card_scroll.set_vexpand(true);
        card_scroll.set_child(Some(&card.root));
        outer.append(&card_scroll);

        window.set_child(Some(&outer));

        let do_check = {
            let text = text.clone();
            let requests = requests.clone();
            let card = card.clone();
            move || {
                let buffer = text.buffer();
                let (start, end) = buffer.bounds();
                let s = buffer.text(&start, &end, false).to_string();
                if s.trim().is_empty() {
                    card.show_toast("Paste item text first");
                    return;
                }
                send_request(&requests, UiRequest::CheckText { text: s, origin: Origin::Window });
            }
        };
        let do_check = Rc::new(do_check);

        let f = do_check.clone();
        check.connect_clicked(move |_| f());

        let buffer = text.buffer();
        clear.connect_clicked(move |_| buffer.set_text(""));

        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let f = do_check.clone();
        keys.connect_key_pressed(move |_, key, _, state| {
            let enter = key == gdk::Key::Return || key == gdk::Key::KP_Enter;
            if enter && state.contains(gdk::ModifierType::CONTROL_MASK) {
                f();
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        text.add_controller(keys);

        Rc::new(PasteWindow { window, card })
    }

    /// The card, for the display smoke test.
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_card(&self) -> Rc<Card> {
        self.card.clone()
    }

    pub fn handle(&self, event: UiEvent) {
        match event {
            UiEvent::Loading { item, .. } => self.card.show_loading(&item),
            UiEvent::Result { item, plan, result, .. } => self.card.show_result(&item, &plan, &result),
            UiEvent::Error { message, retry_after_s, kind, detail, .. } => {
                self.card.show_error(kind, &message, detail.as_deref(), retry_after_s)
            }
            UiEvent::Toast { message, .. } => self.card.show_toast(&message),
            UiEvent::ShowDetails => {
                self.card.set_details(true);
            }
            // The window is closed by the user, not by the daemon.
            UiEvent::Close | UiEvent::Click => {}
            UiEvent::ShowWindow { .. } => self.window.present(),
            UiEvent::IconsReady => self.card.icons_ready(),
            UiEvent::Status(_) | UiEvent::Capabilities(_) | UiEvent::Config(_) => {}
        }
    }
}
