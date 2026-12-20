//! `poe2-pricer setup [--uninstall] [--dry-run] [--autostart] [--desktop-binds]`: sets up the
//! desktop's side of the hotkeys, installs the app launcher entry and icon when no package
//! did, and writes a default `config.toml` if missing.
//!
//! Per desktop:
//! - Hyprland (`hyprland`): binds and submaps in a snippet the Hyprland config loads.
//! - sway (`sway`): binding modes for the open card in a file the sway config includes.
//! - GNOME (`gnome`) and XFCE (`xfce`): nothing by default, as poe2-pricer grabs the hotkeys
//!   itself while the game is focused; `--desktop-binds` adds desktop shortcuts.
//! - KDE Plasma, Xorg sessions and other compositors: nothing to write; setup explains what
//!   works there.
//!
//! Planning (`plan`) is pure apart from reading files and desktop settings (through
//! `Settings`); `apply` performs and prints the changes. All paths come from `SetupPaths`, so
//! tests run against a temporary HOME.

mod gnome;
mod hyprland;
mod sway;
mod xfce;

pub use hyprland::{REQUIRE_LINE, choose_flavor, is_our_require_line, is_our_source_line, snippet};

use crate::config::{Config, Endpoints, TriggerMode};
use crate::desktop::backend::detect::{self, Detection, Env, desktop_label, desktop_title};
use crate::desktop::backend::sway::Sway;
use crate::desktop::backend::{DesktopKind, OverlayKind};
use crate::desktop::hypr::Flavor;
use crate::desktop::ipc;
use crate::keycombo::{KeyCombo, Mods};
use crate::protocol::Command;
use anyhow::{Context, bail};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Suffix of the one-time backup of `hyprland.conf` / `hyprland.lua` / the sway config.
pub const BACKUP_SUFFIX: &str = ".poe2-pricer.bak";

/// Files that setup reads and writes.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupPaths {
    pub home: PathBuf,
    /// `~/.config/hypr/hyprland.conf` (hyprlang, Hyprland up to 0.56)
    pub hyprland_conf: PathBuf,
    /// `~/.config/hypr/poe2-pricer.conf`
    pub snippet: PathBuf,
    /// `~/.config/hypr/hyprland.lua` (Hyprland 0.57 and later)
    pub hyprland_lua: PathBuf,
    /// `~/.config/hypr/poe2-pricer.lua`
    pub snippet_lua: PathBuf,
    /// `~/.config/sway/config`
    pub sway_config: PathBuf,
    /// `~/.config/sway/poe2-pricer`
    pub sway_snippet: PathBuf,
    /// `~/.config/poe2-pricer/config.toml`
    pub config_file: PathBuf,
    /// `~/.local/share/applications/poe2-pricer.desktop`
    pub desktop_file: PathBuf,
    /// `~/.local/share/icons/hicolor/scalable/apps/poe2-pricer.svg`
    pub icon_file: PathBuf,
    /// System data dirs (`$XDG_DATA_DIRS`) searched for a packaged launcher entry and icon;
    /// empty unless from the environment.
    pub system_data_dirs: Vec<PathBuf>,
}

impl SetupPaths {
    /// Paths under `home` with config dir `config_dir` (usually `home/.config`).
    pub fn new(home: &Path, config_dir: &Path) -> Self {
        let hypr = config_dir.join("hypr");
        Self {
            home: home.to_path_buf(),
            hyprland_conf: hypr.join("hyprland.conf"),
            snippet: hypr.join("poe2-pricer.conf"),
            hyprland_lua: hypr.join("hyprland.lua"),
            snippet_lua: hypr.join("poe2-pricer.lua"),
            sway_config: config_dir.join("sway/config"),
            sway_snippet: config_dir.join("sway/poe2-pricer"),
            config_file: config_dir.join("poe2-pricer").join("config.toml"),
            desktop_file: Self::desktop_file_in(&home.join(".local/share")),
            icon_file: Self::icon_file_in(&home.join(".local/share")),
            system_data_dirs: Vec::new(),
        }
    }

    fn desktop_file_in(data_dir: &Path) -> PathBuf {
        data_dir.join("applications").join(DESKTOP_FILE)
    }

    fn icon_file_in(data_dir: &Path) -> PathBuf {
        data_dir.join("icons/hicolor/scalable/apps").join(ICON_FILE)
    }

    /// Real paths from $HOME / $XDG_CONFIG_HOME / $XDG_DATA_HOME / $XDG_DATA_DIRS.
    pub fn from_env() -> anyhow::Result<Self> {
        let home = dirs::home_dir().context("cannot determine the home directory")?;
        let config = dirs::config_dir().unwrap_or_else(|| home.join(".config"));
        let mut p = Self::new(&home, &config);
        if let Some(data) = dirs::data_dir() {
            p.desktop_file = Self::desktop_file_in(&data);
            p.icon_file = Self::icon_file_in(&data);
        }
        let dirs = std::env::var_os("XDG_DATA_DIRS")
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".into());
        p.system_data_dirs = std::env::split_paths(&dirs).filter(|d| d.is_absolute()).collect();
        Ok(p)
    }

