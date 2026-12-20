//! End-to-end `Engine` tests: trade2 and poe.ninja served by wiremock from captured responses
//! (no live network).

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use poe2_pricer::config::Config;
use poe2_pricer::model::{ConfidenceLevel, ErrorKind, Note, PriceResult, PriceSource};
use poe2_pricer::pricing::query::to_search_json;
use poe2_pricer::pricing::{Engine, PriceError};
use poe2_pricer::trade::ratelimit::RequestKind;
use poe2_pricer::trade::{TradeClient, TradeError};
use serde_json::json;
use wiremock::matchers::{body_json, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const LEAGUE: &str = "Conquerors of Wraeclast";
const LEAGUE_PATH: &str = "Conquerors%20of%20Wraeclast";

/// Note texts as the user sees them.
fn texts(notes: &[Note]) -> Vec<String> {
    notes.iter().map(ToString::to_string).collect()
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

fn fixture_text(name: &str) -> String {
    read(&format!("tests/fixtures/{name}.txt"))
}

fn json_resp(status: u16, body: String) -> ResponseTemplate {
    ResponseTemplate::new(status).set_body_raw(body, "application/json")
}

fn config(uri: &str) -> Config {
    let mut cfg = Config::default();
    cfg.endpoints.trade_api = format!("{uri}/api/trade2");
    cfg.endpoints.trade_site = format!("{uri}/trade2");
    cfg.endpoints.ninja_api = format!("{uri}/poe2/api/economy");
    cfg.contact = "test@example.invalid".into();
    cfg
}

/// Server with data/* tables (leagues as given) and the poe.ninja Currency overview.
async fn server_with(leagues: String, ninja_status: u16) -> MockServer {
    let server = MockServer::start().await;
    for (kind, file) in [
        ("stats", "trade_data_stats.json"),
        ("items", "trade_data_items.json"),
        ("static", "trade_data_static.json"),
        ("filters", "trade_data_filters.json"),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/api/trade2/data/{kind}")))
            .respond_with(json_resp(200, read(&format!("tests/data/{file}"))))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/api/trade2/data/leagues"))
        .respond_with(json_resp(200, leagues))
        .mount(&server)
        .await;
    let ninja_body =
        if ninja_status == 200 { read("tests/data/ninja_exchange_currency.json") } else { String::new() };
    Mock::given(method("GET"))
        .and(path("/poe2/api/economy/exchange/current/overview"))
        .and(query_param("league", LEAGUE))
        .and(query_param("type", "Currency"))
        .respond_with(json_resp(ninja_status, ninja_body))
        .mount(&server)
        .await;
    server
}

async fn server() -> MockServer {
    server_with(read("tests/data/trade_leagues.json"), 200).await
}

async fn engine(server: &MockServer, cfg: Config) -> (Engine, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::new_with_cache_dir(cfg, dir.path().join("cache")).await.unwrap();
    let _ = server;
    (e, dir)
}

fn search_id() -> String {
    let v: serde_json::Value = serde_json::from_str(&read("tests/data/trade_search_response.json")).unwrap();
    v["id"].as_str().unwrap().to_string()
}

fn search_path() -> String {
    format!("/api/trade2/search/poe2/{LEAGUE_PATH}")
}

/// Fetch path for ids `skip..skip + 10` of the captured search response.
fn fetch_path(skip: usize) -> String {
    let v: serde_json::Value = serde_json::from_str(&read("tests/data/trade_search_response.json")).unwrap();
    let ids: Vec<&str> =
        v["result"].as_array().unwrap().iter().skip(skip).take(10).map(|id| id.as_str().unwrap()).collect();
    format!("/api/trade2/fetch/{}", ids.join(","))
}

/// The captured fetch response for the first ten ids, and `second` for the next ten.
async fn mount_fetches(server: &MockServer, times: u64, second: String) {
    for (skip, body) in [(0, read("tests/data/trade_fetch_response.json")), (10, second)] {
        Mock::given(method("GET"))
            .and(path(fetch_path(skip)))
            .and(query_param("query", search_id().as_str()))
            .and(query_param("realm", "poe2"))
            .respond_with(json_resp(200, body))
            .expect(times)
            .mount(server)
            .await;
    }
}

/// The captured fetch response; the second fetch (the search matched 686) finds nothing.
async fn mount_fetch(server: &MockServer, times: u64) {
    mount_fetches(server, times, json!({"result": []}).to_string()).await;
}

#[tokio::test]
async fn league_auto_picks_the_current_softcore_trade_league() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    assert_eq!(e.league(), LEAGUE);
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    assert_eq!(e.plan(&item).league, LEAGUE);
}

#[tokio::test]
async fn league_falls_back_to_standard_with_a_note() {
    let leagues = json!({"result": [
        {"id": "Standard", "realm": "poe2", "text": "Standard"},
        {"id": "Hardcore", "realm": "poe2", "text": "Hardcore"}
    ]})
    .to_string();
    let server = server_with(leagues, 200).await;
    Mock::given(method("POST"))
        .and(path("/api/trade2/search/poe2/Standard"))
        .respond_with(json_resp(200, json!({"id": "abc", "result": [], "total": 0}).to_string()))
        .mount(&server)
        .await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    assert_eq!(e.league(), "Standard");
    let item = e.parse(&fixture_text("own_unidentified_unique")).unwrap();
    let r = e.price(&item, &e.plan(&item)).await.unwrap();
    assert!(
        texts(&r.notes)[0].starts_with("no current trade league found; using Standard"),
        "{:?}",
        texts(&r.notes)
    );
}

#[tokio::test]
async fn configured_league_is_used_as_is() {
    let server = server().await;
    let mut cfg = config(&server.uri());
    cfg.league = "Hardcore".into();
    let (e, _d) = engine(&server, cfg).await;
    assert_eq!(e.league(), "Hardcore");
}

#[tokio::test]
async fn currency_is_priced_from_poe_ninja_without_trade_requests() {
    let server = server().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(500)).expect(0).mount(&server).await;
    let (e, _d) = engine(&server, config(&server.uri())).await;

    let item = e.parse(&fixture_text("own_stackable_currency")).unwrap();
    let plan = e.plan(&item);
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.source, PriceSource::Ninja);
    let est = r.estimate.unwrap();
    assert_eq!(est.currency, "exalted");
    assert!((est.amount - 1.0).abs() < 0.01, "{est:?}");
    assert!(r.listings.is_empty());
    assert_eq!(r.plan, None);
    assert_eq!(
        texts(&r.notes),
        vec!["stack of 3: ≈ 3 exalted".to_string(), "poe.ninja exchange (Currency)".to_string()]
    );
    let url = r.trade_url.unwrap();
    assert!(url.starts_with(&format!("{}/trade2/search/poe2/{LEAGUE_PATH}?q=", server.uri())), "{url}");

    // Divine display currency.
    let mut cfg = config(&server.uri());
    cfg.display_currency = "divine".into();
    let (e, _d2) = engine(&server, cfg).await;
    let r = e.price(&item, &plan).await.unwrap();
    let est = r.estimate.unwrap();
    assert_eq!(est.currency, "divine");
    assert!((est.amount - 0.006638).abs() < 1e-9);
}

