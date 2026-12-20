# What `poe2-pricer setup` does

```sh
poe2-pricer setup                  # set up this desktop
poe2-pricer setup --dry-run        # print every change, write nothing
poe2-pricer setup --autostart      # Hyprland and sway: also start poe2-pricer (without a window) at login
poe2-pricer setup --desktop-binds  # also bind the hotkeys in the desktop's settings
poe2-pricer setup --uninstall      # remove what setup wrote (keeps config.toml)
```

Run it once after installing, and again after updating poe2-pricer or changing the hotkeys.
The Status page of the app window runs the same setup and shows the changes first. Setup
prints every change it makes, and does not start poe2-pricer.

Setup first works out the desktop (the first line it prints, `Desktop: ...`). It reads
`HYPRLAND_INSTANCE_SIGNATURE`, `SWAYSOCK`, `NIRI_SOCKET`, `XDG_CURRENT_DESKTOP` and the
session type, in that order. To choose the desktop yourself, set `backend` in `config.toml`.

On every desktop it then:

- writes the app launcher entry `~/.local/share/applications/poe2-pricer.desktop` and its
  icon, unless a package installed them to `/usr/share` (a copy setup wrote earlier is then
  removed, so it doesn't hide the package's). A file of the same name you wrote yourself is
  left alone;
- writes `~/.config/poe2-pricer/config.toml` with every key and its default, only if it
  doesn't exist yet;
- uses the binary's full path in what it writes, unless the binary is in `/usr/bin` or
  another system directory, so a cargo install works even when `~/.cargo/bin` is not on the
  desktop's `PATH`.

`--desktop-binds` (sway, GNOME, XFCE) binds the hotkeys for the whole desktop, where they
take the keys in every app. Both hotkeys then need Alt or Super. The default Ctrl+D has
neither, so set a pair like `hotkey_check = "Ctrl+Alt+D"` and
`hotkey_details = "Ctrl+Alt+Shift+D"` in `config.toml` first. Otherwise setup binds nothing
desktop-wide and says why.

Before it changes one of your own config files the first time, setup keeps a copy next to it
(`hyprland.lua.poe2-pricer.bak`, `config.poe2-pricer.bak`). If a file it would add a line to
doesn't exist, it tells you the line to add instead of creating the file.

## Hyprland

Setup writes a snippet with the hotkeys and the submaps that are active while a card is open,
and adds one line to your Hyprland config that loads it:

- Lua config (`~/.config/hypr/hyprland.lua`): `~/.config/hypr/poe2-pricer.lua`, loaded by
  `pcall(require, "poe2-pricer")`.
- hyprlang config (`~/.config/hypr/hyprland.conf`, Hyprland 0.56 and older):
  `~/.config/hypr/poe2-pricer.conf`, loaded by `source = ~/.config/hypr/poe2-pricer.conf`.

An existing `hyprland.lua` means Lua; otherwise the running Hyprland's version decides (0.57
and later only read Lua), then an existing `hyprland.conf`. Without either it writes Lua.
Hyprland 0.57 ignores `hyprland.conf`, so setup never edits a leftover one while
`hyprland.lua` is in use.

The hyprlang snippet with the default hotkeys:

```
bindd = CTRL, D, Price check the item under the cursor (poe2-pricer), exec, poe2-pricer trigger check --forward 'CTRL, D'
bindd = CTRL ALT, D, Price check with details (poe2-pricer), exec, poe2-pricer trigger details --forward 'CTRL ALT, D'
submap = poe2-pricer
bind = , escape, exec, poe2-pricer trigger close
bind = , return, exec, poe2-pricer trigger details
bind = CTRL, D, exec, poe2-pricer trigger check --forward 'CTRL, D'
bind = CTRL ALT, D, exec, poe2-pricer trigger details --forward 'CTRL ALT, D'
bindn = , mouse:272, exec, poe2-pricer trigger click
bindn = , mouse:273, exec, poe2-pricer trigger click
submap = reset
submap = poe2-pricer-details
bind = CTRL, D, exec, poe2-pricer trigger check --forward 'CTRL, D'
bind = CTRL ALT, D, exec, poe2-pricer trigger details --forward 'CTRL ALT, D'
bindn = , mouse:272, exec, poe2-pricer trigger click
bindn = , mouse:273, exec, poe2-pricer trigger click
submap = reset
```

The Lua snippet has the same binds, with two additions:

- The hotkeys are switched on only while the game has focus, so other windows get Ctrl+D as
  usual. If your Hyprland's Lua API can't switch binds on and off, they stay on and work like
  the hyprlang ones.
- The app window floats, and the card appears without an animation.

A hyprlang bind takes its key in every window. When the focused window is not the game, the
daemon sends the key from `--forward` on to that window, so Ctrl+D keeps working elsewhere.

While a card is open, the daemon switches to the `poe2-pricer` submap: only Esc, Enter, the
two hotkeys and mouse clicks are bound there, so your other binds pause and keys you haven't
bound still reach the game. The details view uses `poe2-pricer-details`, where typed keys go
to the card. The mouse binds don't consume the click; they close the card unless the pointer
is over it. To keep one of your binds working while a card is open, add it inside those
submaps (setup rewrites the snippet, so keep a copy).

With `--autostart` the snippet ends with `exec-once = poe2-pricer daemon` (Lua:
`hl.on("hyprland.start", ...)`). It is left out while `poe2-pricer.service` is enabled in
systemd, and running setup again without the flag takes it out.

