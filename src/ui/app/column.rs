//! Layout that keeps the window's content at a readable width. Tiling desktops can make the
//! window as wide as the screen; past [`MAX_WIDTH`] the content stays centred instead of
//! stretching.

use gtk::glib;
use gtk::prelude::*;
use gtk::subclass::prelude::*;

/// Widest the content gets.
pub const MAX_WIDTH: i32 = 820;

mod imp {
    use super::*;

    #[derive(Default)]
    pub struct ColumnLayout;

    #[glib::object_subclass]
    impl ObjectSubclass for ColumnLayout {
        const NAME: &'static str = "Poe2PricerColumnLayout";
        type Type = super::ColumnLayout;
        type ParentType = gtk::LayoutManager;
    }

    impl ObjectImpl for ColumnLayout {}

    impl LayoutManagerImpl for ColumnLayout {
        fn request_mode(&self, widget: &gtk::Widget) -> gtk::SizeRequestMode {
            widget.first_child().map_or(gtk::SizeRequestMode::ConstantSize, |c| c.request_mode())
        }

        fn measure(
            &self,
            widget: &gtk::Widget,
            orientation: gtk::Orientation,
            for_size: i32,
        ) -> (i32, i32, i32, i32) {
            let Some(child) = widget.first_child() else { return (0, 0, -1, -1) };
            let for_size = match orientation {
                gtk::Orientation::Vertical if for_size >= 0 => width_in(&child, for_size),
                _ => for_size,
            };
            let (min, nat, _, _) = child.measure(orientation, for_size);
            match orientation {
                gtk::Orientation::Horizontal => (min, nat.clamp(min, MAX_WIDTH.max(min)), -1, -1),
                _ => (min, nat, -1, -1),
            }
        }

        fn allocate(&self, widget: &gtk::Widget, width: i32, height: i32, baseline: i32) {
            if let Some(child) = widget.first_child() {
                let w = width_in(&child, width);
                child.size_allocate(&gtk::Allocation::new((width - w) / 2, 0, w, height), baseline);
            }
        }
    }
}

glib::wrapper! {
    /// Gives the container's only child at most [`MAX_WIDTH`], centred.
    pub struct ColumnLayout(ObjectSubclass<imp::ColumnLayout>) @extends gtk::LayoutManager;
}

/// Width of the column inside `width`: capped, but never below what `child` needs.
fn width_in(child: &gtk::Widget, width: i32) -> i32 {
    let (min, _, _, _) = child.measure(gtk::Orientation::Horizontal, -1);
    width.min(MAX_WIDTH.max(min))
}

/// `child` in a container laid out by [`ColumnLayout`].
pub fn centred(child: &impl IsA<gtk::Widget>) -> gtk::Box {
    let column = gtk::Box::new(gtk::Orientation::Vertical, 0);
    column.set_layout_manager(Some(glib::Object::new::<ColumnLayout>()));
    column.append(child);
    column
}
