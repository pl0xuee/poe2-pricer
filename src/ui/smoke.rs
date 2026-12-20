//! Display smoke test. Needs a running Wayland compositor with wlr-layer-shell (e.g. a
//! headless sway: `WLR_BACKENDS=headless WLR_HEADLESS_OUTPUTS=2 sway`, outputs named
//! HEADLESS-1/2), so it is compiled only with `--cfg poe2_pricer_display_tests` and `#[ignore]`d:
//! `RUSTFLAGS="--cfg poe2_pricer_display_tests" WAYLAND_DISPLAY=… cargo test ui::smoke -- --ignored --nocapture`.
//! Set `POE2_PRICER_SMOKE_SHOTS=<dir>` to also save `grim` screenshots at each step.
//!
//! Everything GTK runs on the test thread; a feeder thread plays the daemon.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;

use gtk4_layer_shell::{Edge, KeyboardMode, LayerShell};

use super::card::{Card, CardCallbacks, CardKind};
use super::overlay::Overlay;
use super::window::PasteWindow;
use crate::config::Config;
use crate::desktop::backend::{Capabilities, OverlayKind};
use crate::model::*;
use crate::protocol::{Anchor, Origin, UiEvent, UiRequest};

fn item(raw: &str) -> Item {
    Item {
        item_class: "Body Armours".into(),
        rarity: Rarity::Rare,
        name: Some("Hate Pelt".into()),
        base_type: "Soldier Cuirass".into(),
        item_level: Some(81),
        quality: None,
        stack_size: None,
        gem_level: None,
        sockets: 2,
        map_tier: None,
        properties: vec![],
        mods: vec![],
        corrupted: false,
        unidentified: false,
        mirrored: false,
        unmodifiable: false,
        sanctified: false,
        twice_corrupted: false,
        foil: false,
        fractured: false,
        cultivated: false,
        unidentified_tier: None,
        raw: raw.into(),
    }
}

fn plan() -> QueryPlan {
    let f = |id: &str, label: &str, enabled, min| StatFilter {
        stat_id: id.into(),
        label: label.into(),
        enabled,
        min,
        max: None,
        value: None,
    };
    QueryPlan {
        league: "Standard".into(),
        base_type: Some("Soldier Cuirass".into()),
        category: None,
        name: None,
        rarity: None,
        item_level_min: Some(75),
        quality_min: None,
        gem_level_min: None,
        sockets_min: None,
        corrupted: None,
        identified: None,
        filters: vec![
            f("pseudo.pseudo_total_life", "+92 to maximum Life", true, Some(82.8)),
            f(
                "pseudo.pseudo_total_elemental_resistance",
                "+75% total Elemental Resistance",
                true,
                Some(67.5),
            ),
            f("explicit.stat_1", "12% increased Armour", false, None),
        ],
        count_min: Some(2),
        listing_status: "online".into(),
        collapse: false,
        item_level_enabled: true,
        gem_sockets_min: None,
        unidentified_tier_min: None,
        misc: MiscFlags::default(),
        map: Vec::new(),
        edited: false,
    }
}

fn price(amount: f64, currency: &str) -> Price {
    Price { amount, currency: currency.into() }
}

fn result() -> PriceResult {
    let listing = |a: f64, c: &str, n: Option<Price>, t: &str| Listing {
        price: price(a, c),
        normalized: n,
        indexed: Some(t.into()),
        account: "Seller#0000".into(),
        seller_online: None,
        negotiable: false,
    };
    PriceResult {
        source: PriceSource::Trade,
        estimate: Some(price(12.0, "exalted")),
        low: Some(price(9.0, "exalted")),
        high: Some(price(15.0, "exalted")),
        total_listed: Some(4),
        listings: vec![
            listing(1.0, "regal", Some(price(0.3, "exalted")), "2026-12-13T18:15:18Z"),
            listing(9.0, "exalted", Some(price(9.0, "exalted")), "2026-12-14T02:13:18Z"),
            listing(12.0, "exalted", None, "2026-01-01T00:00:00Z"),
        ],
        trade_url: Some("https://www.pathofexile.com/trade2/search/poe2/Standard/abc".into()),
        notes: vec![Note::Other("widened search: 0 results with all mods".into())],
        plan: Some(plan()),
        confidence: Confidence::default(),
        equivalent: None,
        value_in_exalted: None,
        trend: None,
        data_age_s: None,
    }
}

fn shot(name: &str) {
    if let Ok(dir) = std::env::var("POE2_PRICER_SMOKE_SHOTS") {
        let path = format!("{dir}/{name}.png");
        let ok = std::process::Command::new("grim").arg(&path).status().is_ok_and(|s| s.success());
        eprintln!("screenshot {path}: {ok}");
    }
}

