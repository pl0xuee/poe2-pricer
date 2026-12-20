//! Display-independent parts of the app window: the status checklist and banners, setup
//! wording, the recent checks, the league list and the settings form.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use crate::config::{Config, TriggerMode};
use crate::desktop::backend::{Capabilities, DesktopKind, OverlayKind};
use crate::desktop::setup::{Change, SetupState};
use crate::keycombo::KeyCombo;
use crate::model::{Item, PriceResult, QueryPlan};
use crate::protocol::{EngineState, Origin, StatusSnapshot, UiRequest};
use crate::trade::League;

use super::super::logic::format_hotkey;
use super::super::send_request;

/// How a status line looks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    Ok,
    Warn,
    Fail,
    /// Not known yet, or waiting for something.
    Pending,
}

impl Level {
    /// CSS class (app.css).
    pub fn css_class(self) -> &'static str {
        match self {
            Level::Ok => "level-ok",
            Level::Warn => "level-warn",
            Level::Fail => "level-fail",
            Level::Pending => "level-pending",
        }
    }

    pub fn symbol(self) -> &'static str {
        match self {
            Level::Ok => "✓",
            Level::Warn => "!",
            Level::Fail => "✕",
            Level::Pending => "…",
        }
    }
}

/// What a status line or banner button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    SetUpHotkeys,
    UpdateHotkeys,
}

impl Action {
    pub fn label(self) -> &'static str {
        match self {
            Action::SetUpHotkeys => "Set up hotkeys",
            Action::UpdateHotkeys => "Update hotkeys",
        }
    }
}

/// One line of the status checklist.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusRow {
    pub title: &'static str,
    pub level: Level,
    pub detail: String,
    pub action: Option<Action>,
}

fn row(title: &'static str, level: Level, detail: impl Into<String>) -> StatusRow {
    StatusRow { title, level, detail: detail.into(), action: None }
}

/// Desktop name as people know it.
pub fn desktop_name(desktop: DesktopKind) -> &'static str {
    match desktop {
        DesktopKind::Hyprland => "Hyprland",
        DesktopKind::Sway => "Sway",
        DesktopKind::Kde => "KDE Plasma",
        DesktopKind::Gnome => "GNOME",
        DesktopKind::Xfce => "Xfce",
        DesktopKind::Wlroots => "wlroots compositor",
        DesktopKind::X11 => "X11 session",
        DesktopKind::Unknown => "Unknown desktop",
    }
}

/// What the overlay can do here, e.g. "Card at the cursor · Esc closes, Enter opens details".
pub fn capability_summary(caps: &Capabilities) -> String {
    let mut parts = vec![match caps.overlay {
        OverlayKind::PlainWindow => "Card opens as a normal window",
        _ if caps.cursor => "Card at the cursor",
        _ => "Card on the main screen",
    }];
    parts.push(if caps.modal_keys {
        "Esc closes, Enter opens details"
    } else {
        "Click the card, then Esc closes it"
    });
    if caps.click_outside {
        parts.push("a click elsewhere closes it");
    }
    if caps.copy_needs_consent {
        parts.push("the copy key asks once for input permission");
    }
    parts.join(" · ")
}

/// "just now", "5 min ago", "3 h ago", "1 day ago".
pub fn ago(age_s: i64) -> String {
    match age_s {
        ..60 => "just now".into(),
        60..3600 => format!("{} min ago", age_s / 60),
        3600..86_400 => format!("{} h ago", age_s / 3600),
        86_400..172_800 => "1 day ago".into(),
        _ => format!("{} days ago", age_s / 86_400),
    }
}

/// Seconds until `until_unix`, if it is in the future.
fn remaining(until_unix: Option<u64>, now: i64) -> Option<u64> {
    let now = u64::try_from(now).unwrap_or(0);
    until_unix.filter(|&t| t > now).map(|t| t - now)
}

/// `s` with a capital first letter. The program's name stays in lower case.
fn capitalized(s: &str) -> String {
    if s.starts_with("poe2-pricer") {
        return s.to_string();
    }
    let mut c = s.chars();
    match c.next() {
        Some(first) => first.to_uppercase().chain(c).collect(),
        None => String::new(),
    }
}

/// A message as a sentence: capital first letter, closing punctuation.
pub fn sentence(s: &str) -> String {
    let mut out = capitalized(s.trim());
    if !out.is_empty() && !out.ends_with(['.', '!', '?', ':']) {
        out.push('.');
    }
    out
}

/// The hotkey line: what the hotkeys do, or why they don't work yet.
fn hotkey_row(s: &StatusSnapshot, cfg: &Config) -> StatusRow {
    if s.trigger_mode == TriggerMode::Copy {
        return row("Trigger", Level::Ok, "Copy mode: press Ctrl+Alt+C over an item in the game");
    }
    let keys = format!(
        "{} prices an item, {} opens the details view",
        format_hotkey(&cfg.hotkey_check),
        format_hotkey(&cfg.hotkey_details)
    );
    match &s.hotkeys {
        SetupState::Current => row("Hotkeys", Level::Ok, keys),
        SetupState::Missing => {
            StatusRow { action: Some(Action::SetUpHotkeys), ..row("Hotkeys", Level::Fail, "Not set up yet") }
        }
        SetupState::Outdated => StatusRow {
            action: Some(Action::UpdateHotkeys),
            ..row("Hotkeys", Level::Warn, "Set up for other keys or another poe2-pricer binary")
        },
        SetupState::Unsupported(why) => row("Hotkeys", Level::Warn, capitalized(why)),
    }
}

