//! One-off checks of how the trade2 API compares and counts, made against the live site.
//! Ignored by default: together they make 4 searches and 2 fetches through the app's own
//! rate limiter. Run manually, once, and write what you learn into the comments below:
//!   cargo test --test trade_live_checks -- --ignored --nocapture --test-threads=1
//! Set LIVE_CHECK_OUT=<file> to also save the raw instant-buyout fetch.
//!
//! Last run 2026-12-20 ("Conquerors of Wraeclast"); results are in each test's comment.

use poe2_pricer::config::Config;
use poe2_pricer::trade::TradeClient;
use poe2_pricer::trade::ratelimit::RequestKind;
use serde_json::{Value, json};

const LEAGUE: &str = "Conquerors of Wraeclast";

fn client(cfg: &Config) -> (TradeClient, tempfile::TempDir) {
    let cache = tempfile::tempdir().unwrap();
    (TradeClient::new(cfg, cache.path().to_path_buf()).unwrap(), cache)
}

/// Fetch `ids` and return the raw JSON body: the typed `TradeClient::fetch` drops listing
/// fields this check wants to see. Still goes through the client's fetch limiter.
async fn raw_fetch(cfg: &Config, client: &TradeClient, ids: &[String], query_id: &str) -> Value {
    let url = format!(
        "{}/fetch/{}?query={}&realm={}",
        cfg.endpoints.trade_api.trim_end_matches('/'),
        ids.join(","),
        query_id,
        cfg.endpoints.realm
    );
    let http = reqwest::Client::builder().user_agent(cfg.user_agent()).build().unwrap();
    let permit = client.limiters().acquire(RequestKind::Fetch).await.unwrap();
    let resp = http.get(&url).header("Accept", "application/json").send().await.unwrap();
    let status = resp.status().as_u16();
    client.limiters().complete(permit, resp.headers(), status).await;
    assert_eq!(status, 200, "fetch failed");
    resp.json().await.unwrap()
}

/// Bows with 0% quality and at least 100 physical DPS, searched with and without collapse.
///
/// Questions: is `equipment_filters.pdps` compared at 20% quality (like ar/ev/es, whose filter
/// tip says "Includes ... maximum quality")? Does `total` count listings or sellers with
/// collapse on? Which seller/instant-buyout fields does a fetch carry?
///
/// Findings:
/// - pdps is compared at 20% quality. Every listing had 0% quality and `extended.pdps` was
///   the 20% value with each damage end rounded (76-127 at 1.15 APS: shown 116.7, pdps
///   139.73 = (91 + 152) / 2 × 1.15), and listings whose shown pdps is below 100 (69 avg ×
///   1.22 = 84) matched `pdps >= 100`. `edps` is not scaled; `dps` = pdps + edps.
/// - Both totals were 10000 (the cap), so this search cannot tell how collapse counts.
/// - With `available`, all 10 listings were instant buyout: `method: "psapi"`, a gold `fee`,
///   `account.online: null`, `price.type: "~b/o"`. Some accounts lack `lastCharacterName`
///   and `whisper`. A trimmed copy is tests/data/trade_fetch_instant_buyout.json.
#[tokio::test]
#[ignore = "hits the live trade2 API (shared rate limits); run manually, once"]
async fn pdps_quality_collapse_and_listing_fields() {
    let cfg = Config::default();
    let (client, _cache) = client(&cfg);
    let query = |collapse: bool| {
        let mut filters = json!({
            "type_filters": {"filters": {
                "category": {"option": "weapon.bow"},
                "rarity": {"option": "nonunique"},
                "quality": {"max": 0}
            }},
            "equipment_filters": {"filters": {"pdps": {"min": 100}}}
        });
        if collapse {
            filters["trade_filters"] = json!({"filters": {"collapse": {"option": "true"}}});
        }
        json!({
            "query": {"status": {"option": "available"}, "stats": [{"type": "and", "filters": []}], "filters": filters},
            "sort": {"price": "asc"}
        })
    };

    let plain = client.search(LEAGUE, &query(false)).await.expect("search");
    let collapsed = client.search(LEAGUE, &query(true)).await.expect("collapsed search");
    println!("total without collapse: {} ({} ids)", plain.total, plain.result.len());
    println!("total with collapse: {} ({} ids)", collapsed.total, collapsed.result.len());

    let ids: Vec<String> = plain.result.iter().take(10).cloned().collect();
    let body = raw_fetch(&cfg, &client, &ids, &plain.id).await;
    for r in body["result"].as_array().into_iter().flatten() {
        let item = &r["item"];
        println!("--- {} {}", item["name"], item["typeLine"]);
        println!("properties: {}", item["properties"]);
        println!("extended: {}", item["extended"]);
        println!("listing: {}", r["listing"]);
    }
    // The raw fetch carries seller names, so it is only written on request.
    if let Ok(path) = std::env::var("LIVE_CHECK_OUT") {
        std::fs::write(&path, serde_json::to_string_pretty(&body).unwrap()).unwrap();
        println!("raw fetch written to {path}");
    }
}

/// Rare waystones with `map_rare_monsters` set, with and without collapse.
///
/// Questions: its filter text is "Monster Rarity", so which waystone property ("Rare
/// Monsters" or "Monster Rarity") does it compare? Does `total` count listings or sellers with
/// collapse on (the bow search above hits the 10000 cap, so it cannot tell)?
///
/// Findings:
/// - `map_rare_monsters` compares the "Monster Rarity" property: every listing showed
///   "[MonsterRarity|Monster Rarity]: +42%" or more and none a "Rare Monsters" line.
/// - The total was 2044 both with and without collapse: `total` counts listings, not
///   sellers. (One seller had two of the first 10 listings without collapse; the collapsed
///   ids were not fetched.)
#[tokio::test]
#[ignore = "hits the live trade2 API (shared rate limits); run manually, once"]
async fn waystone_rare_monsters_and_collapse_total() {
    let cfg = Config::default();
    let (client, _cache) = client(&cfg);
    let query = |collapse: bool| {
        let mut filters = json!({
            "type_filters": {"filters": {
                "category": {"option": "map.waystone"},
                "rarity": {"option": "rare"}
            }},
            "map_filters": {"filters": {"map_rare_monsters": {"min": 40}}}
        });
        if collapse {
            filters["trade_filters"] = json!({"filters": {"collapse": {"option": "true"}}});
        }
        json!({
            "query": {"status": {"option": "online"}, "stats": [{"type": "and", "filters": []}], "filters": filters},
            "sort": {"price": "asc"}
        })
    };
    let plain = client.search(LEAGUE, &query(false)).await.expect("search");
    let collapsed = client.search(LEAGUE, &query(true)).await.expect("collapsed search");
    println!("total without collapse: {} ({} ids)", plain.total, plain.result.len());
    println!("total with collapse: {} ({} ids)", collapsed.total, collapsed.result.len());
    let ids: Vec<String> = plain.result.iter().take(10).cloned().collect();
    let body = raw_fetch(&cfg, &client, &ids, &plain.id).await;
    for r in body["result"].as_array().into_iter().flatten() {
        println!(
            "--- {} {}: {}",
            r["listing"]["account"]["name"], r["item"]["typeLine"], r["item"]["properties"]
        );
    }
}