#[tokio::test]
async fn rare_is_searched_fetched_and_estimated_then_cached() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("armour_high_value_rare_item")).unwrap();
    let plan = e.plan(&item);

    Mock::given(method("POST"))
        .and(path(search_path()))
        .and(body_json(to_search_json(&plan)))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    mount_fetch(&server, 1).await;

    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.source, PriceSource::Trade);
    assert_eq!(r.total_listed, Some(686));
    assert_eq!(r.listings.len(), 3);
    let est = r.estimate.clone().unwrap();
    assert_eq!(est.currency, "exalted");
    assert!((est.amount - 1.0).abs() < 1e-9);
    assert_eq!(r.plan.as_ref(), Some(&plan));
    assert_eq!(
        r.trade_url.as_deref(),
        Some(format!("{}/trade2/search/poe2/{LEAGUE_PATH}/{}", server.uri(), search_id()).as_str())
    );
    // Three listings: too few to call the cheap regal one an outlier.
    assert!(!texts(&r.notes).iter().any(|n| n.contains("suspiciously cheap")), "{:?}", texts(&r.notes));
    assert!(
        texts(&r.notes).iter().any(|n| n == "estimate from only 3 listings: low confidence"),
        "{:?}",
        texts(&r.notes)
    );

    // Same search again within 60 s: served from memory (search/fetch expect(1)).
    let r2 = e.price(&item, &plan).await.unwrap();
    assert!(r2.data_age_s.is_some());
    assert_eq!(PriceResult { data_age_s: None, ..r2 }, r);
}

