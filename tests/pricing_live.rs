//! Live check that real query bodies are accepted by trade2. Ignored by default: it makes TWO
//! searches (one rare, one unique) and at most one fetch per search, plus data/leagues.
//! Run manually and sparingly (shared rate limits):
//!   cargo test --test pricing_live -- --ignored --nocapture

use std::path::PathBuf;
use std::time::Duration;

use poe2_pricer::config::Config;
use poe2_pricer::parser::{ParseContext, parse_item};
use poe2_pricer::pricing::pick_league;
use poe2_pricer::pricing::query::{plan, to_search_json};
use poe2_pricer::trade::TradeClient;

fn read(rel: &str) -> String {
    std::fs::read_to_string(PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(rel)).unwrap()
}

#[tokio::test]
#[ignore = "hits the live trade2 API (shared rate limits); run manually"]
async fn live_rare_and_unique_queries_are_accepted() {
    let ctx = ParseContext::from_trade_json(
        &read("tests/data/trade_data_stats.json"),
        &read("tests/data/trade_data_items.json"),
    )
    .unwrap();
    let cfg = Config::default();
    let cache = tempfile::tempdir().unwrap();
    let client = TradeClient::new(&cfg, cache.path().to_path_buf()).unwrap();
    let leagues = client.leagues().await.expect("leagues");
    let league = pick_league(&leagues, &cfg.endpoints.realm).expect("a current league");
    println!("league: {league}");

    for fixture in ["armour_high_value_rare_item", "unique_item"] {
        let mut item = parse_item(&read(&format!("tests/fixtures/{fixture}.txt"))).unwrap();
        ctx.enrich(&mut item);
        let p = plan(&item, &ctx, &cfg, &league);
        let body = to_search_json(&p);
        println!("{fixture}: {body}");
        let search =
            client.search(&league, &body).await.unwrap_or_else(|e| panic!("{fixture}: search rejected: {e}"));
        println!("  id {} total {} results {}", search.id, search.total, search.result.len());
        if !search.result.is_empty() {
            let ids: Vec<String> = search.result.iter().take(10).cloned().collect();
            let listings = client.fetch(&ids, &search.id).await.expect("fetch");
            println!("  fetched {} of {}", listings.len(), ids.len());
            for l in &listings {
                println!("    {:?} {:?}", l.listing.price, l.item.get("name"));
            }
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
    }
}
