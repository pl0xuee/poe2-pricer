//! Shared data types. This file is the contract between modules: parser fills `Item`,
//! pricing turns `Item` + `QueryPlan` into `PriceResult`, UI renders both.
//! Add fields only with `#[serde(default)]`-compatible defaults; never rename.

use serde::{Deserialize, Serialize};
use std::fmt;

/// Item rarity from the "Rarity:" line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Rarity {
    Normal,
    Magic,
    Rare,
    Unique,
    Currency,
    Gem,
    /// Anything else the game prints after `Rarity:` (e.g. divination-card-like items).
    Other,
}

/// Where a modifier comes from. Maps onto trade stat groups
/// (`explicit.`, `implicit.`, `enchant.`, `rune.`, `fractured.`, `desecrated.`, `crafted.`, `skill.`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ModSource {
    Implicit,
    Explicit,
    Enchant,
    /// "(rune)" lines: socketed rune / soul core / augment effects. Trade group `rune`.
    Rune,
    Fractured,
    Desecrated,
    Crafted,
    /// "Grants Skill: ..." lines. Trade group `skill`.
    Skill,
}

/// Affix type from the advanced-copy mod header.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AffixKind {
    Prefix,
    Suffix,
    /// Unique item modifier (advanced copy `{ Unique Modifier }`).
    Unique,
}

/// One displayed modifier line. Hybrid mods (one `{ ... }` header covering several lines)
/// produce one `ItemMod` per line, sharing `header`, `affix`, `name` and `tier`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemMod {
    pub source: ModSource,
    pub affix: Option<AffixKind>,
    /// Affix name from advanced copy, e.g. "Impenetrable".
    pub name: Option<String>,
    /// Tier from advanced copy. In POE2 tier 1 is the best roll.
    pub tier: Option<u32>,
    /// Advanced copy: which `{ }` header the line sits under, counted from 0 per item. Two
    /// modifiers with the same name and tier (e.g. two essence suffixes) still differ here.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub header: Option<u32>,
    /// The line as the game displays it, with advanced-copy roll ranges removed and source
    /// suffixes like " (implicit)" / " (rune)" removed. E.g. "+75 to maximum Life".
    pub text: String,
    /// Numbers appearing in `text`, in order, sign-applied ("reduced" stays positive here;
    /// see `stat_value`).
    pub values: Vec<f64>,
    /// Advanced-copy roll range per value, if shown: "+75(70-79)" → Some((70.0, 79.0)).
    pub ranges: Vec<Option<(f64, f64)>>,
    /// Trade stat id once matched, e.g. "explicit.stat_3299347043". None = unmatched.
    pub stat_id: Option<String>,
    /// Value to compare on trade for this stat (sign-flipped for "reduced" when the trade
    /// stat is "increased"; average of "Adds # to #"). None when matched stat has no number.
    pub stat_value: Option<f64>,
}

/// One property line, e.g. "Armour: 3075".
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Property {
    /// e.g. "Armour", "Physical Damage", "Attacks per Second", "Spirit".
    pub name: String,
    /// Raw value text, e.g. "3075", "45-80", "1.20". Annotations like "(augmented)" removed.
    pub value: String,
    /// True when the game marked it "(augmented)".
    pub augmented: bool,
}

/// A parsed item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Item {
    /// "Item Class:" line value, e.g. "Body Armours", "Stackable Currency".
    pub item_class: String,
    pub rarity: Rarity,
    /// Rare/unique name ("Hate Pelt"). None for normal/magic/currency/gems.
    pub name: Option<String>,
    /// Base type ("Soldier Cuirass"). For magic items this is resolved from the full magic
    /// name by `ParseContext::enrich`; before that it holds the full magic name.
    pub base_type: String,
    pub item_level: Option<u32>,
    /// Quality percent, e.g. 20.
    pub quality: Option<u32>,
    /// (current, max) for stackables.
    pub stack_size: Option<(u32, u32)>,
    /// Gem level.
    pub gem_level: Option<u32>,
    /// Number of sockets ("Sockets: S S S" → 3).
    pub sockets: u32,
    /// Waystone tier, if any.
    pub map_tier: Option<u32>,
    pub properties: Vec<Property>,
    pub mods: Vec<ItemMod>,
    pub corrupted: bool,
    pub unidentified: bool,
    pub mirrored: bool,
    pub unmodifiable: bool,
    pub sanctified: bool,
    /// Corrupted twice.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub twice_corrupted: bool,
    /// A foil unique.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub foil: bool,
    /// Has at least one fractured modifier.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub fractured: bool,
    /// A cultivated unique.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cultivated: bool,
    /// Tier an unidentified item shows, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unidentified_tier: Option<u32>,
    /// Original text after CRLF normalization.
    pub raw: String,
}

