//! Section-based parser for copied item text.
//!
//! Input is the text POE2 puts on the clipboard for Ctrl+C ("plain") or Ctrl+Alt+C
//! ("advanced") copies. The text is a list of sections separated by `--------` lines:
//!
//! ```text
//! Item Class: Body Armours        <- header section
//! Rarity: Rare
//! Hate Pelt
//! Soldier Cuirass
//! --------
//! Quality: +20% (augmented)       <- properties
//! Armour: 3075 (augmented)
//! --------
//! Requires: Level 65, 121 Str     <- requirements
//! --------
//! Sockets: S S S
//! --------
//! Item Level: 80
//! --------
//! 54% increased Armour, Evasion and Energy Shield (rune)
//! --------
//! { Prefix Modifier "Impenetrable" (Tier: 1) — Defences }   <- advanced copy only
//! 103(101-110)% increased Armour
//! --------
//! Note: ~b/o 10 divine
//! ```
//!
//! Everything here works on text alone; trade data is only needed by `ParseContext::enrich`.

use super::ParseError;
use crate::model::{AffixKind, Item, ItemMod, ModSource, Property, Rarity};

const SECTION_SEPARATOR: &str = "--------";
const ITEM_CLASS: &str = "Item Class:";
const RARITY: &str = "Rarity:";
const CANNOT_USE_ITEM: &str = "You cannot use this item. Its stats will be ignored";
const UNSCALABLE_VALUE: &str = " — Unscalable Value";
const GRANTS_SKILL: &str = "Grants Skill: ";

/// Line suffixes that tag the source of a modifier line, in the order they are stripped.
const SOURCE_SUFFIXES: &[(&str, ModSource)] = &[
    (" (implicit)", ModSource::Implicit),
    (" (enchant)", ModSource::Enchant),
    (" (added rune)", ModSource::Rune),
    (" (rune)", ModSource::Rune),
    (" (fractured)", ModSource::Fractured),
    (" (desecrated)", ModSource::Desecrated),
    (" (crafted)", ModSource::Crafted),
];

/// Usage/help text sections that never contain modifiers (plain copy has no `{ }` headers,
/// so these must be recognised by their wording).
const HELP_TEXT_PREFIXES: &[&str] = &[
    "Can be used in",
    "Used automatically",
    "Right click",
    "Right Click",
    "Place into",
    "Place one or more",
    "Place in",
    "Place this",
    "Travel to",
    "Socket into",
    "Socket this",
    "Combine",
    "Can only be",
    "Use this",
    "Take this",
    "Click to",
    "Shift click",
    "Shift Click",
    "Creates a",
    "Kill enemies",
];

/// Parse copied item text into an `Item`. See the module docs for the format.
pub fn parse(text: &str) -> Result<Item, ParseError> {
    let raw = normalize(text);
    if !raw.starts_with(ITEM_CLASS) {
        // Some gem copies (meta gems) lack the "Item Class:" line: infer it.
        let class = missing_gem_class(&raw).ok_or(ParseError::NotAnItem)?;
        let mut item = parse(&format!("{ITEM_CLASS} {class}\n{raw}"))?;
        item.raw = raw;
        return Ok(item);
    }

    let mut sections = split_sections(&raw);
    if sections.is_empty() {
        return Err(ParseError::NotAnItem);
    }

    // "You cannot use this item" splits the name plate in two: merge it back.
    if sections[0].contains(&CANNOT_USE_ITEM) {
        let mut head: Vec<&str> = sections[0].iter().copied().filter(|l| *l != CANNOT_USE_ITEM).collect();
        if sections.len() > 1 {
            head.extend(sections.remove(1));
        }
        sections[0] = head;
    }

    let header = sections.remove(0);
    let mut item = parse_header(&header, &raw)?;

    let body = classify_sections(&sections, &item);
    apply_sections(&mut item, &sections, &body);
    Ok(item)
}

/// Item class for a gem copy that starts with "Rarity: Gem" instead of "Item Class:"
/// (Exiled Exchange 2's `isItemMissingItemClass`: a name plate of 2-3 lines). "Support Gems"
/// when the tag line names the Support tag, else "Skill Gems". None for any other text.
fn missing_gem_class(raw: &str) -> Option<&'static str> {
    let sections = split_sections(raw);
    let plate = sections.first()?;
    if !(2..=3).contains(&plate.len()) || plate[0].trim() != "Rarity: Gem" {
        return None;
    }
    let support = sections
        .get(1)
        .and_then(|s| s.first())
        .is_some_and(|tags| !tags.contains(':') && tags.split(',').any(|t| t.trim() == "Support"));
    Some(if support { "Support Gems" } else { "Skill Gems" })
}

