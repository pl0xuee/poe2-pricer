//! Display smoke test. Needs a running Wayland compositor with wlr-layer-shell (e.g. a
//! headless sway: `WLR_BACKENDS=headless WLR_HEADLESS_OUTPUTS=2 sway`, outputs named
//! HEADLESS-1/2), so it is compiled only with `--cfg poe_pc_display_tests` and `#[ignore]`d:
//! `RUSTFLAGS="--cfg poe_pc_display_tests" WAYLAND_DISPLAY=… cargo test ui::smoke -- --ignored --nocapture`.
//! Set `POE_PC_SMOKE_SHOTS=<dir>` to also save `grim` screenshots at each step.
//!
//! Everything GTK runs on the test thread; a feeder thread plays the daemon.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;

use super::card::{Card, CardCallbacks, CardKind};
use crate::config::Config;
use crate::model::*;
use crate::protocol::{Anchor, UiEvent, UiRequest};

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
        filters: vec![
            f(
                "pseudo.pseudo_total_life",
                "+92 to maximum Life",
                true,
                Some(82.8),
            ),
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
    }
}

fn price(amount: f64, currency: &str) -> Price {
    Price {
        amount,
        currency: currency.into(),
    }
}

fn result() -> PriceResult {
    let listing = |a: f64, c: &str, n: Option<Price>, t: &str| Listing {
        price: price(a, c),
        normalized: n,
        indexed: Some(t.into()),
        account: "Seller#0000".into(),
    };
    PriceResult {
        source: PriceSource::Trade,
        estimate: Some(price(12.0, "exalted")),
        low: Some(price(9.0, "exalted")),
        high: Some(price(15.0, "exalted")),
        total_listed: Some(4),
        listings: vec![
            listing(
                1.0,
                "regal",
                Some(price(0.3, "exalted")),
                "2026-12-13T18:15:18Z",
            ),
            listing(
                9.0,
                "exalted",
                Some(price(9.0, "exalted")),
                "2026-12-14T02:13:18Z",
            ),
            listing(12.0, "exalted", None, "2026-01-01T00:00:00Z"),
        ],
        trade_url: Some("https://www.pathofexile.com/trade2/search/poe2/Standard/abc".into()),
        notes: vec!["widened search: 0 results with all mods".into()],
        plan: Some(plan()),
    }
}

fn shot(name: &str) {
    if let Ok(dir) = std::env::var("POE_PC_SMOKE_SHOTS") {
        let path = format!("{dir}/{name}.png");
        let ok = std::process::Command::new("grim")
            .arg(&path)
            .status()
            .is_ok_and(|s| s.success());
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
        on_search: Box::new(move |_, p| s.borrow_mut().push(*p)),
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
    assert_eq!(
        searches.borrow().len(),
        1,
        "no second search while in flight"
    );

    card.show_error("Rate limited", Some(3));
    assert!(search.is_sensitive());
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Req {
    Search,
    CheckText,
    OpenUrl,
    Closed,
    DetailsOpened,
}

fn kind(r: &UiRequest) -> Req {
    match r {
        UiRequest::Search { .. } => Req::Search,
        UiRequest::CheckText { .. } => Req::CheckText,
        UiRequest::OpenUrl { .. } => Req::OpenUrl,
        UiRequest::Closed => Req::Closed,
        UiRequest::DetailsOpened => Req::DetailsOpened,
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
            anchor: Some(a1)
        }));
        wait(600);
        shot("01_loading");
        assert!(send(UiEvent::Result {
            item: it.clone(),
            plan: Box::new(plan()),
            result: Box::new(result())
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
        assert_eq!(drain(&rq_rx), vec![Req::Closed], "Closed exactly once");

        // Bottom-right of the second monitor: flipped up-left, clamped inside.
        let it2 = Box::new(item("raw-b"));
        assert!(send(UiEvent::Loading {
            item: it2.clone(),
            anchor: Some(a2)
        }));
        wait(300);
        // Stale result for the old item is ignored while loading.
        assert!(send(UiEvent::Result {
            item: it.clone(),
            plan: Box::new(plan()),
            result: Box::new(result())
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
            result: Box::new(r)
        }));
        wait(600);
        shot("05_no_listings_monitor2");
        assert!(send(UiEvent::Error {
            message: "Rate limited by the trade API".into(),
            retry_after_s: Some(4)
        }));
        wait(1200);
        shot("06_error_countdown");
        assert!(send(UiEvent::Toast {
            message: "No item under cursor".into(),
            anchor: None
        }));
        wait(500);
        shot("07_toast");
        assert_eq!(drain(&rq_rx), vec![]);
        wait(2300);
        assert_eq!(
            drain(&rq_rx),
            vec![Req::Closed],
            "toast auto-closes after 2 s"
        );

        // Auto-close after overlay_timeout_s (2 s in this test).
        assert!(send(UiEvent::Loading {
            item: it.clone(),
            anchor: None
        }));
        assert!(send(UiEvent::Result {
            item: it.clone(),
            plan: Box::new(plan()),
            result: Box::new(result())
        }));
        wait(1000);
        assert_eq!(drain(&rq_rx), vec![]);
        wait(1600);
        assert_eq!(drain(&rq_rx), vec![Req::Closed], "auto-close after timeout");

        // Result after the user closed: not reopened, no second Closed.
        assert!(send(UiEvent::Loading {
            item: it.clone(),
            anchor: None
        }));
        wait(200);
        assert!(send(UiEvent::Close));
        assert!(send(UiEvent::Result {
            item: it.clone(),
            plan: Box::new(plan()),
            result: Box::new(result())
        }));
        wait(3000);
        assert_eq!(drain(&rq_rx), vec![Req::Closed]);
        // ...but ShowDetails reuses it (details mode never auto-closes).
        assert!(send(UiEvent::ShowDetails));
        wait(2500);
        shot("08_details_reopened");
        assert_eq!(drain(&rq_rx), vec![Req::DetailsOpened]);
        drop(ev_tx);
        drain(&rq_rx)
    });

    let cfg = Config {
        overlay_timeout_s: 2,
        ..Config::default()
    };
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
        });
        let _ = ev_tx.send_blocking(UiEvent::Result {
            item: it,
            plan: Box::new(plan()),
            result: Box::new(result()),
        });
        let _ = ev_tx.send_blocking(UiEvent::ShowDetails);
        std::thread::sleep(Duration::from_millis(800));
        shot("09_window");
    });
    super::run_window(Config::default(), ev_rx, rq_tx).expect("window runs");
    feeder.join().expect("feeder thread");
}

#[test]
#[ignore = "needs a Wayland compositor with layer-shell"]
fn display_smoke() {
    gtk::init().expect("display available");
    super::load_css();
    card_editor_flow();
    overlay_flow();
    window_flow();
}
