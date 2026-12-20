//! poe.ninja PoE2 exchange overview cache and currency conversion rates.
//!
//! Endpoint (verified live 2026-12-14, see tests/data/ninja_exchange_currency.json and
//! src/pricing/testdata/ninja_exchange_uncutgems.json):
//! `GET {ninja_api}/exchange/current/overview?league={league}&type={type}` →
//! `{"core":{"primary":"divine","rates":{"exalted":150.6,"chaos":26.26},...},
//!   "lines":[{"id","primaryValue","volumePrimaryValue",...}],"items":[{"id","name","category"}]}`.
//! `primaryValue` is the price of one unit in `core.primary`; `core.rates[x]` is how many `x`
//! one primary unit is worth.
//!
//! Types: every static-data group name was probed once on 2026-12-14 (league "Conquerors of
//! Wraeclast", 16 sequential requests, ~1 s apart). See [`VERIFIED_TYPES`] / [`EMPTY_TYPES`].
//! A second probe the same day found two types that are not static group names: `SoulCores`
//! (52 lines: soul cores and theses, static group `Vaal`, plus "Raven-Touched Shard" from
//! `Ritual`; see src/pricing/testdata/ninja_exchange_soulcores.json) and `Idols` (33 lines:
//! animal idols from `Ritual`, "Carved ..." from `Expedition`; testdata/ninja_exchange_idols.json).
//! (Omens, Tablets, Talismans and Catalysts answered 200 with no lines.)
//!
//! Ids: poe.ninja item ids are the trade `data/static` ids ("exalted", "divine", "chaos",
//! "regal", "alch", ...). Checked on the captured data: every one of the 37 poe.ninja
//! `Currency`-category items has the same id as the trade static entry with the same name, and
//! the same holds for every other type that has a static group. [`RateTable`] still builds a
//! trade-id → poe.ninja-id alias map from names (static text == poe.ninja name) so a future
//! divergence is handled from data.
//!
//! Caching: one overview per (league, type), kept in memory and on disk
//! (`{cache_dir}/ninja_{league}_{type}.json`) for 1 h. A caller only waits for a download when
//! there is no usable copy (none, or one older than [`MAX_PRICE_AGE`]); an expired copy is
//! returned at once and refreshed in the background. Each (league, type) has its own lock, so
//! one slow download never holds up another type, and concurrent callers share one request.
//! Downloads run in their own task, so a caller that gives up does not lose the result. After
//! a failure the download is retried with a backoff: 60 s, doubling per consecutive failure,
//! at most 10 min (never more than the TTL). Item prices older than [`MAX_PRICE_AGE`] are not
//! used.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::model::{Item, Rarity, Trend};

/// poe.ninja exchange types that returned data on 2026-12-14.
pub const VERIFIED_TYPES: &[&str] = &[
    "Currency",
    "Fragments",
    "Runes",
    "Essences",
    "Expedition",
    "Delirium",
    "Breach",
    "Ritual",
    "Abyss",
    "UncutGems",
    "LineageSupportGems",
    "Verisium",
    "Forgemarks",
    "SoulCores",
    "Idols",
];

/// Types that answered 200 with no lines on 2026-12-14 (Vaal items are listed under
/// `Currency`). Never requested.
pub const EMPTY_TYPES: &[&str] = &["Waystones", "Misc", "Vaal"];

/// Overview cache lifetime: a successful download is not repeated before it expires.
pub const CACHE_TTL: Duration = Duration::from_secs(3600);
/// Wait after the first failed download; doubles per consecutive failure.
pub const RETRY_BACKOFF: Duration = Duration::from_secs(60);
/// Longest wait between retries after failures.
pub const MAX_RETRY_BACKOFF: Duration = Duration::from_secs(600);

/// Per-request timeout.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// Lines whose daily volume (in primary currency) is below this get a "low volume" note.
pub const LOW_VOLUME_PRIMARY: f64 = 1.0;
/// Item prices from a copy older than this are ignored (exchange rates are still used).
pub const MAX_PRICE_AGE: Duration = Duration::from_secs(48 * 3600);

