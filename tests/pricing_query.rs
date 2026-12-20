//! Query plans and trade2 search bodies for parsed fixtures (no network).
//!
//! Snapshots live in tests/pricing_snapshots/. Every body is also checked structurally against
//! the captured trade data: filter groups, filter ids, option values and stat ids must exist in
//! tests/data/trade_data_filters.json / trade_data_stats.json.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;

use poe2_pricer::config::Config;
use poe2_pricer::model::{Item, QueryPlan, Rarity, StatFilter};
use poe2_pricer::parser::{ParseContext, parse_item};
use poe2_pricer::pricing::query::{self, plan, to_search_json, widen};
use serde_json::{Value, json};

const LEAGUE: &str = "Conquerors of Wraeclast";

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn read(rel: &str) -> String {
    std::fs::read_to_string(root().join(rel)).unwrap()
}

fn ctx() -> &'static ParseContext {
    static CTX: OnceLock<ParseContext> = OnceLock::new();
    CTX.get_or_init(|| {
        ParseContext::from_trade_json(
            &read("tests/data/trade_data_stats.json"),
            &read("tests/data/trade_data_items.json"),
        )
        .unwrap()
    })
}

fn item(fixture: &str) -> Item {
    let mut it = parse_item(&read(&format!("tests/fixtures/{fixture}.txt"))).unwrap();
    ctx().enrich(&mut it);
    it
}

fn default_plan(fixture: &str) -> (Item, QueryPlan) {
    let it = item(fixture);
    let p = plan(&it, ctx(), &Config::default(), LEAGUE);
    (it, p)
}

/// Filter groups → filter id → allowed options (None = range filter).
struct FilterSpec {
    groups: HashMap<String, HashMap<String, Option<HashSet<String>>>>,
}

fn filter_spec() -> &'static FilterSpec {
    static SPEC: OnceLock<FilterSpec> = OnceLock::new();
    SPEC.get_or_init(|| {
        let v: Value = serde_json::from_str(&read("tests/data/trade_data_filters.json")).unwrap();
        let mut groups = HashMap::new();
        for g in v["result"].as_array().unwrap() {
            let mut filters = HashMap::new();
            for f in g["filters"].as_array().unwrap() {
                let opts = f["option"]["options"].as_array().map(|os| {
                    os.iter().filter_map(|o| o["id"].as_str().map(str::to_string)).collect::<HashSet<_>>()
                });
                filters.insert(f["id"].as_str().unwrap().to_string(), opts);
            }
            groups.insert(g["id"].as_str().unwrap().to_string(), filters);
        }
        FilterSpec { groups }
    })
}

fn stat_ids() -> &'static HashSet<String> {
    static IDS: OnceLock<HashSet<String>> = OnceLock::new();
    IDS.get_or_init(|| {
        let v: Value = serde_json::from_str(&read("tests/data/trade_data_stats.json")).unwrap();
        v["result"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["entries"].as_array().unwrap().iter())
            .map(|e| e["id"].as_str().unwrap().to_string())
            .collect()
    })
}

fn item_types() -> &'static HashSet<String> {
    static T: OnceLock<HashSet<String>> = OnceLock::new();
    T.get_or_init(|| {
        let v: Value = serde_json::from_str(&read("tests/data/trade_data_items.json")).unwrap();
        v["result"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|g| g["entries"].as_array().unwrap().iter())
            .map(|e| e["type"].as_str().unwrap().to_string())
            .collect()
    })
}

