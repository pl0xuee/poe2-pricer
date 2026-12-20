//! HTTP client with per-policy rate limiting and on-disk data cache.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use reqwest::header::{ACCEPT, HeaderMap, HeaderValue};
use serde::Deserialize;
use serde::de::DeserializeOwned;

use super::ratelimit::{Clock, MAX_SLEEP, RateLimiters, RequestKind, SystemClock};
use super::{DataKind, FetchResponse, FetchResult, League, SearchResponse, TradeError, is_html};
use crate::config::{Config, Endpoints};

/// Maximum ids per fetch request (API limit).
pub const MAX_FETCH_IDS: usize = 10;
/// Data tables younger than this are served from disk without a request.
pub const DATA_MAX_AGE: Duration = Duration::from_secs(24 * 3600);
/// Per-request timeout.
pub const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// Error bodies are cut to this many bytes in `TradeError::Http`.
const MAX_ERROR_BODY: usize = 512;

pub struct TradeClient {
    http: reqwest::Client,
    api: String,
    site: String,
    realm: String,
    cache_dir: PathBuf,
    limiters: Arc<RateLimiters>,
}

/// `{"error":{"code":N,"message":"..."}}`
#[derive(Deserialize)]
struct ErrorEnvelope {
    error: ErrorBody,
}

#[derive(Deserialize)]
struct ErrorBody {
    #[serde(default)]
    code: i64,
    #[serde(default)]
    message: String,
}

/// `{"result":[...]}` (data tables).
#[derive(Deserialize)]
struct ResultList<T> {
    result: Vec<T>,
}

/// Raw fetch envelope: entries are decoded one by one so a single odd listing cannot fail the
/// whole response.
#[derive(Deserialize)]
struct RawFetchResponse {
    #[serde(default)]
    result: Vec<serde_json::Value>,
}

impl TradeClient {
    /// Uses `cfg.endpoints` (tests point them at a mock server) and `cfg.user_agent()`.
    /// `cache_dir` holds data tables (refreshed when older than 24 h).
    pub fn new(cfg: &Config, cache_dir: std::path::PathBuf) -> Result<Self, TradeError> {
        Self::with_clock(cfg, cache_dir, Arc::new(SystemClock))
    }

    /// Like [`TradeClient::new`] with an injected clock for the rate limiter (tests).
    pub fn with_clock(cfg: &Config, cache_dir: PathBuf, clock: Arc<dyn Clock>) -> Result<Self, TradeError> {
        Self::with_limiters(cfg, cache_dir, Arc::new(RateLimiters::new(clock)))
    }

    /// Like [`TradeClient::new`], sharing the rate limiters of another client for the same
    /// API (e.g. `limiters()` of the client this one replaces), so their state carries over.
    pub fn with_limiters(
        cfg: &Config,
        cache_dir: PathBuf,
        limiters: Arc<RateLimiters>,
    ) -> Result<Self, TradeError> {
        let mut headers = HeaderMap::new();
        headers.insert(ACCEPT, HeaderValue::from_static("application/json"));
        let http = reqwest::Client::builder()
            .user_agent(sanitize_header_value(&cfg.user_agent()))
            .default_headers(headers)
            .gzip(true)
            .timeout(REQUEST_TIMEOUT)
            .build()
            .map_err(|e| TradeError::Network(format!("cannot build HTTP client: {}", error_chain(&e))))?;
        let Endpoints { trade_api, trade_site, realm, .. } = &cfg.endpoints;
        Ok(Self {
            http,
            api: trade_api.trim_end_matches('/').to_owned(),
            site: trade_site.trim_end_matches('/').to_owned(),
            realm: realm.clone(),
            cache_dir,
            limiters,
        })
    }

    /// The client's rate limiters.
    pub fn limiters(&self) -> &Arc<RateLimiters> {
        &self.limiters
    }

    /// Directory of the data table cache.
    pub fn cache_dir(&self) -> &Path {
        &self.cache_dir
    }

    /// Cache file for a data table.
    pub fn data_cache_path(&self, kind: DataKind) -> PathBuf {
        self.cache_dir.join(format!("trade_data_{}.json", kind.path()))
    }

