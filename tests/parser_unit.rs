//! Targeted parser and stat matching tests: ranges, hybrid mods, sign flips, damage
//! averages, local stats, CRLF, rejection of non-items, base resolution, categories.

use std::path::PathBuf;
use std::sync::OnceLock;

use poe2_pricer::model::{AffixKind, Item, ItemMod, ModSource, Rarity};
use poe2_pricer::parser::stats::split_option;
use poe2_pricer::parser::{ParseContext, ParseError, derived_stats, parse_item, unrecognised_mods};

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

fn fixture(name: &str) -> String {
    std::fs::read_to_string(root().join("tests/fixtures").join(format!("{name}.txt"))).unwrap()
}

fn enriched(text: &str) -> Item {
    let mut item = parse_item(text).unwrap();
    ctx().enrich(&mut item);
    item
}

fn find<'a>(item: &'a Item, text: &str) -> &'a ItemMod {
    item.mods.iter().find(|m| m.text == text).unwrap_or_else(|| panic!("no mod {text:?} in {:#?}", item.mods))
}

/// Minimal plain-copy rare with the given class, base and modifier lines.
fn plain_rare(class: &str, base: &str, mods: &[&str]) -> String {
    format!(
        "Item Class: {class}\nRarity: Rare\nTest Name\n{base}\n--------\nItem Level: 80\n--------\n{}\n",
        mods.join("\n")
    )
}

#[test]
fn roll_ranges_are_split_from_values() {
    let item = parse_item(&fixture("magic_item")).unwrap();
    let m = find(&item, "Adds 1 to 50 Lightning Damage");
    assert_eq!(m.values, vec![1.0, 50.0]);
    assert_eq!(m.ranges, vec![Some((1.0, 4.0)), Some((46.0, 66.0))]);
    assert_eq!(m.source, ModSource::Explicit);
    assert_eq!(m.affix, Some(AffixKind::Prefix));
    assert_eq!(m.name.as_deref(), Some("Crackling"));
    assert_eq!(m.tier, Some(7));

    let m = find(&item, "+8 to Strength");
    assert_eq!(m.values, vec![8.0]);
    assert_eq!(m.ranges, vec![Some((5.0, 8.0))]);
}

#[test]
fn reversed_and_decimal_ranges() {
    let item = parse_item(&fixture("armour_high_value_rare_item")).unwrap();
    // "48(50-46)% reduced ..." — range stored as (min, max).
    let m = find(&item, "48% reduced Duration of Bleeding on You");
    assert_eq!(m.values, vec![48.0]);
    assert_eq!(m.ranges, vec![Some((46.0, 50.0))]);

    let item = parse_item(&fixture("fractured_item")).unwrap();
    let m = find(&item, "+4.4% to Critical Hit Chance");
    assert_eq!(m.values, vec![4.4]);
    assert_eq!(m.ranges, vec![Some((3.81, 4.4))]);
}

#[test]
fn hybrid_mod_lines_share_header() {
    let item = parse_item(&fixture("armour_high_value_rare_item")).unwrap();
    let hardened: Vec<&ItemMod> =
        item.mods.iter().filter(|m| m.name.as_deref() == Some("Hardened")).collect();
    assert_eq!(hardened.len(), 2);
    assert_eq!(hardened[0].text, "+70 to Armour");
    assert_eq!(hardened[1].text, "41% increased Armour");
    for m in hardened {
        assert_eq!(m.affix, Some(AffixKind::Prefix));
        assert_eq!(m.tier, Some(1));
        assert_eq!(m.source, ModSource::Explicit);
    }
}

#[test]
fn reduced_line_matches_increased_stat_with_negative_value() {
    let item = enriched(&fixture("armour_high_value_rare_item"));
    let m = find(&item, "48% reduced Duration of Bleeding on You");
    assert_eq!(m.stat_id.as_deref(), Some("explicit.stat_1692879867"));
    assert_eq!(m.stat_value, Some(-48.0));

    // A "reduced" trade text that exists as such keeps its positive value.
    let m = find(&item, "Hits against you have 44% reduced Critical Damage Bonus");
    assert_eq!(m.stat_id.as_deref(), Some("explicit.stat_3855016469"));
    assert_eq!(m.stat_value, Some(44.0));
}