/// poe.ninja types to try, in order, for an item from trade static group `group`.
///
/// Derived from the 2026-12-14 probes by locating every poe.ninja item in the static data:
/// static `Vaal` items (soul cores, theses) are served under `SoulCores` (and some under
/// `Currency`); some static `Ritual` and `Delirium` items under `Fragments`; animal idols
/// (static `Ritual`) under `Idols`, "Raven-Touched Shard" (`Ritual`) under `SoulCores`; some
/// static `Expedition` items under `Runes`, `Ritual` and `Idols` ("Carved ...").
pub fn types_for_group(group: &str) -> &'static [&'static str] {
    match group {
        "Currency" => &["Currency"],
        "Vaal" => &["SoulCores", "Currency"],
        "Fragments" => &["Fragments"],
        "Ritual" => &["Ritual", "Fragments", "Idols", "SoulCores"],
        "Delirium" => &["Delirium", "Fragments"],
        "Expedition" => &["Expedition", "Runes", "Ritual", "Idols"],
        "SoulCores" => &["SoulCores"],
        "Idols" => &["Idols"],
        "Runes" => &["Runes"],
        "Essences" => &["Essences"],
        "Breach" => &["Breach"],
        "Abyss" => &["Abyss"],
        "UncutGems" => &["UncutGems"],
        "LineageSupportGems" => &["LineageSupportGems"],
        "Verisium" => &["Verisium"],
        "Forgemarks" => &["Forgemarks"],
        _ => &[],
    }
}