#[tokio::test]
async fn zero_results_widen_once() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("armour_high_value_rare_item")).unwrap();
    let plan = e.plan(&item);
    let (wider, desc) = poe2_pricer::pricing::query::widen(&plan).unwrap();

    Mock::given(method("POST"))
        .and(path(search_path()))
        .and(body_json(to_search_json(&plan)))
        .respond_with(json_resp(200, json!({"id": "nothing", "result": [], "total": 0}).to_string()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(search_path()))
        .and(body_json(to_search_json(&wider)))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    mount_fetch(&server, 1).await;

    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.plan.as_ref(), Some(&wider));
    assert_eq!(r.total_listed, Some(686));
    assert!(
        texts(&r.notes).contains(&format!("widened search (no results with all filters): {desc}")),
        "{:?}",
        texts(&r.notes)
    );
    // The widened mod count is part of the widening note.
    assert!(!r.notes.iter().any(|n| matches!(n, Note::PartialMatch { .. })), "{:?}", texts(&r.notes));
    assert!(r.estimate.is_some());
}

#[tokio::test]
async fn zero_results_after_widening_is_an_empty_result() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("own_unidentified_unique")).unwrap();
    let plan = e.plan(&item);
    // Nothing to widen for an unidentified unique: exactly one search, no fetch.
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(200, json!({"id": "nothing", "result": [], "total": 0}).to_string()))
        .expect(1)
        .mount(&server)
        .await;
    mount_fetch(&server, 0).await;
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!((r.total_listed, r.estimate.clone(), r.listings.len()), (Some(0), None, 0));
    assert_eq!(r.confidence.level, ConfidenceLevel::Low);
    assert_eq!(
        r.trade_url.as_deref(),
        Some(format!("{}/trade2/search/poe2/{LEAGUE_PATH}/nothing", server.uri()).as_str())
    );
}

#[tokio::test]
async fn api_error_gives_ok_with_a_query_link() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    let plan = e.plan(&item);
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(400, json!({"error": {"code": 2, "message": "Invalid query"}}).to_string()))
        .expect(1)
        .mount(&server)
        .await;
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.source, PriceSource::Trade);
    assert_eq!(r.estimate, None);
    assert!(
        texts(&r.notes).iter().any(|n| n.starts_with("trade search failed:") && n.contains("Invalid query")),
        "{:?}",
        texts(&r.notes)
    );
    assert_eq!(r.confidence.level, ConfidenceLevel::Low);
    let url = r.trade_url.unwrap();
    let expected = e.trade_client().site_url_for_query(LEAGUE, &to_search_json(&plan));
    assert_eq!(url, expected);
    assert!(url.contains("?q=%7B"), "{url}");
}

#[tokio::test]
async fn fetch_failure_keeps_the_search_result() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    let plan = e.plan(&item);
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/api/trade2/fetch/"))
        .respond_with(json_resp(500, "{}".into()))
        .expect(2)
        .mount(&server)
        .await;
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.total_listed, Some(686));
    assert!(r.listings.is_empty());
    assert!(texts(&r.notes).iter().any(|n| n.starts_with("listings not loaded:")), "{:?}", texts(&r.notes));
    // The search response is cached; the second call only redoes the fetch.
    let _ = e.price(&item, &plan).await.unwrap();
}

