//! Display-independent UI logic: price/age formatting, ISO-8601 parsing, overlay placement
//! math and details-view plan editing. Nothing here touches GTK, so it is unit-tested
//! without a display.

use crate::model::{Item, Price, PriceResult, PriceSource, QueryPlan, Rarity};

/// Distance between the cursor and the card's nearest corner, logical px.
pub const CURSOR_OFFSET: i32 = 16;
/// Compact card width, logical px.
pub const CARD_WIDTH: i32 = 360;
/// Details-mode card width, logical px.
pub const DETAILS_WIDTH: i32 = 440;
/// Toast card width, logical px.
pub const TOAST_WIDTH: i32 = 280;
/// Listings shown on the card.
pub const MAX_LISTINGS: usize = 5;
/// Below this many total listings the card shows "Low confidence".
pub const LOW_CONFIDENCE_BELOW: u32 = 5;

// ---------------------------------------------------------------------------------------------
// Prices
// ---------------------------------------------------------------------------------------------

/// Short display name for a trade currency id ("exalted" → "ex", "divine" → "div").
/// Unknown ids are shown as-is.
pub fn currency_short(id: &str) -> &str {
    match id {
        "exalted" => "ex",
        "divine" => "div",
        "chaos" => "c",
        "mirror" => "mirror",
        other => other,
    }
}

/// Trim a fixed-point decimal string: "12.50" → "12.5", "3.00" → "3". Strings without a
/// decimal point are returned unchanged.
fn trim_decimal(s: String) -> String {
    if !s.contains('.') {
        return s;
    }
    let t = s.trim_end_matches('0').trim_end_matches('.');
    t.to_string()
}

/// Format an amount with precision that depends on its magnitude:
/// ≥ 100 → whole numbers, ≥ 10 → one decimal, otherwise up to two decimals; trailing
/// zeros are removed. Tiny positive amounts show as "<0.01".
pub fn format_amount(amount: f64) -> String {
    if !amount.is_finite() {
        return "?".to_string();
    }
    let abs = amount.abs();
    let sign = if amount < 0.0 { "-" } else { "" };
    let body = if abs >= 100.0 {
        format!("{abs:.0}")
    } else if abs >= 10.0 {
        trim_decimal(format!("{abs:.1}"))
    } else if abs == 0.0 {
        "0".to_string()
    } else if abs < 0.005 {
        return format!("{sign}<0.01");
    } else {
        trim_decimal(format!("{abs:.2}"))
    };
    if body == "0" {
        // e.g. -0.001 rounded away; never print "-0".
        return "0".to_string();
    }
    format!("{sign}{body}")
}

/// "12 ex", "1.5 div", "3 regal".
pub fn format_price(p: &Price) -> String {
    format!(
        "{} {}",
        format_amount(p.amount),
        currency_short(&p.currency)
    )
}

/// Big estimate text: "~12 ex".
pub fn format_estimate(p: &Price) -> String {
    format!("~{}", format_price(p))
}

/// Range text: "9–15 ex" for one currency, "9 ex – 1.2 div" across currencies, a single
/// price when both ends format identically. None when either end is missing.
pub fn format_range(low: Option<&Price>, high: Option<&Price>) -> Option<String> {
    let (low, high) = (low?, high?);
    if low.currency == high.currency {
        let (a, b) = (format_amount(low.amount), format_amount(high.amount));
        if a == b {
            Some(format_price(low))
        } else {
            Some(format!("{a}–{b} {}", currency_short(&low.currency)))
        }
    } else {
        Some(format!("{} – {}", format_price(low), format_price(high)))
    }
}

/// "24 listed". None when the source does not report a total.
pub fn format_listed(total: Option<u32>) -> Option<String> {
    total.map(|n| format!("{n} listed"))
}

/// Human name of a price source.
pub fn source_name(source: PriceSource) -> &'static str {
    match source {
        PriceSource::Ninja => "poe.ninja",
        PriceSource::Trade => "trade",
        PriceSource::Exchange => "exchange",
    }
}

/// True when the trade total is known, non-zero and below [`LOW_CONFIDENCE_BELOW`].
/// Zero listings is shown as "No listings found" instead.
pub fn is_low_confidence(result: &PriceResult) -> bool {
    matches!(result.total_listed, Some(n) if n > 0 && n < LOW_CONFIDENCE_BELOW)
}

/// Normalized price shown next to a listing when it differs from the listed currency:
/// "≈0.3 ex". None when there is no normalized price or it is in the same currency.
pub fn format_normalized(listed: &Price, normalized: Option<&Price>) -> Option<String> {
    let n = normalized?;
    if n.currency == listed.currency {
        return None;
    }
    Some(format!("≈{}", format_price(n)))
}