/// Structural check of a search body against the captured trade data.
fn assert_valid_body(body: &Value) {
    let spec = filter_spec();
    let q = &body["query"];
    assert_eq!(body["sort"], json!({"price": "asc"}));
    let allowed_top: HashSet<&str> = ["status", "name", "type", "stats", "filters"].into();
    for k in q.as_object().unwrap().keys() {
        assert!(allowed_top.contains(k.as_str()), "unexpected query key {k}");
    }
    let status = q["status"]["option"].as_str().unwrap();
    let status_opts = spec.groups["status_filters"]["status"].as_ref().unwrap();
    assert!(status_opts.contains(status), "status {status}");

    if let Some(filters) = q.get("filters") {
        for (group, gv) in filters.as_object().unwrap() {
            let gspec = spec.groups.get(group).unwrap_or_else(|| panic!("unknown filter group {group}"));
            let inner = gv["filters"].as_object().unwrap();
            assert!(!inner.is_empty(), "empty group {group}");
            for (fid, fv) in inner {
                let opts = gspec.get(fid).unwrap_or_else(|| panic!("unknown filter {group}.{fid}"));
                match opts {
                    Some(opts) => {
                        let o = fv["option"].as_str().unwrap_or_else(|| panic!("{group}.{fid} needs option"));
                        assert!(opts.contains(o), "{group}.{fid} option {o} not in data");
                        assert_eq!(fv.as_object().unwrap().len(), 1, "{group}.{fid}");
                    }
                    None => {
                        let obj = fv.as_object().unwrap();
                        assert!(!obj.is_empty());
                        for (k, v) in obj {
                            assert!(k == "min" || k == "max", "{group}.{fid}.{k}");
                            assert!(v.is_number());
                        }
                    }
                }
            }
        }
    }

    let stats = q["stats"].as_array().unwrap();
    assert_eq!(stats.len(), 1);
    let g = &stats[0];
    let kind = g["type"].as_str().unwrap();
    let filters = g["filters"].as_array().unwrap();
    match kind {
        "and" => assert!(g.get("value").is_none()),
        "count" => {
            let min = g["value"]["min"].as_u64().unwrap();
            assert!(min >= 1 && min as usize <= filters.len());
        }
        other => panic!("group type {other}"),
    }
    for f in filters {
        let id = f["id"].as_str().unwrap();
        assert!(stat_ids().contains(id), "stat id {id} not in trade data");
        assert_eq!(f["disabled"], json!(false));
        if let Some(v) = f.get("value") {
            for (k, n) in v.as_object().unwrap() {
                assert!(k == "min" || k == "max");
                assert!(n.is_number());
            }
        }
    }
}

#[derive(serde::Serialize)]
struct Snap {
    plan: QueryPlan,
    body: Value,
}

fn snapshot(fixture: &str) -> (Item, QueryPlan, Value) {
    let (it, p) = default_plan(fixture);
    let body = to_search_json(&p);
    assert_valid_body(&body);
    insta::with_settings!({snapshot_path => "pricing_snapshots", prepend_module_to_snapshot => false}, {
        insta::assert_json_snapshot!(format!("plan@{fixture}"), Snap { plan: p.clone(), body: body.clone() });
    });
    (it, p, body)
}

/// Enabled mod filters (not DPS/defence totals).
fn enabled(p: &QueryPlan) -> Vec<&StatFilter> {
    p.filters.iter().filter(|f| f.enabled && !f.is_property()).collect()
}

fn filter<'a>(p: &'a QueryPlan, id: &str) -> &'a StatFilter {
    p.filters.iter().find(|f| f.stat_id == id).unwrap_or_else(|| panic!("no filter {id}"))
}

