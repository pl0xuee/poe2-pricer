//! `poe2-pricer doctor`: check the desktop, the config, the hotkey binds, the daemon, the
//! game window and the price APIs, one line each.
//!
//! `run` gathers the `Facts` (the only part that touches the system and the network: the
//! trade league list, which is cached for a day, and one poe.ninja overview); `checks` turns
//! them into the report.

use crate::config::{Config, TriggerMode};
use crate::desktop::backend::detect::{self, Detection, desktop_label, desktop_title};
use crate::desktop::backend::sway::Sway;
use crate::desktop::backend::{DesktopKind, OverlayKind, WindowInfo, WindowRef, copy_combo};
use crate::desktop::hypr::{self, ActiveWindow};
use crate::desktop::ipc;
use crate::desktop::setup::{self, SetupPaths, SetupState};
use crate::keycombo::KeyCombo;
use crate::pricing::ninja::NinjaCache;
use crate::pricing::{self, FALLBACK_LEAGUE};
use crate::protocol::Command;
use crate::trade::{League, TradeClient};
use std::io::Write;
use std::path::{Path, PathBuf};

/// Outcome of one check.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    Ok,
    /// Works, but something needs attention.
    Warn,
    /// Broken: `doctor` exits with an error.
    Fail,
}

/// One line of the report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Check {
    pub name: &'static str,
    pub status: Status,
    pub message: String,
}

impl Check {
    fn new(name: &'static str, status: Status, message: impl Into<String>) -> Self {
        Self { name, status, message: message.into() }
    }
}

/// Did the daemon answer a ping?
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Daemon {
    /// Running; its status message.
    Running(String),
    NotRunning,
    /// Something owns the socket but did not answer properly.
    NotAnswering(String),
}

/// Everything the report is made from.
#[derive(Debug, Clone)]
pub struct Facts {
    pub config_path: PathBuf,
    /// None: the file does not exist.
    pub config_text: Option<String>,
    pub detection: Detection,
    /// None: setup has nothing to install on this desktop.
    pub binds: Option<SetupState>,
    pub daemon: Daemon,
    /// The open windows; None where the desktop can't list them.
    pub windows: Option<Vec<WindowInfo>>,
    /// The trade league list, or why it could not be loaded.
    pub leagues: Result<Vec<League>, String>,
    /// Could poe.ninja currency prices for the league be loaded? None: not checked.
    pub ninja: Option<bool>,
}

/// Check the config file at `path` (`None` text: the file does not exist).
pub fn check_config(path: &Path, text: Option<&str>) -> (Vec<Check>, Config) {
    let shown = path.display();
    let Some(text) = text else {
        return (
            vec![Check::new("config", Status::Ok, format!("{shown} not found, using defaults"))],
            Config::default(),
        );
    };
    match Config::from_toml(text) {
        Ok((cfg, warnings)) => {
            let mut checks = vec![Check::new("config", Status::Ok, shown.to_string())];
            checks.extend(warnings.into_iter().map(|w| Check::new("config", Status::Warn, w)));
            (checks, cfg)
        }
        Err(e) => (vec![Check::new("config", Status::Fail, format!("{shown}: {e}"))], Config::default()),
    }
}

/// Report the state of the hotkey binds.
pub fn check_binds(state: Option<&SetupState>) -> Check {
    let Some(state) = state else { return Check::new("binds", Status::Ok, "nothing to install here") };
    match state {
        SetupState::Current => Check::new("binds", Status::Ok, "up to date"),
        SetupState::Missing => Check::new("binds", Status::Fail, "not installed: run `poe2-pricer setup`"),
        SetupState::Outdated => Check::new("binds", Status::Warn, "out of date: run `poe2-pricer setup`"),
        SetupState::Unsupported(why) => Check::new("binds", Status::Warn, why.clone()),
    }
}

