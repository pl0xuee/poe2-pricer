//! Keyboard shortcuts: one parsed form for the config keys, the desktop binds written by
//! `setup` and the key presses sent to the game.
//!
//! Two spellings are accepted: "Ctrl+Alt+D" and Hyprland's "CTRL ALT, D" (the form older
//! config files use). Each desktop gets its own rendering.

use bitflags::bitflags;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::str::FromStr;

bitflags! {
    /// Modifier keys. The bit values are the X11 modifier masks.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
    pub struct Mods: u16 {
        const SHIFT = 1;
        const CAPS = 1 << 1;
        const CTRL = 1 << 2;
        const ALT = 1 << 3;
        const MOD2 = 1 << 4;
        const MOD3 = 1 << 5;
        const SUPER = 1 << 6;
        const MOD5 = 1 << 7;
    }
}

/// A modifier and its names: (flag, Hyprland, display, sway, GNOME).
type ModNames = (Mods, &'static str, &'static str, &'static str, &'static str);

/// Every modifier, in rendering order.
const MOD_NAMES: [ModNames; 8] = [
    (Mods::CTRL, "CTRL", "Ctrl", "Ctrl", "<Control>"),
    (Mods::ALT, "ALT", "Alt", "Mod1", "<Alt>"),
    (Mods::SHIFT, "SHIFT", "Shift", "Shift", "<Shift>"),
    (Mods::SUPER, "SUPER", "Super", "Mod4", "<Super>"),
    (Mods::CAPS, "CAPS", "Caps", "Lock", "<Lock>"),
    (Mods::MOD2, "MOD2", "Mod2", "Mod2", "<Mod2>"),
    (Mods::MOD3, "MOD3", "Mod3", "Mod3", "<Mod3>"),
    (Mods::MOD5, "MOD5", "Mod5", "Mod5", "<Mod5>"),
];

/// Named keys: (keysym name, accepted spellings in upper case, X11 keysym).
const NAMED_KEYS: [(&str, &[&str], u32); 16] = [
    ("Escape", &["ESCAPE", "ESC"], 0xff1b),
    ("Return", &["RETURN", "ENTER"], 0xff0d),
    ("Tab", &["TAB"], 0xff09),
    ("space", &["SPACE"], 0x20),
    ("BackSpace", &["BACKSPACE"], 0xff08),
    ("Delete", &["DELETE", "DEL"], 0xffff),
    ("Insert", &["INSERT", "INS"], 0xff63),
    ("Home", &["HOME"], 0xff50),
    ("End", &["END"], 0xff57),
    ("Prior", &["PRIOR", "PAGEUP", "PAGE_UP"], 0xff55),
    ("Next", &["NEXT", "PAGEDOWN", "PAGE_DOWN"], 0xff56),
    ("Left", &["LEFT"], 0xff51),
    ("Up", &["UP"], 0xff52),
    ("Right", &["RIGHT"], 0xff53),
    ("Down", &["DOWN"], 0xff54),
    ("Menu", &["MENU"], 0xff67),
];

/// X11 keysym of F1; F2..F35 follow it.
const XK_F1: u32 = 0xffbe;

/// Why a shortcut could not be parsed.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KeyComboError {
    #[error("no key given")]
    MissingKey,
    #[error("unknown modifier {0:?}")]
    UnknownModifier(String),
    #[error("invalid key {0:?}")]
    InvalidKey(String),
}

/// A shortcut: modifiers plus one key, stored by its keysym name ("D", "F5", "Escape").
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct KeyCombo {
    pub mods: Mods,
    /// Canonical key name: letters upper case, named keys as their X11 keysym name.
    pub key: String,
}

impl KeyCombo {
    /// Shortcut from modifiers and a key name in any accepted spelling.
    pub fn new(mods: Mods, key: &str) -> Result<KeyCombo, KeyComboError> {
        Ok(KeyCombo { mods, key: canonical_key(key)? })
    }

    /// Hyprland config form: "CTRL ALT, D" (", F5" without modifiers).
    pub fn hyprlang(&self) -> String {
        format!("{}, {}", self.mod_names(|m| m.1).join(" "), self.key)
    }

    /// Hyprland Lua form: "CTRL + ALT + D".
    pub fn hyprland_lua(&self) -> String {
        let mut parts = self.mod_names(|m| m.1);
        parts.push(&self.key);
        parts.join(" + ")
    }

    /// sway `bindsym` form: "Ctrl+Mod1+d".
    pub fn sway(&self) -> String {
        let key = self.lower_key();
        let mut parts = self.mod_names(|m| m.3);
        parts.push(&key);
        parts.join("+")
    }

