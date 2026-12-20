//! `poe2-pricer setup` on sway, GNOME, XFCE, KDE and Hyprland against a temporary HOME, with
//! the desktop settings answered from a table.

use poe2_pricer::desktop::backend::DesktopKind;
use poe2_pricer::desktop::backend::detect::{Detection, SessionType};
use poe2_pricer::desktop::setup::{self, Change, Options, Session, Settings, SetupPaths, SetupState};
use std::path::Path;

const SWAY_CONFIG: &str = "# sway\nset $mod Mod4\nbindsym $mod+Return exec foot\n";
const ALT_HOTKEYS: &str = "hotkey_check = \"Ctrl+Alt+D\"\nhotkey_details = \"Ctrl+Alt+Shift+D\"\n";
const GNOME_LIST: &str = "gsettings get org.gnome.settings-daemon.plugins.media-keys custom-keybindings";
const GNOME_ENTRY: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding:\
                           /org/gnome/settings-daemon/plugins/media-keys/custom-keybindings";
const XFCE_LIST: &str = "xfconf-query -c xfce4-keyboard-shortcuts -l -v";

/// Settings answered from (command line, output) pairs; anything else fails.
#[derive(Default)]
struct Table(Vec<(String, String)>);

impl Table {
    fn with(mut self, command: &str, output: &str) -> Table {
        self.0.push((command.to_string(), output.to_string()));
        self
    }
}

impl Settings for Table {
    fn read(&self, argv: &[&str]) -> Option<String> {
        let command = argv.join(" ");
        self.0.iter().find(|(c, _)| *c == command).map(|(_, out)| out.clone())
    }
}

fn session(desktop: DesktopKind, x11: bool, settings: &dyn Settings) -> Session<'_> {
    let kind = if desktop == DesktopKind::Xfce { SessionType::X11 } else { SessionType::Wayland };
    Session { detection: Detection { x11, ..Detection::of(desktop, kind) }, settings }
}

fn home() -> (tempfile::TempDir, SetupPaths) {
    let home = tempfile::tempdir().unwrap();
    let p = SetupPaths::new(home.path(), &home.path().join(".config"));
    (home, p)
}

