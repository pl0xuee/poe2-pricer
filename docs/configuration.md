# Configuration

poe2-pricer reads `~/.config/poe2-pricer/config.toml` (or `$XDG_CONFIG_HOME/poe2-pricer/`).
`poe2-pricer setup` writes it with every key, its default and a comment, if it doesn't exist
yet. Every key is optional; a missing key uses its default.

Most keys can also be changed on the Settings page of the app window. Saving there changes only
the keys you edited and keeps your comments, and the running poe2-pricer uses the new values
right away. After editing the file by hand, restart poe2-pricer.

A file that is not valid TOML, or a value outside the listed choices of `listing_status`,
`display_currency`, `backend` or `trigger_mode`, is an error: the app window shows it with
the line, and the CLI prints it. Unknown keys (a typo, or a key from a newer version) are
ignored with a warning in the log.

## Keys

| Key | Default | Meaning |
|---|---|---|
| `league` | `"auto"` | Trade league id, for example `"Standard"`. `"auto"` is the current challenge league: the first league in the trade site's list that is not Standard, hardcore or SSF. |
| `game_window_class` | `"steam_app_2694490"` | Window class of the game (Steam under Proton). |
| `game_window_title` | `"Path of Exile 2"` | The game is also recognised when its window title is exactly this. A browser tab called "Path of Exile 2 - Trade" does not match. |
| `item_header` | `"Item Class:"` | Start of the first line of copied item text. Change it for a game client in another language. |
| `roll_tolerance` | `0.9` | Search minimum = the item's value × this, for mods and for DPS and defence totals. Whole values below 10 are searched exactly. A value outside 0–1 uses 0.9. |
| `listing_status` | `"online"` | Which listings to search, as on the trade site: `"online"` (in person, seller online), `"onlineleague"` (in person, seller online in the league), `"securable"` (instant buyout), `"available"` (instant buyout and in person) or `"any"`. |
| `collapse_listings` | `true` | Show one listing per seller, like "Collapse Listings by Account" on the trade site. |
| `display_currency` | `"auto"` | Currency prices are shown in: `"exalted"`, `"divine"` or `"chaos"`. `"auto"` shows exalted, and divine once the price is worth at least one divine. |
| `divine_threshold_exalted` | `0.0` | Only with `display_currency = "exalted"`: show divine once a price reaches this many exalted. `0` means never. |
| `restore_clipboard` | `false` | After a hotkey check, put back the text that was on the clipboard before. Only text can be put back: if the clipboard held an image or files, the item text stays. |
| `overlay_timeout_s` | `8` | Close the price card after this many seconds. The timer pauses while the mouse is over the card and stops in the details view. `0` means never. |
| `contact` | `""` | Contact info (an email address or forum name) added to the User-Agent of every request, `poe2-pricer/<version> (contact: ...)`, so GGG can reach you if something goes wrong. |
| `hotkey_check` | `"CTRL, D"` | Hotkey for a price check, written as `"Ctrl+D"` or Hyprland's `"CTRL, D"`. Modifiers: Ctrl, Alt, Shift, Super. Run `poe2-pricer setup` again after changing it (the app window's Update hotkeys button does the same). |
| `hotkey_details` | `"CTRL ALT, D"` | Hotkey for a price check that opens the details view, in the same form. |
| `backend` | `"auto"` | Desktop integration: `"auto"` detects the desktop. To choose one yourself: `"hyprland"`, `"sway"`, `"kde"`, `"gnome"`, `"xfce"`, `"wlroots"` (another Wayland compositor) or `"x11"` (another Xorg desktop). |
| `trigger_mode` | `"auto"` | What starts a check: `"hotkey"`, or `"copy"` (you press Ctrl+Alt+C over an item in the game and poe2-pricer prices what lands on the clipboard). `"auto"` is copy on GNOME and hotkey everywhere else. |

The `[endpoints]` table holds the API locations. Change them only if GGG or poe.ninja move their
APIs.

| Key | Default | Meaning |
|---|---|---|
| `trade_api` | `"https://www.pathofexile.com/api/trade2"` | Trade API base, no trailing slash. |
| `trade_site` | `"https://www.pathofexile.com/trade2"` | Trade website base, for the "open on trade site" links. |
| `ninja_api` | `"https://poe.ninja/poe2/api/economy"` | poe.ninja Path of Exile 2 economy API base. |
| `realm` | `"poe2"` | Trade realm. |

## Other files

- `~/.cache/poe2-pricer/`: trade data tables, the league list, poe.ninja prices and currency
  icons. Safe to delete; poe2-pricer downloads them again.
- `$XDG_RUNTIME_DIR/poe2-pricer.sock`: the socket `poe2-pricer trigger` talks to while
  poe2-pricer runs.
- Logs go to stderr. Set `RUST_LOG` for more detail, for example
  `RUST_LOG=debug poe2-pricer app`. The default level is `info`.
