//! Response types for trade2. Deserialization must be tolerant: unknown fields ignored,
//! optional fields `Option`/`default`. Shapes taken from tests/data/trade_*_response.json.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct League {
    pub id: String,
    #[serde(default)]
    pub realm: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct SearchResponse {
    /// Search id, used for fetch and site links.
    pub id: String,
    /// Up to 100 result ids, ordered by the requested sort.
    #[serde(default)]
    pub result: Vec<String>,
    /// Total number of matches.
    #[serde(default)]
    pub total: u32,
    #[serde(default)]
    pub complexity: Option<u32>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FetchResponse {
    /// Entries can be null for listings that vanished between search and fetch.
    #[serde(default)]
    pub result: Vec<Option<FetchResult>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FetchResult {
    pub id: String,
    pub listing: FetchListing,
    /// Full item JSON; kept untyped because only a few fields are needed and it changes often.
    #[serde(default)]
    pub item: serde_json::Value,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct FetchListing {
    #[serde(default)]
    pub indexed: Option<String>,
    #[serde(default)]
    pub price: Option<ListingPrice>,
    #[serde(default)]
    pub account: Option<ListingAccount>,
    #[serde(default)]
    pub whisper: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ListingPrice {
    /// "~price" or "~b/o".
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    pub amount: f64,
    pub currency: String,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct ListingAccount {
    #[serde(default)]
    pub name: String,
    #[serde(rename = "lastCharacterName", default)]
    pub last_character_name: Option<String>,
    /// An object naming the league in captured listings of online sellers; what offline or
    /// AFK sellers get has not been captured.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub online: Option<serde_json::Value>,
}
