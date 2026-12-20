//! poe.ninja cache tests against wiremock (no live network).

use std::path::PathBuf;
use std::time::Duration;

use poe2_pricer::config::Config;
use poe2_pricer::model::Item;
use poe2_pricer::parser::{ParseContext, parse_item};
use poe2_pricer::pricing::ninja::{NinjaCache, StaticData};
use wiremock::matchers::{method, path, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const LEAGUE: &str = "Conquerors of Wraeclast";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap()
}

fn item(fixture: &str) -> Item {
    let ctx = ParseContext::from_trade_json(
        &read("tests/data/trade_data_stats.json"),
        &read("tests/data/trade_data_items.json"),
    )
    .unwrap();
    let mut it = parse_item(&read(&format!("tests/fixtures/{fixture}.txt"))).unwrap();
    ctx.enrich(&mut it);
    it
}

fn static_data() -> StaticData {
    StaticData::from_trade_json(&read("tests/data/trade_data_static.json")).unwrap()
}

fn config(uri: &str) -> Config {
    let mut cfg = Config::default();
    cfg.endpoints.ninja_api = format!("{uri}/poe2/api/economy");
    cfg
}

fn overview_mock(kind: &str, status: u16, body: String) -> Mock {
    Mock::given(method("GET"))
        .and(path("/poe2/api/economy/exchange/current/overview"))
        .and(query_param("league", LEAGUE))
        .and(query_param("type", kind))
        .respond_with(ResponseTemplate::new(status).set_body_raw(body, "application/json"))
}

fn currency_body() -> String {
    read("tests/data/ninja_exchange_currency.json")
}

#[tokio::test]
async fn exalted_orb_is_priced_and_one_request_serves_many_lookups() {
    let server = MockServer::start().await;
    overview_mock("Currency", 200, currency_body()).expect(1).mount(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let cache =
        NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data())).unwrap();

    let exalted = item("own_stackable_currency");
    assert_eq!(cache.candidate_types(&exalted), vec!["Currency"]);
    let p = cache.lookup(LEAGUE, &exalted).await.unwrap();
    assert_eq!(
        (p.id.as_str(), p.name.as_str(), p.ninja_type.as_str()),
        ("exalted", "Exalted Orb", "Currency")
    );
    assert_eq!(p.rates.primary(), Some("divine"));
    assert!((p.value_in_primary - 0.006638).abs() < 1e-12);
    // 1 exalted is 1 exalted; in divine it is the raw primary value; in chaos 0.006638 * 26.26.
    assert!((p.value_in("exalted").unwrap() - 1.0).abs() < 0.01);
    assert!((p.value_in("divine").unwrap() - 0.006638).abs() < 1e-9);
    assert!((p.value_in("chaos").unwrap() - 0.006638 * 26.26).abs() < 1e-9);
    assert!(!p.low_volume());

    // Second lookup and rates: served from memory, no second request (expect(1)).
    let p2 = cache.lookup(LEAGUE, &exalted).await.unwrap();
    assert_eq!(p2, p);
    let rates = cache.rates(LEAGUE).await;
    assert!((rates.convert(1.0, "divine", "exalted").unwrap() - 150.6).abs() < 1e-9);
    // Trade currency ids map onto ninja ids by name ("annul" is Orb of Annulment in both).
    assert!((rates.convert(1.0, "annul", "exalted").unwrap() - 0.1648 * 150.6).abs() < 1e-9);

    // The response was written to disk in an envelope.
    let disk = std::fs::read_to_string(cache.cache_path(LEAGUE, "Currency")).unwrap();
    let v: serde_json::Value = serde_json::from_str(&disk).unwrap();
    assert_eq!(v["league"], LEAGUE);
    assert_eq!(v["type"], "Currency");
    assert_eq!(v["body"]["core"]["primary"], "divine");
}

#[tokio::test]
async fn uncut_gem_found_in_its_static_group() {
    let server = MockServer::start().await;
    overview_mock("UncutGems", 200, read("src/pricing/testdata/ninja_exchange_uncutgems.json"))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let cache =
        NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data())).unwrap();

    let gem = item("uncut_skill_gem");
    assert_eq!(cache.candidate_types(&gem), vec!["UncutGems"]);
    let p = cache.lookup(LEAGUE, &gem).await.unwrap();
    assert_eq!(p.id, "uncut-skill-gem-19");
    assert_eq!(p.ninja_type, "UncutGems");
    assert!((p.value_in_primary - 0.1539).abs() < 1e-12);
}

