//! Currency icons shown next to prices.
//!
//! The images belong to Grinding Gear Games, so they are not shipped with the app. The trade
//! API's `data/static` lists an image path for every currency; the daemon downloads the ones
//! it needs from the official CDN into `~/.cache/<app>/icons/<id>.png` and the UI shows a
//! cached icon when one exists (plain text otherwise).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::config::Config;

/// Image host used by the official trade site.
pub const CDN: &str = "https://web.poecdn.com";

/// Currencies worth having before the first price check.
pub const COMMON: &[&str] = &[
    "exalted",
    "divine",
    "chaos",
    "regal",
    "alch",
    "annul",
    "vaal",
    "mirror",
    "chance",
    "aug",
    "transmute",
    "wisdom",
    "artificers",
    "gcp",
    "bauble",
    "fracturing-orb",
];

/// Largest icon accepted (the real ones are ~10 KB).
const MAX_BYTES: usize = 256 * 1024;

/// Directory holding the cached icons.
pub fn icon_dir() -> PathBuf {
    Config::cache_dir().join("icons")
}

/// Currency ids become file names, so only allow the characters trade ids use.
fn safe_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Path of the cached icon for `id` inside `dir`, if the id is usable as a file name.
pub fn icon_path_in(dir: &Path, id: &str) -> Option<PathBuf> {
    safe_id(id).then(|| dir.join(format!("{id}.png")))
}

/// Cached icon for a currency id, when it has been downloaded.
pub fn cached(id: &str) -> Option<PathBuf> {
    let p = icon_path_in(&icon_dir(), id)?;
    std::fs::metadata(&p).is_ok_and(|m| m.is_file() && m.len() > 0).then_some(p)
}

/// Currency id → CDN image path ("/gen/image/…png") from the trade `data/static` JSON.
/// Only paths under `/gen/image/` are kept, so the download URL always stays on the CDN.
pub fn image_paths(static_json: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    let Ok(v) = serde_json::from_str::<serde_json::Value>(static_json) else {
        return out;
    };
    let groups = v.get("result").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    for g in groups {
        let entries = g.get("entries").and_then(|e| e.as_array()).cloned().unwrap_or_default();
        for e in entries {
            let (Some(id), Some(img)) =
                (e.get("id").and_then(|x| x.as_str()), e.get("image").and_then(|x| x.as_str()))
            else {
                continue;
            };
            if safe_id(id) && img.starts_with("/gen/image/") && !img.contains("..") {
                out.entry(id.to_string()).or_insert_with(|| img.to_string());
            }
        }
    }
    out
}

fn is_png(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x89PNG\r\n\x1a\n")
}

static GLOBAL: std::sync::OnceLock<IconStore> = std::sync::OnceLock::new();

/// The daemon's icon store, once price data has loaded.
pub fn global() -> Option<&'static IconStore> {
    GLOBAL.get()
}

/// Install the daemon's icon store (first call wins) and return it.
pub fn install(store: IconStore) -> &'static IconStore {
    GLOBAL.get_or_init(|| store)
}

/// Currencies used by a price result (estimate, range and listings).
pub fn result_currencies(r: &crate::model::PriceResult) -> Vec<&str> {
    let mut v: Vec<&str> = Vec::new();
    for p in [&r.estimate, &r.low, &r.high, &r.equivalent].into_iter().flatten() {
        v.push(&p.currency);
    }
    for l in &r.listings {
        v.push(&l.price.currency);
        if let Some(n) = &l.normalized {
            v.push(&n.currency);
        }
    }
    v
}

/// Downloads currency icons into a directory.
pub struct IconStore {
    dir: PathBuf,
    base: String,
    paths: HashMap<String, String>,
    http: reqwest::Client,
}

impl IconStore {
    pub fn new(dir: PathBuf, base: &str, static_json: &str, user_agent: &str) -> anyhow::Result<Self> {
        let http = reqwest::Client::builder()
            .user_agent(crate::trade::client::sanitize_header_value(user_agent))
            .timeout(Duration::from_secs(5))
            .build()?;
        Ok(Self { dir, base: base.trim_end_matches('/').to_string(), paths: image_paths(static_json), http })
    }

