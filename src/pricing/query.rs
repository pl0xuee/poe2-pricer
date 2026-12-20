//! Item → QueryPlan, QueryPlan → trade2 search JSON, widening.
//!
//! # Default plans
//!
//! Every plan: `collapse` from `collapse_listings` (one listing per seller), and item states
//! that change the price are required when the item has them: sanctified, mirrored, twice
//! corrupted, fractured and cultivated (`mutated`). Plain items leave them at "any".
//!
//! - **Unique**: `name` + `base_type`, rarity filter `unique` (`uniquefoil` for a foil),
//!   `corrupted = Some(item.corrupted)` (an uncorrupted unique is not compared with cheaper
//!   corrupted copies; Exiled Exchange 2 sends `corrupted: false` too), `sockets_min` = socket
//!   count when it has sockets. Every matched mod is listed as a filter (min = roll ×
//!   tolerance) so the details view can change it. Enabled by default: a roll in the top
//!   quarter ([`TOP_ROLL`]) of a wide range ([`WIDE_RANGE`]), with the minimum raised to the
//!   lowest roll of the range when tolerance would put it below (widening may lower it
//!   further), and on a corrupted unique its enchantments (the corruption outcome).
//!   [`roll_quality`] sums up how well the unique rolled.
//!   An unidentified unique is searched by its name when only one unique uses its base type,
//!   else by base type + rarity, as unidentified.
//! - **Gem**: `base_type`, `gem_level_min` = level, `quality_min` when quality > 0,
//!   `corrupted = Some(item.corrupted)`. No stat filters. `gem_sockets_min` is left for the
//!   details view: whether extra gem sockets change the price is not verified.
//! - **Normal / Magic / Rare**: `base_type` (the real base; `ParseContext::enrich` resolves magic
//!   names) **and** trade `category`, `item_level_min = min(item_level, 82)` (item level 82 is
//!   enough for every mod tier, so a higher floor would only hide equivalent items), rarity
//!   filter `nonunique` for magic and rare items (like Exiled Exchange 2: magic and rare
//!   listings with the same mods are comparable) and `normal` for normal items (a white base is
//!   not priced like a rare of that base), `corrupted = Some(item.corrupted)`.
//!   The item level is sent only for normal, magic and unidentified items: an identified
//!   rare's mods are already known, and jewels, charms and flasks are not priced by it.
//!   Unidentified items with a tier require at least that tier.
//!   Widening drops the base type and keeps the category (magic/rare with checked filters
//!   only).
//!   - Item totals (`prop.*` filters, sent as `equipment_filters` minimums, first in the
//!     list): weapons offer physical, elemental and total DPS and check the one that is at
//!     least half the total (physical first); sceptres offer their spirit; armour checks each
//!     defence total it has. Physical DPS and defences are taken at 20% quality, as trade
//!     compares them. Local mods that only build a checked total are unchecked. White items
//!     and uniques get them unchecked. They are always required (not part of the mod count
//!     group).
//!   - Pseudo totals: resistances, life, mana, attributes, global energy shield (flat and %)
//!     and movement speed from implicit, explicit, fractured, desecrated and crafted mods are
//!     summed into `pseudo.*` filters (ids checked against tests/data/trade_data_stats.json)
//!     and those mods are dropped from the list.
//!     Rune (augment) and enchant mods are not folded: if the trade site counts them too, our
//!     minimum is lower than the listing's total, which only widens the search.
//!     Elemental total: fire/cold/lightning ×1, two-element ×2, "all Elemental" ×3,
//!     element+chaos ×1 (and ×1 to chaos). Attributes: "all Attributes" and two-attribute mods
//!     count towards each attribute they name.
//!     Elemental, chaos and life totals are enabled; the others when one of their mods is
//!     tier 1–2 or valuable for the class ([`is_valuable`]: movement speed on boots, energy
//!     shield on amulets). A total ≤ 0 is not created (its mods stay separate filters).
//!   - Empty prefix and suffix counts (advanced copy of an item that can still be crafted)
//!     are offered unchecked.
//!   - Other matched mods: one filter per stat id (same-id mods summed, like the trade site
//!     shows them; fractured, desecrated and crafted mods use the explicit id when the trade
//!     data has one, so they sum with a matching explicit mod, and fractured/desecrated mods
//!     are also listed under their own id as a disabled filter), min = floor(value × tolerance);
//!     for negative values (a "reduced" line matched to an "increased" stat)
//!     max = ceil(value × tolerance) instead, so lower stays better. Integers are floored to
//!     integers, fractional values to one decimal; whole values below 10 are kept exact (one
//!     unit is already more than the tolerance there).
//!     Enabled when the mod is an explicit/fractured/desecrated/crafted affix with tier ≤ 2, or
//!     its stat is on the per-class valuable list ([`is_valuable`]). Implicit, rune, enchant
//!     and skill mods start disabled.
//!   - `count_min = Some(enabled − 1)` when 3 or more filters are enabled, else None ("and").
//!   - Every stat filter stores the value its bounds came from (`StatFilter::value`), so
//!     widening recomputes them from the roll ([`widen_with`]).
//! - **Waystones** (item class "Waystones", category `map.waystone`): base type (= tier) and
//!   category, their own rarity (`rare`, `magic` or `normal`), no item level, `corrupted =
//!   Some(true)` only when corrupted. Drop chance and item rarity are checked `map_filters`
//!   (`QueryPlan::map`), pack size and monster rarity offered unchecked. Their mods (monster
//!   difficulty, which buyers do not pay for) are listed as disabled filters, no count group.
//!   Widening keeps the base type.
//! - **Currency / other**: `base_type` only (used when poe.ninja has no price).
//!
//! # JSON (checked against tests/data/trade_data_filters.json, 2026-12-14)
//!
//! Differences from the first sketch: `ilvl` and `quality` live in `type_filters` (not
//! `misc_filters`); `rune_sockets` ("Augmentable Sockets") is in `equipment_filters`;
//! `gem_level`, `gem_sockets`, `corrupted` and the other item states are in `misc_filters`;
//! `collapse` is in `trade_filters`; the status option list is
//! `available|securable|onlineleague|online|any`. Disabled stat filters are left out of the
//! body (as Exiled Exchange 2 does), option stats keep their `id|option` form (also as
//! Exiled Exchange 2 sends them) and get no `value` when they carry no number.

use std::collections::HashSet;

use serde_json::{Map, Value, json};

use crate::config::Config;
use crate::model::{
    AffixKind, Item, ItemMod, MiscFlags, ModSource, PROPERTY_PREFIX, QueryPlan, Rarity, StatFilter,
};
use crate::parser::stats::{is_armour_class, is_weapon_class};
use crate::parser::{ParseContext, derived_stats};

/// Item level floor cap for non-unique equipment.
pub const ITEM_LEVEL_CAP: u32 = 82;
/// Tolerance used when the configured one is unusable (not in (0, 1]).
pub const DEFAULT_TOLERANCE: f64 = 0.9;
/// Widening multiplies stat bounds by this: a bound set at 0.9 × roll becomes 0.8 × roll.
pub const WIDEN_FACTOR: f64 = 0.8 / 0.9;
/// Whole stat values smaller than this are not reduced by the tolerance.
pub const SMALL_WHOLE: f64 = 10.0;
/// Mods with this tier or better are enabled by default.
pub const GOOD_TIER: u32 = 2;