    /// Raw JSON body of a data table; served from disk cache if younger than 24 h, falls back
    /// to a stale cache copy if the network fails.
    pub async fn data(&self, kind: DataKind) -> Result<String, TradeError> {
        let path = self.data_cache_path(kind);
        let cached = read_cache(&path);
        if let Some((body, age)) = &cached
            && age.is_some_and(|a| a < DATA_MAX_AGE)
        {
            return Ok(body.clone());
        }
        match self.data_fresh(kind).await {
            Ok(body) => Ok(body),
            Err(e) => match cached {
                Some((body, _)) => {
                    tracing::warn!("data/{} refresh failed ({e}); using stale cache", kind.path());
                    Ok(body)
                }
                None => Err(e),
            },
        }
    }

    /// Download a data table, bypassing the disk cache (the cache is updated on success and
    /// left alone on failure).
    pub async fn data_fresh(&self, kind: DataKind) -> Result<String, TradeError> {
        let path = self.data_cache_path(kind);
        let url = format!("{}/data/{}", self.api, kind.path());
        let body = self.execute(RequestKind::Data, self.http.get(&url), MAX_SLEEP).await?;
        if !is_json_object(&body) {
            tracing::warn!("data/{} is not a JSON object: {}", kind.path(), truncate(&body, 120));
            return Err(TradeError::Decode(format!("data/{} is not a JSON object", kind.path())));
        }
        if let Err(e) = write_atomic(&path, body.as_bytes()) {
            tracing::warn!("cannot write cache {}: {e}", path.display());
        }
        Ok(body)
    }

    pub async fn leagues(&self) -> Result<Vec<League>, TradeError> {
        let body = self.data(DataKind::Leagues).await?;
        let list: ResultList<League> = decode(&body)?;
        Ok(list.result)
    }

    /// The league list straight from the server (no cache, no stale fallback).
    pub async fn leagues_fresh(&self) -> Result<Vec<League>, TradeError> {
        let body = self.data_fresh(DataKind::Leagues).await?;
        let list: ResultList<League> = decode(&body)?;
        Ok(list.result)
    }

    /// Run a search. `query` is the full request body ({"query":{...},"sort":{...}}).
    pub async fn search(
        &self,
        league: &str,
        query: &serde_json::Value,
    ) -> Result<SearchResponse, TradeError> {
        self.search_within(league, query, MAX_SLEEP).await
    }

    /// [`TradeClient::search`] that waits at most `max_wait` for the rate limiter; a longer
    /// wait is returned as `RateLimited`.
    pub async fn search_within(
        &self,
        league: &str,
        query: &serde_json::Value,
        max_wait: Duration,
    ) -> Result<SearchResponse, TradeError> {
        let url = format!("{}/search/{}/{}", self.api, enc(&self.realm), enc(league));
        let body = self.execute(RequestKind::Search, self.http.post(&url).json(query), max_wait).await?;
        decode(&body)
    }

    /// Fetch listings for up to 10 ids (more → TradeError::Decode). Null entries skipped.
    pub async fn fetch(&self, ids: &[String], query_id: &str) -> Result<Vec<FetchResult>, TradeError> {
        self.fetch_within(ids, query_id, MAX_SLEEP).await
    }

    /// [`TradeClient::fetch`] that waits at most `max_wait` for the rate limiter; a longer wait
    /// is returned as `RateLimited`.
    pub async fn fetch_within(
        &self,
        ids: &[String],
        query_id: &str,
        max_wait: Duration,
    ) -> Result<Vec<FetchResult>, TradeError> {
        if ids.len() > MAX_FETCH_IDS {
            return Err(TradeError::Decode(format!(
                "fetch accepts at most {MAX_FETCH_IDS} ids, got {}",
                ids.len()
            )));
        }
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let url = self.fetch_url(ids, query_id);
        let body = self.execute(RequestKind::Fetch, self.http.get(&url), max_wait).await?;
        let raw: RawFetchResponse = decode(&body)?;
        let mut out = Vec::with_capacity(raw.result.len());
        for entry in raw.result {
            if entry.is_null() {
                continue;
            }
            match serde_json::from_value::<FetchResult>(entry) {
                Ok(r) => out.push(r),
                Err(e) => tracing::warn!("skipping undecodable fetch result: {e}"),
            }
        }
        Ok(out)
    }

    /// Bulk exchange search. Returns raw JSON.
    pub async fn exchange(
        &self,
        league: &str,
        body: &serde_json::Value,
    ) -> Result<serde_json::Value, TradeError> {
        let url = format!("{}/exchange/{}/{}", self.api, enc(&self.realm), enc(league));
        let resp = self.execute(RequestKind::Exchange, self.http.post(&url).json(body), MAX_SLEEP).await?;
        decode(&resp)
    }

