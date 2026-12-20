//! Display smoke test of the app window: first run, hotkey setup, all good, settings, recent
//! checks and the config error window, on a temporary home directory. Run like `ui::smoke`:
//! `RUSTFLAGS="--cfg poe2_pricer_display_tests" WAYLAND_DISPLAY=… cargo test ui::app::smoke -- --ignored`,
//! with `POE2_PRICER_SMOKE_SHOTS=<dir>` for `grim` screenshots of each state.
//!
//! Hotkey setup really runs (into the temporary directory) and reloads a running Hyprland,
//! so use a nested or headless compositor; the test refuses to run inside Hyprland.

use std::path::Path;
use std::rc::Rc;
use std::time::{Duration, Instant};

use gtk::glib;
use gtk::prelude::*;

use super::config_error::ConfigErrorWindow;
use super::state::{Action, Entry};
use super::status::SetupStep;
use super::{AppEnv, AppWindow, RECENT, SETTINGS};
use crate::config::{Config, TriggerMode};
use crate::desktop::backend::{Capabilities, DesktopKind, OverlayKind};
use crate::desktop::setup::{self, SetupPaths, SetupState};
use crate::model::{Confidence, Price, PriceResult, PriceSource, QueryPlan};
use crate::protocol::{EngineState, Origin, StatusSnapshot, UiRequest};
use crate::ui::logic::now_unix;

fn shot(name: &str) {
    if let Ok(dir) = std::env::var("POE2_PRICER_SMOKE_SHOTS") {
        let path = format!("{dir}/{name}.png");
        let ok = std::process::Command::new("grim").arg(&path).status().is_ok_and(|s| s.success());
        eprintln!("screenshot {path}: {ok}");
    }
}

