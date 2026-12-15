//! User configuration, `~/.config/poe2-pricer/config.toml`. Every field has a default so a missing
//! or partial file works.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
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
    /// "online", "securable" or "any".
    pub listing_status: String,
    /// "exalted" or "divine" or "chaos".
    pub display_currency: String,
    /// When display_currency is "exalted", show prices in divine once the exalted amount
    /// reaches this. 0 = never switch.
    pub divine_threshold_exalted: f64,
    pub restore_clipboard: bool,
    pub overlay_timeout_s: u32,
    /// Contact info included in the User-Agent (e.g. an email or forum name). May be empty.
    pub contact: String,
    /// Hotkey description written by `poe2-pricer setup` (Hyprland syntax "MODS, KEY").
    pub hotkey_check: String,
    pub hotkey_details: String,
    pub endpoints: Endpoints,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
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
            display_currency: "exalted".into(),
            divine_threshold_exalted: 0.0,
            restore_clipboard: false,
            overlay_timeout_s: 8,
            contact: String::new(),
            hotkey_check: "CTRL, D".into(),
            hotkey_details: "CTRL ALT, D".into(),
            endpoints: Endpoints::default(),
        }
    }
}

impl Config {
    pub fn path() -> PathBuf {
        dirs::config_dir()
            .unwrap_or_else(|| PathBuf::from("~/.config"))
            .join("poe2-pricer")
            .join("config.toml")
    }

    pub fn cache_dir() -> PathBuf {
        dirs::cache_dir()
            .unwrap_or_else(|| PathBuf::from("/tmp"))
            .join("poe2-pricer")
    }

    /// Load from the default path; a missing file yields defaults, a malformed file is an error.
    pub fn load() -> anyhow::Result<Self> {
        Self::load_from(&Self::path())
    }

    /// Unknown keys (typos) and unknown `listing_status` / `display_currency` values are
    /// errors instead of silently falling back to defaults.
    pub fn load_from(path: &std::path::Path) -> anyhow::Result<Self> {
        let invalid = |e: &dyn std::fmt::Display| anyhow::anyhow!("invalid config {}: {e}", path.display());
        match std::fs::read_to_string(path) {
            Ok(s) => {
                let cfg: Self = toml::from_str(&s).map_err(|e| invalid(&e))?;
                cfg.validate().map_err(|e| invalid(&e))?;
                Ok(cfg)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e.into()),
        }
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
        check("listing_status", &self.listing_status, &["online", "securable", "any"])?;
        check("display_currency", &self.display_currency, &["exalted", "divine", "chaos"])
    }

    pub fn user_agent(&self) -> String {
        let v = env!("CARGO_PKG_VERSION");
        if self.contact.trim().is_empty() {
            format!("poe2-pricer/{v}")
        } else {
            format!("poe2-pricer/{v} (contact: {})", self.contact.trim())
        }
    }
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
    fn unknown_keys_are_errors() {
        let err = load("listing_staus = \"any\"\n").unwrap_err().to_string();
        assert!(err.contains("listing_staus"), "{err}");
        // PLAN.md once documented these names; they are trade_api / ninja_api.
        let err = load("[endpoints]\ntrade_base = \"http://x\"\n").unwrap_err().to_string();
        assert!(err.contains("trade_base"), "{err}");
    }

    #[test]
    fn enum_values_are_checked() {
        let err = load("display_currency = \"divines\"\n").unwrap_err().to_string();
        assert!(err.contains("display_currency") && err.contains("exalted, divine, chaos"), "{err}");
        let err = load("listing_status = \"instant\"\n").unwrap_err().to_string();
        assert!(err.contains("online, securable, any"), "{err}");
        let c = load("display_currency = \"Divine\"\nlisting_status = \"ANY\"\n").unwrap();
        assert_eq!(c.display_currency, "Divine");
        assert!(Config::default().validate().is_ok());
    }
}
