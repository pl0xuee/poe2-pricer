//! The overlay: one reused undecorated window, a wlr-layer-shell surface on the overlay
//! layer when the backend asks for one and the compositor supports it, an X11 popup at the
//! cursor when it asks for that and GTK runs on X11, otherwise a plain window. The surface is
//! chosen at the first showing, from the backend's `Capabilities`.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::prelude::*;
use gtk::{gdk, glib};
use gtk4_layer_shell::{Edge, KeyboardMode, Layer, LayerShell};

use super::card::{Card, CardCallbacks, CardKind};
use super::logic;
use super::send_request;
use super::x11_popup;
use crate::desktop::backend::{Capabilities, OverlayKind};
use crate::protocol::{Anchor, Origin, UiEvent, UiRequest};

/// Toasts close after this long.
const TOAST_TIMEOUT_S: u32 = 2;
/// While a price is loading the card stays at least this long, so a slow (rate-limited)
/// search is not closed under the user; a stuck one still goes away eventually.
const LOADING_TIMEOUT_S: u32 = 30;

pub(crate) struct Overlay {
    window: gtk::Window,
    card: Rc<Card>,
    /// Window is a working layer surface; None until the first showing picks the surface.
    layer: Cell<Option<bool>>,
    /// Window is an X11 popup (see `x11_popup`), placed by us rather than the window manager.
    popup: Cell<bool>,
    /// What the desktop backend can do. Until it says, what Hyprland does.
    caps: RefCell<Capabilities>,
    requests: async_channel::Sender<UiRequest>,
    /// `overlay_timeout_s`; follows config changes.
    timeout_s: Cell<u32>,
    visible: Cell<bool>,
    /// Current showing: its number for `Closed`, and whether the user closed it (then a
    /// Result only updates the card, and a late Error of the closed check stays hidden).
    showing: RefCell<logic::Showing>,
    /// Side of the cursor chosen for this showing (true = above); kept while the card grows
    /// from loading to result so it doesn't jump.
    flip_y: Cell<Option<bool>>,
    details: Cell<bool>,
    /// ShowDetails arrived while loading: open details when the Result comes.
    details_pending: Cell<bool>,
    hovered: Cell<bool>,
    timer_gen: Cell<u64>,
    timer_secs: Cell<u32>,
    anchor: RefCell<Option<Anchor>>,
}

/// Where a showing goes: see [`Overlay::target`].
struct Target {
    anchor: Anchor,
    monitor: Option<gdk::Monitor>,
    mon_w: i32,
    mon_h: i32,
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
        window.set_title(Some("poe2-pricer"));
        window.set_decorated(false);
        window.set_resizable(false);
        window.add_css_class("poe2-pricer-overlay");

        let overlay = Rc::new_cyclic(|weak: &std::rc::Weak<Overlay>| {
            let (w1, w2, w3) = (weak.clone(), weak.clone(), weak.clone());
            let (w4, w5) = (weak.clone(), weak.clone());
            let card = Card::new(CardCallbacks {
                on_details: Box::new(move |_: &Card| {
                    if let Some(o) = w1.upgrade() {
                        o.enter_details();
                    }
                }),
                on_open_url: Box::new(move |url| {
                    if let Some(o) = w2.upgrade() {
                        send_request(&o.requests, UiRequest::OpenUrl { url, origin: Origin::Overlay });
                        // Hand the keyboard (details grab, Enter/Esc submap binds) to the
                        // browser: close the card after the OpenUrl so the order is kept.
                        o.close(true);
                    }
                }),
                on_open_search: Box::new(move |plan| {
                    if let Some(o) = w4.upgrade() {
                        send_request(&o.requests, UiRequest::OpenSearch { plan, origin: Origin::Overlay });
                        o.close(true);
                    }
                }),
                on_search: Box::new(move |item, plan| {
                    if let Some(o) = w3.upgrade() {
                        send_request(&o.requests, UiRequest::Search { item, plan, origin: Origin::Overlay });
                        o.refit();
                    }
                }),
                on_retry: Box::new(move |_, _| {
                    if let Some(o) = w5.upgrade() {
                        send_request(&o.requests, UiRequest::Retry { origin: Origin::Overlay });
                        o.refit();
                    }
                }),
            });
            Overlay {
                window: window.clone(),
                card,
                layer: Cell::new(None),
                popup: Cell::new(false),
                caps: RefCell::new(Capabilities {
                    modal_keys: true,
                    click_outside: true,
                    cursor: true,
                    overlay: OverlayKind::LayerShell,
                    ..Capabilities::default()
                }),
                requests,
                timeout_s: Cell::new(timeout_s),
                visible: Cell::new(false),
                showing: RefCell::new(logic::Showing::default()),
                flip_y: Cell::new(None),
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
                o.close(true);
            }
            glib::Propagation::Stop
        });