    /// The launcher entry installed by a package, if any.
    pub fn packaged_desktop_file(&self) -> Option<PathBuf> {
        self.system_data_dirs.iter().map(|d| Self::desktop_file_in(d)).find(|p| p.is_file())
    }

    /// The icon installed by a package, if any.
    pub fn packaged_icon_file(&self) -> Option<PathBuf> {
        self.system_data_dirs.iter().map(|d| Self::icon_file_in(d)).find(|p| p.is_file())
    }

    /// Backup of `hyprland.conf`.
    pub fn backup(&self) -> PathBuf {
        backup_of(&self.hyprland_conf)
    }

    /// Path as written in the `source =` line: `~/...` when under home.
    pub fn source_value(&self) -> String {
        tilde(&self.home, &self.snippet)
    }
}

/// One-time backup path of a desktop config file.
pub fn backup_of(path: &Path) -> PathBuf {
    let mut s = path.to_path_buf().into_os_string();
    s.push(BACKUP_SUFFIX);
    PathBuf::from(s)
}

/// `p` with `home` written as `~`, for messages.
pub fn tilde(home: &Path, p: &Path) -> String {
    match p.strip_prefix(home) {
        Ok(rel) if !home.as_os_str().is_empty() => format!("~/{}", rel.display()),
        _ => p.display().to_string(),
    }
}

/// Options of `poe2-pricer setup`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Options {
    pub uninstall: bool,
    pub dry_run: bool,
    /// Also start the daemon at every Hyprland or sway login. Off by default: poe2-pricer is
    /// started from the app launcher (`poe2-pricer app`) and stops when its window is closed.
    pub autostart: bool,
    /// Config language of the running Hyprland, when known. Used when no `hyprland.lua`
    /// exists.
    pub flavor: Option<Flavor>,
    /// Also bind the hotkeys in the desktop's own settings (sway, GNOME, XFCE), where they
    /// take the keys in every app. Only for hotkeys with Alt or Super.
    pub desktop_binds: bool,
}

/// One planned change.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// Create or replace a file. `summary` says what it is.
    Write {
        path: PathBuf,
        contents: String,
        created: bool,
        summary: String,
    },
    /// Copy `from` to `to` (one-time backup).
    Backup {
        from: PathBuf,
        to: PathBuf,
    },
    Remove {
        path: PathBuf,
    },
    /// Run a command that changes a desktop setting (gsettings, xfconf-query).
    Run {
        argv: Vec<String>,
        summary: String,
    },
    /// Nothing to do / manual action needed; printed only.
    Notice(String),
}

/// Reads desktop settings that live outside files. Tests answer from a table.
pub trait Settings {
    /// Output of the read-only command `argv`; None when it is missing or fails.
    fn read(&self, argv: &[&str]) -> Option<String>;
}

/// Runs the commands.
pub struct SystemSettings;

impl Settings for SystemSettings {
    fn read(&self, argv: &[&str]) -> Option<String> {
        let (program, args) = argv.split_first()?;
        let out = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        out.status.success().then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

/// The desktop setup works on.
pub struct Session<'a> {
    pub detection: Detection,
    pub settings: &'a dyn Settings,
}

impl Session<'static> {
    /// `desktop` as this process's environment runs it, with the real settings.
    pub fn for_desktop(desktop: DesktopKind) -> Session<'static> {
        Session { detection: detect::for_desktop(desktop, &Env::from_process()), settings: &SystemSettings }
    }
}

/// A command line as a person would type it into a shell. GVariant values are shown in
/// double quotes, as they are easier to read there than with escaped single quotes.
pub fn display_command(argv: &[String]) -> String {
    let word = |a: &String| {
        if a.contains('\'') && !a.contains(['"', '$', '`', '\\']) {
            format!("\"{a}\"")
        } else {
            shell_quote(a)
        }
    };
    argv.iter().map(word).collect::<Vec<_>>().join(" ")
}

/// Name of the launcher entry (`/usr/share/applications/` or `~/.local/share/applications/`).
pub const DESKTOP_FILE: &str = "poe2-pricer.desktop";
/// Name of the icon (`icons/hicolor/scalable/apps/` under a data dir).
pub const ICON_FILE: &str = "poe2-pricer.svg";
/// The icon, also installed by the PKGBUILDs from `assets/poe2-pricer.svg`.
pub const ICON_SVG: &str = include_str!("../../../assets/poe2-pricer.svg");
/// Marks the launcher entry and icon as written by `setup` (uninstall removes only those).
const DESKTOP_MARK: &str = "# Generated by `poe2-pricer setup`";
const ICON_MARK: &str = "<!-- poe2-pricer icon";

