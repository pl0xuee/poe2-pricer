//! Fixture corpus tests: every `tests/fixtures/*.txt` is parsed, enriched with the captured
//! trade data in `tests/data/`, and snapshotted. A coverage test checks that almost every
//! modifier gets a trade stat id.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use poe2_pricer::model::{Item, ModSource};
use poe2_pricer::parser::{DerivedStats, ParseContext, ParseError, derived_stats, parse_item};
use serde::Serialize;

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn ctx() -> &'static ParseContext {
    static CTX: OnceLock<ParseContext> = OnceLock::new();
    CTX.get_or_init(|| {
        let stats = std::fs::read_to_string(root().join("tests/data/trade_data_stats.json")).unwrap();
        let items = std::fs::read_to_string(root().join("tests/data/trade_data_items.json")).unwrap();
        ParseContext::from_trade_json(&stats, &items).unwrap()
    })
}

fn fixtures() -> Vec<(String, PathBuf)> {
    let dir = root().join("tests/fixtures");
    let mut out: Vec<(String, PathBuf)> = std::fs::read_dir(&dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .map(|p| (p.file_stem().unwrap().to_string_lossy().into_owned(), p))
        .collect();
    out.sort();
    assert!(out.len() >= 30, "expected at least 30 fixtures, found {}", out.len());
    out
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap()
}

#[derive(Serialize)]
struct Snapshot {
    category: Option<String>,
    derived: DerivedStats,
    item: Item,
}

fn parse_enriched(text: &str) -> Result<Item, ParseError> {
    let mut item = parse_item(text)?;
    ctx().enrich(&mut item);
    Ok(item)
}

#[test]
fn fixture_snapshots() {
    for (name, path) in fixtures() {
        let text = read(&path);
        let result = parse_enriched(&text).map(|mut item| {
            let category = ctx().bases.category_for(&item);
            // The raw text is the fixture itself; keep snapshots readable.
            item.raw = format!("<{} bytes>", item.raw.len());
            let derived = derived_stats(&item);
            Snapshot { category, derived, item }
        });
        let value = match result {
            Ok(snap) => serde_json::to_value(&snap).unwrap(),
            Err(e) => serde_json::json!({ "error": e.to_string() }),
        };
        insta::with_settings!({ snapshot_suffix => name.clone(), prepend_module_to_snapshot => false }, {
            insta::assert_json_snapshot!("fixture", value);
        });
    }
}

#[test]
fn stat_coverage_at_least_95_percent() {
    let counted = [
        ModSource::Explicit,
        ModSource::Implicit,
        ModSource::Rune,
        ModSource::Enchant,
        ModSource::Fractured,
        ModSource::Desecrated,
    ];
    let mut total = 0usize;
    let mut matched = 0usize;
    let mut unmatched = Vec::new();
    for (name, path) in fixtures() {
        let Ok(item) = parse_enriched(&read(&path)) else {
            continue;
        };
        for m in &item.mods {
            if !counted.contains(&m.source) {
                continue;
            }
            total += 1;
            if m.stat_id.is_some() {
                matched += 1;
            } else {
                unmatched.push(format!("{name}: [{:?}] {}", m.source, m.text));
            }
        }
    }
    println!("stat coverage: {matched}/{total}");
    for u in &unmatched {
        println!("UNMATCHED {u}");
    }
    assert!(total > 100, "too few mods in corpus: {total}");
    let ratio = matched as f64 / total as f64;
    assert!(
        ratio >= 0.95,
        "stat coverage {matched}/{total} = {ratio:.3} < 0.95; unmatched:\n{}",
        unmatched.join("\n")
    );
}

#[test]
fn every_fixture_parses() {
    // meta_skill_gem.txt is ported verbatim from Exiled Exchange 2: that copy lacks the
    // "Item Class:" line, which is inferred from the gem name plate.
    for (name, path) in fixtures() {
        let r = parse_item(&read(&path));
        assert!(r.is_ok(), "{name}: {r:?}");
    }
    let gem = parse_enriched(&read(&root().join("tests/fixtures/meta_skill_gem.txt"))).unwrap();
    assert_eq!(gem.item_class, "Skill Gems");
    assert_eq!(gem.gem_level, Some(14));
    assert_eq!(ctx().bases.category_for(&gem).as_deref(), Some("gem.metagem"));
}
