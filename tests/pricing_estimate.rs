//! Median/outlier estimate and listing conversion (no network).

use std::path::PathBuf;

use poe_pc::config::Config;
use poe_pc::pricing::ninja::{Overview, RateTable};
use poe_pc::pricing::{Estimate, build_listings, estimate};
use poe_pc::trade::FetchResult;
use serde_json::json;

fn read(rel: &str) -> String {
    std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

fn rates() -> RateTable {
    RateTable::from_overview(&Overview::from_json(&read("tests/data/ninja_exchange_currency.json")).unwrap())
}

fn captured_fetch() -> Vec<FetchResult> {
    let v: serde_json::Value = serde_json::from_str(&read("tests/data/trade_fetch_response.json")).unwrap();
    serde_json::from_value(v["result"].clone()).unwrap()
}

fn listing(amount: f64, currency: &str) -> FetchResult {
    serde_json::from_value(json!({
        "id": format!("{amount}{currency}"),
        "listing": {
            "indexed": "2026-12-14T10:00:00Z",
            "price": {"type": "~price", "amount": amount, "currency": currency},
            "account": {"name": "Seller#0000"}
        },
        "item": {}
    }))
    .unwrap()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

#[test]
fn median_odd_and_even() {
    let e = estimate(&[4.0, 2.0, 3.0]).unwrap();
    assert_eq!(e, Estimate { median: 3.0, low: 2.0, high: 4.0, dropped: 0, used: 3 });
    // 1 is below half of median(2, 3) = 2.5 → an outlier.
    let e = estimate(&[3.0, 1.0, 2.0]).unwrap();
    assert_eq!(e, Estimate { median: 2.5, low: 2.0, high: 3.0, dropped: 1, used: 2 });
    let e = estimate(&[5.0, 2.0, 4.0, 3.0]).unwrap();
    assert_eq!((e.median, e.dropped, e.used), (3.5, 0, 4));
    assert_eq!(estimate(&[5.0]).unwrap().median, 5.0);
    assert_eq!(estimate(&[]), None);
    // Non-positive and non-finite prices are ignored.
    assert_eq!(estimate(&[0.0, -1.0, f64::NAN, f64::INFINITY]), None);
    assert_eq!(estimate(&[f64::NAN, 7.0]).unwrap().median, 7.0);
}

#[test]
fn cheap_outliers_are_dropped_up_to_two() {
    // 1 is below half of median(10, 10, 11, 12) = 10.5 → dropped; 2 likewise.
    let e = estimate(&[1.0, 2.0, 10.0, 10.0, 11.0, 12.0]).unwrap();
    assert_eq!((e.dropped, e.used, e.low, e.median, e.high), (2, 4, 10.0, 10.5, 12.0));
    // At most two are dropped even if a third one is cheap too.
    let e = estimate(&[1.0, 1.0, 1.0, 10.0, 10.0, 10.0, 10.0]).unwrap();
    assert_eq!((e.dropped, e.low), (2, 1.0));
    // Exactly half the median is kept (strictly below is an outlier).
    let e = estimate(&[5.0, 10.0, 10.0]).unwrap();
    assert_eq!(e.dropped, 0);
    // With two prices nothing is dropped.
    let e = estimate(&[1.0, 100.0]).unwrap();
    assert_eq!((e.dropped, e.median), (0, 50.5));
    // Expensive listings are never "outliers".
    let e = estimate(&[10.0, 10.0, 10.0, 1000.0]).unwrap();
    assert_eq!((e.dropped, e.median, e.high), (0, 10.0, 1000.0));
}

#[test]
fn only_the_cheapest_ten_count() {
    let mut prices: Vec<f64> = (1..=10).map(|i| 10.0 + f64::from(i)).collect();
    prices.extend([1000.0, 2000.0, 3000.0]);
    let e = estimate(&prices).unwrap();
    assert_eq!((e.used, e.high, e.median), (10, 20.0, 15.5));
}

#[test]
fn captured_listings_convert_and_drop_the_cheap_regal() {
    let cfg = Config::default();
    let mut notes = Vec::new();
    let p = build_listings(&captured_fetch(), &rates(), &cfg, &mut notes);
    // 1 regal = 0.002994 divine = 0.002994 * 150.6 exalted ≈ 0.45 ex: below half of 1 ex.
    assert_eq!(p.listings.len(), 3);
    assert_eq!(p.listings[0].price.currency, "regal");
    let n0 = p.listings[0].normalized.as_ref().unwrap();
    assert_eq!(n0.currency, "exalted");
    assert!(close(n0.amount, 0.002994 * 150.6));
    assert_eq!(p.listings[0].account, "Seller0#0000");
    assert!(p.listings[0].indexed.is_some());
    let est = p.estimate.unwrap();
    assert_eq!(est.currency, "exalted");
    assert!(close(est.amount, 1.0));
    assert!(close(p.low.unwrap().amount, 1.0));
    assert!(close(p.high.unwrap().amount, 1.0));
    assert_eq!(
        notes,
        vec![
            "ignored 1 suspiciously cheap listing(s) (below half the median)".to_string(),
            "only 3 priced listing(s): low confidence".to_string(),
        ]
    );
}

#[test]
fn listings_are_sorted_by_converted_price() {
    let fetched = vec![listing(30.0, "chaos"), listing(1.0, "divine"), listing(100.0, "exalted")];
    let mut notes = Vec::new();
    let p = build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    let cur: Vec<&str> = p.listings.iter().map(|l| l.price.currency.as_str()).collect();
    // 30 chaos = 30 / 26.26 * 150.6 ≈ 172 ex; 1 divine = 150.6 ex.
    assert_eq!(cur, vec!["exalted", "divine", "chaos"]);
    assert!(close(p.listings[2].normalized.as_ref().unwrap().amount, 30.0 / 26.26 * 150.6));
    assert!(close(p.estimate.unwrap().amount, 150.6));
    assert_eq!(notes, vec!["only 3 priced listing(s): low confidence".to_string()]);
}

#[test]
fn display_currency_and_divine_threshold() {
    let fetched: Vec<FetchResult> = [300.0, 310.0, 320.0, 330.0, 340.0].iter().map(|a| listing(*a, "exalted")).collect();

    let cfg = Config { display_currency: "chaos".into(), ..Config::default() };
    let p = build_listings(&fetched, &rates(), &cfg, &mut Vec::new());
    let e = p.estimate.unwrap();
    assert_eq!(e.currency, "chaos");
    assert!(close(e.amount, 320.0 / 150.6 * 26.26));

    // Exalted with a threshold of 200: the median (320 ex) is above it → divine.
    let mut cfg = Config { divine_threshold_exalted: 200.0, ..Config::default() };
    let mut notes = Vec::new();
    let p = build_listings(&fetched, &rates(), &cfg, &mut notes);
    let e = p.estimate.unwrap();
    assert_eq!(e.currency, "divine");
    assert!(close(e.amount, 320.0 / 150.6));
    assert!(p.listings.iter().all(|l| l.normalized.as_ref().unwrap().currency == "divine"));
    assert!(notes.is_empty(), "{notes:?}");

    // Below the threshold it stays in exalted.
    cfg.divine_threshold_exalted = 1000.0;
    let p = build_listings(&fetched, &rates(), &cfg, &mut Vec::new());
    assert_eq!(p.estimate.unwrap().currency, "exalted");
}

#[test]
fn unknown_currencies_and_missing_rates() {
    let mut notes = Vec::new();
    let fetched = vec![listing(5.0, "exalted"), listing(2.0, "mystery-orb"), listing(6.0, "exalted")];
    let p = build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    assert_eq!(p.listings.len(), 3);
    assert_eq!(p.listings[2].price.currency, "mystery-orb");
    assert!(p.listings[2].normalized.is_none());
    assert!(close(p.estimate.unwrap().amount, 5.5));
    assert!(notes.iter().any(|n| n.contains("1 listing(s) in a currency without a known rate")), "{notes:?}");

    // No rates at all but a single currency: summarized as listed.
    let mut notes = Vec::new();
    let fetched = vec![listing(3.0, "divine"), listing(4.0, "divine"), listing(5.0, "divine")];
    let p = build_listings(&fetched, &RateTable::empty(), &Config::default(), &mut notes);
    let e = p.estimate.unwrap();
    assert_eq!((e.amount, e.currency.as_str()), (4.0, "divine"));
    assert!(notes.iter().any(|n| n.contains("no exchange rates available")), "{notes:?}");

    // No rates and mixed currencies: listings shown, no estimate.
    let mut notes = Vec::new();
    let fetched = vec![listing(3.0, "divine"), listing(4.0, "chaos")];
    let p = build_listings(&fetched, &RateTable::empty(), &Config::default(), &mut notes);
    assert_eq!(p.listings.len(), 2);
    assert_eq!(p.estimate, None);
}

#[test]
fn unpriced_listings_are_skipped() {
    let mut unpriced = listing(1.0, "exalted");
    unpriced.listing.price = None;
    let fetched = vec![unpriced, listing(0.0, "exalted"), listing(2.0, "exalted")];
    let mut notes = Vec::new();
    let p = build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    assert_eq!(p.listings.len(), 1);
    assert!(notes.iter().any(|n| n == "2 listing(s) without a usable price ignored"), "{notes:?}");
    let p = build_listings(&[], &rates(), &Config::default(), &mut Vec::new());
    assert_eq!((p.listings.len(), p.estimate), (0, None));
}
