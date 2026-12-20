//! `poe2-pricer setup` against a temporary HOME.

use poe2_pricer::config::Config;
use poe2_pricer::desktop::backend::DesktopKind;
use poe2_pricer::desktop::backend::detect::{Detection, SessionType};
use poe2_pricer::desktop::hypr::Flavor;
use poe2_pricer::desktop::setup::{self, Change, Options, Session, SetupPaths, SystemSettings};
use std::path::Path;

const HYPRLAND_CONF: &str = "# Omarchy\nsource = ~/.local/share/omarchy/default/hypr/autostart.conf\nmonitor = , preferred, auto, 1\n";

fn paths(home: &Path) -> SetupPaths {
    SetupPaths::new(home, &home.join(".config"))
}

fn plan(p: &SetupPaths, opts: Options, program: &str) -> anyhow::Result<Vec<Change>> {
    let session = Session {
        detection: Detection::of(DesktopKind::Hyprland, SessionType::Wayland),
        settings: &SystemSettings,
    };
    setup::plan(p, opts, &session, program)
}

fn run(p: &SetupPaths, uninstall: bool, dry_run: bool) -> String {
    run_with(p, Options { uninstall, dry_run, ..Options::default() })
}

fn run_with(p: &SetupPaths, opts: Options) -> String {
    let dry_run = opts.dry_run;
    let changes = plan(p, opts, "poe2-pricer").unwrap();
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
    assert!(out.contains("create ~/.config/hypr/poe2-pricer.conf"), "{out}");
    assert!(out.contains("back up ~/.config/hypr/hyprland.conf"), "{out}");
    assert!(out.contains("add the line source = ~/.config/hypr/poe2-pricer.conf"), "{out}");
    assert!(out.contains("create ~/.config/poe2-pricer/config.toml"), "{out}");

    let conf = read(&p.hyprland_conf);
    assert_eq!(conf, format!("{HYPRLAND_CONF}source = ~/.config/hypr/poe2-pricer.conf\n"));
    assert_eq!(read(&p.backup()), HYPRLAND_CONF);
    assert_eq!(Config::load_from(&p.config_file).unwrap(), Config::default());
    insta::assert_snapshot!("snippet_default", read(&p.snippet));

    // Second run: nothing changes, no duplicate source line, backup kept.
    let out = install(&p, false);
    assert!(out.contains("is up to date"), "{out}");
    assert!(out.contains("already sources poe2-pricer.conf"), "{out}");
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
    assert!(
        snip.contains("bind = SUPER, F1, exec, poe2-pricer trigger check --forward 'SUPER, F1'\n"),
        "{snip}"
    );
    assert!(
        snip.contains(
            "bind = SUPER SHIFT, F1, exec, poe2-pricer trigger details --forward 'SUPER SHIFT, F1'\n"
        ),
        "{snip}"
    );
    // Empty hyprland.conf: just the line, no leading blank line.
    assert_eq!(read(&p.hyprland_conf), "source = ~/.config/hypr/poe2-pricer.conf\n");
}

#[test]
fn missing_trailing_newline_and_existing_source_line() {
    let (_home, p) = with_hyprland_conf("monitor = , preferred, auto, 1");
    install(&p, false);
    assert_eq!(
        read(&p.hyprland_conf),
        "monitor = , preferred, auto, 1\nsource = ~/.config/hypr/poe2-pricer.conf\n"
    );

    let (home, p) = with_hyprland_conf("");
    let abs = format!("source = {}/.config/hypr/poe2-pricer.conf\n", home.path().display());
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
    assert!(out.contains("[dry-run] would create ~/.config/hypr/poe2-pricer.conf"), "{out}");
    assert!(
        out.contains("    | bind = CTRL, D, exec, poe2-pricer trigger check --forward 'CTRL, D'"),
        "{out}"
    );
    assert!(out.contains("[dry-run] would back up ~/.config/hypr/hyprland.conf"), "{out}");
    assert!(out.contains("[dry-run] would update ~/.config/hypr/hyprland.conf"), "{out}");
    assert!(out.contains("[dry-run] would create ~/.config/poe2-pricer/config.toml"), "{out}");
    assert_eq!(read(&p.hyprland_conf), HYPRLAND_CONF);
    assert!(!p.snippet.exists());
    assert!(!p.config_file.exists());
    assert!(!p.backup().exists());
    assert_eq!(count_files(home.path()), 1);

    install(&p, false);
    let before = read(&p.hyprland_conf);
    let out = uninstall(&p, true);
    assert!(out.contains("[dry-run] would remove ~/.config/hypr/poe2-pricer.conf"), "{out}");
    assert_eq!(read(&p.hyprland_conf), before);
    assert!(p.snippet.exists());
}