/// The status checklist for `s` at time `now` (unix seconds).
pub fn status_rows(s: &StatusSnapshot, cfg: &Config, now: i64) -> Vec<StatusRow> {
    let desktop_level =
        if s.desktop == DesktopKind::Unknown || s.capabilities.overlay == OverlayKind::PlainWindow {
            Level::Warn
        } else {
            Level::Ok
        };
    let desktop = row(
        "Desktop",
        desktop_level,
        format!("{}: {}", desktop_name(s.desktop), capability_summary(&s.capabilities)),
    );
    let game = match s.game_seen_unix {
        Some(t) => {
            let age = now.saturating_sub(i64::try_from(t).unwrap_or(i64::MAX));
            row("Game", Level::Ok, format!("Path of Exile 2 seen {}", ago(age)))
        }
        None => row("Game", Level::Pending, "Not seen yet. Start Path of Exile 2."),
    };
    let data = match &s.engine {
        EngineState::Loading => row("Price data", Level::Pending, "Loading trade data…"),
        EngineState::Ready => match &s.league {
            Some(league) => row("Price data", Level::Ok, format!("Ready for {league}")),
            None => row("Price data", Level::Ok, "Ready"),
        },
        EngineState::Failed(why) => {
            row("Price data", Level::Fail, format!("{} (retrying)", capitalized(why)))
        }
    };
    let searches = match remaining(s.rate_limited_until_unix, now) {
        Some(secs) => {
            row("Searches", Level::Warn, format!("Rate limited by the trade site, ready in {secs} s"))
        }
        None => row("Searches", Level::Ok, "Ready"),
    };
    vec![desktop, hotkey_row(s, cfg), game, data, searches]
}

/// The pill in the window header: one word or two for the whole state.
pub fn status_pill(s: Option<&StatusSnapshot>, now: i64) -> (Level, &'static str) {
    let Some(s) = s else { return (Level::Pending, "Starting") };
    let hotkeys = s.trigger_mode == TriggerMode::Hotkey;
    if matches!(s.engine, EngineState::Failed(_)) {
        (Level::Fail, "No price data")
    } else if hotkeys && s.hotkeys == SetupState::Missing {
        (Level::Fail, "Needs setup")
    } else if hotkeys && s.hotkeys == SetupState::Outdated {
        (Level::Warn, "Update hotkeys")
    } else if remaining(s.rate_limited_until_unix, now).is_some() {
        (Level::Warn, "Rate limited")
    } else if s.engine == EngineState::Loading {
        (Level::Pending, "Loading")
    } else {
        (Level::Ok, "Ready")
    }
}

/// The banner above the pages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Banner {
    pub level: Level,
    pub text: &'static str,
    pub action: Option<Action>,
}

/// Banner for the state of the hotkey binds; None when nothing needs doing.
pub fn setup_banner(state: &SetupState, trigger: TriggerMode) -> Option<Banner> {
    if trigger == TriggerMode::Copy {
        return None;
    }
    match state {
        SetupState::Missing => Some(Banner {
            level: Level::Fail,
            text: "The hotkeys are not set up yet, so the game can't open the price card.",
            action: Some(Action::SetUpHotkeys),
        }),
        SetupState::Outdated => Some(Banner {
            level: Level::Warn,
            text: "The hotkeys changed since setup. Update them so the new keys work.",
            action: Some(Action::UpdateHotkeys),
        }),
        SetupState::Current | SetupState::Unsupported(_) => None,
    }
}

fn tilde(home: &Path, p: &Path) -> String {
    match p.strip_prefix(home) {
        Ok(rel) if !home.as_os_str().is_empty() => format!("~/{}", rel.display()),
        _ => p.display().to_string(),
    }
}

/// A planned setup change in plain words; None for notices (shown as they are).
pub fn describe_change(change: &Change, home: &Path) -> Option<String> {
    let t = |p: &Path| tilde(home, p);
    Some(match change {
        Change::Write { path, created: true, summary, .. } => format!("Create {} ({summary})", t(path)),
        Change::Write { path, created: false, summary, .. } => format!("Update {} ({summary})", t(path)),
        Change::Backup { from, to } => format!("Back up {} to {}", t(from), t(to)),
        Change::Remove { path } => format!("Remove {}", t(path)),
        Change::Run { summary, .. } => capitalized(summary),
        Change::Notice(_) => return None,
    })
}

/// Notices of a setup plan or report. A dry run's "[dry-run] would …" reads "Setup will …".
pub fn notices(changes: &[Change], extra: &[String]) -> Vec<String> {
    changes
        .iter()
        .filter_map(|c| match c {
            Change::Notice(m) => Some(m.as_str()),
            _ => None,
        })
        .chain(extra.iter().map(String::as_str))
        .map(|n| match n.strip_prefix("[dry-run] would ") {
            Some(rest) => format!("Setup will {rest}"),
            None => n.to_string(),
        })
        .collect()
}