/// Valid `query.status.option` values (trade_data_filters.json `status_filters.status`).
pub const STATUS_OPTIONS: &[&str] = &["available", "securable", "onlineleague", "online", "any"];

/// Build the default plan for `item`.
pub fn plan(item: &Item, ctx: &ParseContext, cfg: &Config, league: &str) -> QueryPlan {
    let tol = tolerance(cfg.roll_tolerance);
    let mut p = QueryPlan {
        league: league.to_string(),
        base_type: non_empty(&item.base_type),
        category: None,
        name: None,
        rarity: Some(item.rarity),
        item_level_min: None,
        quality_min: None,
        gem_level_min: None,
        sockets_min: None,
        corrupted: corrupted_filter(item),
        identified: item.unidentified.then_some(false),
        filters: Vec::new(),
        count_min: None,
        listing_status: status_option(&cfg.listing_status).to_string(),
        collapse: cfg.collapse_listings,
        item_level_enabled: item_level_matters(item),
        alt_category: None,
        gem_sockets_min: None,
        unidentified_tier_min: None,
        misc: misc_flags(item),
        map: Vec::new(),
        edited: false,
    };
    match item.rarity {
        Rarity::Unique => {
            p.name = item.name.as_deref().and_then(non_empty);
            if p.name.is_none()
                && item.unidentified
                && let [only] = ctx.bases.uniques_for(&item.base_type)
            {
                // Only one unique uses this base: the item is that unique with unknown rolls.
                p.name = Some(only.clone());
                p.identified = None;
            }
            p.sockets_min = (item.sockets > 0).then_some(item.sockets);
            p.filters = stat_filters(item, ctx, tol, false);
            // Offered, not checked: a unique's price is about its name and mods.
            let mut props = property_filters(item, tol);
            for f in &mut props {
                f.enabled = false;
            }
            p.filters.splice(0..0, props);
        }
        Rarity::Gem => {
            p.gem_level_min = item.gem_level;
            p.quality_min = item.quality.filter(|q| *q > 0);
        }
        Rarity::Normal | Rarity::Magic | Rarity::Rare if is_waystone(item) => {
            // Waystone mods make the map harder; buyers pay for the tier (base type) and the
            // rewards it shows, not for them. They are offered as disabled filters only.
            p.category = ctx.bases.category_for(item);
            p.item_level_min = item.item_level.map(|l| l.min(ITEM_LEVEL_CAP));
            p.filters = stat_filters(item, ctx, tol, false);
            for f in &mut p.filters {
                f.enabled = false;
            }
            p.map = map_filters(item, tol);
        }
        Rarity::Normal | Rarity::Magic | Rarity::Rare => {
            p.category = ctx.bases.category_for(item);
            p.item_level_min = item.item_level.map(|l| l.min(ITEM_LEVEL_CAP));
            if item.unidentified {
                p.unidentified_tier_min = item.unidentified_tier;
            }
            p.filters = stat_filters(item, ctx, tol, true);
            let mut props = property_filters(item, tol);
            if item.rarity == Rarity::Normal {
                // A white base is priced by base type and item level; its totals are offered.
                for f in &mut props {
                    f.enabled = false;
                }
            }
            uncheck_local_contributors(&mut p.filters, &props, ctx);
            p.filters.splice(0..0, props);
            p.count_min = default_count(&p.filters);
        }
        Rarity::Currency | Rarity::Other => {}
    }
    p
}

/// Trade category of waystones.
pub const WAYSTONE_CATEGORY: &str = "map.waystone";

fn is_waystone(item: &Item) -> bool {
    item.item_class == "Waystones"
}

/// Whether the item level floor is sent by default. Off for identified rares (their mods are
/// known, so the item level adds nothing), waystones (the tier is the base type), jewels,
/// charms and flasks; on for normal, magic and unidentified items, where it limits the mods a
/// base can still roll.
fn item_level_matters(item: &Item) -> bool {
    let rolled = item.rarity == Rarity::Rare && !item.unidentified;
    let no_floor = matches!(item.item_class.as_str(), "Jewels" | "Charms" | "Life Flasks" | "Mana Flasks");
    !(rolled || no_floor || is_waystone(item))
}

/// Item states that make a copy worth more or less than a plain one: required when the item
/// has them, "any" otherwise.
fn misc_flags(item: &Item) -> MiscFlags {
    MiscFlags {
        sanctified: item.sanctified.then_some(true),
        mirrored: item.mirrored.then_some(true),
        twice_corrupted: item.twice_corrupted.then_some(true),
        fractured: item.fractured.then_some(true),
        mutated: item.cultivated.then_some(true),
        foil: item.foil && item.rarity == Rarity::Unique,
    }
}

/// `corrupted` filter: equipment, uniques and gems search their own state (an uncorrupted item
/// is not compared with cheaper corrupted copies), like Exiled Exchange 2. Waystones and
/// currency only filter when corrupted.
fn corrupted_filter(item: &Item) -> Option<bool> {
    match item.rarity {
        Rarity::Normal | Rarity::Magic | Rarity::Rare if is_waystone(item) => item.corrupted.then_some(true),
        Rarity::Normal | Rarity::Magic | Rarity::Rare | Rarity::Unique | Rarity::Gem => Some(item.corrupted),
        Rarity::Currency | Rarity::Other => item.corrupted.then_some(true),
    }
}

/// Number of enabled mod filters required: N−1 of N when at least 3 are enabled, otherwise
/// all ("and" group). Property filters (DPS, defences) are always required and not counted.
pub fn default_count(filters: &[StatFilter]) -> Option<u32> {
    let enabled = filters.iter().filter(|f| f.enabled && !f.is_property()).count() as u32;
    (enabled >= 3).then(|| enabled - 1)
}

