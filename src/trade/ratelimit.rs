//! Header-driven rate limiter, one per `X-Rate-Limit-Policy`.
//!
//! Before the first response for a policy, use conservative built-in rules (see trade/mod.rs).
//! Never send a request that would exceed any window; if the required wait is short (≤ 10 s)
//! sleep, otherwise return `TradeError::RateLimited { retry_after_s }`. Honour `Retry-After`
//! and active penalties from `-State` headers.
//!
//! Model:
//! - A [`Limiter`] holds one sliding window per (rule, period) pair, e.g. `Ip` 5:10, 15:60, ...
//!   Every request is recorded in every window. Windows are rebuilt whenever a response carries
//!   rules; hits carry over by (rule, period).
//! - Safety margin: a request is only sent if, after sending it, every window still has one
//!   free slot (`hits + 1 <= max - 1`). Requiring that on the tightest window (the one with the
//!   least headroom) is the same as requiring it on all windows. Windows with `max <= 1` get no
//!   margin (otherwise they could never be used).
//! - Server `-State` counts higher than the local count are trusted: the missing hits are added
//!   as if they happened just now (the conservative choice, since their real age is unknown).
//! - An active penalty in `-State`, or a 429, blocks the policy until it expires.
//! - [`RateLimiters`] maps request kinds to policies, serializes requests per policy with a
//!   tokio mutex (held for the whole request, so state reconciliation happens before the next
//!   request is checked), and learns policy names from responses.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use reqwest::header::HeaderMap;
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use super::TradeError;

/// Policy name the server reports for searches.
pub const SEARCH_POLICY: &str = "trade-search-request-limit";
/// Policy name the server reports for fetches.
pub const FETCH_POLICY: &str = "trade-fetch-request-limit";
/// Internal name for the exchange limiter until the first response tells us the real policy.
pub const EXCHANGE_PROVISIONAL_POLICY: &str = "exchange (policy not yet known)";

/// Longest wait that is slept through instead of returned as `RateLimited`.
pub const MAX_SLEEP: Duration = Duration::from_secs(10);
/// Fallback block after a 429 that carries neither `Retry-After` nor an active penalty.
pub const DEFAULT_RETRY_AFTER_S: u64 = 60;
/// All parsed periods/penalties/Retry-After values are clamped to this (7 days), so instant
/// arithmetic can never overflow on hostile or garbage header values.
pub const MAX_SECS: u64 = 7 * 24 * 3600;

/// Conservative rules used for searches until the server tells us the real ones.
pub const INITIAL_SEARCH_RULES: &[Rule] = &[
    Rule { max_hits: 4, period_s: 10, penalty_s: 0 },
    Rule { max_hits: 12, period_s: 60, penalty_s: 0 },
    Rule { max_hits: 25, period_s: 300, penalty_s: 0 },
];
/// Conservative rules used for fetches until the server tells us the real ones.
pub const INITIAL_FETCH_RULES: &[Rule] = &[
    Rule { max_hits: 10, period_s: 4, penalty_s: 0 },
    Rule { max_hits: 14, period_s: 12, penalty_s: 0 },
    Rule { max_hits: 45, period_s: 300, penalty_s: 0 },
];
/// Rule-set name used for the built-in rules (the live API uses "Ip").
pub const INITIAL_RULE_NAME: &str = "Ip";

// ---------------------------------------------------------------------------------------------
// Clock
// ---------------------------------------------------------------------------------------------

/// Time source, injectable so limiter tests are deterministic.
pub trait Clock: Send + Sync + 'static {
    fn now(&self) -> Instant;
    fn sleep(&self, d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>>;
}

/// Real time: `Instant::now()` and `tokio::time::sleep`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }
    fn sleep(&self, d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        Box::pin(tokio::time::sleep(d))
    }
}

/// Manually advanced clock for tests. `sleep` advances the clock instantly and records the
/// requested durations.
#[derive(Debug)]
pub struct ManualClock {
    now: Mutex<Instant>,
    slept: Mutex<Vec<Duration>>,
}

impl ManualClock {
    pub fn new() -> Self {
        Self { now: Mutex::new(Instant::now()), slept: Mutex::new(Vec::new()) }
    }

    pub fn advance(&self, d: Duration) {
        let mut now = lock(&self.now);
        *now += d;
    }

    /// Durations passed to `sleep` so far.
    pub fn slept(&self) -> Vec<Duration> {
        lock(&self.slept).clone()
    }
}

impl Default for ManualClock {
    fn default() -> Self {
        Self::new()
    }
}

impl Clock for ManualClock {
    fn now(&self) -> Instant {
        *lock(&self.now)
    }
    fn sleep(&self, d: Duration) -> Pin<Box<dyn Future<Output = ()> + Send + '_>> {
        lock(&self.slept).push(d);
        self.advance(d);
        Box::pin(std::future::ready(()))
    }
}

/// Lock a std mutex, recovering from poisoning (the protected data stays consistent because
/// no code path panics while holding these locks).
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Header parsing
// ---------------------------------------------------------------------------------------------

/// One window of a rule: at most `max_hits` requests per `period_s`; exceeding it gives a
/// `penalty_s` lockout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rule {
    pub max_hits: u32,
    pub period_s: u64,
    pub penalty_s: u64,
}

/// Server-side state of one window: `hits` in the last `period_s`, `active_penalty_s` > 0 while
/// locked out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuleState {
    pub hits: u32,
    pub period_s: u64,
    pub active_penalty_s: u64,
}

/// One named rule set from `X-Rate-Limit-Rules` (e.g. "Ip", "Account").
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RuleSet {
    pub name: String,
    /// From `X-Rate-Limit-<name>`. Empty if that header was missing or malformed.
    pub rules: Vec<Rule>,
    /// From `X-Rate-Limit-<name>-State`. Empty if missing or malformed.
    pub state: Vec<RuleState>,
}

/// Everything rate-limit related in one response.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RateLimitInfo {
    pub policy: Option<String>,
    pub rule_sets: Vec<RuleSet>,
    pub retry_after_s: Option<u64>,
}

