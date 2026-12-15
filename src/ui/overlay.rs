//! The overlay: one reused undecorated window, a wlr-layer-shell surface on the overlay
//! layer when the compositor supports it, otherwise a plain window.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};

use super::card::{Card, CardCallbacks, CardKind};
use super::logic;
use super::send_request;
use crate::protocol::{Anchor, UiEvent, UiRequest};

/// Toasts close after this long.
const TOAST_TIMEOUT_S: u32 = 2;
/// While a price is loading the card stays at least this long, so a slow (rate-limited)
/// search is not closed under the user; a stuck one still goes away eventually.
const LOADING_TIMEOUT_S: u32 = 30;

pub(crate) struct Overlay {
    window: gtk::Window,
    card: Rc<Card>,
    /// Window is a working layer surface.
    layer: bool,
    requests: async_channel::Sender<UiRequest>,
    timeout_s: u32,
    visible: Cell<bool>,
    /// Closed since the last Loading/Toast: Result/Error update the card but don't reopen it.
    dismissed: Cell<bool>,
    details: Cell<bool>,
    /// ShowDetails arrived while loading: open details when the Result comes.
    details_pending: Cell<bool>,
    hovered: Cell<bool>,
    timer_gen: Cell<u64>,
    timer_secs: Cell<u32>,
    anchor: RefCell<Option<Anchor>>,
}

/// Find the GdkMonitor with this connector name ("DP-1").
fn find_monitor(connector: &str) -> Option<gdk::Monitor> {
    let display = gdk::Display::default()?;
    let monitors = display.monitors();
    (0..monitors.n_items())
        .filter_map(|i| monitors.item(i))
        .filter_map(|o| o.downcast::<gdk::Monitor>().ok())
        .find(|m| m.connector().is_some_and(|c| c.as_str() == connector))
}

impl Overlay {
    pub fn new(
        app: &gtk::Application,
        timeout_s: u32,
        requests: async_channel::Sender<UiRequest>,
    ) -> Rc<Overlay> {
        let window = gtk::Window::new();
        window.set_application(Some(app));
        window.set_title(Some("poe-pc"));
        window.set_decorated(false);
        window.set_resizable(false);
        window.add_css_class("poe-pc-overlay");

        let mut layer = false;
        if gtk4_layer_shell::is_supported() {
            window.init_layer_shell();
            if window.is_layer_window() {
                layer = true;
                window.set_namespace(Some("poe-pc"));
                window.set_layer(Layer::Overlay);
                window.set_keyboard_mode(KeyboardMode::None);
                // -1: ignore other surfaces' exclusive zones (bars), so margins are measured
                // from the monitor edge like the cursor position, and push nothing aside.
                window.set_exclusive_zone(-1);
                window.set_anchor(Edge::Top, true);
                window.set_anchor(Edge::Left, true);
            } else {
                tracing::warn!("layer-shell init failed; using a normal window for the overlay");
            }
        } else {
            tracing::warn!(
                "compositor does not support wlr-layer-shell; using a normal undecorated window"
            );
        }

        let overlay = Rc::new_cyclic(|weak: &std::rc::Weak<Overlay>| {
            let (w1, w2, w3) = (weak.clone(), weak.clone(), weak.clone());
            let card = Card::new(CardCallbacks {
                on_details: Box::new(move |_: &Card| {
                    if let Some(o) = w1.upgrade() {
                        o.enter_details();
                    }
                }),
                on_open_url: Box::new(move |url| {
                    if let Some(o) = w2.upgrade() {
                        send_request(&o.requests, UiRequest::OpenUrl { url });
                    }
                }),
                on_search: Box::new(move |item, plan| {
                    if let Some(o) = w3.upgrade() {
                        send_request(&o.requests, UiRequest::Search { item, plan });
                        o.refit();
                    }
                }),
            });
            Overlay {
                window: window.clone(),
                card,
                layer,
                requests,
                timeout_s,
                visible: Cell::new(false),
                dismissed: Cell::new(false),
                details: Cell::new(false),
                details_pending: Cell::new(false),
                hovered: Cell::new(false),
                timer_gen: Cell::new(0),
                timer_secs: Cell::new(0),
                anchor: RefCell::new(None),
            }
        });
        window.set_child(Some(&overlay.card.root));

        // Window manager / compositor close: hide instead of destroy.
        let weak = Rc::downgrade(&overlay);
        window.connect_close_request(move |_| {
            if let Some(o) = weak.upgrade() {
                o.close();
            }
            glib::Propagation::Stop
        });

        // Escape works whenever the window has keyboard focus (details mode, or the
        // non-layer fallback). Capture phase so entries can't swallow it.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&overlay);
        keys.connect_key_pressed(move |_, key, _, _| {
            if key == gdk::Key::Escape {
                if let Some(o) = weak.upgrade() {
                    o.close();
                }
                return glib::Propagation::Stop;
            }
            glib::Propagation::Proceed
        });
        window.add_controller(keys);

        // Pause the auto-close timer while the pointer is over the card.
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(&overlay);
        motion.connect_enter(move |_, _, _| {
            if let Some(o) = weak.upgrade() {
                o.hovered.set(true);
                o.cancel_timer();
            }
        });
        let weak = Rc::downgrade(&overlay);
        motion.connect_leave(move |_| {
            if let Some(o) = weak.upgrade() {
                o.hovered.set(false);
                o.restart_timer();
            }
        });
        window.add_controller(motion);

        overlay
    }

