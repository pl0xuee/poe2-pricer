//! Mod text → trade stat id matching, and base type index.
//!
//! Matching works on *templates*: every number in a line becomes `#`, signs in front of
//! numbers are dropped, whitespace is collapsed. Trade stat texts ("# to maximum Life",
//! "Every 10 seconds, gain ...") go through the same function, remembering which `#` were
//! real placeholders and which were literal numbers, so "Every 10 seconds" only matches a
//! line that really says 10.
//!
//! On top of exact template lookup the matcher handles:
//! - "reduced"/"less" lines whose trade stat only exists as "increased"/"more" (and the
//!   reverse), with the value sign-flipped;
//! - multi-line trade stats (consecutive lines of the same modifier);
//! - `(Local)` trade variants, chosen for weapon/armour local modifiers (as Exiled
//!   Exchange 2 does);
//! - identical trade texts with different ids, resolved per item class with the same rules
//!   as Exiled Exchange 2's stat table;
//! - trade texts with a trailing disambiguation like " (Gold Piles)";
//! - "Grants Skill: X" lines without a level;
//! - singular/plural wording ("Has 2 Charm Slots" vs trade "Has # Charm Slot", "fire an
//!   additional Arrow" vs "fire # additional Arrows"), used only when the loose form of the
//!   line points at exactly one trade text.

use std::collections::{HashMap, HashSet};

use serde::Deserialize;

use super::text::{is_sign_position, scan_number};
use crate::model::{Item, ItemMod, ModSource, Rarity};

// ---------------------------------------------------------------------------------------
// Trade JSON shapes (tolerant: unknown fields ignored, missing ones defaulted)
// ---------------------------------------------------------------------------------------

#[derive(Deserialize)]
struct StatsResponse {
    #[serde(default)]
    result: Vec<StatGroupJson>,
}

#[derive(Deserialize)]
struct StatGroupJson {
    #[serde(default)]
    id: String,
    #[serde(default)]
    entries: Vec<StatEntryJson>,
}

#[derive(Deserialize)]
struct StatEntryJson {
    id: String,
    text: String,
    #[serde(default)]
    option: Option<StatOptionsJson>,
}

#[derive(Deserialize)]
struct StatOptionsJson {
    #[serde(default)]
    options: Vec<StatOptionJson>,
}

#[derive(Deserialize)]
struct StatOptionJson {
    id: serde_json::Value,
    text: String,
}

#[derive(Deserialize)]
struct ItemsResponse {
    #[serde(default)]
    result: Vec<ItemGroupJson>,
}

#[derive(Deserialize)]
struct ItemGroupJson {
    #[serde(default)]
    entries: Vec<ItemEntryJson>,
}

#[derive(Deserialize)]
struct ItemEntryJson {
    #[serde(rename = "type")]
    kind: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    flags: ItemFlagsJson,
    /// "legacy" for uniques that no longer drop.
    #[serde(default)]
    disc: Option<String>,
}

#[derive(Deserialize, Default)]
struct ItemFlagsJson {
    #[serde(default)]
    unique: bool,
}

// ---------------------------------------------------------------------------------------
// Templates
// ---------------------------------------------------------------------------------------

/// Turn a line into a lookup key: numbers → `#`, signs before numbers/`#` dropped,
/// whitespace collapsed per line. Returns the key and, per `#` in the key, `None` for a
/// literal `#` placeholder or `Some(value)` (sign-applied) for a number found in the text.
pub(crate) fn template(s: &str) -> (String, Vec<Option<f64>>) {
    let b = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut slots = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        if (c == b'+' || c == b'-')
            && is_sign_position(s, i)
            && i + 1 < b.len()
            && (b[i + 1].is_ascii_digit() || b[i + 1] == b'#')
        {
            if b[i + 1] == b'#' {
                out.push('#');
                slots.push(None);
                i += 2;
                continue;
            }
            if let Some((v, e)) = scan_number(s, i + 1) {
                out.push('#');
                slots.push(Some(if c == b'-' { -v } else { v }));
                i = e;
                continue;
            }
        }
        if c == b'#' {
            out.push('#');
            slots.push(None);
            i += 1;
            continue;
        }
        if c.is_ascii_digit()
            && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'.'))
            && let Some((v, e)) = scan_number(s, i)
        {
            out.push('#');
            slots.push(Some(v));
            i = e;
            continue;
        }
        match s[i..].chars().next() {
            Some(ch) => {
                out.push(ch);
                i += ch.len_utf8();
            }
            None => break,
        }
    }
    let key = out
        .split('\n')
        .map(|l| l.split_whitespace().collect::<Vec<_>>().join(" "))
        .collect::<Vec<_>>()
        .join("\n");
    (key, slots)
}