/// trade2 search body for `plan`.
pub fn to_search_json(plan: &QueryPlan) -> Value {
    let enabled: Vec<&StatFilter> = plan.filters.iter().filter(|f| f.enabled && !f.is_property()).collect();
    let stat_filters: Vec<Value> = enabled.iter().map(|f| stat_filter_json(f)).collect();
    let group = match plan.count_min {
        Some(n) if !enabled.is_empty() => {
            let n = n.clamp(1, enabled.len() as u32);
            json!({"type": "count", "value": {"min": n}, "filters": stat_filters})
        }
        _ => json!({"type": "and", "filters": stat_filters}),
    };

    let mut query = Map::new();
    query.insert("status".into(), json!({"option": status_option(&plan.listing_status)}));
    if let Some(name) = &plan.name {
        query.insert("name".into(), json!(name));
    }
    if let Some(t) = &plan.base_type {
        query.insert("type".into(), json!(t));
    }
    query.insert("stats".into(), json!([group]));

    let mut type_f = Map::new();
    if let Some(c) = &plan.category {
        type_f.insert("category".into(), json!({"option": c}));
    }
    if let Some(r) = rarity_option(plan) {
        type_f.insert("rarity".into(), json!({"option": r}));
    }
    if plan.item_level_enabled
        && let Some(v) = plan.item_level_min
    {
        type_f.insert("ilvl".into(), json!({"min": v}));
    }
    if let Some(v) = plan.quality_min {
        type_f.insert("quality".into(), json!({"min": v}));
    }
    let mut equip_f = Map::new();
    if let Some(v) = plan.sockets_min {
        equip_f.insert("rune_sockets".into(), json!({"min": v}));
    }
    let props = plan.filters.iter().filter(|f| f.is_property());
    insert_ranges(&mut equip_f, props, |f| f.stat_id.trim_start_matches(PROPERTY_PREFIX));
    let mut map_f = Map::new();
    insert_ranges(&mut map_f, plan.map.iter(), |f| f.stat_id.as_str());

    let mut misc_f = Map::new();
    if let Some(v) = plan.gem_level_min {
        misc_f.insert("gem_level".into(), json!({"min": v}));
    }
    if let Some(v) = plan.gem_sockets_min {
        misc_f.insert("gem_sockets".into(), json!({"min": v}));
    }
    if let Some(v) = plan.unidentified_tier_min {
        misc_f.insert("unidentified_tier".into(), json!({"min": v}));
    }
    let m = &plan.misc;
    for (key, flag) in [
        ("corrupted", plan.corrupted),
        ("identified", plan.identified),
        ("sanctified", m.sanctified),
        ("mirrored", m.mirrored),
        ("twice_corrupted", m.twice_corrupted),
        ("fractured_item", m.fractured),
        ("mutated", m.mutated),
    ] {
        if let Some(b) = flag {
            misc_f.insert(key.into(), json!({"option": if b { "true" } else { "false" }}));
        }
    }
    let mut trade_f = Map::new();
    if plan.collapse {
        trade_f.insert("collapse".into(), json!({"option": "true"}));
    }

    let mut filters = Map::new();
    for (key, group) in [
        ("type_filters", type_f),
        ("equipment_filters", equip_f),
        ("map_filters", map_f),
        ("misc_filters", misc_f),
        ("trade_filters", trade_f),
    ] {
        if !group.is_empty() {
            filters.insert(key.into(), json!({"filters": group}));
        }
    }
    if !filters.is_empty() {
        query.insert("filters".into(), Value::Object(filters));
    }

    json!({"query": query, "sort": {"price": "asc"}})
}

/// Enabled range filters as `key: {min, max}` entries of a filter group.
fn insert_ranges<'a>(
    group: &mut Map<String, Value>,
    filters: impl Iterator<Item = &'a StatFilter>,
    key: impl Fn(&StatFilter) -> &str,
) {
    for f in filters.filter(|f| f.enabled) {
        let mut range = Map::new();
        if let Some(v) = f.min {
            range.insert("min".into(), num(v));
        }
        if let Some(v) = f.max {
            range.insert("max".into(), num(v));
        }
        if !range.is_empty() {
            group.insert(key(f).into(), Value::Object(range));
        }
    }
}

/// One widening step at the default tolerance ([`widen_with`] with [`DEFAULT_TOLERANCE`]).
pub fn widen(plan: &QueryPlan) -> Option<(QueryPlan, String)> {
    widen_with(plan, DEFAULT_TOLERANCE)
}

/// One widening step, or None when there is nothing left to relax. `tolerance` is the roll
/// tolerance the plan was built with. Applied together:
/// - stat group needs one match fewer (only while at least 2 are required);
/// - enabled stat bounds: a filter still at its default bounds (`value` known and
///   `(min, max) == bounds(value, tolerance)`) gets `bounds(value, tolerance − 0.1)`
///   (0.9 × roll → 0.8 × roll; small whole values stay exact); an edited filter, or one without
///   a value, has its bounds × [`WIDEN_FACTOR`], again keeping small whole values exact;
/// - magic/rare equipment with enabled mod filters, searched by category, drops the exact
///   base type (not white items, which are priced by their base, and not waystones: their
///   base type is the tier);
/// - enabled waystone property filters are lowered the same way;
/// - uniques drop the socket minimum; gems drop the quality and gem socket minimums.
///
/// Returns the new plan and a short description of what changed.
pub fn widen_with(plan: &QueryPlan, tolerance: f64) -> Option<(QueryPlan, String)> {
    let tol = self::tolerance(tolerance);
    let wider_tol = (tol - 0.1).max(tol / 2.0);
    let mut p = plan.clone();
    let mut changes: Vec<String> = Vec::new();

    let enabled = p.filters.iter().filter(|f| f.enabled && !f.is_property()).count() as u32;
    let any_enabled = p.filters.iter().any(|f| f.enabled);
    if enabled > 0 {
        let required = p.count_min.map_or(enabled, |n| n.clamp(1, enabled));
        if required >= 2 {
            p.count_min = Some(required - 1);
            changes.push(format!("{} of {enabled} mods required", required - 1));
        }
    }

    let relaxed = relax_filters(&mut p.filters, tol, wider_tol) | relax_filters(&mut p.map, tol, wider_tol);
    if relaxed {
        changes.push(format!("mod values lowered to {:.0}% of the rolls", wider_tol * 100.0));
    }

    match p.rarity {
        // Only with mods to search for: without them, "any base in the category" prices the
        // cheapest junk instead of this item (white bases are priced by their base type).
        Some(Rarity::Magic | Rarity::Rare)
            if any_enabled && p.category.is_some() && p.category.as_deref() != Some(WAYSTONE_CATEGORY) =>
        {
            if let Some(base) = p.base_type.take() {
                changes.push(format!("any base type (was {base})"));
            }
        }
        Some(Rarity::Unique) if p.sockets_min.take().is_some() => {
            changes.push("any number of sockets".into());
        }
        Some(Rarity::Gem) => match (p.quality_min.take(), p.gem_sockets_min.take()) {
            (Some(_), Some(_)) => changes.push("any quality and sockets".into()),
            (Some(_), None) => changes.push("any quality".into()),
            (None, Some(_)) => changes.push("any number of sockets".into()),
            (None, None) => {}
        },
        _ => {}
    }

    if changes.is_empty() { None } else { Some((p, changes.join(", "))) }
}

/// Lower the bounds of the enabled filters (see [`widen_with`]). True when any changed.
fn relax_filters(filters: &mut [StatFilter], tol: f64, wider_tol: f64) -> bool {
    let mut relaxed = false;
    for f in filters.iter_mut().filter(|f| f.enabled) {
        if let Some(v) = f.value
            && (f.min, f.max) == bounds(v, tol)
        {
            let wider = bounds(v, wider_tol);
            if wider != (f.min, f.max) {
                (f.min, f.max) = wider;
                relaxed = true;
            }
            continue;
        }
        if let Some(min) = f.min {
            let new = relax(min, false);
            if new != min {
                f.min = Some(new);
                relaxed = true;
            }
        }
        if let Some(max) = f.max {
            let new = relax(max, true);
            if new != max {
                f.max = Some(new);
                relaxed = true;
            }
        }
    }
    relaxed
}