#[test]
fn adds_damage_value_is_average() {
    let item = enriched(&fixture("magic_item"));
    let m = find(&item, "Adds 1 to 50 Lightning Damage");
    assert_eq!(m.stat_id.as_deref(), Some("explicit.stat_3336890334"));
    assert_eq!(m.stat_value, Some(25.5));

    let item = enriched(&fixture("rare_item"));
    let m = find(&item, "Adds 9 to 13 Cold Damage");
    assert_eq!(m.stat_value, Some(11.0));
}

#[test]
fn local_stats_on_armour_and_weapons() {
    let item = enriched(&fixture("armour_high_value_rare_item"));
    assert_eq!(find(&item, "+70 to Armour").stat_id.as_deref(), Some("explicit.stat_3484657501"));
    assert_eq!(find(&item, "103% increased Armour").stat_id.as_deref(), Some("explicit.stat_1062208444"));
    assert_eq!(find(&item, "+256 to Armour").stat_id.as_deref(), Some("desecrated.stat_3484657501"));

    let item = enriched(&fixture("high_damage_rare_item"));
    assert_eq!(find(&item, "+175 to Accuracy Rating").stat_id.as_deref(), Some("explicit.stat_691932474"));
    assert_eq!(
        find(&item, "25% increased Attack Speed").stat_id.as_deref(),
        Some("fractured.stat_210067635")
    );

    // Same lines on jewellery are global.
    let amulet = enriched(&plain_rare(
        "Amulets",
        "Gold Amulet",
        &["+70 to Armour", "20% increased Armour", "+100 to Accuracy Rating", "7% increased Attack Speed"],
    ));
    assert_eq!(find(&amulet, "+70 to Armour").stat_id.as_deref(), Some("explicit.stat_809229260"));
    assert_eq!(find(&amulet, "20% increased Armour").stat_id.as_deref(), Some("explicit.stat_2866361420"));
    assert_eq!(find(&amulet, "+100 to Accuracy Rating").stat_id.as_deref(), Some("explicit.stat_803737631"));
    assert_eq!(
        find(&amulet, "7% increased Attack Speed").stat_id.as_deref(),
        Some("explicit.stat_681332047")
    );

    // Ring evasion is global, unique helmet evasion is local.
    let ring = enriched(&fixture("rare_with_implicit"));
    assert_eq!(find(&ring, "+143 to Evasion Rating").stat_id.as_deref(), Some("explicit.stat_2144192055"));
    let helmet = enriched(&fixture("blood_magic_helmet"));
    assert_eq!(find(&helmet, "+21 to Evasion Rating").stat_id.as_deref(), Some("explicit.stat_53045048"));
}

#[test]
fn crlf_parses_like_lf() {
    let lf = fixture("armour_high_value_rare_item");
    let crlf = fixture("own_crlf_armour_high_value_rare_item");
    assert!(crlf.contains("\r\n"), "CRLF fixture lost its line endings");
    assert_eq!(enriched(&crlf), enriched(&lf));
    // Converting on the fly gives the same result too.
    assert_eq!(enriched(&lf.replace('\n', "\r\n")), enriched(&lf));
}

#[test]
fn non_items_are_rejected() {
    for text in [
        "",
        "   \n\n",
        "hello world",
        "Rarity: Rare\nFoo\nBar",
        "https://www.pathofexile.com/trade2/search/poe2/Standard",
    ] {
        assert_eq!(parse_item(text), Err(ParseError::NotAnItem), "{text:?}");
    }
}

