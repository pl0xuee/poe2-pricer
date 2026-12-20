//! Pricing: `Engine` is the single entry point used by the CLI, daemon and UI:
//! parse → plan → price. It owns the trade client, parse context and poe.ninja cache.
//!
//! # Price flow
//!
//! - Currency-like items (rarity currency/gem/normal/other that poe.ninja lists, found through
//!   the trade static data) are priced from poe.ninja: estimate = one unit, in the display
//!   currency; no listings. The trade link runs `plan` on the trade site.
//! - Everything else: trade2 search with `plan`; when it finds nothing, one automatic widening
//!   step ([`query::widen`]) and a second search; then one fetch of the first 10 ids, and a
//!   second one of ids 10–19 when the search matched at least 20 and the fetch rate limit is
//!   at most half used.
//! - Listing prices are converted with poe.ninja `Currency` rates, which are loaded alongside
//!   the search. `display_currency = "auto"` shows exalted, switching to divine once the
//!   estimate is worth at least one divine; "exalted" switches only at
//!   `divine_threshold_exalted` (0 = never); "divine" and "chaos" always use that currency.
//!   Results also carry the estimate in the other main currency and in exalted.
//! - Estimate ([`estimate`]): the cheapest ≤ 20 converted prices. With 5 or more, the cheapest
//!   one (two with 8 or more) is dropped when it is below half the median of all of them and
//!   not part of a cluster of similar prices (typical price-fixing bait); the median is computed
//!   once, so drops never cascade. Estimate = median of the rest (the lower middle one for an
//!   even count, the cheapest when fewer than 3 remain), low/high = their min/max. The dropped
//!   listings stay in `listings` and a note says so.
//! - Confidence ([`confidence`]) comes from the notes: few listings or sellers, low poe.ninja
//!   volume or many unconvertible prices make it low; a widened search, fewer required mods
//!   than the default N−1, dropped outliers, a wide price spread (in the middle half of the
//!   prices), unrecognised mods or old data make it medium, two of those low. A trade result
//!   without an estimate is low.
//! - Identical searches (same league and body) within 5 min are served from memory. A failed
//!   fetch keeps the search response cached, so a retry only redoes the fetch.
//! - A price check never waits for a refresh: an "auto" league is re-resolved by a background
//!   task every hour (from a fresh league list, not the trade client's 24 h data cache), and
//!   soon after a search error that mentions the league; poe.ninja serves its last copy while
//!   it refreshes. A plan made for the previous league is moved to the new one. A whole check
//!   is limited to [`PRICE_TIMEOUT`], and poe.ninja gets at most half of it.
//! - The trade data tables behind the parser are downloaded again (at most once per
//!   [`CTX_REFRESH_MIN`]) when the league changes or an item has a mod no trade stat matched.
//! - A plan edited in the details view (`QueryPlan::edited`) always searches trade, even for
//!   items poe.ninja prices.
//! - Errors: rate limits are `Err` wherever they happen (search, widening search, fetch), so
//!   the UI can show a countdown; network failures and timeouts on a search are `Err` too.
//!   Other errors on the first search give `Ok` with no estimate, the error in `notes` and a
//!   trade-site link that runs the same query, so the user can still look manually. Other
//!   errors after a successful search (widening, fetch) become notes.

pub mod ninja;
pub mod query;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use anyhow::Context as _;
use tokio::sync::{Notify, watch};

use crate::config::Config;
use crate::model::{
    Confidence, ConfidenceLevel, ErrorKind, Item, Listing, ModSource, Note, OnlineState, Price, PriceResult,
    PriceSource, QueryPlan,
};
use crate::parser::{ParseContext, ParseError};
use crate::trade::client::MAX_FETCH_IDS;
use crate::trade::ratelimit::RequestKind;
use crate::trade::{DataKind, FetchResult, League, SearchResponse, TradeClient, TradeError};

use ninja::{NinjaCache, NinjaPrice, RateTable, StaticData};

