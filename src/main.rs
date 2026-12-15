//! CLI entry point (owner: desktop agent).
//!
//! Subcommands: parse, check, daemon, trigger, gui, setup.
//! Exit codes: 0 ok, 1 error, 2 no item (input is not a Path of Exile 2 item).

use clap::{Parser, Subcommand, ValueEnum};
use poe_pc::config::Config;
use poe_pc::desktop::{daemon, hypr, ipc, report, setup};
use poe_pc::parser::ParseError;
use poe_pc::pricing::Engine;
use poe_pc::protocol::Command;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

#[derive(Parser, Debug)]
#[command(name = "poe-pc", version, about = "Path of Exile 2 price checker for Hyprland")]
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
    /// Run the background daemon (hotkeys, clipboard, overlay).
    Daemon {
        /// Don't show the overlay; log results instead.
        #[arg(long)]
        no_gui: bool,
    },
    /// Send a command to the running daemon (used by the Hyprland binds).
    Trigger {
        action: TriggerAction,
        /// With `check`: price the item text in FILE instead of copying from the game.
        #[arg(long, value_name = "FILE")]
        text: Option<PathBuf>,
    },
    /// Fallback window: paste item text and press Check (no Hyprland needed).
    Gui,
    /// Install the Hyprland binds, autostart and default config.
    Setup {
        /// Remove the Hyprland binds and autostart (keeps config.toml).
        #[arg(long)]
        uninstall: bool,
        /// Print every change without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(ValueEnum, Clone, Copy, Debug, PartialEq, Eq)]
enum TriggerAction {
    Check,
    Details,
    Close,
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
            eprintln!("poe-pc: {e:#}");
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
            current_thread()?.block_on(async {
                let engine = Engine::new(cfg).await?;
                match engine.parse(&text) {
                    Ok(item) => {
                        println!("{}", serde_json::to_string_pretty(&item)?);
                        Ok(ExitCode::SUCCESS)
                    }
                    Err(e) => Ok(parse_failed(&e)),
                }
            })
        }
        Cmd::Check { file, json } => {
            let text = read_input(file.as_deref())?;
            let cfg = Config::load()?;
            current_thread()?.block_on(check(cfg, &text, json))
        }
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
        Cmd::Trigger { action, text } => trigger(action, text.as_deref()),
        Cmd::Setup { uninstall, dry_run } => {
            current_thread()?.block_on(setup::run(setup::Options { uninstall, dry_run }))?;
            Ok(ExitCode::SUCCESS)
        }
    }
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

fn parse_failed(e: &ParseError) -> ExitCode {
    eprintln!("poe-pc: {e}");
    match e {
        ParseError::NotAnItem => ExitCode::from(EXIT_NO_ITEM),
        ParseError::Unsupported(_) => ExitCode::from(EXIT_ERROR),
    }
}

async fn check(cfg: Config, text: &str, json: bool) -> anyhow::Result<ExitCode> {
    let engine = Engine::new(cfg).await?;
    let item = match engine.parse(text) {
        Ok(i) => i,
        Err(e) => return Ok(parse_failed(&e)),
    };
    let plan = engine.plan(&item);
    let result = match engine.price(&item, &plan).await {
        Ok(r) => r,
        Err(e) => {
            eprintln!("poe-pc: {}: {e}", item.label());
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

fn trigger(action: TriggerAction, text: Option<&Path>) -> anyhow::Result<ExitCode> {
    let cmd = match (action, text) {
        (TriggerAction::Check, Some(p)) => Command::CheckText { text: read_input(Some(p))? },
        (_, Some(_)) => anyhow::bail!("--text can only be used with `trigger check`"),
        (TriggerAction::Check, None) => Command::Check,
        (TriggerAction::Details, None) => Command::Details,
        (TriggerAction::Close, None) => Command::Close,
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
            eprintln!("poe-pc: {}", reply.message.unwrap_or_else(|| "daemon reported an error".into()));
            Ok(ExitCode::from(EXIT_ERROR))
        }
        Err(e) => {
            eprintln!("poe-pc: {e}");
            if let ipc::IpcError::NotRunning { .. } = e {
                notify("daemon not running — start it with: poe-pc daemon");
                // The overlay submap may still be active from a daemon that died; leave it so
                // Esc/Enter work again.
                if let Ok(h) = hypr::Hypr::from_env() {
                    let _ = rt.block_on(h.submap("reset"));
                }
            }
            Ok(ExitCode::from(EXIT_ERROR))
        }
    }
}

/// Desktop notification via notify-send; silently ignored when it is missing.
fn notify(message: &str) {
    let _ = std::process::Command::new("notify-send")
        .arg("poe-pc")
        .arg(message)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status();
}