/// The desktop and what poe2-pricer can do on it.
pub fn check_desktop(det: &Detection, cfg: &Config) -> Vec<Check> {
    let desktop = det.desktop;
    let title = desktop_title(desktop);
    let caps = detect::capabilities(det);
    let mut checks = Vec::new();
    let source = if det.configured { ", set by backend in config.toml" } else { "" };
    checks.push(if desktop == DesktopKind::Unknown {
        Check::new(
            "desktop",
            Status::Warn,
            format!(
                "not recognised ({} session); set backend in config.toml to one of {}",
                det.session.name(),
                DesktopKind::NAMES.join(", ")
            ),
        )
    } else {
        Check::new(
            "desktop",
            Status::Ok,
            format!("{} ({} session{source})", desktop_label(desktop), det.session.name()),
        )
    });
    if desktop != DesktopKind::Hyprland {
        checks.push(if det.x11 {
            Check::new("x11", Status::Ok, "X display found (hotkeys, keys and pointer go through it)")
        } else {
            Check::new("x11", Status::Warn, "missing: no X display (Xwayland) at $DISPLAY")
        });
    }

    let copy = copy_combo();
    match cfg.trigger_mode(desktop) {
        TriggerMode::Copy => checks.push(Check::new(
            "hotkeys",
            Status::Ok,
            format!("copy mode: press {copy} over an item in the game to price it"),
        )),
        TriggerMode::Hotkey => {
            let shown = |s: &str| s.parse::<KeyCombo>().map_or_else(|_| s.to_string(), |k| k.to_string());
            let hotkeys = format!("{} and {}", shown(&cfg.hotkey_check), shown(&cfg.hotkey_details));
            checks.push(if desktop == DesktopKind::Hyprland {
                Check::new("hotkeys", Status::Ok, format!("{hotkeys} through the Hyprland binds"))
            } else if det.x11 {
                Check::new("hotkeys", Status::Ok, format!("{hotkeys}, taken while the game is focused"))
            } else {
                Check::new(
                    "hotkeys",
                    Status::Fail,
                    "missing: without an X display poe2-pricer can't take the hotkeys; set trigger_mode = \
                     \"copy\" in config.toml",
                )
            });
            if caps.copy_needs_consent {
                checks.push(Check::new(
                    "copy key",
                    Status::Ok,
                    format!(
                        "needs consent: {title} may ask once per session to allow remote input so that \
                         poe2-pricer can send {copy}; set trigger_mode = \"copy\" to avoid it"
                    ),
                ));
            }
        }
    }

    checks.push(if desktop == DesktopKind::Hyprland || det.data_control == Some(true) {
        Check::new("clipboard", Status::Ok, "Wayland clipboard (data-control)")
    } else if det.x11 {
        Check::new("clipboard", Status::Ok, "X11 clipboard")
    } else {
        Check::new(
            "clipboard",
            Status::Fail,
            format!(
                "missing: {title} offers no clipboard access to background apps and there is no X display"
            ),
        )
    });
    if desktop == DesktopKind::Unknown {
        return checks;
    }
    checks.push(match caps.overlay {
        OverlayKind::LayerShell => Check::new("overlay", Status::Ok, "layer-shell"),
        OverlayKind::X11Popup => Check::new("overlay", Status::Ok, "X11 popup"),
        OverlayKind::PlainWindow => Check::new(
            "overlay",
            Status::Warn,
            "missing: the price card opens as a normal window; run the game in Windowed or Borderless mode",
        ),
    });
    checks.push(if caps.modal_keys {
        Check::new("card keys", Status::Ok, "Esc and Enter work while the card is open")
    } else {
        Check::new("card keys", Status::Warn, "missing: click the card before using Esc and Enter")
    });
    checks.push(if caps.cursor {
        Check::new("cursor", Status::Ok, "the card opens next to the item")
    } else {
        Check::new("cursor", Status::Warn, "missing: the card can't follow the pointer")
    });
    checks
}

