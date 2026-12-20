//! Query plans and trade2 search bodies for parsed fixtures (no network).
//!
//! Snapshots live in tests/pricing_snapshots/. Every body is also checked structurally against
//! the captured trade data: filter groups, filter ids, option values and stat ids must exist in
//! tests/data/trade_data_filters.json / trade_data_stats.json.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::OnceLock;

use poe2_pricer::config::Config;
use poe2_pricer::model::{AffixKind, Item, ItemMod, MiscFlags, ModSource, QueryPlan, Rarity, StatFilter};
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
    // An identified rare's mods are known: its item level is kept but not sent.
    assert_eq!((p.item_level_min, p.item_level_enabled), (Some(80), false));
    assert!(body["query"]["filters"]["type_filters"]["filters"].get("ilvl").is_none());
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
    // One prefix, three suffixes: two prefixes are free, offered unchecked.
    let empty = filter(&p, "pseudo.pseudo_number_of_empty_prefix_mods");
    assert_eq!((empty.min, empty.enabled), (Some(2.0), false));
    assert_eq!(empty.label, "2 Empty Prefix Modifiers");
    assert!(!p.filters.iter().any(|f| f.stat_id == "pseudo.pseudo_number_of_empty_suffix_mods"));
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
    // Elemental DPS (103 of 173) is the main figure; it replaces the local damage mods.
    let edps = filter(&p, "prop.edps");
    assert_eq!((edps.min, edps.enabled), (Some(92.8), true));
    assert_eq!(edps.label, "103 Elemental DPS");
    // Physical DPS is compared at 20% quality: 58.2 × 1.2 = 69.8.
    let pdps = filter(&p, "prop.pdps");
    assert_eq!((pdps.value, pdps.enabled), (Some(69.8), false));
    assert_eq!(pdps.label, "70 Physical DPS (at 20% quality)");
    assert!(!filter(&p, "prop.dps").enabled);
    // Three prefixes and one (hybrid) suffix.
    assert_eq!(filter(&p, "pseudo.pseudo_number_of_empty_suffix_mods").min, Some(2.0));
    assert!(!p.filters.iter().any(|f| f.stat_id == "pseudo.pseudo_number_of_empty_prefix_mods"));
    // Accuracy T1 (hybrid "of Radiance") enabled by tier; its light radius line is filler.
    assert!(filter(&p, "explicit.stat_691932474").enabled);
    assert!(!filter(&p, "explicit.stat_1263695895").enabled);
    assert_eq!(enabled(&p).len(), 1);
    assert_eq!(p.count_min, None);
}

#[test]
fn same_named_modifiers_count_as_separate_affixes() {
    // Three prefixes and three suffixes, two of them "of the Essence" with no tier.
    let (it, p) = default_plan("fractured_item");
    let essence: Vec<_> = it.mods.iter().filter(|m| m.name.as_deref() == Some("of the Essence")).collect();
    assert_eq!(essence.len(), 2);
    assert_ne!(essence[0].header, essence[1].header);
    assert!(
        !p.filters.iter().any(|f| f.stat_id.starts_with("pseudo.pseudo_number_of_empty_")),
        "{:?}",
        p.filters
    );
}

#[test]
fn normal_base_searches_normal_items_only() {
    let (_, p, body) = snapshot("normal_item");
    assert_eq!(p.base_type.as_deref(), Some("Divine Crown"));
    assert_eq!(p.category.as_deref(), Some("armour.helmet"));
    assert_eq!((p.item_level_min, p.item_level_enabled), (Some(81), true));
    assert_eq!(body["query"]["filters"]["type_filters"]["filters"]["ilvl"]["min"], 81);
    assert!(enabled(&p).is_empty());
    // Defences are compared at 20% quality: 174 armour at 9% → 174 × 1.2 / 1.09 = 191.6.
    let ar = filter(&p, "prop.ar");
    assert_eq!((ar.value, ar.min), (Some(191.6), Some(172.4)));
    assert_eq!(ar.label, "192 Armour (at 20% quality)");
    assert_eq!(body["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"], "normal");
}

