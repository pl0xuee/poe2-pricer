//! Pricing (owner: pricing agent).
//!
//! `Engine` is the single entry point used by the CLI, daemon and UI:
//! parse → plan → price. It owns the trade client, parse context and poe.ninja cache.

pub mod ninja;
pub mod query;

use crate::config::Config;
use crate::model::{Item, PriceResult, QueryPlan};
use crate::parser::ParseError;
use crate::trade::TradeError;

#[derive(Debug, thiserror::Error)]
pub enum PriceError {
    #[error(transparent)]
    Trade(#[from] TradeError),
    #[error("cannot price this item: {0}")]
    Unsupported(String),
    #[error("{0}")]
    Other(String),
}

pub struct Engine {}

impl Engine {
    /// Build an engine: creates the trade client, loads (cached) stats/items data into a
    /// `ParseContext`, resolves the league ("auto" → current trade league). poe.ninja data is
    /// loaded lazily on first use. Network failures fall back to cached data where possible.
    pub async fn new(_cfg: Config) -> anyhow::Result<Self> {
        todo!("pricing agent")
    }

    pub fn config(&self) -> &Config {
        todo!("pricing agent")
    }

    /// League id in use.
    pub fn league(&self) -> &str {
        todo!("pricing agent")
    }

    /// Parse and enrich (stat ids, magic base type).
    pub fn parse(&self, _text: &str) -> Result<Item, ParseError> {
        todo!("pricing agent")
    }

    /// Default trade query plan for an item (rules in PLAN.md "Pricing": pseudo totals,
    /// valuable mods only, count group N−1, roll × tolerance).
    pub fn plan(&self, _item: &Item) -> QueryPlan {
        todo!("pricing agent")
    }

    /// Price an item. Currency-like items (stackables in poe.ninja) ignore `plan` and use
    /// poe.ninja; everything else searches trade2 with `plan`, auto-widening once on 0 results.
    pub async fn price(&self, _item: &Item, _plan: &QueryPlan) -> Result<PriceResult, PriceError> {
        todo!("pricing agent")
    }
}
