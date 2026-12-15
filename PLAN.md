# poe2-pricer — native POE2 price checker for Omarchy (Arch + Hyprland)

## Goal

Hover an item in Path of Exile 2, press a hotkey, and a small overlay appears at the cursor
with a price estimate within ~1 s. Esc closes it. One native binary that fits an Omarchy
desktop: no Electron, no X11 tricks.

Fallback if the overlay is not workable on a given setup: the same engine behind a normal
window you paste item text into, plus a CLI (`poe2-pricer check < item.txt`). The CLI is built
first anyway, so the fallback costs almost nothing.

## Is an in-game overlay possible? Yes.

Omarchy runs Hyprland (Wayland). Existing tools (Awakened PoE Trade, Exiled Exchange 2) are
Electron apps built around Win32/X11 overlay tricks, which is why they are flaky on Wayland.
Wayland and Hyprland have proper mechanisms for every piece:

| Need | Mechanism |
|---|---|
| Global hotkey | Hyprland `bind` → `poe2-pricer trigger` |
| Copy the hovered item | Hyprland IPC `dispatch sendshortcut CTRL ALT, C, <game window>` (POE2 "advanced copy") |
| Read the clipboard | `wl-clipboard-rs` crate (wlr-data-control) in the daemon; Hyprland syncs XWayland's clipboard |
| Draw above the game | `wlr-layer-shell` surface on the **overlay** layer (GTK4 + gtk4-layer-shell) |
| Esc/Enter without stealing game focus | a temporary Hyprland **submap** that binds only Esc/Enter/hotkey while the overlay is open |
| Position at cursor | Hyprland IPC `cursorpos` + `monitors` |

Requirement: the game in **Windowed Fullscreen / borderless**. Whether the overlay shows over
true fullscreen is verified in the M0 spike.

Terms of service: one client-side copy keystroke per hotkey press and public trade data — the
same model GGG has tolerated for Awakened PoE Trade for years. No memory reading, no process
injection, no automated in-game actions. The app must not present itself as made or endorsed
by GGG.

## Stack

**Rust**:

- `gtk4` + `gtk4-layer-shell` (overlay + fallback window). Link-order gotcha: libgtk4-layer-shell
  must load before libwayland-client, or layer-shell silently does nothing. Follow the crate
  docs and add a startup check that the surface really is a layer surface.
- `tokio` multi-thread runtime on a background thread; GTK main loop on the main thread;
  results passed with `async-channel` and handled via `glib::spawn_future_local`.
- `reqwest` (rustls), `serde`, `wl-clipboard-rs`, `regex`, `thiserror`, `tracing`
- Hyprland IPC: talk directly to `$XDG_RUNTIME_DIR/hypr/$HYPRLAND_INSTANCE_SIGNATURE/.socket.sock`
  (small hand-written client or the `hyprland` crate) instead of spawning `hyprctl`.
- Config TOML at `~/.config/poe2-pricer/config.toml`, cache in `~/.cache/poe2-pricer/`.

Why Rust: one binary for a simple PKGBUILD, fast trigger path, strong types for the parser and
the API structs. Why not Tauri/Electron: no layer-shell, heavier, the problem the existing tools
already have.

## Architecture

```
Hyprland bind ──► poe2-pricer trigger ──(unix socket, one message)──► poe2-pricer daemon
                                                                  ├─ hypr     (IPC: activewindow, sendshortcut, cursorpos, submap)
                                                                  ├─ clip     (wl-clipboard-rs)
                                                                  ├─ parser   (item text → Item)
                                                                  ├─ pricer   (poe.ninja cache, trade2 client, rate limiter)
                                                                  └─ ui       (GTK4 layer-shell overlay, fallback window)
```

- `trigger` is the same binary in a short-lived mode: it only sends `{"cmd":"check"}` (or
  `details`, `close`) to `$XDG_RUNTIME_DIR/poe2-pricer.sock` and exits. Daemon not running →
  `notify-send` error.
- The **daemon** does all the work and keeps the GTK app, HTTP pool, stat table and price caches
  warm, so a check costs only the network round-trip.
- Started with Omarchy's `exec-once` in `~/.config/hypr/autostart.conf` (simplest, inherits the
  session env). Optional systemd user unit bound to `graphical-session.target`
  (`PartOf=`/`After=`), since Omarchy runs Hyprland under uwsm.

### Check flow