impl RateLimitInfo {
    pub fn from_headers(headers: &HeaderMap) -> Self {
        let get =
            |name: &str| -> Option<&str> { headers.get(name).and_then(|v| v.to_str().ok()).map(str::trim) };
        let policy = get("x-rate-limit-policy").filter(|p| !p.is_empty()).map(str::to_owned);
        let mut rule_sets = Vec::new();
        if let Some(names) = get("x-rate-limit-rules") {
            for name in names.split(',').map(str::trim).filter(|n| !n.is_empty()) {
                let lname = name.to_ascii_lowercase();
                let rules = match get(&format!("x-rate-limit-{lname}")) {
                    Some(v) => parse_rules(v).unwrap_or_else(|| {
                        tracing::warn!("ignoring malformed X-Rate-Limit-{name}: {v:?}");
                        Vec::new()
                    }),
                    None => Vec::new(),
                };
                let state = match get(&format!("x-rate-limit-{lname}-state")) {
                    Some(v) => parse_state(v).unwrap_or_else(|| {
                        tracing::warn!("ignoring malformed X-Rate-Limit-{name}-State: {v:?}");
                        Vec::new()
                    }),
                    None => Vec::new(),
                };
                rule_sets.push(RuleSet { name: name.to_owned(), rules, state });
            }
        }
        let retry_after_s = get("retry-after").and_then(parse_retry_after);
        Self { policy, rule_sets, retry_after_s }
    }

    /// Largest active penalty reported in any `-State` header (0 if none).
    pub fn max_active_penalty_s(&self) -> u64 {
        self.rule_sets.iter().flat_map(|rs| rs.state.iter()).map(|s| s.active_penalty_s).max().unwrap_or(0)
    }

    /// True if the response carried any rate-limit information at all.
    pub fn is_empty(&self) -> bool {
        self.policy.is_none() && self.rule_sets.is_empty() && self.retry_after_s.is_none()
    }
}

/// Parse "a:b:c,a:b:c,...". `None` if any entry is malformed (a partially understood rule
/// list could silently drop a window, so it is rejected as a whole).
fn parse_triples(s: &str) -> Option<Vec<(u64, u64, u64)>> {
    let mut out = Vec::new();
    for entry in s.split(',') {
        let mut parts = entry.trim().split(':');
        let a = parts.next()?.trim().parse::<u64>().ok()?;
        let b = parts.next()?.trim().parse::<u64>().ok()?;
        let c = parts.next()?.trim().parse::<u64>().ok()?;
        if parts.next().is_some() {
            return None;
        }
        out.push((a, b, c));
    }
    Some(out)
}

fn clamp_u32(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// Parse `X-Rate-Limit-<rule>`: "max_hits:period_s:penalty_s,...".
pub fn parse_rules(s: &str) -> Option<Vec<Rule>> {
    let triples = parse_triples(s)?;
    if triples.iter().any(|&(_, period, _)| period == 0) {
        return None;
    }
    Some(
        triples
            .into_iter()
            .map(|(max, period, penalty)| Rule {
                max_hits: clamp_u32(max),
                period_s: period.min(MAX_SECS),
                penalty_s: penalty.min(MAX_SECS),
            })
            .collect(),
    )
}

/// Parse `X-Rate-Limit-<rule>-State`: "hits:period_s:active_penalty_s,...".
pub fn parse_state(s: &str) -> Option<Vec<RuleState>> {
    Some(
        parse_triples(s)?
            .into_iter()
            .map(|(hits, period, penalty)| RuleState {
                hits: clamp_u32(hits),
                period_s: period.min(MAX_SECS),
                active_penalty_s: penalty.min(MAX_SECS),
            })
            .collect(),
    )
}

/// Parse `Retry-After` in delta-seconds form (the form the trade API uses). HTTP-date values
/// are not supported and yield `None`.
pub fn parse_retry_after(s: &str) -> Option<u64> {
    s.trim().parse::<u64>().ok().map(|v| v.min(MAX_SECS))
}

/// Whole seconds, rounded up, at least 1 (for user-facing countdowns).
pub fn ceil_secs(d: Duration) -> u64 {
    let s = d.as_secs() + u64::from(d.subsec_nanos() > 0);
    s.max(1)
}

// ---------------------------------------------------------------------------------------------
// Limiter
// ---------------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Window {
    rule: String,
    max_hits: u32,
    period: Duration,
    /// Request times inside the window, oldest first.
    hits: VecDeque<Instant>,
}

impl Window {
    fn new(rule: &str, r: &Rule) -> Self {
        Self {
            rule: rule.to_owned(),
            max_hits: r.max_hits,
            period: Duration::from_secs(r.period_s),
            hits: VecDeque::new(),
        }
    }

    fn prune(&mut self, now: Instant) {
        while let Some(&t) = self.hits.front() {
            if now.saturating_duration_since(t) >= self.period {
                self.hits.pop_front();
            } else {
                break;
            }
        }
    }

    /// Hits allowed locally: one below the server maximum (safety margin), unless that would
    /// make the window unusable.
    fn allowed(&self) -> usize {
        let max = self.max_hits as usize;
        if max > 1 { max - 1 } else { max }
    }

    /// Time until one more request fits in this window (zero if it fits now).
    fn wait(&self, now: Instant) -> Duration {
        let allowed = self.allowed();
        let n = self.hits.len();
        if n < allowed {
            return Duration::ZERO;
        }
        // Need n + 1 - allowed of the oldest hits to expire.
        let k = n + 1 - allowed;
        if k > n {
            // allowed == 0: the window can never take a request; wait a full period.
            return self.period;
        }
        match self.hits[k - 1].checked_add(self.period) {
            Some(expires) => expires.saturating_duration_since(now),
            None => self.period,
        }
    }
}

/// Outcome of [`Limiter::check`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Decision {
    /// A request may be sent now.
    Ready,
    /// A request may be sent after this long.
    Wait(Duration),
    /// Locked out (penalty or 429) for this many seconds.
    Blocked { retry_after_s: u64 },
}

/// Sliding-window limiter for one policy. Pure: all methods take the current time.
#[derive(Debug, Clone)]
pub struct Limiter {
    windows: Vec<Window>,
    blocked_until: Option<Instant>,
    learned: bool,
}

impl Limiter {
    /// Limiter with the given (rule set name, rules) windows; not yet `learned`.
    pub fn new(rule_sets: &[(&str, &[Rule])]) -> Self {
        let windows = rule_sets
            .iter()
            .flat_map(|(name, rules)| rules.iter().map(move |r| Window::new(name, r)))
            .collect();
        Self { windows, blocked_until: None, learned: false }
    }

