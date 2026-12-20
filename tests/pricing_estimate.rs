//! Median/outlier estimate and listing conversion (no network).

use std::path::PathBuf;

use poe2_pricer::config::Config;
use poe2_pricer::model::{ConfidenceLevel, Note, OnlineState};
use poe2_pricer::pricing::ninja::{Overview, RateTable};
use poe2_pricer::pricing::{Estimate, build_listings, confidence, estimate};
use poe2_pricer::trade::FetchResult;
use serde_json::json;

/// Note texts as the user sees them.
fn texts(notes: &[Note]) -> Vec<String> {
    notes.iter().map(ToString::to_string).collect()
}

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

/// A synthetic listing from its own seller.
fn listing(amount: f64, currency: &str) -> FetchResult {
    listing_by(amount, currency, &format!("Seller{amount}{currency}#0000"))
}

fn listing_by(amount: f64, currency: &str, account: &str) -> FetchResult {
    serde_json::from_value(json!({
        "id": format!("{amount}{currency}"),
        "listing": {
            "indexed": "2026-12-14T10:00:00Z",
            "price": {"type": "~price", "amount": amount, "currency": currency},
            "account": {"name": account}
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
    // A normal 1-2-3 spread is not price-fixing bait: nothing is dropped below 5 listings.
    let e = estimate(&[3.0, 1.0, 2.0]).unwrap();
    assert_eq!(e, Estimate { median: 2.0, low: 1.0, high: 3.0, dropped: 0, used: 3 });
    let e = estimate(&[5.0, 2.0, 4.0, 3.0]).unwrap();
    // Even count: the lower middle price, so the estimate is a listed price.
    assert_eq!((e.median, e.dropped, e.used), (3.0, 0, 4));
    assert_eq!(estimate(&[5.0]).unwrap().median, 5.0);
    assert_eq!(estimate(&[]), None);
    // Non-positive and non-finite prices are ignored.
    assert_eq!(estimate(&[0.0, -1.0, f64::NAN, f64::INFINITY]), None);
    assert_eq!(estimate(&[f64::NAN, 7.0]).unwrap().median, 7.0);
}

#[test]
fn two_listings_use_the_cheapest() {
    // Live case: 15 ex and 5 div (751.5 ex). The mean (383 ex) matches no listing.
    let e = estimate(&[751.5, 15.0]).unwrap();
    assert_eq!(e, Estimate { median: 15.0, low: 15.0, high: 751.5, dropped: 0, used: 2 });
    let e = estimate(&[1.0, 100.0]).unwrap();
    assert_eq!((e.dropped, e.median), (0, 1.0));
}

#[test]
fn cheap_outliers_single_pass() {
    // n = 6 < 8: at most one dropped; m = median of all = 10.
    let e = estimate(&[1.0, 2.0, 10.0, 10.0, 11.0, 12.0]).unwrap();
    assert_eq!((e.dropped, e.used, e.low, e.median, e.high), (1, 5, 2.0, 10.0, 12.0));
    // A cluster of cheap prices agrees with itself: nothing dropped.
    let e = estimate(&[1.0, 1.0, 1.0, 10.0, 10.0, 10.0, 10.0]).unwrap();
    assert_eq!((e.dropped, e.low, e.median), (0, 1.0, 10.0));
    let e = estimate(&[20.0, 20.0, 45.0, 50.0, 55.0, 60.0, 70.0, 80.0, 90.0, 100.0]).unwrap();
    assert_eq!((e.dropped, e.median), (0, 55.0));
    // Fewer than 5 listings: nothing dropped.
    assert_eq!(estimate(&[5.0, 10.0, 10.0]).unwrap().dropped, 0);
    assert_eq!(estimate(&[5.0, 12.0, 30.0]).unwrap().dropped, 0);
    // [6, 17, 35, 36, 80]: m = 35; 6 is dropped, 17 is not looked at (n < 8).
    let e = estimate(&[6.0, 17.0, 35.0, 36.0, 80.0]).unwrap();
    assert_eq!((e.dropped, e.used, e.median), (1, 4, 35.0));
    // n >= 8: up to two, both below half of the median of all.
    let e = estimate(&[1.0, 2.0, 10.0, 10.0, 10.0, 11.0, 12.0, 13.0]).unwrap();
    assert_eq!((e.dropped, e.used, e.low), (2, 6, 10.0));
    // Exactly half the median is kept (strictly below is an outlier).
    let e = estimate(&[5.0, 10.0, 10.0, 10.0, 10.0]).unwrap();
    assert_eq!(e.dropped, 0);
    // Expensive listings are never "outliers".
    let e = estimate(&[10.0, 10.0, 10.0, 1000.0]).unwrap();
    assert_eq!((e.dropped, e.median, e.high), (0, 10.0, 1000.0));
}

#[test]
fn only_the_cheapest_twenty_count() {
    let mut prices: Vec<f64> = (1..=20).map(|i| 10.0 + f64::from(i)).collect();
    prices.extend([1000.0, 2000.0, 3000.0]);
    let e = estimate(&prices).unwrap();
    assert_eq!((e.used, e.high, e.median), (20, 30.0, 20.0));
}

#[test]
fn captured_listings_convert_and_keep_the_cheap_regal() {
    let cfg = Config::default();
    let mut notes = Vec::new();
    let p = build_listings(&captured_fetch(), &rates(), &cfg, &mut notes);
    let notes = texts(&notes);
    // 1 regal = 0.002994 divine = 0.002994 * 150.6 exalted ≈ 0.45 ex. With only 3 listings
    // nothing is treated as an outlier.
    assert_eq!(p.listings.len(), 3);
    assert_eq!(p.listings[0].price.currency, "regal");
    let n0 = p.listings[0].normalized.as_ref().unwrap();
    assert_eq!(n0.currency, "exalted");
    assert!(close(n0.amount, 0.002994 * 150.6));
    assert_eq!(p.listings[0].account, "Seller0#0000");
    assert!(p.listings[0].indexed.is_some());
    assert!(p.listings.iter().all(|l| l.seller_online == Some(OnlineState::Online)));
    let est = p.estimate.unwrap();
    assert_eq!(est.currency, "exalted");
    assert!(close(est.amount, 1.0));
    assert!(close(p.low.unwrap().amount, 0.002994 * 150.6));
    assert!(close(p.high.unwrap().amount, 1.0));
    assert_eq!(notes, vec!["estimate from only 3 listing(s): low confidence".to_string()]);
}

#[test]
fn low_confidence_note_counts_the_listings_used() {
    // 5 listings, one dropped as an outlier: the estimate comes from 4.
    let fetched: Vec<FetchResult> =
        [1.0, 30.0, 31.0, 32.0, 33.0].iter().map(|a| listing(*a, "exalted")).collect();
    let mut notes = Vec::new();
    let p = build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    let notes = texts(&notes);
    assert_eq!(p.listings.len(), 5);
    assert!(close(p.estimate.unwrap().amount, 31.0));
    assert_eq!(
        notes,
        vec![
            "ignored 1 suspiciously cheap listing(s) (below half the median)".to_string(),
            "estimate from only 4 listing(s): low confidence".to_string(),
        ]
    );
}

#[test]
fn listings_are_sorted_by_converted_price() {
    let fetched = vec![listing(30.0, "chaos"), listing(1.0, "divine"), listing(100.0, "exalted")];
    let mut notes = Vec::new();
    let cfg = Config { display_currency: "exalted".into(), ..Config::default() };
    let p = build_listings(&fetched, &rates(), &cfg, &mut notes);
    let notes = texts(&notes);
    let cur: Vec<&str> = p.listings.iter().map(|l| l.price.currency.as_str()).collect();
    // 30 chaos = 30 / 26.26 * 150.6 ≈ 172 ex; 1 divine = 150.6 ex.
    assert_eq!(cur, vec!["exalted", "divine", "chaos"]);
    assert!(close(p.listings[2].normalized.as_ref().unwrap().amount, 30.0 / 26.26 * 150.6));
    assert!(close(p.estimate.unwrap().amount, 150.6));
    assert_eq!(notes, vec!["estimate from only 3 listing(s): low confidence".to_string()]);
}

#[test]
fn display_currency_and_divine_threshold() {
    let fetched: Vec<FetchResult> =
        [300.0, 310.0, 320.0, 330.0, 340.0].iter().map(|a| listing(*a, "exalted")).collect();

    let cfg = Config { display_currency: "chaos".into(), ..Config::default() };
    let p = build_listings(&fetched, &rates(), &cfg, &mut Vec::new());
    let e = p.estimate.unwrap();
    assert_eq!(e.currency, "chaos");
    assert!(close(e.amount, 320.0 / 150.6 * 26.26));

    // Exalted without a threshold never switches.
    let mut cfg = Config { display_currency: "exalted".into(), ..Config::default() };
    let p = build_listings(&fetched, &rates(), &cfg, &mut Vec::new());
    assert_eq!(p.estimate.unwrap().currency, "exalted");

    // Exalted with a threshold of 200: the median (320 ex) is above it → divine.
    cfg.divine_threshold_exalted = 200.0;
    let mut notes = Vec::new();
    let p = build_listings(&fetched, &rates(), &cfg, &mut notes);
    let notes = texts(&notes);
    let e = p.estimate.unwrap();
    assert_eq!(e.currency, "divine");
    assert!(close(e.amount, 320.0 / 150.6));
    assert!(p.listings.iter().all(|l| l.normalized.as_ref().unwrap().currency == "divine"));
    assert!(notes.is_empty(), "{notes:?}");

    // Below the threshold it stays in exalted.
    cfg.divine_threshold_exalted = 1000.0;
    let p = build_listings(&fetched, &rates(), &cfg, &mut Vec::new());
    assert_eq!(p.estimate.unwrap().currency, "exalted");

    // Auto: divine from one divine (150.6 ex) on, exalted below.
    let cfg = Config::default();
    let p = build_listings(&fetched, &rates(), &cfg, &mut Vec::new());
    let e = p.estimate.unwrap();
    assert_eq!(e.currency, "divine");
    assert!(close(p.value_in_exalted.unwrap(), 320.0));
    let eq = p.equivalent.unwrap();
    assert_eq!(eq.currency, "exalted");
    assert!(close(eq.amount, 320.0));
    let cheap: Vec<FetchResult> =
        [30.0, 31.0, 32.0, 33.0, 34.0].iter().map(|a| listing(*a, "exalted")).collect();
    let p = build_listings(&cheap, &rates(), &cfg, &mut Vec::new());
    assert_eq!(p.estimate.unwrap().currency, "exalted");
    let eq = p.equivalent.unwrap();
    assert_eq!(eq.currency, "divine");
    assert!(close(eq.amount, 32.0 / 150.6));
}

#[test]
fn partial_rates_lower_the_confidence() {
    let known = |n: usize| (0..n).map(|i| listing(30.0 + i as f64, "exalted"));
    let unknown = |n: usize| (0..n).map(|i| listing(1.0 + i as f64, "mystery-orb"));

    // 3 of 10 without a rate: medium.
    let fetched: Vec<FetchResult> = known(7).chain(unknown(3)).collect();
    let mut notes = Vec::new();
    let p = build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    assert_eq!(notes, vec![Note::PartialRates(3)]);
    assert_eq!((p.priced, p.listings.len()), (10, 10));
    assert!(close(p.estimate.unwrap().amount, 33.0));
    assert_eq!(confidence(&notes, p.priced).level, ConfidenceLevel::Medium);

    // 4 of 10: more than 30%, low.
    let fetched: Vec<FetchResult> = known(6).chain(unknown(4)).collect();
    let mut notes = Vec::new();
    let p = build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    assert_eq!(notes, vec![Note::PartialRates(4)]);
    assert_eq!(confidence(&notes, p.priced).level, ConfidenceLevel::Low);
}

#[test]
fn few_sellers_and_wide_spread_are_noted() {
    let fetched: Vec<FetchResult> = [10.0, 11.0, 12.0, 13.0, 14.0, 15.0]
        .iter()
        .enumerate()
        .map(|(i, a)| listing_by(*a, "exalted", if i % 2 == 0 { "A#0000" } else { "B#0000" }))
        .collect();
    let mut notes = Vec::new();
    build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    assert_eq!(notes, vec![Note::FewSellers(2)]);
    assert_eq!(confidence(&notes, 6).level, ConfidenceLevel::Low);

    let fetched: Vec<FetchResult> =
        [10.0, 11.0, 35.0, 40.0, 45.0].iter().map(|a| listing(*a, "exalted")).collect();
    let mut notes = Vec::new();
    build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    assert_eq!(texts(&notes), vec!["listed prices vary widely".to_string()]);
    assert_eq!(confidence(&notes, 5).level, ConfidenceLevel::Medium);

    // One dear listing above a tight middle is not a wide spread.
    let fetched: Vec<FetchResult> =
        [10.0, 11.0, 12.0, 13.0, 40.0].iter().map(|a| listing(*a, "exalted")).collect();
    let mut notes = Vec::new();
    build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    assert_eq!(notes, vec![]);
}

#[test]
fn twenty_evenly_spread_listings_are_high_confidence() {
    // 1.5 to 5.3 ex: the dearest is over 3 × the cheapest, the middle half (2.3 to 4.3) is not.
    let fetched: Vec<FetchResult> = (0..20).map(|i| listing(1.5 + f64::from(i) * 0.2, "exalted")).collect();
    let mut notes = Vec::new();
    let p = build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    assert_eq!(notes, vec![]);
    assert_eq!(confidence(&notes, p.priced).level, ConfidenceLevel::High);
}

#[test]
fn unknown_currencies_and_missing_rates() {
    let mut notes = Vec::new();
    let fetched = vec![listing(5.0, "exalted"), listing(2.0, "mystery-orb"), listing(6.0, "exalted")];
    let p = build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    let notes = texts(&notes);
    assert_eq!(p.listings.len(), 3);
    assert_eq!(p.listings[2].price.currency, "mystery-orb");
    assert!(p.listings[2].normalized.is_none());
    // Two converted prices (5, 6): the estimate is the cheapest.
    assert!(close(p.estimate.unwrap().amount, 5.0));
    assert!(notes.iter().any(|n| n.contains("1 listing(s) in a currency without a known rate")), "{notes:?}");

    // No rates at all but a single currency: summarized as listed.
    let mut notes = Vec::new();
    let fetched = vec![listing(3.0, "divine"), listing(4.0, "divine"), listing(5.0, "divine")];
    let p = build_listings(&fetched, &RateTable::empty(), &Config::default(), &mut notes);
    let notes = texts(&notes);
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
    let notes = texts(&notes);
    assert_eq!(p.listings.len(), 1);
    assert!(notes.iter().any(|n| n == "2 listing(s) without a usable price ignored"), "{notes:?}");
    let p = build_listings(&[], &rates(), &Config::default(), &mut Vec::new());
    assert_eq!((p.listings.len(), p.estimate), (0, None));
}

#[test]
fn stacked_listings_are_priced_per_unit() {
    // 20 units for 10 ex is 0.5 ex each, not 10 ex.
    let mut stack = listing(10.0, "exalted");
    stack.item = json!({"stackSize": 20});
    let fetched = vec![stack, listing(0.5, "exalted"), listing(0.6, "exalted")];
    let mut notes = Vec::new();
    let p = build_listings(&fetched, &rates(), &Config::default(), &mut notes);
    let notes = texts(&notes);
    assert!(p.listings.iter().all(|l| l.price.amount <= 0.6), "{:?}", p.listings);
    assert!(notes.iter().any(|n| n == "stacked listings shown per unit"), "{notes:?}");
}
