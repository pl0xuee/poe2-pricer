//! `poe2-pricer setup [--uninstall] [--dry-run] [--autostart]`: writes the Hyprland snippet
//! (binds, submap, and with `--autostart` a daemon start at login) and hooks it into the
//! Hyprland config, installs the app launcher entry and icon when no package did, and writes
//! a default `config.toml` if missing.
//!
//! Two config languages are supported (`hypr::Flavor`):
//! - Lua (Hyprland 0.57 and later): `~/.config/hypr/poe2-pricer.lua`, loaded by one
//!   `require("poe2-pricer")` line appended to `hyprland.lua`.
//! - hyprlang (Hyprland up to 0.56): `~/.config/hypr/poe2-pricer.conf`, loaded by one
//!   `source = ...` line appended to `hyprland.conf`.
//!
//! An existing `hyprland.lua` decides for Lua; otherwise the running Hyprland's version
//! (passed as `Options::flavor`), then an existing `hyprland.conf`; Lua by default.
//!
//! Planning (`plan`) is pure apart from reading files; `apply` performs and prints the
//! changes. All paths come from `SetupPaths`, so tests run against a temporary HOME.

use crate::config::{Config, Endpoints};
use crate::desktop::hypr::{self, Flavor};
use crate::desktop::ipc;
use crate::protocol::Command;
use anyhow::{Context, bail};
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// Suffix of the one-time backup of `hyprland.conf` / `hyprland.lua`.
pub const BACKUP_SUFFIX: &str = ".poe2-pricer.bak";

/// The line appended to `hyprland.lua` (loads `poe2-pricer.lua` from the same directory).
pub const REQUIRE_LINE: &str = "require(\"poe2-pricer\")";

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

/// One-time backup path of a Hyprland config file.
pub fn backup_of(path: &Path) -> PathBuf {
    let mut s = path.to_path_buf().into_os_string();
    s.push(BACKUP_SUFFIX);
    PathBuf::from(s)
}