impl Item {
    /// Short label for UI headers: "Hate Pelt Soldier Cuirass", "Divine Orb", "Leather Vest".
    pub fn label(&self) -> String {
        match &self.name {
            Some(n) => format!("{} {}", n, self.base_type),
            None => self.base_type.clone(),
        }
    }
}

/// A trade stat filter the user can toggle and edit in the details view.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct StatFilter {
    /// Trade stat id, e.g. "explicit.stat_3299347043" or "pseudo.pseudo_total_life".
    pub stat_id: String,
    /// Human text shown in the UI, e.g. "+75 to maximum Life" or "+92% total Elemental Resistance".
    pub label: String,
    pub enabled: bool,
    pub min: Option<f64>,
    pub max: Option<f64>,
    /// The item's value for this stat (summed roll or pseudo total) that `min`/`max` were
    /// derived from; lets widening recompute bounds from the roll instead of the rounded bound.
    #[serde(default)]
    pub value: Option<f64>,
}

/// Stat id prefix of item-property filters (DPS, defences): "prop.pdps" is sent as the
/// `equipment_filters.pdps` minimum, not as a stat filter.
pub const PROPERTY_PREFIX: &str = "prop.";

impl StatFilter {
    /// A DPS/defence filter rather than a mod filter (see [`PROPERTY_PREFIX`]).
    pub fn is_property(&self) -> bool {
        self.stat_id.starts_with(PROPERTY_PREFIX)
    }
}

/// Everything needed to build one trade search. Produced by `Engine::plan`, editable in
/// the UI, consumed by `Engine::price`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct QueryPlan {
    pub league: String,
    /// Exact base type filter (None = use category).
    pub base_type: Option<String>,
    /// Trade category id, e.g. "armour.chest" (None = no category filter).
    pub category: Option<String>,
    /// Unique name filter.
    pub name: Option<String>,
    pub rarity: Option<Rarity>,
    pub item_level_min: Option<u32>,
    pub quality_min: Option<u32>,
    pub gem_level_min: Option<u32>,
    pub sockets_min: Option<u32>,
    /// Some(true)/Some(false) filter on corrupted; None = any.
    pub corrupted: Option<bool>,
    /// Some(false): only unidentified listings (the item is unidentified); None = any.
    #[serde(default)]
    pub identified: Option<bool>,
    pub filters: Vec<StatFilter>,
    /// Enabled filters are placed in a "count" group needing at least this many matches.
    /// None = "and" group (all enabled must match).
    pub count_min: Option<u32>,
    /// One of `pricing::query::STATUS_OPTIONS`: "online", "securable" (instant buyout), "any", ...
    pub listing_status: String,
    /// Show one listing per seller.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub collapse: bool,
    /// Whether `item_level_min` is sent. Off keeps the value so it can be switched back on.
    #[serde(default = "yes", skip_serializing_if = "is_yes")]
    pub item_level_enabled: bool,
    /// Minimum number of gem sockets.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gem_sockets_min: Option<u32>,
    /// Minimum tier of unidentified listings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unidentified_tier_min: Option<u32>,
    /// Yes/no/any filters on item states.
    #[serde(default, skip_serializing_if = "MiscFlags::is_empty")]
    pub misc: MiscFlags,
    /// Waystone property filters.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub map: Vec<StatFilter>,
    /// The user changed the plan in the details view.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub edited: bool,
}

fn yes() -> bool {
    true
}

fn is_yes(b: &bool) -> bool {
    *b
}

/// Item-state filters of a [`QueryPlan`]: Some(true)/Some(false) require or exclude the
/// state, None = any.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MiscFlags {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sanctified: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mirrored: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub twice_corrupted: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fractured: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mutated: Option<bool>,
    /// Search foil uniques only (trade rarity "uniquefoil").
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub foil: bool,
}