    /// GNOME gsettings accelerator: "<Control><Alt>d".
    pub fn gnome(&self) -> String {
        format!("{}{}", self.mod_names(|m| m.4).concat(), self.lower_key())
    }

    /// X11 modifier mask (ShiftMask = 1, ControlMask = 4, Mod1Mask = 8, ...).
    pub fn x11_mask(&self) -> u16 {
        self.mods.bits()
    }

    /// X11 keysym of the key; None for key names this table does not know.
    pub fn x11_keysym(&self) -> Option<u32> {
        let key = self.key.as_str();
        if let [c] = key.as_bytes() {
            return c.is_ascii_alphanumeric().then(|| u32::from(c.to_ascii_lowercase()));
        }
        if let Some((_, _, sym)) = NAMED_KEYS.iter().find(|k| k.0 == key) {
            return Some(*sym);
        }
        let n: u32 = key.strip_prefix('F')?.parse().ok()?;
        (1..=35).contains(&n).then(|| XK_F1 + n - 1)
    }

    fn mod_names(&self, pick: fn(&ModNames) -> &'static str) -> Vec<&'static str> {
        MOD_NAMES.iter().filter(|m| self.mods.contains(m.0)).map(pick).collect()
    }

    /// Single letters in lower case (the unshifted keysym), other names as they are.
    fn lower_key(&self) -> String {
        if self.key.len() == 1 { self.key.to_ascii_lowercase() } else { self.key.clone() }
    }
}

fn parse_mod(name: &str) -> Result<Mods, KeyComboError> {
    Ok(match name.to_ascii_uppercase().as_str() {
        "CTRL" | "CONTROL" => Mods::CTRL,
        "ALT" | "MOD1" => Mods::ALT,
        "SHIFT" => Mods::SHIFT,
        "SUPER" | "WIN" | "LOGO" | "MOD4" => Mods::SUPER,
        "CAPS" | "LOCK" => Mods::CAPS,
        "MOD2" => Mods::MOD2,
        "MOD3" => Mods::MOD3,
        "MOD5" => Mods::MOD5,
        _ => return Err(KeyComboError::UnknownModifier(name.to_string())),
    })
}

fn canonical_key(key: &str) -> Result<String, KeyComboError> {
    let key = key.trim();
    if key.is_empty() {
        return Err(KeyComboError::MissingKey);
    }
    if !key.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        return Err(KeyComboError::InvalidKey(key.to_string()));
    }
    if key.len() == 1 {
        return Ok(key.to_ascii_uppercase());
    }
    let upper = key.to_ascii_uppercase();
    if let Some((name, _, _)) = NAMED_KEYS.iter().find(|k| k.1.contains(&upper.as_str())) {
        return Ok(name.to_string());
    }
    if let Some(n) = upper.strip_prefix('F')
        && n.parse::<u32>().is_ok()
    {
        return Ok(upper);
    }
    Ok(key.to_string())
}

impl FromStr for KeyCombo {
    type Err = KeyComboError;

    /// Parses "Ctrl+Alt+D" or "CTRL ALT, D" (modifiers in any case; in the comma form they
    /// are separated by spaces or `_`).
    fn from_str(s: &str) -> Result<KeyCombo, KeyComboError> {
        let (mod_names, key): (Vec<&str>, &str) = match s.split_once(',') {
            Some((mods, key)) => (mods.split([' ', '\t', '_']).filter(|m| !m.is_empty()).collect(), key),
            None => {
                let mut parts: Vec<&str> = s.split('+').map(str::trim).collect();
                let key = parts.pop().unwrap_or_default();
                if parts.iter().any(|m| m.is_empty()) {
                    return Err(KeyComboError::MissingKey);
                }
                (parts, key)
            }
        };
        let mut mods = Mods::empty();
        for name in mod_names {
            mods |= parse_mod(name)?;
        }
        KeyCombo::new(mods, key)
    }
}

impl fmt::Display for KeyCombo {
    /// "Ctrl+Alt+D".
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for name in self.mod_names(|m| m.2) {
            write!(f, "{name}+")?;
        }
        f.write_str(&self.key)
    }
}

impl TryFrom<String> for KeyCombo {
    type Error = KeyComboError;
    fn try_from(s: String) -> Result<KeyCombo, KeyComboError> {
        s.parse()
    }
}

