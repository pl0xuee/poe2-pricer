//! Shared data types. This file is the contract between modules: parser fills `Item`,
//! pricing turns `Item` + `QueryPlan` into `PriceResult`, UI renders both.
//! Add fields only with `#[serde(default)]`-compatible defaults; never rename.

use serde::{Deserialize, Serialize};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AffixKind {
    Prefix,
    Suffix,
    /// Unique item modifier (advanced copy `{ Unique Modifier }`).
    Unique,
}

/// One displayed modifier line. Hybrid mods (one `{ ... }` header covering several lines)
/// produce one `ItemMod` per line, sharing `affix`, `name` and `tier`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemMod {
    pub source: ModSource,
    pub affix: Option<AffixKind>,
    /// Affix name from advanced copy, e.g. "Impenetrable".
    pub name: Option<String>,
    /// Tier from advanced copy. In POE2 tier 1 is the best roll.
    pub tier: Option<u32>,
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

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Property {
    /// e.g. "Armour", "Physical Damage", "Attacks per Second", "Spirit".
    pub name: String,
    /// Raw value text, e.g. "3075", "45-80", "1.20". Annotations like "(augmented)" removed.
    pub value: String,
    /// True when the game marked it "(augmented)".
    pub augmented: bool,
}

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
    /// "online", "securable" (instant buyout) or "any".
    pub listing_status: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Price {
    pub amount: f64,
    /// Trade currency id: "exalted", "divine", "chaos", "regal", ...
    pub currency: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Listing {
    /// Price exactly as listed.
    pub price: Price,
    /// Price converted to the display currency, when a rate is known.
    pub normalized: Option<Price>,
    /// ISO-8601 time the listing was indexed.
    pub indexed: Option<String>,
    pub account: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum PriceSource {
    /// poe.ninja exchange overview (bulk currency-like items).
    Ninja,
    /// GGG trade2 item search.
    Trade,
    /// GGG trade2 bulk exchange.
    Exchange,
}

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
    /// User-facing notes: "widened search: 0 results with all mods", "few listings", ...
    pub notes: Vec<String>,
    /// The plan actually used (after automatic widening).
    pub plan: Option<QueryPlan>,
}