    /// Limiter with the rules of a response (no hits, not marked learned until `apply`).
    pub fn from_info(info: &RateLimitInfo) -> Self {
        let sets: Vec<(&str, &[Rule])> = info
            .rule_sets
            .iter()
            .filter(|rs| !rs.rules.is_empty())
            .map(|rs| (rs.name.as_str(), rs.rules.as_slice()))
            .collect();
        Self::new(&sets)
    }

    /// Built-in conservative search rules.
    pub fn initial_search() -> Self {
        Self::new(&[(INITIAL_RULE_NAME, INITIAL_SEARCH_RULES)])
    }

    /// Built-in conservative fetch rules.
    pub fn initial_fetch() -> Self {
        Self::new(&[(INITIAL_RULE_NAME, INITIAL_FETCH_RULES)])
    }

    /// True once rules from a server response replaced the built-in ones.
    pub fn is_learned(&self) -> bool {
        self.learned
    }

    /// Current windows as (rule set name, max_hits, period_s, local hits) after pruning.
    pub fn windows(&mut self, now: Instant) -> Vec<(String, u32, u64, usize)> {
        self.windows
            .iter_mut()
            .map(|w| {
                w.prune(now);
                (w.rule.clone(), w.max_hits, w.period.as_secs(), w.hits.len())
            })
            .collect()
    }

    /// Can a request be sent at `now`?
    pub fn check(&mut self, now: Instant) -> Decision {
        if let Some(until) = self.blocked_until {
            if until > now {
                return Decision::Blocked { retry_after_s: ceil_secs(until - now) };
            }
            self.blocked_until = None;
        }
        let mut wait = Duration::ZERO;
        for w in &mut self.windows {
            w.prune(now);
            wait = wait.max(w.wait(now));
        }
        if wait.is_zero() { Decision::Ready } else { Decision::Wait(wait) }
    }

    /// True when not blocked and no window has used more than half of its allowed hits.
    pub fn at_most_half_used(&mut self, now: Instant) -> bool {
        if self.blocked_until.is_some_and(|until| until > now) {
            return false;
        }
        self.windows.iter_mut().all(|w| {
            w.prune(now);
            w.hits.len() * 2 <= w.allowed()
        })
    }

    /// Record a request sent at `now` in every window.
    pub fn record(&mut self, now: Instant) {
        for w in &mut self.windows {
            w.prune(now);
            w.hits.push_back(now);
        }
    }

    /// Move the most recent hit of every window to `now` (called when the response arrives:
    /// the server counted the request somewhere between send and now, so assuming "now" is the
    /// conservative choice).
    pub fn touch_last(&mut self, now: Instant) {
        for w in &mut self.windows {
            if let Some(last) = w.hits.back_mut()
                && *last < now
            {
                *last = now;
            }
        }
    }

    /// Block all requests for `secs` from `now` (extends, never shortens, an existing block).
    pub fn block(&mut self, now: Instant, secs: u64) {
        if secs == 0 {
            return;
        }
        let until = now + Duration::from_secs(secs.min(MAX_SECS));
        self.blocked_until = Some(match self.blocked_until {
            Some(prev) if prev > until => prev,
            _ => until,
        });
    }

    /// Apply the rate-limit headers of a response received at `now`: adopt rules, reconcile
    /// hit counts with the server state, and honour active penalties.
    pub fn apply(&mut self, now: Instant, info: &RateLimitInfo) {
        // Adopt the rules only if every listed rule set was understood: a partially parsed
        // header would silently drop windows, so keep the previous rules instead.
        if !info.rule_sets.is_empty() && info.rule_sets.iter().all(|rs| !rs.rules.is_empty()) {
            let new_rules: Vec<(&str, &[Rule])> =
                info.rule_sets.iter().map(|rs| (rs.name.as_str(), rs.rules.as_slice())).collect();
            self.set_rules(now, &new_rules);
        }
        for rs in &info.rule_sets {
            for st in &rs.state {
                if st.active_penalty_s > 0 {
                    self.block(now, st.active_penalty_s);
                }
                let period = Duration::from_secs(st.period_s);
                let Some(w) = self
                    .windows
                    .iter_mut()
                    .find(|w| w.period == period && w.rule.eq_ignore_ascii_case(&rs.name))
                else {
                    continue;
                };
                w.prune(now);
                // Cap: beyond max_hits + 1 the window is full anyway; avoids huge allocations
                // on garbage values.
                let server_hits = (st.hits as usize).min(w.max_hits as usize + 1);
                while w.hits.len() < server_hits {
                    w.hits.push_back(now);
                }
            }
        }
    }

    /// Replace the windows with server rules, carrying hits over by (rule set, period). New
    /// windows without a match are seeded from the longest-period old window (pruned to the new
    /// period); the server state applied right after corrects any undercount.
    fn set_rules(&mut self, now: Instant, rule_sets: &[(&str, &[Rule])]) {
        let mut old = std::mem::take(&mut self.windows);
        for w in &mut old {
            w.prune(now);
        }
        let seed: VecDeque<Instant> =
            old.iter().max_by_key(|w| w.period).map(|w| w.hits.clone()).unwrap_or_default();
        let mut used = vec![false; old.len()];
        let mut windows = Vec::new();
        for (name, rules) in rule_sets {
            for r in rules.iter() {
                let mut w = Window::new(name, r);
                let matching = (0..old.len()).find(|&i| {
                    !used[i] && old[i].period == w.period && old[i].rule.eq_ignore_ascii_case(name)
                });
                match matching {
                    Some(i) => {
                        used[i] = true;
                        w.hits = std::mem::take(&mut old[i].hits);
                    }
                    None => w.hits = seed.clone(),
                }
                w.prune(now);
                windows.push(w);
            }
        }
        self.windows = windows;
        self.learned = true;
    }
}

// ---------------------------------------------------------------------------------------------
// Registry: request kind → policy → limiter
// ---------------------------------------------------------------------------------------------

/// What kind of trade request is being made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RequestKind {
    Search,
    Fetch,
    Exchange,
    Data,
}

type Shared = Arc<AsyncMutex<Limiter>>;

