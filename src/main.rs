//! CLI entry point.
//!
//! Subcommands: parse, check, app, daemon, trigger, gui, setup, doctor.
//! Exit codes: 0 ok, 1 error, 2 no item (input is not a Path of Exile 2 item).

use clap::{Parser, Subcommand, ValueEnum};
use poe2_pricer::config::Config;
use poe2_pricer::desktop::backend::{Backend, Mode};
use poe2_pricer::desktop::{daemon, doctor, ipc, report, setup};
use poe2_pricer::keycombo::KeyCombo;
use poe2_pricer::parser::ParseError;
use poe2_pricer::pricing::Engine;
use poe2_pricer::protocol::Command;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(name = "poe2-pricer", version, about = "Path of Exile 2 price checker for Linux desktops")]
struct Cli {
    #[command(subcommand)]
    command: Cmd,
}

#[derive(Subcommand, Debug)]
enum Cmd {
    /// Parse copied item text and print it as JSON (with trade stat ids).
    Parse {
        /// File with the item text; reads stdin when omitted or "-".
        file: Option<PathBuf>,
    },
    /// Price copied item text and print the result.
    Check {
        /// File with the item text; reads stdin when omitted or "-".
        file: Option<PathBuf>,
        /// Print item, query plan and result as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Start poe2-pricer with a window (what the desktop launcher runs). The hotkeys work
    /// while it runs; closing the window stops it. Launched again, it shows the window.
    App,
    /// Run the background daemon without a window (hotkeys, clipboard, overlay).
    Daemon {
        /// Don't show the overlay; log results instead.
        #[arg(long)]
        no_gui: bool,
    },
    /// Send a command to the running daemon (used by the hotkey binds).
    Trigger {
        action: TriggerAction,
        /// With `check`: price the item text in FILE instead of copying from the game.
        #[arg(long, value_name = "FILE")]
        text: Option<PathBuf>,
        /// With `check`/`details`: the "MODS, KEY" hotkey that ran this trigger. It is sent
        /// on to the focused window when that is not the game (the binds written by
        /// `poe2-pricer setup` pass it). Without it nothing is passed on.
        #[arg(long, value_name = "HOTKEY")]
        forward: Option<String>,
    },
    /// Fallback window: paste item text and press Check (no desktop setup needed).
    Gui,
    /// Set up the desktop's hotkey binds, the app launcher entry and the default config.
    Setup {
        /// Remove the binds, launcher entry and autostart (keeps config.toml).
        #[arg(long)]
        uninstall: bool,
        /// Print every change without writing anything.
        #[arg(long)]
        dry_run: bool,
        /// Also start the daemon at every Hyprland or sway login (off by default: start
        /// poe2-pricer from the app launcher instead).
        #[arg(long, conflicts_with = "no_autostart")]
        autostart: bool,
        /// Also bind the hotkeys in the sway, GNOME or XFCE settings. They then take the keys
        /// in every app, so both need Alt or Super; the default Ctrl+D has neither. Set e.g.
        /// "Ctrl+Alt+D" and "Ctrl+Alt+Shift+D" in config.toml first.
        #[arg(long)]
        desktop_binds: bool,
        /// No autostart at login (the default; kept for older scripts).
        #[arg(long, hide = true)]
        no_autostart: bool,
    },
    /// Check the desktop, the config, the hotkey binds, the daemon, the game window and the
    /// price APIs.
    Doctor,
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum TriggerAction {
    Check,
    Details,
    Close,
    /// Close the overlay if the pointer is not over it (bound to mouse clicks by `setup`).
    Click,
    /// Bring the `poe2-pricer app` window to the front.
    Show,
    /// Stop the running poe2-pricer.
    Quit,
    Ping,
}

const EXIT_ERROR: u8 = 1;
const EXIT_NO_ITEM: u8 = 2;

fn main() -> ExitCode {
    init_tracing();
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("poe2-pricer: {e:#}");
            ExitCode::from(EXIT_ERROR)
        }
    }
}

fn init_tracing() {
    use tracing_subscriber::EnvFilter;
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_writer(std::io::stderr).try_init();
}