fn write(path: &Path, contents: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

fn read(path: &Path) -> String {
    std::fs::read_to_string(path).unwrap()
}

fn run(p: &SetupPaths, opts: Options, session: &Session, program: &str) -> String {
    let changes = setup::plan(p, opts, session, program).unwrap();
    let mut out = Vec::new();
    setup::apply(&changes, p, opts.dry_run, &mut out).unwrap();
    String::from_utf8(out).unwrap()
}

/// `out` without the contents of the launcher entry and icon (tested in desktop_setup.rs).
fn brief(out: &str) -> String {
    let mut skip = false;
    let mut kept = Vec::new();
    for line in out.lines() {
        if !line.starts_with("    | ") {
            skip = line.ends_with(": app launcher entry") || line.ends_with(": app icon");
        }
        if !(skip && line.starts_with("    | ")) {
            kept.push(line);
        }
    }
    kept.join("\n") + "\n"
}

fn dry_run() -> Options {
    Options { dry_run: true, ..Options::default() }
}

fn runs(changes: &[Change]) -> Vec<String> {
    changes
        .iter()
        .filter_map(|c| match c {
            Change::Run { argv, .. } => Some(setup::display_command(argv)),
            _ => None,
        })
        .collect()
}

#[test]
fn sway_dry_run() {
    let (_home, p) = home();
    write(&p.sway_config, SWAY_CONFIG);
    write(&p.config_file, "");
    let none = Table::default();
    insta::assert_snapshot!(
        "sway_dry_run",
        &brief(&run(&p, dry_run(), &session(DesktopKind::Sway, true, &none), "poe2-pricer"))
    );
    assert_eq!(read(&p.sway_config), SWAY_CONFIG);
    assert!(!p.sway_snippet.exists());
}

#[test]
fn sway_install_is_idempotent_and_backs_up_once() {
    let (_home, p) = home();
    write(&p.sway_config, SWAY_CONFIG);
    let none = Table::default();
    let s = session(DesktopKind::Sway, true, &none);
    let out = run(&p, Options::default(), &s, "poe2-pricer");
    assert!(out.contains("create ~/.config/sway/poe2-pricer"), "{out}");
    assert!(out.contains("back up ~/.config/sway/config"), "{out}");
    assert!(out.contains("add the line include ~/.config/sway/poe2-pricer"), "{out}");
    let conf = read(&p.sway_config);
    assert_eq!(conf, format!("{SWAY_CONFIG}include ~/.config/sway/poe2-pricer\n"));
    assert_eq!(read(&setup::backup_of(&p.sway_config)), SWAY_CONFIG);
    let snip = read(&p.sway_snippet);
    assert!(snip.contains("mode \"poe2-pricer\" {\n"), "{snip}");
    assert!(!snip.contains("\nbindsym Ctrl+d"), "no desktop-wide binds without --desktop-binds:\n{snip}");

    // Second run: nothing changes, no second include line, the backup stays the original.
    write(&p.sway_config, &format!("{conf}bindsym $mod+d exec fuzzel\n"));
    let out = run(&p, Options::default(), &s, "poe2-pricer");
    assert!(out.contains("~/.config/sway/poe2-pricer is up to date"), "{out}");
    assert!(out.contains("already includes"), "{out}");
    assert!(!out.contains("back up"), "{out}");
    assert_eq!(read(&p.sway_config).matches("include ~/.config/sway/poe2-pricer").count(), 1);
    assert_eq!(read(&setup::backup_of(&p.sway_config)), SWAY_CONFIG);
}

#[test]
fn sway_uninstall_removes_only_our_line() {
    let (_home, p) = home();
    write(&p.sway_config, "# sway\ninclude /etc/sway/config.d/*\n");
    let none = Table::default();
    let s = session(DesktopKind::Sway, true, &none);
    run(&p, Options::default(), &s, "poe2-pricer");
    let out = run(&p, Options { uninstall: true, ..Options::default() }, &s, "poe2-pricer");
    assert!(out.contains("remove the line include ~/.config/sway/poe2-pricer"), "{out}");
    assert!(out.contains("remove ~/.config/sway/poe2-pricer"), "{out}");
    assert_eq!(read(&p.sway_config), "# sway\ninclude /etc/sway/config.d/*\n");
    assert!(!p.sway_snippet.exists());
    assert!(p.config_file.exists());

    let out = run(&p, Options { uninstall: true, ..Options::default() }, &s, "poe2-pricer");
    assert!(!out.contains("remove the line include"), "{out}");
}

#[test]
fn sway_snippet_written_by_hand_is_backed_up_and_kept_on_uninstall() {
    let (_home, p) = home();
    let own = "bindsym Ctrl+d exec poe2-pricer trigger check\n";
    write(&p.sway_config, &format!("{SWAY_CONFIG}include ~/.config/sway/poe2-pricer\n"));
    write(&p.sway_snippet, own);
    let none = Table::default();
    let s = session(DesktopKind::Sway, true, &none);
    let out = run(&p, Options { uninstall: true, ..Options::default() }, &s, "poe2-pricer");
    assert!(out.contains("kept ~/.config/sway/poe2-pricer"), "{out}");
    assert_eq!(read(&p.sway_snippet), own);
    assert!(read(&p.sway_config).contains("include ~/.config/sway/poe2-pricer"));

    let out = run(&p, Options::default(), &s, "poe2-pricer");
    assert!(out.contains("back up ~/.config/sway/poe2-pricer"), "{out}");
    assert_eq!(read(&setup::backup_of(&p.sway_snippet)), own);
    assert!(read(&p.sway_snippet).starts_with("# Generated by `poe2-pricer setup`"));
}

#[test]
fn sway_without_a_config_file() {
    let (home, p) = home();
    let none = Table::default();
    let out = run(&p, Options::default(), &session(DesktopKind::Sway, true, &none), "poe2-pricer");
    assert!(out.contains("~/.config/sway/config not found"), "{out}");
    assert!(out.contains("    include ~/.config/sway/poe2-pricer"), "{out}");
    assert!(!p.sway_config.exists());
    assert!(home.path().join(".config/sway/poe2-pricer").exists());
}

#[test]
fn sway_desktop_binds_and_state() {
    let (_home, p) = home();
    write(&p.sway_config, SWAY_CONFIG);
    write(&p.config_file, ALT_HOTKEYS);
    let none = Table::default();
    let s = session(DesktopKind::Sway, true, &none);
    let cfg = poe2_pricer::config::Config::load_from(&p.config_file).unwrap();
    assert_eq!(setup::setup_state_in(&p, &cfg, &s), SetupState::Missing);

    let exe = setup::exec_program();
    run(&p, Options { desktop_binds: true, ..Options::default() }, &s, &exe);
    let snip = read(&p.sway_snippet);
    assert!(snip.contains("\nbindsym Ctrl+Mod1+d exec "), "{snip}");
    assert_eq!(setup::setup_state_in(&p, &cfg, &s), SetupState::Current);

    let other = poe2_pricer::config::Config { hotkey_check: "Super+F1".into(), ..cfg };
    assert_eq!(setup::setup_state_in(&p, &other, &s), SetupState::Outdated);
}

#[test]
fn ctrl_d_is_never_bound_for_the_whole_desktop() {
    let (_home, p) = home();
    write(&p.sway_config, SWAY_CONFIG);
    let none = Table::default();
    let opts = Options { desktop_binds: true, ..Options::default() };
    let out = run(&p, opts, &session(DesktopKind::Sway, true, &none), "poe2-pricer");
    assert!(out.contains("not binding Ctrl+D and Ctrl+Alt+D for the whole desktop"), "{out}");
    assert!(!read(&p.sway_snippet).contains("\nbindsym Ctrl+d"));

    let gnome = Table::default().with(GNOME_LIST, "@as []\n");
    let changes = setup::plan(&p, opts, &session(DesktopKind::Gnome, true, &gnome), "poe2-pricer").unwrap();
    assert!(runs(&changes).is_empty(), "{changes:?}");
}

#[test]
fn autostart_advice_fits_the_desktop() {
    let (_home, p) = home();
    write(&p.config_file, ALT_HOTKEYS);
    let opts = Options { autostart: true, ..dry_run() };
    let advice = |s: &Session| -> String {
        let changes = setup::plan(&p, opts, s, "/opt/poe2-pricer").unwrap();
        let notes: Vec<&str> = changes
            .iter()
            .filter_map(|c| match c {
                Change::Notice(n) if n.starts_with("--autostart") => Some(n.as_str()),
                _ => None,
            })
            .collect();
        notes.concat()
    };
    let gnome = Table::default().with(GNOME_LIST, "@as []\n");
    let on_gnome = advice(&session(DesktopKind::Gnome, true, &gnome));
    assert!(on_gnome.ends_with("\n    systemctl --user enable --now poe2-pricer.service"), "{on_gnome}");
    assert!(on_gnome.contains("copy packaging/poe2-pricer.service"), "{on_gnome}");
    let xfce = Table::default().with(XFCE_LIST, "");
    let on_xfce = advice(&session(DesktopKind::Xfce, true, &xfce));
    assert!(on_xfce.ends_with("\n    /opt/poe2-pricer daemon"), "{on_xfce}");
    assert!(!on_xfce.contains("systemctl"), "{on_xfce}");
}

#[test]
fn gnome_dry_run() {
    let (_home, p) = home();
    write(&p.config_file, ALT_HOTKEYS);
    let gnome = Table::default().with(GNOME_LIST, "@as []\n");
    let s = session(DesktopKind::Gnome, true, &gnome);
    insta::assert_snapshot!("gnome_dry_run", &brief(&run(&p, dry_run(), &s, "poe2-pricer")));
    let opts = Options { desktop_binds: true, ..dry_run() };
    insta::assert_snapshot!("gnome_dry_run_desktop_binds", &brief(&run(&p, opts, &s, "poe2-pricer")));
}

#[test]
fn gnome_keeps_other_shortcuts_and_reports_state() {
    let (_home, p) = home();
    write(&p.config_file, ALT_HOTKEYS);
    let cfg = poe2_pricer::config::Config::load_from(&p.config_file).unwrap();
    let custom0 = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/custom0/";
    let gnome = Table::default().with(GNOME_LIST, &format!("['{custom0}']\n"));
    let s = session(DesktopKind::Gnome, true, &gnome);
    let opts = Options { desktop_binds: true, ..dry_run() };
    let changes = setup::plan(&p, opts, &s, "poe2-pricer").unwrap();
    let commands = runs(&changes);
    assert!(
        commands[0].ends_with(&format!(
            "custom-keybindings \"['{custom0}', \
             '/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/poe2-pricer-check/', \
             '/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/poe2-pricer-details/']\""
        )),
        "{commands:?}"
    );
    assert_eq!(setup::setup_state_in(&p, &cfg, &s), SetupState::Current);

    let exe = setup::shell_quote(&setup::exec_program());
    let check = format!("{GNOME_ENTRY}/poe2-pricer-check/");
    let details = format!("{GNOME_ENTRY}/poe2-pricer-details/");
    let installed = Table::default()
        .with(
            GNOME_LIST,
            &format!(
                "['{custom0}', '/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/poe2-pricer-check/', \
                 '/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/poe2-pricer-details/']"
            ),
        )
        .with(&format!("gsettings get {check} name"), "'poe2-pricer: price check'")
        .with(&format!("gsettings get {check} command"), &format!("'{exe} trigger check'"))
        .with(&format!("gsettings get {check} binding"), "'<Control><Alt>d'")
        .with(&format!("gsettings get {details} name"), "'poe2-pricer: details'")
        .with(&format!("gsettings get {details} command"), &format!("'{exe} trigger details'"))
        .with(&format!("gsettings get {details} binding"), "'<Control><Alt>d'");
    let s = session(DesktopKind::Gnome, true, &installed);
    assert_eq!(setup::setup_state_in(&p, &cfg, &s), SetupState::Outdated);

    let changes = setup::plan(&p, Options { uninstall: true, ..dry_run() }, &s, "poe2-pricer").unwrap();
    let commands = runs(&changes);
    assert_eq!(
        commands,
        [
            format!(
                "gsettings set org.gnome.settings-daemon.plugins.media-keys custom-keybindings \"['{custom0}']\""
            ),
            format!("gsettings reset-recursively {check}"),
            format!("gsettings reset-recursively {details}"),
        ]
    );
}

#[test]
fn gnome_without_an_x_display_cannot_take_hotkeys() {
    let (_home, p) = home();
    let cfg = poe2_pricer::config::Config { trigger_mode: "hotkey".into(), ..Default::default() };
    let gnome = Table::default().with(GNOME_LIST, "@as []\n");
    let s = session(DesktopKind::Gnome, false, &gnome);
    assert!(
        matches!(setup::setup_state_in(&p, &cfg, &s), SetupState::Unsupported(why) if why.contains("copy"))
    );
    // Copy mode (GNOME's default) needs no X display for the hotkeys.
    assert_eq!(setup::setup_state_in(&p, &Default::default(), &s), SetupState::Current);
}

#[test]
fn xfce_dry_run() {
    let (_home, p) = home();
    write(&p.config_file, ALT_HOTKEYS);
    let xfce = Table::default().with(
        XFCE_LIST,
        "/commands/custom/<Alt>F2          xfce4-appfinder --collapsed\n\
         /commands/custom/<Primary><Alt>l  xflock4\n\
         /commands/custom/override         true\n",
    );
    let s = session(DesktopKind::Xfce, true, &xfce);
    let opts = Options { desktop_binds: true, ..dry_run() };
    insta::assert_snapshot!("xfce_dry_run_desktop_binds", &brief(&run(&p, opts, &s, "poe2-pricer")));
}

#[test]
fn xfce_leaves_other_shortcuts_on_the_same_key() {
    let (_home, p) = home();
    write(&p.config_file, "hotkey_check = \"Ctrl+Alt+L\"\nhotkey_details = \"Ctrl+Alt+Shift+D\"\n");
    let xfce = Table::default().with(XFCE_LIST, "/commands/custom/<Primary><Alt>l  xflock4\n");
    let opts = Options { desktop_binds: true, ..dry_run() };
    let changes = setup::plan(&p, opts, &session(DesktopKind::Xfce, true, &xfce), "poe2-pricer").unwrap();
    assert_eq!(
        runs(&changes),
        [
            "xfconf-query -c xfce4-keyboard-shortcuts -p '/commands/custom/<Primary><Alt><Shift>d' -n -t string \
             -s 'poe2-pricer trigger details'"
        ]
    );
    assert!(
        changes.iter().any(|c| matches!(c, Change::Notice(n)
            if n.starts_with("Ctrl+Alt+L is already an XFCE shortcut for `xflock4`; left it alone."))),
        "{changes:?}"
    );
    assert!(
        !changes.iter().any(|c| matches!(c, Change::Notice(n) if n.contains("in every app"))),
        "{changes:?}"
    );
}

#[test]
fn xfce_replaces_and_removes_only_our_shortcuts() {
    let (_home, p) = home();
    write(&p.config_file, ALT_HOTKEYS);
    let xfce = Table::default().with(
        XFCE_LIST,
        "/commands/custom/<Primary><Alt>d  /opt/poe2-pricer trigger check\n\
         /commands/custom/<Primary><Alt><Shift>d  poe2-pricer trigger details\n\
         /commands/custom/<Super>p  poe2-pricer trigger details\n\
         /commands/custom/<Primary><Alt>l  xflock4\n",
    );
    let s = session(DesktopKind::Xfce, true, &xfce);
    let xfconf = "xfconf-query -c xfce4-keyboard-shortcuts -p";

    // An old executable on the same key is removed and added again; one on an old key is removed.
    let opts = Options { desktop_binds: true, ..dry_run() };
    let changes = setup::plan(&p, opts, &s, "poe2-pricer").unwrap();
    assert_eq!(
        runs(&changes),
        [
            format!("{xfconf} '/commands/custom/<Primary><Alt>d' -r"),
            format!("{xfconf} '/commands/custom/<Super>p' -r"),
            format!(
                "{xfconf} '/commands/custom/<Primary><Alt>d' -n -t string -s 'poe2-pricer trigger check'"
            ),
        ]
    );

    let changes = setup::plan(&p, Options { uninstall: true, ..dry_run() }, &s, "poe2-pricer").unwrap();
    assert_eq!(
        runs(&changes),
        [
            format!("{xfconf} '/commands/custom/<Primary><Alt>d' -r"),
            format!("{xfconf} '/commands/custom/<Primary><Alt><Shift>d' -r"),
            format!("{xfconf} '/commands/custom/<Super>p' -r"),
        ]
    );
}

#[test]
fn nothing_to_install_without_desktop_binds() {
    let (_home, p) = home();
    let cfg = poe2_pricer::config::Config::default();
    let xfce = Table::default().with(XFCE_LIST, "/commands/custom/<Primary><Alt>l  xflock4\n");
    for desktop in [DesktopKind::Xfce, DesktopKind::Kde, DesktopKind::Wlroots, DesktopKind::X11] {
        let s = session(desktop, true, &xfce);
        assert_eq!(setup::binds_state_in(&p, &cfg, &s), None, "{desktop}");
        assert_eq!(setup::setup_state_in(&p, &cfg, &s), SetupState::Current, "{desktop}");
    }
    let s = session(DesktopKind::Sway, true, &xfce);
    assert_eq!(setup::binds_state_in(&p, &cfg, &s), Some(SetupState::Missing));
}

#[test]
fn kde_dry_run() {
    let (_home, p) = home();
    write(&p.config_file, "");
    let none = Table::default();
    insta::assert_snapshot!(
        "kde_dry_run",
        &brief(&run(&p, dry_run(), &session(DesktopKind::Kde, true, &none), "poe2-pricer"))
    );
}

#[test]
fn hyprland_dry_run() {
    let (_home, p) = home();
    write(&p.hyprland_conf, "# hyprland\n");
    write(&p.config_file, "");
    let none = Table::default();
    let opts = Options { flavor: Some(poe2_pricer::desktop::hypr::Flavor::Hyprlang), ..dry_run() };
    insta::assert_snapshot!(
        "hyprland_dry_run",
        &brief(&run(&p, opts, &session(DesktopKind::Hyprland, false, &none), "poe2-pricer"))
    );
}

#[test]
fn unknown_desktop_is_an_error() {
    let (_home, p) = home();
    let none = Table::default();
    let err = setup::plan(&p, Options::default(), &session(DesktopKind::Unknown, true, &none), "poe2-pricer")
        .unwrap_err();
    assert!(err.to_string().contains("set backend in config.toml"), "{err}");
}

#[test]
fn commands_are_shown_as_typed() {
    let argv = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    assert_eq!(
        setup::display_command(&argv(&["gsettings", "set", "a.b", "k", "'x'"])),
        "gsettings set a.b k \"'x'\""
    );
    assert_eq!(
        setup::display_command(&argv(&["xfconf-query", "-p", "/c/<Primary>d"])),
        "xfconf-query -p '/c/<Primary>d'"
    );
    assert_eq!(setup::display_command(&argv(&["echo", "it's $HOME"])), "echo 'it'\\''s $HOME'");
}