fn pump(ms: u64) {
    let ctx = glib::MainContext::default();
    let end = std::time::Instant::now() + Duration::from_millis(ms);
    while std::time::Instant::now() < end {
        while ctx.iteration(false) {}
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Card editor: invalid min blocks the search, a valid one sends the edited plan once,
/// and Result/Error re-enable the button.
fn card_editor_flow() {
    let searches: Rc<RefCell<Vec<QueryPlan>>> = Rc::default();
    let s = searches.clone();
    let card = Card::new(CardCallbacks {
        on_details: Box::new(|c: &Card| {
            c.set_details(true);
        }),
        on_open_url: Box::new(|_| {}),
        on_open_search: Box::new(|_| {}),
        on_search: Box::new(move |_, p| s.borrow_mut().push(*p)),
        on_retry: Box::new(|_, _| {}),
    });
    let win = gtk::Window::new();
    win.set_child(Some(&card.root));
    win.present();

    let it = item("raw-a");
    card.show_loading(&it);
    assert_eq!(card.kind(), CardKind::Loading);
    assert!(!card.has_plan());
    card.show_result(&it, &plan(), &result());
    assert!(card.has_plan());
    let (search, entries, checks, editor, err, details_btn) = card.test_widgets();
    assert!(!editor.is_visible());
    assert!(details_btn.is_visible());
    details_btn.emit_clicked();
    assert!(editor.is_visible());
    assert!(!details_btn.is_visible());
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0].text(), "82.8");
    assert_eq!(entries[1].text(), "67.5");
    assert_eq!(entries[2].text(), "");

    entries[0].set_text("lots");
    search.emit_clicked();
    assert!(searches.borrow().is_empty(), "invalid min must not search");
    assert!(err.is_visible());
    assert!(entries[0].has_css_class("error"));

    entries[0].set_text("90");
    checks[2].set_active(true);
    entries[2].set_text("10");
    search.emit_clicked();
    assert_eq!(searches.borrow().len(), 1);
    let sent = searches.borrow()[0].clone();
    assert_eq!(sent.filters[0].min, Some(90.0));
    assert_eq!(sent.filters[1].min, Some(67.5));
    assert!(sent.filters[2].enabled);
    assert_eq!(sent.filters[2].min, Some(10.0));
    assert!(!err.is_visible());
    assert!(!search.is_sensitive(), "disabled while in flight");
    search.emit_clicked();
    assert_eq!(searches.borrow().len(), 1, "no second search while in flight");

    // A rate limit locks Search for its countdown, then frees it.
    card.show_error(ErrorKind::RateLimited, "rate limited, retry in 2s", None, Some(2));
    assert!(!search.is_sensitive(), "locked by the rate limit");
    assert_eq!(search.label().as_deref(), Some("Search (2 s)"));
    search.emit_clicked();
    assert_eq!(searches.borrow().len(), 1, "no search while locked");
    pump(2400);
    assert!(search.is_sensitive());
    assert_eq!(search.label().as_deref(), Some("Search"));
    search.emit_clicked();
    assert_eq!(searches.borrow().len(), 2);
    let mut r = result();
    r.plan = Some(sent);
    card.show_result(&it, &plan(), &r);
    assert!(search.is_sensitive());
    let (_, entries, _, _, _, _) = card.test_widgets();
    assert_eq!(entries[0].text(), "90", "editor rebuilt from the used plan");

    // A different item drops the plan and editor.
    card.show_loading(&item("raw-b"));
    assert!(!card.has_plan());
    assert!(!card.set_details(true));
    win.destroy();
    pump(50);
}

/// Count rule line + spin button, Enter-to-search, outlier rows.
fn card_count_flow() {
    let searches: Rc<RefCell<Vec<QueryPlan>>> = Rc::default();
    let s = searches.clone();
    let card = Card::new(CardCallbacks {
        on_details: Box::new(|c: &Card| {
            c.set_details(true);
        }),
        on_open_url: Box::new(|_| {}),
        on_open_search: Box::new(|_| {}),
        on_search: Box::new(move |_, p| s.borrow_mut().push(*p)),
        on_retry: Box::new(|_, _| {}),
    });
    let win = gtk::Window::new();
    win.set_child(Some(&card.root));
    win.present();
    let it = item("raw-count");
    let mut base = plan();
    // Planner output for 3 mods: 2 of 3; the 4th unchecked.
    base.filters[2].enabled = true;
    base.filters.push(StatFilter {
        stat_id: "explicit.stat_d".into(),
        label: "+50 to Strength".into(),
        enabled: false,
        min: Some(50.0),
        max: None,
        value: None,
    });
    base.count_min = Some(2);
    let mut r = result();
    r.plan = Some(base.clone());
    card.show_result(&it, &base, &r);
    card.set_details(true);
    let (_, entries, checks, _, _, _) = card.test_widgets();
    let (rule, spin) = card.test_count_widgets();
    assert_eq!(rule.text(), "At least 2 of 3 checked mods must match");
    assert!(spin.is_visible());
    assert_eq!(spin.value_as_int(), 2);

    // Checking a 4th mod recounts (and says so) instead of keeping "2".
    checks[3].set_active(true);
    assert_eq!(rule.text(), "At least 3 of 4 checked mods must match");
    assert_eq!(spin.value_as_int(), 3);
    // The user asks for all of them.
    spin.set_value(4.0);
    assert_eq!(rule.text(), "All 4 checked mods must match");

    // Enter in a min entry runs the search with what the editor shows.
    entries[3].emit_activate();
    assert_eq!(searches.borrow().len(), 1, "Enter searches");
    let sent = searches.borrow()[0].clone();
    assert!(sent.filters[3].enabled);
    assert_eq!(sent.count_min, None, "all checked must match");

    // Enter in the item level entry too (after the in-flight search ends).
    card.show_error(ErrorKind::Network, "network error", None, None);
    card.test_ilvl_entry().emit_activate();
    assert_eq!(searches.borrow().len(), 2, "Enter in item level searches");

    // Outliers below the range low are marked.
    let mut r = result();
    r.low = Some(price(9.0, "exalted"));
    card.show_result(&it, &plan(), &r);
    let rows = card.test_listings();
    let first = rows.first_child().expect("listing row");
    assert!(first.has_css_class("outlier"), "0.3 ex < 9 ex low is ignored");
    let second = first.next_sibling().expect("second row");
    assert!(!second.has_css_class("outlier"));
    win.destroy();
    pump(50);
}