/// Lines the user has to add by hand: setup notices put them indented below the text that
/// asks for them.
pub fn manual_lines(notices: &[impl AsRef<str>]) -> Vec<String> {
    notices
        .iter()
        .flat_map(|n| n.as_ref().lines().skip(1))
        .filter(|l| l.starts_with(char::is_whitespace) && !l.trim().is_empty())
        .map(|l| l.trim().to_string())
        .collect()
}

/// How many recent checks the window keeps.
pub const HISTORY_LEN: usize = 30;

/// One finished check.
#[derive(Debug, Clone)]
pub struct Entry {
    pub item: Box<Item>,
    pub plan: Box<QueryPlan>,
    pub result: Box<PriceResult>,
    pub checked_unix: i64,
}

/// The last checks, newest first, in memory only.
#[derive(Debug, Default)]
pub struct History {
    entries: VecDeque<Entry>,
}

impl History {
    /// Add a result. A new result for the same item text replaces the older one.
    pub fn push(&mut self, entry: Entry) {
        self.entries.retain(|e| e.item.raw != entry.item.raw);
        self.entries.push_front(entry);
        self.entries.truncate(HISTORY_LEN);
    }

    pub fn get(&self, index: usize) -> Option<&Entry> {
        self.entries.get(index)
    }

    pub fn iter(&self) -> impl Iterator<Item = &Entry> {
        self.entries.iter()
    }
}

/// The recent checks and the one request they can make: "Search again", only when asked.
pub struct Recent {
    history: History,
    requests: async_channel::Sender<UiRequest>,
}

impl Recent {
    pub fn new(requests: async_channel::Sender<UiRequest>) -> Recent {
        Recent { history: History::default(), requests }
    }

    pub fn history(&self) -> &History {
        &self.history
    }

    pub fn record(&mut self, entry: Entry) {
        self.history.push(entry);
    }

    /// Price entry `index` again with its plan; the answer comes back to the window.
    /// False when there is no such entry.
    pub fn search_again(&self, index: usize) -> bool {
        let Some(e) = self.history.get(index) else { return false };
        send_request(
            &self.requests,
            UiRequest::Search { item: e.item.clone(), plan: e.plan.clone(), origin: Origin::Window },
        );
        true
    }
}

/// Leagues from a cached trade `data/leagues` table for `realm`, without solo self-found ones.
pub fn league_choices(leagues_json: &str, realm: &str) -> Vec<String> {
    #[derive(serde::Deserialize)]
    struct Leagues {
        result: Vec<League>,
    }
    let Ok(list) = serde_json::from_str::<Leagues>(leagues_json) else { return Vec::new() };
    list.result
        .into_iter()
        .filter(|l| l.realm.as_deref().is_none_or(|r| r == realm))
        .map(|l| l.id.trim().to_string())
        .filter(|id| {
            !id.is_empty()
                && !id.split_whitespace().any(|w| w.eq_ignore_ascii_case("SSF"))
                && !id.contains("Solo Self-Found")
        })
        .collect()
}

/// The league drop-down: "Current (auto)", the known leagues, then "Other…".
pub fn league_labels(auto_league: Option<&str>, leagues: &[String]) -> Vec<String> {
    let auto = match auto_league {
        Some(l) => format!("Current (auto): {l}"),
        None => "Current (auto)".to_string(),
    };
    std::iter::once(auto).chain(leagues.iter().cloned()).chain(std::iter::once("Other…".into())).collect()
}

/// Selected drop-down index and the "Other" text for the configured `league`.
pub fn league_selection(league: &str, leagues: &[String]) -> (usize, String) {
    let league = league.trim();
    if league.is_empty() || league.eq_ignore_ascii_case("auto") {
        return (0, String::new());
    }
    match leagues.iter().position(|l| l == league) {
        Some(i) => (i + 1, String::new()),
        None => (leagues.len() + 1, league.to_string()),
    }
}

/// The `league` value for a drop-down choice. None when "Other…" is chosen but empty.
pub fn league_value(index: usize, leagues: &[String], other: &str) -> Option<String> {
    match index {
        0 => Some("auto".into()),
        i if i <= leagues.len() => Some(leagues[i - 1].clone()),
        _ => Some(other.trim().to_string()).filter(|s| !s.is_empty()),
    }
}

/// Labels for the `listing_status` values (the trade site's wording).
pub const LISTING_STATUSES: [(&str, &str); 5] = [
    ("available", "Instant Buyout and In Person"),
    ("securable", "Instant Buyout"),
    ("onlineleague", "In Person (Online in League)"),
    ("online", "In Person (Online)"),
    ("any", "Any"),
];

/// Labels for the `display_currency` values.
pub const DISPLAY_CURRENCIES: [(&str, &str); 4] = [
    ("auto", "Auto (divine from 1 divine up, else exalted)"),
    ("exalted", "Exalted"),
    ("divine", "Divine"),
    ("chaos", "Chaos"),
];

