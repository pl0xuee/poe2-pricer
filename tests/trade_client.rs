//! wiremock integration tests for the trade2 client (no live network).

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use poe2_pricer::config::Config;
use poe2_pricer::model::ErrorKind;
use poe2_pricer::trade::ratelimit::{Clock, FETCH_POLICY, ManualClock, SEARCH_POLICY};
use poe2_pricer::trade::{DataKind, TradeClient, TradeError};
use serde_json::json;
use wiremock::matchers::{body_json, header, method, path, path_regex, query_param};
use wiremock::{Mock, MockServer, ResponseTemplate};

const LEAGUE: &str = "Conquerors of Wraeclast";
const LEAGUE_PATH: &str = "Conquerors%20of%20Wraeclast";

fn fixture(name: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data").join(name)).unwrap()
}

/// X-Rate-Limit-* headers from a captured header dump.
fn rate_headers(dump_name: &str) -> Vec<(String, String)> {
    fixture(dump_name)
        .lines()
        .skip(1)
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned()))
        .filter(|(k, _)| k.to_ascii_lowercase().starts_with("x-rate-limit"))
        .collect()
}

fn json_response(status: u16, body: &str, headers: &[(String, String)]) -> ResponseTemplate {
    let mut t = ResponseTemplate::new(status).set_body_raw(body.to_owned(), "application/json");
    for (k, v) in headers {
        t = t.append_header(k.as_str(), v.as_str());
    }
    t
}

fn hdrs(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs.iter().map(|(k, v)| (k.to_string(), v.to_string())).collect()
}

fn config(server_uri: &str) -> Config {
    let mut cfg = Config::default();
    cfg.endpoints.trade_api = server_uri.to_owned();
    cfg.endpoints.trade_site = format!("{server_uri}/site");
    cfg.contact = "test@example.invalid".into();
    cfg
}

struct Setup {
    server: MockServer,
    client: TradeClient,
    clock: Arc<ManualClock>,
    cache: tempfile::TempDir,
}

async fn setup() -> Setup {
    let server = MockServer::start().await;
    let cache = tempfile::tempdir().unwrap();
    let clock = Arc::new(ManualClock::new());
    let client =
        TradeClient::with_clock(&config(&server.uri()), cache.path().join("cache"), clock.clone()).unwrap();
    Setup { server, client, clock, cache }
}

fn query() -> serde_json::Value {
    json!({"query": {"status": {"option": "online"}, "type": "Leather Vest"}, "sort": {"price": "asc"}})
}