/// Error, rate-limit, retry, dirty filters and the stale result of a re-search.
fn card_states_flow() {
    let retries = Rc::new(Cell::new(0));
    let opened: Rc<RefCell<Vec<String>>> = Rc::default();
    let open_searches: Rc<RefCell<Vec<QueryPlan>>> = Rc::default();
    let searches: Rc<RefCell<Vec<QueryPlan>>> = Rc::default();
    let (r, o, os, s) = (retries.clone(), opened.clone(), open_searches.clone(), searches.clone());
    let card = Card::new(CardCallbacks {
        on_details: Box::new(|c: &Card| {
            c.set_details(true);
        }),
        on_open_url: Box::new(move |url| o.borrow_mut().push(url)),
        on_open_search: Box::new(move |p| os.borrow_mut().push(*p)),
        on_search: Box::new(move |_, p| s.borrow_mut().push(*p)),
        on_retry: Box::new(move |_, _| r.set(r.get() + 1)),
    });
    let win = gtk::Window::new();
    win.add_css_class("poe2-pricer-overlay");
    win.set_decorated(false);
    win.set_child(Some(&card.root));
    win.present();
    let (title, detail, countdown, retry) = card.test_error_widgets();
    let (result_box, dirty, _) = card.test_state_widgets();

    let it = item("raw-states");
    card.show_loading(&it);
    card.show_error(
        ErrorKind::Maintenance,
        "trade site unavailable (HTTP 503)",
        Some("the trade site is down for maintenance"),
        None,
    );
    pump(200);
    assert_eq!(title.text(), "Trade site unavailable");
    assert!(title.has_css_class("error-text"));
    assert!(detail.is_visible());
    assert_eq!(detail.text(), "The trade site is down for maintenance");
    assert!(!countdown.is_visible());
    assert!(retry.is_visible() && retry.is_sensitive());
    shot("20_error");
    retry.emit_clicked();
    assert_eq!(retries.get(), 1);
    assert!(card.is_pending());
    assert!(!title.is_visible(), "the spinner replaces the error while retrying");
    retry.emit_clicked();
    assert_eq!(retries.get(), 1, "one retry at a time");

    card.show_error(ErrorKind::RateLimited, "rate limited, retry in 9s", None, Some(9));
    pump(300);
    assert_eq!(title.text(), "Rate limited");
    assert!(title.has_css_class("warning") && !title.has_css_class("error-text"));
    assert!(!detail.is_visible(), "only the countdown under a rate limit");
    assert!(countdown.is_visible());
    assert_eq!(countdown.text(), "Retry in 9 s");
    assert_eq!(retry.label().as_deref(), Some("Retry (9 s)"));
    assert!(!retry.is_sensitive());
    shot("21_rate_limited");
    retry.emit_clicked();
    assert_eq!(retries.get(), 1, "no retry while locked");

    // An error the check can't fix by running again: no Retry.
    card.show_error(ErrorKind::Api, "trade API error 2: Invalid query", None, None);
    assert!(!retry.is_visible());

    // Minor notes stay details-only, also after the icons arrive and the result re-renders.
    let mut noted = result();
    noted.notes.push(Note::OutliersDropped(1));
    card.show_result(&it, &plan(), &noted);
    assert!(!retry.is_visible());
    let notes = card.test_notes();
    let visible_notes = || {
        let mut shown = Vec::new();
        let mut child = notes.first_child();
        while let Some(c) = child {
            if c.is_visible() {
                shown.push(c.css_classes().iter().any(|n| n == "note-minor"));
            }
            child = c.next_sibling();
        }
        shown
    };
    assert_eq!(visible_notes(), vec![false], "only the important note on the compact card");
    card.icons_ready();
    assert_eq!(visible_notes(), vec![false], "icons_ready keeps the minor note hidden");
    card.set_details(true);
    assert_eq!(visible_notes(), vec![false, true]);
    pump(200);
    let (search, entries, _, _, _, _) = card.test_widgets();
    let focus = GtkWindowExt::focus(&win).expect("a focused widget");
    assert!(focus.is_ancestor(&entries[0]), "details open with the first min entry focused");
    assert!(!dirty.is_visible());

    // Edited filters: the hint shows and "Open trade site" opens the edited search.
    entries[0].set_text("85");
    assert!(dirty.is_visible());
    card.test_trade_button().emit_clicked();
    assert!(opened.borrow().is_empty());
    let sent = open_searches.borrow()[0].clone();
    assert_eq!(sent.filters[0].min, Some(85.0));
    assert!(sent.edited);
    entries[0].set_text("82.8");
    assert!(!dirty.is_visible(), "back to the searched filters");
    card.test_trade_button().emit_clicked();
    assert_eq!(opened.borrow().len(), 1);
    assert_eq!(open_searches.borrow().len(), 1);

    // Max entries, and the shown result dims while the search runs.
    let maxes = card.test_max_entries();
    maxes[1].set_text("90");
    assert!(dirty.is_visible());
    search.emit_clicked();
    assert_eq!(searches.borrow()[0].filters[1].max, Some(90.0));
    assert!(result_box.is_visible() && result_box.has_css_class("stale"));
    assert!(!dirty.is_visible(), "no dirty hint while the edited search runs");
    pump(200);
    shot("22_stale_search");
    let mut r = result();
    r.plan = Some(searches.borrow()[0].clone());
    card.show_result(&it, &plan(), &r);
    assert!(!result_box.has_css_class("stale"));
    assert!(!dirty.is_visible(), "the editor matches the new result");
    assert!(card.can_open_details());
    card.set_details(false);
    card.show_error(ErrorKind::Network, "no connection", None, None);
    assert!(card.has_plan() && !card.can_open_details(), "no details under an error");

    // Nothing listed and nothing noted: no divider above an empty space.
    let empty = PriceResult {
        estimate: None,
        low: None,
        high: None,
        total_listed: Some(0),
        listings: Vec::new(),
        notes: Vec::new(),
        ..result()
    };
    card.show_result(&it, &plan(), &empty);
    assert!(result_box.is_visible() && !card.test_divider().is_visible());
    card.show_result(&it, &plan(), &result());
    assert!(card.test_divider().is_visible());
    win.destroy();
    pump(50);
}

