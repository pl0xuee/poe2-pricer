//! Bundled display font (Cinzel, SIL Open Font License, see assets/fonts/Cinzel-OFL.txt).
//! Registered with Pango at startup so the overlay looks the same on every system without
//! installing anything. If registration fails the CSS falls back to the system serif font.

use gtk::prelude::*;
use pango::prelude::FontMapExt;

use crate::config::Config;

const CINZEL: &[u8] = include_bytes!("../../assets/fonts/Cinzel.ttf");

/// Write the font to the cache dir (once) and add it to the default font map.
/// Call after GTK is initialised and before building widgets.
pub fn register() {
    let dir = Config::cache_dir().join("fonts");
    let path = dir.join("Cinzel.ttf");
    let up_to_date = std::fs::metadata(&path).is_ok_and(|m| m.len() == CINZEL.len() as u64);
    if !up_to_date {
        let tmp = dir.join("Cinzel.ttf.tmp");
        let written = std::fs::create_dir_all(&dir)
            .and_then(|_| std::fs::write(&tmp, CINZEL))
            .and_then(|_| std::fs::rename(&tmp, &path));
        if let Err(e) = written {
            tracing::warn!("cannot write bundled font to {}: {e}", path.display());
            return;
        }
    }
    // GTK widgets all share the default Pango font map.
    let font_map = gtk::Label::new(None).pango_context().font_map();
    match font_map {
        Some(fm) => {
            if let Err(e) = fm.add_font_file(&path) {
                tracing::warn!("cannot register bundled font: {e}");
            }
        }
        None => tracing::warn!("no Pango font map; using system fonts"),
    }
}