#[test]
fn magic_base_type_is_resolved() {
    let item = enriched(&fixture("magic_item"));
    assert_eq!(item.rarity, Rarity::Magic);
    assert_eq!(item.base_type, "Temple Maul");
    let item = enriched(&fixture("charm_quality"));
    assert_eq!(item.base_type, "Silver Charm");
    let item = enriched(&fixture("high_crit_weapon"));
    assert_eq!(item.base_type, "Spiny Talisman");
    // Rare names are left alone.
    let item = enriched(&fixture("rare_item"));
    assert_eq!(item.base_type, "Rider Bow");
    assert!(ctx().bases.is_base("Rider Bow"));
    assert!(!ctx().bases.is_base("Oblivion Strike"));
}

#[test]
fn categories_from_item_class() {
    let cases = [
        ("normal_item", "armour.helmet"),
        ("magic_item", "weapon.twomace"),
        ("rare_item", "weapon.bow"),
        ("unique_item", "armour.focus"),
        ("rare_with_implicit", "accessory.ring"),
        ("two_implicit_item", "accessory.belt"),
        ("rare_map", "map.waystone"),
        ("charm_quality", "flask.charm"),
        ("high_crit_weapon", "weapon.talisman"),
        ("uncut_skill_gem", "gem"),
        ("own_skill_gem", "gem.metagem"),
        ("own_stackable_currency", "currency"),
    ];
    for (name, cat) in cases {
        let item = enriched(&fixture(name));
        assert_eq!(ctx().bases.category_for(&item).as_deref(), Some(cat), "{name}");
    }
}

#[test]
fn header_flags_and_properties() {
    let item = parse_item(&fixture("own_stackable_currency")).unwrap();
    assert_eq!(item.rarity, Rarity::Currency);
    assert_eq!(item.stack_size, Some((3, 20)));
    assert!(item.mods.is_empty());

    let item = parse_item(&fixture("own_skill_gem")).unwrap();
    assert_eq!(item.rarity, Rarity::Gem);
    assert_eq!(item.gem_level, Some(14));
    assert_eq!(item.quality, Some(13));
    assert!(item.mods.is_empty());

    let item = parse_item(&fixture("normal_item")).unwrap();
    assert_eq!(item.base_type, "Divine Crown");
    assert_eq!(item.name, None);
    assert_eq!(item.quality, Some(9));
    assert_eq!(item.item_level, Some(81));

    let item = parse_item(&fixture("own_unidentified_unique")).unwrap();
    assert!(item.unidentified);
    assert_eq!(item.name, None);
    assert_eq!(item.base_type, "Face Mask");
    assert!(item.mods.is_empty());

    let item = parse_item(&fixture("own_corrupted_unique")).unwrap();
    assert!(item.corrupted);
    assert_eq!(item.name.as_deref(), Some("Mask of the Sanguimancer"));

    let item = parse_item(&fixture("rare_map")).unwrap();
    assert_eq!(item.map_tier, Some(14));
    assert_eq!(item.sockets, 0);

    let item = parse_item(&fixture("bow_three_augments")).unwrap();
    assert_eq!(item.sockets, 3);
    assert!(item.corrupted);
}

#[test]
fn plain_copy_unique_skips_flavour_text() {
    let item = enriched(&fixture("own_plain_unique_focus"));
    let texts: Vec<&str> = item.mods.iter().map(|m| m.text.as_str()).collect();
    assert_eq!(
        texts,
        vec![
            "56% increased Energy Shield",
            "40% increased Mana Regeneration Rate while stationary",
            "+26% to Lightning Resistance",
            "+5% to Maximum Lightning Resistance",
            "40% increased Mana Regeneration Rate",
        ]
    );
    assert!(item.mods.iter().all(|m| m.source == ModSource::Explicit && m.stat_id.is_some()));
}