#[test]
fn rare_body_armour() {
    let (it, p, body) = snapshot("armour_high_value_rare_item");
    assert_eq!(it.rarity, Rarity::Rare);
    assert_eq!(p.base_type.as_deref(), Some("Soldier Cuirass"));
    assert_eq!(p.category.as_deref(), Some("armour.chest"));
    assert_eq!(p.item_level_min, Some(80));
    // Uncorrupted: corrupted copies are excluded.
    assert_eq!(p.corrupted, Some(false));
    assert_eq!(body["query"]["filters"]["misc_filters"]["filters"]["corrupted"]["option"], "false");
    assert_eq!(p.sockets_min, None);
    // +70 (explicit) and +256 (desecrated) to Armour are one explicit filter: 326 → 293.
    // The armour total is the filter; the local armour mods that build it are unchecked.
    let total = filter(&p, "prop.ar");
    assert_eq!((total.min, total.value, total.enabled), (Some(2767.0), Some(3075.0), true));
    assert_eq!(total.label, "3075 Armour");
    assert_eq!(body["query"]["filters"]["equipment_filters"]["filters"]["ar"]["min"], 2767);
    let flat = filter(&p, "explicit.stat_3484657501");
    assert_eq!((flat.min, flat.value, flat.enabled), (Some(293.0), Some(326.0), false));
    assert_eq!(flat.label, "+326 to Armour");
    // The desecrated mod is offered under its own id, disabled.
    let des = filter(&p, "desecrated.stat_3484657501");
    assert_eq!((des.min, des.enabled), (Some(230.0), false));
    assert_eq!(des.label, "+256 to Armour (desecrated)");
    // "+32 to Strength" (T1) is folded into the strength total.
    let s = filter(&p, "pseudo.pseudo_total_strength");
    assert_eq!((s.min, s.enabled), (Some(28.0), true));
    assert!(!p.filters.iter().any(|f| f.stat_id == "explicit.stat_4080418644"));
    // 103% + 41% increased Armour are one stat on trade: 144 → floor(129.6) = 129.
    let ar = filter(&p, "explicit.stat_1062208444");
    assert_eq!((ar.min, ar.enabled), (Some(129.0), false));
    assert_eq!(ar.label, "144% increased Armour");
    // Reduced bleed duration is stored negative: max = ceil(-48 × 0.9) = -43.
    let bleed = filter(&p, "explicit.stat_1692879867");
    assert_eq!((bleed.min, bleed.max, bleed.enabled), (None, Some(-43.0), false));
    // Rune mod never enabled.
    assert!(!filter(&p, "rune.stat_3523867985").enabled);
    // Left checked: the strength total and reduced crit damage taken; two mods → both required.
    assert_eq!(enabled(&p).len(), 2, "{:?}", enabled(&p));
    assert_eq!(p.count_min, None);
    assert_eq!(body["query"]["stats"][0]["type"], "and");
    assert_eq!(body["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"], "nonunique");
}

#[test]
fn rare_ring_with_implicit() {
    let (_, p, _) = snapshot("rare_with_implicit");
    assert_eq!(p.category.as_deref(), Some("accessory.ring"));
    // implicit +8% all ele (×3 = 24) + 15% cold = 39 → min floor(35.1) = 35.
    let ele = filter(&p, "pseudo.pseudo_total_elemental_resistance");
    assert_eq!((ele.min, ele.enabled), (Some(35.0), true));
    assert_eq!(ele.label, "+39% total Elemental Resistance");
    assert!(!p.filters.iter().any(|f| f.stat_id.ends_with("stat_2901986750")));
    assert!(!p.filters.iter().any(|f| f.stat_id.ends_with("stat_4220027924")));
    // +12 Strength (T7) → strength total present but disabled.
    let s = filter(&p, "pseudo.pseudo_total_strength");
    assert_eq!((s.min, s.enabled), (Some(10.0), false));
    assert_eq!(p.item_level_min, Some(79));
}

#[test]
fn plain_rare_amulet_without_tiers() {
    let (_, p, _) = snapshot("own_plain_rare_amulet");
    // +37% cold (fractured) + 17% fire&chaos (desecrated): ele 54, chaos 17.
    assert_eq!(filter(&p, "pseudo.pseudo_total_elemental_resistance").min, Some(48.0));
    assert_eq!(filter(&p, "pseudo.pseudo_total_chaos_resistance").min, Some(15.0));
    let mana = filter(&p, "pseudo.pseudo_total_mana");
    assert_eq!((mana.min, mana.enabled), (Some(81.0), false));
    // Valuable without tiers: spirit and +levels.
    assert!(filter(&p, "explicit.stat_3981240776").enabled);
    let lvl = filter(&p, "explicit.stat_124131830");
    assert_eq!((lvl.min, lvl.enabled), (Some(3.0), true));
    // Enchant option stat stays listed (disabled) with its id|option form.
    let ench = filter(&p, "enchant.stat_2954116742|56776");
    assert_eq!((ench.min, ench.max, ench.enabled), (None, None, false));
}

