//! GNOME: two custom keyboard shortcuts (Settings > Keyboard > Custom Shortcuts) that run
//! `poe2-pricer trigger check` / `details`, written with gsettings. Only on request
//! (`--desktop-binds`): a GNOME shortcut takes its key in every app.

use super::{Change, Settings};
use crate::keycombo::KeyCombo;

const LIST_SCHEMA: &str = "org.gnome.settings-daemon.plugins.media-keys";
const LIST_KEY: &str = "custom-keybindings";
const ENTRY_SCHEMA: &str = "org.gnome.settings-daemon.plugins.media-keys.custom-keybinding";
const ENTRY_DIR: &str = "/org/gnome/settings-daemon/plugins/media-keys/custom-keybindings/";

/// One shortcut: its dconf path, its name in GNOME Settings, key and command.
pub(super) struct Shortcut {
    pub path: String,
    pub name: &'static str,
    pub combo: KeyCombo,
    pub command: String,
}

/// The check and details shortcuts.
pub(super) fn shortcuts(check: &KeyCombo, details: &KeyCombo, exe: &str) -> [Shortcut; 2] {
    let entry = |id: &str, name, combo: &KeyCombo, action: &str| Shortcut {
        path: format!("{ENTRY_DIR}poe2-pricer-{id}/"),
        name,
        combo: combo.clone(),
        command: format!("{exe} trigger {action}"),
    };
    [
        entry("check", "poe2-pricer: price check", check, "check"),
        entry("details", "poe2-pricer: details", details, "details"),
    ]
}

fn ours(path: &str) -> bool {
    path.starts_with(&format!("{ENTRY_DIR}poe2-pricer-"))
}

fn entry_schema(path: &str) -> String {
    format!("{ENTRY_SCHEMA}:{path}")
}

fn gsettings(args: &[&str]) -> Vec<String> {
    std::iter::once("gsettings").chain(args.iter().copied()).map(String::from).collect()
}

/// GNOME's list of custom shortcut paths; None when gsettings is missing or fails.
fn read_list(settings: &dyn Settings) -> Option<Vec<String>> {
    parse_strv(&settings.read(&["gsettings", "get", LIST_SCHEMA, LIST_KEY])?)
}

fn read_value(settings: &dyn Settings, path: &str, key: &str) -> Option<String> {
    parse_str(&settings.read(&["gsettings", "get", &entry_schema(path), key])?)
}

/// Is the shortcut stored as wanted?
fn is_current(settings: &dyn Settings, s: &Shortcut) -> bool {
    read_value(settings, &s.path, "name").as_deref() == Some(s.name)
        && read_value(settings, &s.path, "command").as_deref() == Some(s.command.as_str())
        && read_value(settings, &s.path, "binding").as_deref() == Some(s.combo.gnome().as_str())
}

/// Install (`want`) or remove the shortcuts.
pub(super) fn plan(settings: &dyn Settings, shortcuts: &[Shortcut], want: bool, changes: &mut Vec<Change>) {
    let Some(list) = read_list(settings) else {
        if want {
            changes.push(Change::Notice(format!(
                "could not read GNOME's shortcuts with gsettings; add them in Settings > Keyboard > \
                 Custom Shortcuts yourself:\n{}",
                manual(shortcuts)
            )));
        }
        return;
    };
    let present: Vec<&String> = list.iter().filter(|p| ours(p)).collect();
    if !want {
        if present.is_empty() {
            return;
        }
        let kept: Vec<String> = list.iter().filter(|p| !ours(p)).cloned().collect();
        changes.push(Change::Run {
            argv: gsettings(&["set", LIST_SCHEMA, LIST_KEY, &format_strv(&kept)]),
            summary: "remove the poe2-pricer GNOME shortcuts".into(),
        });
        for p in present {
            changes.push(Change::Run {
                argv: gsettings(&["reset-recursively", &entry_schema(p)]),
                summary: "clear a poe2-pricer GNOME shortcut".into(),
            });
        }
        return;
    }

    let wanted: Vec<&str> = shortcuts.iter().map(|s| s.path.as_str()).collect();
    let stale: Vec<&String> = present.iter().copied().filter(|p| !wanted.contains(&p.as_str())).collect();
    let mut new_list: Vec<String> = list.iter().filter(|p| !stale.contains(p)).cloned().collect();
    for p in &wanted {
        if !new_list.iter().any(|q| q == p) {
            new_list.push(p.to_string());
        }
    }
    let mut changed = false;
    if new_list != list {
        changes.push(Change::Run {
            argv: gsettings(&["set", LIST_SCHEMA, LIST_KEY, &format_strv(&new_list)]),
            summary: "add the poe2-pricer shortcuts to GNOME's custom shortcuts".into(),
        });
        changed = true;
    }
    for p in stale {
        changes.push(Change::Run {
            argv: gsettings(&["reset-recursively", &entry_schema(p)]),
            summary: "clear an old poe2-pricer GNOME shortcut".into(),
        });
    }
    for s in shortcuts {
        if is_current(settings, s) {
            continue;
        }
        changed = true;
        let schema = entry_schema(&s.path);
        for (key, value, what) in [
            ("name", s.name.to_string(), "name"),
            ("command", s.command.clone(), "command"),
            ("binding", s.combo.gnome(), "key"),
        ] {
            changes.push(Change::Run {
                argv: gsettings(&["set", &schema, key, &quote(&value)]),
                summary: format!("set the {what} of the GNOME shortcut \"{}\"", s.name),
            });
        }
    }
    if !changed {
        changes.push(Change::Notice("the GNOME shortcuts are up to date".into()));
    }
}