/// Overlay on backends without modal keys: a plain window, and a layer surface that takes
/// the keyboard on click.
fn overlay_capabilities_flow() {
    let app =
        gtk::Application::new(Some("dev.poe2-pricer.SmokeCaps"), gtk::gio::ApplicationFlags::NON_UNIQUE);
    app.register(None::<&gtk::gio::Cancellable>).expect("register app");
    let anchor = Anchor {
        monitor: Some("HEADLESS-1".into()),
        x: 900,
        y: 300,
        monitor_width: 1920,
        monitor_height: 1080,
    };
    let no_keys = Capabilities { cursor: true, ..Capabilities::default() };
    for overlay in [OverlayKind::PlainWindow, OverlayKind::LayerShell] {
        let (rq_tx, rq_rx) = async_channel::unbounded::<UiRequest>();
        let o = Overlay::new(&app, 0, rq_tx);
        let win = o.window();
        o.handle(UiEvent::Capabilities(Capabilities { overlay, ..no_keys }));
        let it = Box::new(item("raw-caps"));
        o.handle(UiEvent::Loading {
            item: it.clone(),
            anchor: Some(anchor.clone()),
            seq: 1,
            origin: Origin::Overlay,
        });
        o.handle(UiEvent::Result {
            item: it,
            plan: Box::new(plan()),
            result: Box::new(result()),
            origin: Origin::Overlay,
        });
        pump(400);
        let card = o.test_card();
        let (_, _, hints) = card.test_state_widgets();
        assert!(win.is_visible());
        assert!(hints.is_visible());
        assert_eq!(hints.text(), "Click card, then Esc to close");
        let layer = overlay == OverlayKind::LayerShell;
        assert_eq!(win.is_layer_window(), layer);
        if layer {
            assert_eq!(win.keyboard_mode(), KeyboardMode::OnDemand, "keyboard on click");
            shot("31_layer_without_modal_keys");
        } else {
            shot("30_plain_window");
        }
        assert!(o.enter_opens_details());
        card.test_trade_button().grab_focus();
        assert!(!o.enter_opens_details(), "Enter goes to the focused button");
        GtkWindowExt::set_focus(&win, None::<&gtk::Widget>);
        o.handle(UiEvent::ShowDetails);
        pump(300);
        assert_eq!(hints.text(), "Ctrl+Enter search · Esc close");
        if layer {
            assert_eq!(win.keyboard_mode(), KeyboardMode::Exclusive);
        }
        o.handle(UiEvent::Close);
        pump(100);
        assert!(!win.is_visible());
        if layer {
            assert_eq!(win.keyboard_mode(), KeyboardMode::OnDemand);
        }
        let mut reqs = Vec::new();
        while let Ok(r) = rq_rx.try_recv() {
            reqs.push(kind(&r));
        }
        assert_eq!(reqs, vec![Req::DetailsOpened]);
        win.destroy();
        pump(50);
    }
}