/// Swap "increased"↔"reduced" and "more"↔"less" (whole words). Returns None if nothing
/// was swapped.
fn swap_polarity(key: &str) -> Option<String> {
    let mut changed = false;
    let lines: Vec<String> = key
        .split('\n')
        .map(|line| {
            line.split(' ')
                .map(|w| {
                    let r = match w {
                        "increased" => "reduced",
                        "reduced" => "increased",
                        "more" => "less",
                        "less" => "more",
                        "Increased" => "Reduced",
                        "Reduced" => "Increased",
                        _ => return w.to_string(),
                    };
                    changed = true;
                    r.to_string()
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect();
    changed.then(|| lines.join("\n"))
}

/// Trade wordings of a game text that differs from the trade text, with the value
/// transformed so it compares the same way (Exiled Exchange 2 keeps these as extra
/// "matchers" per stat). Tried in order after the text itself fails to match:
/// - "... in your Maps" / "Your Maps contain|have" → "... in Map" / "Map contains|has";
/// - a trailing ". -1% to this value when used" (flask charges) is dropped;
/// - "slower" ↔ "faster", value negated;
/// - "Lose N ..." → "Gain -N ...", "Recover -N ...", "Lose N X when ..." → "-N X gained when ...";
/// - lines without numbers: "Always X" / "X" → "100% chance to X" (also "100% Global chance
///   to X"), "No X" → "-100% increased X".
///
/// Each rule also applies to the results of the rules before it, so "in your Maps ... slower"
/// gets both rewrites.
fn alternative_texts(text: &str) -> Vec<String> {
    let rules: [fn(&str) -> Vec<String>; 6] =
        [alt_maps, alt_used_suffix, alt_speed, alt_lose, alt_no_number, alt_reworded];
    let mut out: Vec<String> = vec![text.to_string()];
    for rule in rules {
        let new: Vec<String> = out.iter().flat_map(|t| rule(t)).collect();
        out.extend(new);
    }
    out.remove(0);
    out
}

/// Item texts the trade site words differently.
fn alt_reworded(t: &str) -> Vec<String> {
    // Charm/flask suffix: "51% increased Charges" is the trade site's "increased maximum Charges".
    if let Some(n) = t.strip_suffix("% increased Charges")
        && !n.is_empty()
        && !n.contains(' ')
    {
        return vec![format!("{n}% increased maximum Charges")];
    }
    // Waystone: "+26% to Monster Critical Damage Bonus" → "Monsters have 26% Critical Damage Bonus".
    if let Some(n) = t.strip_suffix("% to Monster Critical Damage Bonus")
        && !n.is_empty()
        && !n.contains(' ')
    {
        return vec![format!("Monsters have {}% Critical Damage Bonus", n.trim_start_matches('+'))];
    }
    vec![]
}

fn alt_maps(t: &str) -> Vec<String> {
    let r = t
        .replace(" in your Maps", " in Map")
        .replace("Your Maps contain ", "Map contains ")
        .replace("Your Maps have ", "Map has ");
    if r == t { vec![] } else { vec![r] }
}

fn alt_used_suffix(t: &str) -> Vec<String> {
    match t.rsplit_once(". ") {
        Some((head, tail)) if tail.ends_with("to this value when used") => vec![head.to_string()],
        _ => vec![],
    }
}

fn alt_speed(t: &str) -> Vec<String> {
    let words: Vec<&str> = t.split(' ').collect();
    let swapped: Vec<&str> = words
        .iter()
        .map(|w| match *w {
            "slower" => "faster",
            "faster" => "slower",
            w => w,
        })
        .collect();
    if swapped == words {
        return vec![];
    }
    negate_first_number(&swapped.join(" ")).into_iter().collect()
}

fn alt_lose(t: &str) -> Vec<String> {
    let Some(neg) = t.strip_prefix("Lose ").and_then(negate_first_number) else {
        return vec![];
    };
    let mut alts = vec![format!("Gain {neg}"), format!("Recover {neg}")];
    if let Some((what, cond)) = neg.split_once(" when ") {
        alts.push(format!("{what} gained when {cond}"));
    }
    alts
}

fn alt_no_number(t: &str) -> Vec<String> {
    if t.contains('\n') || t.chars().any(|c| c.is_ascii_digit()) {
        return vec![];
    }
    if let Some(rest) = t.strip_prefix("No ") {
        return vec![format!("-100% increased {rest}")];
    }
    let rest = t.strip_prefix("Always ").unwrap_or(t);
    let mut chars = rest.chars();
    let lower: String = chars.next().map(|c| c.to_lowercase().chain(chars).collect()).unwrap_or_default();
    vec![
        format!("100% chance to {rest}"),
        format!("100% chance to {lower}"),
        format!("100% Global chance to {rest}"),
    ]
}

/// Flip the sign of the first number in `text` ("10% slower" → "-10% slower",
/// "-5 to X" → "5 to X"). None when there is no number.
fn negate_first_number(text: &str) -> Option<String> {
    let b = text.as_bytes();
    let start = (0..b.len()).find(|&i| {
        b[i].is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'.'))
    })?;
    let signed = start > 0 && matches!(b[start - 1], b'-' | b'+') && is_sign_position(text, start - 1);
    let mut out = String::with_capacity(text.len() + 1);
    if signed {
        out.push_str(&text[..start - 1]);
        if b[start - 1] == b'+' {
            out.push('-');
        }
    } else {
        out.push_str(&text[..start]);
        out.push('-');
    }
    out.push_str(&text[start..]);
    Some(out)
}

/// Replace the article in "an additional"/"a additional" with `count` so singular and
/// plural wordings line up ("fire an additional Arrow" ~ "fire # additional Arrows").
fn number_articles(text: &str, count: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for (n, line) in text.split('\n').enumerate() {
        if n > 0 {
            out.push('\n');
        }
        let words: Vec<&str> = line.split(' ').collect();
        for (i, w) in words.iter().enumerate() {
            if i > 0 {
                out.push(' ');
            }
            let next_additional = words.get(i + 1).is_some_and(|nw| *nw == "additional");
            if next_additional && matches!(*w, "an" | "a" | "An" | "A") {
                out.push_str(count);
            } else {
                out.push_str(w);
            }
        }
    }
    out
}

/// Loose form of a template key: plural "s" dropped from every word ("Charm Slots" →
/// "Charm Slot", "uses" → "use"). Applied to both sides, so only equality matters.
fn depluralize(key: &str) -> String {
    key.split('\n')
        .map(|line| {
            line.split(' ')
                .map(|w| {
                    let w = match w.strip_suffix('s') {
                        Some(stem) if stem.len() >= 3 && !stem.ends_with('s') => stem,
                        _ => w,
                    };
                    // "-es" plurals: "Strongboxes"/"Strongbox" and "Abysses"/"Abyss" both end
                    // up as the bare stem ("Axes"/"Axe" both become "Ax").
                    if ["xe", "che", "she", "sse"].iter().any(|s| w.ends_with(s)) {
                        &w[..w.len() - 1]
                    } else {
                        w
                    }
                })
                .collect::<Vec<_>>()
                .join(" ")
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Loose key and slots for a line or trade text (`count` replaces "an" in "an additional").
fn loose_template(text: &str, count: &str) -> (String, Vec<Option<f64>>) {
    let (key, slots) = template(&number_articles(text, count));
    (depluralize(&key), slots)
}

// ---------------------------------------------------------------------------------------
// Stat index
// ---------------------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct Candidate {
    id: String,
    /// Per `#` in the key: None = placeholder, Some(v) = literal number in the trade text.
    literals: Vec<Option<f64>>,
    /// Trade text ended with " (Local)".
    local: bool,
    /// Registered under a key with a trailing "(...)" disambiguation removed.
    alias: bool,
}

/// Candidates sharing a loose key, with the exact keys they came from.
#[derive(Debug, Default)]
struct LooseEntry {
    /// Exact template keys folded into this loose key; more than one = ambiguous.
    keys: HashSet<String>,
    cands: Vec<Candidate>,
}

/// Trade `data/stats` table indexed for mod matching.
pub struct StatIndex {
    /// group id ("explicit", "implicit", ...) → template key → candidates in data order.
    groups: HashMap<String, HashMap<String, Vec<Candidate>>>,
    /// group id → loose (singular, numbered-article) key → candidates.
    loose: HashMap<String, HashMap<String, LooseEntry>>,
    /// stat id → trade text (first occurrence).
    texts: HashMap<String, String>,
    /// Longest trade text in lines.
    max_lines: usize,
}

/// A successful lookup.
#[derive(Debug, Clone, PartialEq)]
struct StatMatch {
    id: String,
    value: Option<f64>,
}

/// What the matcher needs to know about the item.
struct ItemCtx<'a> {
    item_class: &'a str,
    base_type: &'a str,
    name: Option<&'a str>,
    weapon: bool,
    armour: bool,
}

impl<'a> ItemCtx<'a> {
    fn new(item: &'a Item) -> Self {
        Self {
            item_class: &item.item_class,
            base_type: &item.base_type,
            name: item.name.as_deref(),
            weapon: is_weapon_class(&item.item_class),
            armour: is_armour_class(&item.item_class),
        }
    }
}

/// Item classes counted as weapons for local stats (EE2 `WEAPON`).
pub fn is_weapon_class(item_class: &str) -> bool {
    matches!(
        item_class,
        "Claws"
            | "Daggers"
            | "Wands"
            | "One Hand Swords"
            | "One Hand Axes"
            | "One Hand Maces"
            | "Sceptres"
            | "Spears"
            | "Flails"
            | "Traps"
            | "Bows"
            | "Staves"
            | "Two Hand Swords"
            | "Two Hand Axes"
            | "Two Hand Maces"
            | "Quarterstaves"
            | "Crossbows"
            | "Talismans"
            | "Fishing Rods"
    )
}

/// Item classes counted as armour for local stats (EE2 `ARMOUR`).
pub fn is_armour_class(item_class: &str) -> bool {
    matches!(item_class, "Body Armours" | "Helmets" | "Gloves" | "Boots" | "Shields" | "Foci" | "Bucklers")
}

/// Trade stat group for a mod source.
pub fn trade_group(source: ModSource) -> &'static str {
    match source {
        ModSource::Explicit => "explicit",
        ModSource::Implicit => "implicit",
        ModSource::Enchant => "enchant",
        ModSource::Rune => "rune",
        ModSource::Fractured => "fractured",
        ModSource::Desecrated => "desecrated",
        ModSource::Crafted => "crafted",
        ModSource::Skill => "skill",
    }
}

/// Split a stat id that selects an option ("explicit.stat_2954116742|56776") into the
/// trade filter id and the option value. Plain ids return `(id, None)`.
pub fn split_option(stat_id: &str) -> (&str, Option<&str>) {
    match stat_id.split_once('|') {
        Some((id, opt)) => (id, Some(opt)),
        None => (stat_id, None),
    }
}

/// Number after the group prefix: "explicit.stat_123" → "stat_123".
fn id_suffix(id: &str) -> &str {
    id.split_once('.').map_or(id, |(_, s)| s)
}

impl StatIndex {
    /// Build from the raw JSON of `/api/trade2/data/stats`.
    pub fn from_trade_json(stats_json: &str) -> anyhow::Result<Self> {
        let resp: StatsResponse = serde_json::from_str(stats_json)?;
        let mut groups: HashMap<String, HashMap<String, Vec<Candidate>>> = HashMap::new();
        let mut loose: HashMap<String, HashMap<String, LooseEntry>> = HashMap::new();
        let mut texts: HashMap<String, String> = HashMap::new();
        let mut max_lines = 1;

        for group in resp.result {
            for entry in group.entries {
                // Expand option stats into one (id|option, text) pair per option.
                let mut expanded: Vec<(String, String)> = Vec::new();
                match &entry.option {
                    Some(opts) if !opts.options.is_empty() => {
                        for o in &opts.options {
                            let oid = match &o.id {
                                serde_json::Value::String(s) => s.clone(),
                                v => v.to_string(),
                            };
                            let text = if entry.text.contains('#') {
                                entry.text.replacen('#', &o.text, 1)
                            } else {
                                o.text.clone()
                            };
                            expanded.push((format!("{}|{}", entry.id, oid), text));
                        }
                    }
                    _ => expanded.push((entry.id.clone(), entry.text.clone())),
                }

                for (id, text) in expanded {
                    texts.entry(id.clone()).or_insert_with(|| text.clone());
                    if group.id == "pseudo" {
                        continue;
                    }
                    max_lines = max_lines.max(text.lines().count());
                    let by_key = groups.entry(group.id.clone()).or_default();

                    let (body, local) = match text.strip_suffix(" (Local)") {
                        Some(b) => (b.to_string(), true),
                        None => (text.clone(), false),
                    };
                    let (key, literals) = template(&body);
                    let (lkey, lliterals) = loose_template(&body, "#");
                    let entry = loose.entry(group.id.clone()).or_default().entry(lkey).or_default();
                    entry.keys.insert(key.clone());
                    entry.cands.push(Candidate { id: id.clone(), literals: lliterals, local, alias: false });
                    by_key.entry(key).or_default().push(Candidate {
                        id: id.clone(),
                        literals,
                        local,
                        alias: false,
                    });

                    // " (Gold Piles)"-style disambiguation suffix: also register without it.
                    if let Some(stripped) = strip_paren_suffix(&body) {
                        let (key, literals) = template(stripped);
                        by_key.entry(key).or_default().push(Candidate { id, literals, local, alias: true });
                    }
                }
            }
        }
        Ok(Self { groups, loose, texts, max_lines })
    }

    /// Fill `stat_id` and `stat_value` for each mod in `item`.
    pub fn match_item(&self, item: &mut Item) {
        let mut results: Vec<Option<StatMatch>> = vec![None; item.mods.len()];
        {
            let ctx = ItemCtx::new(item);
            let mods = &item.mods;
            let n = mods.len();
            let mut i = 0;
            while i < n {
                let mut advanced = 1;
                let max_len = self.max_lines.min(n - i);
                let mut found = false;
                for len in (2..=max_len).rev() {
                    let span = &mods[i..i + len];
                    if !same_modifier(span) {
                        continue;
                    }
                    let text = span.iter().map(|m| m.text.as_str()).collect::<Vec<_>>().join("\n");
                    if let Some(m) = self.lookup(&text, span[0].source, &ctx) {
                        for r in &mut results[i..i + len] {
                            *r = Some(m.clone());
                        }
                        advanced = len;
                        found = true;
                        break;
                    }
                }
                if !found {
                    results[i] = self.lookup(&mods[i].text, mods[i].source, &ctx);
                }
                i += advanced;
            }
        }
        for (m, r) in item.mods.iter_mut().zip(results) {
            match r {
                Some(r) => {
                    m.stat_id = Some(r.id);
                    m.stat_value = r.value;
                }
                None => {
                    m.stat_id = None;
                    m.stat_value = None;
                }
            }
        }
    }

    /// Human text of a stat id ("# to maximum Life"), for labels.
    pub fn text_of(&self, stat_id: &str) -> Option<&str> {
        self.texts.get(stat_id).map(String::as_str)
    }

    /// Match one (possibly multi-line, `\n`-joined) mod text: first as written, then in the
    /// trade wordings of `alternative_texts`.
    fn lookup(&self, text: &str, source: ModSource, ctx: &ItemCtx) -> Option<StatMatch> {
        self.lookup_text(text, source, ctx)
            .or_else(|| alternative_texts(text).iter().find_map(|alt| self.lookup_text(alt, source, ctx)))
    }

    /// Match one text as written. Tries the source's group, then `explicit`.
    fn lookup_text(&self, text: &str, source: ModSource, ctx: &ItemCtx) -> Option<StatMatch> {
        let own = trade_group(source);
        let mut groups = vec![own];
        if own != "explicit" {
            groups.push("explicit");
        }
        let (key, slots) = template(text);
        for g in groups {
            let Some(by_key) = self.groups.get(g) else {
                continue;
            };
            if let Some(m) = self.lookup_article_rule(g, text, source, ctx) {
                return Some(m);
            }
            if let Some(m) = lookup_key(by_key, &key, &slots, source, ctx, false) {
                return Some(m);
            }
            if let Some(swapped) = swap_polarity(&key)
                && let Some(m) = lookup_key(by_key, &swapped, &slots, source, ctx, true)
            {
                return Some(m);
            }
            // "Grants Skill: Raise Shield" (no level shown) → "Grants Skill: Level # Raise Shield".
            if let Some(rest) = key.strip_prefix("Grants Skill: ")
                && !rest.starts_with("Level #")
            {
                let with_level = format!("Grants Skill: Level # {rest}");
                let mut level_slots = vec![None];
                level_slots.extend(slots.iter().copied());
                if let Some(c) = by_key
                    .get(&with_level)
                    .and_then(|cands| choose(cands, &with_level, &level_slots, source, ctx))
                {
                    return Some(StatMatch { id: c.id.clone(), value: None });
                }
            }
            if let Some(m) = self.lookup_loose(g, text, source, ctx) {
                return Some(m);
            }
        }
        None
    }

    /// "Map contains an additional Strongbox" and "Map contains # additional Strongboxes" can
    /// be different stats that share a loose key; an item-class rule picks between them.
    fn lookup_article_rule(
        &self,
        group: &str,
        text: &str,
        source: ModSource,
        ctx: &ItemCtx,
    ) -> Option<StatMatch> {
        if !text.contains(" additional ") {
            return None;
        }
        let (lkey, slots) = loose_template(text, "1");
        let entry = self.loose.get(group)?.get(&lkey)?;
        if entry.keys.len() < 2 {
            return None;
        }
        let c = by_rule(&literal_matches(&entry.cands, &slots), source, ctx)?;
        let value = stat_value(&lkey, &c.literals, &slots);
        Some(StatMatch { id: c.id.clone(), value })
    }

    /// Singular/plural-insensitive lookup; only accepted when unambiguous.
    fn lookup_loose(&self, group: &str, text: &str, source: ModSource, ctx: &ItemCtx) -> Option<StatMatch> {
        let (lkey, slots) = loose_template(text, "1");
        let entry = self.loose.get(group)?.get(&lkey)?;
        if entry.keys.len() != 1 {
            return None;
        }
        let c = choose(&entry.cands, &lkey, &slots, source, ctx)?;
        let value = stat_value(&lkey, &c.literals, &slots);
        Some(StatMatch { id: c.id.clone(), value })
    }
}

/// Lines belong to the same modifier: same source and the same advanced-copy header.
fn same_modifier(span: &[ItemMod]) -> bool {
    let first = &span[0];
    span.iter().all(|m| {
        m.source == first.source && m.affix == first.affix && m.name == first.name && m.tier == first.tier
    })
}

fn lookup_key(
    by_key: &HashMap<String, Vec<Candidate>>,
    key: &str,
    slots: &[Option<f64>],
    source: ModSource,
    ctx: &ItemCtx,
    negate: bool,
) -> Option<StatMatch> {
    let cands = by_key.get(key)?;
    let c = choose(cands, key, slots, source, ctx)?;
    let value = stat_value(key, &c.literals, slots).map(|v| if negate { -v } else { v });
    Some(StatMatch { id: c.id.clone(), value })
}

/// Value to compare on trade: the placeholder values of the mod; average for "# to #".
fn stat_value(key: &str, literals: &[Option<f64>], slots: &[Option<f64>]) -> Option<f64> {
    let placeholders: Vec<f64> =
        literals.iter().zip(slots).filter(|(lit, _)| lit.is_none()).filter_map(|(_, v)| *v).collect();
    match placeholders.as_slice() {
        [] => None,
        [a, b, ..] if key.contains("# to #") => Some(round2((a + b) / 2.0)),
        [a, ..] => Some(*a),
    }
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

/// Trailing " (Something)" on the last line of a trade text, without numbers or `#`.
fn strip_paren_suffix(text: &str) -> Option<&str> {
    let body = text.strip_suffix(')')?;
    let open = body.rfind(" (")?;
    let inner = &body[open + 2..];
    if inner.is_empty() || inner.contains(['#', '(', ')', '\n']) || inner.chars().any(|c| c.is_ascii_digit())
    {
        return None;
    }
    Some(&text[..open])
}

/// Pick the right candidate among those sharing a key.
fn choose<'c>(
    cands: &'c [Candidate],
    key: &str,
    slots: &[Option<f64>],
    source: ModSource,
    ctx: &ItemCtx,
) -> Option<&'c Candidate> {
    let mut list = literal_matches(cands, slots);
    if list.len() <= 1 {
        return list.first().copied();
    }

    // An item-class rule may pick a "(Jewel)"-style alias over the exact text, which the
    // alias pruning below would otherwise remove.
    if let Some(c) = by_rule(&list, source, ctx)
        && c.alias
    {
        return Some(c);
    }

    // Exact text beats "(...)"-stripped aliases.
    if list.iter().any(|c| !c.alias) {
        list.retain(|c| !c.alias);
    }

    // Local vs global variants.
    if list.iter().any(|c| c.local) && list.iter().any(|c| !c.local) {
        let want_local = local_applies(key, ctx);
        list.retain(|c| c.local == want_local);
    }

    // Option stats (e.g. Time-Lost/vivisection jewel keystones) vs plain stats.
    if list.iter().any(|c| c.id.contains('|')) && list.iter().any(|c| !c.id.contains('|')) {
        let want_option = ctx.item_class == "Jewels";
        list.retain(|c| c.id.contains('|') == want_option);
    }

    if list.len() > 1
        && let Some(c) = by_rule(&list, source, ctx)
    {
        return Some(c);
    }
    list.first().copied()
}

/// Candidates whose literal numbers equal the numbers on the line.
fn literal_matches<'c>(cands: &'c [Candidate], slots: &[Option<f64>]) -> Vec<&'c Candidate> {
    cands
        .iter()
        .filter(|c| {
            c.literals.len() == slots.len()
                && c.literals.iter().zip(slots).all(|(lit, v)| match (lit, v) {
                    (Some(l), Some(v)) => (v.abs() - l.abs()).abs() < 1e-9,
                    (Some(_), None) => false,
                    (None, _) => true,
                })
        })
        .collect()
}

