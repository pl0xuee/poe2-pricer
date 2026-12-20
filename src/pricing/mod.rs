//! Pricing: `Engine` is the single entry point used by the CLI, daemon and UI:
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
//! - Estimate ([`estimate`]): the cheapest ≤ 10 converted prices. With 5 or more, the cheapest
//!   one (two with 8 or more) is dropped when it is below half the median of all of them and
//!   not part of a cluster of similar prices (typical price-fixing bait); the median is computed
//!   once, so drops never cascade. Estimate = median of the rest (the cheapest when fewer than
//!   3 remain), low/high = their min/max. The dropped listings stay in `listings` and a note
//!   says so; fewer than 5 listings used gives a low-confidence note.
//! - Identical searches (same league and body) within 5 min are served from memory. A failed
//!   fetch keeps the search response cached, so a retry only redoes the fetch.
//! - League "auto" is resolved at start and again every hour (from a fresh league list, not
//!   the trade client's 24 h data cache), and after a search error that mentions the league.
//!   A plan made for the previous league is moved to the new one.
//! - A plan that differs from [`Engine::plan`] (edited in the details view) always searches
//!   trade, even for items poe.ninja prices.
//! - Errors: rate limits are `Err` wherever they happen (search, widening search, fetch), so
//!   the UI can show a countdown; network failures on a search are `Err` too. Trade
//!   API/HTTP/decode errors on the first search give `Ok` with no estimate, the error in
//!   `notes` and a trade-site link that runs the same query, so the user can still look
//!   manually. Other errors after a successful search (widening, fetch) become notes.

pub mod ninja;
pub mod query;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::Context as _;

use crate::config::Config;
use crate::model::{
    Confidence, ConfidenceLevel, Item, Listing, Note, Price, PriceResult, PriceSource, QueryPlan,
};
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
pub const SEARCH_CACHE_TTL: Duration = Duration::from_secs(300);
/// An "auto" league is re-resolved from a fresh league list this often.
pub const LEAGUE_REFRESH: Duration = Duration::from_secs(3600);
/// Retry delay after a failed league refresh.
pub const LEAGUE_RETRY: Duration = Duration::from_secs(60);
/// A league-related search error forces a refresh only when the last one is at least this old.
const LEAGUE_HINT_MIN_AGE: Duration = Duration::from_secs(60);
/// League used when "auto" cannot be resolved.
pub const FALLBACK_LEAGUE: &str = "Standard";
/// Cheapest listings considered for the estimate.
pub const ESTIMATE_LISTINGS: usize = 10;
/// Listings below this fraction of the median of all considered prices are outliers.
pub const OUTLIER_FRACTION: f64 = 0.5;
/// At most this many outliers are dropped (only one below [`TWO_OUTLIER_SAMPLE`] prices).
pub const MAX_OUTLIERS: usize = 2;
/// Outliers are only looked for with at least this many prices.
pub const MIN_OUTLIER_SAMPLE: usize = 5;
/// From this many prices on, up to [`MAX_OUTLIERS`] may be dropped.
pub const TWO_OUTLIER_SAMPLE: usize = 8;
/// A cheap price whose next price is within this factor is part of a cluster, not an outlier.
pub const CLUSTER_FACTOR: f64 = 1.15;
/// An estimate from fewer listings than this gets a low-confidence note.
pub const FEW_LISTINGS: usize = 5;

struct CachedSearch {
    at: Instant,
    search: SearchResponse,
    /// None when the fetch failed: a repeat within the TTL only redoes the fetch.
    fetched: Option<Vec<FetchResult>>,
}

/// Search response plus the fetch outcome.
struct SearchOutcome {
    search: SearchResponse,
    fetched: Result<Vec<FetchResult>, TradeError>,
}

/// League in use plus the notes that come with it (e.g. fallback to Standard).
struct LeagueState {
    id: String,
    notes: Vec<Note>,
    /// Last resolution attempt; None forces one on the next price check.
    checked: Option<Instant>,
    /// Leagues used before (plans made for them follow the current one).
    previous: Vec<String>,
}