#[tokio::test]
async fn rate_limit_on_the_widening_search_is_an_error() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("armour_high_value_rare_item")).unwrap();
    let plan = e.plan(&item);
    let (wider, _) = poe2_pricer::pricing::query::widen(&plan).unwrap();
    Mock::given(method("POST"))
        .and(path(search_path()))
        .and(body_json(to_search_json(&plan)))
        .respond_with(json_resp(200, json!({"id": "nothing", "result": [], "total": 0}).to_string()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path(search_path()))
        .and(body_json(to_search_json(&wider)))
        .respond_with(ResponseTemplate::new(429).append_header("Retry-After", "20"))
        .expect(1)
        .mount(&server)
        .await;
    match e.price(&item, &plan).await {
        Err(PriceError::Trade(TradeError::RateLimited { retry_after_s })) => assert_eq!(retry_after_s, 20),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn rate_limit_on_the_fetch_is_an_error() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    let plan = e.plan(&item);
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("^/api/trade2/fetch/"))
        .respond_with(ResponseTemplate::new(429).append_header("Retry-After", "7"))
        .expect(1)
        .mount(&server)
        .await;
    match e.price(&item, &plan).await {
        Err(PriceError::Trade(TradeError::RateLimited { retry_after_s })) => assert_eq!(retry_after_s, 7),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn rate_limit_is_an_error() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(ResponseTemplate::new(429).append_header("Retry-After", "30"))
        .expect(1)
        .mount(&server)
        .await;
    let err = e.price(&item, &e.plan(&item)).await.unwrap_err();
    match err {
        PriceError::Trade(TradeError::RateLimited { retry_after_s }) => assert_eq!(retry_after_s, 30),
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn currency_without_ninja_price_uses_trade() {
    let server = server_with(read("tests/data/trade_leagues.json"), 503).await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("own_stackable_currency")).unwrap();
    let plan = e.plan(&item);
    Mock::given(method("POST"))
        .and(path(search_path()))
        .and(body_json(to_search_json(&plan)))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    mount_fetch(&server, 1).await;
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.source, PriceSource::Trade);
    assert_eq!(texts(&r.notes)[0], "no poe.ninja price; using trade listings");
    // No rates (poe.ninja down): the exalted listings still count (same currency as the display
    // currency), the regal one cannot be converted and is left out of the estimate.
    assert_eq!(r.listings.len(), 3);
    assert_eq!(r.estimate.as_ref().map(|p| (p.amount, p.currency.as_str())), Some((1.0, "exalted")));
    assert!(r.listings[2].normalized.is_none() && r.listings[2].price.currency == "regal");
    assert!(
        texts(&r.notes).iter().any(|n| n.starts_with("1 listing in a currency without a known rate")),
        "{:?}",
        texts(&r.notes)
    );
}

#[tokio::test]
async fn ordinary_support_gem_gets_no_poe_ninja_note() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item =
        e.parse("Item Class: Support Gems\nRarity: Gem\nFaster Projectiles\n--------\nLevel: 1\n").unwrap();
    let plan = e.plan(&item);
    Mock::given(method("POST"))
        .and(path(search_path()))
        .and(body_json(to_search_json(&plan)))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    mount_fetch(&server, 1).await;
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.source, PriceSource::Trade);
    assert!(!texts(&r.notes).iter().any(|n| n.contains("poe.ninja")), "{:?}", texts(&r.notes));
}

#[tokio::test]
async fn edited_plan_for_a_ninja_item_searches_trade() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("own_stackable_currency")).unwrap();
    let mut plan = e.plan(&item);
    // Unedited: poe.ninja.
    assert_eq!(e.price(&item, &plan).await.unwrap().source, PriceSource::Ninja);
    // Edited in the details view ("Listed: Any"): a trade search with that plan.
    plan.listing_status = "any".into();
    plan.edited = true;
    Mock::given(method("POST"))
        .and(path(search_path()))
        .and(body_json(to_search_json(&plan)))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    mount_fetch(&server, 1).await;
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.source, PriceSource::Trade);
    assert_eq!(r.plan.as_ref(), Some(&plan));
    assert!(!texts(&r.notes).iter().any(|n| n.contains("poe.ninja")), "{:?}", texts(&r.notes));
}