impl From<KeyCombo> for String {
    fn from(k: KeyCombo) -> String {
        k.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(s: &str) -> KeyCombo {
        s.parse().unwrap()
    }

    #[test]
    fn both_forms_parse_to_the_same_combo() {
        assert_eq!(k("Ctrl+D"), k("CTRL, D"));
        assert_eq!(k("Ctrl+Alt+D"), k("CTRL ALT, D"));
        assert_eq!(k("ctrl + alt + d"), k("CTRL  ALT ,  D "));
        assert_eq!(k("SUPER_SHIFT, F5"), k("Shift+Super+F5"));
        assert_eq!(k("CONTROL MOD1, c"), k("Ctrl+Alt+C"));
        assert_eq!(k(", F5"), KeyCombo { mods: Mods::empty(), key: "F5".into() });
        assert_eq!(k("F5"), k(", F5"));
        assert_eq!(k("Ctrl+D").mods, Mods::CTRL);
    }

    #[test]
    fn invalid_shortcuts_are_rejected() {
        assert_eq!("CTRL D".parse::<KeyCombo>(), Err(KeyComboError::InvalidKey("CTRL D".into())));
        assert_eq!("CTRL,".parse::<KeyCombo>(), Err(KeyComboError::MissingKey));
        assert_eq!("".parse::<KeyCombo>(), Err(KeyComboError::MissingKey));
        assert_eq!("Ctrl+".parse::<KeyCombo>(), Err(KeyComboError::MissingKey));
        assert_eq!("Ctrl++D".parse::<KeyCombo>(), Err(KeyComboError::MissingKey));
        assert_eq!("HYPER, D".parse::<KeyCombo>(), Err(KeyComboError::UnknownModifier("HYPER".into())));
        assert_eq!("CTRL, D, E".parse::<KeyCombo>(), Err(KeyComboError::InvalidKey("D, E".into())));
    }

    #[test]
    fn key_names_are_canonical() {
        assert_eq!(k("Ctrl+d").key, "D");
        assert_eq!(k("Ctrl+esc").key, "Escape");
        assert_eq!(k("Ctrl+Enter").key, "Return");
        assert_eq!(k("Ctrl+SPACE").key, "space");
        assert_eq!(k("Ctrl+pageup").key, "Prior");
        assert_eq!(k("Ctrl+f12").key, "F12");
        assert_eq!(k("Ctrl+KP_Enter").key, "KP_Enter");
    }

    #[test]
    fn renders_for_each_desktop() {
        let c = k("CTRL ALT, D");
        assert_eq!(c.hyprlang(), "CTRL ALT, D");
        assert_eq!(c.hyprland_lua(), "CTRL + ALT + D");
        assert_eq!(c.sway(), "Ctrl+Mod1+d");
        assert_eq!(c.gnome(), "<Control><Alt>d");
        assert_eq!(c.to_string(), "Ctrl+Alt+D");
        assert_eq!(c.x11_mask(), 4 | 8);
        assert_eq!(c.x11_keysym(), Some(0x64));

        let f5 = k(", F5");
        assert_eq!(f5.hyprlang(), ", F5");
        assert_eq!(f5.hyprland_lua(), "F5");
        assert_eq!(f5.sway(), "F5");
        assert_eq!(f5.gnome(), "F5");
        assert_eq!(f5.to_string(), "F5");
        assert_eq!(f5.x11_mask(), 0);
        assert_eq!(f5.x11_keysym(), Some(0xffc2));

        let s = k("Super+Shift+Escape");
        assert_eq!(s.hyprlang(), "SHIFT SUPER, Escape");
        assert_eq!(s.sway(), "Shift+Mod4+Escape");
        assert_eq!(s.gnome(), "<Shift><Super>Escape");
        assert_eq!(s.x11_mask(), 1 | 64);
        assert_eq!(s.x11_keysym(), Some(0xff1b));
    }

    #[test]
    fn x11_keysyms() {
        assert_eq!(k("7").x11_keysym(), Some(0x37));
        assert_eq!(k("F1").x11_keysym(), Some(0xffbe));
        assert_eq!(k("F12").x11_keysym(), Some(0xffc9));
        assert_eq!(k("space").x11_keysym(), Some(0x20));
        assert_eq!(k("Return").x11_keysym(), Some(0xff0d));
        assert_eq!(k("KP_Enter").x11_keysym(), None);
        assert_eq!(k("F99").x11_keysym(), None);
    }

    #[test]
    fn display_parses_back_and_serde_uses_the_display_form() {
        for s in ["Ctrl+D", "Ctrl+Alt+D", "F5", "Shift+Super+Escape", "Ctrl+space"] {
            assert_eq!(k(s).to_string(), s);
            assert_eq!(k(&k(s).to_string()), k(s));
        }
        let json = serde_json::to_string(&k("CTRL ALT, D")).unwrap();
        assert_eq!(json, "\"Ctrl+Alt+D\"");
        assert_eq!(serde_json::from_str::<KeyCombo>("\"CTRL, D\"").unwrap(), k("Ctrl+D"));
        assert!(serde_json::from_str::<KeyCombo>("\"CTRL D\"").is_err());
    }
}