    /// Website link for a search id.
    pub fn site_url(&self, league: &str, query_id: &str) -> String {
        format!("{}/search/{}/{}/{}", self.site, enc(&self.realm), enc(league), enc(query_id))
    }

    /// Website link that runs `query` directly (for when the API is unavailable):
    /// {trade_site}/search/{realm}/{league}?q={urlencoded query json}
    pub fn site_url_for_query(&self, league: &str, query: &serde_json::Value) -> String {
        format!("{}/search/{}/{}?q={}", self.site, enc(&self.realm), enc(league), enc(&query.to_string()))
    }

    fn fetch_url(&self, ids: &[String], query_id: &str) -> String {
        let ids: Vec<_> = ids.iter().map(|id| enc(id)).collect();
        format!("{}/fetch/{}?query={}&realm={}", self.api, ids.join(","), enc(query_id), enc(&self.realm))
    }

    /// Send one rate-limited request, waiting at most `max_wait` for the limiter, and return the
    /// body of a 2xx response.
    async fn execute(
        &self,
        kind: RequestKind,
        req: reqwest::RequestBuilder,
        max_wait: Duration,
    ) -> Result<String, TradeError> {
        let permit = self.limiters.acquire_within(kind, max_wait).await?;
        // On a network error the permit is dropped: the request stays counted (conservative).
        let resp = req.send().await.map_err(network)?;
        let status = resp.status();
        let retry = self.limiters.complete(permit, resp.headers(), status.as_u16()).await;
        if status.as_u16() == 429 {
            let retry_after_s = retry.unwrap_or(super::ratelimit::DEFAULT_RETRY_AFTER_S);
            tracing::warn!("trade API rate limited ({kind:?}), retry in {retry_after_s}s");
            return Err(TradeError::RateLimited { retry_after_s });
        }
        let body = resp.text().await.map_err(network)?;
        if is_html(&body) {
            tracing::warn!("trade API ({kind:?}) sent a web page, HTTP {status}: {}", truncate(&body, 300));
            return Err(TradeError::Html { status: status.as_u16() });
        }
        if !status.is_success() {
            return Err(api_error(&body).unwrap_or_else(|| {
                tracing::warn!("trade API ({kind:?}) HTTP {status}: {}", truncate(&body, 300));
                TradeError::Http { status: status.as_u16(), body: truncate(&body, MAX_ERROR_BODY).to_owned() }
            }));
        }
        Ok(body)
    }
}

/// Percent-encode one path segment or query value (space → %20, everything except
/// unreserved characters encoded).
fn enc(s: &str) -> std::borrow::Cow<'_, str> {
    urlencoding::encode(s)
}

fn decode<T: DeserializeOwned>(body: &str) -> Result<T, TradeError> {
    serde_json::from_str(body).map_err(|e| {
        api_error(body).unwrap_or_else(|| {
            tracing::warn!("undecodable trade API response ({e}): {}", truncate(body, 300));
            TradeError::Decode(e.to_string())
        })
    })
}

fn api_error(body: &str) -> Option<TradeError> {
    serde_json::from_str::<ErrorEnvelope>(body)
        .ok()
        .map(|e| TradeError::Api { code: e.error.code, message: e.error.message })
}

fn is_json_object(body: &str) -> bool {
    matches!(serde_json::from_str::<serde_json::Value>(body), Ok(serde_json::Value::Object(_)))
}

/// Timeouts apart; the URL is left out of the message (it is long and says nothing new).
fn network(e: reqwest::Error) -> TradeError {
    if e.is_timeout() {
        return TradeError::Timeout;
    }
    TradeError::Network(error_chain(&e.without_url()))
}

/// "outer: inner: root" (reqwest's Display omits the cause, e.g. "connection refused").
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