/// CSS class for an item rarity (see style.css).
pub fn rarity_class(rarity: Rarity) -> &'static str {
    match rarity {
        Rarity::Normal => "rarity-normal",
        Rarity::Magic => "rarity-magic",
        Rarity::Rare => "rarity-rare",
        Rarity::Unique => "rarity-unique",
        Rarity::Currency => "rarity-currency",
        Rarity::Gem => "rarity-gem",
        Rarity::Other => "rarity-other",
    }
}

/// All rarity classes, so a reused label can drop the previous one.
pub const RARITY_CLASSES: [&str; 7] = [
    "rarity-normal",
    "rarity-magic",
    "rarity-rare",
    "rarity-unique",
    "rarity-currency",
    "rarity-gem",
    "rarity-other",
];

/// Countdown line under a rate-limit error.
pub fn format_retry(remaining_s: u64) -> String {
    if remaining_s == 0 {
        "Rate limit window passed, you can search again".to_string()
    } else {
        format!("Retry in {remaining_s} s")
    }
}

// ---------------------------------------------------------------------------------------------
// Time
// ---------------------------------------------------------------------------------------------

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = (if y >= 0 { y } else { y - 399 }) / 400;
    let yoe = y - era * 400; // [0, 399]
    let m = i64::from(m);
    let d = i64::from(d);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

fn is_leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn days_in_month(y: i64, m: u32) -> u32 {
    match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap(y) => 29,
        2 => 28,
        _ => 0,
    }
}

/// Parse exactly `n` ASCII digits starting at `pos`.
fn digits(b: &[u8], pos: usize, n: usize) -> Option<u32> {
    let s = b.get(pos..pos + n)?;
    let mut v: u32 = 0;
    for &c in s {
        if !c.is_ascii_digit() {
            return None;
        }
        v = v * 10 + u32::from(c - b'0');
    }
    Some(v)
}

/// Parse an ISO-8601 / RFC 3339 timestamp into Unix seconds.
///
/// Accepts `YYYY-MM-DDTHH:MM:SS` (or a space instead of `T`), optional fractional seconds
/// (ignored), and an optional zone: `Z`, `±HH:MM`, `±HHMM` or `±HH`. A missing zone is read
/// as UTC (the trade API always sends `Z`). Returns None for anything malformed.
pub fn parse_iso8601(s: &str) -> Option<i64> {
    let b = s.trim().as_bytes();
    let year = digits(b, 0, 4)?;
    if b.get(4) != Some(&b'-') || b.get(7) != Some(&b'-') {
        return None;
    }
    let month = digits(b, 5, 2)?;
    let day = digits(b, 8, 2)?;
    if !matches!(b.get(10), Some(b'T' | b't' | b' ')) {
        return None;
    }
    let hour = digits(b, 11, 2)?;
    if b.get(13) != Some(&b':') {
        return None;
    }
    let minute = digits(b, 14, 2)?;
    if b.get(16) != Some(&b':') {
        return None;
    }
    let second = digits(b, 17, 2)?;
    let year = i64::from(year);
    if !(1..=12).contains(&month)
        || day == 0
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }

    let mut pos = 19;
    if matches!(b.get(pos), Some(b'.' | b',')) {
        pos += 1;
        let start = pos;
        while b.get(pos).is_some_and(u8::is_ascii_digit) {
            pos += 1;
        }
        if pos == start {
            return None;
        }
    }

    let offset_s: i64 = match b.get(pos) {
        None => 0,
        Some(b'Z' | b'z') => {
            pos += 1;
            0
        }
        Some(&c @ (b'+' | b'-')) => {
            let oh = digits(b, pos + 1, 2)?;
            pos += 3;
            let om = if b.get(pos) == Some(&b':') {
                let m = digits(b, pos + 1, 2)?;
                pos += 3;
                m
            } else if b.len() >= pos + 2 {
                let m = digits(b, pos, 2)?;
                pos += 2;
                m
            } else {
                0
            };
            if oh > 23 || om > 59 {
                return None;
            }
            let off = i64::from(oh) * 3600 + i64::from(om) * 60;
            if c == b'-' { -off } else { off }
        }
        Some(_) => return None,
    };
    if pos != b.len() {
        return None;
    }

    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + i64::from(hour) * 3600 + i64::from(minute) * 60 + i64::from(second);
    Some(secs - offset_s)
}

/// Current Unix time in seconds (0 if the clock is before 1970).
pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Compact age: "now" (< 1 min, or in the future because of clock skew), "5m", "3h", "2d".
pub fn format_age(age_s: i64) -> String {
    if age_s < 60 {
        "now".to_string()
    } else if age_s < 3600 {
        format!("{}m", age_s / 60)
    } else if age_s < 86_400 {
        format!("{}h", age_s / 3600)
    } else {
        format!("{}d", age_s / 86_400)
    }
}

/// Age of a listing from its ISO `indexed` time. None when missing or unparsable.
pub fn listing_age(indexed: Option<&str>, now: i64) -> Option<String> {
    let t = parse_iso8601(indexed?)?;
    Some(format_age(now.saturating_sub(t)))
}