#[test]
fn magic_two_hand_mace() {
    let (_, p, body) = snapshot("magic_item");
    assert_eq!(p.base_type.as_deref(), Some("Temple Maul"));
    assert_eq!(p.category.as_deref(), Some("weapon.twomace"));
    assert_eq!((p.item_level_min, p.item_level_enabled), (Some(32), true));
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
    // Face Mask has one unique: the item is priced as that unique, identified or not.
    let (_, p, body) = snapshot("own_unidentified_unique");
    assert_eq!(p.name.as_deref(), Some("Mask of the Sanguimancer"));
    assert_eq!(p.identified, None);
    assert_eq!(p.base_type.as_deref(), Some("Face Mask"));
    assert_eq!(body["query"]["name"], "Mask of the Sanguimancer");
    assert!(body["query"]["filters"]["misc_filters"]["filters"].get("identified").is_none());
    assert_eq!(body["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"], "unique");
}

#[test]
fn unidentified_unique_with_several_candidates() {
    // Rawhide Belt carries two current uniques: search unidentified copies of the base.
    let mut it = item("own_unidentified_unique");
    it.item_class = "Belts".into();
    it.base_type = "Rawhide Belt".into();
    it.properties.clear();
    let p = plan(&it, ctx(), &Config::default(), LEAGUE);
    assert_eq!((p.name, p.identified), (None, Some(false)));
}

