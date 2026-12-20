//! XFCE: two application shortcuts (Settings > Keyboard > Application Shortcuts) that run
//! `poe2-pricer trigger check` / `details`, written with xfconf-query. Only on request
//! (`--desktop-binds`): an XFCE shortcut takes its key in every app.
//!
//! XFCE stores them in the `xfce4-keyboard-shortcuts` channel as
//! `/commands/custom/<accelerator> = command`.

use super::{Change, Settings};
use crate::keycombo::{KeyCombo, Mods};

const CHANNEL: &str = "xfce4-keyboard-shortcuts";
const PREFIX: &str = "/commands/custom/";

/// One shortcut: key and command.
pub(super) struct Shortcut {
    pub combo: KeyCombo,
    pub command: String,
}

pub(super) fn shortcuts(check: &KeyCombo, details: &KeyCombo, exe: &str) -> [Shortcut; 2] {
    let entry = |combo: &KeyCombo, action: &str| Shortcut {
        combo: combo.clone(),
        command: format!("{exe} trigger {action}"),
    };
    [entry(check, "check"), entry(details, "details")]
}

/// XFCE's accelerator form: "<Primary><Alt>d".
pub fn accelerator(combo: &KeyCombo) -> String {
    combo.gnome().replace("<Control>", "<Primary>")
}

/// Parse a GTK accelerator ("<Primary><Alt>d", "<Control>F5"); None for anything else.
pub fn parse_accelerator(accel: &str) -> Option<KeyCombo> {
    let mut mods = Mods::empty();
    let mut rest = accel;
    while let Some(tail) = rest.strip_prefix('<') {
        let (name, after) = tail.split_once('>')?;
        mods |= match name.to_ascii_lowercase().as_str() {
            "primary" | "control" | "ctrl" => Mods::CTRL,
            "alt" | "mod1" => Mods::ALT,
            "shift" => Mods::SHIFT,
            "super" | "mod4" => Mods::SUPER,
            _ => return None,
        };
        rest = after;
    }
    KeyCombo::new(mods, rest).ok()
}

/// A command `setup` wrote.
fn is_ours(command: &str) -> bool {
    command.contains("poe2-pricer")
        && (command.ends_with(" trigger check") || command.ends_with(" trigger details"))
}

/// The custom command shortcuts, (property, command); None when xfconf-query fails.
fn read(settings: &dyn Settings) -> Option<Vec<(String, String)>> {
    let out = settings.read(&["xfconf-query", "-c", CHANNEL, "-l", "-v"])?;
    Some(
        out.lines()
            .filter_map(|l| {
                let (prop, value) = l.trim().split_once(char::is_whitespace)?;
                prop.starts_with(PREFIX).then(|| (prop.to_string(), value.trim().to_string()))
            })
            .collect(),
    )
}

fn xfconf(args: &[&str]) -> Vec<String> {
    ["xfconf-query", "-c", CHANNEL].into_iter().chain(args.iter().copied()).map(String::from).collect()
}

/// Install (`want`) or remove the shortcuts. Returns whether all of them are ours afterwards:
/// false when a key is held by another shortcut or the shortcuts could not be read.
pub(super) fn plan(
    settings: &dyn Settings,
    shortcuts: &[Shortcut],
    want: bool,
    changes: &mut Vec<Change>,
) -> bool {
    let Some(existing) = read(settings) else {
        if want {
            let manual: Vec<String> =
                shortcuts.iter().map(|s| format!("    {}: {}", s.combo, s.command)).collect();
            changes.push(Change::Notice(format!(
                "could not read XFCE's shortcuts with xfconf-query; add them in Settings > Keyboard > \
                 Application Shortcuts yourself:\n{}",
                manual.join("\n")
            )));
        }
        return false;
    };
    let before = changes.len();
    let combo_of = |prop: &str| prop.strip_prefix(PREFIX).and_then(parse_accelerator);
    let wanted = |prop: &str, command: &str| {
        want && shortcuts.iter().any(|s| combo_of(prop).as_ref() == Some(&s.combo) && s.command == command)
    };
    for (prop, command) in &existing {
        if is_ours(command) && !wanted(prop, command) {
            changes.push(Change::Run {
                argv: xfconf(&["-p", prop, "-r"]),
                summary: format!("remove the XFCE shortcut for `{command}`"),
            });
        }
    }
    if !want {
        return false;
    }
    let mut bound = true;
    for s in shortcuts {
        match existing.iter().find(|(prop, _)| combo_of(prop).as_ref() == Some(&s.combo)) {
            Some((_, command)) if *command == s.command => {}
            Some((_, command)) if !is_ours(command) => {
                changes.push(Change::Notice(format!(
                    "{} is already an XFCE shortcut for `{command}`; left it alone. Pick another hotkey in \
                     config.toml and run `poe2-pricer setup --desktop-binds` again.",
                    s.combo
                )));
                bound = false;
            }
            _ => {
                let prop = format!("{PREFIX}{}", accelerator(&s.combo));
                changes.push(Change::Run {
                    argv: xfconf(&["-p", &prop, "-n", "-t", "string", "-s", &s.command]),
                    summary: format!("add the XFCE shortcut {}", s.combo),
                });
            }
        }
    }
    if changes.len() == before {
        changes.push(Change::Notice("the XFCE shortcuts are up to date".into()));
    }
    bound
}