        // Escape works whenever the window has keyboard focus (details mode, a clicked card
        // without modal keys, or a plain window). Capture phase so entries can't swallow it.
        // Enter opens details from the compact card, where the backend binds no keys, unless
        // a focused button should get it.
        let keys = gtk::EventControllerKey::new();
        keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(&overlay);
        keys.connect_key_pressed(move |_, key, _, state| {
            let Some(o) = weak.upgrade() else {
                return glib::Propagation::Proceed;
            };
            let enter = key == gdk::Key::Return || key == gdk::Key::KP_Enter;
            if key == gdk::Key::Escape {
                o.close(true);
                return glib::Propagation::Stop;
            }
            if enter && !state.contains(gdk::ModifierType::CONTROL_MASK) && o.enter_opens_details() {
                o.showing.borrow_mut().reopen();
                o.enter_details();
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

    /// The card, for the display smoke test.
    #[cfg(all(test, poe2_pricer_display_tests))]
    pub(super) fn test_card(&self) -> Rc<Card> {
        self.card.clone()
    }

    pub fn handle(self: &Rc<Self>, event: UiEvent) {
        match event {
            UiEvent::Loading { item, anchor, seq, .. } => {
                if let Some(a) = anchor {
                    *self.anchor.borrow_mut() = Some(a);
                }
                // A details re-search of the shown item keeps details mode; anything else is
                // a new check and starts compact.
                let keep_details = self.details.get() && self.visible.get() && self.card.is_same_item(&item);
                if !keep_details {
                    self.leave_details();
                    self.details_pending.set(false);
                    self.flip_y.set(None);
                }
                self.showing.borrow_mut().start(seq);
                if keep_details {
                    // The core entered the card submap (Esc/Enter bound) for the new check;
                    // the editor still has the keyboard, so switch it back.
                    send_request(&self.requests, UiRequest::DetailsOpened { seq });
                }
                self.card.show_loading(&item);
                self.show();
                let timeout_s = self.timeout_s.get();
                let secs = if timeout_s == 0 { 0 } else { timeout_s.max(LOADING_TIMEOUT_S) };
                self.arm_timer(secs);
            }
            UiEvent::Result { item, plan, result, .. } => {
                if self.card.kind() == CardKind::Loading && !self.card.is_same_item(&item) {
                    tracing::debug!("ignoring result for an item that is no longer shown");
                    return;
                }
                self.card.show_result(&item, &plan, &result);
                if !self.showing.borrow_mut().accept_result() {
                    return;
                }
                if self.details_pending.replace(false) {
                    self.enter_details();
                } else {
                    self.show();
                    self.arm_timer(self.timeout_s.get());
                }
            }
            UiEvent::Error { message, retry_after_s, kind, detail, .. } => {
                let pending = self.card.is_pending();
                self.card.show_error(kind, &message, detail.as_deref(), retry_after_s);
                self.details_pending.set(false);
                if !self.showing.borrow_mut().accept_error(Instant::now()) {
                    tracing::debug!("late error for a closed check; not shown");
                    return;
                }
                if !pending && self.leave_details() {
                    // Not the answer to the shown check: a standalone message, which
                    // starts compact (no editor, no keyboard grab).
                    self.details_closed();
                }
                self.show();
                self.arm_timer(self.timeout_s.get());
            }
            UiEvent::Toast { message, anchor, seq } => {
                if let Some(a) = anchor {
                    *self.anchor.borrow_mut() = Some(a);
                }
                let was_details = self.leave_details();
                self.details_pending.set(false);
                self.flip_y.set(None);
                self.showing.borrow_mut().start(seq);
                if was_details {
                    self.details_closed();
                }
                self.card.show_toast(&message);
                self.show();
                self.arm_timer(TOAST_TIMEOUT_S);
            }
            UiEvent::ShowDetails => {
                if self.details.get() || self.card.can_open_details() {
                    self.showing.borrow_mut().reopen();
                    self.enter_details();
                } else if self.card.kind() == CardKind::Loading {
                    self.details_pending.set(true);
                } else {
                    tracing::debug!("ShowDetails with no result to show; ignored");
                }
            }
            // A click somewhere: outside the card closes it (with `Closed`, so the core
            // leaves the submap); clicks on the card are its own.
            UiEvent::Click => {
                if self.visible.get() && !self.hovered.get() {
                    self.close(true);
                }
            }
            // The core closed it already: no `Closed` echo.
            UiEvent::Close => self.close(false),
            // For the app window (see `run_overlay`), not the card.
            UiEvent::ShowWindow { .. } => {}
            UiEvent::Capabilities(caps) => {
                *self.caps.borrow_mut() = caps;
                if self.is_layer() && !self.details.get() {
                    self.window.set_keyboard_mode(self.compact_keyboard());
                }
                self.update_hints();
            }
            UiEvent::IconsReady => {
                self.card.icons_ready();
                if self.visible.get() {
                    self.refit();
                }
            }
            UiEvent::Config(ui) => self.timeout_s.set(ui.overlay_timeout_s),
            UiEvent::Status(_) => {}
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

    /// Natural window height at width `w`.
    fn measure_height(&self, w: i32) -> i32 {
        let (min_h, nat_h, _, _) = self.window.measure(gtk::Orientation::Vertical, w);
        nat_h.max(min_h).max(1)
    }

    /// Size the window to the card's natural size and position it next to the cursor.
    fn refit(&self) {
        let width = self.card_width();
        self.card.root.set_size_request(width, -1);
        let (min_w, _, _, _) = self.window.measure(gtk::Orientation::Horizontal, -1);
        let w = width.max(min_w).max(1);
        let placed = self.is_layer() || self.popup.get();
        let target = if placed { self.target() } else { None };
        let mon_h = target.as_ref().map_or(0, |t| t.mon_h);
        let mut max = logic::FILTER_LIST_MAX_H;
        self.card.set_filter_max_height(max);
        let mut h = self.measure_height(w);
        if self.details.get() {
            // Shrink the filter list until the card (and its Search button) fits on the
            // monitor; each pass removes the remaining overflow.
            for _ in 0..4 {
                let list_h = self.card.filter_list_height(w);
                let next = logic::filter_list_max_height(max, h, list_h, mon_h);
                if next >= max {
                    break;
                }
                max = next;
                self.card.set_filter_max_height(max);
                h = self.measure_height(w);
            }
        }
        if mon_h > 0 {
            h = h.min(mon_h);
        }
        // gtk4-layer-shell sizes the surface from the default size (it falls back to the
        // natural size only when it is 0), so setting it also lets the card shrink.
        self.window.set_default_size(w, h);
        if placed {
            self.position(target, w, h);
        }
    }

    /// Cursor anchor, its monitor and the monitor's logical size (0 = unknown).
    fn target(&self) -> Option<Target> {
        let mut a = self.anchor.borrow().clone()?;
        if self.popup.get() {
            a = x11_popup::logical_anchor(&WidgetExt::display(&self.window), a);
        }
        let monitor = a.monitor.as_deref().and_then(find_monitor);
        if a.monitor.is_some() && monitor.is_none() {
            tracing::warn!(connector = ?a.monitor, "monitor not found; using the default");
        }
        let geometry = monitor.as_ref().map(|m| m.geometry());
        let mon_w = if a.monitor_width > 0 { a.monitor_width } else { geometry.map_or(0, |g| g.width()) };
        let mon_h = if a.monitor_height > 0 { a.monitor_height } else { geometry.map_or(0, |g| g.height()) };
        Some(Target { anchor: a, monitor, mon_w, mon_h })
    }

    fn position(&self, target: Option<Target>, w: i32, h: i32) {
        if self.popup.get() {
            self.place_popup(target, w, h);
            return;
        }
        let Some(t) = target else {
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
        if self.window.monitor() != t.monitor {
            self.window.set_monitor(t.monitor.as_ref());
        }
        let pl = self.placement(&t, w, h);
        self.window.set_anchor(Edge::Top, true);
        self.window.set_anchor(Edge::Left, true);
        self.window.set_anchor(Edge::Bottom, false);
        self.window.set_anchor(Edge::Right, false);
        self.window.set_margin(Edge::Left, pl.left);
        self.window.set_margin(Edge::Top, pl.top);
        self.window.set_margin(Edge::Bottom, 0);
        self.window.set_margin(Edge::Right, 0);
    }

    /// The card's place next to the cursor on the target's monitor.
    fn placement(&self, t: &Target, w: i32, h: i32) -> logic::Placement {
        let a = &t.anchor;
        // The vertical side is chosen once per showing, for the height a loading card will
        // grow to; later refits keep it and only clamp.
        let flip_y = match self.flip_y.get() {
            Some(f) => f,
            None => {
                let grows = self.card.kind() == CardKind::Loading;
                let f = logic::choose_flip_y(a.y, h, t.mon_h, grows);
                self.flip_y.set(Some(f));
                f
            }
        };
        logic::place_card_on(a.x, a.y, w, h, t.mon_w, t.mon_h, Some(flip_y))
    }

    /// Move the X11 popup next to the cursor; without a cursor position, centre it on the
    /// first monitor.
    fn place_popup(&self, target: Option<Target>, w: i32, h: i32) {
        let placed = match target {
            Some(t) => {
                let pl = self.placement(&t, w, h);
                x11_popup::place(&self.window, t.monitor.as_ref(), pl.left, pl.top)
            }
            None => {
                let monitors = WidgetExt::display(&self.window).monitors();
                let monitor = monitors.item(0).and_downcast::<gdk::Monitor>();
                let (mon_w, mon_h) =
                    monitor.as_ref().map_or((w, h), |m| (m.geometry().width(), m.geometry().height()));
                x11_popup::place(
                    &self.window,
                    monitor.as_ref(),
                    (mon_w - w).max(0) / 2,
                    (mon_h - h).max(0) / 2,
                )
            }
        };
        if let Err(e) = placed {
            tracing::warn!("cannot place the card: {e}");
        }
    }

    fn is_layer(&self) -> bool {
        self.layer.get() == Some(true)
    }

    /// Keyboard mode of the compact card: none when the backend binds Esc/Enter for it,
    /// otherwise the keyboard once the card is clicked.
    fn compact_keyboard(&self) -> KeyboardMode {
        if self.caps.borrow().modal_keys { KeyboardMode::None } else { KeyboardMode::OnDemand }
    }

    /// Pick the surface before the window is first shown: a layer surface only when the
    /// backend wants one and the compositor has wlr-layer-shell.
    fn init_surface(&self) {
        if self.layer.get().is_some() {
            return;
        }
        let kind = self.caps.borrow().overlay;
        let mut layer = false;
        match kind {
            OverlayKind::LayerShell if gtk4_layer_shell::is_supported() => {
                self.window.init_layer_shell();
                if self.window.is_layer_window() {
                    layer = true;
                    self.window.set_namespace(Some("poe2-pricer"));
                    self.window.set_layer(Layer::Overlay);
                    self.window.set_keyboard_mode(self.compact_keyboard());
                    // -1: ignore other surfaces' exclusive zones (bars), so margins are
                    // measured from the monitor edge like the cursor position, and push
                    // nothing aside.
                    self.window.set_exclusive_zone(-1);
                    self.window.set_anchor(Edge::Top, true);
                    self.window.set_anchor(Edge::Left, true);
                } else {
                    tracing::warn!("layer-shell init failed; using a normal window for the overlay");
                }
            }
            OverlayKind::LayerShell => {
                tracing::warn!(
                    "compositor does not support wlr-layer-shell; using a normal undecorated window"
                );
            }
            OverlayKind::X11Popup if x11_popup::is_x11(&WidgetExt::display(&self.window)) => {
                self.popup.set(true);
            }
            OverlayKind::X11Popup | OverlayKind::PlainWindow => {
                tracing::debug!(?kind, "overlay is a normal undecorated window");
            }
        }
        self.layer.set(Some(layer));
    }

    fn update_hints(&self) {
        let hints = logic::key_hints(&self.caps.borrow(), self.details.get(), self.card.can_open_details());
        self.card.set_hints(Some(hints));
    }

    fn show(&self) {
        self.init_surface();
        self.update_hints();
        if !self.visible.get() {
            // Reopened (e.g. ShowDetails or an error after a close): choose the side anew.
            self.flip_y.set(None);
        }
        self.refit();
        if !self.visible.replace(true) {
            self.hovered.set(false);
            if self.popup.get() {
                // Presenting asks for the keyboard focus; the popup takes it only for details.
                self.window.set_visible(true);
            } else {
                self.window.present();
            }
        }
    }

    /// Enter on the compact card opens the details, unless a focused button should get it.
    pub(super) fn enter_opens_details(&self) -> bool {
        let on_button = GtkWindowExt::focus(&self.window)
            .is_some_and(|w| w.ancestor(gtk::Button::static_type()).is_some());
        !self.details.get() && !on_button && self.card.can_open_details()
    }

    fn enter_details(self: &Rc<Self>) {
        if !self.card.set_details(true) {
            return;
        }
        let was = self.details.replace(true);
        self.details_pending.set(false);
        self.cancel_timer();
        if self.is_layer() {
            self.window.set_keyboard_mode(KeyboardMode::Exclusive);
        } else if self.popup.get() {
            x11_popup::take_focus(&self.window);
        }
        self.show();
        if !self.is_layer() && !self.popup.get() {
            self.window.present();
        }
        if !was {
            let seq = self.showing.borrow().seq();
            send_request(&self.requests, UiRequest::DetailsOpened { seq });
        }
    }

    /// Leave details mode (keyboard back to the game). True if it was in details mode.
    fn leave_details(&self) -> bool {
        let was = self.details.replace(false);
        if was {
            self.card.set_details(false);
            if self.is_layer() {
                self.window.set_keyboard_mode(self.compact_keyboard());
            } else if self.popup.get()
                && let Err(e) = x11_popup::return_focus(&self.window)
            {
                tracing::warn!("cannot give the keyboard back: {e}");
            }
            self.update_hints();
        }
        was
    }

    /// Details mode ended but a card stays up: tell the core so Esc is bound again.
    fn details_closed(&self) {
        let seq = self.showing.borrow().seq();
        send_request(&self.requests, UiRequest::DetailsClosed { seq });
    }

    /// Single close path: hides the window and, when `notify` (closed by the user or the
    /// timer, not by the core), sends `Closed` once per showing.
    fn close(&self, notify: bool) {
        self.details_pending.set(false);
        self.showing.borrow_mut().close(self.card.is_pending(), Instant::now());
        self.cancel_timer();
        if !self.visible.replace(false) {
            return;
        }
        self.window.set_visible(false);
        self.leave_details();
        if notify {
            let seq = self.showing.borrow().seq();
            send_request(&self.requests, UiRequest::Closed { seq });
        }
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
                o.close(true);
            }
        });
    }
}