If Hyprland is running, setup reloads it, and then warns about your own binds that use the
same keys.

## sway

Setup writes `~/.config/sway/poe2-pricer` and adds `include ~/.config/sway/poe2-pricer` to
`~/.config/sway/config`, then reloads sway. The file holds the binding modes used while a card
is open:

```
mode "poe2-pricer" {
    bindsym Escape exec poe2-pricer trigger close; mode default
    bindsym Return exec poe2-pricer trigger details
    bindsym Ctrl+d exec poe2-pricer trigger check
    bindsym Ctrl+Mod1+d exec poe2-pricer trigger details
}
mode "poe2-pricer-details" {
    bindsym Ctrl+d exec poe2-pricer trigger check
    bindsym Ctrl+Mod1+d exec poe2-pricer trigger details
}
```

The hotkeys themselves are not sway binds: poe2-pricer takes them from the X server while the
game is focused. sway has no cursor position to ask for, so the card's position also comes
from there; without an X display the card opens in the middle of the focused output.

- `--desktop-binds` also binds the hotkeys in sway's default mode, where they take the keys in
  every window. Setup only does that for hotkeys with Alt or Super, such as Ctrl+Alt+D.
- `--autostart` adds `exec poe2-pricer daemon` to the file.

## KDE Plasma

Setup writes no KWin config. poe2-pricer takes the hotkeys from Xwayland while the game is
focused, so they keep working in other apps. It sends Ctrl+Alt+C to the game through XTEST,
for which KDE Plasma may ask once per session to allow remote input. Copy mode
(`trigger_mode = "copy"`) avoids the prompt.

`--autostart` is not available on KDE Plasma or GNOME. Enable the systemd user unit instead
(see the README); setup prints the command.

## GNOME

- There is no overlay layer on GNOME. The card opens as a normal window that GNOME places, and
  it may not stay above the game: run the game in Windowed or Borderless mode. Esc and Enter
  work once the card has focus.
- `trigger_mode = "auto"` means copy mode on GNOME. With `trigger_mode = "hotkey"`,
  poe2-pricer takes the hotkeys from Xwayland while the game is focused, and GNOME may ask to
  allow remote input as on KDE Plasma.
- GNOME doesn't offer the Wayland clipboard protocol poe2-pricer uses elsewhere
  (data-control), so it uses the X11 clipboard.
- `--desktop-binds` adds the hotkeys as GNOME custom shortcuts (Settings > Keyboard > Custom
  Shortcuts) with `gsettings`. A GNOME shortcut takes its key in every app, so setup only does
  this for hotkeys with Alt or Super, such as Ctrl+Alt+D; never Ctrl+D.

## XFCE and other Xorg desktops

poe2-pricer takes the hotkeys from the X server while the game is focused, and shows the card
as a popup at the cursor that the window manager doesn't manage. Setup writes nothing
desktop-specific.

On XFCE, `--desktop-binds` adds the hotkeys as application shortcuts (Settings > Keyboard >
Application Shortcuts) with `xfconf-query`. Shortcuts setup did not write are left alone, even
on the same key; setup says so.

`--autostart` is not available here, and these sessions usually don't start
`graphical-session.target`, which the systemd user unit needs. Add `poe2-pricer daemon` to the programs the desktop starts at login instead (on
XFCE: Settings > Session and Startup > Application Autostart).

## Other Wayland compositors

On other compositors (river, labwc, niri with xwayland-satellite, ...) poe2-pricer takes the
hotkeys from Xwayland while the game is focused and shows the card as a layer-shell overlay
when the compositor has it, otherwise as a normal window. With `--desktop-binds` setup prints
the two commands to bind yourself: `poe2-pricer trigger check` and
`poe2-pricer trigger details`.

## What happens on a hotkey press

1. The bind (Hyprland, or a desktop shortcut) runs `poe2-pricer trigger check`, which sends
   one message to the running poe2-pricer over `$XDG_RUNTIME_DIR/poe2-pricer.sock` and exits.
   On the other desktops poe2-pricer sees the key itself.
2. poe2-pricer checks that the game window is focused, by class or exact title. If it isn't,
   it passes the hotkey from `--forward` on to the focused window and stops.
3. It puts a placeholder on the clipboard (with `restore_clipboard`, it saves the clipboard
   first), sends Ctrl+Alt+C to the game window and waits up to 400 ms for item text.
4. It shows the card, prices the item and fills in the result.

In copy mode steps 1 to 3 are left out: poe2-pricer watches the clipboard and prices item text
that arrives while the game is focused.

## `--uninstall`

Removes the loading line and the snippet (`poe2-pricer.lua` and `poe2-pricer.conf` on
Hyprland, `poe2-pricer` and its `include` on sway), the GNOME or XFCE shortcuts setup added,
and the launcher entry and icon setup wrote, then reloads the desktop. `config.toml` and the
`.poe2-pricer.bak` copies stay. A running poe2-pricer keeps running until you quit it
(`poe2-pricer trigger quit`).

To clean up by hand after the program is gone, delete those files and lines:

- `~/.config/hypr/poe2-pricer.lua` or `poe2-pricer.conf`, and the `require` or `source` line
  in `hyprland.lua` or `hyprland.conf`;
- `~/.config/sway/poe2-pricer` and its `include` line in `~/.config/sway/config`;
- the poe2-pricer shortcuts in the GNOME or XFCE keyboard settings;
- `~/.local/share/applications/poe2-pricer.desktop` and
  `~/.local/share/icons/hicolor/scalable/apps/poe2-pricer.svg`.