/// The launcher entry. `program` is the executable (bare name or absolute path, unquoted);
/// `generated` adds the comment that marks a copy written by `setup`. The packaged
/// `packaging/poe2-pricer.desktop` is `desktop_entry("poe2-pricer", false)`.
pub fn desktop_entry(program: &str, generated: bool) -> String {
    let mut s = String::new();
    if generated {
        s.push_str(DESKTOP_MARK);
        s.push_str("; removed by `poe2-pricer setup --uninstall`.\n");
    }
    s.push_str(&format!(
        "[Desktop Entry]\n\
         Type=Application\n\
         Name=poe2-pricer\n\
         GenericName=Price checker\n\
         Comment=Path of Exile 2 price checker. Runs until you close its window.\n\
         Exec={} app\n\
         Icon=poe2-pricer\n\
         Terminal=false\n\
         Categories=Game;Utility;\n\
         Keywords=poe;poe2;path of exile;price;trade;\n\
         StartupWMClass=dev.poe2-pricer.App\n",
        desktop_exec_quote(program)
    ));
    s
}

/// Quote a program path for a desktop entry `Exec` key: reserved characters need double
/// quotes (inside them `"`, `` ` ``, `$` and `\` are backslash-escaped), the string value
/// itself escapes `\` again, and `%` is doubled (field codes).
pub fn desktop_exec_quote(program: &str) -> String {
    let safe =
        !program.is_empty() && program.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+:@,".contains(c));
    if safe {
        return program.to_string();
    }
    let mut out = String::from("\"");
    for c in program.chars() {
        match c {
            '"' | '`' | '$' => {
                out.push_str("\\\\");
                out.push(c);
            }
            '\\' => out.push_str("\\\\\\\\"),
            '%' => out.push_str("%%"),
            '\n' | '\r' | '\t' => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Quote a word for `/bin/sh` (Hyprland runs `exec` lines through the shell).
pub fn shell_quote(s: &str) -> String {
    let safe = !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || "/._-+:@%=,".contains(c));
    if safe { s.to_string() } else { format!("'{}'", s.replace('\'', r"'\''")) }
}

/// Program to put in `exec` lines and the launcher entry (unquoted): bare `poe2-pricer` when
/// `PATH` resolves to this very binary in a system directory (Hyprland's own PATH may lack
/// user dirs like ~/.cargo/bin), otherwise the absolute path of the current executable.
pub fn exec_program() -> String {
    let Ok(exe) = std::env::current_exe().and_then(|p| p.canonicalize()) else {
        return "poe2-pricer".into();
    };
    let system_dirs = [Path::new("/usr/bin"), Path::new("/usr/local/bin"), Path::new("/bin")];
    let on_path = std::env::var_os("PATH").and_then(|path| {
        std::env::split_paths(&path)
            .map(|d| d.join("poe2-pricer"))
            .find(|c| c.is_file())
            .and_then(|c| c.canonicalize().ok().map(|canon| (c, canon)))
    });
    match on_path {
        Some((found, canon)) if canon == exe && found.parent().is_some_and(|d| system_dirs.contains(&d)) => {
            "poe2-pricer".into()
        }
        _ => exe.display().to_string(),
    }
}

fn q(s: &str) -> String {
    toml::Value::String(s.to_string()).to_string()
}

fn f(x: f64) -> String {
    toml::Value::Float(x).to_string()
}

/// Default `config.toml` with every key and a comment for each.
pub fn default_config_toml() -> String {
    let d = Config::default();
    let e: Endpoints = d.endpoints.clone();
    format!(
        r#"# poe2-pricer configuration. Every key is optional; missing keys use the defaults shown here.

# League id, or "auto" = the current softcore trade league.
league = {league}

# Window class of the game. Run `poe2-pricer doctor` while the game runs to check it is found.
game_window_class = {class}
# Alternative match: the game is also detected when its window title is exactly this.
game_window_title = {title}

# First line of copied item text. Change for localized game clients.
item_header = {header}

# Stat filter minimum = rolled value x this.
roll_tolerance = {tol}
# Listings to include: "online", "securable" (instant buyout), "any", "available" or "onlineleague".
listing_status = {status}
# Show one listing per seller.
collapse_listings = {collapse}
# Display prices in "exalted", "divine" or "chaos"; "auto" = divine from 1 divine up, else exalted.
display_currency = {cur}
# With display_currency = "exalted": show divine once a price reaches this many exalted.
# 0 = never switch.
divine_threshold_exalted = {thr}

# Restore the previous clipboard text after copying an item.
restore_clipboard = {restore}
# Close the overlay after this many seconds (paused while hovered).
overlay_timeout_s = {timeout}

# Contact info (email or forum name) sent in the User-Agent so GGG can reach you. May be empty.
contact = {contact}

# Hotkeys, e.g. "Ctrl+D" (or Hyprland's "CTRL, D"). Run `poe2-pricer setup` again after changing them.
hotkey_check = {hk_check}
hotkey_details = {hk_details}

# Desktop integration: "auto" (detect) or one of {backends}.
backend = {backend}
# What starts a price check: "hotkey", "copy" (you press the game's Ctrl+Alt+C) or
# "auto" (copy on GNOME, hotkey elsewhere).
trigger_mode = {trigger}

# API locations; only change these if GGG or poe.ninja move their endpoints.
[endpoints]
trade_api = {trade_api}
trade_site = {trade_site}
ninja_api = {ninja_api}
realm = {realm}
"#,
        league = q(&d.league),
        class = q(&d.game_window_class),
        title = q(&d.game_window_title),
        header = q(&d.item_header),
        tol = f(d.roll_tolerance),
        status = q(&d.listing_status),
        collapse = d.collapse_listings,
        cur = q(&d.display_currency),
        thr = f(d.divine_threshold_exalted),
        restore = d.restore_clipboard,
        timeout = d.overlay_timeout_s,
        contact = q(&d.contact),
        hk_check = q(&d.hotkey_check),
        hk_details = q(&d.hotkey_details),
        backends = DesktopKind::NAMES.join(", "),
        backend = q(&d.backend),
        trigger = q(&d.trigger_mode),
        trade_api = q(&e.trade_api),
        trade_site = q(&e.trade_site),
        ninja_api = q(&e.ninja_api),
        realm = q(&e.realm),
    )
}

fn read_opt(path: &Path) -> anyhow::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Was `path` written by `setup` (contains `mark`)?
fn written_by_us(path: &Path, mark: &str) -> anyhow::Result<bool> {
    Ok(read_opt(path)?.is_some_and(|s| s.contains(mark)))
}

/// Install (or, with `packaged`, clean up) one launcher file in the user's data dir.
fn launcher_file(
    paths: &SetupPaths,
    path: &Path,
    contents: String,
    mark: &str,
    packaged: Option<PathBuf>,
    summary: &str,
    changes: &mut Vec<Change>,
) -> anyhow::Result<()> {
    let t = |p: &Path| tilde(&paths.home, p);
    let ours = written_by_us(path, mark)?;
    if let Some(sys) = packaged {
        // A user copy would shadow the package's.
        if ours {
            changes.push(Change::Remove { path: path.to_path_buf() });
        }
        changes.push(Change::Notice(format!("{summary}: {} (from the package)", sys.display())));
        return Ok(());
    }
    match read_opt(path)? {
        Some(old) if old == contents => changes.push(Change::Notice(format!("{} is up to date", t(path)))),
        Some(_) if !ours => changes.push(Change::Notice(format!("kept your own {}", t(path)))),
        old => changes.push(Change::Write {
            path: path.to_path_buf(),
            contents,
            created: old.is_none(),
            summary: summary.into(),
        }),
    }
    Ok(())
}

/// Write via a temp file + rename in the target's directory. Symlinks are resolved first so
/// dotfile-manager links stay intact; existing permissions are kept.
pub(crate) fn write_file(path: &Path, contents: &str) -> anyhow::Result<()> {
    let target = if path.exists() { path.canonicalize()? } else { path.to_path_buf() };
    let dir = target.parent().context("path has no parent directory")?;
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let perms = std::fs::metadata(&target).ok().map(|m| m.permissions());
    let name = target.file_name().context("path has no file name")?.to_string_lossy().into_owned();
    let tmp = dir.join(format!(".{name}.poe2-pricer.tmp"));
    let res = (|| -> anyhow::Result<()> {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(contents.as_bytes())?;
        file.sync_all()?;
        let perms = perms.unwrap_or_else(|| std::fs::Permissions::from_mode(0o644));
        std::fs::set_permissions(&tmp, perms)?;
        std::fs::rename(&tmp, &target)?;
        Ok(())
    })();
    if res.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    res.with_context(|| format!("writing {}", target.display()))
}

/// Start of every line a dry run prints for a change or an action it would take.
pub const DRY_RUN: &str = "[dry-run] would ";

/// Print and (unless `dry_run`) perform the changes.
pub fn apply(
    changes: &[Change],
    paths: &SetupPaths,
    dry_run: bool,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let t = |p: &Path| tilde(&paths.home, p);
    let would = if dry_run { DRY_RUN } else { "" };
    for c in changes {
        match c {
            Change::Write { path, contents, created, summary } => {
                let verb = if *created { "create" } else { "update" };
                writeln!(out, "{would}{verb} {}: {summary}", t(path))?;
                if dry_run {
                    for l in contents.lines() {
                        writeln!(out, "    | {l}")?;
                    }
                } else {
                    write_file(path, contents)?;
                }
            }
            Change::Backup { from, to } => {
                writeln!(out, "{would}back up {} to {}", t(from), t(to))?;
                if !dry_run {
                    std::fs::copy(from, to)
                        .with_context(|| format!("backing up {} to {}", from.display(), to.display()))?;
                }
            }
            Change::Remove { path } => {
                writeln!(out, "{would}remove {}", t(path))?;
                if !dry_run {
                    match std::fs::remove_file(path) {
                        Ok(()) => {}
                        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e).with_context(|| format!("removing {}", path.display())),
                    }
                }
            }
            Change::Run { argv, summary } => {
                let shown = display_command(argv);
                writeln!(out, "{would}{summary}: {shown}")?;
                if !dry_run {
                    run_command(argv).with_context(|| format!("running {shown}"))?;
                }
            }
            Change::Notice(msg) => writeln!(out, "{msg}")?,
        }
    }
    Ok(())
}

fn run_command(argv: &[String]) -> anyhow::Result<()> {
    let (program, args) = argv.split_first().context("empty command")?;
    let out = std::process::Command::new(program).args(args).stdin(std::process::Stdio::null()).output()?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        bail!(
            "{}",
            if stderr.trim().is_empty() { out.status.to_string() } else { stderr.trim().to_string() }
        );
    }
    Ok(())
}

