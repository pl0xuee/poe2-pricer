//! GGG trade2 API client.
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

use crate::model::ErrorKind;

/// A failed trade request. `Display` gives a short text for the user; raw response bodies
/// are only logged.
#[derive(Debug, thiserror::Error)]
pub enum TradeError {
    /// We are (or would be) rate limited; caller should show a countdown.
    #[error("rate limited, retry in {retry_after_s}s")]
    RateLimited { retry_after_s: u64 },
    /// API returned {"error":{...}}.
    #[error("trade API error {code}: {message}")]
    Api { code: i64, message: String },
    /// Error status with a body that is neither an API error nor a web page. The body (cut to
    /// 512 bytes) is kept for diagnostics and not shown.
    #[error("HTTP {status}")]
    Http { status: u16, body: String },
    /// A web page instead of JSON: maintenance, an outage or a browser check.
    #[error("the server sent a web page instead of data (HTTP {status})")]
    Html { status: u16 },
    #[error("network error: {0}")]
    Network(String),
    #[error("the server did not answer in time")]
    Timeout,
    #[error("unexpected response: {0}")]
    Decode(String),
}

impl TradeError {
    /// Category shown as the error title.
    pub fn kind(&self) -> ErrorKind {
        match self {
            TradeError::RateLimited { .. } => ErrorKind::RateLimited,
            TradeError::Http { status: 403, .. } | TradeError::Html { status: 403 } => ErrorKind::Forbidden,
            TradeError::Http { status: 500..=599, .. } | TradeError::Html { .. } => ErrorKind::Maintenance,
            TradeError::Network(_) => ErrorKind::Network,
            TradeError::Timeout => ErrorKind::Timeout,
            TradeError::Api { .. } | TradeError::Http { .. } | TradeError::Decode(_) => ErrorKind::Api,
        }
    }
}

/// The body is an HTML page (error pages, maintenance notices, browser checks).
pub(crate) fn is_html(body: &str) -> bool {
    let start = body.trim_start().get(..15).unwrap_or(body.trim_start()).to_ascii_lowercase();
    start.starts_with("<!doctype") || start.starts_with("<html") || start.starts_with("<head")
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn error_kinds() {
        let http = |status| TradeError::Http { status, body: String::new() };
        assert_eq!(TradeError::RateLimited { retry_after_s: 5 }.kind(), ErrorKind::RateLimited);
        assert_eq!(http(403).kind(), ErrorKind::Forbidden);
        assert_eq!(http(503).kind(), ErrorKind::Maintenance);
        assert_eq!(http(404).kind(), ErrorKind::Api);
        assert_eq!(TradeError::Html { status: 200 }.kind(), ErrorKind::Maintenance);
        assert_eq!(TradeError::Html { status: 403 }.kind(), ErrorKind::Forbidden);
        assert_eq!(TradeError::Timeout.kind(), ErrorKind::Timeout);
        assert_eq!(TradeError::Network("refused".into()).kind(), ErrorKind::Network);
        assert_eq!(TradeError::Api { code: 2, message: "Invalid query".into() }.kind(), ErrorKind::Api);
    }

    #[test]
    fn bodies_are_not_displayed() {
        let e = TradeError::Http { status: 502, body: "Bad Gateway from upstream".into() };
        assert_eq!(e.to_string(), "HTTP 502");
        assert_eq!(
            TradeError::Html { status: 503 }.to_string(),
            "the server sent a web page instead of data (HTTP 503)"
        );
    }

    #[test]
    fn html_detection() {
        assert!(is_html("<!DOCTYPE html><html>"));
        assert!(is_html("\n  <HTML><body>Maintenance</body></HTML>"));
        assert!(is_html("<head>"));
        assert!(!is_html(r#"{"error":{"code":1}}"#));
        assert!(!is_html("Bad Gateway"));
        assert!(!is_html(""));
    }
}