    /// Whether a currency has a known image.
    pub fn knows(&self, id: &str) -> bool {
        self.paths.contains_key(id)
    }

    /// Download the icons in `ids` that are known and not cached yet. Failures are logged
    /// and skipped; the UI falls back to text.
    pub async fn ensure<'a>(&self, ids: impl IntoIterator<Item = &'a str>) {
        let mut seen = std::collections::HashSet::new();
        for id in ids {
            if !seen.insert(id) {
                continue;
            }
            let (Some(dest), Some(img)) = (icon_path_in(&self.dir, id), self.paths.get(id)) else {
                continue;
            };
            if dest.is_file() {
                continue;
            }
            if let Err(e) = self.download(&format!("{}{img}", self.base), &dest).await {
                tracing::debug!("currency icon {id}: {e}");
            }
        }
    }

    async fn download(&self, url: &str, dest: &Path) -> anyhow::Result<()> {
        let resp = self.http.get(url).send().await?.error_for_status()?;
        if resp.content_length().is_some_and(|n| n as usize > MAX_BYTES) {
            anyhow::bail!("too large");
        }
        let bytes = resp.bytes().await?;
        if bytes.len() > MAX_BYTES || !is_png(&bytes) {
            anyhow::bail!("not a PNG icon");
        }
        std::fs::create_dir_all(&self.dir)?;
        let tmp = dest.with_extension(format!("png.{}.tmp", std::process::id()));
        std::fs::write(&tmp, &bytes)?;
        std::fs::rename(&tmp, dest)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STATIC: &str = include_str!("../tests/data/trade_data_static.json");

    #[test]
    fn image_paths_from_static_data() {
        let p = image_paths(STATIC);
        assert!(p["exalted"].starts_with("/gen/image/"));
        assert!(p["divine"].ends_with("CurrencyModValues.png"));
        for id in COMMON.iter().take(6) {
            assert!(p.contains_key(*id), "{id} missing");
        }
    }

    #[test]
    fn rejects_unsafe_ids_and_paths() {
        assert!(icon_path_in(Path::new("/x"), "../etc").is_none());
        assert!(icon_path_in(Path::new("/x"), "Exalted").is_none());
        assert!(icon_path_in(Path::new("/x"), "").is_none());
        assert_eq!(icon_path_in(Path::new("/x"), "exalted").unwrap(), Path::new("/x/exalted.png"));
        let json = r#"{"result":[{"id":"C","entries":[
            {"id":"a","image":"https://evil/x.png"},
            {"id":"b","image":"/gen/image/../../x.png"},
            {"id":"c","image":"/gen/image/ok.png"}]}]}"#;
        let p = image_paths(json);
        assert_eq!(p.len(), 1);
        assert_eq!(p["c"], "/gen/image/ok.png");
        assert!(image_paths("not json").is_empty());
    }

    #[tokio::test]
    async fn ensure_downloads_png_and_skips_bad_responses() {
        use wiremock::matchers::path;
        use wiremock::{Mock, MockServer, ResponseTemplate};
        let server = MockServer::start().await;
        let png = b"\x89PNG\r\n\x1a\nrest".to_vec();
        Mock::given(path("/gen/image/a.png"))
            .respond_with(ResponseTemplate::new(200).set_body_bytes(png.clone()))
            .mount(&server)
            .await;
        Mock::given(path("/gen/image/b.png"))
            .respond_with(ResponseTemplate::new(200).set_body_string("<html>"))
            .mount(&server)
            .await;
        let json = r#"{"result":[{"id":"C","entries":[
            {"id":"a","image":"/gen/image/a.png"},
            {"id":"b","image":"/gen/image/b.png"},
            {"id":"missing","image":"/gen/image/m.png"}]}]}"#;
        let dir = std::env::temp_dir().join(format!("poepc-icons-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let store = IconStore::new(dir.clone(), &server.uri(), json, "test").unwrap();
        store.ensure(["a", "b", "missing", "unknown", "a"]).await;
        assert_eq!(std::fs::read(dir.join("a.png")).unwrap(), png);
        assert!(!dir.join("b.png").exists(), "non-PNG body must not be cached");
        assert!(!dir.join("missing.png").exists());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