#[test]
fn uninstall_reverses_install_but_keeps_config() {
    let (_home, p) = with_hyprland_conf(HYPRLAND_CONF);
    install(&p, false);
    let out = uninstall(&p, false);
    assert!(out.contains("remove the line source = ~/.config/hypr/poe2-pricer.conf"), "{out}");
    assert!(out.contains("remove ~/.config/hypr/poe2-pricer.conf"), "{out}");
    assert_eq!(read(&p.hyprland_conf), HYPRLAND_CONF);
    assert!(!p.snippet.exists());
    assert!(p.config_file.exists());
    // Uninstall again: nothing left to do.
    let out = uninstall(&p, false);
    assert!(out.contains("has no poe2-pricer source line"), "{out}");
    assert!(out.contains("already removed"), "{out}");
}

#[test]
fn uninstall_keeps_commented_and_foreign_lines() {
    let text = "# source = ~/.config/hypr/poe2-pricer.conf\nsource = ~/.config/hypr/other.conf\nsource = ~/.config/hypr/poe2-pricer.conf\r\nbind = SUPER, Q, killactive\n";
    let (_home, p) = with_hyprland_conf(text);
    uninstall(&p, false);
    assert_eq!(
        read(&p.hyprland_conf),
        "# source = ~/.config/hypr/poe2-pricer.conf\nsource = ~/.config/hypr/other.conf\nbind = SUPER, Q, killactive\n"
    );
    // The original was backed up before the first modification.
    assert_eq!(read(&p.backup()), text);
}

#[test]
fn missing_hyprland_config_is_not_created() {
    // No config file at all and Hyprland version unknown: Lua (Hyprland 0.57+).
    let home = tempfile::tempdir().unwrap();
    let p = paths(home.path());
    let out = install(&p, false);
    assert!(out.contains("hyprland.lua not found"), "{out}");
    assert!(out.contains("    pcall(require, \"poe2-pricer\")"), "{out}");
    assert!(!p.hyprland_lua.exists());
    assert!(!p.hyprland_conf.exists());
    assert!(p.snippet_lua.exists());
    assert!(p.config_file.exists());

    // A running hyprlang Hyprland (0.56 and older) gets the hyprlang snippet.
    let home = tempfile::tempdir().unwrap();
    let p = paths(home.path());
    let out = run_with(&p, Options { flavor: Some(Flavor::Hyprlang), ..Options::default() });
    assert!(out.contains("hyprland.conf not found"), "{out}");
    assert!(out.contains("source = ~/.config/hypr/poe2-pricer.conf"), "{out}");
    assert!(!p.hyprland_conf.exists());
    assert!(p.snippet.exists());
}

const HYPRLAND_LUA: &str =
    "-- Omarchy\nrequire(\"default\")\nhl.monitor({ output = \"\", mode = \"preferred\" })\n";

fn with_hyprland_lua(contents: &str) -> (tempfile::TempDir, SetupPaths) {
    let home = tempfile::tempdir().unwrap();
    let p = paths(home.path());
    std::fs::create_dir_all(p.hyprland_lua.parent().unwrap()).unwrap();
    std::fs::write(&p.hyprland_lua, contents).unwrap();
    (home, p)
}