/// Are the hotkey binds for a desktop installed?
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SetupState {
    /// Not installed: `poe2-pricer setup` has not run (or was undone).
    Missing,
    /// Installed, but written for other hotkeys or another executable: run setup again.
    Outdated,
    Current,
    /// `setup` can't install binds here; the text says why.
    Unsupported(String),
}

/// What `install` did.
#[derive(Debug, Clone, PartialEq)]
pub struct SetupReport {
    /// The planned changes (performed unless it was a dry run).
    pub changes: Vec<Change>,
    /// What happened afterwards (reload, daemon start), one message each.
    pub notices: Vec<String>,
}

/// The check and details hotkeys of `cfg`, or what's wrong with them.
fn hotkeys(cfg: &Config) -> anyhow::Result<(KeyCombo, KeyCombo)> {
    let parse = |name: &str, value: &str| {
        value.parse::<KeyCombo>().map_err(|e| {
            anyhow::anyhow!(
                "config key {name} = {value:?} is not a hotkey ({e}); write it like \"Ctrl+Alt+D\""
            )
        })
    };
    Ok((parse("hotkey_check", &cfg.hotkey_check)?, parse("hotkey_details", &cfg.hotkey_details)?))
}

/// May `combo` be bound for the whole desktop? Without Alt or Super it would take a key that
/// other apps use (Ctrl+D bookmarks a page).
fn fits_desktop_wide(combo: &KeyCombo) -> bool {
    combo.mods.intersects(Mods::ALT | Mods::SUPER)
}