/// Labels for the `trigger_mode` values.
pub const TRIGGER_MODES: [(&str, &str); 3] = [
    ("auto", "Auto (copy on GNOME, hotkey elsewhere)"),
    ("hotkey", "Hotkey"),
    ("copy", "Copy in game (Ctrl+Alt+C)"),
];

/// Index of `value` in a choice list (case-insensitive), else 0.
pub fn choice_index(choices: &[(&str, &str)], value: &str) -> usize {
    choices.iter().position(|(v, _)| v.eq_ignore_ascii_case(value.trim())).unwrap_or(0)
}

/// A settings field that can be invalid.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    League,
    HotkeyCheck,
    HotkeyDetails,
    ItemHeader,
}

/// Why a field can't be saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldError {
    pub field: Field,
    pub message: String,
}

/// The values on the settings page.
#[derive(Debug, Clone, PartialEq)]
pub struct SettingsForm {
    /// None: "Other…" chosen with no name.
    pub league: Option<String>,
    pub display_currency: String,
    pub divine_threshold_exalted: f64,
    pub listing_status: String,
    pub collapse_listings: bool,
    /// `roll_tolerance` in percent.
    pub tolerance_pct: f64,
    pub overlay_timeout_s: u32,
    pub restore_clipboard: bool,
    pub contact: String,
    pub trigger_mode: String,
    pub hotkey_check: String,
    pub hotkey_details: String,
    pub game_window_class: String,
    pub game_window_title: String,
    pub item_header: String,
}

/// Largest values the settings page offers. A larger value in config.toml is shown as the
/// maximum and kept until the user changes the field.
pub const MAX_DIVINE_THRESHOLD: f64 = 100_000.0;
pub const MAX_OVERLAY_TIMEOUT_S: u32 = 600;

/// `roll_tolerance` as a whole percentage.
pub fn tolerance_pct(t: f64) -> f64 {
    (t * 100.0).round()
}

impl SettingsForm {
    pub fn from_config(cfg: &Config) -> SettingsForm {
        let lower = |s: &str| s.trim().to_ascii_lowercase();
        SettingsForm {
            league: Some(cfg.league.clone()),
            display_currency: lower(&cfg.display_currency),
            divine_threshold_exalted: cfg.divine_threshold_exalted.round().clamp(0.0, MAX_DIVINE_THRESHOLD),
            listing_status: lower(&cfg.listing_status),
            collapse_listings: cfg.collapse_listings,
            tolerance_pct: tolerance_pct(cfg.roll_tolerance).clamp(0.0, 100.0),
            overlay_timeout_s: cfg.overlay_timeout_s.min(MAX_OVERLAY_TIMEOUT_S),
            restore_clipboard: cfg.restore_clipboard,
            contact: cfg.contact.clone(),
            trigger_mode: lower(&cfg.trigger_mode),
            hotkey_check: format_hotkey(&cfg.hotkey_check),
            hotkey_details: format_hotkey(&cfg.hotkey_details),
            game_window_class: cfg.game_window_class.clone(),
            game_window_title: cfg.game_window_title.clone(),
            item_header: cfg.item_header.clone(),
        }
    }

    /// `base` with the form's values. Values equal to `base`'s (ignoring case and hotkey
    /// spelling) or to how the page shows them (rounded, within the fields' ranges) keep
    /// `base`'s value, so saving rewrites only what the user changed.
    pub fn apply(&self, base: &Config) -> Result<Config, Vec<FieldError>> {
        let mut errors = Vec::new();
        let mut cfg = base.clone();
        let shown = SettingsForm::from_config(base);
        let keep_case = |old: &str, new: &str| {
            if old.trim().eq_ignore_ascii_case(new) { old.to_string() } else { new.to_string() }
        };
        match &self.league {
            Some(l) => cfg.league = keep_case(&base.league, l),
            None => errors.push(FieldError { field: Field::League, message: "Enter the league name".into() }),
        }
        cfg.display_currency = keep_case(&base.display_currency, &self.display_currency);
        cfg.listing_status = keep_case(&base.listing_status, &self.listing_status);
        cfg.trigger_mode = keep_case(&base.trigger_mode, &self.trigger_mode);
        if self.divine_threshold_exalted != shown.divine_threshold_exalted {
            cfg.divine_threshold_exalted = self.divine_threshold_exalted;
        }
        cfg.collapse_listings = self.collapse_listings;
        if self.tolerance_pct != shown.tolerance_pct {
            cfg.roll_tolerance = self.tolerance_pct / 100.0;
        }
        if self.overlay_timeout_s != shown.overlay_timeout_s {
            cfg.overlay_timeout_s = self.overlay_timeout_s;
        }
        cfg.restore_clipboard = self.restore_clipboard;
        cfg.contact = self.contact.trim().to_string();
        cfg.game_window_class = self.game_window_class.trim().to_string();
        cfg.game_window_title = self.game_window_title.trim().to_string();
        if self.item_header.trim().is_empty() {
            errors.push(FieldError {
                field: Field::ItemHeader,
                message: "Needed to recognise copied items".into(),
            });
        } else {
            cfg.item_header = self.item_header.trim().to_string();
        }
        let check = hotkey(Field::HotkeyCheck, &base.hotkey_check, &self.hotkey_check, &mut errors);
        let details = hotkey(Field::HotkeyDetails, &base.hotkey_details, &self.hotkey_details, &mut errors);
        if let (Some((check, check_combo)), Some((details, details_combo))) = (check, details) {
            if check_combo == details_combo {
                errors.push(FieldError {
                    field: Field::HotkeyDetails,
                    message: "Use a different key than for pricing".into(),
                });
            }
            cfg.hotkey_check = check;
            cfg.hotkey_details = details;
        }
        if errors.is_empty() { Ok(cfg) } else { Err(errors) }
    }
}