/// Is the daemon running?
pub fn check_daemon(daemon: &Daemon) -> Check {
    match daemon {
        Daemon::Running(msg) => Check::new("daemon", Status::Ok, msg.clone()),
        Daemon::NotRunning => Check::new("daemon", Status::Warn, "not running"),
        Daemon::NotAnswering(e) => Check::new("daemon", Status::Fail, format!("not answering: {e}")),
    }
}

/// Is the game window open, and can poe2-pricer reach it?
pub fn check_game(windows: Option<&[WindowInfo]>, cfg: &Config, desktop: DesktopKind) -> Check {
    let wanted = format!("class {:?} or title {:?}", cfg.game_window_class, cfg.game_window_title);
    let Some(windows) = windows else {
        return Check::new(
            "game",
            Status::Ok,
            format!(
                "{} can't list windows here; the game is the window with {wanted}",
                desktop_title(desktop)
            ),
        );
    };
    match windows.iter().find(|w| w.is_game(cfg)) {
        Some(w) if !w.xwayland && desktop != DesktopKind::Hyprland => Check::new(
            "game",
            Status::Warn,
            format!(
                "\"{}\" runs as a native Wayland window, which poe2-pricer can't reach on {}; run the game \
                 under Xwayland",
                w.title,
                desktop_title(desktop)
            ),
        ),
        Some(w) => Check::new("game", Status::Ok, format!("found \"{}\" ({})", w.title, w.class)),
        None => {
            let candidates = candidates(windows);
            let open = if candidates.is_empty() {
                "is the game running?".to_string()
            } else {
                let list: Vec<String> =
                    candidates.iter().map(|w| format!("class {:?} title {:?}", w.class, w.title)).collect();
                format!(
                    "if one of these is the game, set game_window_class in config.toml to its class: {}",
                    list.join("; ")
                )
            };
            Check::new("game", Status::Warn, format!("no window with {wanted}; {open}"))
        }
    }
}

/// Windows that may be the game under another class or title.
fn candidates(windows: &[WindowInfo]) -> Vec<&WindowInfo> {
    let likely = |w: &&WindowInfo| {
        let (class, title) = (w.class.to_ascii_lowercase(), w.title.to_ascii_lowercase());
        class.starts_with("steam_app_") || class.contains("exile") || title.contains("path of exile")
    };
    windows.iter().filter(likely).collect()
}

/// The league prices come from: the configured one, or the current trade league for "auto".
pub fn league_for(cfg: &Config, leagues: &[League]) -> String {
    let l = cfg.league.trim();
    if l.is_empty() || l.eq_ignore_ascii_case("auto") {
        pricing::pick_league(leagues, &cfg.endpoints.realm).unwrap_or_else(|| FALLBACK_LEAGUE.to_string())
    } else {
        l.to_string()
    }
}

/// The trade site and poe.ninja.
pub fn check_apis(leagues: &Result<Vec<League>, String>, ninja: Option<bool>, cfg: &Config) -> Vec<Check> {
    let mut checks = Vec::new();
    let league = match leagues {
        Ok(list) => {
            let league = league_for(cfg, list);
            checks.push(if list.iter().any(|l| l.id == league) {
                Check::new("trade", Status::Ok, format!("league {league}"))
            } else {
                Check::new(
                    "trade",
                    Status::Warn,
                    format!("league {league:?} is not in the trade league list; check league in config.toml"),
                )
            });
            Some(league)
        }
        Err(e) => {
            checks.push(Check::new("trade", Status::Fail, format!("league list not loaded: {e}")));
            None
        }
    };
    if let (Some(league), Some(ok)) = (league, ninja) {
        checks.push(if ok {
            Check::new("poe.ninja", Status::Ok, format!("currency prices for {league}"))
        } else {
            Check::new(
                "poe.ninja",
                Status::Warn,
                format!("no currency prices for {league}; is poe.ninja reachable?"),
            )
        });
    }
    checks
}