#[test]
fn rare_bow() {
    let (_, p, _) = snapshot("rare_item");
    assert_eq!(p.category.as_deref(), Some("weapon.bow"));
    // Adds 5 to 82 Lightning: average 43.5 → floor(39.15) to one decimal.
    let l = filter(&p, "explicit.stat_3336890334");
    assert_eq!((l.min, l.enabled), (Some(39.1), false));
    // Elemental DPS (103 of 161) is the main figure; it replaces the local damage mods.
    let edps = filter(&p, "prop.edps");
    assert_eq!((edps.min, edps.enabled), (Some(92.8), true));
    assert!(!filter(&p, "prop.pdps").enabled);
    assert!(!filter(&p, "prop.dps").enabled);
    // Accuracy T1 (hybrid "of Radiance") enabled by tier; its light radius line is filler.
    assert!(filter(&p, "explicit.stat_691932474").enabled);
    assert!(!filter(&p, "explicit.stat_1263695895").enabled);
    assert_eq!(enabled(&p).len(), 1);
    assert_eq!(p.count_min, None);
}

#[test]
fn normal_base_searches_normal_items_only() {
    let (_, p, body) = snapshot("normal_item");
    assert_eq!(p.base_type.as_deref(), Some("Divine Crown"));
    assert_eq!(p.category.as_deref(), Some("armour.helmet"));
    assert_eq!(p.item_level_min, Some(81));
    assert!(enabled(&p).is_empty());
    assert_eq!(body["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"], "normal");
}

#[test]
fn magic_two_hand_mace() {
    let (_, p, body) = snapshot("magic_item");
    assert_eq!(p.base_type.as_deref(), Some("Temple Maul"));
    assert_eq!(p.category.as_deref(), Some("weapon.twomace"));
    assert_eq!(p.item_level_min, Some(32));
    // Lightning damage is valuable on weapons; +8 Strength becomes a disabled total.
    assert!(filter(&p, "explicit.stat_3336890334").enabled);
    assert!(!filter(&p, "pseudo.pseudo_total_strength").enabled);
    assert_eq!(p.count_min, None);
    assert_eq!(body["query"]["stats"][0]["type"], "and");
    assert_eq!(body["query"]["type"], "Temple Maul");
}

#[test]
fn unique_focus() {
    let (_, p, body) = snapshot("unique_item");
    assert_eq!(p.name.as_deref(), Some("The Eternal Spark"));
    assert_eq!(p.base_type.as_deref(), Some("Crystal Focus"));
    assert_eq!(p.corrupted, Some(false));
    assert_eq!(p.sockets_min, None);
    assert_eq!(p.item_level_min, None);
    // 5 mods plus the energy shield total, all offered unchecked.
    assert_eq!(p.filters.len(), 6);
    assert!(p.filters.iter().all(|f| !f.enabled));
    // No pseudo folding on uniques.
    assert!(p.filters.iter().all(|f| !f.stat_id.starts_with("pseudo.")));
    assert_eq!(body["query"]["stats"], json!([{"type": "and", "filters": []}]));
    assert_eq!(body["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"], "unique");
    assert_eq!(body["query"]["filters"]["misc_filters"]["filters"]["corrupted"]["option"], "false");
}

#[test]
fn corrupted_unique_with_socket() {
    let (_, p, body) = snapshot("own_corrupted_unique");
    assert_eq!(p.name.as_deref(), Some("Mask of the Sanguimancer"));
    assert_eq!(p.corrupted, Some(true));
    assert_eq!(p.sockets_min, Some(1));
    assert_eq!(body["query"]["filters"]["misc_filters"]["filters"]["corrupted"]["option"], "true");
    assert_eq!(body["query"]["filters"]["equipment_filters"]["filters"]["rune_sockets"]["min"], 1);
}

#[test]
fn unidentified_unique() {
    let (_, p, body) = snapshot("own_unidentified_unique");
    assert_eq!(p.name, None);
    assert_eq!(p.base_type.as_deref(), Some("Face Mask"));
    assert!(body["query"].get("name").is_none());
    assert_eq!(body["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"], "unique");
}