impl MiscFlags {
    /// No state filter set.
    pub fn is_empty(&self) -> bool {
        *self == MiscFlags::default()
    }
}

/// An amount of one currency.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub amount: f64,
    /// Trade currency id: "exalted", "divine", "chaos", "regal", ...
    pub currency: String,
}

/// One trade listing.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Listing {
    /// Price exactly as listed.
    pub price: Price,
    /// Price converted to the display currency, when a rate is known.
    pub normalized: Option<Price>,
    /// ISO-8601 time the listing was indexed.
    pub indexed: Option<String>,
    pub account: String,
    /// Whether the seller is online, when the listing says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seller_online: Option<OnlineState>,
    /// The price is not a fixed buyout price.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub negotiable: bool,
}

/// Seller state of a listing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnlineState {
    Online,
    Afk,
    Offline,
}

/// Where a price came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PriceSource {
    /// poe.ninja exchange overview (bulk currency-like items).
    Ninja,
    /// GGG trade2 item search.
    Trade,
    /// GGG trade2 bulk exchange.
    Exchange,
}

/// The answer to a price check.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PriceResult {
    pub source: PriceSource,
    /// Best single estimate in display currency.
    pub estimate: Option<Price>,
    /// Low/high of the shown listings in display currency.
    pub low: Option<Price>,
    pub high: Option<Price>,
    /// Total listings matched by the search (trade `total`).
    pub total_listed: Option<u32>,
    /// Cheapest listings, ascending.
    pub listings: Vec<Listing>,
    /// Link that opens the same search on pathofexile.com.
    pub trade_url: Option<String>,
    /// User-facing notes: widened search, few listings, ...
    pub notes: Vec<Note>,
    /// The plan actually used (after automatic widening).
    pub plan: Option<QueryPlan>,
    /// How far the estimate can be trusted, and why.
    #[serde(default)]
    pub confidence: Confidence,
    /// The estimate in the other main currency (exalted or divine).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub equivalent: Option<Price>,
    /// The estimate in exalted orbs, when a rate is known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value_in_exalted: Option<f64>,
    /// Recent price history (poe.ninja).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trend: Option<Trend>,
    /// Age of the price data in seconds, when it is not fresh from the API.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data_age_s: Option<u64>,
}

/// Recent price history of an item.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Trend {
    /// Change over the whole period, in percent.
    pub change_pct: f64,
    /// Data points, oldest first; None where there is no data.
    pub points: Vec<Option<f64>>,
    /// Traded volume, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f64>,
}

/// How much an estimate can be trusted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConfidenceLevel {
    #[default]
    High,
    Medium,
    Low,
}

/// Confidence of a [`PriceResult`] with the notes that lowered it.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Confidence {
    pub level: ConfidenceLevel,
    pub reasons: Vec<Note>,
}

/// Category of a failure, shown as the title of an error; details go in a second line.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Too many requests; wait for the countdown.
    RateLimited,
    /// The trade site is down or in maintenance (HTTP 5xx).
    Maintenance,
    /// The trade site refused the request (HTTP 403).
    Forbidden,
    Timeout,
    /// No connection to the server.
    Network,
    /// The trade API answered with an error.
    Api,
    /// Still starting up (trade data not loaded yet).
    NotReady,
    /// Not possible on this desktop or for this item.
    Unsupported,
    /// A bug in poe2-pricer.
    Internal,
    #[default]
    Other,
}

impl fmt::Display for ErrorKind {
    /// Short title, e.g. "Rate limited".
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ErrorKind::RateLimited => "Rate limited",
            ErrorKind::Maintenance => "Trade site unavailable",
            ErrorKind::Forbidden => "Access denied",
            ErrorKind::Timeout => "Timed out",
            ErrorKind::Network => "No connection",
            ErrorKind::Api => "Trade search error",
            ErrorKind::NotReady => "Still starting",
            ErrorKind::Unsupported => "Not supported",
            ErrorKind::Internal => "Internal error",
            ErrorKind::Other => "Error",
        })
    }
}

