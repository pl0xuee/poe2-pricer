# Supported desktops

poe2-pricer works out which desktop it runs on (`poe2-pricer doctor` shows what it found). To
choose one yourself, set `backend` in `config.toml` to `hyprland`, `sway`, `kde`, `gnome`,
`xfce`, `wlroots` or `x11`.

| Desktop | Hotkeys | Price card | Esc / Enter on the card | Click outside closes it | `poe2-pricer setup` writes |
| --- | --- | --- | --- | --- | --- |
| Hyprland | Hyprland binds | overlay | yes | yes | `~/.config/hypr/poe2-pricer.conf` (or `.lua`) and one line in your Hyprland config |
| sway | taken while the game is focused (Xwayland) | overlay | yes (sway binding modes) | no | `~/.config/sway/poe2-pricer` and one `include` line in `~/.config/sway/config` |
| KDE Plasma (Wayland) | taken while the game is focused (Xwayland) | overlay | yes | no | nothing |
| GNOME (Wayland) | copy mode by default | normal window | after clicking the card | no | nothing; with `--desktop-binds`, two custom shortcuts |
| XFCE (Xorg) | taken while the game is focused | X11 popup | yes | no | nothing; with `--desktop-binds`, two application shortcuts |
| Other Wayland compositors | taken while the game is focused (Xwayland) | overlay where layer-shell exists | yes | no | nothing |
| Other Xorg desktops | taken while the game is focused | X11 popup | yes | no | nothing |

Outside Hyprland the game has to run under Xwayland (the Proton default) for the hotkeys and the
copy key to reach it. `poe2-pricer doctor` warns when the game window is a native Wayland window.

## Copy mode

With `trigger_mode = "copy"` there is no hotkey: press Ctrl+Alt+C over an item in the game and
poe2-pricer prices the item text it sees on the clipboard. This works on every desktop and needs
no permission. `trigger_mode = "auto"` (the default) means copy mode on GNOME and hotkeys
everywhere else.

## GNOME

- GNOME has no overlay layer. The price card opens as a normal window that GNOME places, and it
  may not stay above a fullscreen game: run the game in Windowed or Borderless mode.
- Esc and Enter work on the card once it has focus.
- In hotkey mode GNOME may ask you to allow remote input: poe2-pricer needs it to send Ctrl+Alt+C
  to the game. Copy mode avoids the prompt.
- `poe2-pricer setup --desktop-binds` adds the hotkeys as GNOME custom shortcuts
  (Settings > Keyboard > Custom Shortcuts). A GNOME shortcut takes its key in every app, so
  setup only does this for hotkeys with Alt or Super, such as Ctrl+Alt+D; never Ctrl+D.

## KDE Plasma

- Setup writes no KWin config: poe2-pricer takes the hotkeys itself while the game is focused,
  so the keys keep working in other apps.
- In hotkey mode KDE Plasma may ask you to allow remote input: poe2-pricer needs it to send
  Ctrl+Alt+C to the game. Copy mode avoids the prompt.

## sway

- Setup writes the binding modes that are active while the card is open (Esc closes it, Enter
  opens details) and reloads sway. Your other binds pause until the card closes.
- `--desktop-binds` also binds the hotkeys in sway's default mode, where they take the keys in
  every window. As on GNOME this needs hotkeys with Alt or Super.
- `--autostart` adds `exec poe2-pricer daemon` to the snippet.

## XFCE

- `--desktop-binds` adds the hotkeys as application shortcuts (Settings > Keyboard >
  Application Shortcuts) with `xfconf-query`. Setup leaves shortcuts it did not write alone.

## Other desktops

Setup prints the commands to bind yourself when you pass `--desktop-binds`:
`poe2-pricer trigger check` and `poe2-pricer trigger details`.