// ---------------------------------------------------------------------------------------------
// Placement
// ---------------------------------------------------------------------------------------------

/// Where to put the card, as layer-shell margins from the monitor's top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Placement {
    pub left: i32,
    pub top: i32,
    /// Card is to the left of the cursor.
    pub flipped_x: bool,
    /// Card is above the cursor.
    pub flipped_y: bool,
}

/// Place one axis: after the cursor + offset, or before it if that would overflow, then
/// clamped inside `[0, extent - size]`. `extent <= 0` means unknown: no flip, only `>= 0`.
fn place_axis(cursor: i32, size: i32, extent: i32) -> (i32, bool) {
    let (cursor, size, extent) = (i64::from(cursor), i64::from(size.max(0)), i64::from(extent));
    let offset = i64::from(CURSOR_OFFSET);
    let mut pos = cursor + offset;
    let mut flipped = false;
    if extent > 0 && pos + size > extent {
        pos = cursor - offset - size;
        flipped = true;
    }
    let max = if extent > 0 {
        (extent - size).max(0)
    } else {
        i64::MAX
    };
    let pos = pos.clamp(0, max);
    // `pos` is within [0, max(extent, cursor + offset)] which fits in i32 for i32 inputs.
    (i32::try_from(pos).unwrap_or(i32::MAX), flipped)
}

/// Card placement next to the cursor (monitor-local logical coordinates): offset
/// [`CURSOR_OFFSET`] right/down, flipped left/up when it would overflow the monitor, and
/// clamped inside the monitor. Monitor sizes `<= 0` are treated as unknown.
pub fn place_card(
    cursor_x: i32,
    cursor_y: i32,
    card_w: i32,
    card_h: i32,
    monitor_w: i32,
    monitor_h: i32,
) -> Placement {
    let (left, flipped_x) = place_axis(cursor_x, card_w, monitor_w);
    let (top, flipped_y) = place_axis(cursor_y, card_h, monitor_h);
    Placement {
        left,
        top,
        flipped_x,
        flipped_y,
    }
}

// ---------------------------------------------------------------------------------------------
// Plan editing (details view)
// ---------------------------------------------------------------------------------------------

/// Trade listing status choices in the details view.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListingStatus {
    Online,
    Securable,
    Any,
}

impl ListingStatus {
    pub const ALL: [ListingStatus; 3] = [Self::Online, Self::Securable, Self::Any];

    /// Plan string → choice. Unknown strings map to `Online` (the config default).
    pub fn from_plan(s: &str) -> Self {
        match s {
            "securable" => Self::Securable,
            "any" => Self::Any,
            _ => Self::Online,
        }
    }

    pub fn as_plan_str(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Securable => "securable",
            Self::Any => "any",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Online => "Online",
            Self::Securable => "Instant buyout",
            Self::Any => "Any",
        }
    }
}

/// Corrupted filter choices: any / only corrupted / only uncorrupted.
pub const CORRUPTED_CHOICES: [(Option<bool>, &str); 3] =
    [(None, "Any"), (Some(true), "Yes"), (Some(false), "No")];

/// Text for a numeric min entry: blank for None, otherwise up to two decimals without
/// trailing zeros ("67.5", "68", "-10").
pub fn format_min(min: Option<f64>) -> String {
    match min {
        Some(v) if v.is_finite() => {
            let s = trim_decimal(format!("{v:.2}"));
            if s == "-0" { "0".to_string() } else { s }
        }
        _ => String::new(),
    }
}

/// A numeric entry that could not be parsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InvalidNumber;

/// Parse a min entry: blank → Ok(None). Accepts a leading '+', a trailing '%', and ',' as
/// decimal separator. Non-numeric or non-finite → Err.
pub fn parse_min(text: &str) -> Result<Option<f64>, InvalidNumber> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let t = t.strip_suffix('%').unwrap_or(t).trim_end();
    let t = t.strip_prefix('+').unwrap_or(t);
    let t = t.replace(',', ".");
    match t.parse::<f64>() {
        Ok(v) if v.is_finite() => Ok(Some(v)),
        _ => Err(InvalidNumber),
    }
}

/// Parse an item-level entry: blank → Ok(None), otherwise a non-negative integer.
pub fn parse_level(text: &str) -> Result<Option<u32>, InvalidNumber> {
    let t = text.trim();
    if t.is_empty() {
        return Ok(None);
    }
    t.parse::<u32>().map(Some).map_err(|_| InvalidNumber)
}

/// The state of one filter row as read from the widgets.
#[derive(Debug, Clone, PartialEq)]
pub struct FilterEdit {
    pub enabled: bool,
    pub min_text: String,
}