/// The config text for a hotkey field and its parsed form; `old` is kept when it is the
/// same shortcut.
fn hotkey(field: Field, old: &str, new: &str, errors: &mut Vec<FieldError>) -> Option<(String, KeyCombo)> {
    match new.trim().parse::<KeyCombo>() {
        Ok(combo) if old.parse::<KeyCombo>().as_ref() == Ok(&combo) => Some((old.to_string(), combo)),
        Ok(combo) => Some((combo.to_string(), combo)),
        Err(e) => {
            errors.push(FieldError { field, message: format!("Not a hotkey ({e}); write it like Ctrl+D") });
            None
        }
    }
}

/// Changes that only take effect after a restart.
pub fn needs_restart(old: &Config, new: &Config) -> bool {
    !old.trigger_mode.trim().eq_ignore_ascii_case(new.trigger_mode.trim())
        || !old.backend.trim().eq_ignore_ascii_case(new.backend.trim())
}

/// Did the saved change touch what the desktop binds are written from?
pub fn hotkeys_changed(old: &Config, new: &Config) -> bool {
    old.hotkey_check != new.hotkey_check || old.hotkey_details != new.hotkey_details
}

/// Free backup name for a config file: `config.toml.bak`, else `config.toml.bak.2`, …
pub fn backup_path(path: &Path) -> PathBuf {
    let with = |suffix: &str| {
        let mut s = path.as_os_str().to_owned();
        s.push(suffix);
        PathBuf::from(s)
    };
    let first = with(".bak");
    if !first.exists() {
        return first;
    }
    (2..).map(|n| with(&format!(".bak.{n}"))).find(|p| !p.exists()).unwrap_or(first)
}