#[test]
fn plain_copy_tags_apply_per_line() {
    let item = enriched(&fixture("own_plain_rare_amulet"));
    let src = |t: &str| find(&item, t).source;
    assert_eq!(src("Allocates Cooked"), ModSource::Enchant);
    assert_eq!(src("18% increased Rarity of Items found"), ModSource::Implicit);
    assert_eq!(src("+30 to Spirit"), ModSource::Explicit);
    assert_eq!(src("+37% to Cold Resistance"), ModSource::Fractured);
    assert_eq!(src("+3 to Level of all Spell Skills"), ModSource::Explicit);
    assert_eq!(src("+17% to Fire and Chaos Resistances"), ModSource::Desecrated);
    assert_eq!(item.mods.len(), 8);

    // Advanced and plain copies of the same item match the same stats.
    let advanced = enriched(&fixture("new_explicit_type_definitions"));
    let ids = |i: &Item| i.mods.iter().map(|m| (m.text.clone(), m.stat_id.clone())).collect::<Vec<_>>();
    assert_eq!(ids(&item), ids(&advanced));
}

#[test]
fn option_stat_ids_split() {
    let item = enriched(&fixture("new_explicit_type_definitions"));
    let m = find(&item, "Allocates Cooked");
    let id = m.stat_id.as_deref().unwrap();
    assert_eq!(split_option(id), ("enchant.stat_2954116742", Some("56776")));
    assert_eq!(m.stat_value, None);
}

#[test]
fn multi_line_stat_gets_one_id() {
    let item = enriched(&fixture("two_line_one_implicit_item"));
    let a = find(&item, "Adds a Mirror of Delirium to a Map");
    let b = find(&item, "17 uses remaining");
    assert_eq!(a.stat_id.as_deref(), Some("implicit.stat_3879011313"));
    assert_eq!(b.stat_id, a.stat_id);
    assert_eq!(a.stat_value, Some(17.0));
}

#[test]
fn singular_plural_wording() {
    let item = enriched(&fixture("two_implicit_item"));
    let m = find(&item, "Has 2 Charm Slots");
    assert_eq!(m.stat_id.as_deref(), Some("implicit.stat_1416292992"));
    assert_eq!(m.stat_value, Some(2.0));

    let item = enriched(&fixture("bow_three_augments"));
    let m = find(&item, "Bow Attacks fire an additional Arrow");
    assert_eq!(m.stat_id.as_deref(), Some("rune.stat_3885405204"));
    assert_eq!(m.stat_value, Some(1.0));

    let item = enriched(&fixture("high_damage_rare_item"));
    let m = find(&item, "Loads 2 additional bolts");
    assert_eq!(m.stat_id.as_deref(), Some("explicit.stat_1967051901"));
    assert_eq!(m.stat_value, Some(2.0));
}

#[test]
fn granted_skills() {
    let item = enriched(&fixture("wand_rare_item"));
    let m = find(&item, "Grants Skill: Level 20 Chaos Bolt");
    assert_eq!(m.source, ModSource::Skill);
    assert_eq!(m.stat_id.as_deref(), Some("skill.chaosbolt"));
    assert_eq!(m.stat_value, Some(20.0));

    let item = enriched(&fixture("normal_shield"));
    let m = find(&item, "Grants Skill: Raise Shield");
    assert_eq!(m.source, ModSource::Skill);
    assert_eq!(m.stat_id.as_deref(), Some("skill.shield_block"));
    assert_eq!(m.stat_value, None);
}

#[test]
fn same_text_different_ids_resolved_by_class() {
    // "#% increased Spirit" is local on sceptres.
    let item = enriched(&fixture("spectre_inc_spirit"));
    assert_eq!(find(&item, "52% increased Spirit").stat_id.as_deref(), Some("explicit.stat_3984865854"));
    let amulet = enriched(&plain_rare("Amulets", "Gold Amulet", &["12% increased Spirit"]));
    assert_eq!(find(&amulet, "12% increased Spirit").stat_id.as_deref(), Some("explicit.stat_1416406066"));
}