fn unknown_desktop() -> String {
    format!(
        "setup does not recognise this desktop; set backend in config.toml to one of {}",
        DesktopKind::NAMES.join(", ")
    )
}

/// State of the binds on `desktop` for the hotkeys in `cfg`.
pub fn setup_state(paths: &SetupPaths, cfg: &Config, desktop: DesktopKind) -> SetupState {
    setup_state_in(paths, cfg, &Session::for_desktop(desktop))
}

/// `setup_state` for a given session.
pub fn setup_state_in(paths: &SetupPaths, cfg: &Config, session: &Session) -> SetupState {
    binds_state_in(paths, cfg, session).unwrap_or(SetupState::Current)
}

/// Like `setup_state`, but None where setup installs nothing and nothing is needed: KDE, Xorg
/// sessions, other compositors, and GNOME and XFCE without `--desktop-binds`.
pub fn binds_state(paths: &SetupPaths, cfg: &Config, desktop: DesktopKind) -> Option<SetupState> {
    binds_state_in(paths, cfg, &Session::for_desktop(desktop))
}

/// `binds_state` for a given session.
pub fn binds_state_in(paths: &SetupPaths, cfg: &Config, session: &Session) -> Option<SetupState> {
    let desktop = session.detection.desktop;
    match desktop {
        DesktopKind::Hyprland => return Some(hyprland::setup_state(paths, cfg)),
        DesktopKind::Unknown => return Some(SetupState::Unsupported(unknown_desktop())),
        _ => {}
    }
    let (check, details) = match hotkeys(cfg) {
        Ok(k) => k,
        Err(e) => return Some(SetupState::Unsupported(e.to_string())),
    };
    let exe = shell_quote(&exec_program());
    let installed = match desktop {
        DesktopKind::Sway => sway::state(paths, (&check, &details), &exe),
        DesktopKind::Gnome => gnome::state(session.settings, &gnome::shortcuts(&check, &details, &exe)),
        DesktopKind::Xfce => xfce::state(session.settings, &xfce::shortcuts(&check, &details, &exe)),
        _ => None,
    };
    match installed {
        Some(true) => Some(SetupState::Current),
        Some(false) => Some(SetupState::Outdated),
        None if desktop == DesktopKind::Sway => Some(SetupState::Missing),
        None if cfg.trigger_mode(desktop) == TriggerMode::Hotkey && !session.detection.x11 => {
            Some(SetupState::Unsupported(
                "there is no X display, so poe2-pricer can't take the hotkeys; set trigger_mode = \"copy\" \
                 in config.toml"
                    .into(),
            ))
        }
        None => None,
    }
}

