# Changelog

All notable changes to poe2-pricer. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and versions follow
[Semantic Versioning](https://semver.org/).

## [Unreleased]

## [0.4.1] - 2026-12-20

### Changed

- Prices on the card and in the Recent list spell out the currency ("2.9 Divine Orb"), with
  the icon in front when it is cached. Listing rows, the range, the converted price, the
  stack line and the traded volume showed only the icon or a short form ("div", "ex"), so
  the name was only visible on hover.

## [0.4.0] - 2026-12-19

### Added

- Support for sway, KDE Plasma, GNOME, XFCE, other Xorg desktops and other Wayland
  compositors. `poe2-pricer setup` sets up each of them; the README has a table of what works
  where.
- On Xorg the card opens as a popup at the cursor.
- Copy mode (`trigger_mode = "copy"`, the default on GNOME): press the game's Ctrl+Alt+C over
  an item and poe2-pricer prices it, with no hotkey and no key sent to the game.
- `poe2-pricer doctor` checks the desktop, the config, the binds, the game window and the price
  APIs, and says what to do about each problem.
- `backend` and `trigger_mode` config keys.
- Searches use the item's states (sanctified, mirrored, twice corrupted, fractured and
  others), weapon DPS and defences at 20% quality, waystone properties, and energy shield and movement speed
  totals.
- Unidentified uniques are searched by name when only one unique uses their base type; unique
  rolls and corrupted enchantments in the top quarter of their range are searched for.
- Listings from the same seller can be collapsed into one (`collapse_listings`), and up to 20
  listings are shown.
- The card says how confident the estimate is and why, shows the 7-day trend and trade volume
  from poe.ninja, the seller's status and negotiable prices.
- Errors on the card say what went wrong (no connection, timeout, rate limit, maintenance)
  and have a Retry button; a long rate limit shows a countdown.
- The app window has Status, Recent and Settings pages. Settings saves only the keys you
  edited and keeps your comments in `config.toml`. A broken config opens a window that says
  what is wrong.
- Hyprland: binds have descriptions, `setup` warns about other binds on the same keys, and
  with the Lua config the app window floats and the card appears without an animation.
- Release tarball with a prebuilt binary, and a CHANGELOG.

### Changed

- Hyprland is no longer required; it is an optional dependency of the package.
- Hyprland 0.57+ (Lua config): the hotkeys are only active while the game is focused, so other
  programs keep them.
- `display_currency` defaults to `"auto"`: exalted below one divine, divine above.
- Gem searches no longer require the gem's sockets.
- Release builds are smaller (stripped, link-time optimised).

### Fixed

- `restore_clipboard` no longer clears an image or files on the clipboard after a check.
- Changing `contact` while poe2-pricer runs no longer forgets a rate limit in progress.

## [0.3.0] - 2026-12-15

### Added

- `poe2-pricer app`: starts poe2-pricer with a small window. Closing the window, its Quit
  button or Ctrl+Q stops everything. Opening it again shows the running window.
- App launcher entry and icon, installed by the package or written to `~/.local/share` by
  `setup`.
- `poe2-pricer trigger show` and `poe2-pricer trigger quit`.

### Changed

- `setup` no longer starts poe2-pricer at login; `--autostart` turns that on. Running `setup`
  again removes an old autostart and points out an enabled systemd unit.

## [0.2.0] - 2026-12-14

### Added

- Weapons are searched by physical or elemental DPS and armour by its armour, evasion and
  energy shield totals.
- A click outside the card closes it (Hyprland).
- Short rate limits are waited out instead of failing the check.
- Listings and the estimate show the currency's full name next to its icon.

### Fixed

- A second daemon is refused.
- Without a running daemon, the hotkey resets the key mode and reaches other windows instead
  of sending repeated notifications.
- The game window title must match exactly, so a browser tab no longer counts.
- League `"auto"` is retried on the first check when there was no network at startup.
- Unidentified items search unidentified listings only; stacked listings are priced per unit.

## [0.1.0] - 2026-12-14

### Added

- First release: a GTK 4 layer-shell price card at the cursor for Path of Exile 2 on Hyprland,
  started by a hotkey that copies the hovered item.
- Prices from the official trade site and from poe.ninja for currency.
- Details view to change the search filters and search again.
- Paste window (`poe2-pricer gui`) and CLI (`poe2-pricer check`).
- `poe2-pricer setup` for Hyprland's hyprlang and Lua configs.
- Arch Linux PKGBUILDs for the tagged release and the latest commit.

[Unreleased]: https://github.com/pl0xuee/poe2-pricer/compare/v0.4.1...HEAD
[0.4.1]: https://github.com/pl0xuee/poe2-pricer/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/pl0xuee/poe2-pricer/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/pl0xuee/poe2-pricer/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/pl0xuee/poe2-pricer/compare/v0.1.0...v0.2.0
[0.1.0]: https://github.com/pl0xuee/poe2-pricer/releases/tag/v0.1.0