#[test]
fn lua_install_and_uninstall() {
    let (_home, p) = with_hyprland_lua(HYPRLAND_LUA);
    let out = install(&p, false);
    assert!(out.contains("create ~/.config/hypr/poe2-pricer.lua"), "{out}");
    assert!(
        out.contains("back up ~/.config/hypr/hyprland.lua to ~/.config/hypr/hyprland.lua.poe2-pricer.bak"),
        "{out}"
    );
    assert!(out.contains("add the line pcall(require, \"poe2-pricer\")"), "{out}");
    assert_eq!(read(&p.hyprland_lua), format!("{HYPRLAND_LUA}{}\n", setup::REQUIRE_LINE));
    assert!(!p.snippet.exists());
    assert!(!p.hyprland_conf.exists());
    insta::assert_snapshot!("snippet_lua_default", read(&p.snippet_lua));
    let snip = read(&p.snippet_lua);
    // The hotkeys are live only while the game has focus; where they can't be switched off,
    // --forward still hands the key to the focused window.
    assert!(snip.contains("b:set_enabled(on)") && snip.contains("if binds[1] and binds[1].set_enabled then"));
    assert!(snip.contains(
        "hl.bind(\"CTRL + D\", hl.dsp.exec_cmd(\"poe2-pricer trigger check --forward 'CTRL, D'\"), \
         { description = \"Price check the item under the cursor (poe2-pricer)\" })"
    ));
    // The rules can't stop the rest of the snippet from loading.
    assert!(snip.contains("pcall(hl.window_rule, {") && snip.contains("pcall(hl.layer_rule, {"));
    assert!(read(&p.hyprland_lua).contains("pcall(require, \"poe2-pricer\")"));

    let out = install(&p, false);
    assert!(out.contains("poe2-pricer.lua is up to date"), "{out}");
    assert!(out.contains("already requires poe2-pricer.lua"), "{out}");
    assert_eq!(read(&p.hyprland_lua), format!("{HYPRLAND_LUA}{}\n", setup::REQUIRE_LINE));

    let out = uninstall(&p, false);
    assert!(out.contains("remove the line pcall(require, \"poe2-pricer\")"), "{out}");
    assert!(out.contains("remove ~/.config/hypr/poe2-pricer.lua"), "{out}");
    assert_eq!(read(&p.hyprland_lua), HYPRLAND_LUA);
    assert!(!p.snippet_lua.exists());
    let out = uninstall(&p, false);
    assert!(out.contains("has no poe2-pricer require line"), "{out}");
    assert!(out.contains("already removed"), "{out}");
}

#[test]
fn plain_require_line_is_upgraded() {
    // Written by older versions: Hyprland reports an error once the snippet is removed.
    let old =
        format!("{HYPRLAND_LUA}require(\"poe2-pricer\")\r\nhl.bind(\"SUPER + Q\", hl.dsp.window.close())\n");
    let (_home, p) = with_hyprland_lua(&old);
    let out = install(&p, false);
    assert!(out.contains("replace the require line with pcall(require, \"poe2-pricer\")"), "{out}");
    assert_eq!(
        read(&p.hyprland_lua),
        format!(
            "{HYPRLAND_LUA}pcall(require, \"poe2-pricer\")\r\nhl.bind(\"SUPER + Q\", hl.dsp.window.close())\n"
        )
    );
    assert_eq!(read(&setup::backup_of(&p.hyprland_lua)), old);
    let out = install(&p, false);
    assert!(out.contains("already requires poe2-pricer.lua"), "{out}");
}

#[test]
fn leftover_hyprland_conf_is_not_touched_on_lua() {
    // Hyprland 0.57 ignores hyprland.conf; appending to it would do nothing.
    let home = tempfile::tempdir().unwrap();
    let p = paths(home.path());
    std::fs::create_dir_all(p.hyprland_conf.parent().unwrap()).unwrap();
    std::fs::write(&p.hyprland_conf, HYPRLAND_CONF).unwrap();
    std::fs::write(&p.hyprland_lua, HYPRLAND_LUA).unwrap();
    install(&p, false);
    assert_eq!(read(&p.hyprland_conf), HYPRLAND_CONF);
    assert!(!p.snippet.exists());
    assert!(read(&p.hyprland_lua).ends_with("pcall(require, \"poe2-pricer\")\n"));

    // Only hyprland.conf on disk, but the running Hyprland is 0.57+.
    let (_home, p) = with_hyprland_conf(HYPRLAND_CONF);
    let out = run_with(&p, Options { flavor: Some(Flavor::Lua), ..Options::default() });
    assert!(
        out.contains("read ~/.config/hypr/hyprland.lua instead of ~/.config/hypr/hyprland.conf"),
        "{out}"
    );
    assert!(out.contains("hyprland.lua not found"), "{out}");
    assert_eq!(read(&p.hyprland_conf), HYPRLAND_CONF);
    assert!(p.snippet_lua.exists());
}