/// Everything the details view lets the user change.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanEdits {
    /// One per `plan.filters` entry, same order.
    pub filters: Vec<FilterEdit>,
    pub item_level_text: String,
    pub corrupted: Option<bool>,
    pub listing_status: ListingStatus,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditError {
    /// Indices (into `plan.filters`) of min entries that are not numbers.
    InvalidMin(Vec<usize>),
    InvalidItemLevel,
    /// Widget rows and plan filters got out of sync (should not happen).
    FilterCountMismatch,
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EditError::InvalidMin(_) => write!(f, "Min values must be numbers (or blank)"),
            EditError::InvalidItemLevel => {
                write!(f, "Item level must be a whole number (or blank)")
            }
            EditError::FilterCountMismatch => {
                write!(f, "Filter list is out of date, reopen details")
            }
        }
    }
}

/// Initial edit state for a plan (what the widgets show before the user changes anything).
pub fn edits_from_plan(plan: &QueryPlan) -> PlanEdits {
    PlanEdits {
        filters: plan
            .filters
            .iter()
            .map(|f| FilterEdit {
                enabled: f.enabled,
                min_text: format_min(f.min),
            })
            .collect(),
        item_level_text: plan
            .item_level_min
            .map(|l| l.to_string())
            .unwrap_or_default(),
        corrupted: plan.corrupted,
        listing_status: ListingStatus::from_plan(&plan.listing_status),
    }
}

/// Apply the details-view edits to `base` and return the plan to search with.
///
/// A min entry left unchanged keeps the exact original value (the entry shows a rounded
/// one). `count_min` is clamped to the number of enabled filters, since a count group
/// needing more matches than it has filters can never match.
pub fn apply_edits(base: &QueryPlan, edits: &PlanEdits) -> Result<QueryPlan, EditError> {
    if edits.filters.len() != base.filters.len() {
        return Err(EditError::FilterCountMismatch);
    }
    let mut plan = base.clone();
    let mut bad = Vec::new();
    for (i, (f, e)) in plan.filters.iter_mut().zip(&edits.filters).enumerate() {
        f.enabled = e.enabled;
        if e.min_text.trim() == format_min(f.min) {
            continue;
        }
        match parse_min(&e.min_text) {
            Ok(v) => f.min = v,
            Err(InvalidNumber) => bad.push(i),
        }
    }
    if !bad.is_empty() {
        return Err(EditError::InvalidMin(bad));
    }
    plan.item_level_min =
        parse_level(&edits.item_level_text).map_err(|_| EditError::InvalidItemLevel)?;
    plan.corrupted = edits.corrupted;
    plan.listing_status = edits.listing_status.as_plan_str().to_string();
    if let Some(n) = plan.count_min {
        let enabled =
            u32::try_from(plan.filters.iter().filter(|f| f.enabled).count()).unwrap_or(u32::MAX);
        plan.count_min = Some(n.min(enabled));
    }
    Ok(plan)
}

// ---------------------------------------------------------------------------------------------
// Flair: value tiers and item tags
// ---------------------------------------------------------------------------------------------

/// Card classes for how valuable the estimate is (see style.css). Rough, rate-independent
/// thresholds: they only pick a look, never a number the user reads.
pub const TIER_CLASSES: [&str; 4] = ["tier-jackpot", "tier-valuable", "tier-common", "tier-trash"];

/// Value tier class for an estimate. None without a usable estimate.
pub fn value_tier(estimate: Option<&Price>) -> Option<&'static str> {
    let p = estimate?;
    if !p.amount.is_finite() || p.amount <= 0.0 {
        return None;
    }
    // (jackpot at or above, valuable at or above, trash below)
    let (jackpot, valuable, trash) = match p.currency.as_str() {
        "mirror" => return Some("tier-jackpot"),
        "divine" => (1.0, 0.07, 0.007),
        "exalted" => (100.0, 10.0, 1.0),
        "chaos" => (20.0, 2.0, 0.2),
        _ => return Some("tier-common"),
    };
    Some(if p.amount >= jackpot {
        "tier-jackpot"
    } else if p.amount >= valuable {
        "tier-valuable"
    } else if p.amount < trash {
        "tier-trash"
    } else {
        "tier-common"
    })
}