#[tokio::test]
async fn auto_league_is_re_resolved_and_plans_follow_it() {
    let server = MockServer::start().await;
    for (kind, file) in [
        ("stats", "trade_data_stats.json"),
        ("items", "trade_data_items.json"),
        ("static", "trade_data_static.json"),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/api/trade2/data/{kind}")))
            .respond_with(json_resp(200, read(&format!("tests/data/{file}"))))
            .mount(&server)
            .await;
    }
    let old = json!({"result": [{"id": "Old League", "realm": "poe2", "text": "Old League"}]}).to_string();
    let new = json!({"result": [{"id": "New League", "realm": "poe2", "text": "New League"}]}).to_string();
    Mock::given(method("GET"))
        .and(path("/api/trade2/data/leagues"))
        .respond_with(json_resp(200, old))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/trade2/data/leagues"))
        .respond_with(json_resp(200, new))
        .with_priority(2)
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/trade2/search/poe2/New%20League"))
        .respond_with(json_resp(200, json!({"id": "abc", "result": [], "total": 0}).to_string()))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let e = Engine::new_with_cache_dir(config(&server.uri()), dir.path().join("cache")).await.unwrap();
    assert_eq!(e.league(), "Old League");
    let item = e.parse(&fixture_text("own_unidentified_unique")).unwrap();
    let plan = e.plan(&item);
    assert_eq!(plan.league, "Old League");
    let e = e.with_league_refresh(Duration::from_millis(50));
    tokio::time::timeout(Duration::from_secs(5), async {
        while e.league() != "New League" {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(e.league(), "New League");
    assert_eq!(r.plan.as_ref().map(|p| p.league.as_str()), Some("New League"));
    assert_eq!(e.plan(&item).league, "New League");
}

#[tokio::test]
async fn twenty_or_more_matches_fetch_a_second_batch() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    let plan = e.plan(&item);
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    mount_fetches(&server, 1, read("tests/data/trade_fetch_response.json")).await;
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.listings.len(), 6);
}

#[tokio::test]
async fn second_batch_is_skipped_when_the_fetch_limit_is_half_used() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    let plan = e.plan(&item);
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(fetch_path(0)))
        .respond_with(json_resp(200, read("tests/data/trade_fetch_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(fetch_path(10)))
        .respond_with(json_resp(200, "{}".into()))
        .expect(0)
        .mount(&server)
        .await;
    // The built-in fetch rules allow 9 per 4 s: with the check's first fetch, 6 are used.
    for _ in 0..5 {
        drop(e.trade_client().limiters().acquire(RequestKind::Fetch).await.unwrap());
    }
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.listings.len(), 3);
}

#[tokio::test]
async fn a_hanging_poe_ninja_leaves_time_for_trade() {
    let server = server().await;
    Mock::given(method("GET"))
        .and(path("/poe2/api/economy/exchange/current/overview"))
        .and(query_param("type", "SoulCores"))
        .respond_with(json_resp(200, "{}".into()).set_delay(Duration::from_secs(10)))
        .mount(&server)
        .await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let e = e.with_price_timeout(Duration::from_secs(2));
    let item = e
        .parse("Item Class: Socketable\nRarity: Currency\nSoul Core of Tacati\n--------\nStack Size: 1/10\n")
        .unwrap();
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    mount_fetch(&server, 1).await;
    let r = e.price(&item, &e.plan(&item)).await.unwrap();
    assert_eq!(r.source, PriceSource::Trade);
    assert!(r.notes.contains(&Note::NoNinjaPrice), "{:?}", texts(&r.notes));
}

/// A fetch response of synthetic exalted listings, each from its own seller.
fn synthetic_fetch(prices: &[f64]) -> String {
    let result: Vec<serde_json::Value> = prices
        .iter()
        .enumerate()
        .map(|(i, amount)| {
            json!({
                "id": format!("synthetic{i}"),
                "listing": {
                    "indexed": "2026-12-14T10:00:00Z",
                    "price": {"type": "~price", "amount": amount, "currency": "exalted"},
                    "account": {"name": format!("Synthetic{i}#0000")}
                },
                "item": {}
            })
        })
        .collect();
    json!({ "result": result }).to_string()
}

#[tokio::test]
async fn default_rare_plan_with_many_listings_is_not_low_confidence() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("high_damage_rare_item")).unwrap();
    let plan = e.plan(&item);
    // The default plan requires N−1 of its N mod filters.
    assert!(plan.count_min.is_some(), "{plan:?}");
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    mount_fetches(&server, 1, synthetic_fetch(&[2.0, 2.0, 3.0, 3.0, 3.0, 4.0, 4.0, 5.0, 5.0, 6.0])).await;
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.listings.len(), 13);
    assert!(!r.notes.iter().any(|n| matches!(n, Note::PartialMatch { .. })), "{:?}", texts(&r.notes));
    assert_ne!(r.confidence.level, ConfidenceLevel::Low, "{:?}", texts(&r.notes));
}