#[test]
fn text_of_returns_trade_text() {
    let stats = &ctx().stats;
    assert_eq!(stats.text_of("explicit.stat_3299347043"), Some("# to maximum Life"));
    assert_eq!(stats.text_of("explicit.stat_3484657501"), Some("# to Armour (Local)"));
    assert_eq!(stats.text_of("enchant.stat_2954116742|56776"), Some("Allocates Cooked"));
    assert_eq!(stats.text_of("explicit.stat_0"), None);
}

#[test]
fn truncated_and_odd_input_never_panics() {
    let dir = root().join("tests/fixtures");
    let mut texts: Vec<String> = std::fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .filter(|p| p.extension().is_some_and(|e| e == "txt"))
        .map(|p| std::fs::read_to_string(p).unwrap())
        .collect();
    texts.push(
        "Item Class: Rings\nRarity: Rare\nÄ\n--------\n+€5(—-) to ü\n1-\n(5-\n-\n+\n#\n1,\n.5\n-(-)\n{ }\n{\n\u{200b}"
            .to_string(),
    );
    texts.push("Item Class:\n--------\n--------".to_string());
    for text in &texts {
        // Every prefix ending on a char boundary.
        for (end, _) in text.char_indices() {
            if let Ok(mut item) = parse_item(&text[..end]) {
                ctx().enrich(&mut item);
            }
        }
        if let Ok(mut item) = parse_item(text) {
            ctx().enrich(&mut item);
        }
    }
}

#[test]
fn unmatched_mods_are_kept() {
    let item = enriched(&plain_rare("Rings", "Ruby Ring", &["Your hair turns blue", "+10 to maximum Life"]));
    let m = find(&item, "Your hair turns blue");
    assert_eq!(m.stat_id, None);
    assert_eq!(m.stat_value, None);
    assert_eq!(find(&item, "+10 to maximum Life").stat_id.as_deref(), Some("explicit.stat_3299347043"));
    assert_eq!(unrecognised_mods(&item), vec!["Your hair turns blue".to_string()]);
    assert!(unrecognised_mods(&enriched(&fixture("own_plain_rare_body_armour"))).is_empty());
    // Any source counts, and a repeated line is listed once.
    let runes = enriched(&plain_rare("Rings", "Ruby Ring", &["Your hair turns blue (rune)"; 2]));
    assert_eq!(runes.mods[0].source, ModSource::Rune);
    assert_eq!(unrecognised_mods(&runes), vec!["Your hair turns blue".to_string()]);
}

#[test]
fn special_states_from_fixtures() {
    let item = parse_item(&fixture("unidentified_tier")).unwrap();
    assert!(item.unidentified);
    assert_eq!(item.unidentified_tier, Some(4));

    let item = parse_item(&fixture("fractured_item")).unwrap();
    assert!(item.fractured);
    let item = parse_item(&fixture("fractured_item_no_mod_marked")).unwrap();
    assert!(item.fractured);

    let item = parse_item(&fixture("own_corrupted_unique")).unwrap();
    assert!(item.corrupted && !item.twice_corrupted);
    for name in ["own_plain_rare_body_armour", "unique_item", "own_corrupted_unique"] {
        let item = parse_item(&fixture(name)).unwrap();
        assert!(!item.foil && !item.cultivated && !item.sanctified, "{name}");
    }
    assert!(!parse_item(&fixture("own_plain_rare_body_armour")).unwrap().fractured);
}

#[test]
fn unique_names_by_base_type() {
    assert_eq!(ctx().bases.uniques_for("Face Mask"), ["Mask of the Sanguimancer".to_string()]);
    assert!(ctx().bases.uniques_for("Soldier Cuirass").is_empty());
    // Midnight Braid is also listed on this base, as a legacy unique: left out.
    assert_eq!(
        ctx().bases.uniques_for("Rawhide Belt"),
        ["Meginord's Girdle".to_string(), "Umbilicus Immortalis".to_string()]
    );
}