/// A changed `overlay_timeout_s` applies to the next card without a restart.
fn overlay_timeout_flow() {
    let app =
        gtk::Application::new(Some("dev.poe2-pricer.SmokeTimeout"), gtk::gio::ApplicationFlags::NON_UNIQUE);
    app.register(None::<&gtk::gio::Cancellable>).expect("register app");
    let (rq_tx, rq_rx) = async_channel::unbounded::<UiRequest>();
    let o = Overlay::new(&app, 0, rq_tx);
    let win = o.window();
    let cfg = Config { overlay_timeout_s: 1, ..Config::default() };
    o.handle(UiEvent::Config((&cfg).into()));
    let it = Box::new(item("raw-timeout"));
    let anchor = Anchor {
        monitor: Some("HEADLESS-1".into()),
        x: 900,
        y: 300,
        monitor_width: 1920,
        monitor_height: 1080,
    };
    o.handle(UiEvent::Loading { item: it.clone(), anchor: Some(anchor), seq: 1, origin: Origin::Overlay });
    o.handle(UiEvent::Result {
        item: it,
        plan: Box::new(plan()),
        result: Box::new(result()),
        origin: Origin::Overlay,
    });
    pump(300);
    assert!(win.is_visible());
    pump(1200);
    assert!(!win.is_visible(), "closed after the new one-second timeout");
    let mut reqs = Vec::new();
    while let Ok(r) = rq_rx.try_recv() {
        reqs.push(kind(&r));
    }
    assert_eq!(reqs, vec![Req::Closed(1)]);
    win.destroy();
    pump(50);
}