#[derive(Debug, Default)]
struct Registry {
    limiters: HashMap<String, Shared>,
    by_kind: HashMap<RequestKind, String>,
}

/// Permission to send one request. Holds the policy's lock until passed to
/// [`RateLimiters::complete`] (or dropped, e.g. on a network error).
pub struct Permit {
    kind: RequestKind,
    held: Option<(String, OwnedMutexGuard<Limiter>)>,
}

impl Permit {
    /// Policy this request was checked against (`None` = unlimited).
    pub fn policy(&self) -> Option<&str> {
        self.held.as_ref().map(|(p, _)| p.as_str())
    }
}

/// All limiters of one client.
pub struct RateLimiters {
    clock: Arc<dyn Clock>,
    registry: Mutex<Registry>,
}

impl RateLimiters {
    pub fn new(clock: Arc<dyn Clock>) -> Self {
        let mut reg = Registry::default();
        let mut add = |kind: RequestKind, policy: &str, lim: Limiter| {
            reg.limiters.insert(policy.to_owned(), Arc::new(AsyncMutex::new(lim)));
            reg.by_kind.insert(kind, policy.to_owned());
        };
        add(RequestKind::Search, SEARCH_POLICY, Limiter::initial_search());
        add(RequestKind::Fetch, FETCH_POLICY, Limiter::initial_fetch());
        // Unknown until the first response; be as careful as with searches.
        add(RequestKind::Exchange, EXCHANGE_PROVISIONAL_POLICY, Limiter::initial_search());
        Self { clock, registry: Mutex::new(reg) }
    }

    pub fn clock(&self) -> &Arc<dyn Clock> {
        &self.clock
    }

    /// Policy currently used for `kind` (`None` = not rate limited).
    pub fn policy_for(&self, kind: RequestKind) -> Option<String> {
        lock(&self.registry).by_kind.get(&kind).cloned()
    }

    /// Snapshot of a policy's limiter (for diagnostics and tests).
    pub async fn snapshot(&self, policy: &str) -> Option<Limiter> {
        let lim = lock(&self.registry).limiters.get(policy).cloned()?;
        let guard = lim.lock().await;
        Some(guard.clone())
    }

    /// True when the policy of `kind` has used at most half of every window, so an optional
    /// request does not crowd out the ones that follow.
    pub async fn has_headroom(&self, kind: RequestKind) -> bool {
        let lim = {
            let reg = lock(&self.registry);
            reg.by_kind.get(&kind).and_then(|p| reg.limiters.get(p).cloned())
        };
        match lim {
            Some(lim) => lim.lock().await.at_most_half_used(self.clock.now()),
            None => true,
        }
    }

    /// Wait for permission to send a request of `kind`: sleeps for short waits (≤ 10 s),
    /// returns `RateLimited` for longer waits and while blocked. The returned permit holds the
    /// policy lock, so requests of one policy are strictly sequential.
    pub async fn acquire(&self, kind: RequestKind) -> Result<Permit, TradeError> {
        self.acquire_within(kind, MAX_SLEEP).await
    }

    /// Like [`RateLimiters::acquire`], but waits at most `max_wait` (capped at [`MAX_SLEEP`]);
    /// a longer wait is returned as `RateLimited`.
    pub async fn acquire_within(&self, kind: RequestKind, max_wait: Duration) -> Result<Permit, TradeError> {
        let max_wait = max_wait.min(MAX_SLEEP);
        let found = {
            let reg = lock(&self.registry);
            reg.by_kind.get(&kind).and_then(|p| reg.limiters.get(p).map(|l| (p.clone(), l.clone())))
        };
        let Some((policy, lim)) = found else {
            return Ok(Permit { kind, held: None });
        };
        // max_wait bounds the whole call, including time spent queued behind other callers.
        let started = self.clock.now();
        let mut guard = lim.lock_owned().await;
        // A sleep always ends exactly when the earliest blocking hit expires, so one or two
        // rounds suffice; the bound only guards against a misbehaving clock.
        for _ in 0..8 {
            let now = self.clock.now();
            match guard.check(now) {
                Decision::Ready => {
                    guard.record(now);
                    return Ok(Permit { kind, held: Some((policy, guard)) });
                }
                Decision::Blocked { retry_after_s } => {
                    return Err(TradeError::RateLimited { retry_after_s });
                }
                Decision::Wait(d) if now.saturating_duration_since(started) + d <= max_wait => {
                    tracing::debug!("rate limit {policy}: waiting {d:?}");
                    self.clock.sleep(d).await;
                }
                Decision::Wait(d) => {
                    return Err(TradeError::RateLimited { retry_after_s: ceil_secs(d) });
                }
            }
        }
        Err(TradeError::RateLimited { retry_after_s: 1 })
    }