/// CRLF → LF, stray CR removed, zero-width spaces removed (gem icon markers), trimmed.
fn normalize(text: &str) -> String {
    text.replace("\r\n", "\n").replace(['\r', '\u{200b}'], "").trim().to_string()
}

/// Split into sections on `--------` lines. Blank lines are dropped, empty sections removed,
/// trailing whitespace trimmed from every line.
fn split_sections(raw: &str) -> Vec<Vec<&str>> {
    let mut sections: Vec<Vec<&str>> = vec![Vec::new()];
    for line in raw.lines() {
        let line = line.trim_end();
        if line.trim() == SECTION_SEPARATOR {
            sections.push(Vec::new());
        } else if !line.trim().is_empty()
            && let Some(cur) = sections.last_mut()
        {
            cur.push(line);
        }
    }
    sections.retain(|s| !s.is_empty());
    sections
}

fn parse_header(header: &[&str], raw: &str) -> Result<Item, ParseError> {
    let mut lines = header.iter();
    let class_line = lines.next().ok_or(ParseError::NotAnItem)?;
    let item_class = class_line.strip_prefix(ITEM_CLASS).ok_or(ParseError::NotAnItem)?.trim().to_string();

    let rarity_line = lines.next().ok_or_else(|| ParseError::Unsupported("missing Rarity line".into()))?;
    let rarity_text = rarity_line
        .strip_prefix(RARITY)
        .ok_or_else(|| ParseError::Unsupported(format!("expected Rarity line, got {rarity_line:?}")))?
        .trim();
    let rarity = match rarity_text {
        "Normal" | "Quest" => Rarity::Normal,
        "Magic" => Rarity::Magic,
        "Rare" => Rarity::Rare,
        "Unique" => Rarity::Unique,
        "Currency" => Rarity::Currency,
        "Gem" => Rarity::Gem,
        _ => Rarity::Other,
    };

    let names: Vec<String> = lines.map(|l| l.trim().to_string()).collect();
    let (name, mut base_type) = match names.as_slice() {
        [] => return Err(ParseError::Unsupported("item has no name".into())),
        // Unidentified rares/uniques and all normal/magic/currency/gem items: one line.
        [base] => (None, base.clone()),
        [name, base, ..] => (Some(name.clone()), base.clone()),
    };

    if rarity == Rarity::Normal {
        // Quality used to be shown as a "Superior " prefix on normal items.
        if let Some(rest) = base_type.strip_prefix("Superior ") {
            base_type = rest.to_string();
        }
    }

    let map_tier = parse_paren_number(&base_type, "(Tier ");
    // Uncut gems carry their level only in the name: "Uncut Skill Gem (Level 19)".
    let gem_level =
        if item_class.starts_with("Uncut ") { parse_paren_number(&base_type, "(Level ") } else { None };

    Ok(Item {
        item_class,
        rarity,
        name,
        base_type,
        item_level: None,
        quality: None,
        stack_size: None,
        gem_level,
        sockets: 0,
        map_tier,
        properties: Vec::new(),
        mods: Vec::new(),
        corrupted: false,
        unidentified: false,
        mirrored: false,
        unmodifiable: false,
        sanctified: false,
        twice_corrupted: false,
        foil: false,
        fractured: false,
        cultivated: false,
        unidentified_tier: None,
        raw: raw.to_string(),
    })
}

/// "Waystone (Tier 14)" with marker "(Tier " → Some(14).
fn parse_paren_number(s: &str, marker: &str) -> Option<u32> {
    let start = s.find(marker)? + marker.len();
    let rest = &s[start..];
    let end = rest.find(')')?;
    rest[..end].trim().parse().ok()
}

/// What a body section (any section after the header) contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SectionKind {
    /// Corrupted / Mirrored / Unidentified / Fractured Item / ... lines only.
    Flags,
    Note,
    ItemLevel,
    Requirements,
    Sockets,
    /// Item properties (first untagged section before the item level).
    Properties,
    /// Advanced copy modifier section with `{ ... }` headers.
    AdvancedMods,
    /// Lines tagged "(implicit)", "(rune)", "(enchant)", ... or "Grants Skill:" lines.
    TaggedMods,
    /// Untagged lines treated as explicit modifiers (plain copy).
    PlainMods,
    /// Description, usage help, flavour text, or anything else without modifiers.
    Other,
}

