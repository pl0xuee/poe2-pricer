//! Item text parser (owner: parser agent).
//!
//! `parse_item` turns clipboard text (Ctrl+C or Ctrl+Alt+C advanced copy, LF or CRLF) into an
//! `Item` using text alone. `ParseContext::enrich` then uses trade data tables to resolve magic
//! base types and match every mod to a trade stat id. `derived_stats` computes weapon DPS and
//! armour/evasion/energy shield totals (also normalised to 20% quality) from the properties.

pub mod props;
pub mod stats;
pub mod text;

use crate::model::Item;

pub use props::{DerivedStats, derived_stats};
pub use stats::StatIndex;

#[derive(Debug, thiserror::Error, PartialEq)]
pub enum ParseError {
    #[error("clipboard does not contain a Path of Exile 2 item")]
    NotAnItem,
    #[error("unsupported item: {0}")]
    Unsupported(String),
}

/// Parse copied item text. Pure, no data tables needed.
pub fn parse_item(text: &str) -> Result<Item, ParseError> {
    text::parse(text)
}

/// Data tables needed to finish parsing: trade `data/stats` and `data/items`.
pub struct ParseContext {
    pub stats: StatIndex,
    pub bases: BaseIndex,
}

impl ParseContext {
    /// Build from the raw JSON bodies of `/api/trade2/data/stats` and `/api/trade2/data/items`.
    pub fn from_trade_json(stats_json: &str, items_json: &str) -> anyhow::Result<Self> {
        Ok(Self {
            stats: StatIndex::from_trade_json(stats_json)?,
            bases: BaseIndex::from_trade_json(items_json)?,
        })
    }

    /// Resolve magic base type, then fill `stat_id` / `stat_value` on every mod it can match.
    /// Unmatched mods keep `stat_id = None`; nothing is dropped.
    pub fn enrich(&self, item: &mut Item) {
        self.bases.resolve_base(item);
        self.stats.match_item(item);
    }
}

/// Base types and trade categories from `data/items`.
pub struct BaseIndex {
    inner: stats::BaseIndexInner,
}

impl BaseIndex {
    pub fn from_trade_json(items_json: &str) -> anyhow::Result<Self> {
        Ok(Self { inner: stats::BaseIndexInner::from_trade_json(items_json)? })
    }

    /// For magic items, replace `item.base_type` (full magic name) with the real base type
    /// (longest known base type contained in the name). Other rarities untouched.
    pub fn resolve_base(&self, item: &mut Item) {
        self.inner.resolve_base(item)
    }

    /// True if `name` is a known base type.
    pub fn is_base(&self, name: &str) -> bool {
        self.inner.is_base(name)
    }

    /// Trade category id for an item ("armour.chest", "weapon.bow", ...), derived from
    /// `item_class`. None when unknown.
    pub fn category_for(&self, item: &Item) -> Option<String> {
        self.inner.category_for(item)
    }
}
