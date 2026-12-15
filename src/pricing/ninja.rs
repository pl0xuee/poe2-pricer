//! poe.ninja PoE2 exchange overview cache and currency conversion rates (owner: pricing agent).
//!
//! Verified 2026-12-14: GET {ninja_api}/exchange/current/overview?league={league}&type={type}
//! (see tests/data/ninja_exchange_currency.json). Leagues: GET {ninja_api}/leagues.
//! Types (from trade data/static ids and poe.ninja): Currency, Fragments, Runes, Essences,
//! Expedition, Delirium, Breach, Ritual, Abyss, UncutGems, LineageSupportGems, ... — verify
//! each against the live API before relying on it. Cache 1 h per type; at most one request
//! per type per hour.
