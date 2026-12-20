# poe2-pricer architecture

How the pieces fit together. The module docs in the code have the details and are the
reference when this file and the code disagree.

## Overview

```
Hyprland bind / desktop shortcut ─► poe2-pricer trigger ─(unix socket)─┐
X11 key grab while the game is focused ────────────────────────────────┤
item text copied in the game (copy mode) ──────────────────────────────┤
                                                                       ▼
                                                     daemon core (tokio, background thread)
                                                       ├─ Backend: focus, pointer, keys, clipboard,
                                                       │           modal keys, hotkeys, links
                                                       ├─ Engine:  parser, query plan, trade client
                                                       │           with rate limiter, poe.ninja cache
                                                       └─ UI (GTK, main thread): price card,
                                                                  app window, paste window
```

One binary does everything:

- `poe2-pricer app` runs the daemon, the price card and the app window, and stops when the
  window closes. `daemon` is the same without the window (`--no-gui` also without the card),
  and `gui` is the paste window with the same engine.
- `trigger` is a short-lived client: it sends one `protocol::Command` as JSON to
  `$XDG_RUNTIME_DIR/poe2-pricer.sock` and exits. When nothing listens, it resets the card's key
  mode and passes a `--forward` hotkey on to a non-game window; pressed in the game, it shows
  a "not running" notification.
- `parse` and `check` run the engine once on text from a file or stdin. `setup` and `doctor`
  work without a running daemon.

Only one daemon runs at a time (a lock file next to the socket). `app` asks a running windowless
daemon to quit and takes over; a second `app` asks the first to show its window.

In the daemon, GTK owns the main thread. A tokio runtime with two worker threads runs on a
background thread; the core loop there owns all state (engine, shown item, running checks)
and talks to the UI over two `async-channel`s: `UiEvent` to the UI, `UiRequest` back
(`protocol.rs`). Blocking calls (the clipboard crate, x11rb) run on tokio's blocking pool.

## Modules

| Path | What it does |
|---|---|
| `main.rs` | CLI (clap), exit codes, the `trigger` fallback without a daemon |
| `config.rs` | `config.toml`: defaults, validation, saving edited keys with `toml_edit` |
| `model.rs` | Shared types: `Item`, `QueryPlan`, `PriceResult`, `Note`, ... |
| `protocol.rs` | Socket commands and replies, UI events and requests |
| `keycombo.rs` | One hotkey type, parsed from `"Ctrl+D"` or `"CTRL, D"`, rendered per desktop |
| `icons.rs` | Currency icons from the game's CDN, cached on disk |
| `parser/` | Item text to `Item` (`text.rs`), DPS and defence totals (`props.rs`), mod text to trade stat ids (`stats.rs`) |
| `pricing/` | `Engine` (`mod.rs`), default query plans, search JSON and widening (`query.rs`), poe.ninja cache and rates (`ninja.rs`) |
| `trade/` | trade2 HTTP client with the data cache (`client.rs`), rate limiter (`ratelimit.rs`), response types (`api.rs`) |
| `desktop/backend.rs` | The `Backend` traits and `Capabilities` |
| `desktop/backend/detect.rs` | Which desktop runs, what it can do, and how its backend is put together |
| `desktop/backend/hyprland.rs`, `sway.rs`, `x11.rs` | The Hyprland, sway and X11 parts of a backend |
| `desktop/hypr.rs` | Hyprland socket client, for both dispatch syntaxes (hyprlang and Lua) |
| `desktop/clip.rs` | Wayland data-control clipboard, copy-watch, clipboard restore |
| `desktop/ipc.rs` | The unix socket server and client |
| `desktop/daemon.rs` | The core loop and the check flow |
| `desktop/setup/` | `poe2-pricer setup`, one file per desktop that needs config written |
| `desktop/doctor.rs` | `poe2-pricer doctor` |
| `desktop/report.rs` | Plain-text results for the CLI and the log |
| `ui/` | GTK 4: the card (`card.rs`) and its overlay (`overlay.rs`, `x11_popup.rs`), the paste window (`window.rs`), the app window (`app/`), display-free logic (`logic.rs`) |

