//! `poe-pc setup` against a temporary HOME.

use poe_pc::config::Config;
use poe_pc::desktop::setup::{self, Change, Options, SetupPaths};
use std::path::Path;

const HYPRLAND_CONF: &str = "# Omarchy\nsource = ~/.local/share/omarchy/default/hypr/autostart.conf\nmonitor = , preferred, auto, 1\n";

fn paths(home: &Path) -> SetupPaths {
    SetupPaths::new(home, &home.join(".config"))
}

fn run(p: &SetupPaths, uninstall: bool, dry_run: bool) -> String {
    let opts = Options { uninstall, dry_run };
    let changes = setup::plan(p, opts, "poe-pc").unwrap();
    let mut out = Vec::new();
    setup::apply(&changes, p, dry_run, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

fn install(p: &SetupPaths, dry_run: bool) -> String {
    run(p, false, dry_run)
}

fn uninstall(p: &SetupPaths, dry_run: bool) -> String {
    run(p, true, dry_run)
}

fn with_hyprland_conf(contents: &str) -> (tempfile::TempDir, SetupPaths) {
    let home = tempfile::tempdir().unwrap();
    let p = paths(home.path());
    std::fs::create_dir_all(p.hyprland_conf.parent().unwrap()).unwrap();
    std::fs::write(&p.hyprland_conf, contents).unwrap();
    (home, p)
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

#[test]
fn install_writes_everything_once() {
    let (_home, p) = with_hyprland_conf(HYPRLAND_CONF);
    let out = install(&p, false);
    assert!(out.contains("create ~/.config/hypr/poe-pc.conf"), "{out}");
    assert!(out.contains("back up ~/.config/hypr/hyprland.conf"), "{out}");
    assert!(out.contains("append `source = ~/.config/hypr/poe-pc.conf`"), "{out}");
    assert!(out.contains("create ~/.config/poe-pc/config.toml"), "{out}");

    let conf = read(&p.hyprland_conf);
    assert_eq!(conf, format!("{HYPRLAND_CONF}source = ~/.config/hypr/poe-pc.conf\n"));
    assert_eq!(read(&p.backup()), HYPRLAND_CONF);
    assert_eq!(Config::load_from(&p.config_file).unwrap(), Config::default());
    insta::assert_snapshot!("snippet_default", read(&p.snippet));

    // Second run: nothing changes, no duplicate source line, backup kept.
    let out = install(&p, false);
    assert!(out.contains("is up to date"), "{out}");
    assert!(out.contains("already sources poe-pc.conf"), "{out}");
    assert!(out.contains("kept existing"), "{out}");
    assert!(!out.contains("back up"), "{out}");
    assert_eq!(read(&p.hyprland_conf), conf);
}

#[test]
fn hotkeys_come_from_existing_config_which_is_kept() {
    let (_home, p) = with_hyprland_conf("");
    std::fs::create_dir_all(p.config_file.parent().unwrap()).unwrap();
    let user_cfg = "hotkey_check = \"SUPER, F1\"\nhotkey_details = \"SUPER SHIFT,F1\"\n";
    std::fs::write(&p.config_file, user_cfg).unwrap();
    install(&p, false);
    assert_eq!(read(&p.config_file), user_cfg);
    let snip = read(&p.snippet);
    assert!(snip.contains("bind = SUPER, F1, exec, poe-pc trigger check\n"), "{snip}");
    assert!(snip.contains("bind = SUPER SHIFT, F1, exec, poe-pc trigger details\n"), "{snip}");
    // Empty hyprland.conf: just the line, no leading blank line.
    assert_eq!(read(&p.hyprland_conf), "source = ~/.config/hypr/poe-pc.conf\n");
}

#[test]
fn missing_trailing_newline_and_existing_source_line() {
    let (_home, p) = with_hyprland_conf("monitor = , preferred, auto, 1");
    install(&p, false);
    assert_eq!(
        read(&p.hyprland_conf),
        "monitor = , preferred, auto, 1\nsource = ~/.config/hypr/poe-pc.conf\n"
    );

    let (home, p) = with_hyprland_conf("");
    let abs = format!("source = {}/.config/hypr/poe-pc.conf\n", home.path().display());
    std::fs::write(&p.hyprland_conf, &abs).unwrap();
    install(&p, false);
    assert_eq!(read(&p.hyprland_conf), abs);
    assert!(!p.backup().exists());
}

fn count_files(dir: &Path) -> usize {
    let mut n = 0;
    for e in std::fs::read_dir(dir).unwrap() {
        let e = e.unwrap();
        if e.file_type().unwrap().is_dir() {
            n += count_files(&e.path());
        } else {
            n += 1;
        }
    }
    n
}

#[test]
fn dry_run_writes_nothing() {
    let (home, p) = with_hyprland_conf(HYPRLAND_CONF);
    let out = install(&p, true);
    assert!(out.contains("[dry-run] would create ~/.config/hypr/poe-pc.conf"), "{out}");
    assert!(out.contains("    | bind = CTRL, D, exec, poe-pc trigger check"), "{out}");
    assert!(out.contains("[dry-run] would back up ~/.config/hypr/hyprland.conf"), "{out}");
    assert!(out.contains("[dry-run] would update ~/.config/hypr/hyprland.conf"), "{out}");
    assert!(out.contains("[dry-run] would create ~/.config/poe-pc/config.toml"), "{out}");
    assert_eq!(read(&p.hyprland_conf), HYPRLAND_CONF);
    assert!(!p.snippet.exists());
    assert!(!p.config_file.exists());
    assert!(!p.backup().exists());
    assert_eq!(count_files(home.path()), 1);

    install(&p, false);
    let before = read(&p.hyprland_conf);
    let out = uninstall(&p, true);
    assert!(out.contains("[dry-run] would remove ~/.config/hypr/poe-pc.conf"), "{out}");
    assert_eq!(read(&p.hyprland_conf), before);
    assert!(p.snippet.exists());
}

#[test]
fn uninstall_reverses_install_but_keeps_config() {
    let (_home, p) = with_hyprland_conf(HYPRLAND_CONF);
    install(&p, false);
    let out = uninstall(&p, false);
    assert!(out.contains("remove `source = ~/.config/hypr/poe-pc.conf`"), "{out}");
    assert!(out.contains("remove ~/.config/hypr/poe-pc.conf"), "{out}");
    assert_eq!(read(&p.hyprland_conf), HYPRLAND_CONF);
    assert!(!p.snippet.exists());
    assert!(p.config_file.exists());
    // Uninstall again: nothing left to do.
    let out = uninstall(&p, false);
    assert!(out.contains("has no poe-pc source line"), "{out}");
    assert!(out.contains("already removed"), "{out}");
}

#[test]
fn uninstall_keeps_commented_and_foreign_lines() {
    let text = "# source = ~/.config/hypr/poe-pc.conf\nsource = ~/.config/hypr/other.conf\nsource = ~/.config/hypr/poe-pc.conf\r\nbind = SUPER, Q, killactive\n";
    let (_home, p) = with_hyprland_conf(text);
    uninstall(&p, false);
    assert_eq!(
        read(&p.hyprland_conf),
        "# source = ~/.config/hypr/poe-pc.conf\nsource = ~/.config/hypr/other.conf\nbind = SUPER, Q, killactive\n"
    );
    // The original was backed up before the first modification.
    assert_eq!(read(&p.backup()), text);
}

#[test]
fn missing_hyprland_conf_is_not_created() {
    let home = tempfile::tempdir().unwrap();
    let p = paths(home.path());
    let out = install(&p, false);
    assert!(out.contains("hyprland.conf not found"), "{out}");
    assert!(out.contains("source = ~/.config/hypr/poe-pc.conf"), "{out}");
    assert!(!p.hyprland_conf.exists());
    assert!(p.snippet.exists());
    assert!(p.config_file.exists());
}

#[test]
fn symlinked_hyprland_conf_stays_a_symlink() {
    let home = tempfile::tempdir().unwrap();
    let p = paths(home.path());
    let dotfiles = home.path().join("dotfiles");
    std::fs::create_dir_all(&dotfiles).unwrap();
    std::fs::create_dir_all(p.hyprland_conf.parent().unwrap()).unwrap();
    let real = dotfiles.join("hyprland.conf");
    std::fs::write(&real, HYPRLAND_CONF).unwrap();
    std::os::unix::fs::symlink(&real, &p.hyprland_conf).unwrap();
    install(&p, false);
    assert!(std::fs::symlink_metadata(&p.hyprland_conf).unwrap().file_type().is_symlink());
    assert!(read(&real).ends_with("source = ~/.config/hypr/poe-pc.conf\n"));
    assert_eq!(read(&p.backup()), HYPRLAND_CONF);
}

#[test]
fn invalid_config_is_an_error() {
    let (_home, p) = with_hyprland_conf(HYPRLAND_CONF);
    std::fs::create_dir_all(p.config_file.parent().unwrap()).unwrap();
    std::fs::write(&p.config_file, "hotkey_check = \"CTRL D\"\n").unwrap();
    let err = setup::plan(&p, Options::default(), "poe-pc").unwrap_err().to_string();
    assert!(err.contains("hotkey_check"), "{err}");
    std::fs::write(&p.config_file, "league = [").unwrap();
    assert!(setup::plan(&p, Options::default(), "poe-pc").is_err());
}

#[test]
fn exec_lines_use_the_given_command() {
    let (_home, p) = with_hyprland_conf("");
    let changes = setup::plan(&p, Options::default(), "'/opt/my apps/poe-pc'").unwrap();
    let snip = changes
        .iter()
        .find_map(|c| match c {
            Change::Write { path, contents, .. } if *path == p.snippet => Some(contents.clone()),
            _ => None,
        })
        .unwrap();
    assert!(snip.contains("exec-once = '/opt/my apps/poe-pc' daemon\n"), "{snip}");
    assert_eq!(snip.matches("'/opt/my apps/poe-pc' trigger").count(), 5);
}
