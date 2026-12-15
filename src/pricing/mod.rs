//! Pricing (owner: pricing agent).
//!
//! `Engine` is the single entry point used by the CLI, daemon and UI:
//! parse → plan → price. It owns the trade client, parse context and poe.ninja cache.
//!
//! # Price flow
//!
//! - Currency-like items (rarity currency/gem/normal/other that poe.ninja lists, found through
//!   the trade static data) are priced from poe.ninja: estimate = one unit, in the display
//!   currency; no listings. The trade link runs `plan` on the trade site.
//! - Everything else: trade2 search with `plan`; when it finds nothing, one automatic widening
//!   step ([`query::widen`]) and a second search; then one fetch of the first 10 ids.
//! - Listing prices are converted with poe.ninja `Currency` rates into
//!   `cfg.display_currency` (exalted/divine/chaos; anything else → exalted). With
//!   `display_currency = "exalted"` and `divine_threshold_exalted > 0`, everything switches to
//!   divine when the estimate reaches the threshold.
//! - Estimate ([`estimate`]): the cheapest ≤ 10 converted prices; while at least 3 remain, the
//!   cheapest is dropped if it is below half the median of the others (at most 2 dropped, they
//!   are typical price-fixing bait); estimate = median of the rest, low/high = their min/max.
//!   The dropped listings stay in `listings` and a note says so.
//! - Identical searches (same league and body) within 60 s are served from memory.
//! - Errors: rate limits and network failures are `Err`. Trade API/HTTP/decode errors on the
//!   first search give `Ok` with no estimate, the error in `notes` and a trade-site link that
//!   runs the same query, so the user can still look manually. Errors after a successful search
//!   (widening, fetch) become notes.

pub mod ninja;
pub mod query;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use anyhow::Context as _;

use crate::config::Config;
use crate::model::{Item, Listing, Price, PriceResult, PriceSource, QueryPlan};
use crate::parser::{ParseContext, ParseError};
use crate::trade::client::MAX_FETCH_IDS;
use crate::trade::{DataKind, FetchResult, League, SearchResponse, TradeClient, TradeError};

use ninja::{NinjaCache, NinjaPrice, StaticData};

#[derive(Debug, thiserror::Error)]
pub enum PriceError {
    #[error(transparent)]
    Trade(#[from] TradeError),
    #[error("cannot price this item: {0}")]
    Unsupported(String),
    #[error("{0}")]
    Other(String),
}

/// Identical searches within this time are answered from memory.
pub const SEARCH_CACHE_TTL: Duration = Duration::from_secs(60);
/// League used when "auto" cannot be resolved.
pub const FALLBACK_LEAGUE: &str = "Standard";
/// Cheapest listings considered for the estimate.
pub const ESTIMATE_LISTINGS: usize = 10;
/// Listings below this fraction of the median of the others are treated as outliers.
pub const OUTLIER_FRACTION: f64 = 0.5;
/// At most this many outliers are dropped.
pub const MAX_OUTLIERS: usize = 2;
/// Fewer priced listings than this get a low-confidence note.
pub const FEW_LISTINGS: usize = 5;

struct CachedSearch {
    at: Instant,
    search: SearchResponse,
    fetched: Vec<FetchResult>,
}

/// Search response plus the fetch outcome (`Err` = message why listings are missing).
struct SearchOutcome {
    search: SearchResponse,
    fetched: Result<Vec<FetchResult>, String>,
}

pub struct Engine {
    cfg: Config,
    league: String,
    /// Notes added to every result (e.g. league fallback).
    startup_notes: Vec<String>,
    client: TradeClient,
    ctx: ParseContext,
    ninja: NinjaCache,
    searches: Mutex<HashMap<String, CachedSearch>>,
}

impl Engine {
    /// Build an engine: creates the trade client, loads (cached) stats/items data into a
    /// `ParseContext`, resolves the league ("auto" → current trade league). poe.ninja data is
    /// loaded lazily on first use. Network failures fall back to cached data where possible.
    pub async fn new(cfg: Config) -> anyhow::Result<Self> {
        Self::new_with_cache_dir(cfg, Config::cache_dir()).await
    }

