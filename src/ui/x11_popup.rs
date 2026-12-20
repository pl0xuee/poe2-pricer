//! The card as an X11 popup, for Xorg sessions: an override-redirect window, which the window
//! manager neither frames, places nor focuses. GTK 4 has no API for any of it, so the popup is
//! set up, moved and given the keyboard on the surface's X window over a connection of our own.

use crate::protocol::Anchor;
use gdk4_x11::{X11Display, X11Surface};
use gtk::gdk;
use gtk::prelude::*;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use x11rb::CURRENT_TIME;
use x11rb::connection::Connection;
use x11rb::errors::ReplyError;
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt as _, InputFocus, Window,
};
use x11rb::rust_connection::RustConnection;

thread_local! {
    /// Connection to the X display GTK uses (by name), opened on first use.
    static CONN: RefCell<Option<(String, RustConnection)>> = const { RefCell::new(None) };
    /// The window that had the keyboard before [`take_focus`].
    static FOCUS_BEFORE: Cell<Option<Window>> = const { Cell::new(None) };
}

/// Is GTK running on X11, so the card can be an X11 popup?
pub fn is_x11(display: &gdk::Display) -> bool {
    display.is::<X11Display>()
}

/// The X11 bridge reports the cursor in X pixels; GTK lays out in logical pixels, which are
/// larger when GTK scales its UI (`GDK_SCALE`). Converts `anchor` from the first to the second.
pub fn logical_anchor(display: &gdk::Display, anchor: Anchor) -> Anchor {
    let monitors = display.monitors();
    let monitors: Vec<gdk::Monitor> =
        (0..monitors.n_items()).filter_map(|i| monitors.item(i).and_downcast()).collect();
    let scale = monitors
        .iter()
        .find(|m| m.connector().is_some_and(|c| Some(c.as_str()) == anchor.monitor.as_deref()))
        .or(monitors.first())
        .map_or(1, |m| m.scale_factor());
    scaled_down(anchor, scale)
}

fn scaled_down(anchor: Anchor, scale: i32) -> Anchor {
    let scale = scale.max(1);
    Anchor {
        x: anchor.x / scale,
        y: anchor.y / scale,
        monitor_width: anchor.monitor_width / scale,
        monitor_height: anchor.monitor_height / scale,
        ..anchor
    }
}

/// Show `window` as a popup with its top-left corner at `left`, `top`: logical pixels relative
/// to `monitor` (or to the screen when None), as from [`logical_anchor`]. The window manager
/// only honours override-redirect when a window is mapped, so call this before the window is
/// first shown; later calls move it.
pub fn place(
    window: &gtk::Window,
    monitor: Option<&gdk::Monitor>,
    left: i32,
    top: i32,
) -> Result<(), String> {
    if !window.is_realized() {
        WidgetExt::realize(window);
    }
    let surface = window.surface().ok_or("the window has no surface")?;
    let xid = xid(&surface)?;
    let (mx, my) = monitor.map_or((0, 0), |m| {
        let g = m.geometry();
        (g.x(), g.y())
    });
    // Monitor geometry is in logical pixels; X11 positions are device pixels.
    let scale = surface.scale_factor();
    let (x, y) = ((mx + left) * scale, (my + top) * scale);
    with_conn(&WidgetExt::display(window), |conn| {
        conn.change_window_attributes(xid, &ChangeWindowAttributesAux::new().override_redirect(1))?;
        conn.configure_window(xid, &ConfigureWindowAux::new().x(x).y(y))?;
        Ok(conn.flush()?)
    })
}

/// Give `window` the keyboard, so the details view can be typed in. The window manager won't
/// focus an override-redirect window, so it takes the focus itself; [`return_focus`] gives it
/// back. When the window is not mapped yet, this happens once it is.
pub fn take_focus(window: &gtk::Window) {
    if window.is_mapped() {
        focus_now(window);
        return;
    }
    let handler = Rc::new(Cell::new(None));
    let once = handler.clone();
    let id = window.connect_map(move |window| {
        if let Some(id) = once.take() {
            window.disconnect(id);
        }
        focus_now(window);
    });
    handler.set(Some(id));
}

fn focus_now(window: &gtk::Window) {
    if let Err(e) = set_focus(window) {
        tracing::warn!("cannot give the card the keyboard: {e}");
    }
}

fn set_focus(window: &gtk::Window) -> Result<(), String> {
    let xid = xid(&window.surface().ok_or("the window has no surface")?)?;
    let display = WidgetExt::display(window);
    // Read before GTK's pending requests go out: without a window manager GTK focuses the
    // window itself.
    let before = with_conn(&display, |conn| Ok(conn.get_input_focus()?.reply()?.focus))?;
    if before != xid {
        FOCUS_BEFORE.set(Some(before));
    }
    // GTK maps the window over its own connection: make sure the server has done that first.
    display.sync();
    with_conn(&display, |conn| conn.set_input_focus(InputFocus::PARENT, xid, CURRENT_TIME)?.check())
}