`ui` is compiled only with the `gui` feature (on by default). Everything else builds without
GTK.

## Desktop backends

The daemon needs seven things from the desktop, each a trait in `desktop/backend.rs`: the
focused window (`Focus`), an anchor for the card at the cursor (`Pointer`), sending a key
press to a window (`Keys`), the clipboard, the card's key mode (`Modal`), a hotkey source
(`HotkeySource`) and opening links (`Opener`). A `Backend` holds one of each, so it can mix
sources. Every method defaults to "unsupported", and `Capabilities` tells the daemon and the
UI what to expect: whether Esc/Enter and click-outside work, whether the cursor is known,
which kind of card to show (layer-shell overlay, X11 popup or plain window), whether sending
the copy key may ask for consent, and whether a hotkey can be passed on.

`detect::detect` reads `HYPRLAND_INSTANCE_SIGNATURE`, `SWAYSOCK`, `NIRI_SOCKET`,
`XDG_CURRENT_DESKTOP` and the session type, in that order; `backend` in `config.toml`
overrides it. `daemon::session_backend` builds the backend:

- **Hyprland** does everything over its request socket: `activewindow`, `cursorpos` and
  `monitors`, `sendshortcut` for the copy key, submaps for the card's keys. Hotkeys are binds
  in the Hyprland config, so there is no hotkey source in the daemon.
- **Everywhere else** the game is an X11 client (Xwayland under Proton by default), and the
  X11 bridge (`backend/x11.rs`) talks to it: `_NET_ACTIVE_WINDOW` for focus, `QueryPointer`
  and RandR for the anchor, XTEST for the copy key, `XGrabKey` on the root window for the
  hotkeys and the card's keys, held only while the game is focused or a card is shown.
  `detect::compose` combines it with the desktop's own parts: sway keeps its binding modes for
  the card's keys and its outputs for the anchor when there is no X display; the clipboard is
  Wayland data-control where the compositor has it, otherwise the X11 `CLIPBOARD` selection.
- **Copy mode** (`trigger_mode = "copy"`) replaces the hotkey source with a clipboard watch:
  each new item text that arrives while the game is focused starts a check. The text of a
  hotkey check's own copy is not priced twice.

The card's surface is picked from `Capabilities::overlay` at its first showing: a
`wlr-layer-shell` surface on the overlay layer (Hyprland, sway, KDE Plasma, other wlroots
compositors), an override-redirect X11 popup on Xorg sessions, or a normal window (GNOME, which
has no layer-shell).

## Check flow

1. The focused window must be the game: its class is `game_window_class` or its title is
   exactly `game_window_title`. Otherwise the hotkey passed with `--forward` is sent on to that
   window (Hyprland binds take the key everywhere), and nothing else happens.
2. With `restore_clipboard`, the clipboard's content is saved. Then a placeholder is written
   to the clipboard, so a failed copy can't be mistaken for the previous text; clearing it
   instead makes some Proton versions never publish the copy.
