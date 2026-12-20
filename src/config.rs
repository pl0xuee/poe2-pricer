//! User configuration, `~/.config/poe2-pricer/config.toml`. Every field has a default so a missing
//! or partial file works. Unknown keys are ignored with a warning, so a config written by a
//! newer version still loads.

use crate::desktop::backend::DesktopKind;
use crate::pricing::query::STATUS_OPTIONS;
use anyhow::Context;
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

/// Values of `display_currency`.
pub const DISPLAY_CURRENCIES: &[&str] = &["auto", "exalted", "divine", "chaos"];
/// Values of `trigger_mode`.
pub const TRIGGER_MODES: &[&str] = &["auto", "hotkey", "copy"];

/// Settings from `config.toml`; missing keys take their defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    /// League id, or "auto" = first non-Standard, non-Hardcore league from the trade leagues list.
    pub league: String,
    /// Hyprland window class of the game (XWayland under Proton).
    pub game_window_class: String,
    /// Window title used as an alternative match (Proton Wayland driver changes the class).
    pub game_window_title: String,
    /// First line prefix that identifies copied item text.
    pub item_header: String,
    /// Stat filter min = rolled value × this.
    pub roll_tolerance: f64,
    /// One of `pricing::query::STATUS_OPTIONS`: "online", "securable", "any", ...
    pub listing_status: String,
    /// Show one listing per seller.
    pub collapse_listings: bool,
    /// "auto", "exalted", "divine" or "chaos".
    pub display_currency: String,
    /// When display_currency is "exalted", show prices in divine once the exalted amount
    /// reaches this. 0 = never switch.
    pub divine_threshold_exalted: f64,
    pub restore_clipboard: bool,
    pub overlay_timeout_s: u32,
    /// Contact info included in the User-Agent (e.g. an email or forum name). May be empty.
    pub contact: String,
    /// Hotkey bound by `poe2-pricer setup`: "Ctrl+D", or Hyprland's "CTRL, D".
    pub hotkey_check: String,
    pub hotkey_details: String,
    /// "auto" (detect the desktop) or one of `DesktopKind::NAMES`.
    pub backend: String,
    /// What starts a price check: "hotkey", "copy" (the game's Ctrl+Alt+C) or "auto".
    pub trigger_mode: String,
    pub endpoints: Endpoints,
}

/// What starts a price check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriggerMode {
    /// A hotkey copies the hovered item.
    Hotkey,
    /// The user copies the item in game; the daemon prices item text it sees on the clipboard.
    Copy,
}

/// API base URLs (overridden in tests).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Endpoints {
    /// Base for trade2 API, no trailing slash.
    pub trade_api: String,
    /// Base for the trade website (used for "open on trade site" links).
    pub trade_site: String,
    /// poe.ninja PoE2 economy API base.
    pub ninja_api: String,
    /// Realm, appended as `realm=` on fetch and used in search paths.
    pub realm: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            trade_api: "https://www.pathofexile.com/api/trade2".into(),
            trade_site: "https://www.pathofexile.com/trade2".into(),
            ninja_api: "https://poe.ninja/poe2/api/economy".into(),
            realm: "poe2".into(),
        }
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            league: "auto".into(),
            game_window_class: "steam_app_2694490".into(),
            game_window_title: "Path of Exile 2".into(),
            item_header: "Item Class:".into(),
            roll_tolerance: 0.9,
            listing_status: "online".into(),
            collapse_listings: true,
            display_currency: "auto".into(),
            divine_threshold_exalted: 0.0,
            restore_clipboard: false,
            overlay_timeout_s: 8,
            contact: String::new(),
            hotkey_check: "CTRL, D".into(),
            hotkey_details: "CTRL ALT, D".into(),
            backend: "auto".into(),
            trigger_mode: "auto".into(),
            endpoints: Endpoints::default(),
        }
    }
}