/// The candidate an item-class rule (`preferred_suffix`) selects, if any.
fn by_rule<'c>(list: &[&'c Candidate], source: ModSource, ctx: &ItemCtx) -> Option<&'c Candidate> {
    let pref = preferred_suffix(list, source, ctx)?;
    list.iter().find(|c| id_suffix(&c.id) == pref).copied()
}

/// Whether the "(Local)" variant of a stat applies to this item.
fn local_applies(key: &str, ctx: &ItemCtx) -> bool {
    match key {
        "# to Accuracy Rating"
        | "#% increased Attack Speed"
        | "#% reduced Attack Speed"
        | "Culling Strike" => ctx.weapon,
        "# to Armour"
        | "# to Evasion Rating"
        | "# to maximum Energy Shield"
        | "#% increased Armour"
        | "#% reduced Armour"
        | "#% increased Evasion Rating"
        | "#% reduced Evasion Rating"
        | "#% increased Block chance"
        | "#% reduced Block chance" => ctx.armour,
        _ => ctx.weapon || ctx.armour,
    }
}

/// Same trade text, different ids: which one applies to this item. Mirrors the "resolve"
/// rules in Exiled Exchange 2's stat table (`select`, `only-type`, `with-ref`).
fn preferred_suffix(list: &[&Candidate], source: ModSource, ctx: &ItemCtx) -> Option<&'static str> {
    let has = |s: &str| list.iter().any(|c| id_suffix(&c.id) == s);
    let class = ctx.item_class;
    let pick = |cond: bool, yes: &'static str, no: &'static str| if cond { yes } else { no };

    if has("stat_587431675") && has("stat_2375316951") {
        // #% increased Critical Hit Chance: local on weapons.
        return Some(pick(ctx.weapon, "stat_2375316951", "stat_587431675"));
    }
    if has("stat_2897413282") && has("stat_1379411836") {
        // # to all Attributes
        return Some(pick(ctx.weapon, "stat_2897413282", "stat_1379411836"));
    }
    if has("stat_3984865854") && has("stat_1416406066") {
        // #% increased Spirit: local on sceptres.
        return Some(pick(class == "Sceptres", "stat_3984865854", "stat_1416406066"));
    }
    if has("stat_2704225257") && has("stat_3981240776") {
        // # to Spirit: rune on body armour is base spirit.
        let rune_body = source == ModSource::Rune && class == "Body Armours";
        return Some(pick(rune_body, "stat_2704225257", "stat_3981240776"));
    }
    if has("stat_2582079000") && has("stat_1416292992") {
        // Has # Charm Slot
        return Some(pick(class == "Belts", "stat_2582079000", "stat_1416292992"));
    }
    if has("stat_2933846633") && has("stat_3146310524") {
        // Dazes on Hit
        return Some(pick(ctx.weapon, "stat_2933846633", "stat_3146310524"));
    }
    if has("stat_3217704906") || has("stat_2886964002") || has("stat_586295982") {
        // #% more Spell Damage: foci / staves / wands.
        return match class {
            "Foci" => Some("stat_3217704906"),
            "Staves" => Some("stat_2886964002"),
            "Wands" => Some("stat_586295982"),
            _ => None,
        };
    }
    if has("stat_2819922232") || has("stat_1727490735") {
        // #% more Spell Fire Damage: staves / wands.
        return match class {
            "Staves" => Some("stat_2819922232"),
            "Wands" => Some("stat_1727490735"),
            _ => None,
        };
    }
    if has("stat_1256719186") && has("stat_2541588185") {
        // #% increased Duration: flask or charm.
        if class.ends_with("Flasks") {
            return Some("stat_1256719186");
        }
        if class == "Charms" {
            return Some("stat_2541588185");
        }
        return None;
    }
    if has("stat_1030153674") && has("stat_1604736568") {
        // Recover #% of maximum Mana on Kill: the plain stat only on shields, else "(Jewel)".
        return Some(pick(class == "Shields", "stat_1030153674", "stat_1604736568"));
    }
    let overseer = ctx.base_type.contains("Overseer");
    if has("stat_3040603554") && has("stat_3240183538") {
        // Map contains an additional Strongbox
        return Some(pick(overseer, "stat_3040603554", "stat_3240183538"));
    }
    if has("stat_3042527515") && has("stat_1468737867") {
        // Map contains an additional Shrine
        return Some(pick(overseer, "stat_3042527515", "stat_1468737867"));
    }
    if has("stat_2162684861") && has("stat_395808938") {
        // Map contains an additional Essence
        return Some(pick(overseer, "stat_2162684861", "stat_395808938"));
    }
    if has("stat_1464727508") && has("stat_2080373320") {
        // Enemies in your Presence are Blinded
        let vestige = ctx.name == Some("Vestige of Darkness");
        return Some(pick(vestige, "stat_2080373320", "stat_1464727508"));
    }
    if has("stat_2879778895") && has("stat_2625554454") {
        // Every 10 seconds, gain a random non-damaging Shrine buff for 20 seconds
        return Some(pick(class == "Two Hand Maces", "stat_2879778895", "stat_2625554454"));
    }
    if has("stat_774059442") && has("stat_3336230913") {
        // # to maximum Runic Ward: local on armour.
        return Some(pick(ctx.armour, "stat_774059442", "stat_3336230913"));
    }
    if has("stat_2261942307") && has("stat_1602191394") {
        // #% increased Rarity of Items found / Your other Modifiers ... do not apply
        return Some(pick(class == "Gloves", "stat_1602191394", "stat_2261942307"));
    }
    if has("unique_breach_lightning_bolt") && has("lightning_bolt") {
        return Some(pick(class == "Amulets", "unique_breach_lightning_bolt", "lightning_bolt"));
    }
    if has("blink") && has("blink_reservation") {
        return Some(pick(class == "Body Armours", "blink", "blink_reservation"));
    }
    if has("corpse_cloud_triggered") && has("corpse_cloud") {
        return Some(pick(class == "Boots", "corpse_cloud_triggered", "corpse_cloud"));
    }
    None
}