#[test]
fn uninstall_cleans_up_both_flavors() {
    // Installed on hyprlang, then migrated to Lua and installed again.
    let (_home, p) = with_hyprland_conf(HYPRLAND_CONF);
    install(&p, false);
    std::fs::write(&p.hyprland_lua, HYPRLAND_LUA).unwrap();
    install(&p, false);
    assert!(p.snippet.exists() && p.snippet_lua.exists());
    uninstall(&p, false);
    assert_eq!(read(&p.hyprland_conf), HYPRLAND_CONF);
    assert_eq!(read(&p.hyprland_lua), HYPRLAND_LUA);
    assert!(!p.snippet.exists() && !p.snippet_lua.exists());
}

#[test]
fn autostart_is_opt_in() {
    let (_home, p) = with_hyprland_conf("");
    let out = install(&p, false);
    assert!(out.contains("Hyprland binds and submap\n"), "{out}");
    let snip = read(&p.snippet);
    assert!(!snip.contains("exec-once"), "{snip}");
    assert!(snip.contains("trigger check"), "{snip}");
    let out = run_with(&p, Options { autostart: true, ..Options::default() });
    assert!(out.contains("binds, submap and autostart"), "{out}");
    assert!(read(&p.snippet).contains("exec-once = poe2-pricer daemon\n"));
    // Running setup again without the flag takes the autostart out again.
    install(&p, false);
    assert!(!read(&p.snippet).contains("exec-once"));

    let (_home, p) = with_hyprland_lua("");
    install(&p, false);
    let snip = read(&p.snippet_lua);
    assert!(!snip.contains("hyprland.start"), "{snip}");
    assert!(snip.contains("hl.define_submap"), "{snip}");
    run_with(&p, Options { autostart: true, ..Options::default() });
    let snip = read(&p.snippet_lua);
    let autostart = snip.find("hl.on(\"hyprland.start\"").expect("autostart");
    // Before the rules, the only calls that may fail on an older Hyprland.
    assert!(autostart < snip.find("hl.window_rule").unwrap(), "{snip}");
}

#[test]
fn launcher_entry_and_icon_are_installed_and_removed() {
    let (_home, p) = with_hyprland_conf("");
    let out = install(&p, false);
    assert!(
        out.contains("create ~/.local/share/applications/poe2-pricer.desktop: app launcher entry"),
        "{out}"
    );
    assert!(
        out.contains("create ~/.local/share/icons/hicolor/scalable/apps/poe2-pricer.svg: app icon"),
        "{out}"
    );
    let entry = read(&p.desktop_file);
    assert_eq!(entry, setup::desktop_entry("poe2-pricer", true));
    assert!(entry.contains("\nExec=poe2-pricer app\n"), "{entry}");
    assert_eq!(read(&p.icon_file), setup::ICON_SVG);
    let out = install(&p, false);
    assert!(out.contains("poe2-pricer.desktop is up to date"), "{out}");

    let out = uninstall(&p, false);
    assert!(out.contains("remove ~/.local/share/applications/poe2-pricer.desktop"), "{out}");
    assert!(!p.desktop_file.exists() && !p.icon_file.exists());

    // A file the user wrote is neither replaced nor removed.
    std::fs::create_dir_all(p.desktop_file.parent().unwrap()).unwrap();
    std::fs::write(&p.desktop_file, "[Desktop Entry]\nName=mine\n").unwrap();
    let out = install(&p, false);
    assert!(out.contains("kept your own ~/.local/share/applications/poe2-pricer.desktop"), "{out}");
    uninstall(&p, false);
    assert_eq!(read(&p.desktop_file), "[Desktop Entry]\nName=mine\n");
}