3. Ctrl+Alt+C (the game's advanced copy) is sent to the game window, once.
4. The daemon waits up to 400 ms for text that starts with `item_header`. Nothing arrives: a
   "No item under cursor" toast.
5. Saved text is put back. Non-text content (an image, files) can't be, so the item text stays.
6. The text is parsed, the card shows the item with a spinner and the card's key mode is
   switched on, the engine prices it, and the result replaces the spinner. Missing currency
   icons are downloaded afterwards and the card redraws when they arrive.

A new check cancels the one in flight. Parsing and planning run under `catch_unwind`, pricing
in its own task, so bad input can't take the daemon down.

## Item parser

Copied item text is sections separated by `--------` (LF or CRLF; Ctrl+C or Ctrl+Alt+C). The
parser reads the header (class, rarity, name, base type), properties, requirements, sockets,
item level, the mods with their source (implicit, rune, enchant, explicit, fractured,
desecrated, crafted) and, from an advanced copy, each mod's affix kind, name and tier, plus
flags such as corrupted, unidentified, mirrored, twice corrupted and sanctified.
`ParseContext::enrich` then uses the trade data tables (`data/stats`, `data/items`,
`data/static`, cached for a day) to find a magic item's base type and match every mod line to
a trade stat id. Unmatched mods are listed in the details view, never dropped silently.

Tests run on a corpus of copied items in `tests/fixtures/` with `insta` snapshots. New
fixtures must be text copied from the game, not written by hand.

## Pricing

`Engine` (`pricing/mod.rs`) is the one entry point for the CLI, the daemon and the UI: parse,
plan, price.

- **Currency and other items poe.ninja lists** are priced from its exchange overview (cached
  for an hour, refreshed in the background). There are no listings; the trade link runs the
  plan on the trade site.
- **Everything else** goes to the trade API. `query::plan` builds the default search:
  - uniques by name and base type, with wide high rolls and a corrupted unique's enchantments
    checked;
  - gems by level and quality;
  - normal, magic and rare items by base type and category, with resistances, life and other
    stats folded into pseudo totals, mods of tier 1–2 or on a per-class valuable list checked,
    and, with three or more checked mods, a count group that lets one of them be missing;
  - weapons by physical or elemental DPS and armour by its defences, at 20% quality;
  - waystones by tier, rarity, drop chance and item rarity;
  - every plan collapses listings by seller and requires the item's states (sanctified,
    mirrored, fractured, ...).
- A search that finds nothing is widened once (lower minimums, one more mod may be missing)
  and the card says so. Then one fetch of the first 10 results, and a second of results 10–19
  when the search matched at least 20.
- Prices are converted with poe.ninja's rates. The estimate is the median of the cheapest 20
  (the lower middle one for an even count), after dropping one or two cheap outliers below
  half the median that stand alone; the dropped listings stay visible.
- Confidence comes from the result's notes: few listings or sellers, low poe.ninja volume or
  many unconvertible prices make it low; a widened search, fewer required mods than the
  default, dropped outliers, a wide spread in the middle half of the prices, unrecognised
  mods or old data make it medium, two of those low. A trade result without an estimate is
  low.
- An edited plan from the details view always searches the trade site, even for items
  poe.ninja prices.

The "auto" league is the first trade league that is not Standard, hardcore or SSF. A
background task re-resolves it every hour and after a search error that names the league.
The trade data tables are downloaded again (at most hourly) when the league changes or a mod
matches no stat. A whole check is limited to 20 seconds.

### Rate limits

- One limiter per `X-Rate-Limit-Policy` (search and fetch have different rules), with the
  windows from the `X-Rate-Limit-Rules`, `X-Rate-Limit-<rule>` and `-State` headers.
  Conservative built-in rules apply until the first response.
- A request is only sent if every window keeps one free slot afterwards. Waits up to 10 s are
  slept through; a longer wait, or one that doesn't fit the 20 s limit, is an error with a
  countdown on the card. A 429 or an active penalty blocks the policy until it expires.
- Identical searches within 5 minutes are served from memory. The details view searches only
  on Search. The limiters survive config changes that keep the same trade API, so a Retry-After
  is never forgotten.

`config.contact` goes into the User-Agent. There is no login and no session cookie.

## Setup and doctor

`setup` (`desktop/setup/`) plans every change first (`plan`, pure apart from reading files and
desktop settings through the `Settings` trait), then prints and applies it, so `--dry-run`
and tests share the code. Hyprland gets a snippet in Lua or hyprlang, sway an include file
with binding modes; GNOME and XFCE get desktop shortcuts only with `--desktop-binds`, through
`gsettings` and `xfconf-query`. All paths come from `SetupPaths`, so tests run against a
temporary home. [setup.md](setup.md) describes the result for users.

`doctor` gathers the facts (the only part that touches the system and the network: the
league list and one poe.ninja request) and turns them into one line per check, so the checks
are tested without a desktop.

## Out of scope

Stash-tab pricing, listing items, whisper or trade automation, reading game memory, and any
input to the game beyond the single copy keystroke per hotkey press.
