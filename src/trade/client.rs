//! HTTP client with per-policy rate limiting and on-disk data cache (owner: trade agent).

use super::{DataKind, FetchResponse, FetchResult, League, SearchResponse, TradeError};
use crate::config::Config;

pub struct TradeClient {}

impl TradeClient {
    /// Uses `cfg.endpoints` (tests point them at a mock server) and `cfg.user_agent()`.
    /// `cache_dir` holds data tables (refreshed when older than 24 h).
    pub fn new(_cfg: &Config, _cache_dir: std::path::PathBuf) -> Result<Self, TradeError> {
        todo!("trade agent")
    }

    /// Raw JSON body of a data table; served from disk cache if younger than 24 h, falls back
    /// to a stale cache copy if the network fails.
    pub async fn data(&self, _kind: DataKind) -> Result<String, TradeError> {
        todo!("trade agent")
    }

    pub async fn leagues(&self) -> Result<Vec<League>, TradeError> {
        todo!("trade agent")
    }

    /// Run a search. `query` is the full request body ({"query":{...},"sort":{...}}).
    pub async fn search(&self, _league: &str, _query: &serde_json::Value) -> Result<SearchResponse, TradeError> {
        todo!("trade agent")
    }

    /// Fetch listings for up to 10 ids (more → TradeError::Decode). Null entries skipped.
    pub async fn fetch(&self, _ids: &[String], _query_id: &str) -> Result<Vec<FetchResult>, TradeError> {
        todo!("trade agent")
    }

    /// Bulk exchange search. Returns raw JSON.
    pub async fn exchange(&self, _league: &str, _body: &serde_json::Value) -> Result<serde_json::Value, TradeError> {
        todo!("trade agent")
    }

    /// Website link for a search id.
    pub fn site_url(&self, _league: &str, _query_id: &str) -> String {
        todo!("trade agent")
    }

    /// Website link that runs `query` directly (for when the API is unavailable):
    /// {trade_site}/search/{realm}/{league}?q={urlencoded query json}
    pub fn site_url_for_query(&self, _league: &str, _query: &serde_json::Value) -> String {
        todo!("trade agent")
    }
}

#[allow(dead_code)]
fn _assert_types(_: FetchResponse) {}