fn is_mod_header(line: &str) -> bool {
    let t = line.trim();
    t.starts_with('{') && t.ends_with('}')
}

fn is_flag_line(line: &str) -> bool {
    let t = line.trim();
    matches!(
        t,
        "Corrupted"
            | "Twice Corrupted"
            | "Mirrored"
            | "Unmodifiable"
            | "Sanctified"
            | "Unidentified"
            | "Fractured Item"
            | "Synthesised Item"
            | "Foil Unique"
            | "Split"
    ) || is_unidentified_line(t)
}

fn is_unidentified_line(t: &str) -> bool {
    t == "Unidentified" || (t.starts_with("Unidentified (Tier") && t.ends_with(')'))
}

fn source_suffix(line: &str) -> Option<(ModSource, &'static str)> {
    let t = strip_unscalable(line.trim_end());
    SOURCE_SUFFIXES.iter().find(|(s, _)| t.ends_with(s)).map(|(s, src)| (*src, *s))
}

fn is_tagged_line(line: &str) -> bool {
    source_suffix(line).is_some() || line.trim_start().starts_with(GRANTS_SKILL)
}

fn is_help_text(section: &[&str]) -> bool {
    section.first().is_some_and(|l| HELP_TEXT_PREFIXES.iter().any(|p| l.trim_start().starts_with(p)))
}

fn mods_allowed(rarity: Rarity) -> bool {
    matches!(rarity, Rarity::Normal | Rarity::Magic | Rarity::Rare | Rarity::Unique)
}

fn classify_sections(sections: &[Vec<&str>], item: &Item) -> Vec<SectionKind> {
    let advanced = sections.iter().flatten().any(|l| is_mod_header(l));
    // Unidentified items show no explicit modifiers: untagged sections are descriptions.
    let unidentified = sections.iter().flatten().any(|l| is_unidentified_line(l.trim()));
    let item_level_idx = sections.iter().position(|s| s.iter().any(|l| l.starts_with("Item Level:")));

    let mut kinds = Vec::with_capacity(sections.len());
    let mut seen_properties = false;
    for (i, section) in sections.iter().enumerate() {
        let first = section.first().map(|l| l.trim()).unwrap_or_default();
        let after_ilvl = item_level_idx.is_some_and(|il| i > il);
        let kind = if section.iter().all(|l| is_flag_line(l)) {
            SectionKind::Flags
        } else if first.starts_with("Note:") {
            SectionKind::Note
        } else if Some(i) == item_level_idx {
            SectionKind::ItemLevel
        } else if first.starts_with("Requires") || first.starts_with("Requirements") {
            SectionKind::Requirements
        } else if first.starts_with("Sockets:") && section.len() == 1 {
            SectionKind::Sockets
        } else if !mods_allowed(item.rarity) {
            if !seen_properties {
                seen_properties = true;
                SectionKind::Properties
            } else {
                SectionKind::Other
            }
        } else if section.iter().any(|l| is_mod_header(l)) {
            SectionKind::AdvancedMods
        } else if section.iter().any(|l| is_tagged_line(l)) {
            SectionKind::TaggedMods
        } else if !after_ilvl && item_level_idx.is_some() {
            // Before the item level: properties (first one) or other info.
            if !seen_properties {
                seen_properties = true;
                SectionKind::Properties
            } else {
                SectionKind::Other
            }
        } else if item_level_idx.is_none() && !seen_properties && i == 0 {
            seen_properties = true;
            SectionKind::Properties
        } else if item_level_idx.is_none() {
            // Items with modifiers always copy an "Item Level:" line; without one, untagged
            // sections are descriptions (fragments, splinters, …), not modifiers.
            SectionKind::Other
        } else if advanced || unidentified || is_help_text(section) {
            SectionKind::Other
        } else {
            SectionKind::PlainMods
        };
        kinds.push(kind);
    }

    // Plain copy of a unique: the flavour text is the last untagged section after the
    // modifiers. Uniques always have explicit modifiers, so when an explicit modifier
    // section comes before the last untagged section, that last section is flavour text.
    if item.rarity == Rarity::Unique {
        let explicit_sections: Vec<usize> = kinds
            .iter()
            .enumerate()
            .filter(|(i, k)| match k {
                SectionKind::PlainMods => true,
                SectionKind::TaggedMods => has_explicit_lines(&sections[*i]),
                _ => false,
            })
            .map(|(i, _)| i)
            .collect();
        if let [.., _, last] = explicit_sections.as_slice()
            && kinds[*last] == SectionKind::PlainMods
        {
            kinds[*last] = SectionKind::Other;
        }
    }
    kinds
}