#[test]
fn skill_gem() {
    let (_, p, body) = snapshot("own_skill_gem");
    assert_eq!(p.base_type.as_deref(), Some("Mirage Archer"));
    assert_eq!(p.gem_level_min, Some(14));
    assert_eq!(p.quality_min, Some(13));
    assert_eq!(p.sockets_min, None);
    assert!(p.filters.is_empty());
    assert_eq!(p.corrupted, Some(false));
    assert_eq!(body["query"]["filters"]["misc_filters"]["filters"]["corrupted"]["option"], "false");
    assert_eq!(body["query"]["filters"]["misc_filters"]["filters"]["gem_level"]["min"], 14);
    assert_eq!(body["query"]["filters"]["type_filters"]["filters"]["quality"]["min"], 13);
    assert!(body["query"]["filters"]["type_filters"]["filters"].get("rarity").is_none());
}

#[test]
fn stackable_currency() {
    let (_, p, body) = snapshot("own_stackable_currency");
    assert_eq!(p.base_type.as_deref(), Some("Exalted Orb"));
    assert!(p.filters.is_empty());
    assert!(body["query"].get("filters").is_none());
    assert!(item_types().contains("Exalted Orb"));
}

#[test]
fn uncut_gem_type_is_a_trade_type() {
    let (_, p, _) = snapshot("uncut_skill_gem");
    assert!(item_types().contains(p.base_type.as_deref().unwrap()));
}

/// Every fixture produces a structurally valid body, and every plan's base type (when set,
/// for equipment and uniques) is a known trade type.
#[test]
fn all_fixture_bodies_are_valid() {
    let dir = root().join("tests/fixtures");
    let mut n = 0;
    for e in std::fs::read_dir(dir).unwrap() {
        let path = e.unwrap().path();
        if path.extension().is_none_or(|x| x != "txt") {
            continue;
        }
        // A few fixtures are deliberately rejected by the parser (e.g. meta gems).
        let Ok(mut it) = parse_item(&std::fs::read_to_string(&path).unwrap()) else { continue };
        ctx().enrich(&mut it);
        let p = plan(&it, ctx(), &Config::default(), LEAGUE);
        let body = to_search_json(&p);
        assert_valid_body(&body);
        // Widened bodies stay valid too.
        let mut cur = p.clone();
        while let Some((w, desc)) = widen(&cur) {
            assert!(!desc.is_empty());
            assert_valid_body(&to_search_json(&w));
            assert_ne!(w, cur);
            cur = w;
        }
        n += 1;
    }
    assert!(n >= 30);
}

#[test]
fn listing_status_from_config() {
    let it = item("rare_item");
    let mut cfg = Config { listing_status: "securable".into(), ..Config::default() };
    let p = plan(&it, ctx(), &cfg, LEAGUE);
    assert_eq!(to_search_json(&p)["query"]["status"]["option"], "securable");
    cfg.listing_status = "nonsense".into();
    let p = plan(&it, ctx(), &cfg, LEAGUE);
    assert_eq!(p.listing_status, "online");
}

#[test]
fn tolerance_from_config() {
    let it = item("rare_with_implicit");
    let cfg = Config { roll_tolerance: 1.0, ..Config::default() };
    let p = plan(&it, ctx(), &cfg, LEAGUE);
    assert_eq!(filter(&p, "pseudo.pseudo_total_elemental_resistance").min, Some(39.0));
}

#[test]
fn widen_rare_steps() {
    let (_, p) = default_plan("armour_high_value_rare_item");
    let n = enabled(&p).len() as u32;
    assert_eq!((n, p.count_min), (2, None));
    let (w, desc) = widen(&p).unwrap();
    assert_eq!(w.count_min, Some(1));
    assert_eq!(w.base_type, None);
    assert_eq!(w.category.as_deref(), Some("armour.chest"));
    // Recomputed from the value: floor(3075 × 0.8) = 2460.
    assert_eq!(filter(&w, "prop.ar").min, Some(2460.0));
    // Strength total 32 → 25.
    assert_eq!(filter(&w, "pseudo.pseudo_total_strength").min, Some(25.0));
    // Unchecked local armour mods are untouched.
    assert_eq!(filter(&w, "explicit.stat_1062208444").min, Some(129.0));
    // Disabled filters are untouched.
    assert_eq!(filter(&w, "explicit.stat_1692879867").max, Some(-43.0));
    assert!(desc.contains("any base type (was Soldier Cuirass)"), "{desc}");
    assert!(desc.contains("1 of 2 mods required"), "{desc}");
    assert!(desc.contains("80%"), "{desc}");
}

