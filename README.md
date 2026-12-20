# poe2-pricer

A native price checker for **Path of Exile 2** on Linux. Hover an item in the game, press a
hotkey, and a price card appears at the cursor. It was made for Hyprland (Omarchy) and also
runs on sway, KDE Plasma, GNOME, XFCE and other Xorg desktops.

![poe2-pricer price cards: a corrupted unique at 3.2 divine, a rare with the details view open, a stack of currency with its 7-day trend and a cheap normal helmet](docs/screenshots/showcase.png)

*Sample data, rendered by the showcase test (`src/ui/showcase.rs`).*

## What it does

- Copies the hovered item with the game's own Ctrl+Alt+C, prices it and shows the estimate,
  the price range, how many are listed, the cheapest listings and a link to the same search
  on the trade site.
- Prices come from the official trade site (pathofexile.com/trade2), and from poe.ninja for
  currency and the other items it lists.
- Searches like a trader would: weapons by physical or elemental DPS, armour by its defences
  (both at 20% quality, as the trade site compares them), plus the mods that matter. The
  details view lets you change every filter and search again.
- The game keeps keyboard focus while the card is open.
- One Rust binary with a GTK 4 card. Starts from your app launcher and stops when you close
  its window: no background service, nothing started at login unless you ask for it.
- Without the overlay: a paste window (`poe2-pricer gui`) and a CLI
  (`poe2-pricer check < item.txt`).

## Quick start

On Arch Linux:

```sh
git clone https://github.com/pl0xuee/poe2-pricer.git
cd poe2-pricer/packaging
makepkg -si
poe2-pricer setup
```

Then open "poe2-pricer" from your app launcher, hover an item in the game and press
**Ctrl+D** (**Ctrl+Alt+D** opens the details view). On GNOME the default is copy mode
instead: press **Ctrl+Alt+C** over the item.

If something doesn't work, run `poe2-pricer doctor`.

## Supported desktops

The game must run in **Windowed** or **Borderless** mode, not exclusive fullscreen.

| Desktop | Check starts with | Price card | Esc / Enter on the card | Click outside closes it | Testing |
|---|---|---|---|---|---|
| Hyprland | Hyprland binds | overlay at the cursor | yes | yes | main target |
| sway | hotkeys taken while the game is focused | overlay at the cursor | yes | no | headless sway |
| KDE Plasma (Wayland) | hotkeys taken while the game is focused | overlay at the cursor | yes | no | none yet |
| GNOME (Wayland) | copy mode | normal window | once the card has focus | no | none yet |
| XFCE and other Xorg desktops | hotkeys taken while the game is focused | popup at the cursor | yes | no | Xvfb |
| Other Wayland compositors | hotkeys taken while the game is focused | overlay where the compositor has layer-shell | yes | no | none yet |

- **GNOME has no overlay.** The card opens as a normal window that GNOME places, and it may
  not stay above the game. The default there is copy mode (`trigger_mode = "copy"`).
- **KDE Plasma and GNOME** may ask once per session to allow remote input when you use
  hotkeys: poe2-pricer needs it to send Ctrl+Alt+C to the game. Copy mode needs no permission.
- **Click outside to close** only works on Hyprland.
- Outside Hyprland the game has to run under Xwayland, which is the Proton default. A game
  started with `PROTON_ENABLE_WAYLAND=1` only works on Hyprland; `doctor` warns about it.
- sway and Xorg are covered by automated tests in a headless sway session and on Xvfb. KDE
  Plasma, GNOME, XFCE and other compositors have not been tried on a real session yet; please
  open an issue with the output of `poe2-pricer doctor` if something is off there.

[docs/setup.md](docs/setup.md) describes what `poe2-pricer setup` changes on each desktop.

## Install

### Arch package