fn pump(ms: u64) {
    let ctx = glib::MainContext::default();
    let end = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < end {
        while ctx.iteration(false) {}
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Run the main loop until `done`, at most `secs` seconds.
fn pump_until(secs: u64, done: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(secs);
    while !done() && Instant::now() < end {
        pump(20);
    }
    assert!(done(), "timed out");
}

fn snapshot(
    hotkeys: SetupState,
    engine: EngineState,
    league: Option<&str>,
    game_seen: Option<u64>,
) -> StatusSnapshot {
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
        hotkeys,
        game_seen_unix: game_seen,
        engine,
        league: league.map(str::to_string),
        rate_limited_until_unix: None,
    }
}

fn fixture(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures").join(name))
        .expect("fixture")
}

/// A synthetic result: `estimate` in `currency`, `listed` listings.
fn entry(
    fixture_name: &str,
    estimate: Option<f64>,
    currency: &str,
    listed: Option<u32>,
    age_s: i64,
) -> Entry {
    let item = crate::parser::parse_item(&fixture(fixture_name)).expect("fixture parses");
    let plan: QueryPlan =
        serde_json::from_str(r#"{"league":"Standard","listing_status":"online","filters":[]}"#)
            .expect("plan");
    let price = |amount| Price { amount, currency: currency.into() };
    let result = PriceResult {
        source: if listed.is_some() { PriceSource::Trade } else { PriceSource::Ninja },
        estimate: estimate.map(price),
        low: estimate.map(|e| price(e * 0.8)),
        high: estimate.map(|e| price(e * 1.3)),
        total_listed: listed,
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
    Entry {
        item: Box::new(item),
        plan: Box::new(plan),
        result: Box::new(result),
        checked_unix: now_unix() - age_s,
    }
}

fn drain(rx: &async_channel::Receiver<UiRequest>) -> Vec<UiRequest> {
    std::iter::from_fn(|| rx.try_recv().ok()).collect()
}

/// First run → setup preview → setup done → all good → settings → recent.
fn app_window_flow(app: &gtk::Application, home: &Path) {
    let paths = SetupPaths::new(home, &home.join(".config"));
    std::fs::create_dir_all(paths.hyprland_conf.parent().unwrap()).unwrap();
    std::fs::write(&paths.hyprland_conf, "# my Hyprland config\nmonitor = , preferred, auto, 1\n").unwrap();
    std::fs::create_dir_all(paths.config_file.parent().unwrap()).unwrap();
    std::fs::write(&paths.config_file, setup::default_config_toml()).unwrap();
    let cache_dir = home.join("cache");
    std::fs::create_dir_all(&cache_dir).unwrap();
    let leagues_file = cache_dir.join("trade_data_leagues.json");
    let env = AppEnv { config_path: paths.config_file.clone(), setup_paths: Some(paths.clone()), cache_dir };

    let (rq_tx, rq_rx) = async_channel::unbounded::<UiRequest>();
    let w = AppWindow::new(app, Config::default(), rq_tx, env);
    w.present(None);
    pump(600);
    shot("app_01_starting");

    // First run: no binds yet, price data still loading.
    w.set_status(snapshot(SetupState::Missing, EngineState::Loading, None, None));
    pump(500);
    assert!(w.banner.reveals_child(), "setup banner shown");
    shot("app_02_first_run");

    // Set up hotkeys: preview, then apply.
    w.run_action(Action::SetUpHotkeys);
    pump_until(10, || w.status.step.get() == SetupStep::Preview);
    assert!(w.status.changes.first_child().is_some(), "planned changes listed");
    assert!(!paths.snippet.exists(), "the preview writes nothing");
    pump(800);
    shot("app_03_setup_preview");
    w.status.confirm.emit_clicked();
    pump_until(10, || w.status.step.get() == SetupStep::Done);
    assert!(paths.snippet.exists(), "setup wrote the binds");
    pump(800);
    shot("app_04_setup_done");
    w.status.confirm.emit_clicked();
    pump(200);
    assert_eq!(w.snapshot.borrow().as_ref().map(|s| s.hotkeys.clone()), Some(SetupState::Current));

    // All good. The league list arrived with the price data.
    assert_eq!(w.settings.league_model.n_items(), 2, "only auto and Other… before the download");
    std::fs::copy(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data/trade_leagues.json"), &leagues_file)
        .unwrap();
    let seen = u64::try_from(now_unix() - 150).ok();
    // The core's hotkey state is from before the setup; the window checks the binds itself.
    w.set_status(snapshot(SetupState::Missing, EngineState::Ready, Some("Conquerors of Wraeclast"), seen));
    pump(500);
    assert!(!w.banner.reveals_child(), "no banner when everything works");
    assert!(w.settings.league_model.n_items() > 2, "leagues listed once the price data is ready");
    shot("app_05_all_good");

    // Settings: a bad hotkey blocks Save; a real change is saved and applied.
    w.stack.set_visible_child_name(SETTINGS);
    pump(400);
    shot("app_06_settings");
    w.settings.hotkey_details.set_text(&w.settings.hotkey_check.text());
    pump(200);
    assert!(!w.settings.save.is_sensitive(), "same key twice can't be saved");
    shot("app_07_settings_error");
    w.settings.hotkey_details.set_text("Ctrl+Alt+D");
    w.settings.tolerance.set_value(85.0);
    pump(100);
    assert!(w.settings.save.is_sensitive());
    drain(&rq_rx);
    w.settings.save.emit_clicked();
    pump(200);
    let saved = std::fs::read_to_string(&paths.config_file).unwrap();
    assert!(saved.contains("roll_tolerance = 0.85"), "{saved}");
    assert!(saved.starts_with("# poe2-pricer configuration."), "comments kept");
    let sent = drain(&rq_rx);
    assert!(matches!(sent.as_slice(), [UiRequest::ApplyConfig(c)] if c.roll_tolerance == 0.85), "{sent:?}");
    pump(200);
    shot("app_08_settings_saved");

    // Recent: recording sends nothing; Search again does.
    for e in [
        entry("own_stackable_currency.txt", Some(0.04), "exalted", None, 3_600),
        entry("unique_item.txt", Some(3.5), "divine", Some(31), 900),
        entry("armour_high_value_rare_item.txt", Some(120.0), "exalted", Some(7), 40),
    ] {
        w.record(e);
    }
    pump(100);
    assert!(drain(&rq_rx).is_empty(), "the history never searches by itself");
    w.stack.set_visible_child_name(RECENT);
    pump(500);
    shot("app_09_recent");
    w.recent.open(0);
    pump(600);
    shot("app_10_recent_card");
    w.recent.search_again.emit_clicked();
    pump(100);
    let sent = drain(&rq_rx);
    assert!(matches!(sent.as_slice(), [UiRequest::Search { origin: Origin::Window, .. }]), "{sent:?}");

    // Check clipboard: only item text goes to the core.
    w.recent.back();
    let clipboard = w.window.clipboard();
    clipboard.set_text("just some text");
    pump(100);
    w.recent.check_clipboard();
    pump(300);
    assert!(drain(&rq_rx).is_empty());
    assert!(w.recent.message.is_visible(), "explains what to copy");
    clipboard.set_text(&fixture("rare_item.txt"));
    pump(100);
    w.recent.check_clipboard();
    pump(300);
    let sent = drain(&rq_rx);
    assert!(matches!(sent.as_slice(), [UiRequest::CheckText { origin: Origin::Window, .. }]), "{sent:?}");

    w.window.set_visible(false);
    pump(200);
}

/// The invalid-config window: the toml error, Try again, Reset to defaults.
fn config_error_flow(app: &gtk::Application, dir: &Path) {
    let path = dir.join("config.toml");
    std::fs::write(&path, "# my settings\nleague = \"Standard\"\nroll_tolerance = 0,8\n").unwrap();
    let err = format!("{:#}", Config::load_from(&path).unwrap_err());
    let w: Rc<ConfigErrorWindow> = ConfigErrorWindow::new(app, &path, &err);
    w.window.present();
    pump(600);
    shot("app_11_config_error");
    w.retry.emit_clicked();
    pump(100);
    assert!(w.loaded.borrow().is_none(), "still invalid");
    w.reset();
    pump(300);
    shot("app_12_config_reset");
    assert!(dir.join("config.toml.bak").exists(), "the old file is kept");
    assert!(!w.error.is_visible());

    // A new mistake after the reset is shown with its position again.
    let reset = std::fs::read_to_string(&path).unwrap();
    std::fs::write(&path, format!("overlay_timeout_s = \"soon\"\n{reset}")).unwrap();
    w.retry.emit_clicked();
    pump(100);
    assert!(w.loaded.borrow().is_none());
    assert!(w.error.is_visible() && w.error.text().contains("line "), "{}", w.error.text());
    assert_eq!(w.retry.label().as_deref(), Some("Try again"));
    std::fs::write(&path, reset).unwrap();
    w.retry.emit_clicked();
    pump(100);
    assert!(w.loaded.borrow().is_some(), "loads after the reset");
}

#[test]
#[ignore = "needs a Wayland compositor"]
fn app_window_smoke() {
    assert!(
        std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_none(),
        "hotkey setup would reload this Hyprland; run in a nested or headless compositor, or \
         with `env -u HYPRLAND_INSTANCE_SIGNATURE`"
    );
    gtk::init().expect("display available");
    crate::ui::load_css();
    let app = gtk::Application::new(Some("dev.poe2-pricer.AppSmoke"), gtk::gio::ApplicationFlags::NON_UNIQUE);
    app.register(gtk::gio::Cancellable::NONE).expect("register");
    let dir = tempfile::tempdir().unwrap();
    app_window_flow(&app, dir.path());
    config_error_flow(&app, dir.path());
}