    /// Like [`Engine::new`] with an explicit cache directory (tests, portable setups).
    pub async fn new_with_cache_dir(cfg: Config, cache_dir: PathBuf) -> anyhow::Result<Self> {
        if let Err(e) = std::fs::create_dir_all(&cache_dir) {
            tracing::warn!("cannot create cache dir {}: {e}", cache_dir.display());
        }
        let client = TradeClient::new(&cfg, cache_dir.clone()).context("creating trade client")?;
        let stats = client.data(DataKind::Stats).await.context("loading trade stats (data/stats)")?;
        let items = client.data(DataKind::Items).await.context("loading trade items (data/items)")?;
        let ctx = ParseContext::from_trade_json(&stats, &items).context("reading trade data tables")?;
        let static_data = match client.data(DataKind::Static).await {
            Ok(body) => match StaticData::from_trade_json(&body) {
                Ok(sd) => Some(sd),
                Err(e) => {
                    tracing::warn!("cannot read trade data/static: {e}");
                    None
                }
            },
            Err(e) => {
                tracing::warn!("cannot load trade data/static: {e}");
                None
            }
        };

        let mut startup_notes = Vec::new();
        let league = if cfg.league.trim().is_empty() || cfg.league.trim().eq_ignore_ascii_case("auto") {
            match client.leagues().await {
                Ok(list) => match pick_league(&list, &cfg.endpoints.realm) {
                    Some(l) => l,
                    None => {
                        startup_notes.push(format!(
                            "no current trade league found; using {FALLBACK_LEAGUE} (set league in the config)"
                        ));
                        FALLBACK_LEAGUE.to_string()
                    }
                },
                Err(e) => {
                    tracing::warn!("cannot load trade leagues: {e}");
                    startup_notes.push(format!(
                        "could not load the league list ({e}); using {FALLBACK_LEAGUE} (set league in the config)"
                    ));
                    FALLBACK_LEAGUE.to_string()
                }
            }
        } else {
            cfg.league.trim().to_string()
        };

        let ninja = NinjaCache::new(&cfg, cache_dir, static_data).context("creating poe.ninja client")?;
        Ok(Self { cfg, league, startup_notes, client, ctx, ninja, searches: Mutex::new(HashMap::new()) })
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// League id in use.
    pub fn league(&self) -> &str {
        &self.league
    }

    /// The trade client (site links, diagnostics).
    pub fn trade_client(&self) -> &TradeClient {
        &self.client
    }

    /// The poe.ninja cache.
    pub fn ninja(&self) -> &NinjaCache {
        &self.ninja
    }

    /// Parse and enrich (stat ids, magic base type).
    pub fn parse(&self, text: &str) -> Result<Item, ParseError> {
        let mut item = crate::parser::parse_item(text)?;
        self.ctx.enrich(&mut item);
        Ok(item)
    }

    /// Default trade query plan for an item (rules in PLAN.md "Pricing": pseudo totals,
    /// valuable mods only, count group N−1, roll × tolerance).
    pub fn plan(&self, item: &Item) -> QueryPlan {
        query::plan(item, &self.ctx, &self.cfg, &self.league)
    }

    /// Price an item. Currency-like items (stackables in poe.ninja) ignore `plan` and use
    /// poe.ninja; everything else searches trade2 with `plan`, auto-widening once on 0 results.
    pub async fn price(&self, item: &Item, plan: &QueryPlan) -> Result<PriceResult, PriceError> {
        let mut notes = self.startup_notes.clone();
        if let Some(np) = self.ninja.lookup(&plan.league, item).await {
            return Ok(self.ninja_result(item, plan, &np, notes));
        }
        if !self.ninja.candidate_types(item).is_empty() {
            notes.push("no poe.ninja price; using trade listings".into());
        }
        if plan.base_type.is_none() && plan.name.is_none() && plan.category.is_none() {
            return Err(PriceError::Unsupported("no base type, name or category to search for".into()));
        }
        self.trade_price(plan, notes).await
    }

    fn ninja_result(&self, item: &Item, plan: &QueryPlan, np: &NinjaPrice, mut notes: Vec<String>) -> PriceResult {
        let base = display_currency(&self.cfg);
        let primary = np.rates.primary().unwrap_or("divine").to_string();
        let (mut amount, mut currency) = match np.value_in(base) {
            Some(v) => (v, base.to_string()),
            None => (np.value_in_primary, primary),
        };
        if currency == "exalted"
            && self.cfg.divine_threshold_exalted > 0.0
            && amount >= self.cfg.divine_threshold_exalted
            && let Some(v) = np.value_in("divine")
        {
            amount = v;
            currency = "divine".into();
        }
        if let Some((n, _)) = item.stack_size
            && n > 1
        {
            notes.push(format!("stack of {n}: ≈ {} {currency}", fmt_amount(amount * f64::from(n))));
        }
        if np.low_volume() {
            notes.push("low trade volume on poe.ninja: price may be unreliable".into());
        }
        notes.push(format!("poe.ninja exchange ({})", np.ninja_type));
        PriceResult {
            source: PriceSource::Ninja,
            estimate: Some(Price { amount, currency }),
            low: None,
            high: None,
            total_listed: None,
            listings: Vec::new(),
            trade_url: Some(self.client.site_url_for_query(&plan.league, &query::to_search_json(plan))),
            notes,
            plan: None,
        }
    }

    async fn trade_price(&self, plan: &QueryPlan, mut notes: Vec<String>) -> Result<PriceResult, PriceError> {
        let mut used = plan.clone();
        let body = query::to_search_json(&used);
        let mut outcome = match self.search(&used.league, &body).await {
            Ok(o) => o,
            Err(e @ (TradeError::RateLimited { .. } | TradeError::Network(_))) => return Err(e.into()),
            Err(e) => {
                notes.push(format!("trade search failed: {e}"));
                return Ok(PriceResult {
                    source: PriceSource::Trade,
                    estimate: None,
                    low: None,
                    high: None,
                    total_listed: None,
                    listings: Vec::new(),
                    trade_url: Some(self.client.site_url_for_query(&used.league, &body)),
                    notes,
                    plan: Some(used),
                });
            }
        };

        if outcome.search.total == 0
            && outcome.search.result.is_empty()
            && let Some((wider, desc)) = query::widen(&used)
        {
            let wider_body = query::to_search_json(&wider);
            match self.search(&wider.league, &wider_body).await {
                Ok(o) => {
                    notes.push(format!("widened search (no results with all filters): {desc}"));
                    used = wider;
                    outcome = o;
                }
                Err(e) => notes.push(format!("no results; widening failed: {e}")),
            }
        }

        let SearchOutcome { search, fetched } = outcome;
        let fetched = match fetched {
            Ok(f) => f,
            Err(msg) => {
                notes.push(format!("listings not loaded: {msg}"));
                Vec::new()
            }
        };
        let rates = if fetched.is_empty() { ninja::RateTable::empty() } else { self.ninja.rates(&used.league).await };
        let priced = build_listings(&fetched, &rates, &self.cfg, &mut notes);

        Ok(PriceResult {
            source: PriceSource::Trade,
            estimate: priced.estimate,
            low: priced.low,
            high: priced.high,
            total_listed: Some(search.total),
            listings: priced.listings,
            trade_url: Some(self.client.site_url(&used.league, &search.id)),
            notes,
            plan: Some(used),
        })
    }

    /// Search + fetch of the first 10 ids, served from memory for identical requests within
    /// [`SEARCH_CACHE_TTL`]. Only complete results (fetch succeeded) are cached.
    async fn search(&self, league: &str, body: &serde_json::Value) -> Result<SearchOutcome, TradeError> {
        let key = format!("{league}\n{body}");
        {
            let mut cache = self.searches.lock().unwrap_or_else(|e| e.into_inner());
            cache.retain(|_, c| c.at.elapsed() < SEARCH_CACHE_TTL);
            if let Some(c) = cache.get(&key) {
                return Ok(SearchOutcome { search: c.search.clone(), fetched: Ok(c.fetched.clone()) });
            }
        }
        let search = self.client.search(league, body).await?;
        let ids: Vec<String> = search.result.iter().take(MAX_FETCH_IDS).cloned().collect();
        let fetched = if ids.is_empty() {
            Ok(Vec::new())
        } else {
            self.client.fetch(&ids, &search.id).await.map_err(|e| e.to_string())
        };
        if let Ok(f) = &fetched {
            let mut cache = self.searches.lock().unwrap_or_else(|e| e.into_inner());
            cache.insert(key, CachedSearch { at: Instant::now(), search: search.clone(), fetched: f.clone() });
        }
        Ok(SearchOutcome { search, fetched })
    }
}

/// "exalted", "divine" or "chaos" from the config; anything else → "exalted".
pub fn display_currency(cfg: &Config) -> &'static str {
    match cfg.display_currency.trim().to_ascii_lowercase().as_str() {
        "divine" => "divine",
        "chaos" => "chaos",
        _ => "exalted",
    }
}

/// First trade league for `realm` that is not permanent (Standard/Hardcore), hardcore
/// ("HC …"/"Hardcore …") or solo self-found ("SSF").
pub fn pick_league(leagues: &[League], realm: &str) -> Option<String> {
    leagues
        .iter()
        .filter(|l| l.realm.as_deref().is_none_or(|r| r == realm))
        .map(|l| l.id.trim())
        .find(|id| {
            !id.is_empty()
                && !id.eq_ignore_ascii_case("Standard")
                && !id.eq_ignore_ascii_case("Hardcore")
                && !id.starts_with("HC ")
                && !id.starts_with("Hardcore ")
                && !id.split_whitespace().any(|w| w.eq_ignore_ascii_case("SSF"))
                && !id.contains("Solo Self-Found")
        })
        .map(str::to_string)
}

/// Result of the robust estimate over a set of prices.
#[derive(Debug, Clone, PartialEq)]
pub struct Estimate {
    pub median: f64,
    pub low: f64,
    pub high: f64,
    /// Number of cheap outliers ignored.
    pub dropped: usize,
    /// Number of prices the estimate is based on.
    pub used: usize,
}

/// Median of the cheapest ≤ 10 prices after dropping up to 2 cheap outliers (a price below
/// half the median of the remaining ones, checked while ≥ 3 prices remain). Non-finite and
/// non-positive prices are ignored. None for an empty input.
pub fn estimate(prices: &[f64]) -> Option<Estimate> {
    let mut v: Vec<f64> = prices.iter().copied().filter(|p| p.is_finite() && *p > 0.0).collect();
    v.sort_by(f64::total_cmp);
    v.truncate(ESTIMATE_LISTINGS);
    let mut dropped = 0;
    while dropped < MAX_OUTLIERS && v.len() >= 3 {
        let rest = median(&v[1..]);
        if v[0] < OUTLIER_FRACTION * rest {
            v.remove(0);
            dropped += 1;
        } else {
            break;
        }
    }
    let low = *v.first()?;
    let high = *v.last()?;
    Some(Estimate { median: median(&v), low, high, dropped, used: v.len() })
}

/// Median of a sorted, non-empty slice (mean of the middle two for even lengths).
fn median(sorted: &[f64]) -> f64 {
    let n = sorted.len();
    if n == 0 {
        return f64::NAN;
    }
    if n % 2 == 1 { sorted[n / 2] } else { (sorted[n / 2 - 1] + sorted[n / 2]) / 2.0 }
}

/// Listings and price summary for a fetch result.
#[derive(Debug, Clone, PartialEq)]
pub struct PricedListings {
    pub listings: Vec<Listing>,
    pub estimate: Option<Price>,
    pub low: Option<Price>,
    pub high: Option<Price>,
}

/// Convert fetched listings into the display currency and compute the estimate. Unpriced
/// listings are skipped. Adds user-facing notes (outliers, unknown currencies, few listings).
pub fn build_listings(
    fetched: &[FetchResult],
    rates: &ninja::RateTable,
    cfg: &Config,
    notes: &mut Vec<String>,
) -> PricedListings {
    let raw: Vec<(Price, Option<String>, String)> = fetched
        .iter()
        .filter_map(|r| {
            let p = r.listing.price.as_ref()?;
            let currency = p.currency.trim();
            (p.amount.is_finite() && p.amount > 0.0 && !currency.is_empty()).then(|| {
                (
                    Price { amount: p.amount, currency: currency.to_string() },
                    r.listing.indexed.clone(),
                    r.listing.account.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
                )
            })
        })
        .collect();
    let unpriced = fetched.len() - raw.len();
    if unpriced > 0 {
        notes.push(format!("{unpriced} listing(s) without a usable price ignored"));
    }
    if raw.is_empty() {
        return PricedListings { listings: Vec::new(), estimate: None, low: None, high: None };
    }

    // Pick the currency: display currency, switched to divine above the threshold.
    let base = display_currency(cfg);
    let in_base: Vec<Option<f64>> = raw.iter().map(|(p, ..)| rates.convert(p.amount, &p.currency, base)).collect();
    let mut target = base.to_string();
    let base_values: Vec<f64> = in_base.iter().flatten().copied().collect();
    if base == "exalted"
        && cfg.divine_threshold_exalted > 0.0
        && let Some(e) = estimate(&base_values)
        && e.median >= cfg.divine_threshold_exalted
        && rates.convert(1.0, "exalted", "divine").is_some()
    {
        target = "divine".into();
    }

    let mut normalized: Vec<Option<f64>> =
        raw.iter().map(|(p, ..)| rates.convert(p.amount, &p.currency, &target)).collect();
    if normalized.iter().all(Option::is_none) {
        // No rates at all: if every listing uses one currency, summarize in that currency.
        let first = &raw[0].0.currency;
        if raw.iter().all(|(p, ..)| &p.currency == first) {
            target = first.clone();
            normalized = raw.iter().map(|(p, ..)| Some(p.amount)).collect();
            notes.push(format!("no exchange rates available; prices shown in {target} as listed"));
        }
    }
    let unconverted = normalized.iter().filter(|n| n.is_none()).count();
    if unconverted > 0 {
        notes.push(format!("{unconverted} listing(s) in a currency without a known rate are not in the estimate"));
    }

    let mut listings: Vec<Listing> = raw
        .into_iter()
        .zip(&normalized)
        .map(|((price, indexed, account), n)| Listing {
            price,
            normalized: n.map(|amount| Price { amount, currency: target.clone() }),
            indexed,
            account,
        })
        .collect();
    // Cheapest first by converted price; unconvertible ones last (stable: trade order kept).
    listings.sort_by(|a, b| match (&a.normalized, &b.normalized) {
        (Some(x), Some(y)) => x.amount.total_cmp(&y.amount),
        (Some(_), None) => std::cmp::Ordering::Less,
        (None, Some(_)) => std::cmp::Ordering::Greater,
        (None, None) => std::cmp::Ordering::Equal,
    });

    let values: Vec<f64> = normalized.iter().flatten().copied().collect();
    let est = estimate(&values);
    if let Some(e) = &est {
        if e.dropped > 0 {
            notes.push(format!("ignored {} suspiciously cheap listing(s) (below half the median)", e.dropped));
        }
        if values.len() < FEW_LISTINGS {
            notes.push(format!("only {} priced listing(s): low confidence", values.len()));
        }
    }
    let price = |amount: f64| Price { amount, currency: target.clone() };
    PricedListings {
        listings,
        estimate: est.as_ref().map(|e| price(e.median)),
        low: est.as_ref().map(|e| price(e.low)),
        high: est.as_ref().map(|e| price(e.high)),
    }
}

/// Amount for notes: up to 2 decimals, trailing zeros trimmed.
fn fmt_amount(v: f64) -> String {
    let s = format!("{v:.2}");
    let s = s.trim_end_matches('0').trim_end_matches('.');
    if s.is_empty() || s == "-0" { "0".into() } else { s.to_string() }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn league(id: &str) -> League {
        League { id: id.into(), realm: Some("poe2".into()), text: Some(id.into()) }
    }

    #[test]
    fn picks_first_temporary_softcore_trade_league() {
        let ls = [league("Standard"), league("Hardcore"), league("HC Foo"), league("SSF Foo"), league("Foo")];
        assert_eq!(pick_league(&ls, "poe2").as_deref(), Some("Foo"));
        let ls = [league("HC Conquerors of Wraeclast"), league("Conquerors of Wraeclast"), league("Standard")];
        assert_eq!(pick_league(&ls, "poe2").as_deref(), Some("Conquerors of Wraeclast"));
        assert_eq!(pick_league(&[league("Standard"), league("Hardcore")], "poe2"), None);
        assert_eq!(pick_league(&[league("Foo")], "pc"), None);
        let no_realm = League { id: "Bar".into(), realm: None, text: None };
        assert_eq!(pick_league(&[no_realm], "poe2").as_deref(), Some("Bar"));
    }

    #[test]
    fn captured_leagues_resolve() {
        let body = include_str!("../../tests/data/trade_leagues.json");
        #[derive(serde::Deserialize)]
        struct R {
            result: Vec<League>,
        }
        let r: R = serde_json::from_str(body).unwrap();
        assert_eq!(pick_league(&r.result, "poe2").as_deref(), Some("Conquerors of Wraeclast"));
    }

    #[test]
    fn display_currency_is_validated() {
        let mut cfg = Config::default();
        assert_eq!(display_currency(&cfg), "exalted");
        cfg.display_currency = "Divine".into();
        assert_eq!(display_currency(&cfg), "divine");
        cfg.display_currency = "chaos".into();
        assert_eq!(display_currency(&cfg), "chaos");
        cfg.display_currency = "mirror".into();
        assert_eq!(display_currency(&cfg), "exalted");
    }

    #[test]
    fn median_and_amount_format() {
        assert_eq!(median(&[1.0]), 1.0);
        assert_eq!(median(&[1.0, 3.0]), 2.0);
        assert_eq!(median(&[1.0, 2.0, 10.0]), 2.0);
        assert_eq!(fmt_amount(450.0), "450");
        assert_eq!(fmt_amount(1.5), "1.5");
        assert_eq!(fmt_amount(0.123), "0.12");
        assert_eq!(fmt_amount(0.0), "0");
    }

    #[test]
    fn engine_is_send_and_sync() {
        fn check<T: Send + Sync>() {}
        check::<Engine>();
    }

    /// Compile-time check: the daemon spawns `price` on tokio worker threads.
    #[allow(dead_code)]
    fn price_future_is_send(e: &Engine, item: &Item, plan: &QueryPlan) {
        fn send<T: Send>(_: T) {}
        send(e.price(item, plan));
    }
}