/// Minimal plain-copy magic item (flask, charm, tablet, ...) with the given modifier lines.
fn plain_magic(class: &str, base: &str, mods: &[&str]) -> String {
    format!(
        "Item Class: {class}\nRarity: Magic\n{base}\n--------\nItem Level: 80\n--------\n{}\n",
        mods.join("\n")
    )
}

fn stat_of(item: &Item, text: &str) -> (Option<String>, Option<f64>) {
    let m = find(item, text);
    (m.stat_id.clone(), m.stat_value)
}

#[test]
fn duration_resolves_flask_or_charm() {
    let flask = enriched(&plain_magic("Life Flasks", "Ultimate Life Flask", &["30% increased Duration"]));
    assert_eq!(
        stat_of(&flask, "30% increased Duration"),
        (Some("explicit.stat_1256719186".into()), Some(30.0))
    );
    let flask = enriched(&plain_magic("Mana Flasks", "Ultimate Mana Flask", &["20% reduced Duration"]));
    assert_eq!(
        stat_of(&flask, "20% reduced Duration"),
        (Some("explicit.stat_1256719186".into()), Some(-20.0))
    );
    let charm = enriched(&plain_magic("Charms", "Thawing Charm", &["25% increased Duration"]));
    assert_eq!(
        stat_of(&charm, "25% increased Duration"),
        (Some("explicit.stat_2541588185".into()), Some(25.0))
    );
}

#[test]
fn mana_on_kill_resolves_jewel_or_shield() {
    let line = "Recover 2% of maximum Mana on Kill";
    let jewel = enriched(&plain_magic("Jewels", "Sapphire", &[line]));
    assert_eq!(stat_of(&jewel, line), (Some("explicit.stat_1604736568".into()), Some(2.0)));
    let shield = enriched(&plain_rare("Shields", "Tower Shield", &[line]));
    assert_eq!(stat_of(&shield, line), (Some("explicit.stat_1030153674".into()), Some(2.0)));
    // The rune group only has the plain stat.
    let rune =
        enriched(&plain_rare("Shields", "Tower Shield", &["Recover 2% of maximum Mana on Kill (rune)"]));
    assert_eq!(stat_of(&rune, line).0.as_deref(), Some("rune.stat_1030153674"));
}

#[test]
fn tablet_strongbox_resolves_overseer() {
    let line = "Map contains an additional Strongbox";
    let overseer = enriched(&plain_magic("Tablet", "Overseer Tablet", &[line]));
    assert_eq!(stat_of(&overseer, line), (Some("explicit.stat_3040603554".into()), Some(1.0)));
    let other = enriched(&plain_magic("Tablet", "Precursor Tablet", &[line]));
    assert_eq!(stat_of(&other, line), (Some("explicit.stat_3240183538".into()), Some(1.0)));
    let plural =
        enriched(&plain_magic("Tablet", "Precursor Tablet", &["Map contains 2 additional Strongboxes"]));
    assert_eq!(
        stat_of(&plural, "Map contains 2 additional Strongboxes"),
        (Some("explicit.stat_3240183538".into()), Some(2.0))
    );
}