// ---------------------------------------------------------------------------------------
// Base types and categories
// ---------------------------------------------------------------------------------------

pub(crate) struct BaseIndexInner {
    bases: HashSet<String>,
    /// Base type → names of the uniques that use it (legacy uniques left out).
    uniques: HashMap<String, Vec<String>>,
}

impl BaseIndexInner {
    pub(crate) fn from_trade_json(items_json: &str) -> anyhow::Result<Self> {
        let resp: ItemsResponse = serde_json::from_str(items_json)?;
        let mut bases = HashSet::new();
        let mut uniques: HashMap<String, Vec<String>> = HashMap::new();
        for e in resp.result.into_iter().flat_map(|g| g.entries) {
            if e.kind.is_empty() || e.kind.starts_with("[DNT]") {
                continue;
            }
            if e.flags.unique
                && e.disc.is_none()
                && let Some(name) = e.name
            {
                let names = uniques.entry(e.kind.clone()).or_default();
                if !names.contains(&name) {
                    names.push(name);
                }
            }
            bases.insert(e.kind);
        }
        Ok(Self { bases, uniques })
    }

    pub(crate) fn uniques_for(&self, base: &str) -> &[String] {
        self.uniques.get(base).map_or(&[], Vec::as_slice)
    }

    pub(crate) fn resolve_base(&self, item: &mut Item) {
        if item.rarity != Rarity::Magic {
            return;
        }
        if let Some(base) = self.longest_base_in(&item.base_type) {
            item.base_type = base;
        }
    }

