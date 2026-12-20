//! `poe2-pricer doctor`: check the config, the hotkey binds and the daemon, one line each.

use crate::config::Config;
use crate::desktop::backend::DesktopKind;
use crate::desktop::ipc;
use crate::desktop::setup::{self, SetupPaths, SetupState};
use crate::protocol::Command;
use std::io::Write;
use std::path::Path;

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
pub fn check_binds(state: &SetupState) -> Check {
    match state {
        SetupState::Current => Check::new("binds", Status::Ok, "installed"),
        SetupState::Missing => Check::new("binds", Status::Fail, "not installed: run `poe2-pricer setup`"),
        SetupState::Outdated => Check::new("binds", Status::Warn, "out of date: run `poe2-pricer setup`"),
        SetupState::Unsupported(why) => Check::new("binds", Status::Warn, why.clone()),
    }
}

/// Write the checks, one per line.
pub fn render(checks: &[Check], out: &mut dyn Write) -> std::io::Result<()> {
    for c in checks {
        let status = match c.status {
            Status::Ok => "ok",
            Status::Warn => "warning",
            Status::Fail => "FAILED",
        };
        writeln!(out, "{:<8} {:<8} {}", c.name, status, c.message)?;
    }
    Ok(())
}

/// The desktop to check: the configured backend, else Hyprland when it is running.
fn desktop(cfg: &Config) -> DesktopKind {
    cfg.backend_kind().unwrap_or(if std::env::var_os("HYPRLAND_INSTANCE_SIGNATURE").is_some() {
        DesktopKind::Hyprland
    } else {
        DesktopKind::Unknown
    })
}

/// Run every check and print the report. Returns false when a check failed.
pub async fn run(out: &mut dyn Write) -> anyhow::Result<bool> {
    let path = Config::path();
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => Some(t),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(e) => anyhow::bail!("reading {}: {e}", path.display()),
    };
    let (mut checks, cfg) = check_config(&path, text.as_deref());

    let paths = SetupPaths::from_env()?;
    checks.push(check_binds(&setup::setup_state(&paths, &cfg, desktop(&cfg))));

    let ping = ipc::send(&ipc::socket_path(), &Command::Ping, ipc::PROBE_TIMEOUT).await;
    checks.push(match ping {
        Ok(reply) => Check::new("daemon", Status::Ok, reply.message.unwrap_or_else(|| "running".into())),
        Err(_) if !ipc::ping_means_running(&ping) => Check::new("daemon", Status::Warn, "not running"),
        Err(e) => Check::new("daemon", Status::Fail, format!("not answering: {e}")),
    });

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
        assert_eq!(rendered(&checks), "config   ok       /c/config.toml not found, using defaults\n");

        let (checks, cfg) = check_config(path, Some("league = \"Standard\"\nfoo = 1\n"));
        assert_eq!(cfg.league, "Standard");
        assert_eq!(
            rendered(&checks),
            "config   ok       /c/config.toml\nconfig   warning  unknown key foo (ignored)\n"
        );

        let (checks, _) = check_config(path, Some("listing_status = \"nope\""));
        assert_eq!(checks.len(), 1);
        assert_eq!(checks[0].status, Status::Fail);
    }

    #[test]
    fn bind_checks() {
        assert_eq!(check_binds(&SetupState::Current).status, Status::Ok);
        assert_eq!(check_binds(&SetupState::Missing).status, Status::Fail);
        assert_eq!(check_binds(&SetupState::Outdated).status, Status::Warn);
        let c = check_binds(&SetupState::Unsupported("setup does not support GNOME".into()));
        assert_eq!(rendered(&[c]), "binds    warning  setup does not support GNOME\n");
    }
}