/// Every check, in report order.
pub fn checks(facts: &Facts) -> Vec<Check> {
    let (mut checks, cfg) = check_config(&facts.config_path, facts.config_text.as_deref());
    let desktop = facts.detection.desktop;
    checks.extend(check_desktop(&facts.detection, &cfg));
    checks.push(check_binds(facts.binds.as_ref()));
    checks.push(check_daemon(&facts.daemon));
    checks.push(check_game(facts.windows.as_deref(), &cfg, desktop));
    checks.extend(check_apis(&facts.leagues, facts.ninja, &cfg));
    checks
}

/// Write the checks, one per line.
pub fn render(checks: &[Check], out: &mut dyn Write) -> std::io::Result<()> {
    for c in checks {
        let status = match c.status {
            Status::Ok => "ok",
            Status::Warn => "warning",
            Status::Fail => "FAILED",
        };
        writeln!(out, "{:<10} {:<8} {}", c.name, status, c.message)?;
    }
    Ok(())
}

/// The open windows on Hyprland and sway.
async fn windows(desktop: DesktopKind) -> Option<Vec<WindowInfo>> {
    match desktop {
        DesktopKind::Hyprland => {
            let reply = hypr::Hypr::from_env().ok()?.request("j/clients").await.ok()?;
            let clients: Vec<ActiveWindow> = serde_json::from_str(&reply).ok()?;
            Some(
                clients
                    .into_iter()
                    .map(|c| WindowInfo {
                        id: WindowRef::Hypr(c.address),
                        class: c.class,
                        title: c.title,
                        xwayland: c.xwayland,
                    })
                    .collect(),
            )
        }
        DesktopKind::Sway => Some(Sway::from_env()?.tree().await.ok()?.windows()),
        _ => None,
    }
}

/// Can GTK put the card on a layer-shell surface here? None without a display.
#[cfg(feature = "gui")]
fn probe_layer_shell() -> Option<bool> {
    gtk::init().ok()?;
    Some(gtk4_layer_shell::is_supported())
}

#[cfg(not(feature = "gui"))]
fn probe_layer_shell() -> Option<bool> {
    None
}

async fn daemon_state() -> Daemon {
    let ping = ipc::send(&ipc::socket_path(), &Command::Ping, ipc::PROBE_TIMEOUT).await;
    match ping {
        Ok(reply) => Daemon::Running(reply.message.unwrap_or_else(|| "running".into())),
        Err(_) if !ipc::ping_means_running(&ping) => Daemon::NotRunning,
        Err(e) => Daemon::NotAnswering(e.to_string()),
    }
}

/// The league list, through the trade client's day-long cache.
async fn leagues(cfg: &Config) -> Result<Vec<League>, String> {
    let client = TradeClient::new(cfg, Config::cache_dir()).map_err(|e| e.to_string())?;
    client.leagues().await.map_err(|e| e.to_string())
}

async fn ninja(cfg: &Config, league: &str) -> bool {
    match NinjaCache::new(cfg, Config::cache_dir(), None) {
        Ok(cache) => cache.overview(league, "Currency").await.is_some(),
        Err(_) => false,
    }
}