pub struct Engine {
    cfg: Config,
    /// The config says "auto": the league is re-resolved every `league_refresh`.
    auto_league: bool,
    league: RwLock<LeagueState>,
    league_refresh: Duration,
    /// Serializes league refreshes.
    league_lock: tokio::sync::Mutex<()>,
    client: Arc<TradeClient>,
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
        let client = TradeClient::new(&cfg, cache_dir).context("creating trade client")?;
        Self::with_client(cfg, Arc::new(client)).await
    }

    /// Build an engine around an existing trade client, so its rate limiters (and their
    /// Retry-After state) survive a failed start or a rebuild.
    pub async fn with_client(cfg: Config, client: Arc<TradeClient>) -> anyhow::Result<Self> {
        let cache_dir = client.cache_dir().to_path_buf();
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

        let auto_league = is_auto_league(&cfg.league);
        let mut league_failed = false;
        let (league, startup_notes) = if auto_league {
            match resolve_league(&client, &cfg.endpoints.realm).await {
                Ok(r) => r,
                Err(e) => {
                    // Usually the network is not up yet (started at login): try again on
                    // the first price check instead of an hour later.
                    league_failed = true;
                    tracing::warn!("cannot load trade leagues: {e}");
                    let note = Note::LeagueFallback {
                        league: FALLBACK_LEAGUE.to_string(),
                        error: Some(e.to_string()),
                    };
                    (FALLBACK_LEAGUE.to_string(), vec![note])
                }
            }
        } else {
            (cfg.league.trim().to_string(), Vec::new())
        };

        let ninja = NinjaCache::new(&cfg, cache_dir, static_data).context("creating poe.ninja client")?;
        // The league list may have come from the client's disk cache: date the check by the
        // age of that copy, so an old list is refreshed on the first price check.
        let list_age = std::fs::metadata(client.data_cache_path(DataKind::Leagues))
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.elapsed().ok())
            .unwrap_or_default();
        let checked = if league_failed { None } else { Instant::now().checked_sub(list_age) };
        let league = LeagueState { id: league, notes: startup_notes, checked, previous: Vec::new() };
        Ok(Self {
            cfg,
            auto_league,
            league: RwLock::new(league),
            league_refresh: LEAGUE_REFRESH,
            league_lock: tokio::sync::Mutex::new(()),
            client,
            ctx,
            ninja,
            searches: Mutex::new(HashMap::new()),
        })
    }

    /// Override how often an "auto" league is re-resolved (tests).
    pub fn with_league_refresh(mut self, every: Duration) -> Self {
        self.league_refresh = every;
        self
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    /// League id in use.
    pub fn league(&self) -> String {
        self.league_state().id.clone()
    }

    fn league_state(&self) -> std::sync::RwLockReadGuard<'_, LeagueState> {
        self.league.read().unwrap_or_else(|e| e.into_inner())
    }

    /// Re-resolve an "auto" league when the last attempt is older than `league_refresh` (or a
    /// search hinted that the league is gone). The list is downloaded fresh, bypassing the
    /// client's 24 h disk cache. On failure the current league is kept and the refresh is
    /// retried after `LEAGUE_RETRY`.
    async fn refresh_league(&self) {
        if !self.auto_league {
            return;
        }
        let due = |st: &LeagueState| st.checked.is_none_or(|t| t.elapsed() >= self.league_refresh);
        if !due(&self.league_state()) {
            return;
        }
        let _guard = self.league_lock.lock().await;
        if !due(&self.league_state()) {
            return;
        }
        let result = match self.client.leagues_fresh().await {
            Ok(list) => league_from_list(&list, &self.cfg.endpoints.realm),
            Err(e) => Err(e),
        };
        let mut st = self.league.write().unwrap_or_else(|e| e.into_inner());
        st.checked = Some(Instant::now());
        match result {
            Ok((id, notes)) => {
                if id != st.id {
                    tracing::info!("trade league changed: {} -> {id}", st.id);
                    st.previous.retain(|l| *l != id);
                    let old = std::mem::replace(&mut st.id, id);
                    st.previous.push(old);
                }
                st.notes = notes;
            }
            Err(e) => {
                tracing::warn!("cannot refresh trade leagues: {e}; keeping {}", st.id);
                // Due again after LEAGUE_RETRY rather than a full refresh interval.
                st.checked = Instant::now()
                    .checked_sub(self.league_refresh.saturating_sub(LEAGUE_RETRY))
                    .or(st.checked);
            }
        }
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

    /// Default trade query plan for an item (rules in docs/ARCHITECTURE.md "Pricing": pseudo
    /// totals, valuable mods only, count group N−1, roll × tolerance).
    pub fn plan(&self, item: &Item) -> QueryPlan {
        let league = self.league();
        query::plan(item, &self.ctx, &self.cfg, &league)
    }

    /// Price an item. Currency-like items (stackables in poe.ninja) use poe.ninja unless `plan`
    /// was edited (differs from [`Engine::plan`]); everything else searches trade2 with
    /// `plan`, auto-widening once on 0 results.
    pub async fn price(&self, item: &Item, plan: &QueryPlan) -> Result<PriceResult, PriceError> {
        self.refresh_league().await;
        let (league, mut notes, was_previous) = {
            let st = self.league_state();
            (st.id.clone(), st.notes.clone(), st.previous.contains(&plan.league))
        };
        // A plan made for a previous auto league follows the current one.
        let moved;
        let plan = if self.auto_league && was_previous && plan.league != league {
            let mut p = plan.clone();
            p.league = league;
            moved = p;
            &moved
        } else {
            plan
        };
        // A plan edited in the details view is an explicit trade search: poe.ninja would ignore
        // the edits and return the same price again.
        let edited = !self.is_default_plan(item, plan);
        if !edited && let Some(np) = self.ninja.lookup(&plan.league, item).await {
            return Ok(self.ninja_result(item, plan, &np, notes));
        }
        if !edited && self.ninja.expects_price(item) {
            notes.push(Note::NoNinjaPrice);
        }
        if plan.base_type.is_none() && plan.name.is_none() && plan.category.is_none() {
            return Err(PriceError::Unsupported("no base type, name or category to search for".into()));
        }
        self.trade_price(plan, notes).await
    }

    /// `plan` is what [`Engine::plan`] gives for `item` (the league aside).
    fn is_default_plan(&self, item: &Item, plan: &QueryPlan) -> bool {
        let mut default = self.plan(item);
        default.league.clone_from(&plan.league);
        default == *plan
    }

    fn ninja_result(
        &self,
        item: &Item,
        plan: &QueryPlan,
        np: &NinjaPrice,
        mut notes: Vec<Note>,
    ) -> PriceResult {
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
            let price = Price { amount: amount * f64::from(n), currency: currency.clone() };
            notes.push(Note::StackTotal { n, price });
        }
        if np.low_volume() {
            notes.push(Note::LowVolume);
        }
        notes.push(Note::NinjaSource { overview: np.ninja_type.to_string() });
        PriceResult {
            source: PriceSource::Ninja,
            estimate: Some(Price { amount, currency }),
            low: None,
            high: None,
            total_listed: None,
            listings: Vec::new(),
            trade_url: Some(self.client.site_url_for_query(&plan.league, &query::to_search_json(plan))),
            confidence: confidence(&notes),
            notes,
            plan: None,
            equivalent: None,
            value_in_exalted: None,
            trend: None,
            data_age_s: None,
        }
    }

    async fn trade_price(&self, plan: &QueryPlan, mut notes: Vec<Note>) -> Result<PriceResult, PriceError> {
        let mut used = plan.clone();
        let body = query::to_search_json(&used);
        let mut outcome = match self.search(&used.league, &body).await {
            Ok(o) => o,
            Err(e @ (TradeError::RateLimited { .. } | TradeError::Network(_))) => return Err(e.into()),
            Err(e) => {
                if self.auto_league && mentions_league(&e) {
                    // Possibly an ended league: re-resolve on the next check (at most once a
                    // minute, so a persistent error does not cost a request per check).
                    let mut st = self.league.write().unwrap_or_else(|e| e.into_inner());
                    if st.checked.is_some_and(|t| t.elapsed() >= LEAGUE_HINT_MIN_AGE) {
                        st.checked = None;
                    }
                }
                notes.push(Note::SearchFailed { kind: e.kind(), detail: e.to_string() });
                return Ok(PriceResult {
                    source: PriceSource::Trade,
                    estimate: None,
                    low: None,
                    high: None,
                    total_listed: None,
                    listings: Vec::new(),
                    trade_url: Some(self.client.site_url_for_query(&used.league, &body)),
                    confidence: confidence(&notes),
                    notes,
                    plan: Some(used),
                    equivalent: None,
                    value_in_exalted: None,
                    trend: None,
                    data_age_s: None,
                });
            }
        };

        if outcome.search.total == 0
            && outcome.search.result.is_empty()
            && let Some((wider, desc)) = query::widen_with(&used, self.cfg.roll_tolerance)
        {
            let wider_body = query::to_search_json(&wider);
            match self.search(&wider.league, &wider_body).await {
                Ok(o) => {
                    notes.push(Note::Widened { dropped: desc });
                    used = wider;
                    outcome = o;
                }
                Err(e @ (TradeError::RateLimited { .. } | TradeError::Network(_))) => return Err(e.into()),
                Err(e) => notes.push(Note::WideningFailed { kind: e.kind(), detail: e.to_string() }),
            }
        }

        let SearchOutcome { search, fetched } = outcome;
        let fetched = match fetched {
            Ok(f) => f,
            Err(e @ TradeError::RateLimited { .. }) => return Err(e.into()),
            Err(e) => {
                notes.push(Note::FetchFailed { kind: e.kind(), detail: e.to_string() });
                Vec::new()
            }
        };
        let rates =
            if fetched.is_empty() { ninja::RateTable::empty() } else { self.ninja.rates(&used.league).await };
        let priced = build_listings(&fetched, &rates, &self.cfg, &mut notes);

        Ok(PriceResult {
            source: PriceSource::Trade,
            estimate: priced.estimate,
            low: priced.low,
            high: priced.high,
            total_listed: Some(search.total),
            listings: priced.listings,
            trade_url: Some(self.client.site_url(&used.league, &search.id)),
            confidence: confidence(&notes),
            notes,
            plan: Some(used),
            equivalent: None,
            value_in_exalted: None,
            trend: None,
            data_age_s: None,
        })
    }

    /// Search + fetch of the first 10 ids, served from memory for identical requests within
    /// [`SEARCH_CACHE_TTL`]. When the fetch failed, the search response is still cached and a
    /// repeat only redoes the fetch (with the same search id), saving the scarcer search budget.
    async fn search(&self, league: &str, body: &serde_json::Value) -> Result<SearchOutcome, TradeError> {
        let key = format!("{league}\n{body}");
        let cached = {
            let mut cache = self.searches.lock().unwrap_or_else(|e| e.into_inner());
            cache.retain(|_, c| c.at.elapsed() < SEARCH_CACHE_TTL);
            cache.get(&key).map(|c| (c.at, c.search.clone(), c.fetched.clone()))
        };
        let (at, search) = match cached {
            Some((_, search, Some(fetched))) => return Ok(SearchOutcome { search, fetched: Ok(fetched) }),
            Some((at, search, None)) => (at, search),
            None => (Instant::now(), self.client.search(league, body).await?),
        };
        let ids: Vec<String> = search.result.iter().take(MAX_FETCH_IDS).cloned().collect();
        let fetched = if ids.is_empty() { Ok(Vec::new()) } else { self.client.fetch(&ids, &search.id).await };
        {
            let mut cache = self.searches.lock().unwrap_or_else(|e| e.into_inner());
            let entry = CachedSearch { at, search: search.clone(), fetched: fetched.as_ref().ok().cloned() };
            cache.insert(key, entry);
        }
        Ok(SearchOutcome { search, fetched })
    }
}