/// A tagged section that holds explicit-group modifiers (untagged, fractured, desecrated
/// or crafted lines) rather than an implicit/rune/enchant/skill section.
fn has_explicit_lines(section: &[&str]) -> bool {
    let section_tagged =
        section.iter().filter_map(|l| source_suffix(l).map(|(s, _)| s)).any(is_section_source);
    !section_tagged
        && section.iter().any(|l| {
            !l.trim_start().starts_with(GRANTS_SKILL)
                && source_suffix(l).is_none_or(|(s, _)| !is_section_source(s))
        })
}

fn apply_sections(item: &mut Item, sections: &[Vec<&str>], kinds: &[SectionKind]) {
    for (section, kind) in sections.iter().zip(kinds) {
        match kind {
            SectionKind::Flags => {
                for line in section {
                    apply_flag(item, line.trim());
                }
            }
            SectionKind::Note | SectionKind::Requirements | SectionKind::Other => {}
            SectionKind::ItemLevel => {
                for line in section {
                    if let Some(v) = line.strip_prefix("Item Level:") {
                        item.item_level = leading_u32(v);
                    }
                }
            }
            SectionKind::Sockets => {
                if let Some(v) = section.first().and_then(|l| l.strip_prefix("Sockets:")) {
                    item.sockets = count_sockets(v);
                }
            }
            SectionKind::Properties => parse_properties(item, section),
            SectionKind::AdvancedMods => parse_advanced_mods(item, section),
            SectionKind::TaggedMods => parse_tagged_mods(item, section),
            SectionKind::PlainMods => {
                for line in section {
                    push_mod(item, line, ModSource::Explicit, None);
                }
            }
        }
    }
}

fn apply_flag(item: &mut Item, line: &str) {
    match line {
        "Corrupted" => item.corrupted = true,
        "Twice Corrupted" => {
            item.corrupted = true;
            item.twice_corrupted = true;
        }
        "Mirrored" => item.mirrored = true,
        "Unmodifiable" => item.unmodifiable = true,
        "Sanctified" => item.sanctified = true,
        "Foil Unique" => item.foil = true,
        "Fractured Item" => item.fractured = true,
        l if is_unidentified_line(l) => {
            item.unidentified = true;
            item.unidentified_tier = parse_paren_number(l, "(Tier ");
        }
        _ => {}
    }
}