/// Run every check and print the report. Returns false when a check failed.
pub async fn run(out: &mut dyn Write) -> anyhow::Result<bool> {
    let config_path = Config::path();
    let config_text = match std::fs::read_to_string(&config_path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => anyhow::bail!("reading {}: {e}", config_path.display()),
    };
    let (_, cfg) = check_config(&config_path, config_text.as_deref());

    let mut detection = detect::detect(&cfg);
    if detection.desktop != DesktopKind::Hyprland {
        detection.data_control = detect::probe_data_control().await;
        detection.layer_shell = probe_layer_shell();
    }
    let paths = SetupPaths::from_env()?;
    let binds = setup::binds_state(&paths, &cfg, detection.desktop);
    let leagues = leagues(&cfg).await;
    let ninja = match &leagues {
        Ok(list) => Some(ninja(&cfg, &league_for(&cfg, list)).await),
        Err(_) => None,
    };
    let facts = Facts {
        config_path,
        config_text,
        binds,
        daemon: daemon_state().await,
        windows: windows(detection.desktop).await,
        detection,
        leagues,
        ninja,
    };

    let checks = checks(&facts);
    render(&checks, out)?;
    Ok(checks.iter().all(|c| c.status != Status::Fail))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rendered(checks: &[Check]) -> String {
        let mut out = Vec::new();
        render(checks, &mut out).unwrap();
        String::from_utf8(out).unwrap()
    }

    #[test]
    fn config_checks() {
        let path = Path::new("/c/config.toml");
        let (checks, _) = check_config(path, None);
        assert_eq!(rendered(&checks), "config     ok       /c/config.toml not found, using defaults\n");

        let (checks, cfg) = check_config(path, Some("league = \"Standard\"\nfoo = 1\n"));
        assert_eq!(cfg.league, "Standard");
        assert_eq!(
            rendered(&checks),
            "config     ok       /c/config.toml\nconfig     warning  unknown key foo (ignored)\n"
        );

        let (checks, _) = check_config(path, Some("listing_status = \"nope\""));
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, Status::Fail);
    }

    #[test]
    fn bind_checks() {
        assert_eq!(check_binds(Some(&SetupState::Current)).status, Status::Ok);
        assert_eq!(check_binds(Some(&SetupState::Missing)).status, Status::Fail);
        assert_eq!(check_binds(Some(&SetupState::Outdated)).status, Status::Warn);
        let c = check_binds(Some(&SetupState::Unsupported("setup does not recognise this desktop".into())));
        assert_eq!(rendered(&[c]), "binds      warning  setup does not recognise this desktop\n");
        assert_eq!(rendered(&[check_binds(None)]), "binds      ok       nothing to install here\n");
    }

    fn window(class: &str, title: &str, xwayland: bool) -> WindowInfo {
        WindowInfo { id: WindowRef::None, class: class.into(), title: title.into(), xwayland }
    }

    #[test]
    fn game_window() {
        let cfg = Config::default();
        let game = window("steam_app_2694490", "Path of Exile 2", true);
        let c = check_game(Some(&[window("firefox", "x", false), game]), &cfg, DesktopKind::Kde);
        assert_eq!(c.status, Status::Ok);

        let native = window("steam_app_2694490", "Path of Exile 2", false);
        assert_eq!(
            check_game(Some(std::slice::from_ref(&native)), &cfg, DesktopKind::Kde).status,
            Status::Warn
        );
        assert_eq!(check_game(Some(&[native]), &cfg, DesktopKind::Hyprland).status, Status::Ok);

        let renamed = window("steam_app_1", "PathOfExile", true);
        let c = check_game(Some(&[window("firefox", "x", false), renamed]), &cfg, DesktopKind::Sway);
        assert_eq!(c.status, Status::Warn);
        assert!(c.message.contains("class \"steam_app_1\""), "{}", c.message);
        assert!(!c.message.contains("firefox"), "{}", c.message);

        let c = check_game(Some(&[window("firefox", "x", false)]), &cfg, DesktopKind::Sway);
        assert!(c.message.ends_with("is the game running?"), "{}", c.message);
        assert_eq!(check_game(None, &cfg, DesktopKind::Gnome).status, Status::Ok);
    }

    fn league(id: &str) -> League {
        League { id: id.into(), realm: Some("poe2".into()), text: None }
    }

    #[test]
    fn api_checks() {
        let cfg = Config::default();
        let list = Ok(vec![league("Standard"), league("Foo")]);
        assert_eq!(
            rendered(&check_apis(&list, Some(true), &cfg)),
            "trade      ok       league Foo\npoe.ninja  ok       currency prices for Foo\n"
        );
        assert_eq!(check_apis(&list, Some(false), &cfg)[1].status, Status::Warn);
        let typo = Config { league: "Standrad".into(), ..Config::default() };
        assert_eq!(check_apis(&list, Some(true), &typo)[0].status, Status::Warn);
        assert_eq!(
            rendered(&check_apis(&Err("timed out".into()), None, &cfg)),
            "trade      FAILED   league list not loaded: timed out\n"
        );
    }
}
