# Contributing

Bug reports and pull requests are welcome. For a wrong price or a search that misses mods,
open an issue with the item text (Ctrl+Alt+C in the game, then paste). For a desktop or setup
problem, include the output of `poe2-pricer doctor`.

[docs/ARCHITECTURE.md](docs/ARCHITECTURE.md) explains how the code fits together.

## Build

On Arch Linux:

```sh
sudo pacman -S --needed rust gcc pkgconf git gtk4 gtk4-layer-shell
cargo build
cargo run -- app
```

`cargo build --no-default-features` builds without GTK (CLI and `daemon --no-gui` only).

## Checks

CI runs these on every pull request; run them before you push:

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo clippy --no-default-features --all-targets -- -D warnings
cargo test
```

Snapshot tests use [insta](https://insta.rs). After a change that alters a snapshot, review
the diffs with `cargo insta review` (from `cargo-insta`), or write them all with
`INSTA_UPDATE=always cargo test` and read `git diff tests/` before committing.

## Tests

- **No network.** Automated tests never talk to the trade site or poe.ninja: HTTP is served
  by `wiremock` from captured replies in `tests/data/`. The trade API's rate limits are shared
  with every player on the same IP address.
- **Item text is copied from the game, never written by hand.** New parser fixtures go in
  `tests/fixtures/` as the exact Ctrl+Alt+C text, with their source in
  `tests/fixtures/ATTRIBUTION.md`.
- **Live tests** (`tests/trade_live.rs`, `tests/pricing_live.rs`,
  `tests/trade_live_checks.rs`) are ignored and run by hand only, one at a time, e.g.
  `cargo test --test trade_live -- --ignored`. They go through the app's rate limiter, but
  each run still uses up part of your search allowance.

### Display tests

The GTK card, the app window, the X11 bridge and the clipboard watch need a display. Those
tests are ignored by default, and the GTK ones are compiled only with
`--cfg poe2_pricer_display_tests`.

Wayland, in a headless sway:

```sh
WLR_BACKENDS=headless WLR_HEADLESS_OUTPUTS=2 sway &
export WAYLAND_DISPLAY=wayland-1   # the socket sway created in $XDG_RUNTIME_DIR
export RUSTFLAGS="--cfg poe2_pricer_display_tests"
cargo test --lib ui::smoke::display_smoke -- --ignored
cargo test --lib ui::showcase -- --ignored
cargo test --lib ui::app::smoke -- --ignored
cargo test --lib desktop::clip -- --ignored
```

`POE2_PRICER_SMOKE_SHOTS=<dir>` saves screenshots (`grim`); the showcase test writes the
README's `showcase.png` there.

X11, on Xvfb without a window manager:

```sh
cargo test --lib desktop::backend::x11 -- --ignored   # starts its own Xvfb
Xvfb :5 &
export GDK_BACKEND=x11 DISPLAY=:5 RUSTFLAGS="--cfg poe2_pricer_display_tests"
cargo test --lib ui::x11_popup -- --ignored
cargo test --lib ui::smoke::x11_popup_overlay -- --ignored
```

## Style

- `cargo fmt` with the repository's `rustfmt.toml`.
- Keep user-facing text short and plain, and make it true on every desktop it can appear on.
- Don't add game facts, API fields or endpoints that you haven't seen in a real reply or in
  the game.
- Commit messages: a short imperative summary line, then what changed and why.