impl Config {
    /// `~/.config/poe2-pricer/config.toml`.
    pub fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("~/.config"))
            .join("poe2-pricer")
            .join("config.toml")
    }

    /// `~/.cache/poe2-pricer`.
    pub fn cache_dir() -> PathBuf {
        dirs::cache_dir().unwrap_or_else(|| PathBuf::from("/tmp")).join("poe2-pricer")
    }

    /// Load from the default path; a missing file yields defaults, a malformed file is an error.
    pub fn load() -> anyhow::Result<Self> {
        Self::load_from(&Self::path())
    }

    /// Unknown `listing_status`, `display_currency`, `backend` or `trigger_mode` values are
    /// errors instead of silently falling back to defaults. Unknown keys are logged.
    pub fn load_from(path: &std::path::Path) -> anyhow::Result<Self> {
        match std::fs::read_to_string(path) {
            Ok(s) => {
                let (cfg, warnings) = Self::from_toml(&s)
                    .map_err(|e| anyhow::anyhow!("invalid config {}: {e}", path.display()))?;
                for w in warnings {
                    tracing::warn!("{}: {w}", path.display());
                }
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
    }

    /// Parse and validate config text. Returns the config and one warning per unknown key.
    pub fn from_toml(text: &str) -> Result<(Self, Vec<String>), String> {
        let cfg: Self = toml::from_str(text).map_err(|e| e.to_string())?;
        cfg.validate()?;
        let table: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
        let known = toml::Table::try_from(Self::default()).map_err(|e| e.to_string())?;
        let mut warnings = Vec::new();
        unknown_keys(&table, &known, "", &mut warnings);
        Ok((cfg, warnings))
    }

    /// Check keys whose values come from a fixed set (case-insensitive).
    pub fn validate(&self) -> Result<(), String> {
        let check = |key: &str, value: &str, allowed: &[&str]| {
            if allowed.iter().any(|a| a.eq_ignore_ascii_case(value.trim())) {
                Ok(())
            } else {
                Err(format!("{key} = {value:?} is not one of {}", allowed.join(", ")))
            }
        };
        check("listing_status", &self.listing_status, STATUS_OPTIONS)?;
        check("display_currency", &self.display_currency, DISPLAY_CURRENCIES)?;
        let backends: Vec<&str> = std::iter::once("auto").chain(DesktopKind::NAMES).collect();
        check("backend", &self.backend, &backends)?;
        check("trigger_mode", &self.trigger_mode, TRIGGER_MODES)
    }

    /// The desktop chosen with `backend`; None = detect it.
    pub fn backend_kind(&self) -> Option<DesktopKind> {
        self.backend.parse().ok()
    }

    /// The trigger mode on `desktop`. "auto" is copy on GNOME (a GNOME shortcut would take
    /// the key in every app) and hotkey everywhere else.
    pub fn trigger_mode(&self, desktop: DesktopKind) -> TriggerMode {
        match self.trigger_mode.trim().to_ascii_lowercase().as_str() {
            "hotkey" => TriggerMode::Hotkey,
            "copy" => TriggerMode::Copy,
            _ if desktop == DesktopKind::Gnome => TriggerMode::Copy,
            _ => TriggerMode::Hotkey,
        }
    }

    /// Write the keys whose values differ between `base` and this config to the file at
    /// `path` and return the config the file then holds. Other keys, including ones edited
    /// in the file since `base` was loaded, and the user's comments and layout stay. A
    /// missing file starts from the commented default config. The file is replaced
    /// atomically, and only when the result is a valid config.
    pub fn save_changes(&self, base: &Config, path: &Path) -> anyhow::Result<Config> {
        self.validate().map_err(anyhow::Error::msg)?;
        let text = match std::fs::read_to_string(path) {
            Ok(t) => Some(t),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        let file = text.clone().unwrap_or_else(crate::desktop::setup::default_config_toml);
        let cannot = |e: String| anyhow::anyhow!("cannot update {}: {e}", path.display());
        let edited = self.edit_toml(base, &file).map_err(cannot)?;
        let (saved, _) = Config::from_toml(&edited).map_err(cannot)?;
        if text.as_deref() != Some(edited.as_str()) {
            crate::desktop::setup::write_file(path, &edited)?;
        }
        Ok(saved)
    }

    /// `text` (a config file) with every key whose value differs between `base` and this
    /// config set to this config's value. Comments, order and formatting of the rest are
    /// kept.
    pub fn edit_toml(&self, base: &Config, text: &str) -> Result<String, String> {
        let mut doc: toml_edit::DocumentMut =
            text.parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
        let old = toml::Table::try_from(base).map_err(|e| e.to_string())?;
        let new = toml::Table::try_from(self).map_err(|e| e.to_string())?;
        set_changed(doc.as_table_mut(), &old, &new)?;
        Ok(doc.to_string())
    }

    /// User-Agent header for API requests.
    pub fn user_agent(&self) -> String {
        let v = env!("CARGO_PKG_VERSION");
        if self.contact.trim().is_empty() {
            format!("poe2-pricer/{v}")
        } else {
            format!("poe2-pricer/{v} (contact: {})", self.contact.trim())
        }
    }
}

/// Push a warning for each key of `table` that `known` does not have, recursing into tables
/// both have (`[endpoints]`).
fn unknown_keys(table: &toml::Table, known: &toml::Table, prefix: &str, warnings: &mut Vec<String>) {
    for (key, value) in table {
        match (known.get(key), value) {
            (None, _) => warnings.push(format!("unknown key {prefix}{key} (ignored)")),
            (Some(toml::Value::Table(k)), toml::Value::Table(t)) => {
                unknown_keys(t, k, &format!("{prefix}{key}."), warnings)
            }
            _ => {}
        }
    }
}

/// Set each key of `new` whose value differs from `old` in `table`. A replaced value keeps
/// its surrounding whitespace and trailing comment.
fn set_changed(
    table: &mut dyn toml_edit::TableLike,
    old: &toml::Table,
    new: &toml::Table,
) -> Result<(), String> {
    for (key, value) in new {
        if old.get(key) == Some(value) {
            continue;
        }
        if let toml::Value::Table(sub) = value {
            let empty = toml::Table::new();
            let old_sub = match old.get(key) {
                Some(toml::Value::Table(t)) => t,
                _ => &empty,
            };
            if table.get(key).is_none() {
                table.insert(key, toml_edit::table());
            }
            let sub_table = table
                .get_mut(key)
                .and_then(|i| i.as_table_like_mut())
                .ok_or_else(|| format!("{key} is not a table"))?;
            set_changed(sub_table, old_sub, sub)?;
            continue;
        }
        let new_value: toml_edit::Value =
            value.to_string().parse().map_err(|e: toml_edit::TomlError| e.to_string())?;
        match table.get_mut(key).and_then(|i| i.as_value_mut()) {
            Some(slot) => {
                let decor = slot.decor().clone();
                *slot = new_value;
                *slot.decor_mut() = decor;
            }
            None => {
                table.insert(key, toml_edit::Item::Value(new_value));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_file_uses_defaults() {
        let c: Config = toml::from_str("league = \"Standard\"\n[endpoints]\nrealm = \"poe2\"").unwrap();
        assert_eq!(c.league, "Standard");
        assert_eq!(c.roll_tolerance, 0.9);
        assert_eq!(c.endpoints.trade_api, Endpoints::default().trade_api);
    }

    fn load(text: &str) -> anyhow::Result<Config> {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, text).unwrap();
        Config::load_from(&path)
    }

    #[test]
    fn unknown_keys_are_warnings() {
        let text = "listing_staus = \"any\"\nleague = \"Standard\"\n[endpoints]\ntrade_base = \"http://x\"\n";
        let (c, warnings) = Config::from_toml(text).unwrap();
        assert_eq!(c.league, "Standard");
        assert_eq!(c.listing_status, "online");
        assert_eq!(
            warnings,
            vec!["unknown key endpoints.trade_base (ignored)", "unknown key listing_staus (ignored)"]
        );
        assert_eq!(load(text).unwrap(), c);
        assert_eq!(Config::from_toml("").unwrap(), (Config::default(), Vec::new()));
    }

    #[test]
    fn enum_values_are_checked() {
        let err = load("display_currency = \"divines\"\n").unwrap_err().to_string();
        assert!(err.contains("display_currency") && err.contains("auto, exalted, divine, chaos"), "{err}");
        let err = load("listing_status = \"instant\"\n").unwrap_err().to_string();
        assert!(err.contains("available, securable, onlineleague, online, any"), "{err}");
        let err = load("backend = \"wayfire\"\n").unwrap_err().to_string();
        assert!(err.contains("auto, hyprland, sway"), "{err}");
        let err = load("trigger_mode = \"mouse\"\n").unwrap_err().to_string();
        assert!(err.contains("auto, hotkey, copy"), "{err}");
        let c = load("display_currency = \"Divine\"\nlisting_status = \"ANY\"\n").unwrap();
        assert_eq!(c.display_currency, "Divine");
        let c = load("listing_status = \"securable\"\nbackend = \"Sway\"\n").unwrap();
        assert_eq!(c.backend_kind(), Some(DesktopKind::Sway));
        assert!(Config::default().validate().is_ok());
    }

    #[test]
    fn new_defaults() {
        let c = Config::default();
        assert_eq!(c.display_currency, "auto");
        assert!(c.collapse_listings);
        assert_eq!(c.backend_kind(), None);
        assert_eq!(c.trigger_mode(DesktopKind::Hyprland), TriggerMode::Hotkey);
        assert_eq!(c.trigger_mode(DesktopKind::Gnome), TriggerMode::Copy);
        let hotkey = Config { trigger_mode: "hotkey".into(), ..Config::default() };
        assert_eq!(hotkey.trigger_mode(DesktopKind::Gnome), TriggerMode::Hotkey);
    }

    #[test]
    fn edit_keeps_comments_and_untouched_keys() {
        let text = "# my settings\nleague = \"Standard\" # trade league\n\n# prices\ndisplay_currency = \"Divine\"\nroll_tolerance = 0.85\n\n[endpoints]\n# where\nrealm = \"poe2\"\n";
        let (base, _) = Config::from_toml(text).unwrap();
        let mut cfg = base.clone();
        assert_eq!(cfg.edit_toml(&base, text).unwrap(), text, "no change, same text");

        cfg.league = "Hardcore".into();
        cfg.overlay_timeout_s = 12;
        cfg.endpoints.realm = "pc".into();
        let edited = cfg.edit_toml(&base, text).unwrap();
        assert_eq!(
            edited,
            "# my settings\nleague = \"Hardcore\" # trade league\n\n# prices\ndisplay_currency = \"Divine\"\nroll_tolerance = 0.85\noverlay_timeout_s = 12\n\n[endpoints]\n# where\nrealm = \"pc\"\n"
        );
        assert_eq!(Config::from_toml(&edited).unwrap().0, cfg);
    }

    #[test]
    fn edit_default_file_round_trips() {
        let text = crate::desktop::setup::default_config_toml();
        let cfg = Config { restore_clipboard: true, roll_tolerance: 0.8, ..Config::default() };
        let edited = cfg.edit_toml(&Config::default(), &text).unwrap();
        assert_eq!(Config::from_toml(&edited).unwrap(), (cfg, Vec::new()));
        let changed: Vec<&str> = edited.lines().filter(|l| !text.lines().any(|t| t == *l)).collect();
        assert_eq!(changed, vec!["roll_tolerance = 0.8", "restore_clipboard = true"]);
        assert_eq!(
            edited.lines().filter(|l| l.starts_with('#')).count(),
            text.lines().filter(|l| l.starts_with('#')).count()
        );
    }

    #[test]
    fn save_writes_only_valid_configs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("poe2-pricer").join("config.toml");
        let base = Config::default();
        let cfg = Config { league: "Standard".into(), ..Config::default() };
        assert_eq!(cfg.save_changes(&base, &path).unwrap(), cfg);
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("# poe2-pricer configuration."), "{text}");
        assert_eq!(Config::load_from(&path).unwrap(), cfg);

        let bad = Config { listing_status: "instant".into(), ..cfg.clone() };
        assert!(bad.save_changes(&cfg, &path).unwrap_err().to_string().contains("listing_status"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);

        std::fs::write(&path, "league = [").unwrap();
        assert!(cfg.save_changes(&base, &path).is_err(), "a broken file is not overwritten");
    }

    #[test]
    fn save_keeps_keys_edited_in_the_file_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        std::fs::write(&path, "league = \"Standard\"\n").unwrap();
        let base = Config::load_from(&path).unwrap();
        std::fs::write(&path, "league = \"Standard\"\nbackend = \"sway\"\nlisting_status = \"any\"\n")
            .unwrap();

        let form = Config { roll_tolerance: 0.7, ..base.clone() };
        let saved = form.save_changes(&base, &path).unwrap();
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "league = \"Standard\"\nbackend = \"sway\"\nlisting_status = \"any\"\nroll_tolerance = 0.7\n"
        );
        assert_eq!(saved, Config { backend: "sway".into(), listing_status: "any".into(), ..form });
    }
}