    /// Longest run of whole words in `name` that is a known base type.
    fn longest_base_in(&self, name: &str) -> Option<String> {
        let words: Vec<&str> = name.split_whitespace().collect();
        let mut best: Option<String> = None;
        for start in 0..words.len() {
            for end in (start + 1..=words.len()).rev() {
                let cand = words[start..end].join(" ");
                if best.as_ref().is_some_and(|b| b.len() >= cand.len()) {
                    // Shorter spans from this start cannot win.
                    break;
                }
                if self.bases.contains(&cand) {
                    best = Some(cand);
                    break;
                }
            }
        }
        best
    }

    pub(crate) fn is_base(&self, name: &str) -> bool {
        self.bases.contains(name)
    }

    pub(crate) fn category_for(&self, item: &Item) -> Option<String> {
        category_for_item(item).map(str::to_string)
    }
}

/// Trade category id from the item class (plus base type for currency-like classes).
pub fn category_for_item(item: &Item) -> Option<&'static str> {
    let base = item.base_type.as_str();
    let cat = match item.item_class.as_str() {
        "Claws" => "weapon.claw",
        "Daggers" => "weapon.dagger",
        "One Hand Swords" => "weapon.onesword",
        "One Hand Axes" => "weapon.oneaxe",
        "One Hand Maces" => "weapon.onemace",
        "Spears" => "weapon.spear",
        "Flails" => "weapon.flail",
        "Two Hand Swords" => "weapon.twosword",
        "Two Hand Axes" => "weapon.twoaxe",
        "Two Hand Maces" => "weapon.twomace",
        "Quarterstaves" => "weapon.warstaff",
        "Talismans" => "weapon.talisman",
        "Bows" => "weapon.bow",
        "Crossbows" => "weapon.crossbow",
        "Wands" => "weapon.wand",
        "Sceptres" => "weapon.sceptre",
        "Staves" => "weapon.staff",
        "Fishing Rods" => "weapon.rod",
        "Traps" => "weapon.trap",
        "Helmets" => "armour.helmet",
        "Body Armours" => "armour.chest",
        "Gloves" => "armour.gloves",
        "Boots" => "armour.boots",
        "Quivers" => "armour.quiver",
        "Shields" => "armour.shield",
        "Foci" => "armour.focus",
        "Bucklers" => "armour.buckler",
        "Amulets" => "accessory.amulet",
        "Belts" => "accessory.belt",
        "Rings" => "accessory.ring",
        "Skill Gems" => {
            if is_meta_gem(item) {
                "gem.metagem"
            } else {
                "gem.activegem"
            }
        }
        "Support Gems" => "gem.supportgem",
        "Meta Gems" => "gem.metagem",
        "Uncut Skill Gems" | "Uncut Spirit Gems" | "Uncut Support Gems" => "gem",
        "Jewels" => "jewel",
        "Life Flasks" => "flask.life",
        "Mana Flasks" => "flask.mana",
        "Charms" => "flask.charm",
        "Waystones" => "map.waystone",
        "Map Fragments" | "Misc Map Items" => map_category_from_base(base).unwrap_or("map.fragment"),
        "Expedition Logbooks" | "Logbooks" => "map.logbook",
        "Breachstones" => "map.breachstone",
        "Pinnacle Keys" => "map.bosskey",
        "Tablet" | "Tablets" | "Precursor Tablets" => "map.tablet",
        "Relics" => "sanctum.relic",
        "Divination Cards" => "card",
        "Omen" | "Omens" => "currency.omen",
        "Socketable" | "Socketables" | "Augment" | "Augments" => {
            currency_category_from_base(base).unwrap_or("currency.socketable")
        }
        "Runes" => "currency.rune",
        "Soul Cores" => "currency.soulcore",
        "Idols" => "currency.idol",
        "Stackable Currency" => currency_category_from_base(base).unwrap_or("currency"),
        _ => return map_category_from_base(base),
    };
    Some(cat)
}