    /// Feed a response's headers back. Returns the lockout in seconds if the response was a
    /// 429 (from `Retry-After`, else the largest active penalty, else 60 s).
    pub async fn complete(&self, permit: Permit, headers: &HeaderMap, status: u16) -> Option<u64> {
        let now = self.clock.now();
        let info = RateLimitInfo::from_headers(headers);
        let retry = (status == 429).then(|| {
            info.retry_after_s
                .filter(|&s| s > 0)
                .or_else(|| Some(info.max_active_penalty_s()).filter(|&s| s > 0))
                .unwrap_or(DEFAULT_RETRY_AFTER_S)
        });
        let Permit { kind, held } = permit;
        let finish = |lim: &mut Limiter| {
            lim.apply(now, &info);
            if let Some(r) = retry {
                lim.block(now, r);
            }
        };

        // A 429 for a kind without a limiter and without a policy header still has to block
        // that kind: give it a limiter of its own.
        let reported_policy = info
            .policy
            .clone()
            .or_else(|| (held.is_none() && retry.is_some()).then(|| format!("{kind:?} (no policy header)")));

        match (held, reported_policy.as_deref()) {
            // No policy header: update the limiter we hold.
            (Some((_, mut guard)), None) => {
                guard.touch_last(now);
                finish(&mut guard);
            }
            // Expected policy: update the limiter we hold.
            (Some((held_policy, mut guard)), Some(reported)) if reported == held_policy => {
                guard.touch_last(now);
                finish(&mut guard);
            }
            // No limiter and no policy reported: nothing to learn.
            (None, None) => {}
            // The server reports a policy different from the one we used (or the request was
            // unlimited so far): switch this kind to the reported policy.
            (held, Some(reported)) => {
                let reported = reported.to_owned();
                let donor = held.and_then(|(_, mut guard)| {
                    guard.touch_last(now);
                    // A provisional limiter's history belongs to the real policy; a learned one
                    // is a different real policy and keeps its (conservative) extra hit.
                    (!guard.is_learned()).then(|| guard.clone())
                    // guard dropped here, before any other limiter is locked
                });
                let (lim, created) = {
                    let mut reg = lock(&self.registry);
                    let old_policy = reg.by_kind.insert(kind, reported.clone());
                    let (lim, created) = match reg.limiters.get(&reported) {
                        Some(l) => (l.clone(), false),
                        None => {
                            let initial = donor.clone().unwrap_or_else(|| Limiter::from_info(&info));
                            let l = Arc::new(AsyncMutex::new(initial));
                            reg.limiters.insert(reported.clone(), l.clone());
                            (l, true)
                        }
                    };
                    // Drop limiters no kind refers to any more (the provisional one).
                    if let Some(old) = old_policy
                        && old != reported
                        && !reg.by_kind.values().any(|p| *p == old)
                    {
                        reg.limiters.remove(&old);
                    }
                    (lim, created)
                };
                let mut guard = lim.lock().await;
                // A donor already contains this request; otherwise record it now.
                if !(created && donor.is_some()) {
                    guard.record(now);
                }
                finish(&mut guard);
            }
        }
        retry
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderName, HeaderValue};

    /// Parse a captured `curl -i` style header dump into a HeaderMap.
    fn headers_from_dump(dump: &str) -> HeaderMap {
        let mut map = HeaderMap::new();
        for line in dump.lines().skip(1) {
            let Some((k, v)) = line.split_once(':') else { continue };
            map.append(
                HeaderName::from_bytes(k.trim().as_bytes()).unwrap(),
                HeaderValue::from_str(v.trim()).unwrap(),
            );
        }
        map
    }

    fn hm(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (k, v) in pairs {
            map.append(HeaderName::from_bytes(k.as_bytes()).unwrap(), HeaderValue::from_str(v).unwrap());
        }
        map
    }

    fn rule(max_hits: u32, period_s: u64, penalty_s: u64) -> Rule {
        Rule { max_hits, period_s, penalty_s }
    }

    fn st(hits: u32, period_s: u64, active_penalty_s: u64) -> RuleState {
        RuleState { hits, period_s, active_penalty_s }
    }

    const S: fn(u64) -> Duration = Duration::from_secs;

    #[test]
    fn parses_captured_search_headers() {
        let info = RateLimitInfo::from_headers(&headers_from_dump(include_str!(
            "../../tests/data/trade_search_headers.txt"
        )));
        assert_eq!(info.policy.as_deref(), Some(SEARCH_POLICY));
        assert_eq!(
            info.rule_sets,
            vec![RuleSet {
                name: "Ip".into(),
                rules: vec![rule(5, 10, 60), rule(15, 60, 300), rule(30, 300, 1800), rule(600, 21600, 3600)],
                state: vec![st(1, 10, 0), st(2, 60, 0), st(2, 300, 0), st(2, 21600, 0)],
            }]
        );
        assert_eq!(info.retry_after_s, None);
        assert_eq!(info.max_active_penalty_s(), 0);
    }

    #[test]
    fn parses_captured_fetch_headers() {
        let info = RateLimitInfo::from_headers(&headers_from_dump(include_str!(
            "../../tests/data/trade_fetch_headers.txt"
        )));
        assert_eq!(info.policy.as_deref(), Some(FETCH_POLICY));
        assert_eq!(info.rule_sets.len(), 1);
        assert_eq!(info.rule_sets[0].name, "Ip");
        assert_eq!(
            info.rule_sets[0].rules,
            vec![rule(12, 4, 10), rule(16, 12, 300), rule(50, 300, 300), rule(1000, 21600, 1800)]
        );
        assert_eq!(info.rule_sets[0].state, vec![st(1, 4, 0), st(1, 12, 0), st(1, 300, 0), st(1, 21600, 0)]);
    }

    #[test]
    fn parses_multiple_rule_sets_and_retry_after() {
        let info = RateLimitInfo::from_headers(&hm(&[
            ("X-Rate-Limit-Policy", "p"),
            ("X-Rate-Limit-Rules", "Ip, Account"),
            ("X-Rate-Limit-Ip", "5:10:60"),
            ("X-Rate-Limit-Ip-State", "6:10:60"),
            ("X-Rate-Limit-Account", "3:5:10,10:60:120"),
            ("X-Rate-Limit-Account-State", "1:5:0,2:60:0"),
            ("Retry-After", "60"),
        ]));
        assert_eq!(info.rule_sets.len(), 2);
        assert_eq!(info.rule_sets[1].name, "Account");
        assert_eq!(info.rule_sets[1].rules, vec![rule(3, 5, 10), rule(10, 60, 120)]);
        assert_eq!(info.rule_sets[1].state, vec![st(1, 5, 0), st(2, 60, 0)]);
        assert_eq!(info.retry_after_s, Some(60));
        assert_eq!(info.max_active_penalty_s(), 60);
    }

    #[test]
    fn rejects_malformed_values() {
        assert_eq!(parse_rules("5:10"), None);
        assert_eq!(parse_rules("5:10:60:1"), None);
        assert_eq!(parse_rules("5:x:60"), None);
        assert_eq!(parse_rules("5:10:60,"), None);
        assert_eq!(parse_rules("5:0:60"), None, "zero period");
        assert_eq!(parse_rules(""), None);
        assert_eq!(parse_rules(" 5 : 10 : 60 , 1:2:3 "), Some(vec![rule(5, 10, 60), rule(1, 2, 3)]));
        assert_eq!(parse_state("1:10:0"), Some(vec![st(1, 10, 0)]));
        assert_eq!(parse_state("-1:10:0"), None);
        assert_eq!(parse_retry_after(" 30 "), Some(30));
        assert_eq!(parse_retry_after("Wed, 21 Oct 2015 07:28:00 GMT"), None);
        assert_eq!(parse_retry_after("99999999999999"), Some(MAX_SECS));
        // Malformed rule header: rule set kept, rules empty (limiter keeps previous rules).
        let info =
            RateLimitInfo::from_headers(&hm(&[("X-Rate-Limit-Rules", "Ip"), ("X-Rate-Limit-Ip", "garbage")]));
        assert_eq!(info.rule_sets, vec![RuleSet { name: "Ip".into(), rules: vec![], state: vec![] }]);
        assert!(RateLimitInfo::from_headers(&HeaderMap::new()).is_empty());
    }