/// Overlay driven directly (no feeder thread): trade button, keyboard modes, placement.
fn overlay_direct_flow() {
    let app =
        gtk::Application::new(Some("dev.poe2-pricer.SmokeDirect"), gtk::gio::ApplicationFlags::NON_UNIQUE);
    app.register(None::<&gtk::gio::Cancellable>).expect("register app");
    let (rq_tx, rq_rx) = async_channel::unbounded::<UiRequest>();
    let o = Overlay::new(&app, 8, rq_tx);
    let win = o.window();
    let drain = || {
        let mut v = Vec::new();
        while let Ok(r) = rq_rx.try_recv() {
            v.push(kind(&r));
        }
        v
    };
    let low = Anchor {
        monitor: Some("HEADLESS-1".into()),
        x: 400,
        y: 850,
        monitor_width: 1920,
        monitor_height: 1080,
    };
    let it = Box::new(item("raw-direct"));

    // Loading low on the screen goes above the cursor, and the result stays there.
    o.handle(UiEvent::Loading {
        item: it.clone(),
        anchor: Some(low.clone()),
        seq: 11,
        origin: Origin::Overlay,
    });
    pump(300);
    let top_loading = win.margin(Edge::Top);
    let h_loading = win.height();
    assert!(
        top_loading + h_loading <= 850 - 16,
        "loading card above the cursor: top {top_loading} h {h_loading}"
    );
    shot("10_loading_low");
    o.handle(UiEvent::Result {
        item: it.clone(),
        plan: Box::new(plan()),
        result: Box::new(result()),
        origin: Origin::Overlay,
    });
    pump(300);
    let (top, h) = (win.margin(Edge::Top), win.height());
    assert!(h > h_loading);
    assert_eq!(top + h, 850 - 16, "result still above the cursor, no jump");
    let card = o.test_card();
    let (_, _, hints) = card.test_state_widgets();
    assert_eq!(hints.text(), "Enter details · Esc close");
    let expected = super::logic::EXPECTED_RESULT_H;
    assert!((h - expected).abs() <= 48, "compact result is {h} px, EXPECTED_RESULT_H is {expected}");
    shot("11_result_low");

    // Open trade site: OpenUrl, then the card closes and releases everything.
    card.test_trade_button().emit_clicked();
    pump(100);
    assert_eq!(drain(), vec![Req::OpenUrl, Req::Closed(11)]);
    assert!(!win.is_visible());

    // Same from details mode: the exclusive keyboard grab is dropped.
    o.handle(UiEvent::Loading {
        item: it.clone(),
        anchor: Some(low.clone()),
        seq: 12,
        origin: Origin::Overlay,
    });
    o.handle(UiEvent::Result {
        item: it.clone(),
        plan: Box::new(plan()),
        result: Box::new(result()),
        origin: Origin::Overlay,
    });
    o.handle(UiEvent::ShowDetails);
    pump(300);
    assert_eq!(win.keyboard_mode(), KeyboardMode::Exclusive);
    shot("12_details_toggles");
    assert_eq!(drain(), vec![Req::DetailsOpened]);
    card.test_trade_button().emit_clicked();
    pump(100);
    assert_eq!(drain(), vec![Req::OpenUrl, Req::Closed(12)]);
    assert_eq!(win.keyboard_mode(), KeyboardMode::None);
    assert!(!win.is_visible());

    // Details with many filters on a 720 px tall monitor: the card fits, Search included.
    let small = Anchor {
        monitor: Some("HEADLESS-2".into()),
        x: 600,
        y: 300,
        monitor_width: 1280,
        monitor_height: 720,
    };
    let mut big = plan();
    for i in 0..14 {
        big.filters.push(StatFilter {
            stat_id: format!("explicit.stat_x{i}"),
            label: format!("+{i}% increased something rather long to wrap a bit"),
            enabled: i % 2 == 0,
            min: Some(f64::from(i)),
            max: None,
            value: None,
        });
    }
    let mut r = result();
    r.notes = vec![
        Note::Other("widened search: 0 results with all mods".into()),
        Note::Other("only 3 priced listings: low confidence".into()),
        Note::OutliersDropped(1),
    ];
    r.plan = Some(big.clone());
    o.handle(UiEvent::Loading { item: it.clone(), anchor: Some(small), seq: 13, origin: Origin::Overlay });
    o.handle(UiEvent::Result {
        item: it.clone(),
        plan: Box::new(big),
        result: Box::new(r),
        origin: Origin::Overlay,
    });
    o.handle(UiEvent::ShowDetails);
    pump(500);
    let (top, h) = (win.margin(Edge::Top), win.height());
    assert!(top >= 0 && top + h <= 720, "details fit on 720 px: top {top} h {h}");
    let (search, ..) = card.test_widgets();
    let b = search.compute_bounds(&win).expect("search button laid out");
    assert!(
        top as f32 + b.y() + b.height() <= 720.0,
        "Search button on screen: top {top} y {} h {}",
        b.y(),
        b.height()
    );
    shot("13_details_small_monitor");
    o.handle(UiEvent::Close);
    pump(100);
    assert_eq!(drain(), vec![Req::DetailsOpened], "no Closed echo");
    win.destroy();
    pump(50);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Req {
    Search,
    CheckText,
    OpenUrl,
    Closed(u64),
    DetailsOpened,
    DetailsClosed,
    Retry,
    OpenSearch,
    ApplyConfig,
}

fn kind(r: &UiRequest) -> Req {
    match r {
        UiRequest::Search { .. } => Req::Search,
        UiRequest::CheckText { .. } => Req::CheckText,
        UiRequest::OpenUrl { .. } => Req::OpenUrl,
        UiRequest::Closed { seq } => Req::Closed(*seq),
        UiRequest::DetailsOpened { .. } => Req::DetailsOpened,
        UiRequest::DetailsClosed { .. } => Req::DetailsClosed,
        UiRequest::Retry { .. } => Req::Retry,
        UiRequest::OpenSearch { .. } => Req::OpenSearch,
        UiRequest::ApplyConfig(_) => Req::ApplyConfig,
    }
}

fn overlay_flow() {
    let (ev_tx, ev_rx) = async_channel::unbounded::<UiEvent>();
    let (rq_tx, rq_rx) = async_channel::unbounded::<UiRequest>();
    let feeder = std::thread::spawn(move || {
        let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
        let drain = |rq: &async_channel::Receiver<UiRequest>| {
            let mut v = Vec::new();
            while let Ok(r) = rq.try_recv() {
                v.push(kind(&r));
            }
            v
        };
        let send = |e: UiEvent| ev_tx.send_blocking(e).is_ok();
        let a1 = Anchor {
            monitor: Some("HEADLESS-1".into()),
            x: 100,
            y: 100,
            monitor_width: 1920,
            monitor_height: 1080,
        };
        let a2 = Anchor {
            monitor: Some("HEADLESS-2".into()),
            x: 1250,
            y: 700,
            monitor_width: 1280,
            monitor_height: 720,
        };
        let it = Box::new(item("raw-a"));
        wait(500);
        assert!(send(UiEvent::Loading {
            item: it.clone(),
            anchor: Some(a1),
            seq: 1,
            origin: Origin::Overlay
        }));
        wait(600);
        shot("01_loading");
        assert!(send(UiEvent::Result {
            item: it.clone(),
            plan: Box::new(plan()),
            result: Box::new(result()),
            origin: Origin::Overlay,
        }));
        wait(600);
        shot("02_result");
        assert!(send(UiEvent::ShowDetails));
        wait(600);
        shot("03_details");
        assert_eq!(drain(&rq_rx), vec![Req::DetailsOpened]);
        assert!(send(UiEvent::ShowDetails));
        wait(200);
        assert_eq!(drain(&rq_rx), vec![], "DetailsOpened only once");
        assert!(send(UiEvent::Close));
        wait(300);
        assert!(send(UiEvent::Close));
        wait(300);
        assert_eq!(drain(&rq_rx), vec![], "no Closed echo for a core Close");

        // Bottom-right of the second monitor: flipped up-left, clamped inside.
        let it2 = Box::new(item("raw-b"));
        assert!(send(UiEvent::Loading {
            item: it2.clone(),
            anchor: Some(a2),
            seq: 2,
            origin: Origin::Overlay
        }));
        wait(300);
        // Stale result for the old item is ignored while loading.
        assert!(send(UiEvent::Result {
            item: it.clone(),
            plan: Box::new(plan()),
            result: Box::new(result()),
            origin: Origin::Overlay,
        }));
        wait(300);
        shot("04_loading_monitor2");
        let mut r = result();
        r.total_listed = Some(0);
        r.estimate = None;
        r.low = None;
        r.high = None;
        r.listings.clear();
        r.notes.clear();
        assert!(send(UiEvent::Result {
            item: it2.clone(),
            plan: Box::new(plan()),
            result: Box::new(r),
            origin: Origin::Overlay
        }));
        wait(600);
        shot("05_no_listings_monitor2");
        assert!(send(UiEvent::Error {
            message: "Rate limited by the trade API".into(),
            retry_after_s: Some(4),
            kind: ErrorKind::RateLimited,
            detail: None,
            origin: Origin::Overlay,
        }));
        wait(1200);
        shot("06_error_countdown");
        assert!(send(UiEvent::Toast { message: "No item under cursor".into(), anchor: None, seq: 3 }));
        wait(500);
        shot("07_toast");
        assert_eq!(drain(&rq_rx), vec![]);
        wait(2300);
        assert_eq!(drain(&rq_rx), vec![Req::Closed(3)], "toast auto-closes after 2 s");

        // Auto-close after overlay_timeout_s (2 s in this test).
        assert!(send(UiEvent::Loading { item: it.clone(), anchor: None, seq: 4, origin: Origin::Overlay }));
        assert!(send(UiEvent::Result {
            item: it.clone(),
            plan: Box::new(plan()),
            result: Box::new(result()),
            origin: Origin::Overlay,
        }));
        wait(1000);
        assert_eq!(drain(&rq_rx), vec![]);
        wait(1600);
        assert_eq!(drain(&rq_rx), vec![Req::Closed(4)], "auto-close after timeout");

        // Result after the user closed: not reopened, no second Closed.
        assert!(send(UiEvent::Loading { item: it.clone(), anchor: None, seq: 5, origin: Origin::Overlay }));
        wait(200);
        assert!(send(UiEvent::Close));
        assert!(send(UiEvent::Result {
            item: it.clone(),
            plan: Box::new(plan()),
            result: Box::new(result()),
            origin: Origin::Overlay,
        }));
        wait(3000);
        assert_eq!(drain(&rq_rx), vec![], "the core closed it: no echo");
        // ...but ShowDetails reuses it (details mode never auto-closes).
        assert!(send(UiEvent::ShowDetails));
        wait(2500);
        shot("08_details_reopened");
        assert_eq!(drain(&rq_rx), vec![Req::DetailsOpened]);

        // An error with no Loading before it (IPC failure, price data unavailable) is shown
        // even though the last card was closed: it auto-closes, so it was visible.
        assert!(send(UiEvent::Close));
        wait(200);
        assert!(send(UiEvent::Error {
            message: "Hyprland IPC failed: no socket".into(),
            retry_after_s: None,
            kind: ErrorKind::Other,
            detail: None,
            origin: Origin::Overlay,
        }));
        wait(600);
        shot("08b_error_after_close");
        wait(1900);
        assert_eq!(drain(&rq_rx), vec![Req::Closed(5)], "standalone error shown after a close");
        drop(ev_tx);
        drain(&rq_rx)
    });

    let cfg = Config { overlay_timeout_s: 2, ..Config::default() };
    super::run_overlay(cfg, ev_rx, rq_tx).expect("overlay runs");
    let rest = feeder.join().expect("feeder thread");
    assert_eq!(rest, vec![], "no requests after the channel closed");
}

fn window_flow() {
    let (ev_tx, ev_rx) = async_channel::unbounded::<UiEvent>();
    let (rq_tx, _rq_rx) = async_channel::unbounded::<UiRequest>();
    let feeder = std::thread::spawn(move || {
        let it = Box::new(item("raw-a"));
        std::thread::sleep(Duration::from_millis(500));
        let _ = ev_tx.send_blocking(UiEvent::Loading {
            item: it.clone(),
            anchor: None,
            seq: 1,
            origin: Origin::Overlay,
        });
        let _ = ev_tx.send_blocking(UiEvent::Result {
            item: it,
            plan: Box::new(plan()),
            result: Box::new(result()),
            origin: Origin::Overlay,
        });
        let _ = ev_tx.send_blocking(UiEvent::ShowDetails);
        std::thread::sleep(Duration::from_millis(800));
        shot("09_window");
    });
    super::run_window(Config::default(), ev_rx, rq_tx).expect("window runs");
    feeder.join().expect("feeder thread");
}

/// Retry in the paste window asks again for its own item, never with the origin-less
/// `Retry` the overlay sends.
fn window_retry_flow() {
    let app =
        gtk::Application::new(Some("dev.poe2-pricer.SmokeRetry"), gtk::gio::ApplicationFlags::NON_UNIQUE);
    app.register(None::<&gtk::gio::Cancellable>).expect("register app");
    let (rq_tx, rq_rx) = async_channel::unbounded::<UiRequest>();
    let w = PasteWindow::new(&app, rq_tx);
    let (_, _, _, retry) = w.test_card().test_error_widgets();
    let network = || UiEvent::Error {
        message: "no connection".into(),
        retry_after_s: None,
        kind: ErrorKind::Network,
        detail: None,
        origin: Origin::Window,
    };

    let it = Box::new(item("raw-window"));
    w.handle(UiEvent::Loading { item: it.clone(), anchor: None, seq: 1, origin: Origin::Window });
    w.handle(UiEvent::Result {
        item: it.clone(),
        plan: Box::new(plan()),
        result: Box::new(result()),
        origin: Origin::Window,
    });
    w.handle(network());
    retry.emit_clicked();
    match rq_rx.try_recv() {
        Ok(UiRequest::Search { item, plan: p, origin }) => {
            assert_eq!(item.raw, "raw-window");
            assert_eq!(*p, plan());
            assert_eq!(origin, Origin::Window);
        }
        other => panic!("expected a Search, got {other:?}"),
    }

    // Failed before any result: no plan yet, so the text is checked again.
    w.handle(UiEvent::Loading {
        item: Box::new(item("raw-other")),
        anchor: None,
        seq: 2,
        origin: Origin::Window,
    });
    w.handle(network());
    retry.emit_clicked();
    match rq_rx.try_recv() {
        Ok(UiRequest::CheckText { text, origin }) => {
            assert_eq!(text, "raw-other");
            assert_eq!(origin, Origin::Window);
        }
        other => panic!("expected a CheckText, got {other:?}"),
    }
    assert!(rq_rx.try_recv().is_err());

    // New text that fails before its check starts: the error is not shown under the old
    // item, and there is nothing to retry.
    w.handle(UiEvent::Loading { item: it.clone(), anchor: None, seq: 3, origin: Origin::Window });
    w.handle(UiEvent::Result {
        item: it,
        plan: Box::new(plan()),
        result: Box::new(result()),
        origin: Origin::Window,
    });
    w.test_card().clear_item();
    w.handle(network());
    assert!(!w.test_card().test_header().is_visible());
    assert!(!retry.is_visible());
    w.window.destroy();
    pump(50);
}

#[test]
#[ignore = "needs a Wayland compositor with layer-shell"]
fn display_smoke() {
    gtk::init().expect("display available");
    super::load_css();
    card_editor_flow();
    card_count_flow();
    card_states_flow();
    overlay_capabilities_flow();
    overlay_direct_flow();
    overlay_timeout_flow();
    overlay_flow();
    window_flow();
    window_retry_flow();
}

/// The overlay as an X11 popup: placed at the cursor without a window manager's help, given
/// the keyboard for details and giving it back after. Needs an X server without a window
/// manager and GTK's X11 backend: `GDK_BACKEND=x11 DISPLAY=:5 RUSTFLAGS="--cfg
/// poe2_pricer_display_tests" cargo test --lib ui::smoke::x11_popup_overlay -- --ignored`.
#[test]
#[ignore = "needs an X server"]
fn x11_popup_overlay() {
    use x11rb::connection::Connection;
    use x11rb::protocol::xproto::{ConnectionExt as _, CreateWindowAux, InputFocus, WindowClass};
    use x11rb::{COPY_DEPTH_FROM_PARENT, CURRENT_TIME};

    gtk::init().expect("X display available");
    super::load_css();
    let (conn, screen) = x11rb::connect(None).unwrap();
    let root = conn.setup().roots[screen].root;
    let game = conn.generate_id().unwrap();
    conn.create_window(
        COPY_DEPTH_FROM_PARENT,
        game,
        root,
        0,
        0,
        50,
        50,
        0,
        WindowClass::INPUT_OUTPUT,
        0,
        &CreateWindowAux::new(),
    )
    .unwrap();
    conn.map_window(game).unwrap();
    conn.set_input_focus(InputFocus::PARENT, game, CURRENT_TIME).unwrap().check().unwrap();
    let focus = || conn.get_input_focus().unwrap().reply().unwrap().focus;

    let app = gtk::Application::new(Some("dev.poe2-pricer.SmokeX11"), gtk::gio::ApplicationFlags::NON_UNIQUE);
    app.register(None::<&gtk::gio::Cancellable>).expect("register app");
    let (rq_tx, _rq_rx) = async_channel::unbounded::<UiRequest>();
    let o = Overlay::new(&app, 0, rq_tx);
    let win = o.window();
    let caps = crate::desktop::backend::x11::XORG_CAPABILITIES;
    o.handle(UiEvent::Capabilities(caps));
    let anchor = Anchor { monitor: None, x: 300, y: 200, monitor_width: 1280, monitor_height: 800 };
    let it = Box::new(item("raw-x11"));
    o.handle(UiEvent::Loading { item: it.clone(), anchor: Some(anchor), seq: 1, origin: Origin::Overlay });
    o.handle(UiEvent::Result {
        item: it,
        plan: Box::new(plan()),
        result: Box::new(result()),
        origin: Origin::Overlay,
    });
    pump(400);

    let xid = win.surface().unwrap().downcast::<gdk4_x11::X11Surface>().unwrap().xid() as u32;
    assert!(conn.get_window_attributes(xid).unwrap().reply().unwrap().override_redirect);
    let at = conn.translate_coordinates(xid, root, 0, 0).unwrap().reply().unwrap();
    let pl = super::logic::place_card_on(300, 200, win.width(), win.height(), 1280, 800, None);
    assert_eq!((i32::from(at.dst_x), i32::from(at.dst_y)), (pl.left, pl.top));
    assert_eq!(focus(), game, "the compact card leaves the keyboard to the game");

    o.handle(UiEvent::ShowDetails);
    pump(300);
    assert_eq!(focus(), xid, "details take the keyboard");
    o.handle(UiEvent::Close);
    pump(100);
    assert!(!win.is_visible());
    assert_eq!(focus(), game, "closing gives it back");
    win.destroy();
    pump(50);
}