#[test]
fn game_text_variants_match_trade_text() {
    let cases: &[(&str, &str, &str, f64)] = &[
        // No-number forms of "#% chance to ..." stats.
        ("Rings", "Always Poison on Hit", "explicit.stat_795138349", 100.0),
        ("Rings", "Blind Enemies on Hit", "explicit.stat_2221570601", 100.0),
        ("Rings", "Gain a Power Charge on Critical Hit", "explicit.stat_3814876985", 100.0),
        // "No X" = -100% increased X.
        ("Rings", "No Physical Damage", "explicit.stat_1509134228", -100.0),
        ("Rings", "No Strength Requirement", "explicit.stat_295075366", -100.0),
        // slower/faster and Lose/Gain/Recover: value negated.
        ("Rings", "10% slower Curse Activation", "explicit.stat_1104825894", -10.0),
        ("Rings", "Lose 5 Mana when you Block", "explicit.stat_2122183138", -5.0),
        ("Rings", "Lose 3 Life per enemy killed", "explicit.stat_3695891184", -3.0),
        ("Rings", "Lose 2% of maximum Life on Kill", "explicit.stat_2023107756", -2.0),
        // Flask wording.
        (
            "Life Flasks",
            "25% increased Charges per use. -1% to this value when used",
            "explicit.stat_388617051",
            25.0,
        ),
        // Tablet "in your Maps" wording.
        ("Tablet", "12% increased Rarity of Items found in your Maps", "explicit.stat_2306002879", 12.0),
        ("Tablet", "Breaches in your Maps open and close 20% slower", "explicit.stat_2504358770", -20.0),
    ];
    for (class, line, id, value) in cases {
        let item = enriched(&plain_magic(class, "Test Base", &[line]));
        assert_eq!(stat_of(&item, line), (Some((*id).to_string()), Some(*value)), "{line}");
    }
}

#[test]
fn meta_gem_without_item_class_parses() {
    let item = enriched(&fixture("meta_skill_gem"));
    assert_eq!(item.item_class, "Skill Gems");
    assert_eq!(item.rarity, Rarity::Gem);
    assert_eq!(item.base_type, "Mirage Archer");
    assert_eq!(item.gem_level, Some(14));
    assert_eq!(ctx().bases.category_for(&item).as_deref(), Some("gem.metagem"));
    assert!(item.raw.starts_with("Rarity: Gem"), "raw text is kept as copied");

    let support =
        "Rarity: Gem\nMagnified Area I\n--------\nSupport, AoE\nLevel: 1\n--------\nSupports any skill.";
    let item = parse_item(support).unwrap();
    assert_eq!(item.item_class, "Support Gems");
    assert_eq!(ctx().bases.category_for(&item).as_deref(), Some("gem.supportgem"));

    // Other text without an Item Class line is still rejected.
    for text in ["Rarity: Rare\nFoo\nBar", "Rarity: Gem\nA\nB\nC\nD", "Rarity: Gem"] {
        assert_eq!(parse_item(text), Err(ParseError::NotAnItem), "{text:?}");
    }
}

#[test]
fn weapon_dps_is_computed() {
    let item = parse_item(&fixture("high_damage_rare_item")).unwrap();
    let d = derived_stats(&item);
    assert_eq!(d.physical, Some((414.0, 1043.0)));
    assert_eq!(d.aps, Some(2.07));
    assert_eq!(d.crit, Some(5.0));
    // avg(414, 1043) × 2.07 = 1507.995
    assert_eq!(d.pdps, Some(1508.0));
    assert_eq!(d.edps, None);
    assert_eq!(d.dps, Some(1508.0));
    // Quality 29% is above 20: the normalised value is unchanged.
    assert_eq!(d.pdps_q20, Some(1508.0));
    assert_eq!(d.armour, None);

    // Elemental damage: several comma-separated ranges, plus per-element lines.
    let wand = "Item Class: Bows\nRarity: Rare\nX\nShortbow\n--------\nQuality: +10%\n\
                Physical Damage: 10-20\nElemental Damage: 27-36 (fire), 9-13 (cold)\n\
                Lightning Damage: 5-82 (lightning)\nChaos Damage: 10-30 (augmented)\n\
                Critical Hit Chance: 5.00%\nAttacks per Second: 1.50 (augmented)\n--------\nItem Level: 80";
    let d = derived_stats(&parse_item(wand).unwrap());
    assert_eq!(d.pdps, Some(22.5));
    // (31.5 + 11 + 43.5) × 1.5 = 129
    assert_eq!(d.edps, Some(129.0));
    assert_eq!(d.cdps, Some(30.0));
    assert_eq!(d.dps, Some(181.5));
    // Physical scaled from 10% to 20% quality: 22.5 × 1.2 / 1.1.
    assert_eq!(d.pdps_q20, Some(24.5));
    assert_eq!(d.dps_q20, Some(183.5));
}