#[derive(Debug, thiserror::Error)]
pub enum PriceError {
    #[error(transparent)]
    Trade(#[from] TradeError),
    #[error("cannot price this item: {0}")]
    Unsupported(String),
    #[error("{0}")]
    Other(String),
}

impl PriceError {
    /// Category shown as the error title.
    pub fn kind(&self) -> ErrorKind {
        match self {
            PriceError::Trade(t) => t.kind(),
            PriceError::Unsupported(_) => ErrorKind::Unsupported,
            PriceError::Other(_) => ErrorKind::Other,
        }
    }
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
/// Longest a whole price check may take (the overlay gives up after 30 s).
pub const PRICE_TIMEOUT: Duration = Duration::from_secs(20);
/// The parser's trade data tables are downloaded again at most this often.
pub const CTX_REFRESH_MIN: Duration = Duration::from_secs(3600);
/// Cheapest listings considered for the estimate.
pub const ESTIMATE_LISTINGS: usize = 20;
/// A second fetch (ids 10–19) is made when the search matched at least this many listings and
/// the fetch rate limit has headroom.
pub const SECOND_FETCH_TOTAL: u32 = 20;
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
/// An estimate from fewer listings (or sellers) than this has low confidence.
pub const FEW_LISTINGS: usize = 5;
/// The middle half of the estimate's prices spanning more than this factor is a wide spread.
pub const WIDE_SPREAD: f64 = 3.0;
/// More than this share of listings without a rate makes the estimate unreliable.
pub const PARTIAL_RATES_SHARE: f64 = 0.3;

struct CachedSearch {
    at: Instant,
    search: SearchResponse,
    /// None until the fetch succeeds: a repeat within the TTL only redoes the fetch.
    fetched: Option<Vec<FetchResult>>,
}

/// Search response plus the fetch outcome.
struct SearchOutcome {
    search: SearchResponse,
    fetched: Result<Vec<FetchResult>, TradeError>,
    /// Set when the answer came from the search cache.
    age: Option<Duration>,
}

/// League in use plus the notes that come with it (e.g. fallback to Standard).
struct LeagueState {
    id: String,
    /// The config says "auto": the league is re-resolved every `refresh_every`.
    auto: bool,
    refresh_every: Duration,
    notes: Vec<Note>,
    /// Last resolution attempt; None makes the next one due now.
    checked: Option<Instant>,
    /// Leagues used before (plans made for them follow the current one).
    previous: Vec<String>,
}

impl LeagueState {
    /// Time until the next refresh is due; None when the league is not "auto".
    fn due_in(&self) -> Option<Duration> {
        if !self.auto {
            return None;
        }
        Some(self.checked.map_or(Duration::ZERO, |t| self.refresh_every.saturating_sub(t.elapsed())))
    }
}

/// When the parser's data tables were last downloaded, and whether a download is running.
struct CtxRefresh {
    last: Option<Instant>,
    running: bool,
}

/// Engine state shared with its background tasks.
struct Inner {
    cfg: RwLock<Config>,
    client: Arc<TradeClient>,
    ctx: RwLock<Arc<ParseContext>>,
    ctx_refresh: Mutex<CtxRefresh>,
    ninja: NinjaCache,
    league: RwLock<LeagueState>,
    /// Wakes the league task early (config change, league-related search error).
    league_wake: Notify,
    league_tx: watch::Sender<String>,
    searches: Mutex<HashMap<String, CachedSearch>>,
}

pub struct Engine {
    inner: Arc<Inner>,
    price_timeout: Duration,
    /// The background league refresh; stopped with the engine.
    league_task: tokio::task::AbortHandle,
}

impl Drop for Engine {
    fn drop(&mut self) {
        self.league_task.abort();
    }
}

fn read<T>(l: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(|e| e.into_inner())
}

fn write<T>(l: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(|e| e.into_inner())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Age of a file in the cache (zero when unknown).
fn file_age(path: &std::path::Path) -> Duration {
    std::fs::metadata(path).and_then(|m| m.modified()).ok().and_then(|t| t.elapsed().ok()).unwrap_or_default()
}

impl Engine {
    /// Build an engine: creates the trade client, loads (cached) stats/items data into a
    /// `ParseContext`, resolves the league ("auto" → current trade league). poe.ninja data is
    /// loaded lazily on first use, or by [`Engine::warm`]. Network failures fall back to cached
    /// data where possible.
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

    /// Build an engine on an existing trade client, so its rate-limit state outlives a failed
    /// attempt. poe.ninja data is cached in the client's cache directory. A rate limit while
    /// loading the data tables is an error that downcasts to [`TradeError::RateLimited`].
    pub async fn with_client(cfg: Config, client: Arc<TradeClient>) -> anyhow::Result<Self> {
        let stats = client.data(DataKind::Stats).await.context("loading trade stats (data/stats)")?;
        let items = client.data(DataKind::Items).await.context("loading trade items (data/items)")?;
        let ctx = ParseContext::from_trade_json(&stats, &items).context("reading trade data tables")?;
        let tables_age = file_age(&client.data_cache_path(DataKind::Stats));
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

        let auto = is_auto_league(&cfg.league);
        let mut league_failed = false;
        let (league, startup_notes) = if auto {
            match resolve_league(&client, &cfg.endpoints.realm).await {
                Ok(r) => r,
                Err(e) => {
                    // Usually the network is not up yet (started at login): the league task
                    // tries again right away instead of an hour later.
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

        let ninja = NinjaCache::new(&cfg, client.cache_dir().to_path_buf(), static_data)
            .context("creating poe.ninja client")?;
        // The league list may have come from the client's disk cache: date the check by the
        // age of that copy, so an old list is refreshed soon.
        let list_age = file_age(&client.data_cache_path(DataKind::Leagues));
        let checked = if league_failed { None } else { Instant::now().checked_sub(list_age) };
        let (league_tx, _) = watch::channel(league.clone());
        let league = LeagueState {
            id: league,
            auto,
            refresh_every: LEAGUE_REFRESH,
            notes: startup_notes,
            checked,
            previous: Vec::new(),
        };
        let inner = Arc::new(Inner {
            cfg: RwLock::new(cfg),
            client,
            ctx: RwLock::new(Arc::new(ctx)),
            ctx_refresh: Mutex::new(CtxRefresh {
                last: Instant::now().checked_sub(tables_age),
                running: false,
            }),
            ninja,
            league: RwLock::new(league),
            league_wake: Notify::new(),
            league_tx,
            searches: Mutex::new(HashMap::new()),
        });
        let league_task = tokio::spawn(league_loop(inner.clone())).abort_handle();
        Ok(Self { inner, price_timeout: PRICE_TIMEOUT, league_task })
    }

    /// Override how often an "auto" league is re-resolved (tests).
    pub fn with_league_refresh(self, every: Duration) -> Self {
        write(&self.inner.league).refresh_every = every;
        self.inner.league_wake.notify_one();
        self
    }

    /// Override the time limit of one price check (tests).
    pub fn with_price_timeout(mut self, limit: Duration) -> Self {
        self.price_timeout = limit;
        self
    }

    /// The config in use.
    pub fn config(&self) -> Config {
        read(&self.inner.cfg).clone()
    }

    /// Use the settings of `cfg` from the next check on: display currency, divine threshold,
    /// roll tolerance, listing status, collapse, league and the rest of the config. Returns
    /// false, changing nothing, when `cfg` needs a new engine (other endpoints or contact).
    /// Switching to another fixed league reloads the trade data tables like a league change
    /// found by the background task (at most once per [`CTX_REFRESH_MIN`]).
    pub fn apply_config(&self, cfg: &Config) -> bool {
        let mut current = write(&self.inner.cfg);
        if cfg.endpoints != current.endpoints || cfg.user_agent() != current.user_agent() {
            return false;
        }
        let mut switched = false;
        if cfg.league.trim() != current.league.trim() {
            let mut st = write(&self.inner.league);
            st.auto = is_auto_league(&cfg.league);
            if st.auto {
                st.checked = None;
            } else {
                let league = cfg.league.trim();
                switched = st.id != league;
                self.inner.switch_league(&mut st, league.to_string());
                st.notes.clear();
            }
            self.inner.league_wake.notify_one();
        }
        *current = cfg.clone();
        drop(current);
        if switched {
            self.inner.refresh_ctx();
        }
        true
    }

    /// League id in use.
    pub fn league(&self) -> String {
        read(&self.inner.league).id.clone()
    }

    /// The league in use, updated whenever it changes.
    pub fn league_watch(&self) -> watch::Receiver<String> {
        self.inner.league_tx.subscribe()
    }

    /// The trade client (site links, diagnostics).
    pub fn trade_client(&self) -> &TradeClient {
        &self.inner.client
    }

    /// The poe.ninja cache.
    pub fn ninja(&self) -> &NinjaCache {
        &self.inner.ninja
    }

    /// Load the poe.ninja exchange rates of the current league, so the first check does not
    /// wait for them.
    pub async fn warm(&self) {
        let league = self.league();
        self.inner.ninja.rates(&league).await;
    }

    /// Parse and enrich (stat ids, magic base type). A mod no trade stat matches makes the
    /// engine download the trade data tables again in the background (at most once per
    /// [`CTX_REFRESH_MIN`]), in case they predate a game patch.
    pub fn parse(&self, text: &str) -> Result<Item, ParseError> {
        let mut item = crate::parser::parse_item(text)?;
        let ctx = read(&self.inner.ctx).clone();
        ctx.enrich(&mut item);
        if !unrecognised(&item).is_empty() {
            self.inner.refresh_ctx();
        }
        Ok(item)
    }

    /// Default trade query plan for an item (rules in docs/ARCHITECTURE.md "Pricing": pseudo
    /// totals, valuable mods only, count group N−1, roll × tolerance).
    pub fn plan(&self, item: &Item) -> QueryPlan {
        let league = self.league();
        let ctx = read(&self.inner.ctx).clone();
        query::plan(item, &ctx, &read(&self.inner.cfg), &league)
    }

    /// Price an item. Currency-like items (stackables in poe.ninja) use poe.ninja unless `plan`
    /// was edited; everything else searches trade2 with `plan`, auto-widening once on 0
    /// results. Takes at most [`PRICE_TIMEOUT`]; longer is [`TradeError::Timeout`]. A rate
    /// limit wait that does not fit in the time left is [`TradeError::RateLimited`].
    pub async fn price(&self, item: &Item, plan: &QueryPlan) -> Result<PriceResult, PriceError> {
        let deadline = Instant::now() + self.price_timeout;
        match tokio::time::timeout(self.price_timeout, self.price_now(item, plan, deadline)).await {
            Ok(r) => r,
            Err(_) => {
                tracing::warn!("price check took longer than {:?}", self.price_timeout);
                Err(TradeError::Timeout.into())
            }
        }
    }

    async fn price_now(
        &self,
        item: &Item,
        plan: &QueryPlan,
        deadline: Instant,
    ) -> Result<PriceResult, PriceError> {
        let cfg = self.config();
        let (league, mut notes, follow) = {
            let st = read(&self.inner.league);
            (st.id.clone(), st.notes.clone(), st.auto && st.previous.contains(&plan.league))
        };
        // A plan made for a previous auto league follows the current one.
        let moved;
        let plan = if follow && plan.league != league {
            let mut p = plan.clone();
            p.league = league;
            moved = p;
            &moved
        } else {
            plan
        };
        let lines = unrecognised(item);
        if !lines.is_empty() {
            notes.push(Note::Unrecognised(lines));
        }
        // A plan edited in the details view is an explicit trade search: poe.ninja would ignore
        // the edits and return the same price again.
        if !plan.edited
            && let Some(np) = self.ninja_lookup(item, &plan.league, deadline).await
        {
            return Ok(self.ninja_result(&cfg, item, plan, &np, notes));
        }
        if !plan.edited && self.inner.ninja.expects_price(item) {
            notes.push(Note::NoNinjaPrice);
        }
        if plan.base_type.is_none() && plan.name.is_none() && plan.category.is_none() {
            return Err(PriceError::Unsupported("no base type, name or category to search for".into()));
        }
        self.trade_price(&cfg, plan, notes, deadline).await
    }

    /// poe.ninja price for `item`, giving up after half the time left so a poe.ninja that does
    /// not answer still leaves time for a trade search.
    async fn ninja_lookup(&self, item: &Item, league: &str, deadline: Instant) -> Option<NinjaPrice> {
        let budget = time_left(deadline) / 2;
        match tokio::time::timeout(budget, self.inner.ninja.lookup(league, item)).await {
            Ok(price) => price,
            Err(_) => {
                tracing::warn!("poe.ninja did not answer within {budget:?}; using trade listings");
                None
            }
        }
    }

    fn ninja_result(
        &self,
        cfg: &Config,
        item: &Item,
        plan: &QueryPlan,
        np: &NinjaPrice,
        mut notes: Vec<Note>,
    ) -> PriceResult {
        let in_exalted = np.value_in("exalted");
        let divine = np.rates.convert(1.0, "divine", "exalted");
        let target = target_currency(cfg, in_exalted, divine);
        let (amount, currency) = match np.value_in(target) {
            Some(v) => (v, target.to_string()),
            None => (np.value_in_primary, np.rates.primary().unwrap_or("divine").to_string()),
        };
        if let Some((n, _)) = item.stack_size
            && n > 1
        {
            let price = Price { amount: amount * f64::from(n), currency: currency.clone() };
            notes.push(Note::StackTotal { n, price });
        }
        if np.low_volume() {
            notes.push(Note::LowVolume);
        }
        let age = np.age();
        if age > self.inner.ninja.ttl() {
            notes.push(Note::Stale { age_s: age.as_secs() });
        }
        notes.push(Note::NinjaSource { overview: np.ninja_type.to_string() });
        let estimate = Price { amount, currency };
        PriceResult {
            source: PriceSource::Ninja,
            equivalent: equivalent(&estimate, &np.rates),
            value_in_exalted: np.rates.convert(estimate.amount, &estimate.currency, "exalted"),
            trend: np.trend(&estimate.currency),
            estimate: Some(estimate),
            low: None,
            high: None,
            total_listed: None,
            listings: Vec::new(),
            trade_url: Some(self.inner.client.site_url_for_query(&plan.league, &query::to_search_json(plan))),
            confidence: confidence(&notes, 0),
            notes,
            plan: None,
            data_age_s: Some(age.as_secs()),
        }
    }

    async fn trade_price(
        &self,
        cfg: &Config,
        plan: &QueryPlan,
        mut notes: Vec<Note>,
        deadline: Instant,
    ) -> Result<PriceResult, PriceError> {
        let mut used = plan.clone();
        // Rates load while the search runs; the task keeps going (and fills the cache) when
        // the listings turn out not to need them.
        let rates = {
            let inner = self.inner.clone();
            let league = used.league.clone();
            tokio::spawn(async move { inner.ninja.rates(&league).await })
        };
        let body = query::to_search_json(&used);
        let mut outcome = match self.search(&used.league, &body, deadline).await {
            Ok(o) => o,
            Err(e @ (TradeError::RateLimited { .. } | TradeError::Network(_) | TradeError::Timeout)) => {
                return Err(e.into());
            }
            Err(e) => {
                if mentions_league(&e) {
                    self.inner.league_hint();
                }
                notes.push(Note::SearchFailed { kind: e.kind(), detail: e.to_string() });
                return Ok(PriceResult {
                    source: PriceSource::Trade,
                    estimate: None,
                    low: None,
                    high: None,
                    total_listed: None,
                    listings: Vec::new(),
                    trade_url: Some(self.inner.client.site_url_for_query(&used.league, &body)),
                    confidence: no_estimate(&notes),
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
            && let Some((wider, desc)) = query::widen_with(&used, cfg.roll_tolerance)
        {
            let wider_body = query::to_search_json(&wider);
            match self.search(&wider.league, &wider_body, deadline).await {
                Ok(o) => {
                    notes.push(Note::Widened { dropped: desc });
                    used = wider;
                    outcome = o;
                }
                Err(e @ (TradeError::RateLimited { .. } | TradeError::Network(_) | TradeError::Timeout)) => {
                    return Err(e.into());
                }
                Err(e) => notes.push(Note::WideningFailed { kind: e.kind(), detail: e.to_string() }),
            }
        }

        let SearchOutcome { search, fetched, age } = outcome;
        let fetched = match fetched {
            Ok(f) => f,
            Err(e @ TradeError::RateLimited { .. }) => return Err(e.into()),
            Err(e) => {
                notes.push(Note::FetchFailed { kind: e.kind(), detail: e.to_string() });
                Vec::new()
            }
        };
        if !fetched.is_empty() {
            notes.extend(partial_match(plan, &used));
        }
        // Rates that are already loaded still give the equivalent and the value in exalted.
        let rates = if needs_rates(&fetched, cfg) || rates.is_finished() {
            rates.await.unwrap_or_else(|e| {
                tracing::warn!("loading exchange rates failed: {e}");
                RateTable::empty()
            })
        } else {
            RateTable::empty()
        };
        let priced = build_listings(&fetched, &rates, cfg, &mut notes);
        let confidence =
            if priced.estimate.is_some() { confidence(&notes, priced.priced) } else { no_estimate(&notes) };

        Ok(PriceResult {
            source: PriceSource::Trade,
            estimate: priced.estimate,
            low: priced.low,
            high: priced.high,
            total_listed: Some(search.total),
            listings: priced.listings,
            trade_url: Some(self.inner.client.site_url(&used.league, &search.id)),
            confidence,
            notes,
            plan: Some(used),
            equivalent: priced.equivalent,
            value_in_exalted: priced.value_in_exalted,
            trend: None,
            data_age_s: age.map(|a| a.as_secs()),
        })
    }

    /// Search + fetch of the first 10 ids (and ids 10–19 when the search matched at least
    /// [`SECOND_FETCH_TOTAL`]), served from memory for identical requests within
    /// [`SEARCH_CACHE_TTL`]. When the first fetch failed, the search response is still cached
    /// and a repeat only redoes the fetch (with the same search id), saving the scarcer search
    /// budget. A failed second fetch only costs its listings. Rate limit waits that would end
    /// after `deadline` are returned as `RateLimited`.
    async fn search(
        &self,
        league: &str,
        body: &serde_json::Value,
        deadline: Instant,
    ) -> Result<SearchOutcome, TradeError> {
        let key = format!("{league}\n{body}");
        let cached = {
            let mut cache = lock(&self.inner.searches);
            cache.retain(|_, c| c.at.elapsed() < SEARCH_CACHE_TTL);
            cache.get(&key).map(|c| (c.at, c.search.clone(), c.fetched.clone()))
        };
        let (at, search) = match cached {
            Some((at, search, Some(fetched))) => {
                return Ok(SearchOutcome { search, fetched: Ok(fetched), age: Some(at.elapsed()) });
            }
            Some((at, search, None)) => (at, search),
            None => {
                let search = self.inner.client.search_within(league, body, time_left(deadline)).await?;
                let at = Instant::now();
                // Cached before the fetch, so a check cut short by the time limit keeps its search.
                let entry = CachedSearch { at, search: search.clone(), fetched: None };
                lock(&self.inner.searches).insert(key.clone(), entry);
                (at, search)
            }
        };
        let client = &self.inner.client;
        let first: Vec<String> = search.result.iter().take(MAX_FETCH_IDS).cloned().collect();
        let mut fetched = if first.is_empty() {
            Ok(Vec::new())
        } else {
            client.fetch_within(&first, &search.id, time_left(deadline)).await
        };
        // The second fetch is optional: it never waits and is skipped once a fetch window is
        // half used, so it does not cost later checks their first fetch.
        if let Ok(listings) = &mut fetched
            && search.total >= SECOND_FETCH_TOTAL
            && client.limiters().has_headroom(RequestKind::Fetch).await
        {
            let second: Vec<String> =
                search.result.iter().skip(MAX_FETCH_IDS).take(MAX_FETCH_IDS).cloned().collect();
            if !second.is_empty() {
                match client.fetch_within(&second, &search.id, Duration::ZERO).await {
                    Ok(more) => listings.extend(more),
                    Err(e) => tracing::warn!("second fetch failed: {e}"),
                }
            }
        }
        {
            let mut cache = lock(&self.inner.searches);
            let entry = CachedSearch { at, search: search.clone(), fetched: fetched.as_ref().ok().cloned() };
            cache.insert(key, entry);
        }
        Ok(SearchOutcome { search, fetched, age: None })
    }
}

impl Inner {
    /// Re-resolve an "auto" league when it is due. The list is downloaded fresh, bypassing the
    /// client's 24 h disk cache. On failure the current league is kept and the refresh is
    /// retried after `LEAGUE_RETRY`.
    async fn refresh_league(self: &Arc<Self>) {
        if read(&self.league).due_in() != Some(Duration::ZERO) {
            return;
        }
        let realm = read(&self.cfg).endpoints.realm.clone();
        let result = match self.client.leagues_fresh().await {
            Ok(list) => league_from_list(&list, &realm),
            Err(e) => Err(e),
        };
        let mut st = write(&self.league);
        if !st.auto {
            return;
        }
        st.checked = Some(Instant::now());
        match result {
            Ok((id, notes)) => {
                if id != st.id {
                    tracing::info!("trade league changed: {} -> {id}", st.id);
                    self.switch_league(&mut st, id);
                    drop(st);
                    self.refresh_ctx();
                    st = write(&self.league);
                }
                st.notes = notes;
            }
            Err(e) => {
                tracing::warn!("cannot refresh trade leagues: {e}; keeping {}", st.id);
                // Due again after LEAGUE_RETRY rather than a full refresh interval.
                let retry_at = st.refresh_every.saturating_sub(LEAGUE_RETRY);
                st.checked = Instant::now().checked_sub(retry_at).or(st.checked);
            }
        }
    }

    /// Make `id` the league in use, remembering the old one for plans made for it.
    fn switch_league(&self, st: &mut LeagueState, id: String) {
        if id == st.id {
            return;
        }
        st.previous.retain(|l| *l != id);
        let old = std::mem::replace(&mut st.id, id.clone());
        st.previous.push(old);
        self.league_tx.send_replace(id);
    }

    /// A search error mentioned the league: possibly an ended league. Re-resolve it soon (at
    /// most once a minute, so a persistent error does not cost a request per check).
    fn league_hint(&self) {
        let mut st = write(&self.league);
        if st.auto && st.checked.is_some_and(|t| t.elapsed() >= LEAGUE_HINT_MIN_AGE) {
            st.checked = None;
            self.league_wake.notify_one();
        }
    }

    /// Download the parser's data tables again in the background and swap them in, unless a
    /// download is running or the last one is younger than [`CTX_REFRESH_MIN`].
    fn refresh_ctx(self: &Arc<Self>) {
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        {
            let mut st = lock(&self.ctx_refresh);
            if st.running || st.last.is_some_and(|t| t.elapsed() < CTX_REFRESH_MIN) {
                return;
            }
            st.running = true;
            st.last = Some(Instant::now());
        }
        let inner = self.clone();
        runtime.spawn(async move {
            let result = async {
                let stats = inner.client.data_fresh(DataKind::Stats).await?;
                let items = inner.client.data_fresh(DataKind::Items).await?;
                ParseContext::from_trade_json(&stats, &items)
            }
            .await;
            match result {
                Ok(ctx) => {
                    *write(&inner.ctx) = Arc::new(ctx);
                    tracing::info!("trade data tables reloaded");
                }
                Err(e) => tracing::warn!("cannot reload trade data tables: {e}"),
            }
            lock(&inner.ctx_refresh).running = false;
        });
    }
}

/// Keeps an "auto" league current: refreshes it whenever it is due, or when woken early.
async fn league_loop(inner: Arc<Inner>) {
    loop {
        let wake = inner.league_wake.notified();
        let due = read(&inner.league).due_in();
        match due {
            Some(d) if d.is_zero() => {}
            Some(d) => {
                tokio::select! {
                    () = tokio::time::sleep(d) => {}
                    () = wake => {}
                }
            }
            None => wake.await,
        }
        inner.refresh_league().await;
    }
}

/// Time until `deadline` (zero once it has passed).
fn time_left(deadline: Instant) -> Duration {
    deadline.saturating_duration_since(Instant::now())
}

/// Text of every explicit or implicit mod line no trade stat matched.
fn unrecognised(item: &Item) -> Vec<String> {
    item.mods
        .iter()
        .filter(|m| matches!(m.source, ModSource::Explicit | ModSource::Implicit) && m.stat_id.is_none())
        .map(|m| m.text.clone())
        .collect()
}

/// Mod matches the search sends as required, and the number of enabled mod filters; None for
/// an "and" group. Clamped like [`query::to_search_json`].
fn required_mods(plan: &QueryPlan) -> Option<(u32, u32)> {
    let enabled = plan.filters.iter().filter(|f| f.enabled && !f.is_property()).count() as u32;
    let required = plan.count_min.filter(|_| enabled > 0)?;
    Some((required.clamp(1, enabled), enabled))
}

/// A note when the requested plan needs fewer mod matches than the default
/// ([`query::default_count`], N−1 of N). It describes the search that ran (`used`, after any
/// widening); widening alone is reported by its own note.
fn partial_match(requested: &QueryPlan, used: &QueryPlan) -> Option<Note> {
    let (required, enabled) = required_mods(requested)?;
    if required >= query::default_count(&requested.filters).unwrap_or(enabled) {
        return None;
    }
    let (required, enabled) = required_mods(used)?;
    Some(Note::PartialMatch { required, enabled })
}

/// Whether converting these listings for display needs exchange rates: always, unless the
/// display currency is fixed and every listing is already in it.
fn needs_rates(fetched: &[FetchResult], cfg: &Config) -> bool {
    let fixed = match display_currency(cfg) {
        "divine" => "divine",
        "chaos" => "chaos",
        "exalted" if cfg.divine_threshold_exalted <= 0.0 => "exalted",
        _ => return !fetched.is_empty(),
    };
    fetched.iter().filter_map(|r| r.listing.price.as_ref()).any(|p| p.currency.trim() != fixed)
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

/// Notes that alone make an estimate unreliable.
fn is_low_reason(note: &Note, priced: usize) -> bool {
    match note {
        Note::FewListings(_) | Note::FewSellers(_) | Note::LowVolume => true,
        Note::PartialRates(n) => *n as f64 > PARTIAL_RATES_SHARE * priced as f64,
        _ => false,
    }
}

/// Notes that make an estimate less certain; two of them make it unreliable.
fn is_medium_reason(note: &Note) -> bool {
    matches!(
        note,
        Note::Widened { .. }
            | Note::PartialMatch { .. }
            | Note::OutliersDropped(_)
            | Note::WideSpread
            | Note::PartialRates(_)
            | Note::Stale { .. }
            | Note::RatesFromLeague { .. }
            | Note::Unrecognised(_)
    )
}

/// Confidence from the notes of a result. `priced` is the number of priced listings (0 for a
/// poe.ninja price). Low: few listings or sellers, low poe.ninja volume, more than
/// [`PARTIAL_RATES_SHARE`] of the listings without a rate, or two medium reasons. Medium: a
/// widened or partial match, dropped outliers, a wide spread, some listings without a rate,
/// old or borrowed data, or unrecognised mods.
pub fn confidence(notes: &[Note], priced: usize) -> Confidence {
    let mut low = 0;
    let mut medium = 0;
    let mut reasons = Vec::new();
    for n in notes {
        if is_low_reason(n, priced) {
            low += 1;
        } else if is_medium_reason(n) {
            medium += 1;
        } else {
            continue;
        }
        reasons.push(n.clone());
    }
    let level = match (low, medium) {
        (0, 0) => ConfidenceLevel::High,
        (0, 1) => ConfidenceLevel::Medium,
        _ => ConfidenceLevel::Low,
    };
    Confidence { level, reasons }
}

/// Confidence of a trade result without an estimate: always low.
fn no_estimate(notes: &[Note]) -> Confidence {
    Confidence { level: ConfidenceLevel::Low, ..confidence(notes, 0) }
}

/// A trade API/HTTP error whose message is about the league (unknown or ended league).
fn mentions_league(e: &TradeError) -> bool {
    match e {
        TradeError::Api { message, .. } => message.to_lowercase().contains("league"),
        TradeError::Http { body, .. } => body.to_lowercase().contains("league"),
        _ => false,
    }
}

/// "auto", "exalted", "divine" or "chaos" from the config; anything else → "auto".
pub fn display_currency(cfg: &Config) -> &'static str {
    match cfg.display_currency.trim().to_ascii_lowercase().as_str() {
        "exalted" => "exalted",
        "divine" => "divine",
        "chaos" => "chaos",
        _ => "auto",
    }
}

/// Currency to show a price in, given its value in exalted and the value of one divine in
/// exalted (both when known). "auto" switches from exalted to divine at one divine; "exalted"
/// switches at `divine_threshold_exalted` (0 = never).
pub fn target_currency(
    cfg: &Config,
    in_exalted: Option<f64>,
    divine_in_exalted: Option<f64>,
) -> &'static str {
    let (Some(value), Some(divine)) = (in_exalted, divine_in_exalted) else {
        return match display_currency(cfg) {
            "auto" => "exalted",
            c => c,
        };
    };
    match display_currency(cfg) {
        "auto" if value >= divine => "divine",
        "exalted" if cfg.divine_threshold_exalted > 0.0 && value >= cfg.divine_threshold_exalted => "divine",
        "auto" | "exalted" => "exalted",
        c => c,
    }
}

/// `price` in the other main currency: exalted for divine, divine for anything else.
fn equivalent(price: &Price, rates: &RateTable) -> Option<Price> {
    let other = if price.currency == "divine" { "exalted" } else { "divine" };
    let amount = rates.convert(price.amount, &price.currency, other)?;
    Some(Price { amount, currency: other.to_string() })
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

/// Robust estimate over the cheapest ≤ 20 prices (non-finite and non-positive prices are
/// ignored; None for an empty input). One pass, no cascading:
///
/// - fewer than [`MIN_OUTLIER_SAMPLE`] prices: nothing is dropped;
/// - otherwise `m` = median of all of them, computed once; the cheapest one (two from
///   [`TWO_OUTLIER_SAMPLE`] prices on, [`MAX_OUTLIERS`]) is dropped when it is below
///   [`OUTLIER_FRACTION`] × `m` and not part of a cluster (the next price is more than
///   [`CLUSTER_FACTOR`] × it); the first price that is kept stops the check;
/// - estimate = median of the rest (the lower middle price for an even count, so the estimate is
///   always a listed price), except with fewer than 3 prices, where it is the cheapest.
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

/// Median of a sorted slice (the lower of the middle two for even lengths; NaN when empty).
fn median(sorted: &[f64]) -> f64 {
    match sorted.len() {
        0 => f64::NAN,
        n => sorted[(n - 1) / 2],
    }
}

/// Whether the middle half of `sorted` prices (lower to upper quartile) spans more than
/// [`WIDE_SPREAD`]. The cheapest and dearest listings alone do not make a wide spread.
fn wide_spread(sorted: &[f64]) -> bool {
    let n = sorted.len();
    n > 0 && sorted[3 * (n - 1) / 4] > WIDE_SPREAD * sorted[(n - 1) / 4]
}

/// Listings and price summary for a fetch result.
#[derive(Debug, Clone, PartialEq)]
pub struct PricedListings {
    pub listings: Vec<Listing>,
    pub estimate: Option<Price>,
    pub low: Option<Price>,
    pub high: Option<Price>,
    /// The estimate in the other main currency.
    pub equivalent: Option<Price>,
    pub value_in_exalted: Option<f64>,
    /// Number of listings with a usable price.
    pub priced: usize,
}

/// Convert fetched listings into the display currency and compute the estimate. Unpriced
/// listings are skipped. Adds user-facing notes (outliers, unknown currencies, few listings or
/// sellers, wide spread, old or borrowed rates).
pub fn build_listings(
    fetched: &[FetchResult],
    rates: &ninja::RateTable,
    cfg: &Config,
    notes: &mut Vec<Note>,
) -> PricedListings {
    // A listed price is for the whole stack; compare per-unit prices.
    let mut stacked = false;
    let raw: Vec<Listing> = fetched
        .iter()
        .filter_map(|r| {
            let p = r.listing.price.as_ref()?;
            let currency = p.currency.trim();
            let stack = r.item.get("stackSize").and_then(|v| v.as_u64()).filter(|n| *n > 1);
            stacked |= stack.is_some();
            let amount = p.amount / stack.unwrap_or(1) as f64;
            if !(amount.is_finite() && amount > 0.0 && !currency.is_empty()) {
                return None;
            }
            let account = r.listing.account.as_ref();
            // Captured listings of online sellers have `online: {"league": ...}`; what the trade
            // site sends for offline or AFK sellers has not been captured.
            let online = account.and_then(|a| a.online.as_ref()).is_some_and(serde_json::Value::is_object);
            Some(Listing {
                price: Price { amount, currency: currency.to_string() },
                normalized: None,
                indexed: r.listing.indexed.clone(),
                account: account.map(|a| a.name.clone()).unwrap_or_default(),
                seller_online: online.then_some(OnlineState::Online),
                negotiable: false,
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
    let priced = raw.len();
    if raw.is_empty() {
        return PricedListings {
            listings: Vec::new(),
            estimate: None,
            low: None,
            high: None,
            equivalent: None,
            value_in_exalted: None,
            priced,
        };
    }

    let in_exalted: Vec<f64> =
        raw.iter().filter_map(|l| rates.convert(l.price.amount, &l.price.currency, "exalted")).collect();
    let divine = rates.convert(1.0, "divine", "exalted");
    let mut target = target_currency(cfg, estimate(&in_exalted).map(|e| e.median), divine).to_string();

    let mut normalized: Vec<Option<f64>> =
        raw.iter().map(|l| rates.convert(l.price.amount, &l.price.currency, &target)).collect();
    if normalized.iter().all(Option::is_none) {
        // No rates at all: if every listing uses one currency, summarize in that currency.
        let first = &raw[0].price.currency;
        if raw.iter().all(|l| &l.price.currency == first) {
            target = first.clone();
            normalized = raw.iter().map(|l| Some(l.price.amount)).collect();
            notes.push(Note::NoRates { currency: target.to_string() });
        }
    }
    let unconverted = normalized.iter().filter(|n| n.is_none()).count();
    if unconverted > 0 {
        notes.push(Note::PartialRates(unconverted as u32));
    }
    let converted = raw.iter().zip(&normalized).any(|(l, n)| n.is_some() && l.price.currency != target);
    if converted {
        if let Some(league) = rates.other_league() {
            notes.push(Note::RatesFromLeague { league: league.to_string() });
        } else if let Some(age) = rates.age().filter(|a| *a > ninja::CACHE_TTL) {
            notes.push(Note::Stale { age_s: age.as_secs() });
        }
    }

    let mut listings: Vec<Listing> = raw
        .into_iter()
        .zip(&normalized)
        .map(|(l, n)| Listing { normalized: n.map(|amount| Price { amount, currency: target.clone() }), ..l })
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
        let used = &listings[e.dropped..e.dropped + e.used];
        let sellers: HashSet<&str> =
            used.iter().map(|l| l.account.as_str()).filter(|a| !a.is_empty()).collect();
        if !sellers.is_empty() && sellers.len() < e.used && sellers.len() < FEW_LISTINGS {
            notes.push(Note::FewSellers(sellers.len() as u32));
        }
        let prices: Vec<f64> = used.iter().filter_map(|l| l.normalized.as_ref().map(|p| p.amount)).collect();
        if wide_spread(&prices) {
            notes.push(Note::WideSpread);
        }
    }
    let price = |amount: f64| Price { amount, currency: target.clone() };
    let estimate = est.as_ref().map(|e| price(e.median));
    PricedListings {
        listings,
        equivalent: estimate.as_ref().and_then(|p| equivalent(p, rates)),
        value_in_exalted: estimate.as_ref().and_then(|p| rates.convert(p.amount, &p.currency, "exalted")),
        estimate,
        low: est.as_ref().map(|e| price(e.low)),
        high: est.as_ref().map(|e| price(e.high)),
        priced,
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
        assert_eq!(display_currency(&cfg), "auto");
        cfg.display_currency = "Divine".into();
        assert_eq!(display_currency(&cfg), "divine");
        cfg.display_currency = "chaos".into();
        assert_eq!(display_currency(&cfg), "chaos");
        cfg.display_currency = "mirror".into();
        assert_eq!(display_currency(&cfg), "auto");
    }

    #[test]
    fn target_currency_switches_to_divine() {
        let mut cfg = Config::default();
        let div = Some(400.0);
        assert_eq!(target_currency(&cfg, Some(399.0), div), "exalted");
        assert_eq!(target_currency(&cfg, Some(400.0), div), "divine");
        assert_eq!(target_currency(&cfg, Some(900.0), None), "exalted");
        cfg.display_currency = "exalted".into();
        assert_eq!(target_currency(&cfg, Some(900.0), div), "exalted");
        cfg.divine_threshold_exalted = 200.0;
        assert_eq!(target_currency(&cfg, Some(199.0), div), "exalted");
        assert_eq!(target_currency(&cfg, Some(200.0), div), "divine");
        cfg.display_currency = "chaos".into();
        assert_eq!(target_currency(&cfg, Some(900.0), div), "chaos");
    }

    #[test]
    fn confidence_rules() {
        let level = |notes: &[Note], priced| confidence(notes, priced).level;
        assert_eq!(level(&[Note::PerUnit], 10), ConfidenceLevel::High);
        assert_eq!(level(&[Note::FewListings(3)], 3), ConfidenceLevel::Low);
        assert_eq!(level(&[Note::FewSellers(2)], 10), ConfidenceLevel::Low);
        assert_eq!(level(&[Note::WideSpread], 10), ConfidenceLevel::Medium);
        assert_eq!(level(&[Note::PartialRates(3)], 10), ConfidenceLevel::Medium);
        assert_eq!(level(&[Note::PartialRates(4)], 10), ConfidenceLevel::Low);
        assert_eq!(level(&[Note::WideSpread, Note::OutliersDropped(1)], 10), ConfidenceLevel::Low);
        let c = confidence(&[Note::PerUnit, Note::LowVolume], 0);
        assert_eq!(c.reasons, vec![Note::LowVolume]);
    }

    #[test]
    fn wide_spread_looks_at_the_middle_half() {
        assert!(!wide_spread(&[]));
        assert!(!wide_spread(&[1.0, 100.0]));
        assert!(!wide_spread(&[1.0, 10.0, 11.0, 12.0, 100.0]));
        assert!(wide_spread(&[1.0, 2.0, 7.0, 8.0, 9.0]));
        assert!(!wide_spread(&[1.0, 2.0, 6.0, 6.0, 9.0]));
    }

    #[test]
    fn no_estimate_is_low_confidence() {
        let c = no_estimate(&[Note::PerUnit]);
        assert_eq!((c.level, c.reasons), (ConfidenceLevel::Low, vec![]));
        let c = no_estimate(&[Note::WideSpread]);
        assert_eq!((c.level, c.reasons), (ConfidenceLevel::Low, vec![Note::WideSpread]));
    }

    #[test]
    fn median_and_amount_format() {
        assert_eq!(median(&[1.0]), 1.0);
        assert_eq!(median(&[1.0, 3.0]), 1.0);
        assert_eq!(median(&[1.0, 2.0, 3.0, 4.0]), 2.0);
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