#[tokio::test]
async fn fewer_required_mods_than_the_default_are_noted() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("high_damage_rare_item")).unwrap();
    let mut plan = e.plan(&item);
    let enabled = plan.filters.iter().filter(|f| f.enabled && !f.is_property()).count() as u32;
    // Sent as "at least 1".
    plan.count_min = Some(0);
    plan.edited = true;
    Mock::given(method("POST"))
        .and(path(search_path()))
        .and(body_json(to_search_json(&plan)))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    mount_fetch(&server, 1).await;
    let r = e.price(&item, &plan).await.unwrap();
    assert!(r.notes.contains(&Note::PartialMatch { required: 1, enabled }), "{:?}", texts(&r.notes));
}

#[tokio::test]
async fn fewer_than_twenty_matches_fetch_once() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    let plan = e.plan(&item);
    let mut search: serde_json::Value =
        serde_json::from_str(&read("tests/data/trade_search_response.json")).unwrap();
    search["result"].as_array_mut().unwrap().truncate(15);
    search["total"] = json!(15);
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(200, search.to_string()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(fetch_path(0)))
        .respond_with(json_resp(200, read("tests/data/trade_fetch_response.json")))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(fetch_path(10)))
        .respond_with(json_resp(200, "{}".into()))
        .expect(0)
        .mount(&server)
        .await;
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!((r.total_listed, r.listings.len()), (Some(15), 3));
}

#[tokio::test]
async fn a_slow_check_times_out() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let e = e.with_price_timeout(Duration::from_millis(300));
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(
            json_resp(200, read("tests/data/trade_search_response.json")).set_delay(Duration::from_secs(5)),
        )
        .mount(&server)
        .await;
    let start = Instant::now();
    let err = e.price(&item, &e.plan(&item)).await.unwrap_err();
    assert!(matches!(err, PriceError::Trade(TradeError::Timeout)), "{err:?}");
    assert_eq!(err.kind(), ErrorKind::Timeout);
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
}

#[tokio::test]
async fn a_rate_limit_wait_longer_than_the_time_left_is_a_rate_limit() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let e = e.with_price_timeout(Duration::from_secs(2));
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .expect(3)
        .mount(&server)
        .await;
    // The built-in search rules allow 3 searches per 10 s; the check's search would wait ~10 s.
    for _ in 0..3 {
        e.trade_client().search(LEAGUE, &json!({"query": {}})).await.unwrap();
    }
    let start = Instant::now();
    match e.price(&item, &e.plan(&item)).await {
        Err(PriceError::Trade(TradeError::RateLimited { retry_after_s })) => {
            assert!((9..=10).contains(&retry_after_s), "{retry_after_s}")
        }
        other => panic!("unexpected {other:?}"),
    }
    assert!(start.elapsed() < Duration::from_secs(1), "{:?}", start.elapsed());
}