/// Small facts shown under the item name, each with its CSS class:
/// "Item Level 82", "Quality +20%", "Corrupted", ...
pub fn item_tags(item: &Item) -> Vec<(String, &'static str)> {
    let mut v: Vec<(String, &'static str)> = Vec::new();
    if let Some(t) = item.map_tier {
        v.push((format!("Tier {t}"), "tag"));
    }
    if let Some(l) = item.gem_level {
        v.push((format!("Level {l}"), "tag"));
    }
    if let Some(l) = item.item_level {
        v.push((format!("Item Level {l}"), "tag"));
    }
    if let Some(q) = item.quality.filter(|q| *q > 0) {
        v.push((format!("Quality +{q}%"), "tag"));
    }
    if let Some((n, max)) = item.stack_size.filter(|(n, _)| *n > 1) {
        let text = if max > 0 { format!("Stack {n}/{max}") } else { format!("Stack {n}") };
        v.push((text, "tag"));
    }
    if item.unidentified {
        v.push(("Unidentified".into(), "tag-bad"));
    }
    if item.mirrored {
        v.push(("Mirrored".into(), "tag-special"));
    }
    if item.sanctified {
        v.push(("Sanctified".into(), "tag-special"));
    }
    if item.corrupted {
        v.push(("Corrupted".into(), "tag-corrupted"));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Listing, StatFilter};

    fn p(amount: f64, currency: &str) -> Price {
        Price {
            amount,
            currency: currency.to_string(),
        }
    }

    #[test]
    fn amounts_use_magnitude_dependent_precision() {
        assert_eq!(format_amount(12.0), "12");
        assert_eq!(format_amount(12.04), "12");
        assert_eq!(format_amount(12.5), "12.5");
        assert_eq!(format_amount(9.96), "9.96");
        assert_eq!(format_amount(9.999), "10");
        assert_eq!(format_amount(99.96), "100");
        assert_eq!(format_amount(150.4), "150");
        assert_eq!(format_amount(1234.4), "1234");
        assert_eq!(format_amount(1.0), "1");
        assert_eq!(format_amount(1.5), "1.5");
        assert_eq!(format_amount(0.25), "0.25");
        assert_eq!(format_amount(0.333), "0.33");
        assert_eq!(format_amount(0.005), "0.01");
        assert_eq!(format_amount(0.004), "<0.01");
        assert_eq!(format_amount(0.0), "0");
        assert_eq!(format_amount(-2.5), "-2.5");
        assert_eq!(format_amount(f64::NAN), "?");
        assert_eq!(format_amount(f64::INFINITY), "?");
    }

    #[test]
    fn prices_estimates_and_ranges() {
        assert_eq!(format_price(&p(12.0, "exalted")), "12 ex");
        assert_eq!(format_price(&p(1.25, "divine")), "1.25 div");
        assert_eq!(format_price(&p(3.0, "regal")), "3 regal");
        assert_eq!(format_estimate(&p(12.0, "exalted")), "~12 ex");
        assert_eq!(
            format_range(Some(&p(9.0, "exalted")), Some(&p(15.0, "exalted"))).as_deref(),
            Some("9–15 ex")
        );
        assert_eq!(
            format_range(Some(&p(9.0, "exalted")), Some(&p(9.001, "exalted"))).as_deref(),
            Some("9 ex")
        );
        assert_eq!(
            format_range(Some(&p(90.0, "exalted")), Some(&p(1.2, "divine"))).as_deref(),
            Some("90 ex – 1.2 div")
        );
        assert_eq!(format_range(None, Some(&p(1.0, "exalted"))), None);
        assert_eq!(format_range(Some(&p(1.0, "exalted")), None), None);
    }

    #[test]
    fn normalized_price_only_when_currency_differs() {
        let listed = p(1.0, "regal");
        assert_eq!(
            format_normalized(&listed, Some(&p(0.3, "exalted"))).as_deref(),
            Some("≈0.3 ex")
        );
        assert_eq!(format_normalized(&listed, Some(&p(1.0, "regal"))), None);
        assert_eq!(format_normalized(&listed, None), None);
    }

    fn result(total: Option<u32>) -> PriceResult {
        PriceResult {
            source: PriceSource::Trade,
            estimate: None,
            low: None,
            high: None,
            total_listed: total,
            listings: Vec::<Listing>::new(),
            trade_url: None,
            notes: vec![],
            plan: None,
        }
    }

    #[test]
    fn low_confidence_and_listed() {
        assert!(!is_low_confidence(&result(Some(0))));
        assert!(is_low_confidence(&result(Some(1))));
        assert!(is_low_confidence(&result(Some(4))));
        assert!(!is_low_confidence(&result(Some(5))));
        assert!(!is_low_confidence(&result(None)));
        assert_eq!(format_listed(Some(24)).as_deref(), Some("24 listed"));
        assert_eq!(format_listed(None), None);
        assert_eq!(source_name(PriceSource::Ninja), "poe.ninja");
    }

    #[test]
    fn rarity_classes_cover_every_rarity() {
        for r in [
            Rarity::Normal,
            Rarity::Magic,
            Rarity::Rare,
            Rarity::Unique,
            Rarity::Currency,
            Rarity::Gem,
            Rarity::Other,
        ] {
            assert!(RARITY_CLASSES.contains(&rarity_class(r)));
        }
    }

    #[test]
    fn retry_text() {
        assert_eq!(format_retry(12), "Retry in 12 s");
        assert!(format_retry(0).contains("search again"));
    }

    #[test]
    fn iso8601_basic_and_offsets() {
        assert_eq!(parse_iso8601("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_iso8601("2000-03-01T00:00:00Z"), Some(951_868_800));
        // Captured trade fetch value.
        assert_eq!(parse_iso8601("2026-12-15T02:13:18Z"), Some(1_797_300_798));
        assert_eq!(parse_iso8601("2024-02-29T12:00:00Z"), Some(1_709_208_000));
        assert_eq!(
            parse_iso8601("2024-02-29T12:00:00.123Z"),
            Some(1_709_208_000)
        );
        assert_eq!(parse_iso8601("2024-02-29 12:00:00z"), Some(1_709_208_000));
        assert_eq!(parse_iso8601("2024-02-29T12:00:00"), Some(1_709_208_000));
        assert_eq!(
            parse_iso8601("2024-02-29T14:00:00+02:00"),
            Some(1_709_208_000)
        );
        assert_eq!(
            parse_iso8601("2024-02-29T14:30:00+0230"),
            Some(1_709_208_000)
        );
        assert_eq!(parse_iso8601("2024-02-29T10:00:00-02"), Some(1_709_208_000));
        assert_eq!(
            parse_iso8601("  2024-02-29T12:00:00Z \n"),
            Some(1_709_208_000)
        );
        assert_eq!(parse_iso8601("1969-12-31T23:59:59Z"), Some(-1));
    }

    #[test]
    fn iso8601_rejects_malformed() {
        for s in [
            "",
            "2024",
            "2024-02-30T00:00:00Z",
            "2023-02-29T00:00:00Z",
            "2024-13-01T00:00:00Z",
            "2024-00-01T00:00:00Z",
            "2024-01-01T24:00:00Z",
            "2024-01-01T00:60:00Z",
            "2024-01-01X00:00:00Z",
            "2024-01-01T00:00:00Q",
            "2024-01-01T00:00:00.Z",
            "2024-01-01T00:00:00+2",
            "2024-01-01T00:00:00+25:00",
            "2024-01-01T00:00:00Zjunk",
            "2024-1-01T00:00:00Z",
            "２０２４-01-01T00:00:00Z",
        ] {
            assert_eq!(parse_iso8601(s), None, "{s:?}");
        }
    }

    #[test]
    fn iso8601_matches_civil_days_over_many_dates() {
        // Cross-check against a naive day counter for every day of 1999..=2101.
        let mut naive_days: i64 = days_from_civil(1999, 1, 1);
        for y in 1999..=2101_i64 {
            for m in 1..=12 {
                for d in 1..=days_in_month(y, m) {
                    assert_eq!(days_from_civil(y, m, d), naive_days, "{y}-{m}-{d}");
                    naive_days += 1;
                }
            }
        }
        assert_eq!(days_from_civil(1970, 1, 1), 0);
    }

    #[test]
    fn ages() {
        assert_eq!(format_age(-30), "now");
        assert_eq!(format_age(0), "now");
        assert_eq!(format_age(59), "now");
        assert_eq!(format_age(60), "1m");
        assert_eq!(format_age(5 * 60 + 59), "5m");
        assert_eq!(format_age(3599), "59m");
        assert_eq!(format_age(3600), "1h");
        assert_eq!(format_age(3 * 3600 + 10), "3h");
        assert_eq!(format_age(86_399), "23h");
        assert_eq!(format_age(86_400), "1d");
        assert_eq!(format_age(2 * 86_400 + 5), "2d");
        let now = parse_iso8601("2026-12-15T05:13:18Z").unwrap_or_default();
        assert_eq!(
            listing_age(Some("2026-12-15T02:13:18Z"), now).as_deref(),
            Some("3h")
        );
        assert_eq!(listing_age(Some("garbage"), now), None);
        assert_eq!(listing_age(None, now), None);
        assert!(now_unix() > 1_700_000_000);
    }

    #[test]
    fn placement_default_is_below_right_of_cursor() {
        let pl = place_card(100, 200, 360, 240, 1920, 1080);
        assert_eq!(
            pl,
            Placement {
                left: 116,
                top: 216,
                flipped_x: false,
                flipped_y: false
            }
        );
    }

    #[test]
    fn placement_flips_near_right_and_bottom_edges() {
        let pl = place_card(1800, 1000, 360, 240, 1920, 1080);
        assert_eq!(
            pl,
            Placement {
                left: 1800 - 16 - 360,
                top: 1000 - 16 - 240,
                flipped_x: true,
                flipped_y: true
            }
        );
        // Exactly fits: no flip.
        let pl = place_card(1920 - 16 - 360, 0, 360, 240, 1920, 1080);
        assert_eq!(pl.left, 1920 - 360);
        assert!(!pl.flipped_x);
        // One px too far: flip.
        let pl = place_card(1920 - 16 - 360 + 1, 0, 360, 240, 1920, 1080);
        assert!(pl.flipped_x);
        assert_eq!(pl.left, 1920 - 16 - 360 + 1 - 16 - 360);
    }

    #[test]
    fn placement_clamps_inside_monitor() {
        // Card taller than the space on either side: flipped up but clamped to the top.
        let pl = place_card(500, 300, 360, 900, 1920, 1080);
        assert_eq!(pl.top, 0);
        assert!(pl.flipped_y);
        // Card larger than the monitor: pinned at 0.
        let pl = place_card(10, 10, 4000, 3000, 1920, 1080);
        assert_eq!((pl.left, pl.top), (0, 0));
        // Cursor outside the monitor (bad anchor): still inside.
        let pl = place_card(-50, 5000, 360, 240, 1920, 1080);
        assert_eq!((pl.left, pl.top), (0, 1080 - 240));
        let pl = place_card(i32::MAX, i32::MIN, 360, 240, 1920, 1080);
        assert_eq!((pl.left, pl.top), (1920 - 360, 0));
    }

    #[test]
    fn placement_with_unknown_monitor_size() {
        let pl = place_card(5000, 3000, 360, 240, 0, -1);
        assert_eq!(
            pl,
            Placement {
                left: 5016,
                top: 3016,
                flipped_x: false,
                flipped_y: false
            }
        );
        let pl = place_card(-100, -100, 360, 240, 0, 0);
        assert_eq!((pl.left, pl.top), (0, 0));
    }

    #[test]
    fn placement_on_4k_logical() {
        // 4K at scale 2 is 1920x1080 logical; at scale 1.5 it is 2560x1440.
        let pl = place_card(2500, 1400, 360, 300, 2560, 1440);
        assert_eq!((pl.left, pl.top), (2500 - 16 - 360, 1400 - 16 - 300));
    }

    #[test]
    fn min_text_roundtrip() {
        assert_eq!(format_min(None), "");
        assert_eq!(format_min(Some(68.0)), "68");
        assert_eq!(format_min(Some(67.5)), "67.5");
        assert_eq!(format_min(Some(7.2000000001)), "7.2");
        assert_eq!(format_min(Some(-10.0)), "-10");
        assert_eq!(format_min(Some(-0.001)), "0");
        assert_eq!(format_min(Some(f64::NAN)), "");
        assert_eq!(parse_min(""), Ok(None));
        assert_eq!(parse_min("   "), Ok(None));
        assert_eq!(parse_min("75"), Ok(Some(75.0)));
        assert_eq!(parse_min("+75"), Ok(Some(75.0)));
        assert_eq!(parse_min("12.5%"), Ok(Some(12.5)));
        assert_eq!(parse_min("12,5"), Ok(Some(12.5)));
        assert_eq!(parse_min("-3"), Ok(Some(-3.0)));
        assert_eq!(parse_min("abc"), Err(InvalidNumber));
        assert_eq!(parse_min("1e999"), Err(InvalidNumber));
        assert_eq!(parse_min("inf"), Err(InvalidNumber));
        assert_eq!(parse_min("NaN"), Err(InvalidNumber));
        assert_eq!(parse_level(""), Ok(None));
        assert_eq!(parse_level(" 82 "), Ok(Some(82)));
        assert_eq!(parse_level("-1"), Err(InvalidNumber));
        assert_eq!(parse_level("8.5"), Err(InvalidNumber));
    }

    #[test]
    fn listing_status_mapping() {
        for s in ListingStatus::ALL {
            assert_eq!(ListingStatus::from_plan(s.as_plan_str()), s);
        }
        assert_eq!(ListingStatus::from_plan("weird"), ListingStatus::Online);
    }

    fn filter(id: &str, enabled: bool, min: Option<f64>) -> StatFilter {
        StatFilter {
            stat_id: id.to_string(),
            label: id.to_string(),
            enabled,
            min,
            max: None,
        }
    }

    fn plan() -> QueryPlan {
        QueryPlan {
            league: "Standard".into(),
            base_type: Some("Soldier Cuirass".into()),
            category: None,
            name: None,
            rarity: Some(Rarity::Rare),
            item_level_min: Some(80),
            quality_min: None,
            gem_level_min: None,
            sockets_min: None,
            corrupted: None,
            filters: vec![
                filter("pseudo.pseudo_total_life", true, Some(67.5)),
                filter("explicit.stat_a", true, Some(7.2000000001)),
                filter("explicit.stat_b", false, None),
            ],
            count_min: Some(2),
            listing_status: "online".into(),
        }
    }

    #[test]
    fn unchanged_edits_reproduce_the_plan_exactly() {
        let base = plan();
        let edits = edits_from_plan(&base);
        assert_eq!(edits.filters[1].min_text, "7.2");
        assert_eq!(edits.item_level_text, "80");
        assert_eq!(apply_edits(&base, &edits), Ok(base));
    }

    #[test]
    fn edits_are_applied() {
        let base = plan();
        let mut e = edits_from_plan(&base);
        e.filters[0].min_text = "70".into();
        e.filters[1].enabled = false;
        e.filters[2].enabled = true;
        e.filters[2].min_text = "+12%".into();
        e.item_level_text = "".into();
        e.corrupted = Some(false);
        e.listing_status = ListingStatus::Securable;
        let out = apply_edits(&base, &e).expect("valid edits");
        assert_eq!(out.filters[0].min, Some(70.0));
        assert!(!out.filters[1].enabled);
        assert_eq!(out.filters[1].min, Some(7.2000000001));
        assert!(out.filters[2].enabled);
        assert_eq!(out.filters[2].min, Some(12.0));
        assert_eq!(out.item_level_min, None);
        assert_eq!(out.corrupted, Some(false));
        assert_eq!(out.listing_status, "securable");
        assert_eq!(out.count_min, Some(2));
        // Untouched fields survive.
        assert_eq!(out.base_type, base.base_type);
        assert_eq!(out.league, base.league);
    }

    #[test]
    fn clearing_a_min_removes_it() {
        let base = plan();
        let mut e = edits_from_plan(&base);
        e.filters[0].min_text = " ".into();
        let out = apply_edits(&base, &e).expect("valid");
        assert_eq!(out.filters[0].min, None);
    }

    #[test]
    fn count_min_is_clamped_to_enabled_filters() {
        let base = plan();
        let mut e = edits_from_plan(&base);
        e.filters[0].enabled = false;
        assert_eq!(apply_edits(&base, &e).map(|p| p.count_min), Ok(Some(1)));
        e.filters[1].enabled = false;
        assert_eq!(apply_edits(&base, &e).map(|p| p.count_min), Ok(Some(0)));
        let mut and_plan = plan();
        and_plan.count_min = None;
        let e = edits_from_plan(&and_plan);
        assert_eq!(apply_edits(&and_plan, &e).map(|p| p.count_min), Ok(None));
    }

    #[test]
    fn invalid_edits_are_reported() {
        let base = plan();
        let mut e = edits_from_plan(&base);
        e.filters[0].min_text = "lots".into();
        e.filters[2].min_text = "x".into();
        assert_eq!(
            apply_edits(&base, &e),
            Err(EditError::InvalidMin(vec![0, 2]))
        );
        let mut e = edits_from_plan(&base);
        e.item_level_text = "eighty".into();
        assert_eq!(apply_edits(&base, &e), Err(EditError::InvalidItemLevel));
        let mut e = edits_from_plan(&base);
        e.filters.pop();
        assert_eq!(apply_edits(&base, &e), Err(EditError::FilterCountMismatch));
    }

    #[test]
    fn value_tiers() {
        let p = |a: f64, c: &str| Price { amount: a, currency: c.into() };
        assert_eq!(value_tier(None), None);
        assert_eq!(value_tier(Some(&p(0.0, "exalted"))), None);
        assert_eq!(value_tier(Some(&p(f64::NAN, "exalted"))), None);
        assert_eq!(value_tier(Some(&p(0.5, "exalted"))), Some("tier-trash"));
        assert_eq!(value_tier(Some(&p(1.0, "exalted"))), Some("tier-common"));
        assert_eq!(value_tier(Some(&p(12.0, "exalted"))), Some("tier-valuable"));
        assert_eq!(value_tier(Some(&p(150.0, "exalted"))), Some("tier-jackpot"));
        assert_eq!(value_tier(Some(&p(1.0, "divine"))), Some("tier-jackpot"));
        assert_eq!(value_tier(Some(&p(0.5, "divine"))), Some("tier-valuable"));
        assert_eq!(value_tier(Some(&p(1.0, "mirror"))), Some("tier-jackpot"));
        assert_eq!(value_tier(Some(&p(3.0, "regal"))), Some("tier-common"));
        for t in ["tier-jackpot", "tier-valuable", "tier-common", "tier-trash"] {
            assert!(TIER_CLASSES.contains(&t));
        }
    }

    #[test]
    fn item_tag_list() {
        let mut item = crate::parser::parse("Item Class: Rings\nRarity: Rare\nX\nRuby Ring\n").unwrap_or_else(|_| {
            panic!("fixture parse failed")
        });
        item.item_level = Some(82);
        item.quality = Some(0);
        item.corrupted = true;
        item.mirrored = false;
        item.unidentified = false;
        item.sanctified = false;
        item.gem_level = None;
        item.map_tier = None;
        item.stack_size = None;
        assert_eq!(
            item_tags(&item),
            vec![("Item Level 82".to_string(), "tag"), ("Corrupted".to_string(), "tag-corrupted")]
        );
        item.corrupted = false;
        item.quality = Some(20);
        item.stack_size = Some((3, 20));
        let t: Vec<String> = item_tags(&item).into_iter().map(|(s, _)| s).collect();
        assert_eq!(t, vec!["Item Level 82", "Quality +20%", "Stack 3/20"]);
    }
}