#[tokio::test]
async fn search_and_fetch_decode_captured_responses() {
    let s = setup().await;
    let search_body = fixture("trade_search_response.json");
    let search_json: serde_json::Value = serde_json::from_str(&search_body).unwrap();
    let search_id = search_json["id"].as_str().unwrap().to_owned();
    Mock::given(method("POST"))
        .and(path(format!("/search/poe2/{LEAGUE_PATH}")))
        .and(header("content-type", "application/json"))
        .and(header("accept", "application/json"))
        .and(body_json(query()))
        .respond_with(json_response(200, &search_body, &rate_headers("trade_search_headers.txt")))
        .expect(1)
        .mount(&s.server)
        .await;

    let res = s.client.search(LEAGUE, &query()).await.unwrap();
    assert_eq!(res.id, search_id);
    assert_eq!(res.result.len(), 100);
    assert_eq!(res.total, 686);
    assert_eq!(res.complexity, Some(6));

    let ids: Vec<String> = res.result[..3].to_vec();
    Mock::given(method("GET"))
        .and(path(format!("/fetch/{}", ids.join(","))))
        .and(query_param("query", search_id.as_str()))
        .and(query_param("realm", "poe2"))
        .respond_with(json_response(
            200,
            &fixture("trade_fetch_response.json"),
            &rate_headers("trade_fetch_headers.txt"),
        ))
        .expect(1)
        .mount(&s.server)
        .await;
    let listings = s.client.fetch(&ids, &search_id).await.unwrap();
    assert_eq!(listings.len(), 3);
    assert_eq!(listings.iter().map(|l| l.id.clone()).collect::<Vec<_>>(), ids);
    let p0 = listings[0].listing.price.as_ref().unwrap();
    assert_eq!((p0.kind.as_deref(), p0.amount, p0.currency.as_str()), (Some("~price"), 1.0, "regal"));
    let p1 = listings[1].listing.price.as_ref().unwrap();
    assert_eq!((p1.kind.as_deref(), p1.amount, p1.currency.as_str()), (Some("~b/o"), 1.0, "exalted"));
    assert_eq!(listings[0].listing.account.as_ref().unwrap().name, "Seller0#0000");
    assert_eq!(listings[0].listing.indexed.as_deref(), Some("2026-12-15T02:13:18Z"));
    assert_eq!(listings[0].item["name"], "Bristleboar");

    // Request details: user agent, gzip support.
    let reqs = s.server.received_requests().await.unwrap();
    for r in &reqs {
        let ua = r.headers.get("user-agent").unwrap().to_str().unwrap();
        assert_eq!(ua, format!("poe2-pricer/{} (contact: test@example.invalid)", env!("CARGO_PKG_VERSION")));
        let ae = r.headers.get("accept-encoding").unwrap().to_str().unwrap();
        assert!(ae.contains("gzip"), "accept-encoding: {ae}");
    }

    // Both policies learned from the captured headers.
    let mut search = s.client.limiters().snapshot(SEARCH_POLICY).await.unwrap();
    assert!(search.is_learned());
    assert_eq!(
        search.windows(s.clock.now()).iter().map(|w| (w.1, w.2, w.3)).collect::<Vec<_>>(),
        vec![(5, 10, 1), (15, 60, 2), (30, 300, 2), (600, 21600, 2)]
    );
    let mut fetch = s.client.limiters().snapshot(FETCH_POLICY).await.unwrap();
    assert_eq!(
        fetch.windows(s.clock.now()).iter().map(|w| (w.1, w.2, w.3)).collect::<Vec<_>>(),
        vec![(12, 4, 1), (16, 12, 1), (50, 300, 1), (1000, 21600, 1)]
    );
}