/// "S S S" → 3, "G G G G" → 4, "S-S" → 2.
fn count_sockets(v: &str) -> u32 {
    let n = v.split(|c: char| c.is_whitespace() || c == '-').filter(|t| !t.is_empty()).count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// First run of digits in `s` ("+20% (augmented)" → 20, " 80" → 80).
fn leading_u32(s: &str) -> Option<u32> {
    let digits: String =
        s.chars().skip_while(|c| !c.is_ascii_digit()).take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// "3/20" or "2,448/5,000" → (3, 20).
fn parse_stack_size(v: &str) -> Option<(u32, u32)> {
    let cleaned: String = v.chars().filter(|c| c.is_ascii_digit() || *c == '/').collect();
    let (cur, max) = cleaned.split_once('/')?;
    Some((cur.parse().ok()?, max.parse().ok()?))
}

fn parse_properties(item: &mut Item, section: &[&str]) {
    for line in section {
        let Some((name, value)) = line.split_once(": ") else {
            continue;
        };
        let name = name.trim();
        let mut value = value.trim().to_string();
        let augmented = value.contains("(augmented)");
        for ann in [" (augmented)", " (unmet)", "(augmented)", "(unmet)"] {
            value = value.replace(ann, "");
        }
        let value = value.trim().to_string();

        match name {
            // Catalyst quality copies as "Quality (Attack Modifiers): +20%".
            "Quality" => item.quality = leading_u32(&value),
            n if n.starts_with("Quality (") => item.quality = leading_u32(&value),
            "Stack Size" => item.stack_size = parse_stack_size(&value),
            "Level" if item.rarity == Rarity::Gem => item.gem_level = leading_u32(&value),
            "Waystone Tier" | "Map Tier" => item.map_tier = leading_u32(&value),
            _ => {}
        }
        item.properties.push(Property { name: name.to_string(), value, augmented });
    }
}

/// Parsed `{ ... }` modifier header.
#[derive(Debug, Clone, Default, PartialEq)]
struct ModHeader {
    source: Option<ModSource>,
    affix: Option<AffixKind>,
    name: Option<String>,
    tier: Option<u32>,
    /// "Vaal Unique Modifier": the mod of a cultivated Vaal unique.
    vaal: bool,
    /// Position among the item's headers (see `ItemMod::header`).
    index: u32,
}

/// `{ Fractured Suffix Modifier "of the Ice" (Tier: 2) — Elemental, Cold, Resistance }`
fn parse_mod_header(line: &str) -> ModHeader {
    let inner = line.trim().trim_start_matches('{').trim_end_matches('}').trim();
    let desc = inner.split('—').next().unwrap_or_default().trim();

    let mut h = ModHeader::default();

    // Name in quotes, tier in "(Tier: N)".
    let mut kind = desc;
    if let Some(q1) = desc.find('"') {
        kind = desc[..q1].trim();
        if let Some(q2) = desc[q1 + 1..].find('"') {
            h.name = Some(desc[q1 + 1..q1 + 1 + q2].to_string());
        }
    } else if let Some(p) = desc.find('(') {
        kind = desc[..p].trim();
    }
    h.tier = parse_paren_tier(desc);

    let mut kind = kind.to_string();
    for (prefix, src) in [
        ("Fractured ", ModSource::Fractured),
        ("Desecrated ", ModSource::Desecrated),
        ("Crafted ", ModSource::Crafted),
    ] {
        if let Some(rest) = kind.strip_prefix(prefix) {
            // Fractured wins over the others if both appear.
            if h.source != Some(ModSource::Fractured) {
                h.source = Some(src);
            }
            kind = rest.to_string();
        }
    }

    match kind.as_str() {
        "Prefix Modifier" => h.affix = Some(AffixKind::Prefix),
        "Suffix Modifier" => h.affix = Some(AffixKind::Suffix),
        "Unique Modifier" => h.affix = Some(AffixKind::Unique),
        "Vaal Unique Modifier" => {
            h.affix = Some(AffixKind::Unique);
            h.vaal = true;
        }
        "Implicit Modifier" => h.source = Some(ModSource::Implicit),
        "Enhancement" | "Corruption Enhancement" => h.source = Some(ModSource::Enchant),
        k if k.ends_with("Implicit Modifier") || k.contains("Implicit Modifier (") => {
            // Eater of Worlds / Searing Exarch implicits.
            h.source = Some(ModSource::Implicit)
        }
        _ => {}
    }
    h
}

fn parse_paren_tier(desc: &str) -> Option<u32> {
    let start = desc.find("(Tier:")? + "(Tier:".len();
    let rest = &desc[start..];
    let end = rest.find(')')?;
    rest[..end].trim().parse().ok()
}

fn parse_advanced_mods(item: &mut Item, section: &[&str]) {
    let mut next_index = item.mods.iter().filter_map(|m| m.header).max().map_or(0, |i| i + 1);
    let mut header: Option<ModHeader> = None;
    for line in section {
        if is_mod_header(line) {
            header = Some(ModHeader { index: next_index, ..parse_mod_header(line) });
            next_index += 1;
            continue;
        }
        match &header {
            Some(h) => {
                let source = h.source.unwrap_or(ModSource::Explicit);
                push_mod(item, line, source, Some(h));
            }
            // Lines before any header in an advanced section: tagged or explicit.
            None => push_mod(item, line, default_source_for_line(line), None),
        }
    }
}

fn default_source_for_line(line: &str) -> ModSource {
    if line.trim_start().starts_with(GRANTS_SKILL) { ModSource::Skill } else { ModSource::Explicit }
}

/// Sources whose lines form a section of their own (implicit, rune and enchant sections).
/// Fractured/desecrated/crafted lines sit among ordinary explicit lines instead.
fn is_section_source(source: ModSource) -> bool {
    matches!(source, ModSource::Implicit | ModSource::Rune | ModSource::Enchant)
}

fn parse_tagged_mods(item: &mut Item, section: &[&str]) {
    // Untagged lines in an implicit/rune/enchant section inherit the section's tag
    // (multi-line rune text); in an explicit section they stay explicit.
    let section_source =
        section.iter().filter_map(|l| source_suffix(l).map(|(s, _)| s)).find(|s| is_section_source(*s));
    for line in section {
        let source = if line.trim_start().starts_with(GRANTS_SKILL) {
            ModSource::Skill
        } else {
            section_source.unwrap_or(ModSource::Explicit)
        };
        push_mod(item, line, source, None);
    }
}

fn strip_unscalable(line: &str) -> &str {
    line.strip_suffix(UNSCALABLE_VALUE).unwrap_or(line)
}

/// Build one `ItemMod` from a displayed line. A source suffix on the line overrides
/// `default_source` (except that the more specific header source Fractured is kept).
fn push_mod(item: &mut Item, line: &str, default_source: ModSource, header: Option<&ModHeader>) {
    let mut text = strip_unscalable(line.trim()).trim_end().to_string();
    let mut source = default_source;
    // Strip every recognised suffix; the outermost wins.
    let mut suffix_source: Option<ModSource> = None;
    loop {
        let found = SOURCE_SUFFIXES.iter().find(|(s, _)| text.ends_with(s));
        match found {
            Some((s, src)) => {
                text.truncate(text.len() - s.len());
                text = strip_unscalable(text.trim_end()).to_string();
                suffix_source.get_or_insert(*src);
            }
            None => break,
        }
    }
    if let Some(src) = suffix_source {
        source = src;
    }
    if text.trim_start().starts_with(GRANTS_SKILL) {
        source = ModSource::Skill;
    }

    let (clean, values, ranges) = extract_values(&text);
    if clean.is_empty() {
        return;
    }
    if source == ModSource::Fractured {
        item.fractured = true;
    }
    if header.is_some_and(|h| h.vaal) {
        item.cultivated = true;
    }
    item.mods.push(ItemMod {
        source,
        affix: header.and_then(|h| h.affix),
        name: header.and_then(|h| h.name.clone()),
        tier: header.and_then(|h| h.tier),
        header: header.map(|h| h.index),
        text: clean,
        values,
        ranges,
        stat_id: None,
        stat_value: None,
    });
}

/// Result of scanning one number in a mod line.
struct NumToken {
    /// Byte range in the source of the whole token including sign and roll range.
    start: usize,
    end: usize,
    /// Byte end of the displayed number (range starts here).
    num_end: usize,
    value: f64,
    range: Option<(f64, f64)>,
}

/// Scan an unsigned decimal number at `i`: digits with optional `,ddd` groups and `.d+`.
/// Returns (value, end byte index).
pub(crate) fn scan_number(s: &str, i: usize) -> Option<(f64, usize)> {
    let b = s.as_bytes();
    let mut j = i;
    while j < b.len() && b[j].is_ascii_digit() {
        j += 1;
    }
    if j == i {
        return None;
    }
    // Thousands separators: ",ddd" not followed by another digit.
    loop {
        if j + 3 < b.len()
            && b[j] == b','
            && b[j + 1].is_ascii_digit()
            && b[j + 2].is_ascii_digit()
            && b[j + 3].is_ascii_digit()
            && (j + 4 >= b.len() || !b[j + 4].is_ascii_digit())
        {
            j += 4;
        } else {
            break;
        }
    }
    if j + 1 < b.len() && b[j] == b'.' && b[j + 1].is_ascii_digit() {
        j += 1;
        while j < b.len() && b[j].is_ascii_digit() {
            j += 1;
        }
    }
    let v: f64 = s[i..j].replace(',', "").parse().ok()?;
    Some((v, j))
}

/// Whether a '+'/'-' at byte `i` is a sign (start of string or after whitespace/'(').
pub(crate) fn is_sign_position(s: &str, i: usize) -> bool {
    if i == 0 {
        return true;
    }
    let prev = s.as_bytes()[i - 1];
    prev.is_ascii_whitespace() || prev == b'(' || prev == b'\n'
}

/// Scan a signed number at `i` (sign optional). Returns (value, end).
fn scan_signed(s: &str, i: usize) -> Option<(f64, usize)> {
    let b = s.as_bytes();
    if i < b.len() && b[i] == b'-' {
        let (v, e) = scan_number(s, i + 1)?;
        Some((-v, e))
    } else if i < b.len() && b[i] == b'+' {
        scan_number(s, i + 1)
    } else {
        scan_number(s, i)
    }
}

/// Roll range "(70-79)" / "(-15--5)" / "(3.81-4.4)" at byte `i`. Returns sorted (min,max), end.
fn scan_range(s: &str, i: usize) -> Option<((f64, f64), usize)> {
    let b = s.as_bytes();
    if i >= b.len() || b[i] != b'(' {
        return None;
    }
    let (a, e1) = scan_signed(s, i + 1)?;
    if e1 >= b.len() || b[e1] != b'-' {
        return None;
    }
    let (c, e2) = scan_signed(s, e1 + 1)?;
    if e2 >= b.len() || b[e2] != b')' {
        return None;
    }
    Some(((a.min(c), a.max(c)), e2 + 1))
}

fn scan_tokens(s: &str) -> Vec<NumToken> {
    let b = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        let signed = (c == b'+' || c == b'-')
            && is_sign_position(s, i)
            && i + 1 < b.len()
            && b[i + 1].is_ascii_digit();
        let digit_start =
            c.is_ascii_digit() && (i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'.'));
        if signed || digit_start {
            let num_start = if signed { i + 1 } else { i };
            if let Some((v, num_end)) = scan_number(s, num_start) {
                let value = if signed && c == b'-' { -v } else { v };
                let (range, end) = match scan_range(s, num_end) {
                    Some((r, e)) => (Some(r), e),
                    None => (None, num_end),
                };
                out.push(NumToken { start: i, end, num_end, value, range });
                i = end;
                continue;
            }
        }
        // Advance one UTF-8 character.
        i += s[i..].chars().next().map_or(1, char::len_utf8);
    }
    out
}

