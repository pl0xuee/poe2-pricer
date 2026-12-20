# poe2-pricer

A native price checker for **Path of Exile 2** on Linux with **Hyprland** (made for
Omarchy / Arch). Hover an item in the game, press a hotkey, and a small overlay appears at
the cursor with a price estimate. Esc closes it, Enter opens a details view where you can
toggle mods and search again.

![poe2-pricer overlay cards: a corrupted unique at 3.2 divine, a rare with the details view open, a stack of currency with its 7-day trend and a cheap normal helmet](docs/screenshots/showcase.png)

*Sample data, rendered by the showcase test (`src/ui/showcase.rs`).*

- One Rust binary, GTK4 + `wlr-layer-shell` overlay. No Electron, no X11 tricks.
- Prices from the official trade site (pathofexile.com/trade2) and poe.ninja for currency.
- Searches like a trader would: weapons by their physical or elemental DPS, armour by its
  armour / evasion / energy shield totals, plus the mods that matter (all editable).
- The game keeps keyboard focus while the compact overlay is open.
- Starts from your app launcher and runs only while its window is open: no background
  service, nothing started at login.
- Styled to fit the game: rarity-coloured headers, Cinzel title font, currency orb icons,
  a glow for valuable items and item tags (item level, quality, corrupted, ...).
- Also works without the overlay: a paste window (`poe2-pricer gui`) and a CLI
  (`poe2-pricer check < item.txt`).

poe2-pricer is a fan-made tool. It is not affiliated with or endorsed by Grinding Gear Games.

## Requirements

- Hyprland with a Lua config (`hyprland.lua`, 0.55 and later; the only option from 0.57) or
  a hyprlang config (`hyprland.conf`, 0.56 and older). poe2-pricer talks to Hyprland over its
  socket (`$XDG_RUNTIME_DIR/hypr/` or `/tmp/hypr/`) and uses the matching dispatch syntax.
- GTK4 and `gtk4-layer-shell`.
- The game in **Windowed Fullscreen / Borderless** mode. Layer-shell overlays are not shown
  over true exclusive fullscreen on every setup.
- A compositor clipboard that supports `wlr-data-control` (Hyprland does).
- Optional: `libnotify` (`notify-send`) for "not running" and start-up error notifications, `xdg-utils`
  (`xdg-open`) to open trade links.

## Install

### Arch package (recommended)

```sh
git clone https://github.com/pl0xuee/poe2-pricer.git
cd poe2-pricer/packaging
makepkg -si
poe2-pricer setup
```

`packaging/PKGBUILD` builds the tagged release (v0.3.0) from GitHub. It installs
`/usr/bin/poe2-pricer`, the app launcher entry and icon, this README, the licenses and an
optional systemd user unit (`poe2-pricer.service`, not enabled). To build the latest commit instead, use `packaging/git/PKGBUILD`
(`poe2-pricer-git`): `cd packaging/git && makepkg -si` builds the committed `HEAD` of your
clone, or set `POE2_PRICER_REPO=<git url or path>` to build from somewhere else.

### From source with cargo

```sh
sudo pacman -S --needed rust gtk4 gtk4-layer-shell pkgconf git
git clone https://github.com/pl0xuee/poe2-pricer.git && cd poe2-pricer
cargo install --locked --path .
poe2-pricer setup
```

`cargo install` puts the binary in `~/.cargo/bin`. `poe2-pricer setup` writes the absolute path
of that binary into the Hyprland config and the launcher entry, so both work even if
Hyprland's `PATH` doesn't include `~/.cargo/bin`.

A CLI-only build without GTK (no overlay, no `poe2-pricer gui`) is possible with
`cargo install --locked --no-default-features --path .`; run the daemon with
`poe2-pricer daemon --no-gui` then.

## Setup: `poe2-pricer setup`

```sh
poe2-pricer setup              # install
poe2-pricer setup --dry-run    # print every change, write nothing
poe2-pricer setup --autostart  # also start poe2-pricer (without a window) at every login
poe2-pricer setup --uninstall  # remove the binds, launcher entry and autostart (keeps config.toml)
```

Run it once after installing, and again after updating poe2-pricer or changing the hotkeys.
It does not start poe2-pricer: open it from your app launcher (Super+Space on Omarchy,
search "poe2-pricer"). It runs until you close its window.

`setup` first picks the Hyprland config language: Lua when `~/.config/hypr/hyprland.lua`
exists or the running Hyprland is 0.57 or later, hyprlang when only `hyprland.conf` exists
(or the running Hyprland is older). Without either file and without a running Hyprland it
uses Lua. Hyprland 0.57 ignores `hyprland.conf`, so setup never edits a leftover
`hyprland.conf` when `hyprland.lua` is in use. Then it does the following and prints each
change:

1. Writes the binds and the overlay submaps (plus the autostart with `--autostart`). With a
   Lua config this is
   `~/.config/hypr/poe2-pricer.lua`:

   ```lua
   hl.bind("CTRL + D", hl.dsp.exec_cmd("poe2-pricer trigger check --forward 'CTRL, D'"))
   hl.bind("CTRL + ALT + D", hl.dsp.exec_cmd("poe2-pricer trigger details --forward 'CTRL ALT, D'"))
   hl.define_submap("poe2-pricer", function()
       hl.bind("escape", hl.dsp.exec_cmd("poe2-pricer trigger close"))
       hl.bind("return", hl.dsp.exec_cmd("poe2-pricer trigger details"))
       hl.bind("CTRL + D", hl.dsp.exec_cmd("poe2-pricer trigger check --forward 'CTRL, D'"))
       hl.bind("CTRL + ALT + D", hl.dsp.exec_cmd("poe2-pricer trigger details --forward 'CTRL ALT, D'"))
       hl.bind("mouse:272", hl.dsp.exec_cmd("poe2-pricer trigger click"), { non_consuming = true })
       hl.bind("mouse:273", hl.dsp.exec_cmd("poe2-pricer trigger click"), { non_consuming = true })
   end)
   hl.define_submap("poe2-pricer-details", function()
       hl.bind("CTRL + D", hl.dsp.exec_cmd("poe2-pricer trigger check --forward 'CTRL, D'"))
       hl.bind("CTRL + ALT + D", hl.dsp.exec_cmd("poe2-pricer trigger details --forward 'CTRL ALT, D'"))
       hl.bind("mouse:272", hl.dsp.exec_cmd("poe2-pricer trigger click"), { non_consuming = true })
       hl.bind("mouse:273", hl.dsp.exec_cmd("poe2-pricer trigger click"), { non_consuming = true })
   end)
   ```

   With a hyprlang config (Hyprland 0.56 and older) it is `~/.config/hypr/poe2-pricer.conf`:

   ```
   bind = CTRL, D, exec, poe2-pricer trigger check --forward 'CTRL, D'
   bind = CTRL ALT, D, exec, poe2-pricer trigger details --forward 'CTRL ALT, D'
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

   The hotkeys come from `hotkey_check` / `hotkey_details` in `config.toml`; run
   `poe2-pricer setup` again after changing them. Each bind passes its own hotkey with
   `--forward`, so the daemon passes exactly that key on to non-game windows.
   With `--autostart` the snippet also ends with `hl.on("hyprland.start", ...)` /
   `exec-once = poe2-pricer daemon` (left out when `poe2-pricer.service` is enabled in
   systemd). Running setup again without the flag takes it out.
2. Loads the snippet from your Hyprland config: appends `require("poe2-pricer")` to
   `~/.config/hypr/hyprland.lua`, or `source = ~/.config/hypr/poe2-pricer.conf` to
   `~/.config/hypr/hyprland.conf`, if no such line exists. The original file is backed up
   once to `hyprland.lua.poe2-pricer.bak` / `hyprland.conf.poe2-pricer.bak`. If the file doesn't
   exist, setup tells you which line to add instead of creating one.
3. Writes the app launcher entry `~/.local/share/applications/poe2-pricer.desktop` and its
   icon, unless the package installed them to `/usr/share` (a copy setup wrote earlier is
   then removed so it doesn't hide the package's). A file of the same name you wrote
   yourself is left alone.
4. Writes `~/.config/poe2-pricer/config.toml` with every key and its default, only if it doesn't
   exist yet.
5. If Hyprland is running: reloads its config (with `--autostart` it also starts the daemon
   unless one is already running).

`--uninstall` removes the `require` / `source` lines, `poe2-pricer.lua` / `poe2-pricer.conf`
(both flavors, in case you migrated) and the launcher entry and icon setup wrote, then
reloads Hyprland. Your `config.toml` stays. A running poe2-pricer keeps running until you
quit it (`poe2-pricer trigger quit`).

### Starting and stopping

- **Start:** open "poe2-pricer" from the app launcher (or run `poe2-pricer app`). A small
  window says it is running and which hotkeys to use; you can move it to another
  workspace.
- **Stop:** close that window (or press its Quit button, or Ctrl+Q). Everything stops; the
  hotkeys go back to doing nothing in the game.
- Opening it again while it runs shows the running window instead of starting a second
  copy (Hyprland may only mark it urgent if it is on another workspace). If a background
  daemon (`poe2-pricer daemon`, from an older autostart or the systemd unit) is running,
  the app asks it to quit and takes over.

While poe2-pricer is not running, the hotkeys still reach other programs; in the game a
notification says it is not running.

**Upgrading from v0.2.0 or older:** run `poe2-pricer setup` again; it removes the old
login autostart. If you enabled the systemd unit, disable it with
`systemctl --user disable --now poe2-pricer.service`.

### systemd user unit (optional)

Only if you want poe2-pricer running all the time without a window: run the daemon as a
systemd user service (Omarchy starts Hyprland through uwsm, which provides
`graphical-session.target`). The PKGBUILD installs the unit, not enabled, to
`/usr/lib/systemd/user/poe2-pricer.service`:

```sh
systemctl --user enable --now poe2-pricer.service
```

With a cargo install the unit is not installed. Copy it and point `ExecStart` at your binary:

```sh
mkdir -p ~/.config/systemd/user
sed "s|^ExecStart=.*|ExecStart=$HOME/.cargo/bin/poe2-pricer daemon|" packaging/poe2-pricer.service \
  > ~/.config/systemd/user/poe2-pricer.service