    #[test]
    fn ceil_secs_rounds_up_with_minimum_one() {
        assert_eq!(ceil_secs(Duration::ZERO), 1);
        assert_eq!(ceil_secs(Duration::from_millis(1)), 1);
        assert_eq!(ceil_secs(S(5)), 5);
        assert_eq!(ceil_secs(Duration::from_millis(5001)), 6);
    }

    #[test]
    fn window_full_requires_wait_with_safety_margin() {
        let t0 = Instant::now();
        // 4:10 → 3 allowed locally.
        let mut l = Limiter::new(&[("Ip", &[rule(4, 10, 0)])]);
        for i in 0..3 {
            let now = t0 + S(i);
            assert_eq!(l.check(now), Decision::Ready, "request {i}");
            l.record(now);
        }
        // Fourth request at t=3: oldest hit (t=0) expires at t=10.
        assert_eq!(l.check(t0 + S(3)), Decision::Wait(S(7)));
        assert_eq!(l.check(t0 + Duration::from_millis(9500)), Decision::Wait(Duration::from_millis(500)));
        // Exactly at expiry the hit is out of the window.
        assert_eq!(l.check(t0 + S(10)), Decision::Ready);
    }

    #[test]
    fn wait_is_max_over_all_windows() {
        let t0 = Instant::now();
        let mut l = Limiter::new(&[("Ip", &[rule(10, 5, 0), rule(3, 60, 0)])]);
        l.record(t0);
        l.record(t0 + S(1));
        // 60 s window: 2 allowed, both used; oldest expires at t=60.
        assert_eq!(l.check(t0 + S(2)), Decision::Wait(S(58)));
    }

    #[test]
    fn needs_several_expiries_when_over_allowance() {
        let t0 = Instant::now();
        let mut l = Limiter::new(&[("Ip", &[rule(5, 10, 0)])]);
        // Server state says 6 hits (e.g. other clients on the IP): 4 allowed, so 3 must expire.
        for i in 0..6 {
            l.record(t0 + S(i));
        }
        assert_eq!(l.check(t0 + S(6)), Decision::Wait(S(6))); // third hit (t=2) expires at t=12
    }

    #[test]
    fn single_hit_window_has_no_margin_and_zero_max_never_passes() {
        let t0 = Instant::now();
        let mut l = Limiter::new(&[("Ip", &[rule(1, 5, 0)])]);
        assert_eq!(l.check(t0), Decision::Ready);
        l.record(t0);
        assert_eq!(l.check(t0 + S(1)), Decision::Wait(S(4)));
        let mut z = Limiter::new(&[("Ip", &[rule(0, 30, 0)])]);
        assert_eq!(z.check(t0), Decision::Wait(S(30)));
    }