/// A user-facing note on a [`PriceResult`]. `Display` gives the text shown to the user.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Note {
    /// No result with every filter; the search was widened. `dropped` says how.
    Widened {
        dropped: String,
    },
    /// This many suspiciously cheap listings were left out of the estimate.
    OutliersDropped(u32),
    /// The estimate is based on only this many listings.
    FewListings(u32),
    /// poe.ninja reports little trade volume.
    LowVolume,
    /// No exchange rates: prices are shown in `currency` as listed.
    NoRates {
        currency: String,
    },
    /// This many listings are in a currency without a known rate.
    PartialRates(u32),
    /// The price data is this old.
    Stale {
        age_s: u64,
    },
    /// Price of the whole stack of `n`.
    StackTotal {
        n: u32,
        price: Price,
    },
    /// The league could not be resolved; `league` is used instead. `error` says why the
    /// league list could not be loaded (None: it had no current league).
    LeagueFallback {
        league: String,
        error: Option<String>,
    },
    /// Mod lines that matched no trade stat.
    Unrecognised(Vec<String>),
    /// The trade search failed; the result has no listings.
    SearchFailed {
        kind: ErrorKind,
        detail: String,
    },
    /// No results, and the widened search failed.
    WideningFailed {
        kind: ErrorKind,
        detail: String,
    },
    /// The search worked but fetching the listings failed.
    FetchFailed {
        kind: ErrorKind,
        detail: String,
    },
    /// Priced from this poe.ninja exchange overview.
    NinjaSource {
        overview: String,
    },
    /// poe.ninja has no price; trade listings are used.
    NoNinjaPrice,
    /// Stacked listings are shown per unit.
    PerUnit,
    /// This many listings had no usable price.
    Unpriced(u32),
    /// Listings need only `required` of the `enabled` mod filters.
    PartialMatch {
        required: u32,
        enabled: u32,
    },
    /// The listings in the estimate come from only this many sellers.
    FewSellers(u32),
    /// The dearest listing in the estimate costs several times the cheapest.
    WideSpread,
    /// No exchange rates for this league yet; those of `league` are used.
    RatesFromLeague {
        league: String,
    },
    Other(String),
}

impl fmt::Display for Note {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Note::Widened { dropped } => write!(f, "widened search (no results with all filters): {dropped}"),
            Note::OutliersDropped(n) => {
                write!(
                    f,
                    "ignored {} (below half the median)",
                    count(*n, "suspiciously cheap listing", "suspiciously cheap listings")
                )
            }
            Note::FewListings(n) => {
                write!(f, "estimate from only {}: low confidence", count(*n, "listing", "listings"))
            }
            Note::LowVolume => f.write_str("low trade volume on poe.ninja: price may be unreliable"),
            Note::NoRates { currency } => {
                write!(f, "no exchange rates available; prices shown in {currency} as listed")
            }
            Note::PartialRates(1) => {
                f.write_str("1 listing in a currency without a known rate is not in the estimate")
            }
            Note::PartialRates(n) => {
                write!(f, "{n} listings in currencies without a known rate are not in the estimate")
            }
            Note::Stale { age_s } => match age_s / 60 {
                0 => write!(f, "price data is {age_s} s old"),
                m => write!(f, "price data is {m} min old"),
            },
            Note::StackTotal { n, price } => {
                write!(f, "stack of {n}: ≈ {} {}", fmt_amount(price.amount), price.currency)
            }
            Note::LeagueFallback { league, error: Some(e) } => {
                write!(f, "could not load the league list ({e}); using {league} (set league in the config)")
            }
            Note::LeagueFallback { league, error: None } => {
                write!(f, "no current trade league found; using {league} (set league in the config)")
            }
            Note::Unrecognised(lines) => write!(f, "not recognised: {}", lines.join("; ")),
            Note::SearchFailed { detail, .. } => write!(f, "trade search failed: {detail}"),
            Note::WideningFailed { detail, .. } => write!(f, "no results; widening failed: {detail}"),
            Note::FetchFailed { detail, .. } => write!(f, "listings not loaded: {detail}"),
            Note::NinjaSource { overview } => write!(f, "poe.ninja exchange ({overview})"),
            Note::NoNinjaPrice => f.write_str("no poe.ninja price; using trade listings"),
            Note::PerUnit => f.write_str("stacked listings shown per unit"),
            Note::Unpriced(n) => {
                write!(f, "{} without a usable price ignored", count(*n, "listing", "listings"))
            }
            Note::PartialMatch { required, enabled } => {
                write!(f, "listings match at least {required} of {enabled} mods")
            }
            Note::FewSellers(n) => write!(f, "listings from only {}", count(*n, "seller", "sellers")),
            Note::WideSpread => f.write_str("listed prices vary widely"),
            Note::RatesFromLeague { league } => {
                write!(f, "no exchange rates for this league yet; using those of {league}")
            }
            Note::Other(text) => f.write_str(text),
        }
    }
}