/// The config asks for the current league ("auto" or empty).
fn is_auto_league(league: &str) -> bool {
    let l = league.trim();
    l.is_empty() || l.eq_ignore_ascii_case("auto")
}

/// Current trade league from the league list, with a note when falling back to Standard.
async fn resolve_league(client: &TradeClient, realm: &str) -> Result<(String, Vec<Note>), TradeError> {
    league_from_list(&client.leagues().await?, realm)
}

/// Pick the league from a list, or fall back to Standard with a note.
fn league_from_list(list: &[League], realm: &str) -> Result<(String, Vec<Note>), TradeError> {
    Ok(match pick_league(list, realm) {
        Some(l) => (l, Vec::new()),
        None => (
            FALLBACK_LEAGUE.to_string(),
            vec![Note::LeagueFallback { league: FALLBACK_LEAGUE.to_string(), error: None }],
        ),
    })
}

/// Low when the notes say the estimate rests on few listings or little trade volume.
fn confidence(notes: &[Note]) -> Confidence {
    let reasons: Vec<Note> =
        notes.iter().filter(|n| matches!(n, Note::FewListings(_) | Note::LowVolume)).cloned().collect();
    let level = if reasons.is_empty() { ConfidenceLevel::High } else { ConfidenceLevel::Low };
    Confidence { level, reasons }
}