/// Valid status option for the trade query; anything unknown becomes "online".
pub fn status_option(s: &str) -> &'static str {
    let s = s.trim();
    STATUS_OPTIONS.iter().copied().find(|o| o.eq_ignore_ascii_case(s)).unwrap_or("online")
}

/// `type_filters.rarity` option for a plan. Magic and rare equipment share `nonunique`, but a
/// waystone's rarity decides its rewards, so waystones search their own rarity.
fn rarity_option(plan: &QueryPlan) -> Option<&'static str> {
    let waystone = plan.category.as_deref() == Some(WAYSTONE_CATEGORY);
    match plan.rarity? {
        Rarity::Unique if plan.misc.foil => Some("uniquefoil"),
        Rarity::Unique => Some("unique"),
        Rarity::Normal => Some("normal"),
        Rarity::Magic if waystone => Some("magic"),
        Rarity::Rare if waystone => Some("rare"),
        Rarity::Magic | Rarity::Rare => Some("nonunique"),
        Rarity::Currency | Rarity::Gem | Rarity::Other => None,
    }
}

fn stat_filter_json(f: &StatFilter) -> Value {
    let mut obj = Map::new();
    obj.insert("id".into(), json!(f.stat_id));
    let mut value = Map::new();
    if let Some(v) = f.min {
        value.insert("min".into(), num(v));
    }
    if let Some(v) = f.max {
        value.insert("max".into(), num(v));
    }
    if !value.is_empty() {
        obj.insert("value".into(), Value::Object(value));
    }
    obj.insert("disabled".into(), json!(false));
    Value::Object(obj)
}

/// Whole numbers as JSON integers, others as floats.
fn num(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < 1e15 { json!(v as i64) } else { json!(v) }
}

fn tolerance(t: f64) -> f64 {
    if t.is_finite() && t > 0.0 && t <= 1.0 { t } else { DEFAULT_TOLERANCE }
}

fn non_empty(s: &str) -> Option<String> {
    let t = s.trim();
    (!t.is_empty()).then(|| t.to_string())
}

/// Round a bound: floor for minimums, ceil for maximums; integers stay integers, fractional
/// values keep one decimal.
fn round_bound(v: f64, is_max: bool, fractional: bool) -> f64 {
    let scale = if fractional { 10.0 } else { 1.0 };
    // Small epsilon so 0.9 × 30 = 26.999999… still floors to 27.
    let x = v * scale;
    let r = if is_max { (x - 1e-9).ceil() } else { (x + 1e-9).floor() };
    let out = r / scale;
    if out == 0.0 { 0.0 } else { out }
}

/// (min, max) for a stat value: positive → min, negative → max. Whole values below 10 in
/// size are kept exact: one unit is already more than a 10% step there (+3 skill levels must
/// not become +2).
pub fn bounds(value: f64, tol: f64) -> (Option<f64>, Option<f64>) {
    let fractional = value.fract() != 0.0;
    if !fractional && value.abs() < SMALL_WHOLE {
        return if value < 0.0 { (None, Some(value)) } else { (Some(value), None) };
    }
    if value < 0.0 {
        (None, Some(round_bound(value * tol, true, fractional)))
    } else {
        (Some(round_bound(value * tol, false, fractional)), None)
    }
}

/// Lower an existing bound by [`WIDEN_FACTOR`]. Whole values below [`SMALL_WHOLE`] stay exact,
/// as in [`bounds`] (+3 skill levels must not become +2).
fn relax(v: f64, is_max: bool) -> f64 {
    let fractional = v.fract() != 0.0;
    if !fractional && v.abs() < SMALL_WHOLE {
        return v;
    }
    round_bound(v * WIDEN_FACTOR, is_max, fractional)
}

// ---------------------------------------------------------------------------------------------
// Stat filters

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Pseudo {
    Ele,
    Chaos,
    Life,
    Mana,
    Str,
    Dex,
    Int,
    /// Flat maximum energy shield from global mods (not the local "(Local)" stat).
    Es,
    IncEs,
    MoveSpeed,
}

impl Pseudo {
    const ALL: [Pseudo; 10] = [
        Pseudo::Ele,
        Pseudo::Chaos,
        Pseudo::Life,
        Pseudo::Mana,
        Pseudo::Str,
        Pseudo::Dex,
        Pseudo::Int,
        Pseudo::Es,
        Pseudo::IncEs,
        Pseudo::MoveSpeed,
    ];

    fn id(self) -> &'static str {
        match self {
            Pseudo::Ele => "pseudo.pseudo_total_elemental_resistance",
            Pseudo::Chaos => "pseudo.pseudo_total_chaos_resistance",
            Pseudo::Life => "pseudo.pseudo_total_life",
            Pseudo::Mana => "pseudo.pseudo_total_mana",
            Pseudo::Str => "pseudo.pseudo_total_strength",
            Pseudo::Dex => "pseudo.pseudo_total_dexterity",
            Pseudo::Int => "pseudo.pseudo_total_intelligence",
            Pseudo::Es => "pseudo.pseudo_total_energy_shield",
            Pseudo::IncEs => "pseudo.pseudo_increased_energy_shield",
            Pseudo::MoveSpeed => "pseudo.pseudo_increased_movement_speed",
        }
    }

    /// Fallback label template (trade text) if the stat table lacks the pseudo entry.
    fn fallback_text(self) -> &'static str {
        match self {
            Pseudo::Ele => "+#% total Elemental Resistance",
            Pseudo::Chaos => "+#% total to Chaos Resistance",
            Pseudo::Life => "+# total maximum Life",
            Pseudo::Mana => "+# total maximum Mana",
            Pseudo::Str => "+# total to Strength",
            Pseudo::Dex => "+# total to Dexterity",
            Pseudo::Int => "+# total to Intelligence",
            Pseudo::Es => "+# total maximum Energy Shield",
            Pseudo::IncEs => "#% total increased maximum Energy Shield",
            Pseudo::MoveSpeed => "#% increased Movement Speed",
        }
    }

    fn always_enabled(self) -> bool {
        matches!(self, Pseudo::Ele | Pseudo::Chaos | Pseudo::Life)
    }
}