fn currency_category_from_base(base: &str) -> Option<&'static str> {
    if base.starts_with("Omen of") {
        Some("currency.omen")
    } else if base.contains("Soul Core") {
        Some("currency.soulcore")
    } else if base.ends_with(" Rune") || base.contains(" Rune of ") || base.contains("'s Rune") {
        Some("currency.rune")
    } else if base.ends_with(" Idol") || base.starts_with("Idol of") {
        Some("currency.idol")
    } else {
        None
    }
}

fn map_category_from_base(base: &str) -> Option<&'static str> {
    if base.starts_with("Waystone") {
        Some("map.waystone")
    } else if base.contains("Breachstone") {
        Some("map.breachstone")
    } else if base.ends_with("Barya") {
        Some("map.barya")
    } else if base.contains("Logbook") {
        Some("map.logbook")
    } else if base.ends_with(" Tablet") {
        Some("map.tablet")
    } else if base == "Inscribed Ultimatum" || base.ends_with(" Fate") {
        Some("map.ultimatum")
    } else {
        None
    }
}

/// Meta gems carry the "Meta" tag on the tag line of their first property section.
fn is_meta_gem(item: &Item) -> bool {
    item.raw
        .lines()
        .any(|l| !l.contains(':') && l.contains(", ") && l.split(", ").any(|t| t.trim() == "Meta"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn template_basics() {
        let (k, s) = template("+75 to maximum Life");
        assert_eq!(k, "# to maximum Life");
        assert_eq!(s, vec![Some(75.0)]);

        let (k, s) = template("# to maximum Life");
        assert_eq!(k, "# to maximum Life");
        assert_eq!(s, vec![None]);

        let (k, s) = template("+# to Level of all Spell Skills");
        assert_eq!(k, "# to Level of all Spell Skills");
        assert_eq!(s, vec![None]);

        let (k, s) = template("Every 10 seconds, gain a random non-damaging Shrine buff for 20 seconds");
        assert_eq!(k, "Every # seconds, gain a random non-damaging Shrine buff for # seconds");
        assert_eq!(s, vec![Some(10.0), Some(20.0)]);

        let (k, s) = template("-10% to Fire Resistance");
        assert_eq!(k, "#% to Fire Resistance");
        assert_eq!(s, vec![Some(-10.0)]);

        let (k, _) = template("Spells you cast remove #% of your maximum Life from a nearby \nMinion");
        assert_eq!(k, "Spells you cast remove #% of your maximum Life from a nearby\nMinion");
    }

    #[test]
    fn polarity_swap() {
        assert_eq!(swap_polarity("#% reduced Duration").as_deref(), Some("#% increased Duration"));
        assert_eq!(swap_polarity("#% more Damage").as_deref(), Some("#% less Damage"));
        assert_eq!(swap_polarity("# to maximum Life"), None);
    }

    #[test]
    fn loose_keys() {
        assert_eq!(loose_template("Has 2 Charm Slots", "1").0, loose_template("Has # Charm Slot", "#").0);
        let (key, slots) = loose_template("Bow Attacks fire an additional Arrow", "1");
        assert_eq!(key, loose_template("Bow Attacks fire # additional Arrows", "#").0);
        assert_eq!(slots, vec![Some(1.0)]);
        assert_eq!(number_articles("Loads an additional bolt", "#"), "Loads # additional bolt");
        assert_eq!(number_articles("Adds a Mirror of Delirium", "#"), "Adds a Mirror of Delirium");
        assert_eq!(depluralize("# uses remaining\nClass"), "# use remaining\nClass");
        assert_eq!(depluralize("# Strongboxes"), depluralize("# Strongbox"));
        assert_eq!(depluralize("# Abysses"), depluralize("# Abyss"));
        assert_eq!(depluralize("# Essences"), depluralize("# Essence"));
        assert_eq!(depluralize("with Axes"), depluralize("with Axe"));
    }

    #[test]
    fn alternative_wordings() {
        let alts = alternative_texts("Breaches in your Maps open and close 20% slower");
        assert!(alts.contains(&"Breaches in Map open and close -20% faster".to_string()), "{alts:?}");
        assert_eq!(
            alternative_texts("Lose 5 Mana when you Block").last().unwrap(),
            "-5 Mana gained when you Block"
        );
        assert_eq!(alternative_texts("No Physical Damage"), vec!["-100% increased Physical Damage"]);
        assert!(alternative_texts("+75 to maximum Life").is_empty());
        assert_eq!(negate_first_number("+5 to X").as_deref(), Some("-5 to X"));
        assert_eq!(negate_first_number("-5 to X").as_deref(), Some("5 to X"));
        assert_eq!(negate_first_number("no number"), None);
    }

    #[test]
    fn paren_suffix() {
        assert_eq!(
            strip_paren_suffix("#% increased Gold found in Map (Gold Piles)"),
            Some("#% increased Gold found in Map")
        );
        assert_eq!(strip_paren_suffix("Something (Level 2)"), None);
        assert_eq!(strip_paren_suffix("No parens"), None);
    }

    #[test]
    fn split_option_ids() {
        assert_eq!(
            split_option("explicit.stat_2954116742|56776"),
            ("explicit.stat_2954116742", Some("56776"))
        );
        assert_eq!(split_option("explicit.stat_1"), ("explicit.stat_1", None));
    }

    #[test]
    fn option_entries_are_expanded() {
        let json = r#"{"result":[{"id":"explicit","label":"Explicit","entries":[
            {"id":"explicit.stat_1","text":"Allocates #","type":"explicit",
             "option":{"options":[{"id":5,"text":"Blood Magic"},{"id":"7","text":"Iron Reflexes"}]}}
        ]}]}"#;
        let idx = StatIndex::from_trade_json(json).unwrap();
        assert_eq!(idx.text_of("explicit.stat_1|5"), Some("Allocates Blood Magic"));
        assert_eq!(idx.text_of("explicit.stat_1|7"), Some("Allocates Iron Reflexes"));
    }
}
