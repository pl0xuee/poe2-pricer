//! The `poe2-pricer` binary: trigger (against a fake daemon socket), setup --dry-run, argument errors.
//! Every run gets a private XDG_RUNTIME_DIR/HOME, no Hyprland signature and a PATH without
//! notify-send, so nothing touches the real desktop.

use poe2_pricer::desktop::ipc::{IpcServer, Request};
use poe2_pricer::protocol::{Command, Reply};
use std::path::Path;
use std::process::Output;
use tokio::sync::mpsc;

const BIN: &str = env!("CARGO_BIN_EXE_poe2-pricer");

fn cmd(runtime: &Path, home: &Path) -> tokio::process::Command {
    let mut c = tokio::process::Command::new(BIN);
    c.env_clear()
        .env("XDG_RUNTIME_DIR", runtime)
        .env("HOME", home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        // No packaged launcher entry is seen, wherever the tests run.
        .env("XDG_DATA_DIRS", home.join("no-share"))
        .env("PATH", home.join("no-bin"))
        .env("RUST_LOG", "warn");
    // Keep a non-standard library path (e.g. GTK installed in a local prefix) so the binary loads.
    if let Some(p) = std::env::var_os("LD_LIBRARY_PATH") {
        c.env("LD_LIBRARY_PATH", p);
    }
    c
}

async fn run(c: &mut tokio::process::Command) -> Output {
    c.output().await.unwrap()
}

fn text(b: &[u8]) -> String {
    String::from_utf8_lossy(b).into_owned()
}

/// Fake daemon: records commands, answers like the real core.
fn fake_core(mut rx: mpsc::Receiver<Request>) -> mpsc::UnboundedReceiver<Command> {
    let (seen_tx, seen_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Some((c, reply)) = rx.recv().await {
            let r = match &c {
                Command::CheckText { text } if text.trim().is_empty() => {
                    Reply { ok: false, message: Some("pricing failed".into()), not_an_item: false }
                }
                Command::CheckText { text } if !text.starts_with("Item Class:") => {
                    Reply { ok: false, message: Some("not an item".into()), not_an_item: true }
                }
                _ => Reply { ok: true, message: None, not_an_item: false },
            };
            let _ = seen_tx.send(c);
            let _ = reply.send(r);
        }
    });
    seen_rx
}