/// Contributions of a stat (by the number after the group prefix) to pseudo totals.
/// Ids verified in tests/data/trade_data_stats.json (same number in every group).
fn pseudo_contrib(stat_number: &str) -> &'static [(Pseudo, f64)] {
    use Pseudo::*;
    match stat_number {
        "stat_3372524247" => &[(Ele, 1.0)],               // +#% to Fire Resistance
        "stat_4220027924" => &[(Ele, 1.0)],               // +#% to Cold Resistance
        "stat_1671376347" => &[(Ele, 1.0)],               // +#% to Lightning Resistance
        "stat_2901986750" => &[(Ele, 3.0)],               // +#% to all Elemental Resistances
        "stat_3441501978" => &[(Ele, 2.0)],               // +#% to Fire and Lightning Resistances
        "stat_2915988346" => &[(Ele, 2.0)],               // +#% to Fire and Cold Resistances
        "stat_4277795662" => &[(Ele, 2.0)],               // +#% to Cold and Lightning Resistances
        "stat_2923486259" => &[(Chaos, 1.0)],             // +#% to Chaos Resistance
        "stat_378817135" => &[(Ele, 1.0), (Chaos, 1.0)],  // +#% to Fire and Chaos Resistances
        "stat_3393628375" => &[(Ele, 1.0), (Chaos, 1.0)], // +#% to Cold and Chaos Resistances
        "stat_3465022881" => &[(Ele, 1.0), (Chaos, 1.0)], // +#% to Lightning and Chaos Resistances
        "stat_3299347043" => &[(Life, 1.0)],              // +# to maximum Life
        "stat_1050105434" => &[(Mana, 1.0)],              // +# to maximum Mana
        "stat_4080418644" => &[(Str, 1.0)],               // +# to Strength
        "stat_3261801346" => &[(Dex, 1.0)],               // +# to Dexterity
        "stat_328541901" => &[(Int, 1.0)],                // +# to Intelligence
        "stat_1379411836" | "stat_2897413282" => &[(Str, 1.0), (Dex, 1.0), (Int, 1.0)], // +# to all Attributes
        "stat_538848803" => &[(Str, 1.0), (Dex, 1.0)], // +# to Strength and Dexterity
        "stat_1535626285" => &[(Str, 1.0), (Int, 1.0)], // +# to Strength and Intelligence
        "stat_2300185227" => &[(Dex, 1.0), (Int, 1.0)], // +# to Dexterity and Intelligence
        "stat_3489782002" => &[(Es, 1.0)],             // +# to maximum Energy Shield
        "stat_2482852589" => &[(IncEs, 1.0)],          // #% increased maximum Energy Shield
        "stat_2250533757" => &[(MoveSpeed, 1.0)],      // #% increased Movement Speed
        _ => &[],
    }
}

/// One stat occurrence on the item (multi-line stats collapsed to one).
#[derive(Debug, Clone)]
struct Occ<'a> {
    stat_id: &'a str,
    value: Option<f64>,
    source: ModSource,
    tier: Option<u32>,
    text: String,
    roll: Option<Roll>,
}

/// Where a modifier's rolls sit in their ranges (advanced copy only).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Roll {
    /// Mean position of the rolled values in their ranges: 0 = lowest, 1 = highest.
    position: f64,
    /// Every range is at least [`WIDE_RANGE`] of its top value.
    wide: bool,
    /// The stat value of the lowest possible roll, when it can be told from the ranges.
    floor: Option<f64>,
}

/// A roll range this wide (relative to its top value) is worth searching on a unique.
pub const WIDE_RANGE: f64 = 0.25;
/// Unique mods rolled at least this far up a wide range are enabled by default.
pub const TOP_ROLL: f64 = 0.75;

fn mod_roll(m: &ItemMod) -> Option<Roll> {
    let ranged: Vec<(f64, f64, f64)> = m
        .values
        .iter()
        .zip(&m.ranges)
        .filter_map(|(v, r)| r.map(|(lo, hi)| (*v, lo, hi)))
        .filter(|(_, lo, hi)| hi > lo)
        .collect();
    if ranged.is_empty() {
        return None;
    }
    let position = ranged.iter().map(|(v, lo, hi)| ((v - lo) / (hi - lo)).clamp(0.0, 1.0)).sum::<f64>()
        / ranged.len() as f64;
    let wide = ranged.iter().all(|(_, lo, hi)| hi - lo >= WIDE_RANGE * hi.abs().max(lo.abs()));
    // The matcher's value is the single number, or the average of an "Adds # to #" pair.
    let all_ranged = ranged.len() == m.values.len();
    let floor = match (m.stat_value, ranged.as_slice()) {
        (Some(s), [(v, lo, _)]) if all_ranged && s == *v => Some(*lo),
        (Some(s), [(a, la, _), (b, lb, _)]) if all_ranged && (s - (a + b) / 2.0).abs() < 0.01 => {
            Some((la + lb) / 2.0)
        }
        _ => None,
    };
    Some(Roll { position, wide, floor })
}

/// How well a unique rolled: the mean position of its explicit rolls in their ranges (0 =
/// every roll at its minimum, 1 = every roll perfect). None without roll ranges (plain copy)
/// or for other rarities.
pub fn roll_quality(item: &Item) -> Option<f64> {
    if item.rarity != Rarity::Unique {
        return None;
    }
    let rolls: Vec<f64> = item
        .mods
        .iter()
        .filter(|m| m.affix == Some(AffixKind::Unique))
        .filter_map(mod_roll)
        .map(|r| r.position)
        .collect();
    (!rolls.is_empty()).then(|| rolls.iter().sum::<f64>() / rolls.len() as f64)
}

fn same_header(a: &ItemMod, b: &ItemMod) -> bool {
    a.source == b.source && a.header == b.header
}

/// Matched mods as occurrences. Consecutive lines from one modifier header that matched the
/// same stat with the same value are one multi-line stat (the matcher gives every line the id).
fn occurrences(item: &Item) -> Vec<Occ<'_>> {
    let mut out: Vec<Occ> = Vec::new();
    let mut prev: Option<&ItemMod> = None;
    for m in &item.mods {
        let Some(id) = m.stat_id.as_deref() else {
            prev = None;
            continue;
        };
        if let Some(p) = prev
            && p.stat_id.as_deref() == Some(id)
            && p.stat_value == m.stat_value
            && same_header(p, m)
            && let Some(last) = out.last_mut()
        {
            last.text.push('\n');
            last.text.push_str(&m.text);
            prev = Some(m);
            continue;
        }
        out.push(Occ {
            stat_id: id,
            value: m.stat_value,
            source: m.source,
            tier: m.tier,
            text: m.text.clone(),
            roll: mod_roll(m),
        });
        prev = Some(m);
    }
    out
}

fn is_affix_source(s: ModSource) -> bool {
    matches!(s, ModSource::Explicit | ModSource::Fractured | ModSource::Desecrated | ModSource::Crafted)
}

fn folds_into_pseudo(s: ModSource) -> bool {
    matches!(
        s,
        ModSource::Implicit
            | ModSource::Explicit
            | ModSource::Fractured
            | ModSource::Desecrated
            | ModSource::Crafted
    )
}

/// The explicit trade id for a fractured/desecrated/crafted occurrence ("desecrated.stat_N" →
/// "explicit.stat_N", any "|option" suffix kept) when the trade data has that explicit stat.
fn explicit_id(ctx: &ParseContext, o: &Occ) -> Option<String> {
    if !matches!(o.source, ModSource::Fractured | ModSource::Desecrated | ModSource::Crafted) {
        return None;
    }
    let (group, rest) = o.stat_id.split_once('.')?;
    if group == "explicit" {
        return None;
    }
    let id = format!("explicit.{rest}");
    let base = id.split('|').next().unwrap_or(&id);
    (ctx.stats.text_of(&id).is_some() || ctx.stats.text_of(base).is_some()).then_some(id)
}

fn stat_number(id: &str) -> &str {
    let base = id.split('|').next().unwrap_or(id);
    base.split_once('.').map_or(base, |(_, n)| n)
}