#[tokio::test]
async fn rares_and_uniques_never_hit_poe_ninja() {
    let server = MockServer::start().await;
    Mock::given(method("GET")).respond_with(ResponseTemplate::new(500)).expect(0).mount(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let cache =
        NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data())).unwrap();
    for f in ["rare_item", "unique_item", "magic_item", "own_unidentified_unique"] {
        let it = item(f);
        assert!(cache.candidate_types(&it).is_empty(), "{f}");
        assert_eq!(cache.lookup(LEAGUE, &it).await, None, "{f}");
    }
}

#[tokio::test]
async fn failure_backs_off_then_retries() {
    let server = MockServer::start().await;
    overview_mock("Currency", 500, "oops".into()).expect(2).mount(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let cache = NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data()))
        .unwrap()
        .with_retry_backoff(Duration::from_millis(300));
    let exalted = item("own_stackable_currency");
    assert_eq!(cache.lookup(LEAGUE, &exalted).await, None);
    // Inside the backoff window: no new request.
    assert_eq!(cache.lookup(LEAGUE, &exalted).await, None);
    assert!(cache.rates(LEAGUE).await.is_empty());
    // After it: one retry (second request), then the backoff doubles (600 ms).
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(cache.lookup(LEAGUE, &exalted).await, None);
    tokio::time::sleep(Duration::from_millis(350)).await;
    assert_eq!(cache.lookup(LEAGUE, &exalted).await, None);
}

#[tokio::test]
async fn retry_after_failure_succeeds() {
    let server = MockServer::start().await;
    overview_mock("Currency", 503, String::new()).up_to_n_times(1).expect(1).mount(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let cache = NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data()))
        .unwrap()
        .with_retry_backoff(Duration::from_millis(100));
    let exalted = item("own_stackable_currency");
    assert_eq!(cache.lookup(LEAGUE, &exalted).await, None);
    overview_mock("Currency", 200, currency_body()).expect(1).mount(&server).await;
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(cache.lookup(LEAGUE, &exalted).await.is_some());
    // A success is kept for the TTL: no further requests (expect(1) each).
    assert!(cache.lookup(LEAGUE, &exalted).await.is_some());
}

fn text_item(text: &str) -> Item {
    let ctx = ParseContext::from_trade_json(
        &read("tests/data/trade_data_stats.json"),
        &read("tests/data/trade_data_items.json"),
    )
    .unwrap();
    let mut it = parse_item(text).unwrap();
    ctx.enrich(&mut it);
    it
}

#[tokio::test]
async fn soul_cores_are_priced_from_the_soulcores_type() {
    let server = MockServer::start().await;
    overview_mock("SoulCores", 200, read("src/pricing/testdata/ninja_exchange_soulcores.json"))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let cache =
        NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data())).unwrap();
    let core = text_item(
        "Item Class: Socketable\nRarity: Currency\nSoul Core of Tacati\n--------\nStack Size: 1/10\n",
    );
    assert_eq!(cache.candidate_types(&core), vec!["SoulCores", "Currency"]);
    assert!(cache.expects_price(&core));
    let p = cache.lookup(LEAGUE, &core).await.unwrap();
    assert_eq!((p.id.as_str(), p.ninja_type.as_str()), ("soul-core-of-tacati", "SoulCores"));
    assert!(p.value_in_primary > 0.0);
}

#[tokio::test]
async fn idols_are_priced_from_the_idols_type() {
    let server = MockServer::start().await;
    // Static group Ritual: Ritual and Fragments come first and do not list idols.
    for kind in ["Ritual", "Fragments"] {
        let empty = r#"{"core":{"primary":"divine","rates":{"exalted":150.3}},"lines":[],"items":[]}"#;
        overview_mock(kind, 200, empty.into()).expect(1).mount(&server).await;
    }
    overview_mock("Idols", 200, read("src/pricing/testdata/ninja_exchange_idols.json"))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let cache =
        NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data())).unwrap();
    let idol = text_item("Item Class: Socketable\nRarity: Currency\nBear Idol\n--------\nStack Size: 1/10\n");
    assert_eq!(cache.candidate_types(&idol), vec!["Ritual", "Fragments", "Idols", "SoulCores"]);
    let p = cache.lookup(LEAGUE, &idol).await.unwrap();
    assert_eq!((p.id.as_str(), p.ninja_type.as_str()), ("bear-idol", "Idols"));
}