/// "1 listing", "3 listings".
fn count(n: u32, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// A lowercase note or message with a capital first letter, for showing it on its own line.
/// The names "poe.ninja" and "poe2-pricer" keep their lowercase spelling.
pub fn capitalize(text: &str) -> String {
    if text.starts_with("poe.ninja") || text.starts_with("poe2-pricer") {
        return text.to_string();
    }
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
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
    use serde::de::DeserializeOwned;

    fn round_trip<T: Serialize + DeserializeOwned + PartialEq + fmt::Debug>(v: &T) {
        let json = serde_json::to_string(v).unwrap();
        assert_eq!(&serde_json::from_str::<T>(&json).unwrap(), v, "{json}");
    }

    #[test]
    fn capitalize_keeps_lowercase_names() {
        assert_eq!(capitalize(""), "");
        assert_eq!(capitalize("élan"), "Élan");
        assert_eq!(capitalize("poe.ninja has no price"), "poe.ninja has no price");
        assert_eq!(capitalize("poe2-pricer is running"), "poe2-pricer is running");
    }

    fn plan() -> QueryPlan {
        QueryPlan {
            league: "Standard".into(),
            base_type: Some("Soldier Cuirass".into()),
            category: None,
            name: None,
            rarity: Some(Rarity::Rare),
            item_level_min: Some(80),
            quality_min: None,
            gem_level_min: None,
            sockets_min: None,
            corrupted: None,
            identified: None,
            filters: Vec::new(),
            count_min: None,
            listing_status: "online".into(),
            collapse: false,
            item_level_enabled: true,
            gem_sockets_min: None,
            unidentified_tier_min: None,
            misc: MiscFlags::default(),
            map: Vec::new(),
            edited: false,
        }
    }

    #[test]
    fn new_plan_fields_default_when_missing_and_are_not_written_at_their_defaults() {
        let json = serde_json::to_value(plan()).unwrap();
        for key in ["collapse", "item_level_enabled", "misc", "map", "edited"] {
            assert!(json.get(key).is_none(), "{key} written: {json}");
        }
        assert_eq!(serde_json::from_value::<QueryPlan>(json).unwrap(), plan());

        let mut p = plan();
        p.collapse = true;
        p.item_level_enabled = false;
        p.gem_sockets_min = Some(2);
        p.unidentified_tier_min = Some(3);
        p.misc = MiscFlags { mirrored: Some(false), mutated: Some(true), ..MiscFlags::default() };
        p.map = vec![StatFilter {
            stat_id: "prop.map_tier".into(),
            label: "Tier".into(),
            enabled: true,
            min: Some(15.0),
            max: None,
            value: Some(15.0),
        }];
        p.edited = true;
        round_trip(&p);
    }

    #[test]
    fn result_and_listing_round_trip() {
        let exalted = |amount| Price { amount, currency: "exalted".into() };
        let listing = Listing {
            price: exalted(12.0),
            normalized: Some(exalted(12.0)),
            indexed: None,
            account: "seller".into(),
            seller_online: Some(OnlineState::Afk),
            negotiable: true,
        };
        round_trip(&listing);
        let old =
            r#"{"price":{"amount":1.0,"currency":"exalted"},"normalized":null,"indexed":null,"account":"a"}"#;
        let l: Listing = serde_json::from_str(old).unwrap();
        assert_eq!((l.seller_online, l.negotiable), (None, false));

        let result = PriceResult {
            source: PriceSource::Trade,
            estimate: Some(exalted(12.0)),
            low: None,
            high: None,
            total_listed: Some(3),
            listings: vec![listing],
            trade_url: None,
            notes: vec![Note::FewListings(3), Note::Other("text".into())],
            plan: Some(plan()),
            confidence: Confidence { level: ConfidenceLevel::Low, reasons: vec![Note::FewListings(3)] },
            equivalent: Some(Price { amount: 0.04, currency: "divine".into() }),
            value_in_exalted: Some(12.0),
            trend: Some(Trend {
                change_pct: -4.5,
                points: vec![None, Some(1.0), Some(0.9)],
                volume: Some(80.0),
            }),
            data_age_s: Some(30),
        };
        round_trip(&result);

        let mut json = serde_json::to_value(&result).unwrap();
        let obj = json.as_object_mut().unwrap();
        for key in ["confidence", "equivalent", "value_in_exalted", "trend", "data_age_s"] {
            obj.remove(key);
        }
        let r: PriceResult = serde_json::from_value(json).unwrap();
        assert_eq!(r.confidence, Confidence::default());
        assert_eq!(r.confidence.level, ConfidenceLevel::High);
        assert_eq!((r.equivalent, r.trend, r.data_age_s), (None, None, None));
    }

    #[test]
    fn notes_round_trip() {
        let notes = vec![
            Note::Widened { dropped: "2 of 3 mods required".into() },
            Note::OutliersDropped(2),
            Note::LowVolume,
            Note::StackTotal { n: 20, price: Price { amount: 9.0, currency: "exalted".into() } },
            Note::LeagueFallback { league: "Standard".into(), error: None },
            Note::Unrecognised(vec!["+1 to Something".into()]),
            Note::SearchFailed { kind: ErrorKind::Maintenance, detail: "HTTP 503".into() },
            Note::Stale { age_s: 90 },
            Note::PartialMatch { required: 2, enabled: 3 },
            Note::FewSellers(1),
            Note::WideSpread,
            Note::RatesFromLeague { league: "Standard".into() },
        ];
        round_trip(&notes);
        round_trip(&ErrorKind::RateLimited);
        assert_eq!(serde_json::to_string(&ErrorKind::NotReady).unwrap(), "\"not_ready\"");
    }

    #[test]
    fn note_texts() {
        let t = |n: Note| n.to_string();
        assert_eq!(t(Note::FewListings(3)), "estimate from only 3 listings: low confidence");
        assert_eq!(t(Note::FewListings(1)), "estimate from only 1 listing: low confidence");
        assert_eq!(
            t(Note::OutliersDropped(1)),
            "ignored 1 suspiciously cheap listing (below half the median)"
        );
        assert_eq!(
            t(Note::PartialRates(2)),
            "2 listings in currencies without a known rate are not in the estimate"
        );
        assert_eq!(
            t(Note::StackTotal { n: 40, price: Price { amount: 3.0 * 40.0, currency: "exalted".into() } }),
            "stack of 40: ≈ 120 exalted"
        );
        assert_eq!(
            t(Note::LeagueFallback { league: "Standard".into(), error: Some("HTTP 500".into()) }),
            "could not load the league list (HTTP 500); using Standard (set league in the config)"
        );
        assert_eq!(
            t(Note::SearchFailed { kind: ErrorKind::Api, detail: "Invalid query".into() }),
            "trade search failed: Invalid query"
        );
        assert_eq!(t(Note::Stale { age_s: 30 }), "price data is 30 s old");
        assert_eq!(t(Note::Stale { age_s: 600 }), "price data is 10 min old");
        assert_eq!(t(Note::Unrecognised(vec!["a".into(), "b".into()])), "not recognised: a; b");
        assert_eq!(t(Note::PartialMatch { required: 3, enabled: 4 }), "listings match at least 3 of 4 mods");
        assert_eq!(t(Note::FewSellers(2)), "listings from only 2 sellers");
        assert_eq!(ErrorKind::RateLimited.to_string(), "Rate limited");
    }

    #[test]
    fn amount_format() {
        assert_eq!(fmt_amount(450.0), "450");
        assert_eq!(fmt_amount(1.5), "1.5");
        assert_eq!(fmt_amount(0.123), "0.12");
        assert_eq!(fmt_amount(0.0), "0");
    }
}