#[test]
fn packaged_launcher_entry_replaces_the_user_copy() {
    let (home, mut p) = with_hyprland_conf("");
    install(&p, false);
    assert!(p.desktop_file.exists());
    let sys = home.path().join("usr/share");
    std::fs::create_dir_all(sys.join("applications")).unwrap();
    std::fs::write(sys.join("applications/poe2-pricer.desktop"), setup::desktop_entry("poe2-pricer", false))
        .unwrap();
    p.system_data_dirs = vec![home.path().join("nowhere"), sys.clone()];
    let out = install(&p, false);
    assert!(out.contains("remove ~/.local/share/applications/poe2-pricer.desktop"), "{out}");
    assert!(out.contains("(from the package)"), "{out}");
    assert!(!p.desktop_file.exists());
    // The icon is still the user copy: the package's icon is not there in this test.
    assert!(p.icon_file.exists());
}

#[test]
fn launcher_entry_quotes_odd_paths() {
    let (_home, p) = with_hyprland_conf("");
    setup::apply(
        &plan(&p, Options::default(), "/opt/my apps/poe2-pricer").unwrap(),
        &p,
        false,
        &mut Vec::new(),
    )
    .unwrap();
    assert!(read(&p.desktop_file).contains("\nExec=\"/opt/my apps/poe2-pricer\" app\n"));
}

#[test]
fn details_hotkey_works_inside_the_submap() {
    let (_home, p) = with_hyprland_conf("");
    install(&p, false);
    let snip = read(&p.snippet);
    let submap = snip.split("submap = poe2-pricer\n").nth(1).unwrap().split("submap = reset").next().unwrap();
    assert!(
        submap.contains("bind = CTRL ALT, D, exec, poe2-pricer trigger details --forward 'CTRL ALT, D'\n"),
        "{submap}"
    );

    let (_home, p) = with_hyprland_lua("");
    install(&p, false);
    let snip = read(&p.snippet_lua);
    let submap = snip.split("hl.define_submap(").nth(1).unwrap().split("end)").next().unwrap();
    assert!(
        submap.contains(r#"hl.bind("CTRL + ALT + D", hl.dsp.exec_cmd("poe2-pricer trigger details --forward 'CTRL ALT, D'"))"#),
        "{submap}"
    );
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
    assert!(read(&real).ends_with("source = ~/.config/hypr/poe2-pricer.conf\n"));
    assert_eq!(read(&p.backup()), HYPRLAND_CONF);
}

#[test]
fn invalid_config_is_an_error() {
    let (_home, p) = with_hyprland_conf(HYPRLAND_CONF);
    std::fs::create_dir_all(p.config_file.parent().unwrap()).unwrap();
    std::fs::write(&p.config_file, "hotkey_check = \"CTRL D\"\n").unwrap();
    let err = plan(&p, Options::default(), "poe2-pricer").unwrap_err().to_string();
    assert!(err.contains("hotkey_check"), "{err}");
    std::fs::write(&p.config_file, "league = [").unwrap();
    assert!(plan(&p, Options::default(), "poe2-pricer").is_err());
}

#[test]
fn exec_lines_use_the_given_command() {
    let (_home, p) = with_hyprland_conf("");
    let changes =
        plan(&p, Options { autostart: true, ..Options::default() }, "/opt/my apps/poe2-pricer").unwrap();
    let snip = changes
        .iter()
        .find_map(|c| match c {
            Change::Write { path, contents, .. } if *path == p.snippet => Some(contents.clone()),
            _ => None,
        })
        .unwrap();
    assert!(snip.contains("exec-once = '/opt/my apps/poe2-pricer' daemon\n"), "{snip}");
    // 2 global binds, 4 keys + 2 clicks in the card submap, 2 keys + 2 clicks in details.
    assert_eq!(snip.matches("'/opt/my apps/poe2-pricer' trigger").count(), 12);
}