#[tokio::test]
async fn gzip_responses_are_decoded() {
    use std::io::Write;
    let s = setup().await;
    let body = fixture("trade_search_response.json");
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(body.as_bytes()).unwrap();
    let gz = enc.finish().unwrap();
    Mock::given(method("POST"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_body_raw(gz, "application/json")
                .append_header("content-encoding", "gzip"),
        )
        .expect(1)
        .mount(&s.server)
        .await;
    assert_eq!(s.client.search(LEAGUE, &query()).await.unwrap().result.len(), 100);
}

#[tokio::test]
async fn fetch_skips_null_and_undecodable_entries() {
    let s = setup().await;
    let mut body: serde_json::Value = serde_json::from_str(&fixture("trade_fetch_response.json")).unwrap();
    let results = body["result"].as_array_mut().unwrap();
    results.insert(1, serde_json::Value::Null);
    results.push(json!({"id": "broken", "listing": {"price": {"amount": "not a number"}}}));
    Mock::given(method("GET"))
        .respond_with(json_response(200, &body.to_string(), &[]))
        .mount(&s.server)
        .await;
    let ids: Vec<String> = (0..5).map(|i| format!("id{i}")).collect();
    let listings = s.client.fetch(&ids, "q").await.unwrap();
    assert_eq!(listings.len(), 3);
}

#[tokio::test]
async fn fetch_rejects_more_than_ten_ids_without_a_request() {
    let s = setup().await;
    Mock::given(method("GET")).respond_with(ResponseTemplate::new(200)).expect(0).mount(&s.server).await;
    let ids: Vec<String> = (0..11).map(|i| format!("{i:064x}")).collect();
    match s.client.fetch(&ids, "q").await {
        Err(TradeError::Decode(msg)) => assert!(msg.contains("11"), "{msg}"),
        other => panic!("expected Decode error, got {other:?}"),
    }
    assert!(s.client.fetch(&[], "q").await.unwrap().is_empty());
}

#[tokio::test]
async fn status_429_returns_retry_after_and_blocks_further_requests() {
    let s = setup().await;
    Mock::given(method("POST"))
        .respond_with(json_response(
            429,
            r#"{"error":{"code":3,"message":"Rate limit exceeded"}}"#,
            &hdrs(&[
                ("Retry-After", "17"),
                ("X-Rate-Limit-Policy", SEARCH_POLICY),
                ("X-Rate-Limit-Rules", "Ip"),
                ("X-Rate-Limit-Ip", "5:10:60,15:60:300,30:300:1800,600:21600:3600"),
                ("X-Rate-Limit-Ip-State", "6:10:17,6:60:0,6:300:0,6:21600:0"),
            ]),
        ))
        .expect(1)
        .mount(&s.server)
        .await;
    match s.client.search(LEAGUE, &query()).await {
        Err(TradeError::RateLimited { retry_after_s }) => assert_eq!(retry_after_s, 17),
        other => panic!("expected RateLimited, got {other:?}"),
    }
    // No silent retry and no request while blocked.
    s.clock.advance(Duration::from_secs(5));
    match s.client.search(LEAGUE, &query()).await {
        Err(TradeError::RateLimited { retry_after_s }) => assert_eq!(retry_after_s, 12),
        other => panic!("expected RateLimited, got {other:?}"),
    }
}

#[tokio::test]
async fn a_client_sharing_the_limiters_honours_their_block() {
    let s = setup().await;
    Mock::given(method("POST"))
        .respond_with(json_response(
            429,
            r#"{"error":{"code":3,"message":"Rate limit exceeded"}}"#,
            &hdrs(&[("Retry-After", "30")]),
        ))
        .expect(1)
        .mount(&s.server)
        .await;
    assert!(matches!(s.client.search(LEAGUE, &query()).await, Err(TradeError::RateLimited { .. })));
    // Replaced after a User-Agent change: still blocked, without a request.
    let mut cfg = config(&s.server.uri());
    cfg.contact = "other@example.invalid".into();
    let client =
        TradeClient::with_limiters(&cfg, s.cache.path().join("cache"), s.client.limiters().clone()).unwrap();
    match client.search(LEAGUE, &query()).await {
        Err(TradeError::RateLimited { retry_after_s }) => assert_eq!(retry_after_s, 30),
        other => panic!("expected RateLimited, got {other:?}"),
    }
}

#[tokio::test]
async fn learned_rules_stop_requests_before_the_server_would() {
    let s = setup().await;
    Mock::given(method("POST"))
        .respond_with(json_response(
            200,
            r#"{"id":"x","result":[],"total":0}"#,
            &hdrs(&[
                ("X-Rate-Limit-Policy", SEARCH_POLICY),
                ("X-Rate-Limit-Rules", "Ip"),
                ("X-Rate-Limit-Ip", "3:30:60"),
                ("X-Rate-Limit-Ip-State", "1:30:0"),
            ]),
        ))
        .expect(2)
        .mount(&s.server)
        .await;
    // 3:30 with a 1-request margin → 2 per 30 s.
    s.client.search(LEAGUE, &query()).await.unwrap();
    s.clock.advance(Duration::from_secs(1));
    s.client.search(LEAGUE, &query()).await.unwrap();
    s.clock.advance(Duration::from_secs(1));
    match s.client.search(LEAGUE, &query()).await {
        Err(TradeError::RateLimited { retry_after_s }) => assert_eq!(retry_after_s, 28),
        other => panic!("expected RateLimited, got {other:?}"),
    }
    // A short wait is slept through (ManualClock advances instantly).
    s.clock.advance(Duration::from_millis(26500));
    // 1.5 s left → sleeps, then sends. The first mock allowed exactly 2 requests; swap it.
    s.server.verify().await;
    s.server.reset().await;
    Mock::given(method("POST"))
        .respond_with(json_response(200, r#"{"id":"y","result":[],"total":0}"#, &[]))
        .expect(1)
        .mount(&s.server)
        .await;
    assert_eq!(s.client.search(LEAGUE, &query()).await.unwrap().id, "y");
    assert_eq!(s.clock.slept(), vec![Duration::from_millis(1500)]);
}

#[tokio::test]
async fn concurrent_searches_cannot_both_pass_the_check() {
    let s = setup().await;
    Mock::given(method("POST"))
        .respond_with(
            json_response(
                200,
                r#"{"id":"x","result":[],"total":0}"#,
                &hdrs(&[
                    ("X-Rate-Limit-Policy", SEARCH_POLICY),
                    ("X-Rate-Limit-Rules", "Ip"),
                    ("X-Rate-Limit-Ip", "2:30:60"),
                    ("X-Rate-Limit-Ip-State", "1:30:0"),
                ]),
            )
            .set_delay(Duration::from_millis(100)),
        )
        .mount(&s.server)
        .await;
    // Learn the 2:30 rule (→ 1 request per 30 s locally) at t=0.
    s.client.search(LEAGUE, &query()).await.unwrap();
    s.clock.advance(Duration::from_secs(30));
    let q = query();
    let (a, b) = tokio::join!(s.client.search(LEAGUE, &q), s.client.search(LEAGUE, &q));
    let ok = [a.is_ok(), b.is_ok()].iter().filter(|x| **x).count();
    assert_eq!(ok, 1, "exactly one of two concurrent searches may be sent: {a:?} / {b:?}");
    assert!(matches!(a.err().or(b.err()), Some(TradeError::RateLimited { retry_after_s: 30 })));
    assert_eq!(s.server.received_requests().await.unwrap().len(), 2);
}

#[tokio::test]
async fn api_error_body_and_plain_http_errors() {
    let s = setup().await;
    Mock::given(method("POST"))
        .respond_with(json_response(400, r#"{"error":{"code":2,"message":"Unknown item base type"}}"#, &[]))
        .mount(&s.server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("/fetch/a$"))
        .respond_with(ResponseTemplate::new(503).set_body_string("<html>Service Unavailable</html>"))
        .mount(&s.server)
        .await;
    Mock::given(method("GET"))
        .and(path_regex("/fetch/b$"))
        .respond_with(ResponseTemplate::new(502).set_body_string("Bad Gateway"))
        .mount(&s.server)
        .await;
    match s.client.search(LEAGUE, &query()).await {
        Err(TradeError::Api { code, message }) => {
            assert_eq!(code, 2);
            assert_eq!(message, "Unknown item base type");
        }
        other => panic!("expected Api error, got {other:?}"),
    }
    // A web page (maintenance, proxy error) is never shown as text.
    match s.client.fetch(&["a".into()], "q").await {
        Err(e @ TradeError::Html { status: 503 }) => {
            assert_eq!(e.kind(), ErrorKind::Maintenance);
            assert!(!e.to_string().contains('<'), "{e}");
        }
        other => panic!("expected Html error, got {other:?}"),
    }
    match s.client.fetch(&["b".into()], "q").await {
        Err(e @ TradeError::Http { status: 502, .. }) => {
            assert_eq!(e.kind(), ErrorKind::Maintenance);
            assert_eq!(e.to_string(), "HTTP 502");
        }
        other => panic!("expected Http error, got {other:?}"),
    }
}

#[tokio::test]
async fn undecodable_success_body_is_a_decode_error() {
    let s = setup().await;
    Mock::given(method("POST"))
        .respond_with(json_response(200, r#"{"unexpected":true}"#, &[]))
        .mount(&s.server)
        .await;
    assert!(matches!(s.client.search(LEAGUE, &query()).await, Err(TradeError::Decode(_))));
}

#[tokio::test]
async fn exchange_posts_to_encoded_league_and_learns_policy() {
    let s = setup().await;
    let body = json!({"query": {"status": {"option": "online"}, "have": ["exalted"], "want": ["divine"]}, "engine": "new"});
    Mock::given(method("POST"))
        .and(path(format!("/exchange/poe2/{LEAGUE_PATH}")))
        .and(body_json(body.clone()))
        .respond_with(json_response(
            200,
            r#"{"id":"ex","result":{},"total":0}"#,
            &hdrs(&[
                ("X-Rate-Limit-Policy", "trade-exchange-request-limit"),
                ("X-Rate-Limit-Rules", "Ip"),
                ("X-Rate-Limit-Ip", "7:15:60,15:90:120,45:300:1800"),
                ("X-Rate-Limit-Ip-State", "1:15:0,1:90:0,1:300:0"),
            ]),
        ))
        .expect(1)
        .mount(&s.server)
        .await;
    let v = s.client.exchange(LEAGUE, &body).await.unwrap();
    assert_eq!(v["id"], "ex");
    assert_eq!(
        s.client.limiters().policy_for(poe2_pricer::trade::ratelimit::RequestKind::Exchange).as_deref(),
        Some("trade-exchange-request-limit")
    );
}

#[tokio::test]
async fn league_names_are_percent_encoded_in_paths() {
    let s = setup().await;
    Mock::given(method("POST"))
        .respond_with(json_response(200, r#"{"id":"x","result":[],"total":0}"#, &[]))
        .mount(&s.server)
        .await;
    s.client.search("HC Conquerors of Wraeclast", &query()).await.unwrap();
    s.client.search("Weird/League?#&%", &query()).await.unwrap();
    let reqs = s.server.received_requests().await.unwrap();
    assert_eq!(reqs[0].url.path(), "/search/poe2/HC%20Conquerors%20of%20Wraeclast");
    assert_eq!(reqs[0].url.query(), None);
    assert_eq!(reqs[1].url.path(), "/search/poe2/Weird%2FLeague%3F%23%26%25");
    assert_eq!(
        s.client.site_url(LEAGUE, "abc"),
        format!("{}/site/search/poe2/{LEAGUE_PATH}/abc", s.server.uri())
    );
}

// ------------------------------------------------------------------------------------------
// data/* cache
// ------------------------------------------------------------------------------------------

fn set_age(path: &Path, age: Duration) {
    let f = std::fs::File::options().write(true).open(path).unwrap();
    f.set_modified(SystemTime::now() - age).unwrap();
}

#[tokio::test]
async fn data_is_downloaded_once_and_then_served_from_cache() {
    let s = setup().await;
    let stats = fixture("trade_data_stats.json");
    Mock::given(method("GET"))
        .and(path("/data/stats"))
        .respond_with(json_response(200, &stats, &[]))
        .expect(1)
        .mount(&s.server)
        .await;
    assert_eq!(s.client.data(DataKind::Stats).await.unwrap(), stats);
    let cache_file = s.client.data_cache_path(DataKind::Stats);
    assert_eq!(cache_file, s.cache.path().join("cache/trade_data_stats.json"));
    assert_eq!(std::fs::read_to_string(&cache_file).unwrap(), stats);
    // Second call: fresh cache, no request (expect(1) verified on drop).
    set_age(&cache_file, Duration::from_secs(23 * 3600));
    assert_eq!(s.client.data(DataKind::Stats).await.unwrap(), stats);
    // No temp files left behind.
    let names: Vec<_> = std::fs::read_dir(s.cache.path().join("cache"))
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    assert_eq!(names, vec!["trade_data_stats.json".to_string()]);
}

#[tokio::test]
async fn stale_data_is_refreshed() {
    let s = setup().await;
    let path_ = s.client.data_cache_path(DataKind::Items);
    std::fs::create_dir_all(path_.parent().unwrap()).unwrap();
    std::fs::write(&path_, r#"{"result":["old"]}"#).unwrap();
    set_age(&path_, Duration::from_secs(25 * 3600));
    let items = fixture("trade_data_items.json");
    Mock::given(method("GET"))
        .and(path("/data/items"))
        .respond_with(json_response(200, &items, &[]))
        .expect(1)
        .mount(&s.server)
        .await;
    assert_eq!(s.client.data(DataKind::Items).await.unwrap(), items);
    assert_eq!(std::fs::read_to_string(&path_).unwrap(), items);
}

#[tokio::test]
async fn stale_data_is_used_when_the_server_fails() {
    let s = setup().await;
    let path_ = s.client.data_cache_path(DataKind::Static);
    std::fs::create_dir_all(path_.parent().unwrap()).unwrap();
    std::fs::write(&path_, r#"{"result":["old"]}"#).unwrap();
    set_age(&path_, Duration::from_secs(48 * 3600));
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(500).set_body_string("oops"))
        .expect(1)
        .mount(&s.server)
        .await;
    assert_eq!(s.client.data(DataKind::Static).await.unwrap(), r#"{"result":["old"]}"#);
    // A 200 that is not JSON (e.g. a Cloudflare page) must not replace the cache either.
    s.server.verify().await;
    s.server.reset().await;
    Mock::given(method("GET"))
        .respond_with(ResponseTemplate::new(200).set_body_string("<html>challenge</html>"))
        .expect(1)
        .mount(&s.server)
        .await;
    assert_eq!(s.client.data(DataKind::Static).await.unwrap(), r#"{"result":["old"]}"#);
    assert_eq!(std::fs::read_to_string(&path_).unwrap(), r#"{"result":["old"]}"#);
}

#[tokio::test]
async fn offline_uses_stale_cache_or_reports_network_error() {
    // Point at a closed port: bind, take the address, drop the listener.
    let addr = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap()
    };
    let cache = tempfile::tempdir().unwrap();
    let client = TradeClient::new(&config(&format!("http://{addr}")), cache.path().to_path_buf()).unwrap();
    match client.data(DataKind::Filters).await {
        Err(TradeError::Network(msg)) => assert!(!msg.is_empty()),
        other => panic!("expected Network error, got {other:?}"),
    }
    let path_ = client.data_cache_path(DataKind::Filters);
    std::fs::write(&path_, r#"{"result":["stale"]}"#).unwrap();
    set_age(&path_, Duration::from_secs(30 * 24 * 3600));
    assert_eq!(client.data(DataKind::Filters).await.unwrap(), r#"{"result":["stale"]}"#);
    // Corrupt cache files count as missing.
    std::fs::write(&path_, "{\"result\":[").unwrap();
    assert!(matches!(client.data(DataKind::Filters).await, Err(TradeError::Network(_))));
}

#[tokio::test]
async fn leagues_decode_from_data_endpoint() {
    let s = setup().await;
    Mock::given(method("GET"))
        .and(path("/data/leagues"))
        .respond_with(json_response(200, &fixture("trade_leagues.json"), &[]))
        .expect(1)
        .mount(&s.server)
        .await;
    let leagues = s.client.leagues().await.unwrap();
    let ids: Vec<_> = leagues.iter().map(|l| l.id.as_str()).collect();
    assert_eq!(ids, vec![LEAGUE, "HC Conquerors of Wraeclast", "Standard", "Hardcore"]);
    assert_eq!(leagues[0].realm.as_deref(), Some("poe2"));
    // Cached now: second call makes no request.
    assert_eq!(s.client.leagues().await.unwrap().len(), 4);
}
