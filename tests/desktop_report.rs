//! Human-readable `poe2-pricer check` output.

use poe2_pricer::desktop::report::{render_check, summary_line};
use poe2_pricer::model::{Confidence, Item, Listing, Note, Price, PriceResult, PriceSource, Rarity};

fn item() -> Item {
    Item {
        item_class: "Body Armours".into(),
        rarity: Rarity::Rare,
        name: Some("Hate Pelt".into()),
        base_type: "Soldier Cuirass".into(),
        item_level: Some(82),
        quality: Some(20),
        stack_size: None,
        gem_level: None,
        sockets: 2,
        map_tier: None,
        properties: vec![],
        mods: vec![],
        corrupted: true,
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

fn price(amount: f64, currency: &str) -> Price {
    Price { amount, currency: currency.into() }
}

fn listing(p: Price, n: Option<Price>, indexed: Option<&str>, account: &str) -> Listing {
    Listing {
        price: p,
        normalized: n,
        indexed: indexed.map(Into::into),
        account: account.into(),
        seller_online: None,
        negotiable: false,
    }
}

const NOW: i64 = 1_797_243_753; // 2026-12-14T10:22:33Z

#[test]
fn full_report() {
    let r = PriceResult {
        source: PriceSource::Trade,
        estimate: Some(price(12.0, "exalted")),
        low: Some(price(9.0, "exalted")),
        high: Some(price(15.5, "exalted")),
        total_listed: Some(24),
        listings: vec![
            listing(
                price(9.0, "exalted"),
                Some(price(9.0, "exalted")),
                Some("2026-12-14T10:20:00Z"),
                "seller#1234",
            ),
            listing(price(10.0, "exalted"), None, Some("2026-12-14T07:00:00Z"), "other#0001"),
            listing(
                price(1.0, "divine"),
                Some(price(15.5, "exalted")),
                Some("2026-12-11T10:00:00Z"),
                "rich#9",
            ),
            listing(price(3.0, "chaos"), None, None, "nodate#5"),
        ],
        trade_url: Some("https://www.pathofexile.com/trade2/search/poe2/Standard/abc123".into()),
        notes: vec![Note::Other("widened search: 0 results with all mods".into())],
        plan: None,
        confidence: Confidence::default(),
        equivalent: None,
        value_in_exalted: None,
        trend: None,
        data_age_s: None,
    };
    insta::assert_snapshot!("report_full", render_check(&item(), &r, NOW));
    assert_eq!(summary_line(&item(), &r), "Hate Pelt Soldier Cuirass: ~12 ex (9–15.5 ex, 24 listed)");
}

#[test]
fn minimal_report() {
    let mut it = item();
    it.name = None;
    it.rarity = Rarity::Currency;
    it.item_class = "Stackable Currency".into();
    it.base_type = "Divine Orb".into();
    it.item_level = None;
    it.corrupted = false;
    it.stack_size = Some((3, 20));
    let r = PriceResult {
        source: PriceSource::Ninja,
        estimate: Some(price(312.4, "exalted")),
        low: None,
        high: None,
        total_listed: None,
        listings: vec![],
        trade_url: None,
        notes: vec![],
        plan: None,
        confidence: Confidence::default(),
        equivalent: None,
        value_in_exalted: None,
        trend: None,
        data_age_s: None,
    };
    insta::assert_snapshot!("report_minimal", render_check(&it, &r, NOW));
    assert_eq!(summary_line(&it, &r), "Divine Orb: ~312 ex");
    let none = PriceResult { estimate: None, ..r };
    assert_eq!(summary_line(&it, &none), "Divine Orb: no estimate");
}