/// Install (or with `opts.uninstall` remove) the integration for `desktop`, printing each
/// step to `out`. With `opts.dry_run` nothing is changed.
pub async fn install(
    paths: &SetupPaths,
    opts: Options,
    desktop: DesktopKind,
    out: &mut (dyn Write + Send),
) -> anyhow::Result<SetupReport> {
    match desktop {
        DesktopKind::Hyprland => hyprland::install(paths, opts, out).await,
        DesktopKind::Unknown if !opts.uninstall => bail!("{}", unknown_desktop()),
        other => {
            let program = exec_program();
            let changes = plan(paths, opts, &Session::for_desktop(other), &program)?;
            apply(&changes, paths, opts.dry_run, out)?;
            let notices = activate(other, opts, &shell_quote(&program)).await;
            for n in &notices {
                writeln!(out, "{n}")?;
            }
            Ok(SetupReport { changes, notices })
        }
    }
}

/// After writing (desktops other than Hyprland): reload sway and, with `--autostart`, start
/// the daemon there if none answers. Returns what happened, one message per line.
async fn activate(desktop: DesktopKind, opts: Options, exe: &str) -> Vec<String> {
    let mut out = Vec::new();
    let sway =
        (desktop == DesktopKind::Sway).then(Sway::from_env).flatten().filter(|s| s.socket_path().exists());
    if desktop == DesktopKind::Sway {
        match &sway {
            None => out.push("sway is not running here; the changes apply at the next login.".into()),
            Some(_) if opts.dry_run => out.push(format!("{DRY_RUN}reload sway")),
            Some(s) => match s.reload().await {
                Ok(()) => out.push("reloaded sway".into()),
                Err(e) => out.push(format!("could not reload sway ({e}); run `swaymsg reload`")),
            },
        }
    }
    let reply = ipc::send(&ipc::socket_path(), &Command::Ping, Duration::from_secs(1)).await;
    let running = ipc::ping_means_running(&reply);
    if opts.uninstall {
        if running {
            out.push(format!("poe2-pricer is still running; quit it (or run `{exe} trigger quit`)."));
        }
        return out;
    }
    if running {
        out.push("poe2-pricer is already running".into());
    } else if let (true, Some(s)) = (opts.autostart, &sway) {
        let command = format!("exec {exe} daemon");
        if opts.dry_run {
            out.push(format!("{DRY_RUN}start the daemon: {exe} daemon"));
        } else {
            match s.run(&command).await {
                Ok(()) => out.push(format!("started the daemon ({exe} daemon)")),
                Err(e) => out.push(format!("could not start the daemon ({e}); run `{exe} daemon`")),
            }
        }
    }
    out
}

/// Work out what install/uninstall would change in `session`. `program` is the executable
/// for exec lines and the launcher entry (unquoted, see `exec_program`).
pub fn plan(
    paths: &SetupPaths,
    opts: Options,
    session: &Session,
    program: &str,
) -> anyhow::Result<Vec<Change>> {
    let desktop = session.detection.desktop;
    let exe = shell_quote(program);
    let mut changes = Vec::new();
    let t = |p: &Path| tilde(&paths.home, p);

    if opts.uninstall {
        if desktop == DesktopKind::Hyprland || paths.snippet.exists() || paths.snippet_lua.exists() {
            hyprland::plan_uninstall(paths, &mut changes)?;
        }
        sway::plan_uninstall(paths, &mut changes)?;
        match desktop {
            DesktopKind::Gnome => gnome::plan(session.settings, &[], false, &mut changes),
            DesktopKind::Xfce => {
                xfce::plan(session.settings, &[], false, &mut changes);
            }
            _ => {}
        }
        if written_by_us(&paths.desktop_file, DESKTOP_MARK)? {
            changes.push(Change::Remove { path: paths.desktop_file.clone() });
        }
        if written_by_us(&paths.icon_file, ICON_MARK)? {
            changes.push(Change::Remove { path: paths.icon_file.clone() });
        }
        changes.push(Change::Notice(format!(
            "kept {} (delete it yourself if you no longer need it)",
            t(&paths.config_file)
        )));
        return Ok(changes);
    }

    if desktop == DesktopKind::Unknown {
        bail!("{}", unknown_desktop());
    }
    let cfg = Config::load_from(&paths.config_file)?;
    let mut desktop_wide = false;
    let flavor = if desktop == DesktopKind::Hyprland {
        Some(hyprland::plan_snippet(paths, opts, &exe, &mut changes)?)
    } else {
        let (check, details) = hotkeys(&cfg)?;
        desktop_wide = plan_binds(paths, opts, session, (&check, &details), &exe, &mut changes);
        None
    };
    launcher_file(
        paths,
        &paths.desktop_file,
        desktop_entry(program, true),
        DESKTOP_MARK,
        paths.packaged_desktop_file(),
        "app launcher entry",
        &mut changes,
    )?;
    launcher_file(
        paths,
        &paths.icon_file,
        ICON_SVG.to_string(),
        ICON_MARK,
        paths.packaged_icon_file(),
        "app icon",
        &mut changes,
    )?;
    match flavor {
        Some(flavor) => hyprland::plan_hook(paths, flavor, &mut changes)?,
        None if desktop == DesktopKind::Sway => sway::plan_include(paths, &mut changes)?,
        None => {}
    }

    if paths.config_file.exists() {
        changes.push(Change::Notice(format!("kept existing {}", t(&paths.config_file))));
    } else {
        changes.push(Change::Write {
            path: paths.config_file.clone(),
            contents: default_config_toml(),
            created: true,
            summary: "default configuration".into(),
        });
    }
    if desktop != DesktopKind::Hyprland {
        let (check, details) = hotkeys(&cfg)?;
        plan_notes(opts, session, &cfg, (&check, &details), desktop_wide, &exe, &mut changes);
    }
    Ok(changes)
}