#[tokio::test]
async fn html_maintenance_page_is_reported_without_markup() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(ResponseTemplate::new(503).set_body_raw(
            "<!DOCTYPE html><html><body><h1>Down for maintenance</h1></body></html>",
            "text/html",
        ))
        .expect(1)
        .mount(&server)
        .await;
    let r = e.price(&item, &e.plan(&item)).await.unwrap();
    let failed = r.notes.iter().find_map(|n| match n {
        Note::SearchFailed { kind, detail } => Some((*kind, detail.clone())),
        _ => None,
    });
    let (kind, detail) = failed.expect("a search-failed note");
    assert_eq!(kind, ErrorKind::Maintenance);
    for text in texts(&r.notes) {
        assert!(!text.contains('<') && !text.contains("maintenance</"), "{text}");
    }
    assert!(!detail.contains('<'), "{detail}");
}

#[tokio::test]
async fn listings_in_the_display_currency_do_not_wait_for_rates() {
    let server = MockServer::start().await;
    for (kind, file) in [
        ("stats", "trade_data_stats.json"),
        ("items", "trade_data_items.json"),
        ("static", "trade_data_static.json"),
        ("leagues", "trade_leagues.json"),
    ] {
        Mock::given(method("GET"))
            .and(path(format!("/api/trade2/data/{kind}")))
            .respond_with(json_resp(200, read(&format!("tests/data/{file}"))))
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/poe2/api/economy/exchange/current/overview"))
        .respond_with(
            json_resp(200, read("tests/data/ninja_exchange_currency.json")).set_delay(Duration::from_secs(5)),
        )
        .mount(&server)
        .await;
    let mut cfg = config(&server.uri());
    cfg.display_currency = "exalted".into();
    let (e, _d) = engine(&server, cfg).await;
    let item = e.parse(&fixture_text("rare_item")).unwrap();
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(200, read("tests/data/trade_search_response.json")))
        .mount(&server)
        .await;
    // The captured listings without the one priced in regal.
    let mut fetched: serde_json::Value =
        serde_json::from_str(&read("tests/data/trade_fetch_response.json")).unwrap();
    fetched["result"].as_array_mut().unwrap().retain(|r| r["listing"]["price"]["currency"] == "exalted");
    Mock::given(method("GET"))
        .and(path(fetch_path(0)))
        .respond_with(json_resp(200, fetched.to_string()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(fetch_path(10)))
        .respond_with(json_resp(200, json!({"result": []}).to_string()))
        .mount(&server)
        .await;
    let start = Instant::now();
    let r = e.price(&item, &e.plan(&item)).await.unwrap();
    assert!(start.elapsed() < Duration::from_secs(2), "{:?}", start.elapsed());
    assert_eq!(r.estimate.map(|p| (p.amount, p.currency)), Some((1.0, "exalted".to_string())));
}

#[tokio::test]
async fn config_change_keeps_poe_ninja_for_an_unedited_plan() {
    let server = server().await;
    Mock::given(method("POST")).respond_with(ResponseTemplate::new(500)).expect(0).mount(&server).await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("own_stackable_currency")).unwrap();
    assert_eq!(e.price(&item, &e.plan(&item)).await.unwrap().source, PriceSource::Ninja);

    let mut cfg = config(&server.uri());
    cfg.display_currency = "divine".into();
    cfg.listing_status = "any".into();
    assert!(e.apply_config(&cfg));
    let plan = e.plan(&item);
    assert_eq!(plan.listing_status, "any");
    let r = e.price(&item, &plan).await.unwrap();
    assert_eq!(r.source, PriceSource::Ninja);
    assert_eq!(r.estimate.unwrap().currency, "divine");
    assert_eq!(r.equivalent.map(|p| p.currency), Some("exalted".to_string()));

    // Other endpoints need a new engine.
    cfg.endpoints.trade_api = "http://127.0.0.1:9/api/trade2".into();
    assert!(!e.apply_config(&cfg));
}

#[tokio::test]
async fn ninja_result_carries_equivalent_value_and_age() {
    let server = server().await;
    let (e, _d) = engine(&server, config(&server.uri())).await;
    let item = e.parse(&fixture_text("own_stackable_currency")).unwrap();
    let r = e.price(&item, &e.plan(&item)).await.unwrap();
    let est = r.estimate.clone().unwrap();
    assert_eq!(r.value_in_exalted, Some(est.amount));
    let eq = r.equivalent.unwrap();
    assert_eq!(eq.currency, "divine");
    assert!((eq.amount - 0.006638).abs() < 1e-9, "{eq:?}");
    assert!(r.data_age_s.is_some_and(|a| a < 60), "{:?}", r.data_age_s);
}