#[test]
fn widen_keeps_small_whole_values_and_edited_bounds() {
    let (_, mut p) = default_plan("own_plain_rare_amulet");
    // +3 to Level of all … Skills: whole and small, stays 3 (not +2).
    assert_eq!(filter(&p, "explicit.stat_124131830").min, Some(3.0));
    let (w, _) = widen(&p).unwrap();
    assert_eq!(filter(&w, "explicit.stat_124131830").min, Some(3.0));
    // An edited bound (no longer the default for its value) is scaled by 8/9 instead.
    let ele = p.filters.iter_mut().find(|f| f.stat_id == "pseudo.pseudo_total_elemental_resistance").unwrap();
    ele.min = Some(45.0);
    let (w, _) = widen(&p).unwrap();
    assert_eq!(filter(&w, "pseudo.pseudo_total_elemental_resistance").min, Some(40.0));
    // Same with the small-whole guard: an edited 5 stays 5.
    let lvl = p.filters.iter_mut().find(|f| f.stat_id == "explicit.stat_124131830").unwrap();
    lvl.min = Some(5.0);
    let (w, _) = widen(&p).unwrap();
    assert_eq!(filter(&w, "explicit.stat_124131830").min, Some(5.0));
}

#[test]
fn widen_uses_the_configured_tolerance() {
    let it = item("armour_high_value_rare_item");
    let cfg = Config { roll_tolerance: 1.0, ..Config::default() };
    let p = plan(&it, ctx(), &cfg, LEAGUE);
    assert_eq!(filter(&p, "prop.ar").min, Some(3075.0));
    let (w, desc) = query::widen_with(&p, 1.0).unwrap();
    // floor(3075 × 0.9) = 2767.
    assert_eq!(filter(&w, "prop.ar").min, Some(2767.0));
    assert!(desc.contains("90%"), "{desc}");
}