    /// The overlay window (destroyed by the caller on shutdown).
    pub fn window(&self) -> gtk::Window {
        self.window.clone()
    }

    pub fn handle(self: &Rc<Self>, event: UiEvent) {
        match event {
            UiEvent::Loading { item, anchor } => {
                if let Some(a) = anchor {
                    *self.anchor.borrow_mut() = Some(a);
                }
                // A details re-search of the shown item keeps details mode; anything else is
                // a new check and starts compact.
                let keep_details =
                    self.details.get() && self.visible.get() && self.card.is_same_item(&item);
                if !keep_details {
                    self.leave_details();
                    self.details_pending.set(false);
                }
                self.dismissed.set(false);
                self.card.show_loading(&item);
                self.show();
                let secs = if self.timeout_s == 0 {
                    0
                } else {
                    self.timeout_s.max(LOADING_TIMEOUT_S)
                };
                self.arm_timer(secs);
            }
            UiEvent::Result { item, plan, result } => {
                if self.card.kind() == CardKind::Loading && !self.card.is_same_item(&item) {
                    tracing::debug!("ignoring result for an item that is no longer shown");
                    return;
                }
                self.card.show_result(&item, &plan, &result);
                if self.dismissed.get() {
                    return;
                }
                if self.details_pending.replace(false) {
                    self.enter_details();
                } else {
                    self.show();
                    self.arm_timer(self.timeout_s);
                }
            }
            UiEvent::Error {
                message,
                retry_after_s,
            } => {
                self.card.show_error(&message, retry_after_s);
                self.details_pending.set(false);
                if self.dismissed.get() {
                    return;
                }
                self.show();
                self.arm_timer(self.timeout_s);
            }
            UiEvent::Toast { message, anchor } => {
                if let Some(a) = anchor {
                    *self.anchor.borrow_mut() = Some(a);
                }
                self.leave_details();
                self.details_pending.set(false);
                self.dismissed.set(false);
                self.card.show_toast(&message);
                self.show();
                self.arm_timer(TOAST_TIMEOUT_S);
            }
            UiEvent::ShowDetails => {
                if self.card.has_plan() {
                    self.dismissed.set(false);
                    self.enter_details();
                } else if self.card.kind() == CardKind::Loading {
                    self.details_pending.set(true);
                } else {
                    tracing::debug!("ShowDetails with no result to show; ignored");
                }
            }
            UiEvent::Close => self.close(),
        }
    }

    fn card_width(&self) -> i32 {
        if self.card.kind() == CardKind::Toast {
            logic::TOAST_WIDTH
        } else if self.details.get() {
            logic::DETAILS_WIDTH
        } else {
            logic::CARD_WIDTH
        }
    }