/// The desktop's own binds on desktops other than Hyprland. Returns whether the hotkeys are
/// bound for the whole desktop.
fn plan_binds(
    paths: &SetupPaths,
    mut opts: Options,
    session: &Session,
    (check, details): (&KeyCombo, &KeyCombo),
    exe: &str,
    changes: &mut Vec<Change>,
) -> bool {
    let desktop = session.detection.desktop;
    if opts.desktop_binds && !(fits_desktop_wide(check) && fits_desktop_wide(details)) {
        changes.push(Change::Notice(format!(
            "not binding {check} and {details} for the whole desktop: without Alt or Super they would take \
             keys other apps use. Pick two with Alt or Super in config.toml, like Ctrl+Alt+D and \
             Ctrl+Alt+Shift+D, and run setup again."
        )));
        opts.desktop_binds = false;
    }
    match desktop {
        DesktopKind::Sway => {
            sway::plan_snippet(paths, opts, (check, details), exe, changes);
            opts.desktop_binds
        }
        DesktopKind::Gnome => {
            gnome::plan(
                session.settings,
                &gnome::shortcuts(check, details, exe),
                opts.desktop_binds,
                changes,
            );
            opts.desktop_binds
        }
        DesktopKind::Xfce => {
            xfce::plan(session.settings, &xfce::shortcuts(check, details, exe), opts.desktop_binds, changes)
        }
        _ if opts.desktop_binds => {
            changes.push(Change::Notice(format!(
                "setup can't add shortcuts to {}; add these in its keyboard settings yourself:\n    \
                 {check}: {exe} trigger check\n    {details}: {exe} trigger details",
                desktop_title(desktop)
            )));
            false
        }
        _ => false,
    }
}

/// What works on this desktop and what the user has to know (desktops other than Hyprland).
fn plan_notes(
    opts: Options,
    session: &Session,
    cfg: &Config,
    (check, details): (&KeyCombo, &KeyCombo),
    desktop_wide: bool,
    exe: &str,
    changes: &mut Vec<Change>,
) {
    let det = &session.detection;
    let desktop = det.desktop;
    let caps = detect::capabilities(det);
    let mut note = |s: String| changes.push(Change::Notice(s));
    let card = match caps.overlay {
        OverlayKind::LayerShell => "an overlay",
        OverlayKind::X11Popup => "an X11 popup",
        OverlayKind::PlainWindow => "a normal window",
    };
    let mut summary = format!("On {} the price card opens as {card}.", desktop_title(desktop));
    if !caps.modal_keys {
        summary.push_str(" Click it before using Esc or Enter.");
    }
    if !caps.click_outside {
        summary.push_str(" Esc closes it (a click outside does not).");
    }
    note(summary);
    let mode = cfg.trigger_mode(desktop);
    let sends_copy_key = match (mode, desktop_wide) {
        // The desktop's shortcuts run `trigger check` whatever the trigger mode.
        (_, true) if det.x11 => {
            note(format!("{check} and {details} now run poe2-pricer in every app."));
            true
        }
        (_, true) => {
            note(format!(
                "There is no X display, so {check} and {details} can't copy the item from the game. Run the \
                 game under Xwayland."
            ));
            false
        }
        (TriggerMode::Copy, false) => {
            note(format!(
                "Trigger mode is copy: press Ctrl+Alt+C over an item in the game and poe2-pricer prices it. \
                 To use {check} instead, set trigger_mode = \"hotkey\" in config.toml."
            ));
            false
        }
        (TriggerMode::Hotkey, false) if det.x11 => {
            note(format!("poe2-pricer takes {check} and {details} itself while the game is focused."));
            true
        }
        (TriggerMode::Hotkey, false) => {
            note(format!(
                "There is no X display, so poe2-pricer can't take {check} here. Run the game under Xwayland, \
                 or set trigger_mode = \"copy\" in config.toml."
            ));
            false
        }
    };
    if sends_copy_key && caps.copy_needs_consent {
        let instead = match (mode, desktop_wide) {
            (_, false) => "set trigger_mode = \"copy\" in config.toml",
            (TriggerMode::Copy, true) => "press Ctrl+Alt+C in the game instead of the shortcuts",
            (TriggerMode::Hotkey, true) => {
                "set trigger_mode = \"copy\" in config.toml and press Ctrl+Alt+C in the game instead of the \
                 shortcuts"
            }
        };
        note(format!(
            "{} may ask once per session to allow remote input: poe2-pricer needs it to send Ctrl+Alt+C to \
             the game. To avoid the prompt, {instead}.",
            desktop_title(desktop)
        ));
    }
    if caps.overlay == OverlayKind::PlainWindow {
        note(format!(
            "{} has no overlay layer, so run the game in Windowed or Borderless mode to see the price card.",
            desktop_title(desktop)
        ));
    }
    if opts.autostart {
        match desktop {
            DesktopKind::Sway => {}
            // Their sessions start graphical-session.target, which the systemd unit hangs on.
            DesktopKind::Gnome | DesktopKind::Kde => note(format!(
                "--autostart is not supported on {}. To start poe2-pricer at login, enable the systemd \
                 user unit, which the package installs (for a cargo install, copy \
                 packaging/poe2-pricer.service to ~/.config/systemd/user/ and set ExecStart to the binary's \
                 path first):\n    systemctl --user enable --now poe2-pricer.service",
                desktop_title(desktop)
            )),
            _ => note(format!(
                "--autostart is not supported on {}. To start poe2-pricer at login, add this command to \
                 the programs your desktop starts at login:\n    {exe} daemon",
                desktop_title(desktop)
            )),
        }
    }
}