/// Explicit, fractured and desecrated lines of one stat become one explicit filter with the
/// summed value; the special mods are also offered as disabled filters under their own ids.
#[test]
fn fractured_and_desecrated_merge_into_the_explicit_stat() {
    let text = "Item Class: Body Armours
Rarity: Rare
Hate Pelt
Soldier Cuirass
--------
Armour: 3075 (augmented)
--------
Item Level: 80
--------
{ Prefix Modifier \"Hardened\" (Tier: 1) — Defences }
+70(70-86) to Armour
{ Prefix Modifier \"Unmoving\" (Tier: 2) — Defences }
+256(226-256) to Armour (desecrated)
{ Prefix Modifier \"Reinforced\" (Tier: 3) — Defences }
+50(45-60) to Armour (fractured)
--------
Fractured Item
";
    let mut it = parse_item(text).unwrap();
    ctx().enrich(&mut it);
    let p = plan(&it, ctx(), &Config::default(), LEAGUE);
    let ids: Vec<&str> = p.filters.iter().map(|f| f.stat_id.as_str()).collect();
    assert_eq!(
        ids,
        vec![
            "prop.ar",
            "explicit.stat_3484657501",
            "desecrated.stat_3484657501",
            "fractured.stat_3484657501"
        ],
        "{:?}",
        p.filters
    );
    // 70 + 256 + 50 = 376 → floor(338.4) = 338.
    let f = filter(&p, "explicit.stat_3484657501");
    // Unchecked: the armour total covers it.
    assert_eq!((f.min, f.value, f.enabled), (Some(338.0), Some(376.0), false));
    assert_eq!(f.label, "+376 to Armour");
    assert!(!filter(&p, "desecrated.stat_3484657501").enabled);
    assert!(!filter(&p, "fractured.stat_3484657501").enabled);
    let body = to_search_json(&p);
    assert_valid_body(&body);
    assert_eq!(body["query"]["stats"][0]["filters"].as_array().unwrap().len(), 0);
    assert!(body["query"]["filters"]["equipment_filters"]["filters"]["ar"]["min"].is_number());
}

#[test]
fn waystone_keeps_its_tier_and_ignores_difficulty_mods() {
    let (_, p, body) = snapshot("rare_map");
    assert_eq!(p.base_type.as_deref(), Some("Waystone (Tier 14)"));
    assert_eq!(p.category.as_deref(), Some("map.waystone"));
    assert_eq!(p.corrupted, None);
    assert!(!p.filters.is_empty());
    assert!(p.filters.iter().all(|f| !f.enabled), "{:?}", p.filters);
    assert_eq!(p.count_min, None);
    assert_eq!(body["query"]["stats"], json!([{"type": "and", "filters": []}]));
    // Nothing to widen: the tier is never dropped.
    assert!(widen(&p).is_none());
    // A user-enabled mod is relaxed, the tier kept.
    let mut edited = p.clone();
    edited.filters[1].enabled = true;
    if let Some((w, _)) = widen(&edited) {
        assert_eq!(w.base_type.as_deref(), Some("Waystone (Tier 14)"));
    }
}

#[test]
fn widen_and_group_becomes_count() {
    let (_, p) = default_plan("magic_item");
    // One enabled filter (lightning) → nothing to lower in the group; base is dropped.
    assert_eq!(enabled(&p).len(), 1);
    let (w, _) = widen(&p).unwrap();
    assert_eq!(w.count_min, None);
    assert_eq!(w.base_type, None);

    let mut two = p.clone();
    for f in &mut two.filters {
        f.enabled = true;
    }
    two.count_min = None;
    let (w, desc) = widen(&two).unwrap();
    assert_eq!(w.count_min, Some(1));
    assert!(desc.contains("1 of 2 mods required"), "{desc}");
    assert_eq!(to_search_json(&w)["query"]["stats"][0]["value"]["min"], 1);
}

#[test]
fn widen_unique_gem_and_nothing_left() {
    let (_, p) = default_plan("own_corrupted_unique");
    let (w, desc) = widen(&p).unwrap();
    assert_eq!(w.sockets_min, None);
    assert_eq!(desc, "any number of sockets");
    assert!(widen(&w).is_none());

    let (_, g) = default_plan("own_skill_gem");
    let (w, desc) = widen(&g).unwrap();
    assert_eq!((w.quality_min, w.gem_level_min), (None, Some(14)));
    assert_eq!(desc, "any quality");
    assert!(widen(&w).is_none());

    let (_, c) = default_plan("own_stackable_currency");
    assert!(widen(&c).is_none());
}

#[test]
fn count_clamped_and_disabled_filters_left_out() {
    let (_, mut p) = default_plan("armour_high_value_rare_item");
    let enabled_n = enabled(&p).len();
    p.count_min = Some(99);
    let body = to_search_json(&p);
    let g = &body["query"]["stats"][0];
    assert_eq!(g["value"]["min"], enabled_n);
    assert_eq!(g["filters"].as_array().unwrap().len(), enabled_n);
    p.count_min = Some(0);
    assert_eq!(to_search_json(&p)["query"]["stats"][0]["value"]["min"], 1);
}

#[test]
fn default_count_rule() {
    let f = |enabled: bool| StatFilter {
        stat_id: "x".into(),
        label: "x".into(),
        enabled,
        min: None,
        max: None,
        value: None,
    };
    assert_eq!(query::default_count(&[f(true), f(true)]), None);
    assert_eq!(query::default_count(&[f(true), f(true), f(false)]), None);
    assert_eq!(query::default_count(&[f(true), f(true), f(true)]), Some(2));
    assert_eq!(query::default_count(&vec![f(true); 5]), Some(4));
}