/// Replace the config file at `path` with the default config, after copying it to a free
/// backup name. Returns the backup path, None when there was no file.
pub fn reset_config(path: &Path) -> anyhow::Result<Option<PathBuf>> {
    use anyhow::Context;
    let backup = if path.exists() {
        let to = backup_path(path);
        std::fs::copy(path, &to)
            .with_context(|| format!("backing up {} to {}", path.display(), to.display()))?;
        Some(to)
    } else {
        None
    };
    crate::desktop::setup::write_file(path, &crate::desktop::setup::default_config_toml())?;
    Ok(backup)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Confidence, Price, PriceSource};

    fn snapshot() -> StatusSnapshot {
        StatusSnapshot {
            desktop: DesktopKind::Hyprland,
            capabilities: Capabilities {
                modal_keys: true,
                click_outside: true,
                cursor: true,
                overlay: OverlayKind::LayerShell,
                copy_needs_consent: false,
                can_forward: true,
            },
            trigger_mode: TriggerMode::Hotkey,
            hotkeys: SetupState::Current,
            game_seen_unix: Some(1_000),
            engine: EngineState::Ready,
            league: Some("Standard".into()),
            rate_limited_until_unix: None,
        }
    }

    #[test]
    fn checklist_all_good() {
        let rows = status_rows(&snapshot(), &Config::default(), 1_300);
        let lines: Vec<(&str, Level, &str)> =
            rows.iter().map(|r| (r.title, r.level, r.detail.as_str())).collect();
        assert_eq!(
            lines,
            vec![
                (
                    "Desktop",
                    Level::Ok,
                    "Hyprland: Card at the cursor · Esc closes, Enter opens details · a click elsewhere closes it"
                ),
                ("Hotkeys", Level::Ok, "Ctrl+D prices an item, Ctrl+Alt+D opens the details view"),
                ("Game", Level::Ok, "Path of Exile 2 seen 5 min ago"),
                ("Price data", Level::Ok, "Ready for Standard"),
                ("Searches", Level::Ok, "Ready"),
            ]
        );
        assert!(rows.iter().all(|r| r.action.is_none()));
        assert_eq!(status_pill(Some(&snapshot()), 1_300), (Level::Ok, "Ready"));
    }

    #[test]
    fn checklist_problems() {
        let s = StatusSnapshot {
            desktop: DesktopKind::Gnome,
            capabilities: Capabilities {
                overlay: OverlayKind::PlainWindow,
                copy_needs_consent: true,
                ..Capabilities::default()
            },
            hotkeys: SetupState::Missing,
            game_seen_unix: None,
            engine: EngineState::Failed("no connection to the trade site".into()),
            league: None,
            rate_limited_until_unix: Some(1_042),
            ..snapshot()
        };
        let rows = status_rows(&s, &Config::default(), 1_000);
        assert_eq!(rows[0].level, Level::Warn);
        assert_eq!(
            rows[0].detail,
            "GNOME: Card opens as a normal window · Click the card, then Esc closes it · \
             the copy key asks once for input permission"
        );
        assert_eq!((rows[1].level, rows[1].action), (Level::Fail, Some(Action::SetUpHotkeys)));
        assert_eq!(
            (rows[2].level, rows[2].detail.as_str()),
            (Level::Pending, "Not seen yet. Start Path of Exile 2.")
        );
        assert_eq!(rows[3].detail, "No connection to the trade site (retrying)");
        assert_eq!(rows[4].detail, "Rate limited by the trade site, ready in 42 s");
        assert_eq!(status_pill(Some(&s), 1_000), (Level::Fail, "No price data"));
        // The limit has passed.
        assert_eq!(status_rows(&s, &Config::default(), 1_042)[4].level, Level::Ok);

        let outdated = StatusSnapshot { hotkeys: SetupState::Outdated, ..snapshot() };
        let row = &status_rows(&outdated, &Config::default(), 1_000)[1];
        assert_eq!((row.level, row.action), (Level::Warn, Some(Action::UpdateHotkeys)));
        let unsupported = StatusSnapshot {
            hotkeys: SetupState::Unsupported("setup does not support xfce".into()),
            ..snapshot()
        };
        assert_eq!(status_rows(&unsupported, &Config::default(), 0)[1].detail, "Setup does not support xfce");
        let copy =
            StatusSnapshot { trigger_mode: TriggerMode::Copy, hotkeys: SetupState::Missing, ..snapshot() };
        let row = &status_rows(&copy, &Config::default(), 0)[1];
        assert_eq!((row.title, row.level, row.action), ("Trigger", Level::Ok, None));
    }

    #[test]
    fn pill_order() {
        let now = 1_000;
        assert_eq!(status_pill(None, now), (Level::Pending, "Starting"));
        let s = |f: fn(&mut StatusSnapshot)| {
            let mut s = snapshot();
            f(&mut s);
            status_pill(Some(&s), now)
        };
        assert_eq!(s(|s| s.engine = EngineState::Loading), (Level::Pending, "Loading"));
        assert_eq!(s(|s| s.hotkeys = SetupState::Missing), (Level::Fail, "Needs setup"));
        assert_eq!(s(|s| s.hotkeys = SetupState::Outdated), (Level::Warn, "Update hotkeys"));
        assert_eq!(s(|s| s.rate_limited_until_unix = Some(2_000)), (Level::Warn, "Rate limited"));
        assert_eq!(
            s(|s| {
                s.hotkeys = SetupState::Missing;
                s.trigger_mode = TriggerMode::Copy;
            }),
            (Level::Ok, "Ready")
        );
    }

    #[test]
    fn banners_for_setup_states() {
        let missing = setup_banner(&SetupState::Missing, TriggerMode::Hotkey).unwrap();
        assert_eq!((missing.level, missing.action), (Level::Fail, Some(Action::SetUpHotkeys)));
        let outdated = setup_banner(&SetupState::Outdated, TriggerMode::Hotkey).unwrap();
        assert_eq!((outdated.level, outdated.action), (Level::Warn, Some(Action::UpdateHotkeys)));
        assert_eq!(setup_banner(&SetupState::Current, TriggerMode::Hotkey), None);
        assert_eq!(setup_banner(&SetupState::Unsupported("no".into()), TriggerMode::Hotkey), None);
        assert_eq!(setup_banner(&SetupState::Missing, TriggerMode::Copy), None);
        assert_eq!(Action::SetUpHotkeys.label(), "Set up hotkeys");
    }

    #[test]
    fn sentences() {
        assert_eq!(sentence("reloaded Hyprland"), "Reloaded Hyprland.");
        assert_eq!(sentence("add this line yourself:"), "Add this line yourself:");
        assert_eq!(sentence(" Done. "), "Done.");
        assert_eq!(sentence(""), "");
        assert_eq!(sentence("poe2-pricer is already running"), "poe2-pricer is already running.");
    }

    #[test]
    fn ages() {
        assert_eq!(ago(-5), "just now");
        assert_eq!(ago(59), "just now");
        assert_eq!(ago(60), "1 min ago");
        assert_eq!(ago(3599), "59 min ago");
        assert_eq!(ago(7200), "2 h ago");
        assert_eq!(ago(86_400), "1 day ago");
        assert_eq!(ago(3 * 86_400), "3 days ago");
    }

    #[test]
    fn setup_changes_in_plain_words() {
        let home = Path::new("/home/u");
        let lua = PathBuf::from("/home/u/.config/hypr/hyprland.lua");
        let changes = vec![
            Change::Write {
                path: "/home/u/.config/hypr/poe2-pricer.lua".into(),
                contents: String::new(),
                created: true,
                summary: "Hyprland binds and submap (no autostart)".into(),
            },
            Change::Backup {
                from: lua.clone(),
                to: "/home/u/.config/hypr/hyprland.lua.poe2-pricer.bak".into(),
            },
            Change::Write {
                path: lua.clone(),
                contents: String::new(),
                created: false,
                summary: "append `x`".into(),
            },
            Change::Remove { path: "/etc/elsewhere".into() },
            Change::Run {
                argv: vec!["gsettings".into(), "reset".into()],
                summary: "clear an old poe2-pricer GNOME shortcut".into(),
            },
            Change::Notice("kept existing ~/.config/poe2-pricer/config.toml".into()),
        ];
        let words: Vec<String> = changes.iter().filter_map(|c| describe_change(c, home)).collect();
        assert_eq!(
            words,
            vec![
                "Create ~/.config/hypr/poe2-pricer.lua (Hyprland binds and submap (no autostart))",
                "Back up ~/.config/hypr/hyprland.lua to ~/.config/hypr/hyprland.lua.poe2-pricer.bak",
                "Update ~/.config/hypr/hyprland.lua (append `x`)",
                "Remove /etc/elsewhere",
                "Clear an old poe2-pricer GNOME shortcut",
            ]
        );
        let extra = vec!["reloaded Hyprland".to_string(), "[dry-run] would reload Hyprland".to_string()];
        assert_eq!(
            notices(&changes, &extra),
            vec![
                "kept existing ~/.config/poe2-pricer/config.toml",
                "reloaded Hyprland",
                "Setup will reload Hyprland"
            ]
        );
    }

    #[test]
    fn manual_lines_come_from_indented_notice_lines() {
        let n = [
            "~/.config/hypr/hyprland.lua not found; add this line to your Hyprland config yourself:\n    require(\"poe2-pricer\")",
            "reloaded Hyprland",
            "two lines:\n\tbind = a\n  \n    bind = b",
        ];
        assert_eq!(manual_lines(&n), vec!["require(\"poe2-pricer\")", "bind = a", "bind = b"]);
        assert!(manual_lines(&["poe2-pricer is already running"]).is_empty());
    }

    fn entry(raw: &str, at: i64) -> Entry {
        let text = include_str!("../../../tests/fixtures/own_stackable_currency.txt");
        let item = Item { raw: raw.into(), ..crate::parser::parse_item(text).unwrap() };
        let plan: QueryPlan =
            serde_json::from_str(r#"{"league":"Standard","listing_status":"online","filters":[]}"#).unwrap();
        let result = PriceResult {
            source: PriceSource::Trade,
            estimate: Some(Price { amount: 1.0, currency: "exalted".into() }),
            low: None,
            high: None,
            total_listed: Some(3),
            listings: Vec::new(),
            trade_url: None,
            notes: Vec::new(),
            plan: None,
            confidence: Confidence::default(),
            equivalent: None,
            value_in_exalted: None,
            trend: None,
            data_age_s: None,
        };
        Entry { item: Box::new(item), plan: Box::new(plan), result: Box::new(result), checked_unix: at }
    }

    #[test]
    fn history_is_capped_and_never_searches_by_itself() {
        let (tx, rx) = async_channel::unbounded();
        let mut recent = Recent::new(tx);
        for i in 0..40 {
            recent.record(entry(&format!("item {i}"), i));
        }
        assert_eq!(recent.history().iter().count(), HISTORY_LEN);
        assert_eq!(recent.history().get(0).unwrap().item.raw, "item 39");
        assert_eq!(recent.history().iter().last().unwrap().item.raw, "item 10");
        assert!(rx.is_empty(), "recording results sends nothing");

        // The same item again moves to the top instead of filling the list.
        recent.record(entry("item 20", 50));
        assert_eq!(recent.history().iter().count(), HISTORY_LEN);
        assert_eq!(
            (
                recent.history().get(0).unwrap().item.raw.as_str(),
                recent.history().get(0).unwrap().checked_unix
            ),
            ("item 20", 50)
        );
        assert_eq!(recent.history().iter().filter(|e| e.item.raw == "item 20").count(), 1);
        assert!(rx.is_empty());

        assert!(recent.search_again(1));
        assert!(!recent.search_again(HISTORY_LEN));
        match rx.try_recv() {
            Ok(UiRequest::Search { item, origin: Origin::Window, .. }) => assert_eq!(item.raw, "item 39"),
            other => panic!("expected one window search, got {other:?}"),
        }
        assert!(rx.is_empty());
    }

    #[test]
    fn leagues_from_the_captured_list() {
        let json = include_str!("../../../tests/data/trade_leagues.json");
        let leagues = league_choices(json, "poe2");
        assert_eq!(
            leagues,
            vec!["Conquerors of Wraeclast", "HC Conquerors of Wraeclast", "Standard", "Hardcore"]
        );
        assert!(league_choices(json, "pc").is_empty());
        assert!(league_choices("not json", "poe2").is_empty());
        let ssf = r#"{"result":[{"id":"SSF Standard","realm":"poe2"},{"id":"Standard","realm":"poe2"}]}"#;
        assert_eq!(league_choices(ssf, "poe2"), vec!["Standard"]);

        assert_eq!(
            league_labels(Some("Conquerors of Wraeclast"), &leagues[2..]),
            vec!["Current (auto): Conquerors of Wraeclast", "Standard", "Hardcore", "Other…"]
        );
        assert_eq!(league_labels(None, &[]), vec!["Current (auto)", "Other…"]);
        assert_eq!(league_selection("auto", &leagues), (0, String::new()));
        assert_eq!(league_selection("Standard", &leagues), (3, String::new()));
        assert_eq!(
            league_selection("Private League (PL123)", &leagues),
            (5, "Private League (PL123)".into())
        );
        assert_eq!(league_value(0, &leagues, ""), Some("auto".into()));
        assert_eq!(league_value(3, &leagues, ""), Some("Standard".into()));
        assert_eq!(league_value(5, &leagues, " Mine "), Some("Mine".into()));
        assert_eq!(league_value(5, &leagues, " "), None);
    }

    #[test]
    fn unchanged_form_keeps_the_config() {
        let cfg = Config {
            display_currency: "Divine".into(),
            hotkey_check: "CTRL, D".into(),
            roll_tolerance: 0.85,
            ..Config::default()
        };
        let form = SettingsForm::from_config(&cfg);
        assert_eq!(form.hotkey_check, "Ctrl+D");
        assert_eq!(form.display_currency, "divine");
        assert_eq!(form.tolerance_pct, 85.0);
        assert_eq!(form.apply(&cfg), Ok(cfg.clone()));
        assert!(!needs_restart(&cfg, &cfg) && !hotkeys_changed(&cfg, &cfg));
    }

    #[test]
    fn values_beyond_the_fields_are_kept_until_changed() {
        let cfg = Config {
            overlay_timeout_s: 900,
            divine_threshold_exalted: 250_000.5,
            roll_tolerance: 1.2,
            ..Config::default()
        };
        let mut form = SettingsForm::from_config(&cfg);
        assert_eq!(form.overlay_timeout_s, MAX_OVERLAY_TIMEOUT_S);
        assert_eq!(form.divine_threshold_exalted, MAX_DIVINE_THRESHOLD);
        assert_eq!(form.tolerance_pct, 100.0);
        assert_eq!(form.apply(&cfg), Ok(cfg.clone()));

        form.contact = "me@example.org".into();
        let new = form.apply(&cfg).unwrap();
        assert_eq!((new.overlay_timeout_s, new.roll_tolerance), (900, 1.2));
        assert_eq!(new.divine_threshold_exalted, 250_000.5);

        form.overlay_timeout_s = 30;
        assert_eq!(form.apply(&cfg).unwrap().overlay_timeout_s, 30);
    }

    #[test]
    fn form_changes_and_errors() {
        let cfg = Config::default();
        let mut form = SettingsForm::from_config(&cfg);
        form.league = Some("Standard".into());
        form.tolerance_pct = 80.0;
        form.hotkey_check = "ctrl+shift+d".into();
        form.trigger_mode = "copy".into();
        form.contact = "  me@example.org ".into();
        let new = form.apply(&cfg).unwrap();
        assert_eq!(new.league, "Standard");
        assert_eq!(new.roll_tolerance, 0.8);
        assert_eq!(new.hotkey_check, "Ctrl+Shift+D");
        assert_eq!(new.hotkey_details, cfg.hotkey_details);
        assert_eq!(new.contact, "me@example.org");
        assert!(needs_restart(&cfg, &new));
        assert!(hotkeys_changed(&cfg, &new));

        let mut bad = SettingsForm::from_config(&cfg);
        bad.league = None;
        bad.hotkey_check = "Ctrl+".into();
        bad.item_header = " ".into();
        let fields: Vec<Field> = bad.apply(&cfg).unwrap_err().into_iter().map(|e| e.field).collect();
        assert_eq!(fields, vec![Field::League, Field::ItemHeader, Field::HotkeyCheck]);

        let mut same = SettingsForm::from_config(&cfg);
        same.hotkey_details = "Ctrl+D".into();
        let errors = same.apply(&cfg).unwrap_err();
        assert_eq!(errors[0].field, Field::HotkeyDetails);
        assert_eq!(errors[0].message, "Use a different key than for pricing");
    }

    #[test]
    fn choices_cover_the_config_values() {
        let values = |c: &[(&str, &str)]| c.iter().map(|(v, _)| v.to_string()).collect::<Vec<_>>();
        assert_eq!(values(&LISTING_STATUSES), crate::pricing::query::STATUS_OPTIONS);
        assert_eq!(values(&DISPLAY_CURRENCIES), crate::config::DISPLAY_CURRENCIES);
        assert_eq!(values(&TRIGGER_MODES), crate::config::TRIGGER_MODES);
        assert_eq!(choice_index(&LISTING_STATUSES, "Online"), 3);
        assert_eq!(choice_index(&LISTING_STATUSES, "nonsense"), 0);
    }

    #[test]
    fn reset_keeps_a_backup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("config.toml");
        assert_eq!(reset_config(&path).unwrap(), None);
        assert_eq!(Config::load_from(&path).unwrap(), Config::default());

        std::fs::write(&path, "league = [").unwrap();
        let first = reset_config(&path).unwrap().unwrap();
        assert_eq!(first, dir.path().join("config.toml.bak"));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "league = [");
        std::fs::write(&path, "league = 1").unwrap();
        let second = reset_config(&path).unwrap().unwrap();
        assert_eq!(second, dir.path().join("config.toml.bak.2"));
        assert_eq!(std::fs::read_to_string(&first).unwrap(), "league = [", "older backup kept");
        assert_eq!(Config::load_from(&path).unwrap(), Config::default());
    }
}
