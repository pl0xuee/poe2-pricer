//! `poe2-pricer doctor` reports built from fixed facts.

use poe2_pricer::config::Config;
use poe2_pricer::desktop::backend::detect::{Detection, SessionType};
use poe2_pricer::desktop::backend::{DesktopKind, WindowInfo, WindowRef};
use poe2_pricer::desktop::doctor::{self, Daemon, Facts};
use poe2_pricer::desktop::setup::{self, SetupPaths, SetupState};
use poe2_pricer::trade::League;
use std::path::{Path, PathBuf};

fn league(id: &str) -> League {
    League { id: id.into(), realm: Some("poe2".into()), text: None }
}

fn window(class: &str, title: &str, xwayland: bool) -> WindowInfo {
    WindowInfo { id: WindowRef::None, class: class.into(), title: title.into(), xwayland }
}

fn report(facts: &Facts) -> String {
    let mut out = Vec::new();
    doctor::render(&doctor::checks(facts), &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

fn facts(detection: Detection) -> Facts {
    Facts {
        config_path: PathBuf::from("~/.config/poe2-pricer/config.toml"),
        config_text: Some(String::new()),
        detection,
        binds: Some(SetupState::Current),
        daemon: Daemon::Running("running".into()),
        windows: None,
        leagues: Ok(vec![league("Standard"), league("Foo")]),
        ninja: Some(true),
    }
}

#[test]
fn doctor_hyprland() {
    let f = Facts {
        windows: Some(vec![
            window("kitty", "~", false),
            window("steam_app_2694490", "Path of Exile 2", true),
        ]),
        ..facts(Detection::of(DesktopKind::Hyprland, SessionType::Wayland))
    };
    insta::assert_snapshot!("doctor_hyprland", report(&f));
}

#[test]
fn doctor_kde_hotkeys() {
    let detection = Detection { x11: true, ..Detection::of(DesktopKind::Kde, SessionType::Wayland) };
    let f = Facts { daemon: Daemon::NotRunning, binds: None, ..facts(detection) };
    insta::assert_snapshot!("doctor_kde_hotkeys", report(&f));
}

#[test]
fn doctor_sway_native_wayland_game() {
    let detection = Detection {
        x11: true,
        data_control: Some(true),
        ..Detection::of(DesktopKind::Sway, SessionType::Wayland)
    };
    let f = Facts {
        binds: Some(SetupState::Missing),
        windows: Some(vec![window("steam_app_2694490", "Path of Exile 2", false)]),
        ..facts(detection)
    };
    insta::assert_snapshot!("doctor_sway_native_wayland_game", report(&f));
}

#[test]
fn doctor_gnome_without_x11() {
    let mut f = facts(Detection::of(DesktopKind::Gnome, SessionType::Wayland));
    f.config_text = Some("trigger_mode = \"hotkey\"\n".into());
    f.binds = Some(SetupState::Unsupported("there is no X display".into()));
    f.leagues = Err("timed out".into());
    f.ninja = None;
    let out = report(&f);
    insta::assert_snapshot!("doctor_gnome_without_x11", out);
    assert!(doctor::checks(&f).iter().any(|c| c.status == doctor::Status::Fail));
}

#[test]
fn doctor_sway_lists_candidate_windows() {
    let detection = Detection { x11: true, ..Detection::of(DesktopKind::Sway, SessionType::Wayland) };
    let f = Facts {
        windows: Some(vec![
            window("firefox", "Path of Exile 2 trade", false),
            window("steam_app_1", "PoE2", true),
        ]),
        ..facts(detection)
    };
    insta::assert_snapshot!("doctor_sway_candidate_windows", report(&f));
}

#[test]
fn doctor_unknown_desktop() {
    let paths = SetupPaths::new(Path::new("/home/u"), Path::new("/home/u/.config"));
    let f = Facts {
        config_text: None,
        binds: setup::binds_state(&paths, &Config::default(), DesktopKind::Unknown),
        ..facts(Detection::of(DesktopKind::Unknown, SessionType::Unknown))
    };
    insta::assert_snapshot!("doctor_unknown_desktop", report(&f));
}
