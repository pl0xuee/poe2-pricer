//! Live smoke test against the real trade2 API. Ignored by default: it makes ONE search and at
//! most ONE fetch (plus a data/leagues call). Run manually and sparingly:
//!   cargo test --test trade_live -- --ignored --nocapture

use poe2_pricer::config::Config;
use poe2_pricer::trade::ratelimit::{Clock, FETCH_POLICY, SEARCH_POLICY, SystemClock};
use poe2_pricer::trade::TradeClient;

#[tokio::test]
#[ignore = "hits the live trade2 API (shared rate limits); run manually"]
async fn live_search_and_fetch() {
    let cache = tempfile::tempdir().unwrap();
    let client = TradeClient::new(&Config::default(), cache.path().to_path_buf()).unwrap();

    let leagues = client.leagues().await.expect("leagues");
    let league = leagues
        .iter()
        .map(|l| l.id.as_str())
        .find(|id| !id.contains("Standard") && !id.contains("Hardcore") && !id.starts_with("HC "))
        .unwrap_or("Standard")
        .to_owned();
    println!("league: {league} (of {} leagues)", leagues.len());

    let query = serde_json::json!({
        "query": {"status": {"option": "online"}, "type": "Leather Vest"},
        "sort": {"price": "asc"}
    });
    let search = client.search(&league, &query).await.expect("search");
    println!("search id {} total {} results {}", search.id, search.total, search.result.len());
    println!("site url: {}", client.site_url(&league, &search.id));

    let fetched = !search.result.is_empty();
    if fetched {
        let ids: Vec<String> = search.result.iter().take(10).cloned().collect();
        let listings = client.fetch(&ids, &search.id).await.expect("fetch");
        println!("fetched {} of {} ids", listings.len(), ids.len());
        for l in &listings {
            println!("  {} {:?}", &l.id[..8.min(l.id.len())], l.listing.price);
        }
        assert!(!listings.is_empty());
    }

    let now = SystemClock.now();
    for (policy, used) in [(SEARCH_POLICY, true), (FETCH_POLICY, fetched)] {
        let mut snap = client.limiters().snapshot(policy).await.unwrap();
        println!("{policy}: learned={} windows={:?}", snap.is_learned(), snap.windows(now));
        if used {
            assert!(snap.is_learned(), "{policy} rules should be learned from live headers");
        }
    }
}