#[tokio::test]
async fn rate_limit_while_loading_tables_downcasts() {
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/trade2/data/stats"))
        .respond_with(ResponseTemplate::new(429).append_header("Retry-After", "12"))
        .mount(&server)
        .await;
    let cfg = config(&server.uri());
    let dir = tempfile::tempdir().unwrap();
    let client = Arc::new(TradeClient::new(&cfg, dir.path().to_path_buf()).unwrap());
    let err = Engine::with_client(cfg, client).await.err().expect("engine without data tables");
    match err.downcast_ref::<TradeError>() {
        Some(TradeError::RateLimited { retry_after_s }) => assert_eq!(*retry_after_s, 12),
        other => panic!("unexpected {other:?} ({err:#})"),
    }
}

#[tokio::test]
async fn switching_to_another_fixed_league_reloads_old_tables() {
    let server = server().await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let cfg = config(&server.uri());
    drop(Engine::new_with_cache_dir(cfg.clone(), cache.clone()).await.unwrap());
    let two_hours_ago = std::time::SystemTime::now() - Duration::from_secs(2 * 3600);
    for name in std::fs::read_dir(&cache).unwrap() {
        let p = name.unwrap().path();
        if p.is_file() {
            std::fs::File::options().append(true).open(&p).unwrap().set_modified(two_hours_ago).unwrap();
        }
    }
    let stats_requests = || async {
        let reqs = server.received_requests().await.unwrap();
        reqs.iter().filter(|r| r.url.path() == "/api/trade2/data/stats").count()
    };
    let e = Engine::new_with_cache_dir(cfg.clone(), cache).await.unwrap();
    assert_eq!(stats_requests().await, 1);
    let mut standard = cfg;
    standard.league = "Standard".into();
    assert!(e.apply_config(&standard));
    assert_eq!(e.league(), "Standard");
    let deadline = Instant::now() + Duration::from_secs(5);
    while stats_requests().await < 2 {
        assert!(Instant::now() < deadline, "data/stats was not reloaded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn unrecognised_mod_is_noted_and_reloads_old_tables() {
    let server = server().await;
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("cache");
    let cfg = config(&server.uri());
    drop(Engine::new_with_cache_dir(cfg.clone(), cache.clone()).await.unwrap());
    // Tables two hours old: still used at startup, old enough to be reloaded.
    let two_hours_ago = std::time::SystemTime::now() - Duration::from_secs(2 * 3600);
    for name in std::fs::read_dir(&cache).unwrap() {
        let p = name.unwrap().path();
        if p.is_file() {
            std::fs::File::options().append(true).open(&p).unwrap().set_modified(two_hours_ago).unwrap();
        }
    }
    let stats_requests = || async {
        let reqs = server.received_requests().await.unwrap();
        reqs.iter().filter(|r| r.url.path() == "/api/trade2/data/stats").count()
    };
    assert_eq!(stats_requests().await, 1);
    let e = Engine::new_with_cache_dir(cfg, cache).await.unwrap();
    Mock::given(method("POST"))
        .and(path(search_path()))
        .respond_with(json_resp(200, json!({"id": "abc", "result": [], "total": 0}).to_string()))
        .mount(&server)
        .await;
    // A synthetic mod line that matches no trade stat.
    let text =
        format!("{}\nSynthetic modifier that matches no trade stat\n", fixture_text("rare_item").trim_end());
    let item = e.parse(&text).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    while stats_requests().await < 2 {
        assert!(Instant::now() < deadline, "data/stats was not reloaded");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let r = e.price(&item, &e.plan(&item)).await.unwrap();
    assert!(
        r.notes.contains(&Note::Unrecognised(vec!["Synthetic modifier that matches no trade stat".into()])),
        "{:?}",
        texts(&r.notes)
    );
    // At most one reload per hour.
    let _ = e.parse(&text).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(stats_requests().await, 2);
}