fn run(cli: Cli) -> anyhow::Result<ExitCode> {
    match cli.command {
        Cmd::Parse { file } => {
            let text = read_input(file.as_deref())?;
            let cfg = Config::load()?;
            let header = cfg.item_header.clone();
            // Text that is no item at all fails without loading trade data.
            if let Err(e @ ParseError::NotAnItem) = poe2_pricer::parser::parse_item(&text) {
                return Ok(parse_failed(&e, &header));
            }
            current_thread()?.block_on(async {
                let engine = Engine::new(cfg).await?;
                match engine.parse(&text) {
                    Ok(item) => {
                        println!("{}", serde_json::to_string_pretty(&item)?);
                        Ok(ExitCode::SUCCESS)
                    }
                    Err(e) => Ok(parse_failed(&e, &header)),
                }
            })
        }
        Cmd::Check { file, json } => {
            let text = read_input(file.as_deref())?;
            let cfg = Config::load()?;
            current_thread()?.block_on(check(cfg, &text, json))
        }
        Cmd::App => app(),
        Cmd::Daemon { no_gui } => {
            let cfg = Config::load()?;
            daemon::run(cfg, !no_gui)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Gui => {
            let cfg = Config::load()?;
            daemon::run_window(cfg)?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Trigger { action, text, forward } => trigger(action, text.as_deref(), forward),
        Cmd::Setup { uninstall, dry_run, autostart, no_autostart: _, desktop_binds } => {
            let opts = setup::Options { uninstall, dry_run, autostart, flavor: None, desktop_binds };
            current_thread()?.block_on(setup::run(opts))?;
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Doctor => {
            let ok = current_thread()?.block_on(doctor::run(&mut std::io::stdout()))?;
            Ok(if ok { ExitCode::SUCCESS } else { ExitCode::from(EXIT_ERROR) })
        }
    }
}

/// `poe2-pricer app`. Started from the launcher there is no terminal, so failures are also
/// shown as a desktop notification.
fn app() -> anyhow::Result<ExitCode> {
    let cfg = match app_config() {
        Ok(Some(cfg)) => cfg,
        Ok(None) => return Ok(ExitCode::SUCCESS),
        Err(e) => {
            notify(&format!("could not start: {e:#}"));
            return Err(e);
        }
    };
    match daemon::run_app(cfg) {
        Ok(daemon::AppOutcome::Ran) => Ok(ExitCode::SUCCESS),
        Ok(daemon::AppOutcome::ShowedRunning) => {
            eprintln!("poe2-pricer is already running; showed its window");
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            notify(&format!("could not start: {e:#}"));
            Err(e)
        }
    }
}

/// The config for `poe2-pricer app`. When config.toml is invalid a window shows the error
/// until the file is fixed (None: the user quit there); without a display the error is
/// returned.
fn app_config() -> anyhow::Result<Option<Config>> {
    let e = match Config::load() {
        Ok(cfg) => return Ok(Some(cfg)),
        Err(e) => e,
    };
    #[cfg(feature = "gui")]
    match poe2_pricer::ui::run_config_error(&Config::path(), &format!("{e:#}")) {
        Ok(cfg) => return Ok(cfg),
        Err(gtk) => tracing::warn!("cannot show the config error window: {gtk:#}"),
    }
    Err(e)
}

/// The xdg-activation token a launcher passed to this process, if any.
fn activation_token() -> Option<String> {
    std::env::var("XDG_ACTIVATION_TOKEN").ok().filter(|t| !t.is_empty())
}

fn current_thread() -> anyhow::Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_current_thread().enable_all().build()?)
}

fn read_input(file: Option<&Path>) -> anyhow::Result<String> {
    use anyhow::Context;
    match file {
        Some(p) if p != Path::new("-") => {
            std::fs::read_to_string(p).with_context(|| format!("reading {}", p.display()))
        }
        _ => {
            let mut s = String::new();
            std::io::stdin().read_to_string(&mut s).context("reading stdin")?;
            Ok(s)
        }
    }
}

/// Report a parse failure of file/stdin input. The message does not mention the clipboard:
/// the text did not come from there.
fn parse_failed(e: &ParseError, item_header: &str) -> ExitCode {
    match e {
        ParseError::NotAnItem => {
            eprintln!("poe2-pricer: {}", daemon::not_an_item_message(item_header));
            ExitCode::from(EXIT_NO_ITEM)
        }
        ParseError::Unsupported(_) => {
            eprintln!("poe2-pricer: {e}");
            ExitCode::from(EXIT_ERROR)
        }
    }
}

async fn check(cfg: Config, text: &str, json: bool) -> anyhow::Result<ExitCode> {
    let header = cfg.item_header.clone();
    if let Err(e @ ParseError::NotAnItem) = poe2_pricer::parser::parse_item(text) {
        return Ok(parse_failed(&e, &header));
    }
    let engine = Engine::new(cfg).await?;
    let item = match engine.parse(text) {
        Ok(i) => i,
        Err(e) => return Ok(parse_failed(&e, &header)),
    };
    let plan = engine.plan(&item);
    let result = match engine.price(&item, &plan).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("poe2-pricer: {}: {e}", item.label());
            return Ok(ExitCode::from(EXIT_ERROR));
        }
    };
    if json {
        let v = serde_json::json!({ "item": item, "plan": plan, "result": result });
        println!("{}", serde_json::to_string_pretty(&v)?);
    } else {
        print!("{}", report::render_check(&item, &result, report::now_unix()));
    }
    Ok(ExitCode::SUCCESS)
}