#[tokio::test]
async fn trigger_talks_to_daemon() {
    let rt = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let server = IpcServer::bind(&rt.path().join("poe2-pricer.sock")).await.unwrap();
    let (tx, rx) = mpsc::channel(8);
    let mut seen = fake_core(rx);
    tokio::spawn(async move { server.serve(tx).await });

    // Ping is answered by the socket server itself (works while the core is busy).
    let out = run(cmd(rt.path(), home.path()).args(["trigger", "ping"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), format!("{}\n", poe2_pricer::desktop::ipc::ping_reply().message.unwrap()));

    for (arg, expect) in [
        ("check", Command::Check { forward: None }),
        ("details", Command::Details { forward: None }),
        ("close", Command::Close),
    ] {
        let out = run(cmd(rt.path(), home.path()).args(["trigger", arg])).await;
        assert!(out.status.success(), "{arg}: {}", text(&out.stderr));
        assert!(out.stdout.is_empty());
        assert_eq!(seen.recv().await.unwrap(), expect);
    }

    // The bind's own hotkey travels with the trigger.
    let out = run(cmd(rt.path(), home.path()).args(["trigger", "check", "--forward", "SUPER, F1"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(seen.recv().await.unwrap(), Command::Check { forward: Some("SUPER, F1".into()) });
    let out = run(cmd(rt.path(), home.path()).args(["trigger", "details", "--forward", "CTRL ALT, D"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(seen.recv().await.unwrap(), Command::Details { forward: Some("CTRL ALT, D".into()) });

    let item = home.path().join("item.txt");
    std::fs::write(&item, "Item Class: Rings\nRarity: Rare\n").unwrap();
    let out = run(cmd(rt.path(), home.path()).args(["trigger", "check", "--text"]).arg(&item)).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(
        seen.recv().await.unwrap(),
        Command::CheckText { text: "Item Class: Rings\nRarity: Rare\n".into() }
    );

    // Not an item → exit 2 (README exit codes) with the daemon's message.
    std::fs::write(&item, "hello").unwrap();
    let out = run(cmd(rt.path(), home.path()).args(["trigger", "check", "--text"]).arg(&item)).await;
    assert_eq!(out.status.code(), Some(2));
    assert!(text(&out.stderr).contains("not an item"), "{}", text(&out.stderr));
    // Other daemon-side failure → exit 1.
    std::fs::write(&item, "  ").unwrap();
    let out = run(cmd(rt.path(), home.path()).args(["trigger", "check", "--text"]).arg(&item)).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("pricing failed"), "{}", text(&out.stderr));
}

#[tokio::test]
async fn forward_is_validated() {
    let rt = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let out = run(cmd(rt.path(), home.path()).args(["trigger", "close", "--forward", "CTRL, D"])).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("--forward can only be used"), "{}", text(&out.stderr));
    let out = run(cmd(rt.path(), home.path()).args(["trigger", "check", "--forward", "CTRL D"])).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("MODS, KEY"), "{}", text(&out.stderr));
}

#[tokio::test]
async fn parse_of_non_item_file_is_exit_2_without_clipboard_wording() {
    let rt = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let f = home.path().join("note.txt");
    std::fs::write(&f, "hello\nworld\n").unwrap();
    let out = run(cmd(rt.path(), home.path()).arg("parse").arg(&f)).await;
    assert_eq!(out.status.code(), Some(2), "{}", text(&out.stderr));
    let err = text(&out.stderr);
    assert!(err.contains("Not a Path of Exile 2 item"), "{err}");
    assert!(!err.contains("clipboard"), "{err}");
}

#[tokio::test]
async fn trigger_without_daemon_fails() {
    let rt = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let out = run(cmd(rt.path(), home.path()).args(["trigger", "check"])).await;
    assert_eq!(out.status.code(), Some(1));
    let err = text(&out.stderr);
    assert!(err.contains("daemon is not running"), "{err}");
}

#[tokio::test]
async fn text_only_with_check() {
    let rt = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let out = run(cmd(rt.path(), home.path()).args(["trigger", "close", "--text", "x"])).await;
    assert_eq!(out.status.code(), Some(1));
    assert!(text(&out.stderr).contains("--text can only be used"), "{}", text(&out.stderr));
    // Unknown action → clap usage error (exit 2 is clap's convention).
    let out = run(cmd(rt.path(), home.path()).args(["trigger", "explode"])).await;
    assert!(!out.status.success());
}

#[tokio::test]
async fn setup_dry_run_in_temp_home() {
    let rt = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let hypr = home.path().join(".config/hypr");
    std::fs::create_dir_all(&hypr).unwrap();
    std::fs::write(hypr.join("hyprland.conf"), "# mine\n").unwrap();
    let out = run(cmd(rt.path(), home.path()).env("XDG_CURRENT_DESKTOP", "Hyprland").args([
        "setup",
        "--dry-run",
        "--autostart",
    ]))
    .await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("[dry-run] would create ~/.config/hypr/poe2-pricer.conf"), "{stdout}");
    assert!(stdout.contains("[dry-run] would update ~/.config/hypr/hyprland.conf"), "{stdout}");
    assert!(stdout.contains("Hyprland is not running here"), "{stdout}");
    // The test binary isn't in a system dir → absolute path in exec lines.
    assert!(stdout.contains("exec-once = /"), "{stdout}");
    assert_eq!(std::fs::read_to_string(hypr.join("hyprland.conf")).unwrap(), "# mine\n");
    assert!(!hypr.join("poe2-pricer.conf").exists());

    assert!(!home.path().join(".local").exists());

    let out = run(cmd(rt.path(), home.path()).env("XDG_CURRENT_DESKTOP", "Hyprland").arg("setup")).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    assert!(stdout.contains("Start poe2-pricer from your app launcher"), "{stdout}");
    let snip = std::fs::read_to_string(hypr.join("poe2-pricer.conf")).unwrap();
    assert!(!snip.contains("exec-once"), "{snip}");
    let entry = home.path().join(".local/share/applications/poe2-pricer.desktop");
    let e = std::fs::read_to_string(&entry).unwrap();
    assert!(e.lines().any(|l| l.starts_with("Exec=/") && l.ends_with("/poe2-pricer app")), "{e}");
    let out = run(cmd(rt.path(), home.path()).args(["setup", "--uninstall"])).await;
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert!(!hypr.join("poe2-pricer.conf").exists());
    assert!(!entry.exists());
    assert_eq!(std::fs::read_to_string(hypr.join("hyprland.conf")).unwrap(), "# mine\n");

    // Without a known desktop setup says how to choose one.
    let out = run(cmd(rt.path(), home.path()).arg("setup")).await;
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("set backend in config.toml"), "{}", text(&out.stderr));
}

#[tokio::test]
async fn help_lists_subcommands() {
    let rt = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let out = run(cmd(rt.path(), home.path()).arg("--help")).await;
    assert!(out.status.success());
    let s = text(&out.stdout);
    for sub in ["parse", "check", "app", "daemon", "trigger", "gui", "setup"] {
        assert!(s.contains(sub), "{sub} missing in {s}");
    }
}
