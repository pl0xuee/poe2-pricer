//! Header-driven rate limiter, one per `X-Rate-Limit-Policy` (owner: trade agent).
//!
//! Before the first response for a policy, use conservative built-in rules (see trade/mod.rs).
//! Never send a request that would exceed any window; if the required wait is short (≤ 2 s)
//! sleep, otherwise return `TradeError::RateLimited { retry_after_s }`. Honour `Retry-After`
//! and active penalties from `-State` headers.
