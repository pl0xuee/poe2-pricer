//! GGG trade2 API client (owner: trade agent).
//!
//! Verified against the live API on 2026-12-14 (see tests/data/):
//! ```text
//! - search:  POST {trade_api}/search/{realm}/{league}          → `SearchResponse`
//!            policy "trade-search-request-limit", Ip rules 5:10:60,15:60:300,30:300:1800,600:21600:3600
//! - fetch:   GET  {trade_api}/fetch/{id1,..,id10}?query={search id}&realm={realm} → `FetchResponse`
//!            policy "trade-fetch-request-limit", Ip rules 12:4:10,16:12:300,50:300:300,1000:21600:1800
//!            max 10 ids per request
//! - exchange: POST {trade_api}/exchange/{realm}/{league}
//! - data:    GET  {trade_api}/data/{stats|items|static|filters|leagues}
//! - site link: {trade_site}/search/{realm}/{league}/{search id}
//! ```
//! Rule format "max_hits:period_s:penalty_s"; state format "hits:period_s:active_penalty_s".
//! Errors come back as {"error":{"code":N,"message":"..."}} with 4xx status.

pub mod api;
pub mod client;
pub mod ratelimit;

pub use api::*;
pub use client::TradeClient;

#[derive(Debug, thiserror::Error)]
pub enum TradeError {
    /// We are (or would be) rate limited; caller should show a countdown.
    #[error("rate limited, retry in {retry_after_s}s")]
    RateLimited { retry_after_s: u64 },
    /// API returned {"error":{...}}.
    #[error("trade API error {code}: {message}")]
    Api { code: i64, message: String },
    #[error("HTTP {status}: {body}")]
    Http { status: u16, body: String },
    #[error("network error: {0}")]
    Network(String),
    #[error("unexpected response: {0}")]
    Decode(String),
}

/// Which data table to download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataKind {
    Stats,
    Items,
    Static,
    Filters,
    Leagues,
}

impl DataKind {
    pub fn path(self) -> &'static str {
        match self {
            DataKind::Stats => "stats",
            DataKind::Items => "items",
            DataKind::Static => "static",
            DataKind::Filters => "filters",
            DataKind::Leagues => "leagues",
        }
    }
}