`packaging/PKGBUILD` builds the tagged release from GitHub, as in the quick start.
`packaging/git/PKGBUILD` (`poe2-pricer-git`) builds the latest commit on GitHub; set
`POE2_PRICER_REPO=file:///path/to/your/clone` to build a local clone's committed `HEAD`
instead.

The package installs `/usr/bin/poe2-pricer`, the app launcher entry and icon, this README,
the licenses and a systemd user unit (not enabled). Hyprland, sway and the other desktop
tools are optional dependencies; `pacman -Qi poe2-pricer` lists what each one is for.

### Prebuilt binary

Each [release](https://github.com/pl0xuee/poe2-pricer/releases) has a
`poe2-pricer-<version>-x86_64-linux.tar.gz` built on Arch Linux. It needs `gtk4` and
`gtk4-layer-shell` installed, and a glibc at least as new as Arch's at release time.

```sh
v=0.4.1
url=https://github.com/pl0xuee/poe2-pricer/releases/download/v$v/poe2-pricer-$v-x86_64-linux.tar.gz
curl -LO "$url" -LO "$url.sha256"
sha256sum -c "poe2-pricer-$v-x86_64-linux.tar.gz.sha256"
tar xf "poe2-pricer-$v-x86_64-linux.tar.gz"
install -Dm755 "poe2-pricer-$v-x86_64-linux/poe2-pricer" ~/.local/bin/poe2-pricer
~/.local/bin/poe2-pricer setup
```

`setup` writes the launcher entry and icon to `~/.local/share` and uses the binary's full path
in everything it writes, so `~/.local/bin` doesn't need to be on your desktop's `PATH`.

### From source

```sh
sudo pacman -S --needed rust gtk4 gtk4-layer-shell pkgconf git
git clone https://github.com/pl0xuee/poe2-pricer.git && cd poe2-pricer
cargo install --locked --path .
poe2-pricer setup
```

This puts the binary in `~/.cargo/bin`. A CLI-only build without GTK (no card, no app window,
no `gui`) is `cargo install --locked --no-default-features --path .`; run it with
`poe2-pricer daemon --no-gui`, which logs the results.

## Starting and stopping

- **Start:** open "poe2-pricer" from the app launcher, or run `poe2-pricer app`. Its window
  shows whether everything is set up and which keys to press. You can move it to another
  workspace.
- **Stop:** close that window, press its Quit button or Ctrl+Q, or run
  `poe2-pricer trigger quit`.
- Opening it again while it runs shows the running window instead of starting a second copy.

While poe2-pricer is not running, its default hotkeys reach other programs as usual. With
the Hyprland binds, pressing one in the game shows a notification that poe2-pricer is not
running; with `--desktop-binds`, any press does.

To run it all the time without a window, use `poe2-pricer setup --autostart` (Hyprland and
sway) or the systemd user unit, which the package installs but does not enable:

```sh
systemctl --user enable --now poe2-pricer.service
```

With a cargo install or the prebuilt binary, copy `packaging/poe2-pricer.service` to
`~/.config/systemd/user/` and change `ExecStart` to the binary's path first. The unit needs the
session's `WAYLAND_DISPLAY` and `DISPLAY` in the systemd user environment, and
`HYPRLAND_INSTANCE_SIGNATURE` or `SWAYSOCK` on those desktops. Opening the app while the
service runs stops the service's daemon and takes over. XFCE and other Xorg sessions usually
don't start the unit; add `poe2-pricer daemon` to the desktop's autostart programs instead.

## Usage

1. Hover an item and press **Ctrl+D**. The card shows the item, then the estimate, its
   confidence, the price range, how many are listed and the cheapest listings.
2. **Enter** or **Ctrl+Alt+D** opens the details view: switch filters on and off, change
   minimum and maximum values, the item level, the listing status and more, then press
   **Search** (or Ctrl+Enter). A search runs only when you ask for it.
3. **Esc** closes the card. It also closes on the next check, after `overlay_timeout_s`
   seconds (paused while the mouse is over it), and on Hyprland on a click outside it (the
   click still reaches the game).

While the card is open on Hyprland or sway, your other compositor binds pause, so Esc and
Enter go to the card instead of the game. They come back when the card closes.

**Copy mode** (`trigger_mode = "copy"`, the default on GNOME): there is no hotkey. Press
Ctrl+Alt+C over an item in the game, and poe2-pricer prices the item text that lands on the
clipboard. Item text copied in other windows is ignored.

**The app window** has three pages: Status (what works on this desktop, with a button that
runs the setup), Recent (the last 30 checks, each with its card, Search again and Check
clipboard) and Settings (the common `config.toml` values, applied when you save).

**Without the overlay:**

```sh
poe2-pricer check item.txt          # or: wl-paste | poe2-pricer check
poe2-pricer check --json item.txt   # item, search and result as JSON
poe2-pricer gui                     # paste window
```

`poe2-pricer --help` lists every command. Exit codes: `0` success, `1` error, `2` the input
is not a Path of Exile 2 item.

## Configuration

`~/.config/poe2-pricer/config.toml`, written by `setup` with every key and its default. The
keys people change most:

| Key | Default | |
|---|---|---|
| `league` | `"auto"` | the current challenge league |
| `hotkey_check`, `hotkey_details` | `"CTRL, D"`, `"CTRL ALT, D"` | run `poe2-pricer setup` again after changing them |
| `trigger_mode` | `"auto"` | `"hotkey"` or `"copy"`; auto is copy on GNOME |
| `listing_status` | `"online"` | also `"securable"` (instant buyout), `"available"`, `"onlineleague"`, `"any"` |
| `display_currency` | `"auto"` | exalted below one divine, divine above |
| `contact` | `""` | added to the User-Agent so GGG can reach you |

Every key is described in [docs/configuration.md](docs/configuration.md).

## Troubleshooting

Start with:

```sh
poe2-pricer doctor
```

It checks the desktop, the config, the hotkey binds, whether poe2-pricer is running, the game
window and the price APIs, one line each, and says what to do about a problem.

**Nothing happens when I press the hotkey.** Is poe2-pricer running (its window open)? To see
the log, start it from a terminal with `poe2-pricer app`. After changing the hotkeys or
updating poe2-pricer, run `poe2-pricer setup` again. On Hyprland check `hyprctl configerrors`
and that no other bind uses the same keys (`setup` warns about those).

**"No item under cursor".** The game put no item text on the clipboard within 400 ms. Hover
the item itself and try again. Check that Ctrl+Alt+C copies the item in the game: press it,
then paste somewhere. The text must start with `Item Class:`; for a game client in another
language set `item_header` to the first words of the copied text.

**The game is not recognised.** Run `poe2-pricer doctor` while the game runs; where the
desktop can list its windows, it names the ones that look like the game. On Hyprland, run
`sleep 3; hyprctl activewindow` and switch to the game within 3 seconds. Put the game's class
into `game_window_class`, or its exact title into `game_window_title`.

**The card doesn't show.** Switch the game to Windowed or Borderless. Run poe2-pricer inside
your desktop session (not over ssh or from a service without the session's environment). If
the card still doesn't show on your setup, `poe2-pricer gui` works everywhere.

**My hotkey stopped working in other programs.** On Hyprland with a hyprlang config
(`hyprland.conf`), a bind takes the key everywhere and poe2-pricer passes it on to other
windows. If an app doesn't accept that, pick keys nothing else uses. The Lua config and the
other desktops only take the keys while the game is focused.

**Esc or Enter stopped working in the game.** The card's key mode is still active, for example
after a crash. Any `poe2-pricer trigger` command resets it when poe2-pricer isn't running; by
hand it is `hyprctl dispatch 'hl.dsp.submap("reset")'` (Hyprland 0.57+),
`hyprctl dispatch submap reset` (older Hyprland) or `swaymsg mode default`.

**"rate limited, retry in N s".** See [Rate limits](#rate-limits-and-terms-of-service).

**poe2-pricer starts at login.** Run `poe2-pricer setup` without `--autostart`, and if
`systemctl --user is-enabled poe2-pricer.service` says enabled, run
`systemctl --user disable --now poe2-pricer.service`.

## Uninstall

In this order, so nothing is left in your desktop config:

1. Quit poe2-pricer: `poe2-pricer trigger quit`.
2. `poe2-pricer setup --uninstall` removes the binds, the shortcuts it added, the autostart and
   the launcher entry it wrote. Your `config.toml` stays.
3. If you enabled it: `systemctl --user disable --now poe2-pricer.service`.
4. Remove the program: `sudo pacman -R poe2-pricer` (or `poe2-pricer-git`),
   `cargo uninstall poe2-pricer`, or delete `~/.local/bin/poe2-pricer`.
5. Optional: delete `~/.config/poe2-pricer` and `~/.cache/poe2-pricer`.

If the package is already gone, reinstall it and run step 2, or remove the files listed in
[docs/setup.md](docs/setup.md) by hand.

## Rate limits and terms of service

The trade API limits requests per IP address, shared with the trade website in your browser.
At the time of writing, searches are limited to 5 per 10 seconds, 15 per minute, 30 per
5 minutes and 600 per 6 hours. A check costs one search (two when nothing matches and the
search is widened) and up to two fetches. poe2-pricer reads the limits from the API's
replies and never sends a request that would break them: waits up to 10 seconds happen on
their own (the card says "Waiting for the trade site…"), longer ones show a countdown. The
same search within 5 minutes comes from a cache, the details view searches only when you press
Search, and currency is priced from poe.ninja without the trade API. There is no way around
GGG's limits; tools that try break the terms of service.

poe2-pricer does what the long-standing community trade tools do:

- one copy keystroke (Ctrl+Alt+C) per hotkey press, sent to the game window and nothing else,
  on every desktop: through Hyprland, or through XTEST on the X server the game runs on. In
  copy mode it sends no keys at all;
- it reads only the clipboard, never game memory, and injects nothing into the game;
- it uses only public trade and poe.ninja data, with a descriptive User-Agent;
- no automated in-game actions, no trading or whisper automation.

poe2-pricer is a fan-made tool. It is not made by, affiliated with or endorsed by Grinding
Gear Games. Path of Exile is a trademark of Grinding Gear Games.

## Known limitations

- English game client only out of the box (`item_header` helps, but mod matching expects
  English text).
- The Hyprland 0.57+ Lua config was written against the Hyprland source and checked with
  tests, not yet on a live 0.57 session. Please open an issue if `setup` produces a config
  error.
- Bulk currency exchange prices are not used; currency is priced from poe.ninja.
- Timeless jewels, relics and precursor tablets get no special search yet.

## Credits

- [Exiled Exchange 2](https://github.com/Kvan7/Exiled-Exchange-2) (MIT): reference for the
  trade API usage and source of item-text test fixtures.
- [poe.ninja](https://poe.ninja): currency prices and exchange rates.
- Grinding Gear Games: the official trade API at pathofexile.com. Currency icons are
  downloaded at runtime from the game's CDN into `~/.cache/poe2-pricer/icons/` and are not
  part of this repository.
- [Cinzel](https://github.com/NDISCOVER/Cinzel), copyright The Cinzel Project Authors (SIL
  Open Font License 1.1, `assets/fonts/Cinzel-OFL.txt`), embedded in the binary for titles.

Architecture notes for contributors are in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md), and
how to build and test in [CONTRIBUTING.md](CONTRIBUTING.md). Changes are listed in
[CHANGELOG.md](CHANGELOG.md).

## License

MIT, see `LICENSE`. The bundled Cinzel font is under the SIL Open Font License 1.1.