/// Give the keyboard back to the window that had it before [`take_focus`]. Does nothing when
/// the focus has moved on since, other than back to the root window when `window` was hidden.
pub fn return_focus(window: &gtk::Window) -> Result<(), String> {
    let Some(before) = FOCUS_BEFORE.take() else {
        return Ok(());
    };
    let ours = window.surface().and_then(|s| xid(&s).ok());
    with_conn(&WidgetExt::display(window), |conn| {
        let now = conn.get_input_focus()?.reply()?.focus;
        let is_root = conn.setup().roots.iter().any(|s| s.root == now);
        if Some(now) != ours && !is_root {
            return Ok(());
        }
        conn.set_input_focus(InputFocus::PARENT, before, CURRENT_TIME)?.check()
    })
}

fn xid(surface: &gdk::Surface) -> Result<Window, String> {
    let xid = surface.downcast_ref::<X11Surface>().ok_or("the window is not an X11 window")?.xid();
    u32::try_from(xid).map_err(|_| format!("invalid X window id {xid}"))
}

fn with_conn<T>(
    display: &gdk::Display,
    f: impl FnOnce(&RustConnection) -> Result<T, ReplyError>,
) -> Result<T, String> {
    let name = display.name().to_string();
    CONN.with_borrow_mut(|slot| {
        let (name, conn) = match slot.take() {
            Some((open, conn)) if open == name => (open, conn),
            _ => {
                let (conn, _) = x11rb::connect(Some(&name))
                    .map_err(|e| format!("Cannot connect to the X server: {e}"))?;
                (name, conn)
            }
        };
        let r = f(&conn).map_err(|e| format!("X11: {e}"));
        *slot = Some((name, conn));
        r
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn anchors_scale_down_to_logical_pixels() {
        let anchor = Anchor {
            monitor: Some("DP-1".into()),
            x: 1000,
            y: 501,
            monitor_width: 2560,
            monitor_height: 1440,
        };
        let half = Anchor { x: 500, y: 250, monitor_width: 1280, monitor_height: 720, ..anchor.clone() };
        assert_eq!(scaled_down(anchor.clone(), 2), half);
        assert_eq!(scaled_down(anchor.clone(), 1), anchor);
        assert_eq!(scaled_down(anchor.clone(), 0), anchor);
    }

    /// Needs an X server without a window manager (e.g. `Xvfb :5`) and GTK's X11 backend:
    /// `GDK_BACKEND=x11 DISPLAY=:5 RUSTFLAGS="--cfg poe2_pricer_display_tests" cargo test
    /// --lib ui::x11_popup -- --ignored`.
    #[cfg(poe2_pricer_display_tests)]
    mod display {
        use super::*;
        use gtk::glib;
        use std::time::{Duration, Instant};
        use x11rb::COPY_DEPTH_FROM_PARENT;
        use x11rb::protocol::xproto::{CreateWindowAux, MapState, WindowClass};

        fn pump_until(mut done: impl FnMut() -> bool) {
            let ctx = glib::MainContext::default();
            let end = Instant::now() + Duration::from_secs(5);
            while !done() {
                assert!(Instant::now() < end, "timed out");
                while ctx.iteration(false) {}
                std::thread::sleep(Duration::from_millis(10));
            }
        }

        #[test]
        #[ignore = "needs an X server"]
        fn window_becomes_a_placed_popup_that_takes_the_keyboard() {
            gtk::init().expect("X display available");
            assert!(is_x11(&gdk::Display::default().unwrap()), "run with GDK_BACKEND=x11");
            let (conn, screen) = x11rb::connect(None).unwrap();
            let root = conn.setup().roots[screen].root;

            // A window that has the keyboard, as the game would.
            let game = conn.generate_id().unwrap();
            let aux = CreateWindowAux::new();
            conn.create_window(
                COPY_DEPTH_FROM_PARENT,
                game,
                root,
                0,
                0,
                50,
                50,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &aux,
            )
            .unwrap();
            conn.map_window(game).unwrap();
            conn.set_input_focus(InputFocus::PARENT, game, CURRENT_TIME).unwrap().check().unwrap();
            let focus = || conn.get_input_focus().unwrap().reply().unwrap().focus;

            let win = gtk::Window::new();
            win.set_default_size(200, 100);
            place(&win, None, 120, 80).unwrap();
            // Asked before the window is shown: it takes the keyboard once mapped.
            take_focus(&win);
            win.present();
            let xid = win.surface().unwrap().downcast::<X11Surface>().unwrap().xid() as u32;
            let mapped =
                || conn.get_window_attributes(xid).unwrap().reply().unwrap().map_state == MapState::VIEWABLE;
            pump_until(mapped);
            assert!(conn.get_window_attributes(xid).unwrap().reply().unwrap().override_redirect);
            let origin = || {
                let r = conn.translate_coordinates(xid, root, 0, 0).unwrap().reply().unwrap();
                (r.dst_x, r.dst_y)
            };
            pump_until(|| origin() == (120, 80));
            pump_until(|| focus() == xid);

            place(&win, None, 300, 200).unwrap();
            pump_until(|| origin() == (300, 200));

            return_focus(&win).unwrap();
            assert_eq!(focus(), game);
            // Taken again while shown, and given back after the window is hidden.
            take_focus(&win);
            assert_eq!(focus(), xid);
            win.set_visible(false);
            pump_until(|| !mapped());
            return_focus(&win).unwrap();
            assert_eq!(focus(), game);
        }
    }
}