/// Are the shortcuts there and as wanted? None when there are none of ours.
pub(super) fn state(settings: &dyn Settings, shortcuts: &[Shortcut]) -> Option<bool> {
    let existing = read(settings)?;
    if !existing.iter().any(|(_, c)| is_ours(c)) {
        return None;
    }
    let current = |s: &Shortcut| {
        existing.iter().any(|(prop, command)| {
            *command == s.command
                && prop.strip_prefix(PREFIX).and_then(parse_accelerator).as_ref() == Some(&s.combo)
        })
    };
    let stale = existing.iter().filter(|(_, c)| is_ours(c)).count() != shortcuts.len();
    Some(shortcuts.iter().all(current) && !stale)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn k(s: &str) -> KeyCombo {
        s.parse().unwrap()
    }

    #[test]
    fn accelerators() {
        assert_eq!(accelerator(&k("Ctrl+Alt+D")), "<Primary><Alt>d");
        assert_eq!(accelerator(&k("Super+F5")), "<Super>F5");
        assert_eq!(parse_accelerator("<Primary><Alt>d"), Some(k("Ctrl+Alt+D")));
        assert_eq!(parse_accelerator("<Control><Alt>D"), Some(k("Ctrl+Alt+D")));
        assert_eq!(parse_accelerator("<Alt>F2"), Some(k("Alt+F2")));
        assert_eq!(parse_accelerator("<Hyper>x"), None);
        assert_eq!(parse_accelerator("<Primary>"), None);
    }

    /// xfconf-query answering the listing with `out`.
    struct Listing(&'static str);

    impl Settings for Listing {
        fn read(&self, argv: &[&str]) -> Option<String> {
            (argv == ["xfconf-query", "-c", CHANNEL, "-l", "-v"]).then(|| self.0.to_string())
        }
    }

    #[test]
    fn shortcut_state() {
        let ours = shortcuts(&k("Ctrl+Alt+D"), &k("Ctrl+Alt+Shift+D"), "/usr/bin/poe2-pricer");
        let cases: &[(&str, Option<bool>)] = &[
            ("/commands/custom/<Primary><Alt>l  xflock4\n", None),
            (
                "/commands/custom/<Primary><Alt>d  /usr/bin/poe2-pricer trigger check\n\
                 /commands/custom/<Primary><Alt><Shift>d  /usr/bin/poe2-pricer trigger details\n\
                 /commands/custom/<Primary><Alt>l  xflock4\n",
                Some(true),
            ),
            // Written for another executable.
            (
                "/commands/custom/<Primary><Alt>d  /opt/poe2-pricer trigger check\n\
                 /commands/custom/<Primary><Alt><Shift>d  /usr/bin/poe2-pricer trigger details\n",
                Some(false),
            ),
            // Written for other hotkeys.
            ("/commands/custom/<Super>p  /usr/bin/poe2-pricer trigger check\n", Some(false)),
            // Both current, plus one left over from earlier hotkeys.
            (
                "/commands/custom/<Primary><Alt>d  /usr/bin/poe2-pricer trigger check\n\
                 /commands/custom/<Primary><Alt><Shift>d  /usr/bin/poe2-pricer trigger details\n\
                 /commands/custom/<Super>p  /usr/bin/poe2-pricer trigger check\n",
                Some(false),
            ),
        ];
        for (listing, want) in cases {
            assert_eq!(state(&Listing(listing), &ours), *want, "{listing}");
        }
    }

    #[test]
    fn our_commands() {
        assert!(is_ours("poe2-pricer trigger check"));
        assert!(is_ours("'/home/u/.cargo/bin/poe2-pricer' trigger details"));
        assert!(!is_ours("xfce4-terminal"));
        assert!(!is_ours("poe2-pricer app"));
    }
}