/// A trade API/HTTP error whose message is about the league (unknown or ended league).
fn mentions_league(e: &TradeError) -> bool {
    match e {
        TradeError::Api { message, .. } => message.to_lowercase().contains("league"),
        TradeError::Http { body, .. } => body.to_lowercase().contains("league"),
        _ => false,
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

/// Robust estimate over the cheapest ≤ 10 prices (non-finite and non-positive prices are
/// ignored; None for an empty input). One pass, no cascading:
///
/// - fewer than [`MIN_OUTLIER_SAMPLE`] prices: nothing is dropped;
/// - otherwise `m` = median of all of them, computed once; the cheapest one (two from
///   [`TWO_OUTLIER_SAMPLE`] prices on, [`MAX_OUTLIERS`]) is dropped when it is below
///   [`OUTLIER_FRACTION`] × `m` and not part of a cluster (the next price is more than
///   [`CLUSTER_FACTOR`] × it); the first price that is kept stops the check;
/// - estimate = median of the rest, except with fewer than 3 prices, where it is the cheapest
///   (the mean of two far-apart listings matches no listing).
pub fn estimate(prices: &[f64]) -> Option<Estimate> {
    let mut v: Vec<f64> = prices.iter().copied().filter(|p| p.is_finite() && *p > 0.0).collect();
    v.sort_by(f64::total_cmp);
    v.truncate(ESTIMATE_LISTINGS);
    let n = v.len();
    let mut dropped = 0;
    if n >= MIN_OUTLIER_SAMPLE {
        let m = median(&v);
        let k_max = if n < TWO_OUTLIER_SAMPLE { 1 } else { MAX_OUTLIERS };
        for i in 0..k_max {
            let clustered = v[i + 1] <= CLUSTER_FACTOR * v[i];
            if v[i] < OUTLIER_FRACTION * m && !clustered {
                dropped += 1;
            } else {
                break;
            }
        }
    }
    let rest = &v[dropped..];
    let low = *rest.first()?;
    let high = *rest.last()?;
    let mid = if rest.len() < 3 { low } else { median(rest) };
    Some(Estimate { median: mid, low, high, dropped, used: rest.len() })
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
    notes: &mut Vec<Note>,
) -> PricedListings {
    // A listed price is for the whole stack; compare per-unit prices.
    let mut stacked = false;
    let raw: Vec<(Price, Option<String>, String)> = fetched
        .iter()
        .filter_map(|r| {
            let p = r.listing.price.as_ref()?;
            let currency = p.currency.trim();
            let stack = r.item.get("stackSize").and_then(|v| v.as_u64()).filter(|n| *n > 1);
            stacked |= stack.is_some();
            let amount = p.amount / stack.unwrap_or(1) as f64;
            (amount.is_finite() && amount > 0.0 && !currency.is_empty()).then(|| {
                (
                    Price { amount, currency: currency.to_string() },
                    r.listing.indexed.clone(),
                    r.listing.account.as_ref().map(|a| a.name.clone()).unwrap_or_default(),
                )
            })
        })
        .collect();
    if stacked {
        notes.push(Note::PerUnit);
    }
    let unpriced = fetched.len() - raw.len();
    if unpriced > 0 {
        notes.push(Note::Unpriced(unpriced as u32));
    }
    if raw.is_empty() {
        return PricedListings { listings: Vec::new(), estimate: None, low: None, high: None };
    }

    // Pick the currency: display currency, switched to divine above the threshold.
    let base = display_currency(cfg);
    let in_base: Vec<Option<f64>> =
        raw.iter().map(|(p, ..)| rates.convert(p.amount, &p.currency, base)).collect();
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
            notes.push(Note::NoRates { currency: target.to_string() });
        }
    }
    let unconverted = normalized.iter().filter(|n| n.is_none()).count();
    if unconverted > 0 {
        notes.push(Note::PartialRates(unconverted as u32));
    }

    let mut listings: Vec<Listing> = raw
        .into_iter()
        .zip(&normalized)
        .map(|((price, indexed, account), n)| Listing {
            price,
            normalized: n.map(|amount| Price { amount, currency: target.clone() }),
            indexed,
            account,
            seller_online: None,
            negotiable: false,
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
            notes.push(Note::OutliersDropped(e.dropped as u32));
        }
        if e.used < FEW_LISTINGS {
            notes.push(Note::FewListings(e.used as u32));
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
        let ls =
            [league("HC Conquerors of Wraeclast"), league("Conquerors of Wraeclast"), league("Standard")];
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