    /// Size the window to the card's natural size and position it next to the cursor.
    fn refit(&self) {
        let width = self.card_width();
        self.card.root.set_size_request(width, -1);
        let (min_w, _, _, _) = self.window.measure(gtk::Orientation::Horizontal, -1);
        let w = width.max(min_w).max(1);
        let (min_h, nat_h, _, _) = self.window.measure(gtk::Orientation::Vertical, w);
        let h = nat_h.max(min_h).max(1);
        // gtk4-layer-shell sizes the surface from the default size (it falls back to the
        // natural size only when it is 0), so setting it also lets the card shrink.
        self.window.set_default_size(w, h);
        if self.layer {
            self.position(w, h);
        }
    }

    fn position(&self, w: i32, h: i32) {
        let anchor = self.anchor.borrow().clone();
        let Some(a) = anchor else {
            // No cursor position known: centred on the compositor's choice of monitor.
            for edge in [Edge::Top, Edge::Left, Edge::Bottom, Edge::Right] {
                self.window.set_anchor(edge, false);
                self.window.set_margin(edge, 0);
            }
            if self.window.monitor().is_some() {
                self.window.set_monitor(None);
            }
            return;
        };
        let monitor = a.monitor.as_deref().and_then(find_monitor);
        if a.monitor.is_some() && monitor.is_none() {
            tracing::warn!(connector = ?a.monitor, "monitor not found; using the default");
        }
        if self.window.monitor() != monitor {
            self.window.set_monitor(monitor.as_ref());
        }
        let geometry = monitor.as_ref().map(|m| m.geometry());
        let mon_w = if a.monitor_width > 0 {
            a.monitor_width
        } else {
            geometry.map_or(0, |g| g.width())
        };
        let mon_h = if a.monitor_height > 0 {
            a.monitor_height
        } else {
            geometry.map_or(0, |g| g.height())
        };
        let pl = logic::place_card(a.x, a.y, w, h, mon_w, mon_h);
        self.window.set_anchor(Edge::Top, true);
        self.window.set_anchor(Edge::Left, true);
        self.window.set_anchor(Edge::Bottom, false);
        self.window.set_anchor(Edge::Right, false);
        self.window.set_margin(Edge::Left, pl.left);
        self.window.set_margin(Edge::Top, pl.top);
        self.window.set_margin(Edge::Bottom, 0);
        self.window.set_margin(Edge::Right, 0);
    }

    fn show(&self) {
        self.refit();
        if !self.visible.replace(true) {
            self.hovered.set(false);
            self.window.present();
        }
    }

    fn enter_details(self: &Rc<Self>) {
        if !self.card.set_details(true) {
            return;
        }
        let was = self.details.replace(true);
        self.details_pending.set(false);
        self.cancel_timer();
        if self.layer {
            self.window.set_keyboard_mode(KeyboardMode::Exclusive);
        }
        self.show();
        if !was {
            send_request(&self.requests, UiRequest::DetailsOpened);
        }
    }

    fn leave_details(&self) {
        if self.details.replace(false) {
            self.card.set_details(false);
            if self.layer {
                self.window.set_keyboard_mode(KeyboardMode::None);
            }
        }
    }

    /// Single close path: hides the window and sends `Closed` once per showing.
    fn close(&self) {
        self.details_pending.set(false);
        self.dismissed.set(true);
        self.cancel_timer();
        if !self.visible.replace(false) {
            return;
        }
        self.window.set_visible(false);
        self.leave_details();
        send_request(&self.requests, UiRequest::Closed);
    }

    fn cancel_timer(&self) {
        self.timer_gen.set(self.timer_gen.get().wrapping_add(1));
    }

    fn arm_timer(self: &Rc<Self>, secs: u32) {
        self.timer_secs.set(secs);
        self.restart_timer();
    }

    /// (Re)start the auto-close timer with the current duration. Compact mode only,
    /// not while hovered; 0 = never.
    fn restart_timer(self: &Rc<Self>) {
        self.cancel_timer();
        let secs = self.timer_secs.get();
        if !self.visible.get() || self.details.get() || self.hovered.get() || secs == 0 {
            return;
        }
        let generation = self.timer_gen.get();
        let weak = Rc::downgrade(self);
        glib::timeout_add_local_once(Duration::from_secs(u64::from(secs)), move || {
            if let Some(o) = weak.upgrade()
                && o.timer_gen.get() == generation
            {
                o.close();
            }
        });
    }
}