/// Are the shortcuts there and as wanted? None when there are none of ours.
pub(super) fn state(settings: &dyn Settings, shortcuts: &[Shortcut]) -> Option<bool> {
    let list = read_list(settings)?;
    if !list.iter().any(|p| ours(p)) {
        return None;
    }
    let all_listed = shortcuts.iter().all(|s| list.contains(&s.path));
    Some(all_listed && shortcuts.iter().all(|s| is_current(settings, s)))
}

/// The shortcuts as a person would enter them.
fn manual(shortcuts: &[Shortcut]) -> String {
    shortcuts.iter().map(|s| format!("    {}: {}", s.combo, s.command)).collect::<Vec<_>>().join("\n")
}

/// GVariant text of a string: single quotes, `\` and `'` escaped.
pub fn quote(s: &str) -> String {
    let mut out = String::from("'");
    for c in s.chars() {
        if c == '\\' || c == '\'' {
            out.push('\\');
        }
        out.push(c);
    }
    out.push('\'');
    out
}

/// GVariant text of a string array (`@as []` when empty, which gsettings needs for the type).
pub fn format_strv(items: &[String]) -> String {
    if items.is_empty() {
        return "@as []".into();
    }
    format!("[{}]", items.iter().map(|s| quote(s)).collect::<Vec<_>>().join(", "))
}

/// Parse one quoted GVariant string from the start of `s`; returns it and the rest.
fn take_str(s: &str) -> Option<(String, &str)> {
    let mut chars = s.char_indices();
    let (_, open) = chars.next()?;
    if open != '\'' && open != '"' {
        return None;
    }
    let mut out = String::new();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => out.push(chars.next()?.1),
            c if c == open => return Some((out, &s[i + c.len_utf8()..])),
            c => out.push(c),
        }
    }
    None
}

/// Parse `gsettings get` output of a string.
pub fn parse_str(s: &str) -> Option<String> {
    let (value, rest) = take_str(s.trim())?;
    rest.trim().is_empty().then_some(value)
}

/// Parse `gsettings get` output of a string array: `['a', 'b']`, `[]` or `@as []`.
pub fn parse_strv(s: &str) -> Option<Vec<String>> {
    let s = s.trim();
    let s = s.strip_prefix("@as").unwrap_or(s).trim_start();
    let mut rest = s.strip_prefix('[')?.trim_start();
    let mut items = Vec::new();
    if let Some(after) = rest.strip_prefix(']') {
        return after.trim().is_empty().then_some(items);
    }
    loop {
        let (item, after) = take_str(rest)?;
        items.push(item);
        let after = after.trim_start();
        if let Some(after) = after.strip_prefix(',') {
            rest = after.trim_start();
        } else {
            return after.strip_prefix(']')?.trim().is_empty().then_some(items);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gvariant_strings() {
        assert_eq!(quote("poe2-pricer trigger check"), "'poe2-pricer trigger check'");
        assert_eq!(quote(r"'/opt/it's'"), r"'\'/opt/it\'s\''");
        assert_eq!(parse_str("'<Control><Alt>d'\n"), Some("<Control><Alt>d".into()));
        assert_eq!(parse_str(r#""it's""#), Some("it's".into()));
        assert_eq!(parse_str(&quote(r"a\b'c")), Some(r"a\b'c".into()));
        assert_eq!(parse_str("'open"), None);
        assert_eq!(parse_str("'a' 'b'"), None);
    }

    #[test]
    fn gvariant_string_arrays() {
        assert_eq!(parse_strv("@as []\n"), Some(vec![]));
        assert_eq!(parse_strv("[]"), Some(vec![]));
        let two = vec![format!("{ENTRY_DIR}custom0/"), format!("{ENTRY_DIR}custom1/")];
        assert_eq!(parse_strv(&format!("['{}', '{}']\n", two[0], two[1])), Some(two.clone()));
        assert_eq!(parse_strv(&format_strv(&two)), Some(two));
        assert_eq!(format_strv(&[]), "@as []");
        assert_eq!(parse_strv("['a'"), None);
        assert_eq!(parse_strv("['a' 'b']"), None);
        assert_eq!(parse_strv("nonsense"), None);
    }
}