1. Active window via IPC. POE2 is detected by class **or** title (class is `steam_app_2694490`
   under XWayland but differs with Proton's Wayland driver; both configurable). Not POE2 →
   forward the hotkey to the window with `sendshortcut` and stop.
2. Clear the clipboard (otherwise checking the same item twice looks like "nothing copied").
   Optionally save the previous text first.
3. `sendshortcut CTRL ALT, C` to the game window.
4. Wait for the clipboard to change (data-control events, poll fallback), timeout 400 ms.
   Content must start with `Item Class:` (configurable for localized clients). Timeout →
   small "no item under cursor" toast.
5. Restore the previous clipboard **text** if enabled (off by default: multi-type restore is
   lossy and races the XWayland bridge).
6. Parse → show overlay with spinner → price → fill in.

### Hotkeys

Defaults are configurable; the installer writes them to a sourced snippet:

```
bind = CTRL, D, exec, poe2-pricer trigger check
bind = CTRL ALT, D, exec, poe2-pricer trigger details
submap = poe2-pricer
bind = , escape, exec, poe2-pricer trigger close
bind = , return, exec, poe2-pricer trigger details
bind = CTRL, D, exec, poe2-pricer trigger check
submap = reset
```

A plain `bind` swallows the key in every app; step 1 forwards it back to non-game windows.
If that misbehaves anywhere, switch to a combo nothing else uses. Ctrl+D is not a POE2 default
binding, but verify against your own keybinds.

While the overlay is open the daemon enters `submap poe2-pricer`: Esc/Enter go to the overlay, every
other key still goes to the game (unbound keys pass through in a submap). Closing resets the
submap. So the game never loses keyboard focus in compact mode.

## Item parser

Normalize first: `\r\n` → `\n` (Wine clipboard text keeps Windows line endings), trim.

POE2 copy text is sections separated by `--------`. Parse into:

- header: item class, rarity, name, base type (magic items: base found inside the name via the
  base-type list from `data/items`)
- properties: quality, armour/evasion/ES, damage, APS, crit, spirit; computed DPS/defences
- requirements, item level, sockets / rune sockets, stack size
- mods with source tag: implicit, enchant, rune, explicit, desecrated/fractured; for explicits,
  prefix/suffix, name and tier from the advanced-copy `{ Prefix Modifier "Name" (Tier: N) }`
  headers. One header can cover several lines (hybrid mods).
- advanced copy puts roll ranges in values (`+75(70-79) to maximum Life`): keep the range for
  display, strip it before matching
- flags: corrupted, unidentified, mirrored, unmodifiable

Tier meaning (is Tier 1 the best?) is checked on real items in M1 before any scoring uses it.

**Stat matching:** download trade2 `data/stats`, `data/items`, `data/static` once a day, cache to
disk. Normalize each mod line (numbers → `#`, `+#`/`#%`, "increased"/"reduced" sign flips,
multi-line stats) and look it up in a map built from the stat table. Unmatched mods are greyed
out, never silently dropped.

**Tests:** fixture corpus of real copied items in `tests/fixtures/` — every rarity and item
class, both Ctrl+C and Ctrl+Alt+C, CRLF and LF — with snapshot tests (`insta`). This is the most
important test suite; every bug report becomes a fixture.

## Pricing

| Item kind | Source |
|---|---|
| Currency, fragments, runes, soul cores, omens, essences, catalysts, other stackables | poe.ninja PoE2 exchange overview, cached 1 h; trade2 exchange as fallback |
| Uniques | trade2 search by name (+ corrupted, sockets) |
| Rares / magic / bases | trade2 search with stat filters |
| Gems | trade2 search by name + level + quality |

**poe.ninja:** endpoint documented on poe.ninja/docs/api as
`/poe2/api/economy/exchange/current/overview?league=…&type=…`; confirm in M2. It exists to serve
poe.ninja, not third parties: one request per type per hour, descriptive User-Agent, and treat it
as optional (if it fails, currency goes to the trade2 exchange endpoint).

**trade2 search** (`POST /api/trade2/search/poe2/{league}`, then `GET /api/trade2/fetch/{ids}?query={id}`;
paths and `realm` param verified against Exiled Exchange 2's source in M2 and kept in config so a
change is a one-line fix):

- **Rare default query** (strict queries return zero listings):
  - base type (or category), item level floor
  - resistances and life collapsed into **pseudo totals** (and those explicit mods dropped, so
    nothing is counted twice)
  - other mods enabled only if high-tier or on a "valuable stats" list per item class
  - enabled mods in a `count` group with min = N−1; values `min = roll × 0.9`
  - 0 results → widen once automatically (drop to count N−2, tolerance 0.8) and say so
- fetch up to 10 IDs (API maximum per request); show cheapest 5, median, total listed, age
- `status: online` default, `securable` (instant buyout) option
- prices normalized to exalted (divine above a threshold) with poe.ninja rates
- **always** show "open on trade site" with the same query — it is the escape hatch if the API
  changes or adds Cloudflare/login

**Rate limiting (important, lockouts escalate to minutes):**

- one limiter per `X-Rate-Limit-Policy` (search and fetch differ), windows from
  `X-Rate-Limit-Rules` / `X-Rate-Limit-<rule>` / `-State` headers
- conservative hard-coded limits until the first response arrives
- never send a request that would breach a window; queue and show "waiting 3 s"
- 429 → honour `Retry-After`, show the countdown, no silent retries
- details view uses an explicit **Search** button (or ≥ 1 s debounce with only one search in
  flight), never re-search on every checkbox
- identical query within 60 s served from cache

**User-Agent:** `poe2-pricer/<version> (contact: <user-configured>)`. No login/POESESSID for v1.

**League:** read from the trade2 leagues data at startup; default current softcore trade
league; config override.

## Overlay UI

- compact card near the cursor, ~360 px wide, clamped to the monitor. Cursor position is
  global; subtract the monitor's x/y and bind the surface to the GdkMonitor with the same
  connector name.
- content: item name, price estimate ("~12 ex", "9–15 ex", "24 listed"), cheapest 5 listings
  with age, low-confidence hint when < 5 listings, "open on trade site"
- compact mode: keyboard mode `None` + submap for Esc/Enter; the game keeps focus
- details mode: keyboard mode `Exclusive`, mod list with checkboxes and editable min values,
  Search button; Esc returns to the game
- closes on Esc, on the next check, or after a timeout (default 8 s, paused while hovered).
  Layer surfaces get no pointer events outside themselves, so "close when the mouse moves away"
  would need ~20 Hz cursor polling; leave it as a later option.
- GTK CSS; Omarchy theme colors are a v1.1 polish item

## Config (`~/.config/poe2-pricer/config.toml`)

```toml
league = "auto"
game_window_class = "steam_app_2694490"
game_window_title = "Path of Exile 2"
item_header = "Item Class:"
roll_tolerance = 0.9
listing_status = "online"         # or "securable"
display_currency = "exalted"
restore_clipboard = false
overlay_timeout_s = 8
contact = ""                      # included in the User-Agent

[endpoints]                       # override if GGG / poe.ninja change paths
trade_api = "https://www.pathofexile.com/api/trade2"
ninja_api = "https://poe.ninja/poe2/api/economy"
```

## Packaging

- `PKGBUILD` (`poe2-pricer-git`): depends `gtk4`, `gtk4-layer-shell`, `hyprland`, `libnotify`
- `poe2-pricer setup` writes the Hyprland snippet (`~/.config/hypr/poe2-pricer.conf` + one `source =`
  line in `hyprland.conf`), the `exec-once` line, and a default config; prints every change.
  `poe2-pricer setup --uninstall` reverses it.

## Milestones

**M0 — Spike (half a day; decides overlay vs fallback).** Shell + a tiny GTK layer-shell window,
with POE2 running on your machine:
1. the bind fires while the game is focused
2. `sendshortcut CTRL ALT, C` copies the hovered item while Ctrl is still physically held;
   `wl-paste` sees it; raw text saved as the first fixtures
3. the layer-shell window shows over the game (borderless, then true fullscreen) at the cursor
4. the game keeps focus and frame rate; submap Esc closes the window without opening the game menu
5. note the game's window class/title and whether Proton uses XWayland
Fail on 3 or 4 → ship the fallback window first, overlay behind a flag.

**M1 — Parser + `poe2-pricer parse`:** JSON output, ≥ 30 fixtures, ≥ 95 % of mods matched to stat IDs.

**M2 — Pricing + `poe2-pricer check < item.txt`:** first end-to-end deliverable. poe.ninja cache,
trade2 client, rate limiter, `wiremock` tests for 429 and header parsing, endpoints verified.

**M3 — Daemon + compact overlay:** socket protocol, Hyprland IPC, clipboard, submap, overlay,
fallback window (`poe2-pricer gui`).

**M4 — Details view + packaging:** mod toggles and Search, `setup`, PKGBUILD, README.

**Later:** Omarchy theming, league switcher in the overlay, price-history sparkline, check log,
localized clients, stash-tab pricing (needs OAuth).

## Risks

| Risk | Mitigation |
|---|---|
| Overlay hidden over fullscreen | M0; borderless; fallback window |
| Clipboard not synced from Proton/XWayland | M0; manual paste fallback |
| trade2 endpoints change or get Cloudflare/login | endpoints in config, tolerant deserialization, "open on trade site" always available |
| Rate-limit lockouts | per-policy limiter, Search button, cache, visible waits |
| Mod → stat ID mismatches | daily stat refresh, fixture corpus, greyed-out unmatched mods |
| poe.ninja blocks or changes | hourly cache, optional source, trade2 exchange fallback |
| Hotkey conflicts | configurable; forward to non-game windows; documented |

## Out of scope for v1

Stash-tab pricing, auto-listing, whisper/trade automation, anything beyond the single copy
keystroke per hotkey press.