#[test]
fn skill_gem() {
    let (_, p, body) = snapshot("own_skill_gem");
    assert_eq!(p.base_type.as_deref(), Some("Mirage Archer"));
    assert_eq!(p.gem_level_min, Some(14));
    assert_eq!(p.quality_min, Some(13));
    assert_eq!(p.sockets_min, None);
    // Socket count is not compared by default; the details view can set it.
    assert_eq!(p.gem_sockets_min, None);
    assert!(p.filters.is_empty());
    assert_eq!(p.corrupted, Some(false));
    assert!(body["query"]["filters"]["misc_filters"]["filters"].get("gem_sockets").is_none());
    let mut with_sockets = p.clone();
    with_sockets.gem_sockets_min = Some(4);
    let body = to_search_json(&with_sockets);
    assert_valid_body(&body);
    assert_eq!(body["query"]["filters"]["misc_filters"]["filters"]["gem_sockets"]["min"], 4);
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
    let groups: Vec<&String> = body["query"]["filters"].as_object().unwrap().keys().collect();
    assert_eq!(groups, ["trade_filters"]);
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
        // Filters that start unchecked are valid too, and so are all item states.
        let mut all = p.clone();
        for f in all.filters.iter_mut().chain(all.map.iter_mut()) {
            f.enabled = true;
        }
        all.misc = MiscFlags {
            sanctified: Some(false),
            mirrored: Some(true),
            twice_corrupted: Some(false),
            fractured: Some(true),
            mutated: Some(false),
            foil: true,
        };
        all.item_level_enabled = true;
        assert_valid_body(&to_search_json(&all));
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
fn every_listing_status_is_accepted_and_sent() {
    let it = item("rare_item");
    let trade = filter_spec().groups["status_filters"]["status"].as_ref().unwrap();
    for &status in query::STATUS_OPTIONS {
        assert!(trade.contains(status), "{status}");
        for written in [status.to_string(), status.to_uppercase(), format!(" {status} ")] {
            let cfg = Config { listing_status: written.clone(), ..Config::default() };
            assert_eq!(cfg.validate(), Ok(()), "{written:?}");
            let p = plan(&it, ctx(), &cfg, LEAGUE);
            assert_eq!(to_search_json(&p)["query"]["status"]["option"], status, "{written:?}");
        }
    }
    let cfg = Config { listing_status: "instant".into(), ..Config::default() };
    assert!(cfg.validate().is_err());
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
            "pseudo.pseudo_number_of_empty_suffix_mods",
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
    assert_eq!(p.misc.fractured, Some(true));
    assert_eq!(body["query"]["filters"]["misc_filters"]["filters"]["fractured_item"]["option"], "true");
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
    // A rare waystone is compared with rare ones, at any item level.
    let types = &body["query"]["filters"]["type_filters"]["filters"];
    assert_eq!(types["rarity"]["option"], "rare");
    assert!(types.get("ilvl").is_none());
    // Drop chance is checked and pack size offered. "Rare Monsters" has no trade filter
    // (`map_rare_monsters` is "Monster Rarity").
    let map: Vec<(&str, Option<f64>, bool)> =
        p.map.iter().map(|f| (f.stat_id.as_str(), f.min, f.enabled)).collect();
    assert_eq!(map, [("map_bonus", Some(67.0), true), ("map_packsize", Some(30.0), false)]);
    assert_eq!(p.map[0].label, "Waystone Drop Chance: +75%");
    assert_eq!(body["query"]["filters"]["map_filters"], json!({"filters": {"map_bonus": {"min": 67}}}));
    // Widening lowers the drop chance and keeps the tier.
    let (w, desc) = widen(&p).unwrap();
    assert_eq!(w.base_type.as_deref(), Some("Waystone (Tier 14)"));
    assert_eq!(w.map[0].min, Some(60.0));
    assert_eq!(desc, "mod values lowered to 80% of the rolls");
}

#[test]
fn waystone_item_rarity_and_monster_rarity() {
    let (_, p) = default_plan("rare_map_fake_all_props");
    let map: Vec<(&str, Option<f64>, bool)> =
        p.map.iter().map(|f| (f.stat_id.as_str(), f.value, f.enabled)).collect();
    // "Monster Rarity" is what trade compares for map_rare_monsters, not "Rare Monsters".
    assert_eq!(
        map,
        [
            ("map_bonus", Some(90.0), true),
            ("map_iir", Some(17.0), true),
            ("map_packsize", Some(20.0), false),
            ("map_rare_monsters", Some(32.0), false),
        ]
    );
    let body = to_search_json(&p);
    assert_eq!(body["query"]["filters"]["map_filters"]["filters"]["map_iir"]["min"], 15);
    assert_eq!(body["query"]["filters"]["misc_filters"]["filters"]["corrupted"]["option"], "true");

    let mut magic = item("rare_map");
    magic.rarity = Rarity::Magic;
    let p = plan(&magic, ctx(), &Config::default(), LEAGUE);
    assert_eq!(
        to_search_json(&p)["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"],
        "magic"
    );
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

    let (_, mut g) = default_plan("own_skill_gem");
    let (w, desc) = widen(&g).unwrap();
    assert_eq!((w.quality_min, w.gem_level_min), (None, Some(14)));
    assert_eq!(desc, "any quality");
    assert!(widen(&w).is_none());
    g.gem_sockets_min = Some(4);
    let (w, desc) = widen(&g).unwrap();
    assert_eq!((w.quality_min, w.gem_sockets_min, w.gem_level_min), (None, None, Some(14)));
    assert_eq!(desc, "any quality and sockets");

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

#[test]
fn collapse_follows_the_config() {
    let it = item("rare_item");
    let p = plan(&it, ctx(), &Config::default(), LEAGUE);
    assert!(p.collapse);
    let body = to_search_json(&p);
    assert_eq!(
        body["query"]["filters"]["trade_filters"],
        json!({"filters": {"collapse": {"option": "true"}}})
    );

    let cfg = Config { collapse_listings: false, ..Config::default() };
    let p = plan(&it, ctx(), &cfg, LEAGUE);
    assert!(!p.collapse);
    assert!(to_search_json(&p)["query"]["filters"].get("trade_filters").is_none());
}

#[test]
fn item_level_switch() {
    for (fixture, on) in [
        ("armour_high_value_rare_item", false),
        ("rare_map", false),
        ("charm_quality", false),
        ("unidentified_base", true),
        ("normal_item", true),
        ("magic_item", true),
        ("unidentified_tier", true),
    ] {
        let (_, p) = default_plan(fixture);
        assert_eq!(p.item_level_enabled, on, "{fixture}");
        assert!(p.item_level_min.is_some(), "{fixture}");
        let ilvl = to_search_json(&p)["query"]["filters"]["type_filters"]["filters"].get("ilvl").cloned();
        assert_eq!(ilvl.is_some(), on, "{fixture}");
    }
    // Switched back on by the user, the kept value is sent.
    let (_, mut p) = default_plan("armour_high_value_rare_item");
    p.item_level_enabled = true;
    assert_eq!(to_search_json(&p)["query"]["filters"]["type_filters"]["filters"]["ilvl"]["min"], 80);
}

#[test]
fn item_states_are_required() {
    let misc = |p: &QueryPlan, key: &str| {
        to_search_json(p)["query"]["filters"]["misc_filters"]["filters"][key].clone()
    };
    let (base, p) = default_plan("own_corrupted_unique");
    assert!(p.misc.is_empty());
    for key in ["sanctified", "mirrored", "twice_corrupted", "fractured_item", "mutated"] {
        assert_eq!(misc(&p, key), Value::Null, "{key}");
    }

    let with = |f: fn(&mut Item)| {
        let mut it = base.clone();
        f(&mut it);
        plan(&it, ctx(), &Config::default(), LEAGUE)
    };
    let p = with(|it| it.sanctified = true);
    assert_eq!(p.misc.sanctified, Some(true));
    assert_eq!(misc(&p, "sanctified"), json!({"option": "true"}));
    let p = with(|it| it.mirrored = true);
    assert_eq!(p.misc.mirrored, Some(true));
    assert_eq!(misc(&p, "mirrored"), json!({"option": "true"}));
    let p = with(|it| it.twice_corrupted = true);
    assert_eq!(p.misc.twice_corrupted, Some(true));
    assert_eq!(misc(&p, "twice_corrupted"), json!({"option": "true"}));
    let p = with(|it| it.cultivated = true);
    assert_eq!(p.misc.mutated, Some(true));
    assert_eq!(misc(&p, "mutated"), json!({"option": "true"}));
    let p = with(|it| it.foil = true);
    assert!(p.misc.foil);
    assert_eq!(
        to_search_json(&p)["query"]["filters"]["type_filters"]["filters"]["rarity"]["option"],
        "uniquefoil"
    );

    let (_, p) = default_plan("fractured_item");
    assert_eq!(p.misc.fractured, Some(true));
    assert_eq!(misc(&p, "fractured_item"), json!({"option": "true"}));
}

#[test]
fn unidentified_tier_is_a_minimum() {
    let (it, p) = default_plan("unidentified_tier");
    assert_eq!(it.rarity, Rarity::Magic);
    assert_eq!(p.unidentified_tier_min, Some(4));
    let misc = &to_search_json(&p)["query"]["filters"]["misc_filters"]["filters"];
    assert_eq!(misc["unidentified_tier"], json!({"min": 4}));
    assert_eq!(misc["identified"], json!({"option": "false"}));
}

#[test]
fn sceptre_spirit_is_offered() {
    let (_, p) = default_plan("spectre_inc_spirit");
    let spirit = filter(&p, "prop.spirit");
    assert_eq!((spirit.value, spirit.min, spirit.enabled), (Some(152.0), Some(136.0), false));
    assert_eq!(spirit.label, "152 Spirit");
    let mut on = p.clone();
    on.filters.iter_mut().find(|f| f.stat_id == "prop.spirit").unwrap().enabled = true;
    assert_eq!(to_search_json(&on)["query"]["filters"]["equipment_filters"]["filters"]["spirit"]["min"], 136);
}

/// Minimal plain-copy rare with the given class, base and modifier lines.
fn plain_rare(class: &str, base: &str, mods: &[&str]) -> Item {
    let text = format!(
        "Item Class: {class}\nRarity: Rare\nTest Name\n{base}\n--------\nItem Level: 80\n--------\n{}\n",
        mods.join("\n")
    );
    let mut it = parse_item(&text).unwrap();
    ctx().enrich(&mut it);
    it
}

#[test]
fn energy_shield_and_movement_speed_totals() {
    let boots = plain_rare("Boots", "Laced Boots", &["30% increased Movement Speed", "+20 to Strength"]);
    let p = plan(&boots, ctx(), &Config::default(), LEAGUE);
    let ms = filter(&p, "pseudo.pseudo_increased_movement_speed");
    // Movement speed is what boots are bought for: checked without a tier.
    assert_eq!((ms.min, ms.enabled), (Some(27.0), true));
    assert_eq!(ms.label, "30% increased Movement Speed");
    assert!(!p.filters.iter().any(|f| f.stat_id == "explicit.stat_2250533757"));

    let amulet = plain_rare(
        "Amulets",
        "Gold Amulet",
        &["+40 to maximum Energy Shield", "12% increased maximum Energy Shield"],
    );
    let p = plan(&amulet, ctx(), &Config::default(), LEAGUE);
    let es = filter(&p, "pseudo.pseudo_total_energy_shield");
    assert_eq!((es.min, es.enabled), (Some(36.0), true));
    assert_eq!(es.label, "+40 total maximum Energy Shield");
    let inc = filter(&p, "pseudo.pseudo_increased_energy_shield");
    assert_eq!((inc.min, inc.enabled), (Some(10.0), false));
    assert_eq!(inc.label, "12% total increased maximum Energy Shield");
    // A plain copy has no affix headers: no empty affix counts.
    assert!(!p.filters.iter().any(|f| f.stat_id.contains("empty")));
    for f in &p.filters {
        assert!(stat_ids().contains(&f.stat_id), "{}", f.stat_id);
    }

    // On armour the flat energy shield line is the local stat: not folded.
    let helmet = plain_rare("Helmets", "Twig Circlet", &["+40 to maximum Energy Shield"]);
    let p = plan(&helmet, ctx(), &Config::default(), LEAGUE);
    assert!(!p.filters.iter().any(|f| f.stat_id == "pseudo.pseudo_total_energy_shield"));
}

#[test]
fn new_filter_ids_exist_in_trade_data() {
    for id in [
        "pseudo.pseudo_total_energy_shield",
        "pseudo.pseudo_increased_energy_shield",
        "pseudo.pseudo_increased_movement_speed",
        "pseudo.pseudo_number_of_empty_prefix_mods",
        "pseudo.pseudo_number_of_empty_suffix_mods",
    ] {
        assert!(stat_ids().contains(id), "{id}");
    }
    let spec = &filter_spec().groups;
    for key in ["map_bonus", "map_iir", "map_packsize", "map_rare_monsters"] {
        assert!(spec["map_filters"].contains_key(key), "{key}");
    }
    for key in [
        "gem_sockets",
        "unidentified_tier",
        "sanctified",
        "mirrored",
        "twice_corrupted",
        "fractured_item",
        "mutated",
    ] {
        assert!(spec["misc_filters"].contains_key(key), "{key}");
    }
    assert!(spec["equipment_filters"].contains_key("spirit"));
    assert!(spec["type_filters"]["rarity"].as_ref().unwrap().contains("uniquefoil"));
    assert!(spec["trade_filters"]["collapse"].as_ref().unwrap().contains("true"));
}

/// Index of the first mod whose text starts with `text`.
fn mod_index(it: &Item, text: &str) -> usize {
    it.mods.iter().position(|m| m.text.starts_with(text)).unwrap_or_else(|| panic!("no mod {text:?}"))
}

#[test]
fn unique_top_rolls_are_checked() {
    let (base, p) = default_plan("own_corrupted_unique");
    // Rolls: 13 (10-20), 17 (10-20), 21 (20-40), 21 (20-25), 11 (10-15).
    let q = query::roll_quality(&base).unwrap();
    assert!((q - 0.29).abs() < 1e-9, "{q}");
    // +17 Intelligence is at 70% of its range: below the top quarter.
    assert!(enabled(&p).is_empty(), "{:?}", enabled(&p));

    let mut it = base.clone();
    let i = mod_index(&it, "+17 to Intelligence");
    it.mods[i].values = vec![19.0];
    it.mods[i].stat_value = Some(19.0);
    let p = plan(&it, ctx(), &Config::default(), LEAGUE);
    let int = filter(&p, it.mods[i].stat_id.as_deref().unwrap());
    // floor(19 × 0.9) = 17, inside the 10-20 range.
    assert_eq!((int.min, int.enabled), (Some(17.0), true));

    // A low tolerance would put the minimum below the range: it is raised to the lowest roll.
    let mut it = base.clone();
    let i = mod_index(&it, "21% increased Critical Hit Chance for Spells");
    it.mods[i].values = vec![40.0];
    it.mods[i].stat_value = Some(40.0);
    let cfg = Config { roll_tolerance: 0.4, ..Config::default() };
    let p = plan(&it, ctx(), &cfg, LEAGUE);
    let crit = filter(&p, it.mods[i].stat_id.as_deref().unwrap());
    // floor(40 × 0.4) = 16, raised to 20 (20-40).
    assert_eq!((crit.min, crit.enabled), (Some(20.0), true));
    // Widening treats the raised minimum like an edited one: floor(20 × 0.8 / 0.9) = 17.
    let (w, _) = query::widen_with(&p, 0.4).unwrap();
    assert_eq!(filter(&w, it.mods[i].stat_id.as_deref().unwrap()).min, Some(17.0));

    // A narrow range is not worth a filter, however good the roll: 20-25 spans 20% of its top.
    let mut it = base.clone();
    let i = mod_index(&it, "+21 to Evasion Rating");
    it.mods[i].values = vec![25.0];
    it.mods[i].stat_value = Some(25.0);
    let p = plan(&it, ctx(), &Config::default(), LEAGUE);
    assert!(enabled(&p).is_empty(), "{:?}", enabled(&p));

    // Plain copies carry no ranges.
    assert_eq!(query::roll_quality(&item("own_plain_unique_focus")), None);
    assert_eq!(query::roll_quality(&item("rare_item")), None);
}

#[test]
fn corruption_enchantment_is_checked_on_corrupted_uniques() {
    let mut it = item("own_corrupted_unique");
    // A corruption enhancement line, matched to a real enchant stat.
    it.mods.push(ItemMod {
        source: ModSource::Enchant,
        affix: None,
        name: None,
        tier: None,
        header: None,
        text: "10% increased maximum Energy Shield".into(),
        values: vec![10.0],
        ranges: vec![None],
        stat_id: Some("enchant.stat_2482852589".into()),
        stat_value: Some(10.0),
    });
    let p = plan(&it, ctx(), &Config::default(), LEAGUE);
    let ench = filter(&p, "enchant.stat_2482852589");
    assert_eq!((ench.min, ench.enabled), (Some(9.0), true));
    let body = to_search_json(&p);
    assert_valid_body(&body);
    assert_eq!(body["query"]["stats"][0]["filters"][0]["id"], "enchant.stat_2482852589");

    it.corrupted = false;
    let p = plan(&it, ctx(), &Config::default(), LEAGUE);
    assert!(!filter(&p, "enchant.stat_2482852589").enabled);
    assert!(it.mods.iter().all(|m| m.affix != Some(AffixKind::Prefix)));
}