/// Fill the first '#' of a trade text with a number.
fn fill_template(template: &str, v: f64) -> String {
    let shown = if v.fract() == 0.0 { format!("{}", v as i64) } else { format!("{v:.1}") };
    template.replacen('#', &shown, 1)
}

/// Item-property filters from the item's own numbers: the main DPS figure of a weapon
/// (physical or elemental, whichever is at least half the total; total DPS is offered
/// unchecked), the spirit of a sceptre (unchecked) and every defence total of an armour piece.
///
/// Trade compares physical DPS and defences at 20% quality (checked live, see
/// tests/trade_live_checks.rs), so those use the 20%-quality value and say so in the label
/// when it differs from the shown one. Trade's spirit filter includes maximum quality too,
/// but whether quality raises a sceptre's spirit is not known here, so spirit uses the shown
/// value; below 20% quality its minimum may be low.
fn property_filters(item: &Item, tol: f64) -> Vec<StatFilter> {
    let d = derived_stats(item);
    let mut out = Vec::new();
    let mut push = |key: &str, name: &str, shown: Option<f64>, at_q20: Option<f64>, enabled: bool| {
        let Some(v) = at_q20.filter(|v| v.is_finite() && *v > 0.0) else { return };
        let v = (v * 10.0).round() / 10.0;
        let (min, max) = bounds(v, tol);
        let label = if shown.is_some_and(|s| s.round() != v.round()) {
            format!("{} {name} (at 20% quality)", v.round())
        } else {
            format!("{} {name}", v.round())
        };
        out.push(StatFilter {
            stat_id: format!("{PROPERTY_PREFIX}{key}"),
            label,
            enabled,
            min,
            max,
            value: Some(v),
        });
    };
    if is_weapon_class(&item.item_class) {
        let dps = d.dps_q20.unwrap_or(0.0);
        let main = |v: Option<f64>| v.is_some_and(|v| dps > 0.0 && v >= dps / 2.0);
        let (phys, ele) = (main(d.pdps_q20), main(d.edps));
        push("pdps", "Physical DPS", d.pdps, d.pdps_q20, phys);
        push("edps", "Elemental DPS", d.edps, d.edps, ele && !phys);
        push("dps", "Total DPS", d.dps, d.dps_q20, false);
        if item.item_class == "Sceptres" {
            push("spirit", "Spirit", d.spirit, d.spirit, false);
        }
    } else if is_armour_class(&item.item_class) {
        push("ar", "Armour", d.armour, d.armour_q20, true);
        push("ev", "Evasion Rating", d.evasion, d.evasion_q20, true);
        push("es", "Energy Shield", d.energy_shield, d.energy_shield_q20, true);
    }
    out
}

/// Waystone property filters, sent as `map_filters` (the stat id is the filter key): item
/// drop chance and item rarity checked, pack size and monster rarity offered unchecked.
/// Which of them buyers pay for most is not verified, so all stay editable.
fn map_filters(item: &Item, tol: f64) -> Vec<StatFilter> {
    // `map_rare_monsters` compares "Monster Rarity" (checked live), not "Rare Monsters".
    const MAP_PROPERTIES: &[(&str, &str, bool)] = &[
        ("map_bonus", "Waystone Drop Chance", true),
        ("map_iir", "Item Rarity", true),
        ("map_packsize", "Pack Size", false),
        ("map_rare_monsters", "Monster Rarity", false),
    ];
    let mut out = Vec::new();
    for (key, name, enabled) in MAP_PROPERTIES {
        let Some(prop) = item.properties.iter().find(|p| p.name == *name) else { continue };
        let Some(v) = percent(&prop.value).filter(|v| *v > 0.0) else { continue };
        let (min, max) = bounds(v, tol);
        out.push(StatFilter {
            stat_id: (*key).to_string(),
            label: format!("{}: {}", prop.name, prop.value),
            enabled: *enabled,
            min,
            max,
            value: Some(v),
        });
    }
    out
}

/// "+75%" → 75.
fn percent(v: &str) -> Option<f64> {
    v.trim().trim_start_matches('+').trim_end_matches('%').trim().parse().ok()
}

/// Local mods that only feed a checked DPS/defence total ("#% increased Physical Damage",
/// "+# to Armour" on the item itself) are unchecked: the total already covers them, and
/// requiring both would only hide items that reach the same total another way.
fn uncheck_local_contributors(filters: &mut [StatFilter], props: &[StatFilter], ctx: &ParseContext) {
    // Weapon damage mods are local without saying so on trade ("Adds # to # Fire Damage"
    // vs the global "… to Attacks"); defence mods carry " (Local)".
    const SPEED: &str = "#% increased Attack Speed (Local)";
    let mut exact: Vec<&str> = Vec::new();
    let mut local_words: Vec<&str> = Vec::new();
    for p in props.iter().filter(|p| p.enabled) {
        match p.stat_id.trim_start_matches(PROPERTY_PREFIX) {
            "pdps" => exact.extend(["Adds # to # Physical Damage", "#% increased Physical Damage", SPEED]),
            "edps" => exact.extend([
                "Adds # to # Fire Damage",
                "Adds # to # Cold Damage",
                "Adds # to # Lightning Damage",
                SPEED,
            ]),
            "ar" => local_words.push("Armour"),
            "ev" => local_words.push("Evasion"),
            "es" => local_words.push("Energy Shield"),
            _ => {}
        }
    }
    for f in filters.iter_mut().filter(|f| f.enabled) {
        let Some(text) = ctx.stats.text_of(&f.stat_id) else { continue };
        let local_defence = text.ends_with(" (Local)") && local_words.iter().any(|w| text.contains(w));
        if exact.contains(&text) || local_defence {
            f.enabled = false;
        }
    }
}