/// Roll range `(min, max)` of one value.
type RollRange = (f64, f64);

/// Remove advanced-copy roll ranges from `text` and collect values and ranges.
/// "Adds 1(1-4) to 50(46-66) Lightning Damage" → ("Adds 1 to 50 Lightning Damage", [1, 50],
/// [Some((1,4)), Some((46,66))]).
pub(crate) fn extract_values(text: &str) -> (String, Vec<f64>, Vec<Option<RollRange>>) {
    let tokens = scan_tokens(text);
    let mut clean = String::with_capacity(text.len());
    let mut values = Vec::with_capacity(tokens.len());
    let mut ranges = Vec::with_capacity(tokens.len());
    let mut pos = 0;
    for t in &tokens {
        clean.push_str(&text[pos..t.start]);
        clean.push_str(&text[t.start..t.num_end]);
        pos = t.end;
        values.push(t.value);
        ranges.push(t.range);
    }
    clean.push_str(&text[pos..]);
    (clean.trim().to_string(), values, ranges)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extract_ranges_and_values() {
        let (t, v, r) = extract_values("Adds 1(1-4) to 50(46-66) Lightning Damage");
        assert_eq!(t, "Adds 1 to 50 Lightning Damage");
        assert_eq!(v, vec![1.0, 50.0]);
        assert_eq!(r, vec![Some((1.0, 4.0)), Some((46.0, 66.0))]);
    }

    #[test]
    fn extract_reversed_range_sorted() {
        let (t, v, r) = extract_values("48(50-46)% reduced Duration of Bleeding on You");
        assert_eq!(t, "48% reduced Duration of Bleeding on You");
        assert_eq!(v, vec![48.0]);
        assert_eq!(r, vec![Some((46.0, 50.0))]);
    }

    #[test]
    fn extract_signs_and_decimals() {
        let (t, v, r) = extract_values("+4.4(3.81-4.4)% to Critical Hit Chance");
        assert_eq!(t, "+4.4% to Critical Hit Chance");
        assert_eq!(v, vec![4.4]);
        assert_eq!(r, vec![Some((3.81, 4.4))]);

        let (t, v, _) = extract_values("-10% to Fire Resistance");
        assert_eq!(t, "-10% to Fire Resistance");
        assert_eq!(v, vec![-10.0]);

        let (_, v, r) = extract_values("-7(-10--5)% to Chaos Resistance");
        assert_eq!(v, vec![-7.0]);
        assert_eq!(r, vec![Some((-10.0, -5.0))]);
    }

    #[test]
    fn extract_ignores_hyphenated_words_and_thousands() {
        let (t, v, _) = extract_values("Razor-sharp +1,043 to Armour");
        assert_eq!(t, "Razor-sharp +1,043 to Armour");
        assert_eq!(v, vec![1043.0]);
    }

    #[test]
    fn header_parsing() {
        let h = parse_mod_header(
            "{ Fractured Suffix Modifier \"of the Ice\" (Tier: 2) — Elemental, Cold, Resistance }",
        );
        assert_eq!(h.source, Some(ModSource::Fractured));
        assert_eq!(h.affix, Some(AffixKind::Suffix));
        assert_eq!(h.name.as_deref(), Some("of the Ice"));
        assert_eq!(h.tier, Some(2));

        let h = parse_mod_header("{ Unique Modifier — Defences }");
        assert_eq!(h.affix, Some(AffixKind::Unique));
        assert_eq!(h.source, None);
        assert_eq!(h.tier, None);

        let h = parse_mod_header("{ Implicit Modifier }");
        assert_eq!(h.source, Some(ModSource::Implicit));
        assert_eq!(h.affix, None);

        let h = parse_mod_header("{ Suffix Modifier \"of Infamy\" — Attack, Speed }");
        assert_eq!(h.affix, Some(AffixKind::Suffix));
        assert_eq!(h.name.as_deref(), Some("of Infamy"));
        assert_eq!(h.tier, None);

        let h = parse_mod_header("{ Crafted Suffix Modifier \"of Calamity\" (Tier: 3) — Attack }");
        assert_eq!(h.source, Some(ModSource::Crafted));
        assert_eq!(h.tier, Some(3));
    }

    fn plain_unique() -> Item {
        parse_header(&["Item Class: Body Armours", "Rarity: Unique", "Name", "Base"], "").unwrap()
    }

    #[test]
    fn state_flags() {
        let mut item = plain_unique();
        apply_flag(&mut item, "Corrupted");
        assert!(item.corrupted && !item.twice_corrupted);

        let mut item = plain_unique();
        apply_flag(&mut item, "Twice Corrupted");
        assert!(item.corrupted && item.twice_corrupted);

        let mut item = plain_unique();
        apply_flag(&mut item, "Foil Unique");
        assert!(item.foil);

        let mut item = plain_unique();
        apply_flag(&mut item, "Fractured Item");
        assert!(item.fractured);

        let mut item = plain_unique();
        apply_flag(&mut item, "Unidentified (Tier 4)");
        assert!(item.unidentified);
        assert_eq!(item.unidentified_tier, Some(4));

        let mut item = plain_unique();
        apply_flag(&mut item, "Unidentified");
        assert!(item.unidentified);
        assert_eq!(item.unidentified_tier, None);
    }

    #[test]
    fn vaal_unique_header_marks_cultivated() {
        let h = parse_mod_header("{ Vaal Unique Modifier — Defences }");
        assert_eq!(h.affix, Some(AffixKind::Unique));
        assert!(h.vaal);
        assert!(!parse_mod_header("{ Unique Modifier — Defences }").vaal);

        let mut item = plain_unique();
        parse_advanced_mods(&mut item, &["{ Unique Modifier — Defences }", "+10 to Strength"]);
        assert!(!item.cultivated);
        parse_advanced_mods(&mut item, &["{ Vaal Unique Modifier — Defences }", "+10 to Strength"]);
        assert!(item.cultivated);
        assert_eq!(item.mods[1].affix, Some(AffixKind::Unique));
    }

    #[test]
    fn header_index_tells_modifiers_apart() {
        let mut item = plain_unique();
        parse_tagged_mods(&mut item, &["+10 to Strength"]);
        parse_advanced_mods(
            &mut item,
            &["{ Suffix Modifier \"of the Essence\" — Attack }", "+3 to Level of all Attack Skills"],
        );
        parse_advanced_mods(
            &mut item,
            &[
                "{ Suffix Modifier \"of the Essence\" — Speed }",
                "+10 to Dexterity",
                "+10 to Intelligence",
                "{ Suffix Modifier \"of the Essence\" — Speed }",
                "+10 to Strength",
            ],
        );
        let headers: Vec<_> = item.mods.iter().map(|m| m.header).collect();
        assert_eq!(headers, [None, Some(0), Some(1), Some(1), Some(2)]);
    }

    #[test]
    fn fractured_mod_marks_item_fractured() {
        let mut item = plain_unique();
        parse_tagged_mods(&mut item, &["+10 to Strength"]);
        assert!(!item.fractured);
        parse_tagged_mods(&mut item, &["+10 to Strength (fractured)"]);
        assert!(item.fractured);
    }

    #[test]
    fn sockets_and_stack() {
        assert_eq!(count_sockets(" S S S"), 3);
        assert_eq!(count_sockets(" G-G G"), 3);
        assert_eq!(parse_stack_size(" 3/20"), Some((3, 20)));
        assert_eq!(parse_stack_size(" 2,448/5,000"), Some((2448, 5000)));
        assert_eq!(parse_paren_number("Waystone (Tier 14)", "(Tier "), Some(14));
    }
}