systemctl --user daemon-reload
systemctl --user enable --now poe2-pricer.service
```

If a second daemon is started anyway, it sees the first, logs that and exits with status 0,
so systemd does not keep restarting it.

## Usage

Start poe2-pricer from the app launcher first (see [Starting and stopping](#starting-and-stopping)).

1. Hover an item in the game and press **Ctrl+D**. The overlay shows the item, a spinner,
   then the estimate, the price range, how many are listed, the cheapest listings and a link
   to the same search on the trade site.
2. **Enter** (or **Ctrl+Alt+D**) opens the details view: toggle mods and the DPS/defence
   totals (gold rows at the top), edit minimum values, press **Search**. **Esc** or a **click anywhere outside the card** closes the overlay (the
   click still goes to the game).
3. The overlay also closes on the next check or after `overlay_timeout_s` seconds (paused
   while the mouse is over it).

While the overlay is open, **your other Hyprland binds are paused** (workspace switching,
closing windows, launchers, ...) and Enter does not reach the game chat: the daemon enters
the Hyprland submap `poe2-pricer`, where only Esc, Enter, the two hotkeys and mouse clicks
are bound (the details view uses `poe2-pricer-details`, where typed keys go to the card).
Keys you have not bound in Hyprland still go to the game. Close the card (Esc, a click
outside it, or the timeout) to get your binds back. To keep a bind working while the overlay
is up, add it inside those submaps in `poe2-pricer.lua` / `poe2-pricer.conf` (setup rewrites
that file, so keep a copy). After updating poe2-pricer, run `poe2-pricer setup` again so the
snippet matches the new version.

What happens on a hotkey press: Hyprland runs `poe2-pricer trigger check --forward 'CTRL, D'`,
which sends one message to the daemon over `$XDG_RUNTIME_DIR/poe2-pricer.sock`. The daemon checks
that the game window is focused (otherwise it passes the pressed hotkey on to the focused
window, so Ctrl+D keeps working elsewhere), puts a placeholder on the clipboard, sends
**Ctrl+Alt+C** (the game's "advanced copy") to the game window, waits up to 400 ms for the
item text, and prices it. With `daemon --no-gui` the submap is never entered.

Without the overlay:

```sh
poe2-pricer check item.txt          # or: wl-paste | poe2-pricer check
poe2-pricer check --json item.txt
poe2-pricer gui                     # paste window
```

## Configuration reference

`~/.config/poe2-pricer/config.toml` (respects `$XDG_CONFIG_HOME`). Every key is optional; missing
keys use the defaults below. A malformed file or a value outside the listed choices of
`listing_status`, `display_currency`, `backend` or `trigger_mode` is an error (poe2-pricer tells
you where). Unknown keys (e.g. a typo) are ignored with a warning.

| Key | Default | Meaning |
|---|---|---|
| `league` | `"auto"` | League id, or `"auto"` for the current softcore trade league. |
| `game_window_class` | `"steam_app_2694490"` | Window class of the game (Steam/Proton under XWayland). |
| `game_window_title` | `"Path of Exile 2"` | The game is also detected when the window title is exactly this (Proton's Wayland driver uses a different class). |
| `item_header` | `"Item Class:"` | First line of copied item text. Change it for localized game clients. |
| `roll_tolerance` | `0.9` | Filter minimum = the item's value × this (mods, DPS and defence totals). |
| `listing_status` | `"online"` | `"online"`, `"securable"` (instant buyout) or `"any"`. |
| `collapse_listings` | `true` | Show one listing per seller. |
| `display_currency` | `"auto"` | Show prices in `"exalted"`, `"divine"` or `"chaos"`. `"auto"` shows exalted below one divine and divine above. |
| `divine_threshold_exalted` | `0.0` | With `"exalted"`: show prices in divine once they reach this many exalted. `0` = never. |
| `restore_clipboard` | `false` | Put your previous clipboard text back after copying an item. Only text can be put back: after copying over an image or files, the item text stays. |
| `overlay_timeout_s` | `8` | Close the overlay after this many seconds. |
| `contact` | `""` | Contact info (email or forum name) added to the User-Agent (`poe2-pricer/<version> (contact: ...)`) so GGG can reach you. |
| `hotkey_check` | `"CTRL, D"` | Check hotkey, as `"Ctrl+D"` or Hyprland's `"CTRL, D"`. Re-run `poe2-pricer setup` after changing it. |
| `hotkey_details` | `"CTRL ALT, D"` | Details hotkey, same form. |
| `backend` | `"auto"` | Desktop to use: `"auto"` (detect it), `"hyprland"`, `"sway"`, `"kde"`, `"gnome"`, `"xfce"`, `"wlroots"` or `"x11"`. |
| `trigger_mode` | `"auto"` | What starts a check: `"hotkey"`, or `"copy"` (copy the item in game and poe2-pricer prices it). `"auto"` is copy on GNOME and hotkey everywhere else. |
| `[endpoints] trade_api` | `"https://www.pathofexile.com/api/trade2"` | Trade API base, no trailing slash. |
| `[endpoints] trade_site` | `"https://www.pathofexile.com/trade2"` | Trade website base for "open on trade site" links. |
| `[endpoints] ninja_api` | `"https://poe.ninja/poe2/api/economy"` | poe.ninja PoE2 economy API base. |
| `[endpoints] realm` | `"poe2"` | Trade realm. |

Change the endpoints only if GGG or poe.ninja move their APIs. Cached trade data and prices
live in `~/.cache/poe2-pricer/`.

## CLI reference

| Command | What it does |
|---|---|
| `poe2-pricer parse [FILE]` | Parse item text (file, or stdin when omitted / `-`) and print the item as JSON, with trade stat ids. |
| `poe2-pricer check [FILE] [--json]` | Parse, build the trade query and price the item. Prints label, estimate, range, number listed, cheapest listings, notes and the trade URL; `--json` prints item, query plan and result. |
| `poe2-pricer app` | What the launcher runs: the daemon with the overlay plus a small window. Runs until that window is closed. Started again, it shows the running window. |
| `poe2-pricer daemon [--no-gui]` | Run the daemon without a window: socket, Hyprland integration, clipboard and the overlay. `--no-gui` logs results instead of showing the overlay. |
| `poe2-pricer trigger <check\|details\|close\|click\|show\|quit\|ping> [--text FILE] [--forward HOTKEY]` | Send one command to the daemon (this is what the Hyprland binds run). `check --text FILE` prices the text in FILE instead of copying from the game. `check`/`details --forward 'MODS, KEY'` names the hotkey that was pressed, which is passed on when the game is not focused (default: the hotkey from `config.toml`). `click` closes the overlay unless the pointer is over it (bound to mouse clicks by setup). `show` brings the app window to the front, `quit` stops the running poe2-pricer. `ping` prints the daemon version. |
| `poe2-pricer gui` | Fallback window: paste item text and press Check. Needs no Hyprland. |
| `poe2-pricer setup [--uninstall] [--dry-run] [--autostart]` | Install or remove the Hyprland binds and the launcher entry (see above). |

Exit codes:

| Code | Meaning |
|---|---|
| `0` | Success. Also `daemon` when another daemon is already running, and `app` when it showed the running window. |
| `1` | Error (daemon not running, network, invalid config, unsupported item, ...). |
| `2` | The input is not a Path of Exile 2 item (`parse`, `check`, `trigger check --text`). |

Logging goes to stderr; set `RUST_LOG` (for example `RUST_LOG=debug poe2-pricer daemon`) for more
detail. The default level is `info`.

## Troubleshooting

**Nothing happens when I press the hotkey.**
Is poe2-pricer running (its window open)? Run `poe2-pricer trigger ping`. To see the log,
start it with `poe2-pricer app` in a terminal. Check that `hyprland.lua` has
`require("poe2-pricer")` (Hyprland 0.57+) or `hyprland.conf` sources `~/.config/hypr/poe2-pricer.conf`
(older versions; `poe2-pricer setup` adds either), that `hyprctl configerrors` is empty, and that
no other bind uses the same keys (`hyprctl binds`). If you upgraded to Hyprland 0.57, run
`poe2-pricer setup` again: the old `poe2-pricer.conf` is no longer read.

**The overlay is not visible.**
Switch the game to Windowed Fullscreen / Borderless. Make sure poe2-pricer runs with the GUI
(`poe2-pricer app` or `poe2-pricer daemon`, not `--no-gui`) inside the Hyprland session, so
`WAYLAND_DISPLAY` is set.
If the overlay still doesn't work on your setup, use `poe2-pricer gui` and paste the item text.

**"No item under cursor".**
The game didn't put item text on the clipboard within 400 ms. Hover the item itself (not
the stash tab background) and try again. Check that Ctrl+Alt+C copies the item in the game:
press it manually, then run `wl-paste`. The text must start with `Item Class:`; for a
localized client set `item_header` to the first words of the copied text.

**My hotkey stopped working in other programs.**
A Hyprland `bind` takes the key everywhere; poe2-pricer passes it on to non-game windows with
`sendshortcut`. If an app doesn't accept that, pick a combination nothing else uses
(`hotkey_check` / `hotkey_details`, then `poe2-pricer setup`).

**Wrong window class / the game is not detected.**
Focus the game, then in a terminal run `sleep 3; hyprctl activewindow` and switch back to the
game within 3 seconds. Use the `class:` value for `game_window_class` (or the
`title:` for `game_window_title`) in `config.toml`. The title must match exactly, so a
browser tab titled "Path of Exile 2 …" does not count as the game.

**"rate limited, retry in N s".**
The trade API limits searches per IP address: at the time of writing 5 per 10 seconds, 15
per minute, 30 per 5 minutes and 600 per 6 hours, shared with the trade website in your
browser. Each check costs one search (two when nothing matches and the search is widened)
and up to two fetches. poe2-pricer stays under the limits so you don't get locked out
(unless the trade website in your browser uses them up at the same time): waits up to 10
seconds happen automatically (the card says "Waiting for the trade site…"), longer ones (or
ones that would take a check past 20 seconds) show a countdown. Checking the same item again
within 5 minutes costs nothing, and currency is priced from poe.ninja without the trade API.
There is no way around GGG's limits; tools that try (several IPs or accounts) break the
terms of service. The details view searches only when you press Search, and identical
searches within 5 minutes come from a cache.

**Esc or Enter stopped working in the game.**
The overlay submap is still active (for example after the daemon crashed). Any
`poe2-pricer trigger` resets it when the daemon isn't running; by hand it is
`hyprctl dispatch 'hl.dsp.submap("reset")'` on Hyprland 0.57+ and
`hyprctl dispatch submap reset` on older versions.

**"another poe2-pricer is already running and could not be stopped".**
The app could not take over from a running daemon, usually one from v0.2.0 or older that
doesn't understand the quit request. Stop it with `pkill -x poe2-pricer` and open the app
again; run `poe2-pricer setup` so the old login autostart is gone.

**poe2-pricer starts at login.**
Run `poe2-pricer setup` (without `--autostart`), and if `systemctl --user is-enabled
poe2-pricer.service` says enabled: `systemctl --user disable --now poe2-pricer.service`.

## Known limitations (v0.3.0)

- DPS and defence filters use the item's current values (not normalized to 20% quality).
- Waystone properties (tier, item quantity, ...) are not used as trade filters yet.
- The Hyprland 0.57+ Lua config was written against the Hyprland source and checked with
  tests, not yet on a live 0.57 session. Please open an issue if `poe2-pricer setup` produces
  a config error.
- English game client only out of the box (`item_header` helps, but mod matching expects
  English text).

## Terms of service

poe2-pricer does the same thing as the long-standing community trade tools:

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
- Grinding Gear Games: the official trade API at pathofexile.com. Currency icons are
  downloaded at runtime from the game's CDN into `~/.cache/poe2-pricer/icons/` and are not
  part of this repository.
- [Cinzel](https://github.com/NDISCOVER/Cinzel), copyright The Cinzel Project Authors (SIL Open Font License 1.1,
  `assets/fonts/Cinzel-OFL.txt`), embedded in the binary for titles.

## License

MIT, see `LICENSE`. The bundled Cinzel font is under the SIL Open Font License 1.1.