fn trigger(action: TriggerAction, text: Option<&Path>, forward: Option<String>) -> anyhow::Result<ExitCode> {
    if let Some(hk) = &forward {
        if !matches!(action, TriggerAction::Check | TriggerAction::Details) {
            anyhow::bail!("--forward can only be used with `trigger check` or `trigger details`");
        }
        if let Err(e) = hk.parse::<KeyCombo>() {
            anyhow::bail!(
                "--forward {hk:?} is not a hotkey ({e}); use the \"MODS, KEY\" form, e.g. \"CTRL, D\""
            );
        }
    }
    let cmd = match (action, text) {
        (TriggerAction::Check, Some(_)) if forward.is_some() => {
            anyhow::bail!("--text and --forward cannot be combined")
        }
        (TriggerAction::Check, Some(p)) => Command::CheckText { text: read_input(Some(p))? },
        (_, Some(_)) => anyhow::bail!("--text can only be used with `trigger check`"),
        (TriggerAction::Check, None) => Command::Check { forward: forward.clone() },
        (TriggerAction::Details, None) => Command::Details { forward: forward.clone() },
        (TriggerAction::Close, None) => Command::Close,
        (TriggerAction::Click, None) => Command::Click,
        (TriggerAction::Show, None) => Command::Show { token: activation_token() },
        (TriggerAction::Quit, None) => Command::Quit,
        (TriggerAction::Ping, None) => Command::Ping,
    };
    let rt = current_thread()?;
    match rt.block_on(ipc::trigger(&cmd)) {
        Ok(reply) if reply.ok => {
            if let Some(m) = reply.message.filter(|_| action == TriggerAction::Ping) {
                println!("{m}");
            }
            Ok(ExitCode::SUCCESS)
        }
        Ok(reply) => {
            let code = if reply.not_an_item { EXIT_NO_ITEM } else { EXIT_ERROR };
            eprintln!("poe2-pricer: {}", reply.message.unwrap_or_else(|| "daemon reported an error".into()));
            Ok(ExitCode::from(code))
        }
        Err(e) => {
            let cfg = Config::load().unwrap_or_default();
            if let ipc::IpcError::NotRunning { .. } = e
                && let Some(b) = rt.block_on(daemon::session_backend(&cfg))
            {
                // The card's key mode may still be active from a daemon that died; leave it so
                // Esc/Enter and the user's binds work again.
                let _ = rt.block_on(b.modal.set(Mode::Off));
                // Without a daemon the hotkey must still reach other windows (Ctrl+D in a
                // terminal or browser); only complain when it was pressed in the game.
                if let Some(hk) = forward.as_deref()
                    && rt.block_on(forward_unless_game(&b, &cfg, hk))
                {
                    return Ok(ExitCode::from(EXIT_ERROR));
                }
                // Only the hotkey actions need a notification; `show`/`quit`/`ping` run from a
                // terminal or script.
                if matches!(action, TriggerAction::Check | TriggerAction::Details) {
                    notify("poe2-pricer is not running — start it from the app launcher");
                }
            }
            eprintln!("poe2-pricer: {e}");
            Ok(ExitCode::from(EXIT_ERROR))
        }
    }
}

/// Send `hotkey` on to the focused window unless it is the game. True when forwarded.
async fn forward_unless_game(b: &Backend, cfg: &Config, hotkey: &str) -> bool {
    let Ok(combo) = hotkey.parse::<KeyCombo>() else { return false };
    if !b.caps.can_forward {
        return false;
    }
    match b.focus.focused().await {
        Ok(Some(w)) if !w.is_game(cfg) => b.keys.send(&combo, &w.id).await.is_ok(),
        _ => false,
    }
}

/// Desktop notification via notify-send; silently ignored when it is missing.
fn notify(message: &str) {
    let _ = std::process::Command::new("notify-send")
        .arg("poe2-pricer")
        .arg(message)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}