#[test]
fn ordinary_support_gems_are_not_expected_on_poe_ninja() {
    let dir = tempfile::tempdir().unwrap();
    let cache = NinjaCache::new(&config("http://127.0.0.1:9"), dir.path().to_path_buf(), Some(static_data()))
        .unwrap();
    let gem = text_item("Item Class: Support Gems\nRarity: Gem\nFaster Projectiles\n--------\nLevel: 1\n");
    // Still looked up (it could be a lineage gem), but a miss is not worth a note.
    assert_eq!(cache.candidate_types(&gem), vec!["LineageSupportGems"]);
    assert!(!cache.expects_price(&gem));
    assert!(cache.expects_price(&item("own_stackable_currency")));
}

#[tokio::test]
async fn invalid_json_counts_as_a_failure() {
    let server = MockServer::start().await;
    overview_mock("Currency", 200, "<html>maintenance</html>".into()).expect(1).mount(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let cache =
        NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data())).unwrap();
    assert_eq!(cache.lookup(LEAGUE, &item("own_stackable_currency")).await, None);
    assert!(!cache.cache_path(LEAGUE, "Currency").exists());
}

#[tokio::test]
async fn fresh_disk_copy_needs_no_request() {
    let server = MockServer::start().await;
    overview_mock("Currency", 200, currency_body()).expect(1).mount(&server).await;
    let dir = tempfile::tempdir().unwrap();
    {
        let cache =
            NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data())).unwrap();
        assert!(cache.lookup(LEAGUE, &item("own_stackable_currency")).await.is_some());
    }
    // A new cache (new process) reads the disk copy instead of downloading again.
    let cache =
        NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data())).unwrap();
    let p = cache.lookup(LEAGUE, &item("own_stackable_currency")).await.unwrap();
    assert_eq!(p.id, "exalted");
}

#[tokio::test]
async fn stale_copy_is_used_when_refresh_fails() {
    let dir = tempfile::tempdir().unwrap();
    {
        let server = MockServer::start().await;
        overview_mock("Currency", 200, currency_body()).expect(1).mount(&server).await;
        let cache =
            NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data())).unwrap();
        assert!(cache.lookup(LEAGUE, &item("own_stackable_currency")).await.is_some());
    }
    // TTL zero: the disk copy is stale, so one refresh is attempted; it fails and the stale copy
    // is returned.
    let server = MockServer::start().await;
    overview_mock("Currency", 503, String::new()).expect(1..).mount(&server).await;
    let cache = NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data()))
        .unwrap()
        .with_ttl(Duration::ZERO);
    let p = cache.lookup(LEAGUE, &item("own_stackable_currency")).await.unwrap();
    assert_eq!(p.id, "exalted");
    assert_eq!(p.rates.primary(), Some("divine"));
}

#[tokio::test]
async fn expired_copy_is_refreshed() {
    let dir = tempfile::tempdir().unwrap();
    let server = MockServer::start().await;
    overview_mock("Currency", 200, currency_body()).expect(2).mount(&server).await;
    let cache = NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data()))
        .unwrap()
        .with_ttl(Duration::ZERO);
    assert!(cache.lookup(LEAGUE, &item("own_stackable_currency")).await.is_some());
    assert!(cache.lookup(LEAGUE, &item("own_stackable_currency")).await.is_some());
}

#[tokio::test]
async fn concurrent_lookups_share_one_request() {
    let server = MockServer::start().await;
    overview_mock("Currency", 200, currency_body()).expect(1).mount(&server).await;
    let dir = tempfile::tempdir().unwrap();
    let cache =
        NinjaCache::new(&config(&server.uri()), dir.path().to_path_buf(), Some(static_data())).unwrap();
    let it = item("own_stackable_currency");
    let (a, b, c) = tokio::join!(cache.lookup(LEAGUE, &it), cache.lookup(LEAGUE, &it), cache.rates(LEAGUE));
    assert!(a.is_some() && b.is_some() && !c.is_empty());
}

#[tokio::test]
async fn sends_the_configured_user_agent() {
    let server = MockServer::start().await;
    let cfg = config(&server.uri());
    Mock::given(method("GET"))
        .and(wiremock::matchers::header("user-agent", cfg.user_agent().as_str()))
        .respond_with(ResponseTemplate::new(200).set_body_raw(currency_body(), "application/json"))
        .expect(1)
        .mount(&server)
        .await;
    let dir = tempfile::tempdir().unwrap();
    let cache = NinjaCache::new(&cfg, dir.path().to_path_buf(), Some(static_data())).unwrap();
    assert!(cache.lookup(LEAGUE, &item("own_stackable_currency")).await.is_some());
}
