//! The card as an X11 popup, for Xorg sessions: an override-redirect window, which the window
//! manager neither frames nor places, moved next to the cursor. GTK 4 has no API for either,
//! so both are set on the surface's X window over a connection of our own.

use gdk4_x11::{X11Display, X11Surface};
use gtk::gdk;
use gtk::prelude::*;
use std::cell::RefCell;
use x11rb::connection::Connection;
use x11rb::errors::ConnectionError;
use x11rb::protocol::xproto::{ChangeWindowAttributesAux, ConfigureWindowAux, ConnectionExt as _};
use x11rb::rust_connection::RustConnection;

thread_local! {
    /// Connection to the X display GTK uses (by name), opened on first use.
    static CONN: RefCell<Option<(String, RustConnection)>> = const { RefCell::new(None) };
}

/// Is GTK running on X11, so the card can be an X11 popup?
pub fn is_x11(display: &gdk::Display) -> bool {
    display.is::<X11Display>()
}

/// Show `window` as a popup with its top-left corner at `left`, `top`: logical pixels relative
/// to `monitor` (or to the screen when None). The window manager only honours
/// override-redirect when a window is mapped, so call this before the window is first shown;
/// later calls move it.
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
    let xid = surface.downcast_ref::<X11Surface>().ok_or("the window is not an X11 window")?.xid();
    let xid = u32::try_from(xid).map_err(|_| format!("invalid X window id {xid}"))?;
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
        conn.flush()
    })
}

fn with_conn<T>(
    display: &gdk::Display,
    f: impl FnOnce(&RustConnection) -> Result<T, ConnectionError>,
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

/// Needs an X server without a window manager (e.g. `Xvfb :5`) and GTK's X11 backend:
/// `GDK_BACKEND=x11 DISPLAY=:5 RUSTFLAGS="--cfg poe2_pricer_display_tests" cargo test --lib
/// ui::x11_popup -- --ignored`.
#[cfg(all(test, poe2_pricer_display_tests))]
mod tests {
    use super::*;
    use gtk::glib;
    use std::time::{Duration, Instant};
    use x11rb::protocol::xproto::MapState;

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
    fn window_becomes_a_placed_popup() {
        gtk::init().expect("X display available");
        assert!(is_x11(&gdk::Display::default().unwrap()), "run with GDK_BACKEND=x11");
        let win = gtk::Window::new();
        win.set_default_size(200, 100);
        place(&win, None, 120, 80).unwrap();
        win.present();
        let xid = win.surface().unwrap().downcast::<X11Surface>().unwrap().xid() as u32;
        let (conn, screen) = x11rb::connect(None).unwrap();
        let root = conn.setup().roots[screen].root;
        let mapped =
            || conn.get_window_attributes(xid).unwrap().reply().unwrap().map_state == MapState::VIEWABLE;
        pump_until(mapped);
        assert!(conn.get_window_attributes(xid).unwrap().reply().unwrap().override_redirect);
        let origin = || {
            let r = conn.translate_coordinates(xid, root, 0, 0).unwrap().reply().unwrap();
            (r.dst_x, r.dst_y)
        };
        pump_until(|| origin() == (120, 80));

        place(&win, None, 300, 200).unwrap();
        pump_until(|| origin() == (300, 200));
    }
}