// ---------------------------------------------------------------------------------------------
// Response types

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Overview {
    pub core: Core,
    #[serde(default)]
    pub lines: Vec<Line>,
    #[serde(default)]
    pub items: Vec<NinjaItem>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Core {
    /// Currency every `primaryValue` is expressed in, e.g. "divine".
    pub primary: String,
    #[serde(default)]
    pub secondary: Option<String>,
    /// Units of the key currency per one primary unit, e.g. {"exalted": 150.6}.
    #[serde(default)]
    pub rates: HashMap<String, f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Line {
    pub id: String,
    #[serde(rename = "primaryValue", default)]
    pub primary_value: Option<f64>,
    #[serde(rename = "volumePrimaryValue", default)]
    pub volume_primary_value: Option<f64>,
    #[serde(default)]
    pub sparkline: Option<Sparkline>,
}

/// Price history of a line over the last 7 days.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Sparkline {
    /// Change over the period, in percent.
    #[serde(rename = "totalChange", default)]
    pub total_change: Option<f64>,
    /// Change since the first day with data, in percent, one point per day; null before it.
    #[serde(default)]
    pub data: Vec<Option<f64>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NinjaItem {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub category: Option<String>,
}

impl Overview {
    pub fn from_json(body: &str) -> Result<Self, String> {
        let ov: Overview = serde_json::from_str(body).map_err(|e| e.to_string())?;
        if ov.core.primary.trim().is_empty() {
            return Err("core.primary is empty".into());
        }
        Ok(ov)
    }

    /// Item with this exact name (case-insensitive) that has a usable price line.
    pub fn find(&self, name: &str) -> Option<(&NinjaItem, &Line)> {
        let wanted = name.trim().to_lowercase();
        if wanted.is_empty() {
            return None;
        }
        self.items.iter().filter(|i| i.name.trim().to_lowercase() == wanted).find_map(|item| {
            self.lines
                .iter()
                .find(|l| l.id == item.id && l.primary_value.is_some_and(valid_value))
                .map(|line| (item, line))
        })
    }
}

fn valid_value(v: f64) -> bool {
    v.is_finite() && v > 0.0
}

// ---------------------------------------------------------------------------------------------
// Conversion

/// Value of currencies in one common unit (poe.ninja's primary currency).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RateTable {
    primary: Option<String>,
    /// poe.ninja id → value of one unit in `primary`.
    values: HashMap<String, f64>,
    /// trade currency id → poe.ninja id, only where they differ.
    aliases: HashMap<String, String>,
    /// When the overview was downloaded (None: unknown, e.g. built in a test).
    fetched_at: Option<SystemTime>,
    /// Set when the rates belong to another league than the one asked for.
    other_league: Option<String>,
}

impl RateTable {
    pub fn empty() -> Self {
        Self::default()
    }

    /// Rates from one overview: `core.rates` (headline rates), then every line's
    /// `primaryValue`, plus the primary currency itself (= 1).
    pub fn from_overview(ov: &Overview) -> Self {
        let mut t = Self { primary: Some(ov.core.primary.clone()), ..Self::default() };
        t.values.insert(ov.core.primary.clone(), 1.0);
        for (id, per_primary) in &ov.core.rates {
            if valid_value(*per_primary) && *id != ov.core.primary {
                t.values.insert(id.clone(), 1.0 / per_primary);
            }
        }
        for line in &ov.lines {
            if let Some(v) = line.primary_value.filter(|v| valid_value(*v)) {
                t.values.entry(line.id.clone()).or_insert(v);
            }
        }
        t
    }

    /// Add a trade-id → poe.ninja-id alias for every trade static currency whose text equals a
    /// poe.ninja item name but whose id differs. `trade_currency` is `(trade id, text)`.
    pub fn add_aliases(&mut self, trade_currency: &[(String, String)], ov: &Overview) {
        let by_name: HashMap<String, &str> =
            ov.items.iter().map(|i| (i.name.trim().to_lowercase(), i.id.as_str())).collect();
        for (trade_id, text) in trade_currency {
            if let Some(ninja_id) = by_name.get(&text.trim().to_lowercase())
                && *ninja_id != trade_id
            {
                self.aliases.insert(trade_id.clone(), (*ninja_id).to_string());
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }

    pub fn primary(&self) -> Option<&str> {
        self.primary.as_deref()
    }

    /// Age of the rates, when known.
    pub fn age(&self) -> Option<Duration> {
        SystemTime::now().duration_since(self.fetched_at?).ok()
    }

    /// The league these rates were taken from, when it is not the one asked for.
    pub fn other_league(&self) -> Option<&str> {
        self.other_league.as_deref()
    }

    /// Value of one unit of trade/poe.ninja currency `id` in the primary currency.
    pub fn value_in_primary(&self, id: &str) -> Option<f64> {
        let id = self.aliases.get(id).map_or(id, String::as_str);
        self.values.get(id).copied()
    }

    /// Convert `amount` of `from` into `to`. Same currency always converts (no table needed).
    pub fn convert(&self, amount: f64, from: &str, to: &str) -> Option<f64> {
        if from == to {
            return Some(amount);
        }
        let f = self.value_in_primary(from)?;
        let t = self.value_in_primary(to)?;
        let out = amount * f / t;
        out.is_finite().then_some(out)
    }
}

// ---------------------------------------------------------------------------------------------
// Trade static data (names → group), used to pick which poe.ninja type to load.

#[derive(Debug, Clone, Default)]
pub struct StaticData {
    /// Lowercased entry text → (group id, entry id).
    by_name: HashMap<String, (String, String)>,
    /// `(id, text)` of the static "Currency" group.
    currency: Vec<(String, String)>,
}

#[derive(Deserialize)]
struct StaticJson {
    result: Vec<StaticGroupJson>,
}

#[derive(Deserialize)]
struct StaticGroupJson {
    id: String,
    #[serde(default)]
    entries: Vec<StaticEntryJson>,
}

#[derive(Deserialize)]
struct StaticEntryJson {
    id: String,
    #[serde(default)]
    text: String,
}

impl StaticData {
    /// Build from the raw JSON of `/api/trade2/data/static`. Separator entries ("sep") skipped.
    pub fn from_trade_json(json: &str) -> anyhow::Result<Self> {
        let parsed: StaticJson = serde_json::from_str(json)?;
        let mut out = Self::default();
        for group in parsed.result {
            for e in group.entries {
                let text = e.text.trim();
                if e.id == "sep" || text.is_empty() {
                    continue;
                }
                out.by_name.entry(text.to_lowercase()).or_insert_with(|| (group.id.clone(), e.id.clone()));
                if group.id == "Currency" {
                    out.currency.push((e.id.clone(), text.to_string()));
                }
            }
        }
        Ok(out)
    }

    /// Static group id of an item name ("Exalted Orb" → "Currency").
    pub fn group_of(&self, name: &str) -> Option<&str> {
        self.by_name.get(&name.trim().to_lowercase()).map(|(g, _)| g.as_str())
    }

    /// Trade static id of an item name ("Exalted Orb" → "exalted").
    pub fn id_of(&self, name: &str) -> Option<&str> {
        self.by_name.get(&name.trim().to_lowercase()).map(|(_, id)| id.as_str())
    }

    pub fn currency(&self) -> &[(String, String)] {
        &self.currency
    }
}

// ---------------------------------------------------------------------------------------------
// Lookup result

/// A poe.ninja price for one item.
#[derive(Debug, Clone, PartialEq)]
pub struct NinjaPrice {
    pub id: String,
    pub name: String,
    /// poe.ninja type it was found in.
    pub ninja_type: String,
    /// Price of one unit in `rates.primary()`.
    pub value_in_primary: f64,
    pub volume_in_primary: Option<f64>,
    pub sparkline: Option<Sparkline>,
    /// Rates from the same overview (enough to express the price in exalted/divine/chaos).
    pub rates: RateTable,
    /// When the overview was downloaded.
    pub fetched_at: SystemTime,
}

impl NinjaPrice {
    /// Price of one unit in `currency`, when the overview has a rate for it.
    pub fn value_in(&self, currency: &str) -> Option<f64> {
        let primary = self.rates.primary()?;
        self.rates.convert(self.value_in_primary, primary, currency)
    }

    pub fn low_volume(&self) -> bool {
        self.volume_in_primary.is_some_and(|v| v < LOW_VOLUME_PRIMARY)
    }

    /// Age of the overview the price comes from.
    pub fn age(&self) -> Duration {
        SystemTime::now().duration_since(self.fetched_at).unwrap_or_default()
    }

    /// The 7-day trend, with the volume expressed in `currency` (None when there is no
    /// sparkline).
    pub fn trend(&self, currency: &str) -> Option<Trend> {
        let s = self.sparkline.as_ref()?;
        let change_pct = s.total_change.or_else(|| s.data.iter().rev().flatten().next().copied())?;
        let primary = self.rates.primary()?;
        let volume = self.volume_in_primary.and_then(|v| self.rates.convert(v, primary, currency));
        Some(Trend { change_pct, points: s.data.clone(), volume })
    }
}

// ---------------------------------------------------------------------------------------------
// Cache

#[derive(Default)]
struct Slot {
    data: Option<Fetched>,
    last_attempt: Option<SystemTime>,
    /// Consecutive failed downloads (0 after a success).
    failures: u32,
    disk_checked: bool,
    /// A background refresh is running.
    refreshing: bool,
}

/// An overview and when it was downloaded.
#[derive(Debug, Clone)]
pub struct Fetched {
    pub overview: Arc<Overview>,
    pub at: SystemTime,
}

impl Fetched {
    pub fn age(&self) -> Duration {
        SystemTime::now().duration_since(self.at).unwrap_or_default()
    }
}

/// On-disk envelope; league/type are checked on read.
#[derive(Serialize, Deserialize)]
struct DiskEntry {
    league: String,
    #[serde(rename = "type")]
    kind: String,
    /// Unix seconds of the successful download.
    fetched_at: u64,
    body: serde_json::Value,
}

/// What a background refresh needs: the HTTP side and the disk cache.
struct Downloader {
    http: reqwest::Client,
    base: String,
    cache_dir: PathBuf,
}

type SlotRef = Arc<tokio::sync::Mutex<Slot>>;

pub struct NinjaCache {
    downloader: Arc<Downloader>,
    ttl: Duration,
    retry_backoff: Duration,
    static_data: Option<StaticData>,
    /// One lock per (league, type), held across that key's download when there is no copy
    /// yet: a second caller for the same key waits and then sees the first caller's result.
    slots: std::sync::Mutex<HashMap<(String, String), SlotRef>>,
}

impl NinjaCache {
    /// Uses `cfg.endpoints.ninja_api` and `cfg.user_agent()`. `static_data` (trade
    /// `data/static`) decides which type an item lives in; without it only `Currency` is tried
    /// for currency items.
    pub fn new(cfg: &Config, cache_dir: PathBuf, static_data: Option<StaticData>) -> anyhow::Result<Self> {
        let ua: String = cfg.user_agent().chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let http = reqwest::Client::builder().user_agent(ua).gzip(true).timeout(REQUEST_TIMEOUT).build()?;
        let base = cfg.endpoints.ninja_api.trim_end_matches('/').to_string();
        Ok(Self {
            downloader: Arc::new(Downloader { http, base, cache_dir }),
            ttl: CACHE_TTL,
            retry_backoff: RETRY_BACKOFF,
            static_data,
            slots: std::sync::Mutex::new(HashMap::new()),
        })
    }

    /// Override the 1 h lifetime (tests).
    pub fn with_ttl(mut self, ttl: Duration) -> Self {
        self.ttl = ttl;
        self
    }

    /// Override the 60 s base retry backoff after a failure (tests).
    pub fn with_retry_backoff(mut self, base: Duration) -> Self {
        self.retry_backoff = base;
        self
    }

    /// How long a downloaded overview is fresh.
    pub fn ttl(&self) -> Duration {
        self.ttl
    }

    /// Wait before retrying after `failures` consecutive failures: base * 2^(failures-1),
    /// at most [`MAX_RETRY_BACKOFF`] and never more than the TTL.
    fn backoff(&self, failures: u32) -> Duration {
        let factor = 1u32 << failures.saturating_sub(1).min(16);
        self.retry_backoff.saturating_mul(factor).min(MAX_RETRY_BACKOFF).min(self.ttl)
    }

    pub fn static_data(&self) -> Option<&StaticData> {
        self.static_data.as_ref()
    }

    /// Disk cache file for (league, type).
    pub fn cache_path(&self, league: &str, kind: &str) -> PathBuf {
        self.downloader.cache_path(league, kind)
    }

    /// poe.ninja types that may contain `item`, in the order they are tried. Empty for
    /// magic/rare/unique items and for items the static data does not list (except support
    /// gems, which may be lineage gems).
    pub fn candidate_types(&self, item: &Item) -> Vec<&'static str> {
        self.candidates(item).0
    }

    /// True when poe.ninja is expected to list `item` (it is in a static group poe.ninja
    /// covers, or is stackable currency when there is no static data). False for the
    /// speculative lineage-gem lookup of support gems the static data does not list, so a
    /// miss there is not worth a note.
    pub fn expects_price(&self, item: &Item) -> bool {
        self.candidates(item).1
    }

    /// (types to try, whether a price is expected).
    fn candidates(&self, item: &Item) -> (Vec<&'static str>, bool) {
        if !matches!(item.rarity, Rarity::Currency | Rarity::Gem | Rarity::Normal | Rarity::Other) {
            return (Vec::new(), false);
        }
        let name = item.base_type.trim();
        if name.is_empty() {
            return (Vec::new(), false);
        }
        match &self.static_data {
            Some(sd) => {
                if let Some(group) = sd.group_of(name) {
                    let types = types_for_group(group).to_vec();
                    let expected = !types.is_empty();
                    return (types, expected);
                }
                if item.rarity == Rarity::Gem && item.item_class == "Support Gems" {
                    return (vec!["LineageSupportGems"], false);
                }
                (Vec::new(), false)
            }
            // Without static data only stackable currency is attempted.
            None if item.rarity == Rarity::Currency && item.item_class == "Stackable Currency" => {
                (vec!["Currency"], true)
            }
            None => (Vec::new(), false),
        }
    }

    /// Price `item` from poe.ninja (exact name match on `base_type`, case-insensitive), or
    /// None when poe.ninja does not list it, is unavailable, or the only copy is older than
    /// [`MAX_PRICE_AGE`].
    pub async fn lookup(&self, league: &str, item: &Item) -> Option<NinjaPrice> {
        let name = item.base_type.trim();
        let usable = |f: &Fetched| f.age() <= MAX_PRICE_AGE;
        let candidates = self.candidate_types(item);
        for kind in &candidates {
            if let Some(f) = self.overview(league, kind).await.filter(usable)
                && let Some(p) = price_from(&f, kind, name)
            {
                return Some(p);
            }
        }
        // Anything already loaded for this league (no requests).
        if !candidates.is_empty() || item.rarity == Rarity::Currency {
            for (kind, f) in self.loaded(league).await {
                if usable(&f)
                    && let Some(p) = price_from(&f, &kind, name)
                {
                    return Some(p);
                }
            }
        }
        None
    }

    /// Conversion rates for `league` from the `Currency` overview. Falls back to the core rates
    /// of any loaded overview of the league, then to the newest `Currency` copy on disk of
    /// another league (at most [`MAX_PRICE_AGE`] old, see [`RateTable::other_league`]); empty
    /// when nothing is available.
    pub async fn rates(&self, league: &str) -> RateTable {
        if let Some(f) = self.overview(league, "Currency").await {
            let mut t = RateTable::from_overview(&f.overview);
            t.fetched_at = Some(f.at);
            if let Some(sd) = &self.static_data {
                t.add_aliases(sd.currency(), &f.overview);
            }
            return t;
        }
        for (_, f) in self.loaded(league).await {
            let mut t = RateTable::from_overview(&core_only(&f.overview));
            if t.values.len() > 1 {
                t.fetched_at = Some(f.at);
                return t;
            }
        }
        if let Some((other, f)) = self.downloader.newest_other_league(league, "Currency").await
            && f.age() <= MAX_PRICE_AGE
        {
            let mut t = RateTable::from_overview(&f.overview);
            t.fetched_at = Some(f.at);
            t.other_league = Some(other);
            if let Some(sd) = &self.static_data {
                t.add_aliases(sd.currency(), &f.overview);
            }
            return t;
        }
        RateTable::empty()
    }

    /// Overviews already in memory for `league`, by type name (no requests, no waiting on
    /// downloads in progress).
    async fn loaded(&self, league: &str) -> Vec<(String, Fetched)> {
        let mut keys: Vec<((String, String), SlotRef)> = {
            let slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            slots.iter().filter(|((l, _), _)| l == league).map(|(k, v)| (k.clone(), v.clone())).collect()
        };
        keys.sort_by(|a, b| a.0.cmp(&b.0));
        let mut out = Vec::new();
        for ((_, kind), slot) in keys {
            if let Ok(st) = slot.try_lock()
                && let Some(f) = &st.data
            {
                out.push((kind, f.clone()));
            }
        }
        out
    }

    fn slot(&self, league: &str, kind: &str) -> SlotRef {
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        slots.entry((league.to_string(), kind.to_string())).or_default().clone()
    }

    /// The overview for (league, type). A fresh copy (memory or disk) is returned as is. An
    /// expired copy up to [`MAX_PRICE_AGE`] old is returned at once and a background refresh is
    /// started (unless one is running or a failure backoff is pending). Without such a copy the
    /// caller waits for one download (after a failure only once the backoff has passed) and
    /// gets the older copy, if any, when it fails.
    pub async fn overview(&self, league: &str, kind: &str) -> Option<Fetched> {
        let slot = self.slot(league, kind);
        let mut st = slot.clone().lock_owned().await;
        if !st.disk_checked {
            st.disk_checked = true;
            st.data = self.downloader.read_disk(league, kind).await;
        }
        let now = SystemTime::now();
        if let Some(f) = &st.data
            && is_fresh(f.at, now, self.ttl)
        {
            return Some(f.clone());
        }
        let backing_off =
            st.failures > 0 && st.last_attempt.is_some_and(|t| is_fresh(t, now, self.backoff(st.failures)));
        if backing_off || st.refreshing {
            return st.data.clone();
        }
        st.last_attempt = Some(now);
        let (downloader, league, kind) = (self.downloader.clone(), league.to_string(), kind.to_string());
        if let Some(stale) = st.data.clone().filter(|f| f.age() <= MAX_PRICE_AGE) {
            st.refreshing = true;
            drop(st);
            tokio::spawn(async move {
                let result = downloader.download(&league, &kind).await;
                let mut st = slot.lock().await;
                st.refreshing = false;
                downloader.store(&mut st, &league, &kind, result, now).await;
            });
            return Some(stale);
        }
        // The task keeps the slot locked, so other callers wait for it.
        let download = tokio::spawn(async move {
            let result = downloader.download(&league, &kind).await;
            downloader.store(&mut st, &league, &kind, result, now).await;
            st.data.clone()
        });
        download.await.unwrap_or_else(|e| {
            tracing::warn!("poe.ninja download task failed: {e}");
            None
        })
    }
}

impl Downloader {
    fn cache_path(&self, league: &str, kind: &str) -> PathBuf {
        self.cache_dir.join(format!("ninja_{}_{}.json", file_part(league), file_part(kind)))
    }

    /// Record a download result in its slot (and on disk after a success).
    async fn store(
        &self,
        st: &mut Slot,
        league: &str,
        kind: &str,
        result: Result<(Overview, serde_json::Value), String>,
        at: SystemTime,
    ) {
        match result {
            Ok((ov, body)) => {
                st.failures = 0;
                st.data = Some(Fetched { overview: Arc::new(ov), at });
                self.write_disk(league, kind, body, at).await;
            }
            Err(e) => {
                st.failures = st.failures.saturating_add(1);
                if st.data.is_some() {
                    tracing::warn!("poe.ninja {kind} refresh failed ({e}); using the old copy");
                } else {
                    tracing::warn!("poe.ninja {kind} unavailable: {e}");
                }
            }
        }
    }

    /// One overview download. Errors are short texts; a response body only goes to the log.
    async fn download(&self, league: &str, kind: &str) -> Result<(Overview, serde_json::Value), String> {
        let url = format!(
            "{}/exchange/current/overview?league={}&type={}",
            self.base,
            urlencoding::encode(league),
            urlencoding::encode(kind)
        );
        let resp = self.http.get(&url).send().await.map_err(request_error)?;
        let status = resp.status();
        let body = resp.text().await.map_err(request_error)?;
        if crate::trade::is_html(&body) {
            tracing::debug!("poe.ninja {kind}: HTTP {status} with a web page: {}", head(&body));
            return Err(format!("web page instead of data (HTTP {})", status.as_u16()));
        }
        if !status.is_success() {
            tracing::debug!("poe.ninja {kind}: HTTP {status}: {}", head(&body));
            return Err(format!("HTTP {}", status.as_u16()));
        }
        let ov = Overview::from_json(&body)?;
        let value: serde_json::Value = serde_json::from_str(&body).map_err(|e| e.to_string())?;
        Ok((ov, value))
    }

    async fn read_disk(&self, league: &str, kind: &str) -> Option<Fetched> {
        let path = self.cache_path(league, kind);
        let text = tokio::fs::read_to_string(&path).await.ok()?;
        let entry = match serde_json::from_str::<DiskEntry>(&text) {
            Ok(e) => e,
            Err(e) => {
                tracing::warn!("ignoring corrupt poe.ninja cache {}: {e}", path.display());
                return None;
            }
        };
        if entry.league != league || entry.kind != kind {
            return None;
        }
        entry.into_fetched()
    }

    /// The most recently downloaded `kind` overview on disk for a league other than `league`.
    async fn newest_other_league(&self, league: &str, kind: &str) -> Option<(String, Fetched)> {
        let suffix = format!("_{}.json", file_part(kind));
        let mut dir = tokio::fs::read_dir(&self.cache_dir).await.ok()?;
        let mut best: Option<(String, Fetched)> = None;
        while let Ok(Some(e)) = dir.next_entry().await {
            let name = e.file_name();
            let Some(name) = name.to_str() else { continue };
            if !name.starts_with("ninja_") || !name.ends_with(&suffix) {
                continue;
            }
            let Ok(text) = tokio::fs::read_to_string(e.path()).await else { continue };
            let Ok(entry) = serde_json::from_str::<DiskEntry>(&text) else { continue };
            if entry.league == league || entry.kind != kind {
                continue;
            }
            let other = entry.league.clone();
            if let Some(f) = entry.into_fetched()
                && best.as_ref().is_none_or(|(_, b)| f.at > b.at)
            {
                best = Some((other, f));
            }
        }
        best
    }

    async fn write_disk(&self, league: &str, kind: &str, body: serde_json::Value, at: SystemTime) {
        let entry = DiskEntry {
            league: league.to_string(),
            kind: kind.to_string(),
            fetched_at: at.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
            body,
        };
        let path = self.cache_path(league, kind);
        let data = match serde_json::to_vec(&entry) {
            Ok(d) => d,
            Err(e) => {
                tracing::warn!("cannot serialize poe.ninja cache: {e}");
                return;
            }
        };
        if let Err(e) = write_atomic(&path, &data).await {
            tracing::warn!("cannot write poe.ninja cache {}: {e}", path.display());
        }
    }
}

impl DiskEntry {
    fn into_fetched(self) -> Option<Fetched> {
        let ov: Overview = serde_json::from_value(self.body).ok()?;
        if ov.core.primary.trim().is_empty() {
            return None;
        }
        Some(Fetched { overview: Arc::new(ov), at: UNIX_EPOCH + Duration::from_secs(self.fetched_at) })
    }
}

/// The overview's core rates without its lines.
fn core_only(ov: &Overview) -> Overview {
    Overview { core: ov.core.clone(), lines: Vec::new(), items: Vec::new() }
}

fn price_from(f: &Fetched, kind: &str, name: &str) -> Option<NinjaPrice> {
    let (item, line) = f.overview.find(name)?;
    let mut rates = RateTable::from_overview(&core_only(&f.overview));
    rates.fetched_at = Some(f.at);
    Some(NinjaPrice {
        id: item.id.clone(),
        name: item.name.clone(),
        ninja_type: kind.to_string(),
        value_in_primary: line.primary_value?,
        volume_in_primary: line.volume_primary_value,
        sparkline: line.sparkline.clone(),
        rates,
        fetched_at: f.at,
    })
}

/// `at` is in the past and younger than `ttl`. Times in the future count as stale.
fn is_fresh(at: SystemTime, now: SystemTime, ttl: Duration) -> bool {
    now.duration_since(at).is_ok_and(|age| age < ttl)
}

/// File-name-safe form of a league/type: ASCII alphanumerics and '-' kept, everything else '_'.
fn file_part(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' }).collect()
}

/// Short text for a failed request: timeouts named as such, no URL.
fn request_error(e: reqwest::Error) -> String {
    if e.is_timeout() { "timed out".into() } else { error_chain(&e.without_url()) }
}

/// Start of a response body for the log.
fn head(body: &str) -> &str {
    let mut end = body.len().min(200);
    while !body.is_char_boundary(end) {
        end -= 1;
    }
    &body[..end]
}

fn error_chain(e: &dyn std::error::Error) -> String {
    let mut s = e.to_string();
    let mut src = e.source();
    while let Some(inner) = src {
        let msg = inner.to_string();
        if !s.contains(&msg) {
            s.push_str(": ");
            s.push_str(&msg);
        }
        src = inner.source();
    }
    s
}

async fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    tokio::fs::create_dir_all(dir).await?;
    let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("ninja");
    let tmp =
        dir.join(format!(".{name}.{}.{}.tmp", std::process::id(), COUNTER.fetch_add(1, Ordering::Relaxed)));
    let result = async {
        tokio::fs::write(&tmp, data).await?;
        tokio::fs::rename(&tmp, path).await
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&tmp).await;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn currency_fixture() -> Overview {
        let body = include_str!("../../tests/data/ninja_exchange_currency.json");
        Overview::from_json(body).unwrap()
    }

    #[test]
    fn rates_from_captured_currency_overview() {
        let ov = currency_fixture();
        let t = RateTable::from_overview(&ov);
        assert_eq!(t.primary(), Some("divine"));
        assert_eq!(t.value_in_primary("divine"), Some(1.0));
        // core.rates take precedence: 150.6 exalted per divine.
        assert!((t.convert(1.0, "divine", "exalted").unwrap() - 150.6).abs() < 1e-9);
        assert!((t.convert(150.6, "exalted", "divine").unwrap() - 1.0).abs() < 1e-9);
        assert!((t.convert(26.26, "chaos", "divine").unwrap() - 1.0).abs() < 1e-9);
        // A line-only currency: regal primaryValue 0.002994 divine.
        let regal_in_ex = t.convert(1.0, "regal", "exalted").unwrap();
        assert!((regal_in_ex - 0.002994 * 150.6).abs() < 1e-9, "{regal_in_ex}");
        assert_eq!(t.convert(5.0, "unknown-orb", "exalted"), None);
        assert_eq!(t.convert(5.0, "unknown-orb", "unknown-orb"), Some(5.0));
    }

    #[test]
    fn find_is_exact_and_case_insensitive() {
        let ov = currency_fixture();
        let (item, line) = ov.find("divine orb").unwrap();
        assert_eq!(item.id, "divine");
        assert_eq!(line.primary_value, Some(1.0));
        assert!(ov.find("Divine").is_none());
        assert!(ov.find("").is_none());
        assert!(ov.find("  Exalted Orb ").is_some());
    }

    #[test]
    fn aliases_are_built_from_names() {
        let ov = currency_fixture();
        let mut t = RateTable::from_overview(&ov);
        // Captured data: ids coincide, so no alias is added.
        t.add_aliases(&[("exalted".into(), "Exalted Orb".into())], &ov);
        assert!(t.aliases.is_empty());
        // A hypothetical renamed trade id resolves through the name.
        t.add_aliases(&[("exa".into(), "Exalted Orb".into())], &ov);
        assert_eq!(t.value_in_primary("exa"), t.value_in_primary("exalted"));
    }

    #[test]
    fn invalid_values_are_ignored() {
        let ov = Overview::from_json(
            r#"{"core":{"primary":"divine","rates":{"exalted":0,"chaos":-1}},
                "lines":[{"id":"x","primaryValue":null},{"id":"y","primaryValue":0}],
                "items":[{"id":"x","name":"X"},{"id":"y","name":"Y"}]}"#,
        )
        .unwrap();
        let t = RateTable::from_overview(&ov);
        assert_eq!(t.value_in_primary("exalted"), None);
        assert_eq!(t.value_in_primary("chaos"), None);
        assert_eq!(t.value_in_primary("x"), None);
        assert_eq!(t.value_in_primary("y"), None);
        assert!(ov.find("X").is_none());
        assert!(Overview::from_json(r#"{"core":{"primary":""}}"#).is_err());
        assert!(Overview::from_json("<html>").is_err());
    }

    #[test]
    fn freshness_and_file_names() {
        let now = SystemTime::now();
        assert!(is_fresh(now - Duration::from_secs(10), now, CACHE_TTL));
        assert!(!is_fresh(now - CACHE_TTL, now, CACHE_TTL));
        assert!(!is_fresh(now + Duration::from_secs(10), now, CACHE_TTL));
        assert_eq!(file_part("HC Conquerors of Wraeclast"), "HC_Conquerors_of_Wraeclast");
        assert_eq!(file_part("a/../b"), "a____b");
    }

    #[test]
    fn group_mapping_covers_verified_types() {
        for t in VERIFIED_TYPES {
            assert!(types_for_group(t).contains(t), "{t}");
        }
        for t in EMPTY_TYPES {
            assert!(!types_for_group(t).iter().any(|x| EMPTY_TYPES.contains(x)));
        }
    }
}
