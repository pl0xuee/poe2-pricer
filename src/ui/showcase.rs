//! Showcase render for the README: four result cards side by side, one per value tier, with
//! sample data (the currency card's trend is the Orb of Alchemy line of the poe.ninja test
//! fixture). Display-only, like smoke.rs: needs a Wayland compositor and
//! `--cfg poe2_pricer_display_tests`. `POE2_PRICER_SMOKE_SHOTS=<dir>` saves `showcase.png`.
//! Currency icons appear when they are in the icon cache (`crate::icons`).

use std::rc::Rc;
use std::time::Duration;

use gtk::glib;
use gtk::prelude::*;

use super::card::{Card, CardCallbacks};
use crate::model::*;

fn item(rarity: Rarity, name: Option<&str>, base: &str, class: &str) -> Item {
    Item {
        item_class: class.into(),
        rarity,
        name: name.map(Into::into),
        base_type: base.into(),
        item_level: None,
        quality: None,
        stack_size: None,
        gem_level: None,
        sockets: 0,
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
        raw: String::new(),
    }
}

fn filter(id: &str, label: &str, enabled: bool, min: Option<f64>) -> StatFilter {
    StatFilter { stat_id: id.into(), label: label.into(), enabled, min, max: None, value: None }
}

fn plan(base: Option<&str>, filters: Vec<StatFilter>) -> QueryPlan {
    QueryPlan {
        league: "Standard".into(),
        base_type: base.map(Into::into),
        category: None,
        name: None,
        rarity: None,
        item_level_min: None,
        quality_min: None,
        gem_level_min: None,
        sockets_min: None,
        corrupted: None,
        identified: None,
        count_min: None,
        filters,
        listing_status: "online".into(),
        collapse: false,
        item_level_enabled: true,
        alt_category: None,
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

fn ago(minutes: u64) -> String {
    let t = super::logic::now_unix() - (minutes as i64) * 60;
    glib::DateTime::from_unix_utc(t)
        .and_then(|d| d.format_iso8601())
        .map(|s| s.to_string())
        .unwrap_or_default()
}

fn listing(amount: f64, currency: &str, normalized: Option<Price>, minutes: u64) -> Listing {
    Listing {
        price: price(amount, currency),
        normalized,
        indexed: Some(ago(minutes)),
        account: String::new(),
        seller_online: Some(OnlineState::Online),
        negotiable: false,
    }
}

fn explicit(text: &str, stat_id: &str, tier: u32) -> ItemMod {
    ItemMod {
        source: ModSource::Explicit,
        affix: None,
        name: None,
        tier: Some(tier),
        header: None,
        text: text.into(),
        values: vec![],
        ranges: vec![],
        stat_id: Some(stat_id.into()),
        stat_value: None,
    }
}

fn trade(estimate: Price, low: Price, high: Price, total: u32, listings: Vec<Listing>) -> PriceResult {
    PriceResult {
        source: PriceSource::Trade,
        estimate: Some(estimate),
        low: Some(low),
        high: Some(high),
        total_listed: Some(total),
        listings,
        trade_url: Some("https://www.pathofexile.com/trade2/search/poe2/Standard/x".into()),
        notes: vec![],
        plan: None,
        confidence: Confidence::default(),
        equivalent: None,
        value_in_exalted: None,
        trend: None,
        data_age_s: None,
    }
}

fn card(it: &Item, p: &QueryPlan, r: &PriceResult, details: bool) -> Rc<Card> {
    let c = Card::new(CardCallbacks {
        on_details: Box::new(|_| {}),
        on_open_url: Box::new(|_| {}),
        on_open_search: Box::new(|_| {}),
        on_search: Box::new(|_, _| {}),
        on_retry: Box::new(|_, _| {}),
    });
    c.show_result(it, p, r);
    if details {
        c.set_details(true);
    }
    c.root.set_valign(gtk::Align::Start);
    c.root.set_size_request(340, -1);
    c
}

fn cards() -> Vec<Rc<Card>> {
    // Big find: a corrupted unique worth several divines.
    let mut uniq = item(Rarity::Unique, Some("Astramentis"), "Stellar Amulet", "Amulets");
    uniq.item_level = Some(82);
    uniq.corrupted = true;
    let mut uniq_r = trade(
        price(3.2, "divine"),
        price(2.9, "divine"),
        price(3.6, "divine"),
        14,
        vec![
            listing(2.9, "divine", Some(price(2.9, "divine")), 22),
            listing(3.2, "divine", None, 95),
            listing(480.0, "exalted", Some(price(3.2, "divine")), 300),
            listing(3.6, "divine", None, 2900),
        ],
    );
    uniq_r.equivalent = Some(price(480.0, "exalted"));
    uniq_r.value_in_exalted = Some(480.0);
    uniq_r.listings[1].seller_online = Some(OnlineState::Afk);
    uniq_r.listings[2].negotiable = true;
    uniq_r.listings[3].seller_online = Some(OnlineState::Offline);
    let uniq_p = plan(None, vec![]);

    // Worth keeping: a good rare ring, with the editor open.
    let mut rare = item(Rarity::Rare, Some("Doom Loop"), "Prismatic Ring", "Rings");
    rare.item_level = Some(81);
    rare.quality = Some(20);
    rare.mods = vec![explicit("+24% to Chaos Resistance", "explicit.stat_3", 2)];
    let mut rare_r = trade(
        price(18.0, "exalted"),
        price(15.0, "exalted"),
        price(24.0, "exalted"),
        37,
        vec![
            listing(2.0, "regal", Some(price(0.8, "exalted")), 40),
            listing(15.0, "exalted", None, 12),
            listing(18.0, "exalted", None, 180),
            listing(24.0, "exalted", None, 1500),
        ],
    );
    let widened = Note::Widened { dropped: "2 of 3 mods required".into() };
    rare_r.notes = vec![widened.clone(), Note::OutliersDropped(1)];
    rare_r.confidence = Confidence { level: ConfidenceLevel::Medium, reasons: vec![widened] };
    rare_r.equivalent = Some(price(0.12, "divine"));
    rare_r.value_in_exalted = Some(18.0);
    let mut rare_p = plan(
        Some("Prismatic Ring"),
        vec![
            filter("pseudo.pseudo_total_life", "+68 to maximum Life", true, Some(61.0)),
            filter(
                "pseudo.pseudo_total_elemental_resistance",
                "+94% total Elemental Resistance",
                true,
                Some(84.0),
            ),
            filter("explicit.stat_3", "+24% to Chaos Resistance", true, Some(20.0)),
        ],
    );
    rare_p.rarity = Some(Rarity::Rare);
    rare_p.category = Some("accessory.ring".into());
    rare_p.item_level_min = Some(75);
    rare_p.count_min = Some(2);

    // Common: a stack of currency priced from poe.ninja, with its 7-day trend.
    let mut alch = item(Rarity::Currency, None, "Orb of Alchemy", "Stackable Currency");
    alch.stack_size = Some((10, 0));
    let each = price(0.64, "exalted");
    let alch_r = PriceResult {
        source: PriceSource::Ninja,
        estimate: Some(each.clone()),
        low: None,
        high: None,
        total_listed: None,
        listings: vec![],
        trade_url: None,
        notes: vec![
            Note::NinjaSource { overview: "Currency".into() },
            Note::StackTotal { n: 10, price: price(6.4, "exalted") },
        ],
        plan: None,
        confidence: Confidence::default(),
        equivalent: None,
        value_in_exalted: Some(each.amount),
        trend: Some(Trend {
            change_pct: 259.1,
            points: vec![None, None, None, Some(0.0), Some(56.18), Some(202.2), Some(259.1)],
            // The fixture's 274.8 div at 150.6 ex each.
            volume: Some(274.8 * 150.6),
        }),
        data_age_s: None,
    };

    // Vendor material: a plain normal item.
    let mut junk = item(Rarity::Normal, None, "Rusted Greathelm", "Helmets");
    junk.item_level = Some(45);
    let mut junk_r = trade(
        price(0.2, "exalted"),
        price(0.1, "exalted"),
        price(0.3, "exalted"),
        3,
        vec![
            listing(1.0, "transmute", Some(price(0.1, "exalted")), 30),
            listing(0.2, "exalted", None, 240),
            listing(1.0, "aug", Some(price(0.3, "exalted")), 900),
        ],
    );
    junk_r.notes = vec![Note::FewListings(3)];
    junk_r.confidence = Confidence { level: ConfidenceLevel::Low, reasons: vec![Note::FewListings(3)] };
    junk_r.value_in_exalted = Some(0.2);

    vec![
        card(&uniq, &uniq_p, &uniq_r, false),
        card(&rare, &rare_p, &rare_r, true),
        card(&alch, &plan(None, vec![]), &alch_r, false),
        card(&junk, &plan(None, vec![]), &junk_r, false),
    ]
}

fn pump(ms: u64) {
    let ctx = glib::MainContext::default();
    let end = std::time::Instant::now() + Duration::from_millis(ms);
    while std::time::Instant::now() < end {
        while ctx.iteration(false) {}
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
#[ignore = "needs a Wayland compositor"]
fn showcase() {
    gtk::init().expect("display available");
    super::load_css();
    let win = gtk::Window::new();
    win.add_css_class("poe-showcase");
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 0);
    row.set_halign(gtk::Align::Center);
    row.set_valign(gtk::Align::Center);
    let cards = cards();
    for c in &cards {
        row.append(&c.root);
    }
    win.set_child(Some(&row));
    win.present();
    pump(1500);
    if let Ok(dir) = std::env::var("POE2_PRICER_SMOKE_SHOTS") {
        let path = format!("{dir}/showcase.png");
        let ok = std::process::Command::new("grim")
            .args(["-o", "HEADLESS-1", &path])
            .status()
            .is_ok_and(|s| s.success());
        eprintln!("screenshot {path}: {ok}");
    }
    win.close();
    pump(100);
}
