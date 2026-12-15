# poe-pc

A native price checker for **Path of Exile 2** on Linux with **Hyprland** (made for
Omarchy / Arch). Hover an item in the game, press a hotkey, and a small overlay appears at
the cursor with a price estimate. Esc closes it, Enter opens a details view where you can
toggle mods and search again.

- One Rust binary, GTK4 + `wlr-layer-shell` overlay. No Electron, no X11 tricks.
- Prices from the official trade site (pathofexile.com/trade2) and poe.ninja for currency.
- The game keeps keyboard focus while the compact overlay is open.
- Also works without the overlay: a paste window (`poe-pc gui`) and a CLI
  (`poe-pc check < item.txt`).

poe-pc is a fan-made tool. It is not affiliated with or endorsed by Grinding Gear Games.

## Requirements

- Hyprland (any recent version; the IPC socket under `$XDG_RUNTIME_DIR/hypr/` or `/tmp/hypr/`).
- GTK4 and `gtk4-layer-shell`.
- The game in **Windowed Fullscreen / Borderless** mode. Layer-shell overlays are not shown
  over true exclusive fullscreen on every setup.
- A compositor clipboard that supports `wlr-data-control` (Hyprland does).
- Optional: `libnotify` (`notify-send`) for "daemon not running" notifications, `xdg-utils`
  (`xdg-open`) to open trade links.

## Install

### From source with cargo

```sh
sudo pacman -S --needed rust gtk4 gtk4-layer-shell pkgconf git
git clone <this repository> poe-pc && cd poe-pc
cargo install --locked --path .
poe-pc setup
```

`cargo install` puts the binary in `~/.cargo/bin`. `poe-pc setup` writes the absolute path
of that binary into the Hyprland config, so it works even if Hyprland's `PATH` doesn't
include `~/.cargo/bin`.

A CLI-only build without GTK (no overlay, no `poe-pc gui`) is possible with
`cargo install --locked --no-default-features --path .`; run the daemon with
`poe-pc daemon --no-gui` then.

### Arch package (PKGBUILD)

```sh
cd poe-pc/packaging
makepkg -si
poe-pc setup
```

The PKGBUILD (`poe-pc-git`) builds the committed `HEAD` of the clone it lives in. Set
`POE_PC_REPO=<git url or path>` to build from somewhere else. It installs `/usr/bin/poe-pc`,
this README and an optional systemd user unit (`poe-pc.service`).

## Setup: `poe-pc setup`

```sh
poe-pc setup              # install
poe-pc setup --dry-run    # print every change, write nothing
poe-pc setup --uninstall  # remove the Hyprland binds and autostart (keeps config.toml)
```

`setup` does the following and prints each change:

1. Writes `~/.config/hypr/poe-pc.conf` with the binds, the overlay submap and autostart:

   ```
   bind = CTRL, D, exec, poe-pc trigger check
   bind = CTRL ALT, D, exec, poe-pc trigger details
   submap = poe-pc
   bind = , escape, exec, poe-pc trigger close
   bind = , return, exec, poe-pc trigger details
   bind = CTRL, D, exec, poe-pc trigger check
   submap = reset
   exec-once = poe-pc daemon
   ```

   The hotkeys come from `hotkey_check` / `hotkey_details` in `config.toml`; run
   `poe-pc setup` again after changing them.
2. Appends `source = ~/.config/hypr/poe-pc.conf` to `~/.config/hypr/hyprland.conf` if no such
   line exists. The original file is backed up once to `hyprland.conf.poe-pc.bak`. If
   `hyprland.conf` doesn't exist, setup tells you which line to add instead of creating one.
3. Writes `~/.config/poe-pc/config.toml` with every key and its default, only if it doesn't
   exist yet.
4. If Hyprland is running: reloads its config and starts the daemon (unless one is already
   running).

`--uninstall` removes the `source` line and `poe-pc.conf` and reloads Hyprland. Your
`config.toml` stays. A running daemon keeps running until you log out
(`pkill -x poe-pc` stops it).

### systemd user unit (optional)

Instead of the `exec-once` line you can run the daemon as a systemd user service (Omarchy
starts Hyprland through uwsm, which provides `graphical-session.target`):