fn stat_filters(item: &Item, ctx: &ParseContext, tol: f64, pseudo: bool) -> Vec<StatFilter> {
    let occs = occurrences(item);
    let mut folded = vec![false; occs.len()];
    let mut out: Vec<StatFilter> = Vec::new();

    if pseudo {
        // (total, good tier seen, contributing occurrence indices)
        let mut totals: Vec<(Pseudo, f64, bool, Vec<usize>)> = Vec::new();
        for (i, o) in occs.iter().enumerate() {
            let Some(v) = o.value else { continue };
            if !folds_into_pseudo(o.source) || o.stat_id.contains('|') {
                continue;
            }
            for (p, mult) in pseudo_contrib(stat_number(o.stat_id)) {
                let good = o.tier.is_some_and(|t| t <= GOOD_TIER);
                match totals.iter_mut().find(|(q, ..)| q == p) {
                    Some(entry) => {
                        entry.1 += v * mult;
                        entry.2 |= good;
                        entry.3.push(i);
                    }
                    None => totals.push((*p, v * mult, good, vec![i])),
                }
            }
        }
        totals.sort_by_key(|t| t.0);
        let created: Vec<Pseudo> = totals.iter().filter(|t| t.1 > 0.0).map(|t| t.0).collect();
        for (i, o) in occs.iter().enumerate() {
            let contrib = pseudo_contrib(stat_number(o.stat_id));
            let counted = o.value.is_some() && folds_into_pseudo(o.source) && !o.stat_id.contains('|');
            if counted && !contrib.is_empty() && contrib.iter().all(|(p, _)| created.contains(p)) {
                folded[i] = true;
            }
        }
        for (p, total, good, contributors) in totals.iter().filter(|t| t.1 > 0.0) {
            debug_assert!(Pseudo::ALL.contains(p));
            let template = ctx.stats.text_of(p.id()).unwrap_or(p.fallback_text());
            let (min, max) = bounds(*total, tol);
            let valuable = contributors.iter().any(|&i| {
                ctx.stats.text_of(occs[i].stat_id).is_some_and(|t| is_valuable(&item.item_class, t))
            });
            out.push(StatFilter {
                stat_id: p.id().to_string(),
                label: fill_template(template, *total),
                enabled: p.always_enabled() || *good || valuable,
                min,
                max,
                value: Some(*total),
            });
        }
        out.extend(empty_affix_filters(item, ctx));
    }

    // Merge the rest by stat id, keeping first-seen order. Fractured, desecrated and crafted
    // mods use the explicit id when one exists (like Exiled Exchange 2), so they are summed
    // with a matching explicit mod into one filter; trade matches the explicit id on any of
    // them. Fractured and desecrated ones are also offered under their own id as a disabled
    // filter, so the user can require the special mod.
    struct Merged {
        id: String,
        value: Option<f64>,
        has_none: bool,
        best_tier: Option<u32>,
        affix: bool,
        enchant: bool,
        /// Roll position of a single occurrence (summed stats have none).
        roll: Option<Roll>,
        /// Disabled-only copy under the fractured/desecrated id.
        special: bool,
        texts: Vec<String>,
    }
    fn add(merged: &mut Vec<Merged>, id: String, o: &Occ, special: bool) {
        match merged.iter_mut().find(|m| m.id == id) {
            Some(m) => {
                m.value = match (m.value, o.value) {
                    (Some(a), Some(b)) => Some(a + b),
                    _ => None,
                };
                m.has_none |= o.value.is_none();
                m.best_tier = match (m.best_tier, o.tier) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                m.affix |= is_affix_source(o.source);
                m.enchant |= o.source == ModSource::Enchant;
                m.roll = None;
                m.texts.push(o.text.clone());
            }
            None => merged.push(Merged {
                id,
                value: o.value,
                has_none: o.value.is_none(),
                best_tier: o.tier,
                affix: is_affix_source(o.source),
                enchant: o.source == ModSource::Enchant,
                roll: o.roll,
                special,
                texts: vec![o.text.clone()],
            }),
        }
    }
    let mut merged: Vec<Merged> = Vec::new();
    for (i, o) in occs.iter().enumerate() {
        let explicit = explicit_id(ctx, o);
        if !folded[i] {
            add(&mut merged, explicit.clone().unwrap_or_else(|| o.stat_id.to_string()), o, false);
        }
        if explicit.is_some() && matches!(o.source, ModSource::Fractured | ModSource::Desecrated) {
            add(&mut merged, o.stat_id.to_string(), o, true);
        }
    }

    let unique = item.rarity == Rarity::Unique;
    for m in merged {
        let trade_text = ctx.stats.text_of(&m.id);
        let value = if m.has_none { None } else { m.value };
        let (mut min, max) = value.map_or((None, None), |v| bounds(v, tol));
        let enabled = if unique {
            // A unique is priced by its name, except for a top roll of a wide range and, on a
            // corrupted copy, the corruption enchantment the buyer pays for.
            let top_roll = m.affix
                && value.is_some_and(|v| v > 0.0)
                && m.roll.is_some_and(|r| r.wide && r.position >= TOP_ROLL);
            if top_roll && let (Some(lo), Some(floor)) = (min, m.roll.and_then(|r| r.floor)) {
                min = Some(lo.max(floor));
            }
            top_roll || (m.enchant && item.corrupted)
        } else {
            m.affix
                && !trade_text.is_some_and(is_filler)
                && (m.best_tier.is_some_and(|t| t <= GOOD_TIER)
                    || trade_text.is_some_and(|t| is_valuable(&item.item_class, t)))
        };
        let label = if m.texts.len() == 1 {
            m.texts.into_iter().next().unwrap_or_default()
        } else {
            match (trade_text, value) {
                (Some(t), Some(v)) if t.matches('#').count() == 1 => {
                    let filled = fill_template(t.strip_suffix(" (Local)").unwrap_or(t), v);
                    // Trade texts may lack the item's leading '+' ("# to Armour").
                    if !filled.starts_with('+') && m.texts.iter().all(|x| x.starts_with('+')) {
                        format!("+{filled}")
                    } else {
                        filled
                    }
                }
                _ => m.texts.join(" + "),
            }
        };
        let (label, enabled) = if m.special {
            let group = m.id.split_once('.').map_or("", |(g, _)| g);
            (format!("{label} ({group})"), false)
        } else {
            (label, enabled)
        };
        out.push(StatFilter { stat_id: m.id, label, enabled, min, max, value });
    }
    out
}

/// Most prefixes (and suffixes) an item of this rarity and class can have: 1 on magic and 3
/// on rare weapons, armour and jewellery. None for other classes (jewels, flasks, charms,
/// waystones), whose limits are not checked here.
fn affix_limit(item: &Item) -> Option<usize> {
    let class = item.item_class.as_str();
    let equipment = is_weapon_class(class)
        || is_armour_class(class)
        || matches!(class, "Amulets" | "Rings" | "Belts" | "Quivers");
    match item.rarity {
        Rarity::Magic if equipment => Some(1),
        Rarity::Rare if equipment => Some(3),
        _ => None,
    }
}

/// "# Empty Prefix Modifiers" / "# Empty Suffix Modifiers" filters (minimum count, unchecked)
/// for an item that can still be crafted. Needs the advanced copy, whose `{ }` headers say
/// which mods are prefixes and suffixes; lines under one header are one modifier.
fn empty_affix_filters(item: &Item, ctx: &ParseContext) -> Vec<StatFilter> {
    const EMPTY: [(AffixKind, &str, &str); 2] = [
        (AffixKind::Prefix, "pseudo.pseudo_number_of_empty_prefix_mods", "# Empty Prefix Modifiers"),
        (AffixKind::Suffix, "pseudo.pseudo_number_of_empty_suffix_mods", "# Empty Suffix Modifiers"),
    ];
    let Some(limit) = affix_limit(item) else { return Vec::new() };
    let advanced = item.mods.iter().any(|m| matches!(m.affix, Some(AffixKind::Prefix | AffixKind::Suffix)));
    if !advanced
        || item.unidentified
        || item.corrupted
        || item.mirrored
        || item.unmodifiable
        || item.sanctified
    {
        return Vec::new();
    }
    let mut out = Vec::new();
    for (kind, id, fallback) in EMPTY {
        let headers: HashSet<u32> =
            item.mods.iter().filter(|m| m.affix == Some(kind)).filter_map(|m| m.header).collect();
        let used = headers.len();
        let Some(empty) = limit.checked_sub(used).filter(|n| *n > 0) else { continue };
        let empty = empty as f64;
        out.push(StatFilter {
            stat_id: id.to_string(),
            label: fill_template(ctx.stats.text_of(id).unwrap_or(fallback), empty),
            enabled: false,
            min: Some(empty),
            max: None,
            value: Some(empty),
        });
    }
    out
}