    #[test]
    fn active_penalty_blocks_until_expiry() {
        let t0 = Instant::now();
        let mut l = Limiter::initial_search();
        l.record(t0);
        let info = RateLimitInfo::from_headers(&hm(&[
            ("X-Rate-Limit-Policy", SEARCH_POLICY),
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "5:10:60"),
            ("X-Rate-Limit-Ip-State", "6:10:60"),
        ]));
        l.apply(t0, &info);
        assert_eq!(l.check(t0 + S(1)), Decision::Blocked { retry_after_s: 59 });
        assert_eq!(l.check(t0 + Duration::from_millis(59_500)), Decision::Blocked { retry_after_s: 1 });
        // After the penalty the window (synthetic hits at t0) has expired too.
        assert_eq!(l.check(t0 + S(60)), Decision::Ready);
    }

    #[test]
    fn block_extends_but_never_shortens() {
        let t0 = Instant::now();
        let mut l = Limiter::new(&[]);
        l.block(t0, 100);
        l.block(t0, 10);
        assert_eq!(l.check(t0), Decision::Blocked { retry_after_s: 100 });
        l.block(t0, 0);
        assert_eq!(l.check(t0 + S(100)), Decision::Ready);
    }

    #[test]
    fn server_state_higher_than_local_is_trusted() {
        let t0 = Instant::now();
        let mut l = Limiter::initial_search();
        l.record(t0);
        // Live headers say 2 hits in 60/300/21600 windows (another client on the same IP).
        let info = RateLimitInfo::from_headers(&headers_from_dump(include_str!(
            "../../tests/data/trade_search_headers.txt"
        )));
        l.apply(t0, &info);
        assert!(l.is_learned());
        assert_eq!(
            l.windows(t0),
            vec![
                ("Ip".to_string(), 5, 10, 1),
                ("Ip".to_string(), 15, 60, 2),
                ("Ip".to_string(), 30, 300, 2),
                ("Ip".to_string(), 600, 21600, 2),
            ]
        );
    }

    #[test]
    fn server_state_lower_than_local_keeps_local() {
        let t0 = Instant::now();
        let mut l = Limiter::new(&[("Ip", &[rule(5, 10, 60)])]);
        for i in 0..3 {
            l.record(t0 + S(i));
        }
        let info = RateLimitInfo::from_headers(&hm(&[
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "5:10:60"),
            ("X-Rate-Limit-Ip-State", "1:10:0"),
        ]));
        l.apply(t0 + S(3), &info);
        assert_eq!(l.windows(t0 + S(3)), vec![("Ip".to_string(), 5, 10, 3)]);
    }

    #[test]
    fn reconciliation_reaching_the_margin_makes_caller_wait() {
        let t0 = Instant::now();
        let mut l = Limiter::new(&[("Ip", &[rule(5, 10, 60)])]);
        l.record(t0);
        let info = RateLimitInfo::from_headers(&hm(&[
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "5:10:60"),
            ("X-Rate-Limit-Ip-State", "4:10:0"),
        ]));
        l.apply(t0 + S(1), &info);
        // 4 hits (1 real + 3 synthetic at t=1), 4 allowed → wait until the real one expires.
        assert_eq!(l.check(t0 + S(2)), Decision::Wait(S(8)));
    }

    #[test]
    fn synthetic_hits_are_capped() {
        let t0 = Instant::now();
        let mut l = Limiter::new(&[("Ip", &[rule(5, 10, 60)])]);
        let info = RateLimitInfo::from_headers(&hm(&[
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "5:10:60"),
            ("X-Rate-Limit-Ip-State", "4000000000:10:0"),
        ]));
        l.apply(t0, &info);
        assert_eq!(l.windows(t0), vec![("Ip".to_string(), 5, 10, 6)]);
    }

    #[test]
    fn learning_rules_carries_hits_and_seeds_new_windows() {
        let t0 = Instant::now();
        let mut l = Limiter::initial_fetch(); // 4, 12, 300
        l.record(t0);
        l.record(t0 + S(5));
        let info = RateLimitInfo::from_headers(&hm(&[
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "12:4:10,16:12:300,50:300:300,1000:21600:1800"),
        ]));
        l.apply(t0 + S(6), &info);
        assert_eq!(
            l.windows(t0 + S(6)),
            vec![
                ("Ip".to_string(), 12, 4, 1),
                ("Ip".to_string(), 16, 12, 2),
                ("Ip".to_string(), 50, 300, 2),
                ("Ip".to_string(), 1000, 21600, 2), // seeded from the 300 s window
            ]
        );
        // Malformed or missing rule headers keep the learned rules.
        l.apply(t0 + S(7), &RateLimitInfo::default());
        assert_eq!(l.windows(t0 + S(7)).len(), 4);
        let partial = RateLimitInfo::from_headers(&hm(&[
            ("X-Rate-Limit-Rules", "Ip,Account"),
            ("X-Rate-Limit-Ip", "5:10:60"),
            ("X-Rate-Limit-Account", "garbage"),
        ]));
        l.apply(t0 + S(7), &partial);
        assert_eq!(l.windows(t0 + S(7)).len(), 4, "partially understood rules are not adopted");
        let both = RateLimitInfo::from_headers(&hm(&[
            ("X-Rate-Limit-Rules", "Ip,Account"),
            ("X-Rate-Limit-Ip", "5:10:60"),
            ("X-Rate-Limit-Account", "3:5:60"),
        ]));
        l.apply(t0 + S(7), &both);
        assert_eq!(
            l.windows(t0 + S(7)),
            vec![("Ip".to_string(), 5, 10, 2), ("Account".to_string(), 3, 5, 1)],
            "Account 5 s window seeded from the longest old window (21600 s), pruned to 5 s"
        );
    }

    #[test]
    fn touch_last_moves_latest_hit_forward() {
        let t0 = Instant::now();
        let mut l = Limiter::new(&[("Ip", &[rule(2, 10, 0)])]);
        l.record(t0);
        l.touch_last(t0 + S(3));
        // 1 allowed, used; the hit now counts from t=3.
        assert_eq!(l.check(t0 + S(4)), Decision::Wait(S(9)));
    }

    fn registry() -> (Arc<ManualClock>, RateLimiters) {
        let clock = Arc::new(ManualClock::new());
        let rl = RateLimiters::new(clock.clone());
        (clock, rl)
    }

    #[tokio::test]
    async fn acquire_sleeps_for_short_waits_and_refuses_long_ones() {
        let (clock, rl) = registry();
        // Fetch initial 10:4 → 9 allowed per 4 s.
        for _ in 0..9 {
            let p = rl.acquire(RequestKind::Fetch).await.unwrap();
            assert_eq!(p.policy(), Some(FETCH_POLICY));
            drop(p);
            clock.advance(Duration::from_millis(100));
        }
        // 10th at t=0.9 s: oldest (t=0) expires at t=4 → 3.1 s ≤ MAX_SLEEP → sleeps.
        let p = rl.acquire(RequestKind::Fetch).await.unwrap();
        drop(p);
        assert_eq!(clock.slept(), vec![Duration::from_millis(3100)]);

        // Searches: initial 4:10 and 12:60 → 3 per 10 s (slept through), 11 per 60 s.
        for _ in 0..11 {
            drop(rl.acquire(RequestKind::Search).await.unwrap());
        }
        // 12th: the 60 s window frees up only after much longer than MAX_SLEEP → refused.
        match rl.acquire(RequestKind::Search).await {
            Err(TradeError::RateLimited { retry_after_s }) => {
                assert!(retry_after_s > MAX_SLEEP.as_secs() && retry_after_s <= 60, "{retry_after_s}")
            }
            other => panic!("expected RateLimited, got {:?}", other.map(|p| p.policy().map(str::to_owned))),
        }
        assert!(clock.slept().iter().all(|d| *d <= MAX_SLEEP));
    }

    #[tokio::test]
    async fn headroom_ends_at_half_of_a_window() {
        let (clock, rl) = registry();
        assert!(rl.has_headroom(RequestKind::Fetch).await);
        // Fetch initial 10:4 → 9 allowed per 4 s: 4 hits leave headroom, 5 do not.
        for _ in 0..4 {
            drop(rl.acquire(RequestKind::Fetch).await.unwrap());
        }
        assert!(rl.has_headroom(RequestKind::Fetch).await);
        drop(rl.acquire(RequestKind::Fetch).await.unwrap());
        assert!(!rl.has_headroom(RequestKind::Fetch).await);
        // Searches have their own windows.
        assert!(rl.has_headroom(RequestKind::Search).await);
        clock.advance(Duration::from_secs(4));
        assert!(rl.has_headroom(RequestKind::Fetch).await);
    }

    #[tokio::test]
    async fn acquire_within_refuses_waits_beyond_its_budget() {
        let (clock, rl) = registry();
        for _ in 0..3 {
            drop(rl.acquire(RequestKind::Search).await.unwrap());
        }
        // The 4th search needs the 10 s window: 10 s ≤ MAX_SLEEP, but more than 2 s.
        match rl.acquire_within(RequestKind::Search, Duration::from_secs(2)).await {
            Err(TradeError::RateLimited { retry_after_s }) => assert_eq!(retry_after_s, 10),
            other => panic!("expected RateLimited, got {:?}", other.map(|p| p.policy().map(str::to_owned))),
        }
        assert!(clock.slept().is_empty());
        drop(rl.acquire(RequestKind::Search).await.unwrap());
        assert_eq!(clock.slept(), vec![Duration::from_secs(10)]);
    }

    #[tokio::test]
    async fn data_is_unlimited_until_headers_name_a_policy() {
        let (_clock, rl) = registry();
        let p = rl.acquire(RequestKind::Data).await.unwrap();
        assert_eq!(p.policy(), None);
        assert_eq!(rl.complete(p, &HeaderMap::new(), 200).await, None);
        assert_eq!(rl.policy_for(RequestKind::Data), None);
        let p = rl.acquire(RequestKind::Data).await.unwrap();
        let h = hm(&[
            ("X-Rate-Limit-Policy", "data-limit"),
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "2:30:60"),
            ("X-Rate-Limit-Ip-State", "1:30:0"),
        ]);
        rl.complete(p, &h, 200).await;
        assert_eq!(rl.policy_for(RequestKind::Data).as_deref(), Some("data-limit"));
        // 2:30 → 1 allowed and used → 30 s wait (> MAX_SLEEP) → RateLimited.
        assert!(matches!(
            rl.acquire(RequestKind::Data).await,
            Err(TradeError::RateLimited { retry_after_s: 30 })
        ));
    }

    #[tokio::test]
    async fn status_429_without_headers_blocks_an_unlimited_kind() {
        let (clock, rl) = registry();
        let p = rl.acquire(RequestKind::Data).await.unwrap();
        assert_eq!(rl.complete(p, &HeaderMap::new(), 429).await, Some(DEFAULT_RETRY_AFTER_S));
        assert!(matches!(
            rl.acquire(RequestKind::Data).await,
            Err(TradeError::RateLimited { retry_after_s: DEFAULT_RETRY_AFTER_S })
        ));
        // Other kinds are unaffected; after the block, data is unlimited again.
        drop(rl.acquire(RequestKind::Search).await.unwrap());
        clock.advance(S(DEFAULT_RETRY_AFTER_S));
        for _ in 0..20 {
            drop(rl.acquire(RequestKind::Data).await.unwrap());
        }
    }

    #[tokio::test]
    async fn exchange_learns_policy_and_keeps_history() {
        let (clock, rl) = registry();
        assert_eq!(rl.policy_for(RequestKind::Exchange).as_deref(), Some(EXCHANGE_PROVISIONAL_POLICY));
        let p = rl.acquire(RequestKind::Exchange).await.unwrap();
        clock.advance(S(1));
        let h = hm(&[
            ("X-Rate-Limit-Policy", "trade-exchange-request-limit"),
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "7:15:60,15:90:120"),
            ("X-Rate-Limit-Ip-State", "1:15:0,1:90:0"),
        ]);
        rl.complete(p, &h, 200).await;
        assert_eq!(rl.policy_for(RequestKind::Exchange).as_deref(), Some("trade-exchange-request-limit"));
        assert!(rl.snapshot(EXCHANGE_PROVISIONAL_POLICY).await.is_none(), "provisional limiter removed");
        let mut snap = rl.snapshot("trade-exchange-request-limit").await.unwrap();
        assert!(snap.is_learned());
        // One hit (from the provisional limiter, not double counted).
        assert_eq!(
            snap.windows(clock.now()),
            vec![("Ip".to_string(), 7, 15, 1), ("Ip".to_string(), 15, 90, 1)]
        );
    }

    #[tokio::test]
    async fn exchange_sharing_the_search_policy_merges_into_it() {
        let (clock, rl) = registry();
        let p = rl.acquire(RequestKind::Exchange).await.unwrap();
        let h = hm(&[
            ("X-Rate-Limit-Policy", SEARCH_POLICY),
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "5:10:60"),
            ("X-Rate-Limit-Ip-State", "1:10:0"),
        ]);
        rl.complete(p, &h, 200).await;
        assert_eq!(rl.policy_for(RequestKind::Exchange).as_deref(), Some(SEARCH_POLICY));
        let mut snap = rl.snapshot(SEARCH_POLICY).await.unwrap();
        assert_eq!(snap.windows(clock.now()), vec![("Ip".to_string(), 5, 10, 1)]);
    }

    #[tokio::test]
    async fn status_429_blocks_with_retry_after_or_penalty() {
        let (clock, rl) = registry();
        let p = rl.acquire(RequestKind::Search).await.unwrap();
        let h = hm(&[("Retry-After", "30")]);
        assert_eq!(rl.complete(p, &h, 429).await, Some(30));
        assert!(matches!(
            rl.acquire(RequestKind::Search).await,
            Err(TradeError::RateLimited { retry_after_s: 30 })
        ));
        // Fetch is a different policy and unaffected.
        drop(rl.acquire(RequestKind::Fetch).await.unwrap());

        clock.advance(S(30));
        let p = rl.acquire(RequestKind::Search).await.unwrap();
        let h = hm(&[
            ("X-Rate-Limit-Policy", SEARCH_POLICY),
            ("X-Rate-Limit-Rules", "Ip"),
            ("X-Rate-Limit-Ip", "5:10:60"),
            ("X-Rate-Limit-Ip-State", "6:10:45"),
        ]);
        assert_eq!(rl.complete(p, &h, 429).await, Some(45));

        clock.advance(S(45));
        let p = rl.acquire(RequestKind::Search).await.unwrap();
        assert_eq!(rl.complete(p, &HeaderMap::new(), 429).await, Some(DEFAULT_RETRY_AFTER_S));
    }

    #[tokio::test]
    async fn permit_serializes_requests_of_one_policy() {
        let (_clock, rl) = registry();
        let rl = Arc::new(rl);
        let p = rl.acquire(RequestKind::Search).await.unwrap();
        let rl2 = rl.clone();
        let second = tokio::spawn(async move { rl2.acquire(RequestKind::Search).await.map(|_| ()) });
        tokio::task::yield_now().await;
        tokio::time::sleep(Duration::from_millis(20)).await;
        assert!(!second.is_finished(), "second search must wait for the first to complete");
        rl.complete(p, &HeaderMap::new(), 200).await;
        second.await.unwrap().unwrap();
    }
}