/// `poe2-pricer setup`.
pub async fn run(mut opts: Options) -> anyhow::Result<()> {
    let paths = SetupPaths::from_env()?;
    let mut out = std::io::stdout();
    let cfg = Config::load_from(&paths.config_file).unwrap_or_default();
    let detection = detect::detect(&cfg);
    let desktop = detection.desktop;
    let unit = !opts.uninstall && systemd_unit_enabled();
    if unit && opts.autostart {
        writeln!(
            out,
            "poe2-pricer.service is enabled in systemd and starts the daemon already; leaving the autostart out"
        )?;
        opts.autostart = false;
    }
    if desktop != DesktopKind::Unknown {
        writeln!(out, "Desktop: {} ({} session)", desktop_label(desktop), detection.session.name())?;
    }
    install(&paths, opts, desktop, &mut out).await?;
    if unit {
        writeln!(
            out,
            "Note: poe2-pricer.service is enabled, so poe2-pricer starts at every login. To start it only \
             from the app launcher, run: systemctl --user disable --now poe2-pricer.service"
        )?;
    }
    if !opts.uninstall && !opts.dry_run {
        let cfg = Config::load_from(&paths.config_file).unwrap_or_default();
        let start = if opts.autostart && matches!(desktop, DesktopKind::Hyprland | DesktopKind::Sway) {
            format!("poe2-pricer now starts with {}.", desktop_title(desktop))
        } else {
            "Start poe2-pricer from your app launcher (or run `poe2-pricer app`); closing its window stops it."
                .to_string()
        };
        let how = match (cfg.trigger_mode(desktop), hotkeys(&cfg)) {
            (TriggerMode::Hotkey, Ok((check, details))) => {
                format!("press {check} to price it ({details} for details)")
            }
            _ => "press Ctrl+Alt+C to price it".to_string(),
        };
        writeln!(out, "Done. {start} Then hover an item in Path of Exile 2 and {how}.")?;
    }
    Ok(())
}

/// Is the packaged systemd user unit enabled (it then starts the daemon)?
fn systemd_unit_enabled() -> bool {
    std::process::Command::new("systemctl")
        .args(["--user", "--quiet", "is-enabled", "poe2-pricer.service"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_roundtrips_and_has_every_key() {
        let text = default_config_toml();
        let parsed: Config = toml::from_str(&text).unwrap();
        assert_eq!(parsed, Config::default());
        // Every key of the serialized default config appears in the file (no serde defaults
        // silently filling gaps).
        let ours: toml::Table = toml::from_str(&text).unwrap();
        let reference = toml::Table::try_from(Config::default()).unwrap();
        fn keys(t: &toml::Table, prefix: &str, out: &mut Vec<String>) {
            for (k, v) in t {
                let name = format!("{prefix}{k}");
                if let toml::Value::Table(sub) = v {
                    keys(sub, &format!("{name}."), out);
                } else {
                    out.push(name);
                }
            }
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        keys(&ours, "", &mut a);
        keys(&reference, "", &mut b);
        a.sort();
        b.sort();
        assert_eq!(a, b);
    }

    #[test]
    fn desktop_exec_quoting() {
        assert_eq!(desktop_exec_quote("poe2-pricer"), "poe2-pricer");
        assert_eq!(desktop_exec_quote("/usr/bin/poe2-pricer"), "/usr/bin/poe2-pricer");
        assert_eq!(desktop_exec_quote("/home/a b/poe2-pricer"), r#""/home/a b/poe2-pricer""#);
        assert_eq!(desktop_exec_quote("/x/$y\"%"), r#""/x/\\$y\\"%%""#);
        assert_eq!(desktop_exec_quote(r"/x\y"), r#""/x\\\\y""#);
    }

    #[test]
    fn quoting() {
        assert_eq!(shell_quote("/usr/bin/poe2-pricer"), "/usr/bin/poe2-pricer");
        assert_eq!(shell_quote("/home/a b/poe2-pricer"), "'/home/a b/poe2-pricer'");
        assert_eq!(shell_quote("/x/it's"), r"'/x/it'\''s'");
    }
}