/// Longest prefix of at most `max` bytes, cut at a char boundary.
fn truncate(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Header values cannot contain control characters; a contact string with e.g. a newline must
/// not make the client unbuildable.
pub(crate) fn sanitize_header_value(s: &str) -> String {
    s.chars().map(|c| if c.is_control() { ' ' } else { c }).collect()
}

/// Cached body and its age (`None` age = unknown / in the future → treat as stale). Files that
/// are unreadable or not a JSON object count as missing.
fn read_cache(path: &Path) -> Option<(String, Option<Duration>)> {
    let body = std::fs::read_to_string(path).ok()?;
    if !is_json_object(&body) {
        tracing::warn!("ignoring corrupt cache file {}", path.display());
        return None;
    }
    let age = std::fs::metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|mtime| SystemTime::now().duration_since(mtime).ok());
    Some((body, age))
}

/// Write via a unique temp file in the same directory and rename, so readers never see a
/// partial file.
fn write_atomic(path: &Path, data: &[u8]) -> std::io::Result<()> {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(dir)?;
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("cache");
    let tmp = dir.join(format!(
        ".{file_name}.{}.{}.tmp",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp)?;
        f.write_all(data)?;
        f.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

#[allow(dead_code)]
fn _assert_types(_: FetchResponse) {}

#[cfg(test)]
mod tests {
    use super::*;

    fn client(cfg: &Config) -> TradeClient {
        TradeClient::new(cfg, std::env::temp_dir().join("poe2-pricer-unused")).unwrap()
    }

    #[test]
    fn site_urls_encode_league_and_query() {
        let c = client(&Config::default());
        assert_eq!(
            c.site_url("Conquerors of Wraeclast", "abc123"),
            "https://www.pathofexile.com/trade2/search/poe2/Conquerors%20of%20Wraeclast/abc123"
        );
        let q = serde_json::json!({"query": {"type": "Leather Vest"}, "sort": {"price": "asc"}});
        let url = c.site_url_for_query("HC Conquerors of Wraeclast", &q);
        assert_eq!(
            url,
            "https://www.pathofexile.com/trade2/search/poe2/HC%20Conquerors%20of%20Wraeclast?q=\
             %7B%22query%22%3A%7B%22type%22%3A%22Leather%20Vest%22%7D%2C%22sort%22%3A%7B%22price%22%3A%22asc%22%7D%7D"
        );
        // Round trip: the q parameter decodes back to the same JSON.
        let q_enc = url.split_once("?q=").unwrap().1;
        let back: serde_json::Value = serde_json::from_str(&urlencoding::decode(q_enc).unwrap()).unwrap();
        assert_eq!(back, q);
    }

    #[test]
    fn trailing_slashes_in_endpoints_are_ignored() {
        let mut cfg = Config::default();
        cfg.endpoints.trade_api = "http://x/api/".into();
        cfg.endpoints.trade_site = "http://x/site/".into();
        let c = client(&cfg);
        assert_eq!(c.site_url("Standard", "id"), "http://x/site/search/poe2/Standard/id");
        assert_eq!(
            c.fetch_url(&["a".into(), "b".into()], "q/+="),
            "http://x/api/fetch/a,b?query=q%2F%2B%3D&realm=poe2"
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(truncate("héllo", 2), "h");
        assert_eq!(truncate("abc", 10), "abc");
        assert_eq!(sanitize_header_value("poe2-pricer/1 (contact: a\nb)"), "poe2-pricer/1 (contact: a b)");
        assert!(matches!(
            api_error(r#"{"error":{"code":2,"message":"Invalid query"}}"#),
            Some(TradeError::Api { code: 2, ref message }) if message == "Invalid query"
        ));
        assert!(api_error("<html>").is_none());
        assert!(is_json_object(r#"{"result":[]}"#));
        assert!(!is_json_object("[1]"));
        assert!(!is_json_object("<html>"));
    }

    /// The engine runs requests on tokio worker threads, so client and futures must be Send.
    #[test]
    fn client_and_futures_are_send_and_sync() {
        fn send<T: Send>(_: &T) {}
        fn send_sync<T: Send + Sync>(_: &T) {}
        let c = client(&Config::default());
        send_sync(&c);
        let q = serde_json::json!({});
        let ids: Vec<String> = Vec::new();
        send(&c.search("x", &q));
        send(&c.fetch(&ids, "q"));
        send(&c.exchange("x", &q));
        send(&c.data(DataKind::Stats));
        send(&c.leagues());
    }

    #[test]
    fn control_chars_in_contact_do_not_break_the_client() {
        let cfg = Config { contact: "me\r\nX-Evil: 1".into(), ..Config::default() };
        assert!(TradeClient::new(&cfg, std::env::temp_dir()).is_ok());
    }
}