fn tilde(home: &Path, p: &Path) -> String {
    match p.strip_prefix(home) {
        Ok(rel) if !home.as_os_str().is_empty() => format!("~/{}", rel.display()),
        _ => p.display().to_string(),
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Options {
    pub uninstall: bool,
    pub dry_run: bool,
    /// Also start the daemon at every Hyprland login. Off by default: poe2-pricer is started
    /// from the app launcher (`poe2-pricer app`) and stops when its window is closed.
    pub autostart: bool,
    /// Config language of the running Hyprland, when known. Used when no `hyprland.lua`
    /// exists.
    pub flavor: Option<Flavor>,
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
    /// Nothing to do / manual action needed; printed only.
    Notice(String),
}

/// Name of the launcher entry (`/usr/share/applications/` or `~/.local/share/applications/`).
pub const DESKTOP_FILE: &str = "poe2-pricer.desktop";
/// Name of the icon (`icons/hicolor/scalable/apps/` under a data dir).
pub const ICON_FILE: &str = "poe2-pricer.svg";
/// The icon, also installed by the PKGBUILDs from `assets/poe2-pricer.svg`.
pub const ICON_SVG: &str = include_str!("../../assets/poe2-pricer.svg");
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

/// Normalize a "MODS, KEY" hotkey or explain what's wrong.
fn hotkey(name: &str, value: &str) -> anyhow::Result<String> {
    match hypr::split_hotkey(value) {
        Some((mods, key)) => Ok(format!("{mods}, {key}")),
        None => {
            bail!("config key {name} = {value:?} is not in Hyprland \"MODS, KEY\" form (e.g. \"CTRL, D\")")
        }
    }
}

/// Contents of the Hyprland snippet (`poe2-pricer.conf` for hyprlang, `poe2-pricer.lua` for Lua).
///
/// The check/details binds pass their own hotkey with `--forward` so the daemon forwards
/// exactly the key that was pressed, even after the hotkeys in config.toml changed. While a
/// price card is shown the `poe2-pricer` submap is active: only its binds work then (Esc closes,
/// Enter or the details hotkey opens details, the check hotkey prices the next item).
pub fn snippet(
    cfg: &Config,
    exe: &str,
    config_display: &str,
    flavor: Flavor,
    autostart: bool,
) -> anyhow::Result<String> {
    let check = hotkey("hotkey_check", &cfg.hotkey_check)?;
    let details = hotkey("hotkey_details", &cfg.hotkey_details)?;
    let trigger = |what: &str, forward: Option<&str>| match forward {
        Some(hk) => format!("{exe} trigger {what} --forward {}", shell_quote(hk)),
        None => format!("{exe} trigger {what}"),
    };
    let check_cmd = trigger("check", Some(&check));
    let details_cmd = trigger("details", Some(&details));
    let close_cmd = trigger("close", None);
    let details_plain = trigger("details", None);
    let click_cmd = trigger("click", None);
    let daemon_cmd = format!("{exe} daemon");
    let mut s = String::new();
    match flavor {
        Flavor::Hyprlang => {
            s.push_str(&format!(
                "# Generated by `poe2-pricer setup`. Hotkeys come from {config_display};\n\
                 # re-run `poe2-pricer setup` after changing them. Remove with `poe2-pricer setup --uninstall`.\n\
                 bind = {check}, exec, {check_cmd}\n\
                 bind = {details}, exec, {details_cmd}\n\
                 # While the price card is open only these binds are active (your other Hyprland\n\
                 # binds pause until it closes): Esc closes it, Enter or {details} opens details,\n\
                 # a click outside the card closes it (the click still reaches the game).\n\
                 submap = poe2-pricer\n\
                 bind = , escape, exec, {close_cmd}\n\
                 bind = , return, exec, {details_plain}\n\
                 bind = {check}, exec, {check_cmd}\n\
                 bind = {details}, exec, {details_cmd}\n\
                 bindn = , mouse:272, exec, {click_cmd}\n\
                 bindn = , mouse:273, exec, {click_cmd}\n\
                 submap = reset\n\
                 # Details view: typed keys go to the card; clicks outside it close it.\n\
                 submap = poe2-pricer-details\n\
                 bind = {check}, exec, {check_cmd}\n\
                 bind = {details}, exec, {details_cmd}\n\
                 bindn = , mouse:272, exec, {click_cmd}\n\
                 bindn = , mouse:273, exec, {click_cmd}\n\
                 submap = reset\n"
            ));
            if autostart {
                s.push_str(&format!("exec-once = {daemon_cmd}\n"));
            }
        }
        Flavor::Lua => {
            let (check_keys, details_keys) = (lua_keys(&check), lua_keys(&details));
            let bind = |keys: &str, cmd: &str| {
                format!("hl.bind({}, hl.dsp.exec_cmd({}))", hypr::lua_str(keys), hypr::lua_str(cmd))
            };
            // Non-consuming: the click also reaches the window under the cursor.
            let click = |button: &str| {
                format!(
                    "hl.bind({}, hl.dsp.exec_cmd({}), {{ non_consuming = true }})",
                    hypr::lua_str(button),
                    hypr::lua_str(&click_cmd)
                )
            };
            s.push_str(&format!(
                "-- Generated by `poe2-pricer setup`. Hotkeys come from {config_display};\n\
                 -- re-run `poe2-pricer setup` after changing them. Remove with `poe2-pricer setup --uninstall`.\n\
                 {}\n\
                 {}\n\
                 -- While the price card is open only these binds are active (your other Hyprland\n\
                 -- binds pause until it closes): Esc closes it, Enter or {details} opens details,\n\
                 -- a click outside the card closes it (the click still reaches the game).\n\
                 hl.define_submap(\"poe2-pricer\", function()\n\
                 \x20   {}\n\
                 \x20   {}\n\
                 \x20   {}\n\
                 \x20   {}\n\
                 \x20   {}\n\
                 \x20   {}\n\
                 end)\n\
                 -- Details view: typed keys go to the card; clicks outside it close it.\n\
                 hl.define_submap(\"poe2-pricer-details\", function()\n\
                 \x20   {}\n\
                 \x20   {}\n\
                 \x20   {}\n\
                 \x20   {}\n\
                 end)\n",
                bind(&check_keys, &check_cmd),
                bind(&details_keys, &details_cmd),
                bind("escape", &close_cmd),
                bind("return", &details_plain),
                bind(&check_keys, &check_cmd),
                bind(&details_keys, &details_cmd),
                click("mouse:272"),
                click("mouse:273"),
                bind(&check_keys, &check_cmd),
                bind(&details_keys, &details_cmd),
                click("mouse:272"),
                click("mouse:273"),
            ));
            if autostart {
                s.push_str(&format!(
                    "hl.on(\"hyprland.start\", function()\n    hl.exec_cmd({})\nend)\n",
                    hypr::lua_str(&daemon_cmd)
                ));
            }
        }
    }
    Ok(s)
}

/// "CTRL ALT, D" -> "CTRL + ALT + D" (the key string of `hl.bind`).
fn lua_keys(hotkey: &str) -> String {
    let (mods, key) = hypr::split_hotkey(hotkey).unwrap_or_default();
    mods.split_whitespace().chain(std::iter::once(key.as_str())).collect::<Vec<_>>().join(" + ")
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

# Hyprland window class of the game (see `hyprctl activewindow` while the game is focused).
game_window_class = {class}
# Alternative match: the game is also detected when its window title is exactly this.
game_window_title = {title}

# First line of copied item text. Change for localized game clients.
item_header = {header}

# Stat filter minimum = rolled value x this.
roll_tolerance = {tol}
# Listings to include: "online", "securable" (instant buyout) or "any".
listing_status = {status}
# Display prices in "exalted", "divine" or "chaos".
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

# Hotkeys in Hyprland "MODS, KEY" form. Run `poe2-pricer setup` again after changing them.
hotkey_check = {hk_check}
hotkey_details = {hk_details}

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
        cur = q(&d.display_currency),
        thr = f(d.divine_threshold_exalted),
        restore = d.restore_clipboard,
        timeout = d.overlay_timeout_s,
        contact = q(&d.contact),
        hk_check = q(&d.hotkey_check),
        hk_details = q(&d.hotkey_details),
        trade_api = q(&e.trade_api),
        trade_site = q(&e.trade_site),
        ninja_api = q(&e.ninja_api),
        realm = q(&e.realm),
    )
}

/// Is `line` an active `source = <our snippet>` line?
pub fn is_our_source_line(line: &str, paths: &SetupPaths) -> bool {
    let t = line.trim();
    if t.starts_with('#') {
        return false;
    }
    let Some((key, value)) = t.split_once('=') else { return false };
    if key.trim() != "source" {
        return false;
    }
    // Hyprland comments start with '#' ("##" escapes a literal '#', not used in paths here).
    let value = value.split('#').next().unwrap_or("").trim();
    let value = value.trim_matches(|c| c == '"' || c == '\'');
    let resolved = if let Some(rest) = value.strip_prefix("~/") {
        paths.home.join(rest)
    } else if let Some(rest) = value.strip_prefix("$HOME/") {
        paths.home.join(rest)
    } else if Path::new(value).is_absolute() {
        PathBuf::from(value)
    } else {
        match paths.hyprland_conf.parent() {
            Some(dir) => dir.join(value),
            None => PathBuf::from(value),
        }
    };
    resolved == paths.snippet
}

fn read_opt(path: &Path) -> anyhow::Result<Option<String>> {
    match std::fs::read_to_string(path) {
        Ok(s) => Ok(Some(s)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
    }
}

/// Is `line` an active `require("poe2-pricer")` line (any quoting, optional parentheses)?
pub fn is_our_require_line(line: &str) -> bool {
    let code = line.split("--").next().unwrap_or("");
    let compact: String = code.chars().filter(|c| !c.is_whitespace()).collect();
    matches!(
        compact.trim_end_matches(';'),
        "require(\"poe2-pricer\")"
            | "require('poe2-pricer')"
            | "require\"poe2-pricer\""
            | "require'poe2-pricer'"
    )
}

/// The Hyprland config file and snippet of one flavor.
struct Target<'a> {
    main: &'a Path,
    snippet: &'a Path,
    /// Line that loads the snippet.
    line: String,
    /// "source" / "require", for messages.
    word: &'static str,
    flavor: Flavor,
}

impl<'a> Target<'a> {
    fn new(paths: &'a SetupPaths, flavor: Flavor) -> Self {
        match flavor {
            Flavor::Hyprlang => Target {
                main: &paths.hyprland_conf,
                snippet: &paths.snippet,
                line: format!("source = {}", paths.source_value()),
                word: "source",
                flavor,
            },
            Flavor::Lua => Target {
                main: &paths.hyprland_lua,
                snippet: &paths.snippet_lua,
                line: REQUIRE_LINE.to_string(),
                word: "require",
                flavor,
            },
        }
    }

    fn is_ours(&self, line: &str, paths: &SetupPaths) -> bool {
        match self.flavor {
            Flavor::Hyprlang => is_our_source_line(line, paths),
            Flavor::Lua => is_our_require_line(line),
        }
    }
}

/// Which config language to set up: an existing `hyprland.lua` means Lua, else the running
/// Hyprland's flavor, else an existing `hyprland.conf` means hyprlang; Lua by default
/// (Hyprland 0.57 and later only read `hyprland.lua`).
pub fn choose_flavor(paths: &SetupPaths, hint: Option<Flavor>) -> Flavor {
    if paths.hyprland_lua.exists() {
        Flavor::Lua
    } else if let Some(f) = hint {
        f
    } else if paths.hyprland_conf.exists() {
        Flavor::Hyprlang
    } else {
        Flavor::Lua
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

/// Work out what install/uninstall would change. `program` is the executable for exec lines
/// and the launcher entry (unquoted, see `exec_program`).
pub fn plan(paths: &SetupPaths, opts: Options, program: &str) -> anyhow::Result<Vec<Change>> {
    let mut changes = Vec::new();
    let t = |p: &Path| tilde(&paths.home, p);
    let exe = &shell_quote(program);

    if opts.uninstall {
        // Undo both flavors: a config may have been migrated since the install.
        let mut any_main = false;
        for flavor in [Flavor::Hyprlang, Flavor::Lua] {
            let target = Target::new(paths, flavor);
            let Some(text) = read_opt(target.main)? else { continue };
            any_main = true;
            if text.lines().any(|l| target.is_ours(l, paths)) {
                let kept: Vec<&str> =
                    text.split_inclusive('\n').filter(|l| !target.is_ours(l, paths)).collect();
                if !backup_of(target.main).exists() {
                    changes
                        .push(Change::Backup { from: target.main.to_path_buf(), to: backup_of(target.main) });
                }
                changes.push(Change::Write {
                    path: target.main.to_path_buf(),
                    contents: kept.concat(),
                    created: false,
                    summary: format!("remove `{}`", target.line),
                });
            } else {
                changes.push(Change::Notice(format!(
                    "{} has no poe2-pricer {} line",
                    t(target.main),
                    target.word
                )));
            }
        }
        if !any_main {
            changes.push(Change::Notice(format!("{} not found", t(&paths.hyprland_conf))));
        }
        let snippets: Vec<&PathBuf> =
            [&paths.snippet, &paths.snippet_lua].into_iter().filter(|p| p.exists()).collect();
        if snippets.is_empty() {
            changes.push(Change::Notice(format!("{} already removed", t(&paths.snippet))));
        }
        for p in snippets {
            changes.push(Change::Remove { path: p.clone() });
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

    // Install. Hotkeys come from the existing config (or defaults).
    let flavor = choose_flavor(paths, opts.flavor);
    let target = Target::new(paths, flavor);
    if flavor == Flavor::Lua && !paths.hyprland_lua.exists() && paths.hyprland_conf.exists() {
        changes.push(Change::Notice(format!(
            "Hyprland 0.57 and later read {} instead of {}; setting up poe2-pricer.lua",
            t(&paths.hyprland_lua),
            t(&paths.hyprland_conf)
        )));
    }
    let cfg = Config::load_from(&paths.config_file)?;
    let autostart = opts.autostart;
    let snip = snippet(&cfg, exe, &t(&paths.config_file), flavor, autostart)?;
    match read_opt(target.snippet)? {
        Some(old) if old == snip => {
            changes.push(Change::Notice(format!("{} is up to date", t(target.snippet))))
        }
        old => changes.push(Change::Write {
            path: target.snippet.to_path_buf(),
            contents: snip,
            created: old.is_none(),
            summary: if autostart {
                "Hyprland binds, submap and autostart".into()
            } else {
                "Hyprland binds and submap (no autostart)".into()
            },
        }),
    }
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

    let line = &target.line;
    let snippet_name = target.snippet.file_name().map(|n| n.to_string_lossy()).unwrap_or_default();
    match read_opt(target.main)? {
        None => changes.push(Change::Notice(format!(
            "{} not found; add this line to your Hyprland config yourself:\n    {line}",
            t(target.main)
        ))),
        Some(text) if text.lines().any(|l| target.is_ours(l, paths)) => changes
            .push(Change::Notice(format!("{} already {}s {snippet_name}", t(target.main), target.word))),
        Some(mut text) => {
            if !backup_of(target.main).exists() {
                changes.push(Change::Backup { from: target.main.to_path_buf(), to: backup_of(target.main) });
            }
            if !text.is_empty() && !text.ends_with('\n') {
                text.push('\n');
            }
            text.push_str(line);
            text.push('\n');
            changes.push(Change::Write {
                path: target.main.to_path_buf(),
                contents: text,
                created: false,
                summary: format!("append `{line}`"),
            });
        }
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
    Ok(changes)
}

/// Write via a temp file + rename in the target's directory. Symlinks are resolved first so
/// dotfile-manager links stay intact; existing permissions are kept.
fn write_file(path: &Path, contents: &str) -> anyhow::Result<()> {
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

/// Print and (unless `dry_run`) perform the changes.
pub fn apply(
    changes: &[Change],
    paths: &SetupPaths,
    dry_run: bool,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let t = |p: &Path| tilde(&paths.home, p);
    let would = if dry_run { "[dry-run] would " } else { "" };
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
            Change::Notice(msg) => writeln!(out, "{msg}")?,
        }
    }
    Ok(())
}

/// The running Hyprland, if any.
fn running_hyprland() -> Option<hypr::Hypr> {
    hypr::Hypr::from_env().ok().filter(|h| h.socket_path().exists())
}

/// Config language of the running Hyprland, from its version (None when unknown).
async fn running_flavor(h: &hypr::Hypr) -> Option<Flavor> {
    let reply = h.request("j/version").await.ok()?;
    hypr::parse_version(&reply).map(hypr::flavor_for_version)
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

/// After writing: reload Hyprland; with `--autostart` also start the daemon if none answers.
async fn activate(
    h: Option<&hypr::Hypr>,
    opts: Options,
    exe: &str,
    out: &mut dyn Write,
) -> anyhow::Result<()> {
    let Some(h) = h else {
        writeln!(out, "Hyprland is not running here; the changes apply at the next login.")?;
        return Ok(());
    };
    if opts.dry_run {
        writeln!(out, "[dry-run] would reload Hyprland")?;
    } else {
        match h.reload().await {
            Ok(()) => writeln!(out, "reloaded Hyprland")?,
            Err(e) => writeln!(out, "could not reload Hyprland ({e}); run `hyprctl reload`")?,
        }
    }
    // A daemon that is busy (timeout) or answers oddly still owns the socket.
    let reply = ipc::send(&ipc::socket_path(), &Command::Ping, Duration::from_secs(1)).await;
    let running = ipc::ping_means_running(&reply);
    if opts.uninstall {
        if running {
            writeln!(out, "poe2-pricer is still running; quit it (or run `{exe} trigger quit`).")?;
        }
        return Ok(());
    }
    if running {
        writeln!(out, "poe2-pricer is already running")?;
    } else if !opts.autostart {
        // Started from the launcher only.
    } else if opts.dry_run {
        writeln!(out, "[dry-run] would start the daemon: {exe} daemon")?;
    } else {
        match h.exec(&format!("{exe} daemon")).await {
            Ok(()) => writeln!(out, "started the daemon ({exe} daemon)")?,
            Err(e) => writeln!(out, "could not start the daemon ({e}); run `{exe} daemon`")?,
        }
    }
    Ok(())
}

/// `poe2-pricer setup`.
pub async fn run(mut opts: Options) -> anyhow::Result<()> {
    let paths = SetupPaths::from_env()?;
    let program = exec_program();
    let exe = shell_quote(&program);
    let mut out = std::io::stdout();
    let h = running_hyprland();
    if let Some(h) = &h {
        opts.flavor = running_flavor(h).await;
    }
    let unit = !opts.uninstall && systemd_unit_enabled();
    if unit && opts.autostart {
        writeln!(
            out,
            "poe2-pricer.service is enabled in systemd and starts the daemon already; leaving the Hyprland autostart out"
        )?;
        opts.autostart = false;
    }
    let changes = plan(&paths, opts, &program)?;
    apply(&changes, &paths, opts.dry_run, &mut out)?;
    activate(h.as_ref(), opts, &exe, &mut out).await?;
    if unit {
        writeln!(
            out,
            "Note: poe2-pricer.service is enabled, so poe2-pricer starts at every login. To start it only \
             from the app launcher, run: systemctl --user disable --now poe2-pricer.service"
        )?;
    }
    if !opts.uninstall && !opts.dry_run {
        let cfg = Config::load_from(&paths.config_file).unwrap_or_default();
        let start = if opts.autostart {
            "poe2-pricer now starts with Hyprland.".to_string()
        } else {
            "Start poe2-pricer from your app launcher (or run `poe2-pricer app`); closing its window stops it."
                .to_string()
        };
        writeln!(
            out,
            "Done. {start} Then hover an item in Path of Exile 2 and press {} to price it ({} for details).",
            cfg.hotkey_check, cfg.hotkey_details
        )?;
    }
    Ok(())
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

    #[test]
    fn bad_hotkey_is_rejected() {
        let cfg = Config { hotkey_check: "CTRL D".into(), ..Config::default() };
        for flavor in [Flavor::Hyprlang, Flavor::Lua] {
            let err = snippet(&cfg, "poe2-pricer", "cfg", flavor, true).unwrap_err().to_string();
            assert!(err.contains("hotkey_check"), "{err}");
        }
    }

    #[test]
    fn lua_key_strings() {
        assert_eq!(lua_keys("CTRL, D"), "CTRL + D");
        assert_eq!(lua_keys("CTRL ALT, D"), "CTRL + ALT + D");
        assert_eq!(lua_keys(", F5"), "F5");
    }

    #[test]
    fn require_line_detection() {
        assert!(is_our_require_line("require(\"poe2-pricer\")"));
        assert!(is_our_require_line("  require 'poe2-pricer' ; -- price checker"));
        assert!(is_our_require_line("require( \"poe2-pricer\" )"));
        assert!(!is_our_require_line("-- require(\"poe2-pricer\")"));
        assert!(!is_our_require_line("require(\"other\")"));
        assert!(!is_our_require_line("local x = require(\"poe2-pricer\")"));
    }

    #[test]
    fn flavor_choice() {
        let home = tempfile::tempdir().unwrap();
        let p = SetupPaths::new(home.path(), &home.path().join(".config"));
        // Nothing known: Lua (current Hyprland).
        assert_eq!(choose_flavor(&p, None), Flavor::Lua);
        assert_eq!(choose_flavor(&p, Some(Flavor::Hyprlang)), Flavor::Hyprlang);
        std::fs::create_dir_all(p.hyprland_conf.parent().unwrap()).unwrap();
        std::fs::write(&p.hyprland_conf, "").unwrap();
        assert_eq!(choose_flavor(&p, None), Flavor::Hyprlang);
        // A 0.57+ Hyprland ignores the leftover hyprland.conf.
        assert_eq!(choose_flavor(&p, Some(Flavor::Lua)), Flavor::Lua);
        std::fs::write(&p.hyprland_lua, "").unwrap();
        assert_eq!(choose_flavor(&p, None), Flavor::Lua);
        assert_eq!(choose_flavor(&p, Some(Flavor::Hyprlang)), Flavor::Lua);
    }

    #[test]
    fn source_line_detection() {
        let p = SetupPaths::new(Path::new("/home/u"), Path::new("/home/u/.config"));
        assert!(is_our_source_line("source = ~/.config/hypr/poe2-pricer.conf", &p));
        assert!(is_our_source_line("  source=~/.config/hypr/poe2-pricer.conf  # price checker", &p));
        assert!(is_our_source_line("source = /home/u/.config/hypr/poe2-pricer.conf", &p));
        assert!(is_our_source_line("source = $HOME/.config/hypr/poe2-pricer.conf", &p));
        assert!(is_our_source_line("source = poe2-pricer.conf", &p));
        assert!(!is_our_source_line("# source = ~/.config/hypr/poe2-pricer.conf", &p));
        assert!(!is_our_source_line("source = ~/.config/hypr/other.conf", &p));
        assert!(!is_our_source_line("sourcex = ~/.config/hypr/poe2-pricer.conf", &p));
        assert!(!is_our_source_line("exec-once = poe2-pricer daemon", &p));
    }
}