/// Normalized trade text: lowercase, no leading '+', no " (Local)" suffix.
fn normalize_text(t: &str) -> String {
    let t = t.trim().to_lowercase();
    let t = t.strip_suffix(" (local)").unwrap_or(&t);
    t.trim_start_matches('+').to_string()
}

/// Stats that barely move the price; never enabled by default, even from a top-tier hybrid
/// mod ("of Radiance": accuracy + light radius).
const FILLER: &[&str] = &[
    "#% increased light radius",
    "#% increased attribute requirements",
    "# to stun threshold",
    "#% increased stun threshold",
];

fn is_filler(trade_text: &str) -> bool {
    FILLER.contains(&normalize_text(trade_text).as_str())
}

const WEAPON_VALUABLE: &[&str] = &[
    "#% increased physical damage",
    "adds # to # physical damage",
    "adds # to # fire damage",
    "adds # to # cold damage",
    "adds # to # lightning damage",
    "adds # to # chaos damage",
    "#% increased attack speed",
    "#% increased critical hit chance",
    "#% increased critical damage bonus",
    "#% increased spell damage",
    "#% increased cast speed",
    "#% increased critical hit chance for spells",
    "#% increased critical spell damage bonus",
];

const ARMOUR_VALUABLE: &[&str] = &[
    "#% increased armour",
    "# to armour",
    "#% increased evasion rating",
    "# to evasion rating",
    "#% increased energy shield",
    "# to maximum energy shield",
    "#% increased armour and evasion",
    "#% increased armour and energy shield",
    "#% increased evasion and energy shield",
];

/// Per-class "valuable stats": enabled by default even below tier 2 (or in plain copies, which
/// have no tiers). `trade_text` is the trade stat text ("+# to Level of all Spell Skills").
///
/// - every class: `+# to Level of all … Skills/Skill Gems`, `+# to Spirit`
/// - weapons: physical/elemental/chaos flat and % damage, attack/cast speed, crit chance and
///   crit damage (attack and spell)
/// - armour pieces (helmets, body armours, gloves, boots, shields, foci, bucklers): local
///   armour/evasion/energy shield, flat and %
/// - boots: movement speed; gloves: attack speed and "Adds # to # Physical Damage to Attacks";
///   foci: spell damage, cast speed, spell crit chance; amulets: maximum energy shield
pub fn is_valuable(item_class: &str, trade_text: &str) -> bool {
    let t = normalize_text(trade_text);
    if (t.starts_with("# to level of all ") && t.contains("skill")) || t == "# to spirit" {
        return true;
    }
    if is_weapon_class(item_class) && WEAPON_VALUABLE.contains(&t.as_str()) {
        return true;
    }
    if is_armour_class(item_class) && ARMOUR_VALUABLE.contains(&t.as_str()) {
        return true;
    }
    match item_class {
        "Boots" => t == "#% increased movement speed",
        "Gloves" => t == "#% increased attack speed" || t == "adds # to # physical damage to attacks",
        "Foci" => matches!(
            t.as_str(),
            "#% increased spell damage"
                | "#% increased cast speed"
                | "#% increased critical hit chance for spells"
        ),
        "Amulets" => t == "# to maximum energy shield",
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_floor_and_ceil() {
        assert_eq!(bounds(75.0, 0.9), (Some(67.0), None));
        assert_eq!(bounds(30.0, 0.9), (Some(27.0), None));
        assert_eq!(bounds(43.5, 0.9), (Some(39.1), None));
        assert_eq!(bounds(-48.0, 0.9), (None, Some(-43.0)));
        assert_eq!(bounds(1.0, 0.9), (Some(1.0), None));
        assert_eq!(bounds(3.0, 0.9), (Some(3.0), None));
        assert_eq!(bounds(-5.0, 0.9), (None, Some(-5.0)));
        assert_eq!(bounds(10.0, 0.9), (Some(9.0), None));
        assert_eq!(bounds(1.5, 0.9), (Some(1.3), None));
        assert_eq!(bounds(0.0, 0.9), (Some(0.0), None));
        assert_eq!(bounds(100.0, 1.0), (Some(100.0), None));
    }

    #[test]
    fn widening_factor_maps_09_to_08() {
        assert_eq!(relax(90.0, false), 80.0);
        assert_eq!(relax(67.0, false), 59.0); // 59.55 floored
        assert_eq!(relax(-43.0, true), -38.0); // -38.2 ceiled (towards zero = wider)
        assert_eq!(relax(39.1, false), 34.7); // 34.755… floored to one decimal
        // Small whole values stay exact, as in `bounds`.
        assert_eq!(relax(3.0, false), 3.0);
        assert_eq!(relax(-5.0, true), -5.0);
        assert_eq!(relax(1.3, false), 1.1);
    }

    #[test]
    fn status_options() {
        assert_eq!(status_option("online"), "online");
        assert_eq!(status_option("Securable"), "securable");
        assert_eq!(status_option("any"), "any");
        assert_eq!(status_option("bogus"), "online");
    }

    #[test]
    fn tolerance_is_sanitized() {
        assert_eq!(tolerance(0.8), 0.8);
        assert_eq!(tolerance(1.0), 1.0);
        assert_eq!(tolerance(0.0), DEFAULT_TOLERANCE);
        assert_eq!(tolerance(1.5), DEFAULT_TOLERANCE);
        assert_eq!(tolerance(f64::NAN), DEFAULT_TOLERANCE);
    }

    #[test]
    fn filler_table() {
        assert!(is_filler("#% increased Light Radius"));
        assert!(is_filler("+# to Stun Threshold"));
        assert!(!is_filler("+# to Accuracy Rating"));
    }

    #[test]
    fn valuable_table() {
        assert!(is_valuable("Boots", "#% increased Movement Speed"));
        assert!(!is_valuable("Gloves", "#% increased Movement Speed"));
        assert!(is_valuable("Amulets", "+# to Level of all Spell Skills"));
        assert!(is_valuable("Rings", "+# to Spirit"));
        assert!(is_valuable("Body Armours", "#% increased Armour (Local)"));
        assert!(!is_valuable("Rings", "#% increased Armour"));
        assert!(is_valuable("Bows", "Adds # to # Lightning Damage"));
        assert!(!is_valuable("Bows", "+# to Accuracy Rating"));
    }

    #[test]
    fn stat_numbers() {
        assert_eq!(stat_number("explicit.stat_3299347043"), "stat_3299347043");
        assert_eq!(stat_number("explicit.stat_2954116742|56776"), "stat_2954116742");
        assert_eq!(stat_number("pseudo.pseudo_total_life"), "pseudo_total_life");
    }

    #[test]
    fn numbers_serialize_as_integers_when_whole() {
        assert_eq!(num(67.0).to_string(), "67");
        assert_eq!(num(39.1).to_string(), "39.1");
        assert_eq!(num(-43.0).to_string(), "-43");
    }
}