```sh
systemctl --user enable --now poe-pc.service
```

Use one or the other. If both start, the second daemon sees the first one and exits.

## Usage

1. Hover an item in the game and press **Ctrl+D**. The overlay shows the item, a spinner,
   then the estimate, the price range, how many are listed, the cheapest listings and a link
   to the same search on the trade site.
2. **Enter** (or **Ctrl+Alt+D**) opens the details view: toggle mods, edit minimum values,
   press **Search**. **Esc** closes the overlay.
3. The overlay also closes on the next check or after `overlay_timeout_s` seconds (paused
   while the mouse is over it).

What happens on a hotkey press: Hyprland runs `poe-pc trigger check`, which sends one
message to the daemon over `$XDG_RUNTIME_DIR/poe-pc.sock`. The daemon checks that the game
window is focused (otherwise it passes your hotkey on to the focused window, so Ctrl+D keeps
working elsewhere), clears the clipboard, sends **Ctrl+Alt+C** (the game's "advanced copy")
to the game window, waits up to 400 ms for the item text, and prices it. While the compact
overlay is open the daemon enters the Hyprland submap `poe-pc`, so Esc and Enter go to the
overlay and every other key still goes to the game.

Without the overlay:

```sh
poe-pc check item.txt          # or: wl-paste | poe-pc check
poe-pc check --json item.txt
poe-pc gui                     # paste window
```

## Configuration reference

`~/.config/poe-pc/config.toml` (respects `$XDG_CONFIG_HOME`). Every key is optional; missing
keys use the defaults below. A malformed file is an error (poe-pc tells you where).

| Key | Default | Meaning |
|---|---|---|
| `league` | `"auto"` | League id, or `"auto"` for the current softcore trade league. |
| `game_window_class` | `"steam_app_2694490"` | Hyprland window class of the game (Steam/Proton under XWayland). |
| `game_window_title` | `"Path of Exile 2"` | The game is also detected when the window title contains this (Proton's Wayland driver uses a different class). |
| `item_header` | `"Item Class:"` | First line of copied item text. Change it for localized game clients. |
| `roll_tolerance` | `0.9` | Stat filter minimum = rolled value × this. |
| `listing_status` | `"online"` | `"online"`, `"securable"` (instant buyout) or `"any"`. |
| `display_currency` | `"exalted"` | Show prices in `"exalted"`, `"divine"` or `"chaos"`. |
| `divine_threshold_exalted` | `0.0` | With `"exalted"`: show prices in divine once they reach this many exalted. `0` = never. |
| `restore_clipboard` | `false` | Put your previous clipboard text back after copying an item. Off by default: only text is restored and it can race the XWayland clipboard bridge. |
| `overlay_timeout_s` | `8` | Close the overlay after this many seconds. |
| `contact` | `""` | Contact info (email or forum name) added to the User-Agent (`poe-pc/<version> (contact: ...)`) so GGG can reach you. |
| `hotkey_check` | `"CTRL, D"` | Check hotkey in Hyprland `MODS, KEY` form. Re-run `poe-pc setup` after changing it. |
| `hotkey_details` | `"CTRL ALT, D"` | Details hotkey, same form. |
| `[endpoints] trade_api` | `"https://www.pathofexile.com/api/trade2"` | Trade API base, no trailing slash. |
| `[endpoints] trade_site` | `"https://www.pathofexile.com/trade2"` | Trade website base for "open on trade site" links. |
| `[endpoints] ninja_api` | `"https://poe.ninja/poe2/api/economy"` | poe.ninja PoE2 economy API base. |
| `[endpoints] realm` | `"poe2"` | Trade realm. |

Change the endpoints only if GGG or poe.ninja move their APIs. Cached trade data and prices
live in `~/.cache/poe-pc/`.

## CLI reference

| Command | What it does |
|---|---|
| `poe-pc parse [FILE]` | Parse item text (file, or stdin when omitted / `-`) and print the item as JSON, with trade stat ids. |
| `poe-pc check [FILE] [--json]` | Parse, build the trade query and price the item. Prints label, estimate, range, number listed, cheapest listings, notes and the trade URL; `--json` prints item, query plan and result. |
| `poe-pc daemon [--no-gui]` | Run the daemon: socket, Hyprland integration, clipboard and the overlay. `--no-gui` logs results instead of showing the overlay. |
| `poe-pc trigger <check\|details\|close\|ping> [--text FILE]` | Send one command to the daemon (this is what the Hyprland binds run). `check --text FILE` prices the text in FILE instead of copying from the game. `ping` prints the daemon version. |
| `poe-pc gui` | Fallback window: paste item text and press Check. Needs no Hyprland. |
| `poe-pc setup [--uninstall] [--dry-run]` | Install or remove the Hyprland integration (see above). |

Exit codes: `0` success, `1` error, `2` the input is not a Path of Exile 2 item.

Logging goes to stderr; set `RUST_LOG` (for example `RUST_LOG=debug poe-pc daemon`) for more
detail. The default level is `info`.

## Troubleshooting

**Nothing happens when I press the hotkey.**
Run `poe-pc trigger ping`. If it says the daemon is not running, start it with
`poe-pc daemon` in a terminal and watch the log. Check that `hyprland.conf` sources
`~/.config/hypr/poe-pc.conf` (`poe-pc setup` adds it) and that no other bind uses the same
keys (`hyprctl binds`).

**The overlay is not visible.**
Switch the game to Windowed Fullscreen / Borderless. Make sure the daemon runs with the GUI
(`poe-pc daemon`, not `--no-gui`) inside the Hyprland session, so `WAYLAND_DISPLAY` is set.
If the overlay still doesn't work on your setup, use `poe-pc gui` and paste the item text.

**"No item under cursor".**
The game didn't put item text on the clipboard within 400 ms. Hover the item itself (not
the stash tab background) and try again. Check that Ctrl+Alt+C copies the item in the game:
press it manually, then run `wl-paste`. The text must start with `Item Class:`; for a
localized client set `item_header` to the first words of the copied text.

**My hotkey stopped working in other programs.**
A Hyprland `bind` takes the key everywhere; poe-pc passes it on to non-game windows with
`sendshortcut`. If an app doesn't accept that, pick a combination nothing else uses
(`hotkey_check` / `hotkey_details`, then `poe-pc setup`).

**Wrong window class / the game is not detected.**
Focus the game, then in a terminal run `sleep 3; hyprctl activewindow` and switch back to the
game within 3 seconds. Use the `class:` value for `game_window_class` (or part of the
`title:` for `game_window_title`) in `config.toml`. Note that the title match is a
"contains" match, so a browser tab titled "Path of Exile 2 …" also counts as the game.

**"rate limited, retry in N s".**
The trade API limits requests per IP, and lockouts get longer if you keep hitting them.
poe-pc waits instead of retrying; wait for the countdown. The details view searches only
when you press Search, and identical searches within 60 s come from a cache.

**Esc or Enter stopped working in the game.**
The overlay submap is still active (for example after the daemon crashed). Any
`poe-pc trigger` resets it when the daemon isn't running; `hyprctl dispatch submap reset`
does the same by hand.

**"another poe-pc daemon is already running".**
Only one daemon runs per session. If you use the systemd unit, remove the `exec-once` line
from `poe-pc.conf` or don't enable the unit.

## Terms of service

poe-pc does the same thing as the long-standing community trade tools:

- one copy keystroke (Ctrl+Alt+C) per hotkey press, sent to the game window, nothing else;
- it reads only the clipboard, never game memory, and injects nothing into the game process;
- it uses only public trade and poe.ninja data, with a descriptive User-Agent and the trade
  API's rate limits respected;
- no automated in-game actions, no trading or whisper automation.

It is not made by, affiliated with or endorsed by Grinding Gear Games. Path of Exile is a
trademark of Grinding Gear Games.

## Credits

- [Exiled Exchange 2](https://github.com/Kvan7/Exiled-Exchange-2) (MIT): reference for the
  trade API usage and source of item-text test fixtures.
- [poe.ninja](https://poe.ninja): currency exchange rates.
- Grinding Gear Games: the official trade API at pathofexile.com.

## License

MIT