#[test]
fn armour_defences_are_computed() {
    let item = parse_item(&fixture("armour_high_value_rare_item")).unwrap();
    let d = derived_stats(&item);
    assert_eq!(d.armour, Some(3075.0));
    assert_eq!(d.armour_q20, Some(3075.0));
    assert_eq!(d.evasion, None);
    assert_eq!(d.energy_shield, None);
    assert_eq!(d.pdps, None);

    let text = "Item Class: Shields\nRarity: Rare\nX\nTower Shield\n--------\nQuality: +5%\n\
                Block chance: 25%\nArmour: 1,050 (augmented)\nEvasion Rating: 210\nEnergy Shield: 42\n\
                --------\nItem Level: 80";
    let d = derived_stats(&parse_item(text).unwrap());
    assert_eq!(d.block, Some(25.0));
    assert_eq!(d.armour, Some(1050.0));
    // Normalised to 20% quality: 1050 × 1.2 / 1.05 = 1200.
    assert_eq!(d.armour_q20, Some(1200.0));
    assert_eq!(d.evasion_q20, Some(240.0));
    assert_eq!(d.energy_shield_q20, Some(48.0));

    // Corrupted items cannot gain quality: no normalisation.
    let d = derived_stats(&parse_item(&format!("{text}\n--------\nCorrupted")).unwrap());
    assert_eq!(d.armour_q20, Some(1050.0));

    let sceptre = "Item Class: Sceptres\nRarity: Rare\nX\nRattling Sceptre\n--------\nSpirit: 152 (augmented)\n\
                   --------\nItem Level: 80";
    assert_eq!(derived_stats(&parse_item(sceptre).unwrap()).spirit, Some(152.0));
}

#[test]
fn catalyst_quality_is_read() {
    let text = "Item Class: Rings\nRarity: Rare\nGale Loop\nRuby Ring\n--------\nQuality (Attack Modifiers): +20% (augmented)\n--------\nItem Level: 80\n--------\n+30% to Fire Resistance\n";
    let item = parse_item(text).unwrap();
    assert_eq!(item.quality, Some(20));
}

#[test]
fn reworded_mods_find_their_trade_stat() {
    let charm = enriched(&fixture("charm_quality"));
    assert_eq!(find(&charm, "51% increased Charges").stat_id.as_deref(), Some("explicit.stat_1366840608"));
    let map = enriched(&fixture("rare_map"));
    assert_eq!(
        find(&map, "+26% to Monster Critical Damage Bonus").stat_id.as_deref(),
        Some("explicit.stat_57326096")
    );
}

#[test]
fn uncut_gem_level_comes_from_the_name() {
    let text = "Item Class: Uncut Skill Gems\nRarity: Currency\nUncut Skill Gem (Level 19)\n--------\nStack Size: 1/1\n";
    assert_eq!(parse_item(text).unwrap().gem_level, Some(19));
}

#[test]
fn descriptions_without_item_level_are_not_mods() {
    let text = "Item Class: Map Fragments\nRarity: Normal\nSimulacrum Splinter\n--------\nStack Size: 3/300\n--------\nA fragment of memory.\n--------\nCombine 300 Splinters to create a Simulacrum.\n";
    let item = parse_item(text).unwrap();
    assert!(item.mods.is_empty(), "{:#?}", item.mods);
}

#[test]
fn relic_help_text_is_not_a_mod() {
    let text = "Item Class: Relics\nRarity: Magic\nAmphora Relic of Haste\n--------\nItem Level: 70\n--------\n+5% to Honour Resistance\n--------\nPlace this item on the Relic Altar at the start of the Trial of the Sekhemas\n";
    let item = parse_item(text).unwrap();
    assert!(item.mods.iter().all(|m| !m.text.starts_with("Place this")), "{:#?}", item.mods);
}
