//! Display-independent UI logic: price/age formatting, ISO-8601 parsing, overlay placement
//! math and details-view plan editing. Nothing here touches GTK, so it is unit-tested
//! without a display.

use std::time::{Duration, Instant};

use crate::desktop::backend::Capabilities;
use crate::model::{
    Confidence, ConfidenceLevel, ErrorKind, Item, Listing, MiscFlags, Note, OnlineState, Price, PriceResult,
    PriceSource, QueryPlan, Rarity, StatFilter, Trend,
};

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
/// Typical height of a compact result card, logical px. A loading card picks the side of
/// the cursor where a result of this height fits, so the card doesn't jump when it grows.
pub const EXPECTED_RESULT_H: i32 = 384;
/// Filter list height cap in details mode, logical px.
pub const FILTER_LIST_MAX_H: i32 = 320;
/// The filter list is never shrunk below this to fit a small monitor.
pub const FILTER_LIST_MIN_H: i32 = 120;
/// Space kept free above and below a details card that is shrunk to fit the monitor.
pub const SCREEN_MARGIN: i32 = 8;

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

/// Full display name for a trade currency id ("exalted" → "Exalted Orb"). Unknown ids fall
/// back to the short name.
pub fn currency_name(id: &str) -> &str {
    match id {
        "exalted" => "Exalted Orb",
        "divine" => "Divine Orb",
        "chaos" => "Chaos Orb",
        "regal" => "Regal Orb",
        "alch" => "Orb of Alchemy",
        "annul" => "Orb of Annulment",
        "vaal" => "Vaal Orb",
        "mirror" => "Mirror of Kalandra",
        "chance" => "Orb of Chance",
        "aug" => "Orb of Augmentation",
        "transmute" => "Orb of Transmutation",
        "wisdom" => "Scroll of Wisdom",
        "artificers" => "Artificer's Orb",
        "gcp" => "Gemcutter's Prism",
        "bauble" => "Glassblower's Bauble",
        "fracturing-orb" => "Fracturing Orb",
        other => currency_short(other),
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
    format!("{} {}", format_amount(p.amount), currency_short(&p.currency))
}

/// Big estimate text: "~12 ex".
pub fn format_estimate(p: &Price) -> String {
    format!("~{}", format_price(p))
}

/// Range text: "9–15 ex" for one currency, "9 ex – 1.2 div" across currencies. None when
/// either end is missing or both ends format identically (the line would only repeat the
/// estimate).
pub fn format_range(low: Option<&Price>, high: Option<&Price>) -> Option<String> {
    let (low, high) = (low?, high?);
    if low.currency == high.currency {
        let (a, b) = (format_amount(low.amount), format_amount(high.amount));
        if a == b { None } else { Some(format!("{a}–{b} {}", currency_short(&low.currency))) }
    } else {
        Some(format!("{} – {}", format_price(low), format_price(high)))
    }
}

/// "24 listed". None when the source does not report a total.
pub fn format_listed(total: Option<u32>) -> Option<String> {
    total.map(|n| format!("{n} listed"))
}

/// A listing the estimate ignored as a suspiciously cheap outlier: its normalized price is
/// below the range low (the estimate drops only the cheapest listings, and the range starts
/// at the cheapest one it kept). Listings in another currency are not comparable.
pub fn is_outlier(listing: &Listing, low: Option<&Price>) -> bool {
    match (listing.normalized.as_ref(), low) {
        (Some(n), Some(low)) => n.currency == low.currency && n.amount < low.amount,
        _ => false,
    }
}

/// Human name of a price source.
pub fn source_name(source: PriceSource) -> &'static str {
    match source {
        PriceSource::Ninja => "poe.ninja",
        PriceSource::Trade => "trade",
        PriceSource::Exchange => "exchange",
    }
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

/// "The text" for a lowercase note or error message shown on its own line. The site name
/// "poe.ninja" keeps its lowercase spelling.
pub fn capitalize(text: &str) -> String {
    if text.starts_with("poe.ninja") {
        return text.to_string();
    }
    let mut chars = text.chars();
    match chars.next() {
        Some(c) => c.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// Text and CSS class of the confidence chip. None for high confidence: nothing to flag.
pub fn confidence_chip(c: &Confidence) -> Option<(&'static str, &'static str)> {
    match c.level {
        ConfidenceLevel::High => None,
        ConfidenceLevel::Medium => Some(("Medium confidence", "chip-soft")),
        ConfidenceLevel::Low => Some(("Low confidence", "chip-warn")),
    }
}

/// Tooltip listing the reasons a confidence is not high, one per line.
pub fn confidence_reasons(c: &Confidence) -> Option<String> {
    let lines: Vec<String> = c.reasons.iter().map(|n| capitalize(&n.to_string())).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// The note saying the search was widened, if it was.
pub fn widened_note(result: &PriceResult) -> Option<&Note> {
    result.notes.iter().find(|n| matches!(n, Note::Widened { .. }))
}

/// Meta chip: "24 listed · trade", "poe.ninja".
pub fn meta_text(result: &PriceResult) -> String {
    let mut parts: Vec<String> = Vec::new();
    if let Some(listed) = format_listed(result.total_listed) {
        parts.push(listed);
    }
    parts.push(source_name(result.source).to_string());
    parts.join(" · ")
}

/// Tooltip of the meta chip: the poe.ninja overview the price came from.
pub fn meta_tooltip(result: &PriceResult) -> Option<String> {
    result.notes.iter().find(|n| matches!(n, Note::NinjaSource { .. })).map(|n| capitalize(&n.to_string()))
}

/// A note worth a line on the compact card. The others are covered by a chip (widened,
/// confidence, source) or the listing rows, and only show in the details view.
pub fn is_important_note(note: &Note) -> bool {
    match note {
        Note::LeagueFallback { .. }
        | Note::Unrecognised(_)
        | Note::SearchFailed { .. }
        | Note::WideningFailed { .. }
        | Note::FetchFailed { .. }
        | Note::NoRates { .. }
        | Note::PartialRates(_)
        | Note::RatesFromLeague { .. }
        | Note::Stale { .. }
        | Note::Other(_) => true,
        Note::Widened { .. }
        | Note::OutliersDropped(_)
        | Note::FewListings(_)
        | Note::PartialMatch { .. }
        | Note::FewSellers(_)
        | Note::WideSpread
        | Note::LowVolume
        | Note::StackTotal { .. }
        | Note::NinjaSource { .. }
        | Note::NoNinjaPrice
        | Note::PerUnit
        | Note::Unpriced(_) => false,
    }
}

/// Text of a note on the card. Unrecognised mods are only counted here; the details view
/// lists them.
pub fn note_text(note: &Note) -> String {
    match note {
        Note::Unrecognised(lines) => match lines.len() {
            1 => "1 mod not recognised".to_string(),
            n => format!("{n} mods not recognised"),
        },
        other => capitalize(&other.to_string()),
    }
}

/// The price of the whole stack, when the result has one: (stack size, total).
pub fn stack_total(result: &PriceResult) -> Option<(u32, &Price)> {
    result.notes.iter().find_map(|n| match n {
        Note::StackTotal { n, price } => Some((*n, price)),
        _ => None,
    })
}

/// "+259% 7d" for a trend: the change over its data points, one point per day.
pub fn trend_text(trend: &Trend) -> Option<String> {
    if !trend.change_pct.is_finite() {
        return None;
    }
    let pct = trend.change_pct.round();
    let sign = if pct > 0.0 { "+" } else { "" };
    let pct = if pct == 0.0 { 0.0 } else { pct };
    Some(format!("{sign}{pct:.0}% {}d", trend.points.len()))
}

/// CSS class colouring a trend: rising, falling or flat.
pub fn trend_class(trend: &Trend) -> &'static str {
    let pct = trend.change_pct.round();
    if pct > 0.0 {
        "trend-up"
    } else if pct < 0.0 {
        "trend-down"
    } else {
        "trend-flat"
    }
}

/// "41385 ex traded" for a trend with a known volume. The volume is the traded value in
/// `currency`, the currency of the estimate.
pub fn volume_text(trend: &Trend, currency: &str) -> Option<String> {
    let v = trend.volume.filter(|v| v.is_finite() && *v >= 0.0)?;
    Some(format!("{} traded", format_price(&Price { amount: v, currency: currency.to_string() })))
}

/// Trend points scaled into a `w` × `h` box (y grows downwards), skipping missing points.
/// Empty when fewer than two points are known.
pub fn sparkline_points(points: &[Option<f64>], w: f64, h: f64) -> Vec<(f64, f64)> {
    let known: Vec<(usize, f64)> =
        points.iter().enumerate().filter_map(|(i, p)| p.filter(|v| v.is_finite()).map(|v| (i, v))).collect();
    if known.len() < 2 || points.len() < 2 {
        return Vec::new();
    }
    let lo = known.iter().map(|(_, v)| *v).fold(f64::INFINITY, f64::min);
    let hi = known.iter().map(|(_, v)| *v).fold(f64::NEG_INFINITY, f64::max);
    let span = hi - lo;
    let step = w / (points.len() - 1) as f64;
    known
        .into_iter()
        .map(|(i, v)| {
            let y = if span > 0.0 { h - (v - lo) / span * h } else { h / 2.0 };
            (i as f64 * step, y)
        })
        .collect()
}

/// Seller status dot class and tooltip for a listing; None when the listing doesn't say.
pub fn seller_status(listing: &Listing) -> Option<(&'static str, &'static str)> {
    Some(match listing.seller_online? {
        OnlineState::Online => ("seller-online", "Seller online"),
        OnlineState::Afk => ("seller-afk", "Seller away"),
        OnlineState::Offline => ("seller-offline", "Seller offline"),
    })
}

// ---------------------------------------------------------------------------------------------
// Errors and hints
// ---------------------------------------------------------------------------------------------

/// Title and muted second line of an error card. A rate limit with a known wait shows only
/// its title (the countdown says the rest); without a detail the message becomes the second
/// line, unless the error has no category of its own.
pub fn error_lines(
    kind: ErrorKind,
    message: &str,
    detail: Option<&str>,
    retry_after_s: Option<u64>,
) -> (String, Option<String>) {
    if kind == ErrorKind::RateLimited && retry_after_s.is_some_and(|s| s > 0) {
        return (kind.to_string(), None);
    }
    let title = kind.to_string();
    let second = detail.unwrap_or(message).trim();
    if kind == ErrorKind::Other && detail.is_none() {
        return (capitalize(second), None);
    }
    if second.is_empty() || second.eq_ignore_ascii_case(&title) {
        (title, None)
    } else {
        (title, Some(capitalize(second)))
    }
}

/// An error that can go away by itself, so the card offers to run the check again.
pub fn is_retryable(kind: ErrorKind) -> bool {
    matches!(
        kind,
        ErrorKind::RateLimited
            | ErrorKind::Maintenance
            | ErrorKind::Timeout
            | ErrorKind::Network
            | ErrorKind::NotReady
    )
}

/// Label of a button that is locked by the rate limit: "Search (12 s)".
pub fn locked_label(label: &str, remaining_s: u64) -> String {
    if remaining_s == 0 { label.to_string() } else { format!("{label} ({remaining_s} s)") }
}

/// Key hints under a card, for what the backend can do: modal keys work right away,
/// otherwise the card needs the keyboard first. `has_plan`: Enter can open the details.
pub fn key_hints(caps: &Capabilities, details: bool, has_plan: bool) -> &'static str {
    if details {
        "Ctrl+Enter search · Esc close"
    } else if caps.modal_keys && has_plan {
        "Enter details · Esc close"
    } else if caps.modal_keys {
        "Esc close"
    } else {
        "Click card, then Esc to close"
    }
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

/// "CTRL ALT, D" -> "Ctrl+Alt+D" for display. A value not in "MODS, KEY" form is shown as is.
pub fn format_hotkey(hotkey: &str) -> String {
    let Some((mods, key)) = hotkey.split_once(',') else {
        return hotkey.trim().to_string();
    };
    let key = key.trim();
    let word = |w: &str| match w.to_ascii_uppercase().as_str() {
        "CTRL" | "CONTROL" => "Ctrl".to_string(),
        "ALT" | "MOD1" => "Alt".to_string(),
        "SHIFT" => "Shift".to_string(),
        "SUPER" | "WIN" | "LOGO" | "MOD4" => "Super".to_string(),
        _ => w.to_string(),
    };
    let key = if key.chars().count() == 1 { key.to_uppercase() } else { key.to_string() };
    mods.split_whitespace().map(word).chain(std::iter::once(key)).collect::<Vec<_>>().join("+")
}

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

/// Place one axis: after the cursor + offset, or before it if that would overflow (or when
/// `force` says so), then clamped inside `[0, extent - size]`. `extent <= 0` means unknown:
/// no flip, only `>= 0`.
fn place_axis(cursor: i32, size: i32, extent: i32, force: Option<bool>) -> (i32, bool) {
    let (cursor, size, extent) = (i64::from(cursor), i64::from(size.max(0)), i64::from(extent));
    let offset = i64::from(CURSOR_OFFSET);
    let after = cursor + offset;
    let flipped = force.unwrap_or(extent > 0 && after + size > extent);
    let pos = if flipped { cursor - offset - size } else { after };
    let max = if extent > 0 { (extent - size).max(0) } else { i64::MAX };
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
    place_card_on(cursor_x, cursor_y, card_w, card_h, monitor_w, monitor_h, None)
}

/// [`place_card`] with the vertical side fixed: `flip_y = Some(true)` puts the card above
/// the cursor, `Some(false)` below it (still clamped inside the monitor), `None` chooses.
pub fn place_card_on(
    cursor_x: i32,
    cursor_y: i32,
    card_w: i32,
    card_h: i32,
    monitor_w: i32,
    monitor_h: i32,
    flip_y: Option<bool>,
) -> Placement {
    let (left, flipped_x) = place_axis(cursor_x, card_w, monitor_w, None);
    let (top, flipped_y) = place_axis(cursor_y, card_h, monitor_h, flip_y);
    Placement { left, top, flipped_x, flipped_y }
}

/// Vertical side for a new showing: true = above the cursor. A loading card (`grows`)
/// decides for [`EXPECTED_RESULT_H`] so the result that replaces it stays on the same side.
pub fn choose_flip_y(cursor_y: i32, card_h: i32, monitor_h: i32, grows: bool) -> bool {
    let h = if grows { card_h.max(EXPECTED_RESULT_H) } else { card_h };
    place_axis(cursor_y, h, monitor_h, None).1
}

/// Filter list height cap so a details card fits on the monitor. `current_max` is the cap
/// the card was measured with (natural height `card_h`, filter list using `list_h`). The
/// list loses the overflow, down to [`FILTER_LIST_MIN_H`]; `monitor_h <= 0` = unknown.
pub fn filter_list_max_height(current_max: i32, card_h: i32, list_h: i32, monitor_h: i32) -> i32 {
    if monitor_h <= 0 {
        return current_max;
    }
    let over = card_h - (monitor_h - 2 * SCREEN_MARGIN);
    if over <= 0 {
        return current_max;
    }
    (current_max.min(list_h) - over).max(FILTER_LIST_MIN_H)
}

// ---------------------------------------------------------------------------------------------
// Overlay showings
// ---------------------------------------------------------------------------------------------

/// After the user closes a card that was still waiting for its price, an Error arriving
/// within this long is taken as that check's late answer (the core cancels pricing as soon
/// as it handles `Closed`, so real late answers arrive within milliseconds).
pub const LATE_EVENT_GRACE: Duration = Duration::from_secs(2);

/// Which events the overlay shows after the user closed the card.
///
/// A Result for a closed card only updates it (ShowDetails can reopen it). An Error is
/// hidden only when it is the late answer of a check the user closed while it was still
/// loading; any other Error (Hyprland IPC failure, price data unavailable, ...) is a new
/// message and is shown.
#[derive(Debug, Default)]
pub struct Showing {
    seq: u64,
    dismissed: bool,
    /// Set when the card was closed while its price was pending.
    closed_pending_at: Option<Instant>,
}

impl Showing {
    /// A new showing (`Loading`/`Toast`) with the core's number.
    pub fn start(&mut self, seq: u64) {
        self.seq = seq;
        self.reopen();
    }

    /// The current card is shown again (ShowDetails).
    pub fn reopen(&mut self) {
        self.dismissed = false;
        self.closed_pending_at = None;
    }

    /// Number of the last showing, sent back in `Closed`.
    pub fn seq(&self) -> u64 {
        self.seq
    }

    pub fn is_dismissed(&self) -> bool {
        self.dismissed
    }

    /// The card was closed; `pending` = a price or search was still outstanding. Repeated
    /// closes keep the first one's state.
    pub fn close(&mut self, pending: bool, now: Instant) {
        if self.dismissed {
            return;
        }
        self.dismissed = true;
        self.closed_pending_at = pending.then_some(now);
    }

    /// A Result arrived: true = show the card.
    pub fn accept_result(&mut self) -> bool {
        self.closed_pending_at = None;
        !self.dismissed
    }

    /// An Error arrived: true = show the card (and it is no longer dismissed).
    pub fn accept_error(&mut self, now: Instant) -> bool {
        if !self.dismissed {
            return true;
        }
        let late = self
            .closed_pending_at
            .take()
            .is_some_and(|t| now.saturating_duration_since(t) <= LATE_EVENT_GRACE);
        if late {
            return false;
        }
        self.dismissed = false;
        true
    }
}

// ---------------------------------------------------------------------------------------------
// Plan editing (details view)
// ---------------------------------------------------------------------------------------------

/// Trade listing status choices in the details view, narrowest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListingStatus {
    Securable,
    Available,
    Online,
    OnlineLeague,
    Any,
}

impl ListingStatus {
    pub const ALL: [ListingStatus; 5] =
        [Self::Securable, Self::Available, Self::Online, Self::OnlineLeague, Self::Any];

    /// Plan string → choice. Unknown strings map to `Online` (the config default).
    pub fn from_plan(s: &str) -> Self {
        match s {
            "securable" => Self::Securable,
            "available" => Self::Available,
            "onlineleague" => Self::OnlineLeague,
            "any" => Self::Any,
            _ => Self::Online,
        }
    }

    pub fn as_plan_str(self) -> &'static str {
        match self {
            Self::Securable => "securable",
            Self::Available => "available",
            Self::Online => "online",
            Self::OnlineLeague => "onlineleague",
            Self::Any => "any",
        }
    }

    /// Short button label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Securable => "Instant",
            Self::Available => "Available",
            Self::Online => "Online",
            Self::OnlineLeague => "In league",
            Self::Any => "Any",
        }
    }

    /// The trade site's name for the option, shown as the button tooltip.
    pub fn description(self) -> &'static str {
        match self {
            Self::Securable => "Instant Buyout",
            Self::Available => "Instant Buyout and In Person",
            Self::Online => "In Person (Online)",
            Self::OnlineLeague => "In Person (Online in League)",
            Self::Any => "Any",
        }
    }
}

/// Yes/no/any filter choices (corrupted and the other item states).
pub const TRI_STATE_CHOICES: [(Option<bool>, &str); 3] =
    [(None, "Any"), (Some(true), "Yes"), (Some(false), "No")];

/// An item state the details view can filter on.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ItemState {
    Sanctified,
    Mirrored,
    TwiceCorrupted,
    Fractured,
    Cultivated,
}

impl ItemState {
    pub const ALL: [ItemState; 5] =
        [Self::Sanctified, Self::Mirrored, Self::TwiceCorrupted, Self::Fractured, Self::Cultivated];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sanctified => "Sanctified",
            Self::Mirrored => "Mirrored",
            Self::TwiceCorrupted => "Twice corrupted",
            Self::Fractured => "Fractured",
            Self::Cultivated => "Cultivated",
        }
    }

    pub fn get(self, misc: &MiscFlags) -> Option<bool> {
        match self {
            Self::Sanctified => misc.sanctified,
            Self::Mirrored => misc.mirrored,
            Self::TwiceCorrupted => misc.twice_corrupted,
            Self::Fractured => misc.fractured,
            Self::Cultivated => misc.mutated,
        }
    }

    pub fn set(self, misc: &mut MiscFlags, value: Option<bool>) {
        let slot = match self {
            Self::Sanctified => &mut misc.sanctified,
            Self::Mirrored => &mut misc.mirrored,
            Self::TwiceCorrupted => &mut misc.twice_corrupted,
            Self::Fractured => &mut misc.fractured,
            Self::Cultivated => &mut misc.mutated,
        };
        *slot = value;
    }

    fn on_item(self, item: &Item) -> bool {
        match self {
            Self::Sanctified => item.sanctified,
            Self::Mirrored => item.mirrored,
            Self::TwiceCorrupted => item.twice_corrupted,
            Self::Fractured => item.fractured,
            Self::Cultivated => item.cultivated,
        }
    }
}

/// Item states the editor offers: the ones the item has or the plan already filters on.
pub fn offered_states(item: &Item, plan: &QueryPlan) -> Vec<ItemState> {
    ItemState::ALL.into_iter().filter(|s| s.on_item(item) || s.get(&plan.misc).is_some()).collect()
}

/// A whole-number requirement of the plan the editor can change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    ItemLevel,
    GemLevel,
    Quality,
    Sockets,
    GemSockets,
    UnidentifiedTier,
}

impl Level {
    pub const ALL: [Level; 6] = [
        Self::ItemLevel,
        Self::GemLevel,
        Self::Quality,
        Self::Sockets,
        Self::GemSockets,
        Self::UnidentifiedTier,
    ];

    /// Caption in the editor ("Gem level"); the entry is a minimum.
    pub fn label(self) -> &'static str {
        match self {
            Self::ItemLevel => "Item level",
            Self::GemLevel => "Gem level",
            Self::Quality => "Quality",
            Self::Sockets => "Sockets",
            Self::GemSockets => "Gem sockets",
            Self::UnidentifiedTier => "Unidentified tier",
        }
    }

    pub fn get(self, plan: &QueryPlan) -> Option<u32> {
        match self {
            Self::ItemLevel => plan.item_level_min,
            Self::GemLevel => plan.gem_level_min,
            Self::Quality => plan.quality_min,
            Self::Sockets => plan.sockets_min,
            Self::GemSockets => plan.gem_sockets_min,
            Self::UnidentifiedTier => plan.unidentified_tier_min,
        }
    }

    fn set(self, plan: &mut QueryPlan, value: Option<u32>) {
        let slot = match self {
            Self::ItemLevel => &mut plan.item_level_min,
            Self::GemLevel => &mut plan.gem_level_min,
            Self::Quality => &mut plan.quality_min,
            Self::Sockets => &mut plan.sockets_min,
            Self::GemSockets => &mut plan.gem_sockets_min,
            Self::UnidentifiedTier => &mut plan.unidentified_tier_min,
        };
        *slot = value;
    }
}

/// Level rows the editor shows: the ones the plan sets. Item level is also offered when the
/// item has one, so a floor the planner left out can be added.
pub fn offered_levels(item: &Item, plan: &QueryPlan) -> Vec<Level> {
    Level::ALL
        .into_iter()
        .filter(|l| {
            l.get(plan).is_some() || (*l == Level::ItemLevel && item.item_level.is_some() && is_gear(plan))
        })
        .collect()
}

/// A plan that searches equipment-like items (rarity normal to rare), where item level matters.
fn is_gear(plan: &QueryPlan) -> bool {
    matches!(plan.rarity, Some(Rarity::Normal | Rarity::Magic | Rarity::Rare))
}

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
    // "1,000" and "1,000.5" use commas as thousands separators; "12,5" uses one as the
    // decimal point.
    let t = match t.matches(',').count() {
        0 => t.to_string(),
        1 if !t.contains('.') => {
            let after = t.split(',').nth(1).unwrap_or_default();
            if after.len() == 3 && after.bytes().all(|b| b.is_ascii_digit()) {
                t.replace(',', "")
            } else {
                t.replace(',', ".")
            }
        }
        _ => t.replace(',', ""),
    };
    match t.parse::<f64>() {
        Ok(v) if v.is_finite() => Ok(Some(v)),
        _ => Err(InvalidNumber),
    }
}

/// Parse a level entry: blank → Ok(None), otherwise a non-negative integer.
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
    pub max_text: String,
}

impl FilterEdit {
    fn from_filter(f: &StatFilter) -> FilterEdit {
        FilterEdit { enabled: f.enabled, min_text: format_min(f.min), max_text: format_min(f.max) }
    }
}

/// Everything the details view lets the user change.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanEdits {
    /// One per `plan.filters` entry, same order.
    pub filters: Vec<FilterEdit>,
    /// One per `plan.map` entry, same order.
    pub map: Vec<FilterEdit>,
    /// Entry text per level; levels not listed keep the plan's value.
    pub levels: Vec<(Level, String)>,
    pub item_level_enabled: bool,
    /// Base type searched for unless `any_base` is set.
    pub base_type: Option<String>,
    /// Search any item of the category instead of the base type (see [`base_choice`]).
    pub any_base: bool,
    pub corrupted: Option<bool>,
    pub misc: MiscFlags,
    pub collapse: bool,
    pub listing_status: ListingStatus,
    /// Minimum number of checked mods that must match, as chosen by the user. None = the
    /// automatic rule (see [`effective_count`]).
    pub count_override: Option<u32>,
}

/// An editor field holding text that is not a number.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Field {
    Min(usize),
    Max(usize),
    MapMin(usize),
    MapMax(usize),
    Level(Level),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditError {
    /// Entries that are not numbers.
    Invalid(Vec<Field>),
    /// Widget rows and plan filters got out of sync (should not happen).
    FilterCountMismatch,
}

impl std::fmt::Display for EditError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            EditError::Invalid(fields) => match fields.as_slice() {
                [Field::Level(l)] => write!(f, "{} must be a whole number (or blank)", l.label()),
                fields if fields.iter().all(|x| matches!(x, Field::Level(_))) => {
                    write!(f, "Levels must be whole numbers (or blank)")
                }
                _ => write!(f, "Min and max values must be numbers (or blank)"),
            },
            EditError::FilterCountMismatch => {
                write!(f, "Filter list is out of date, reopen details")
            }
        }
    }
}

/// Initial edit state for a plan (what the widgets show before the user changes anything).
pub fn edits_from_plan(plan: &QueryPlan) -> PlanEdits {
    PlanEdits {
        filters: plan.filters.iter().map(FilterEdit::from_filter).collect(),
        map: plan.map.iter().map(FilterEdit::from_filter).collect(),
        levels: Level::ALL.into_iter().filter_map(|l| l.get(plan).map(|v| (l, v.to_string()))).collect(),
        item_level_enabled: plan.item_level_enabled,
        base_type: plan.base_type.clone(),
        any_base: false,
        corrupted: plan.corrupted,
        misc: plan.misc.clone(),
        collapse: plan.collapse,
        listing_status: ListingStatus::from_plan(&plan.listing_status),
        count_override: None,
    }
}

/// The "Base: X / Any <category>" switch of the details view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BaseChoice {
    /// Base type searched in "base" mode.
    pub base: String,
    /// Label of the other mode, e.g. "Any Body Armour".
    pub any_label: String,
    /// The plan searches the category, not the base type.
    pub any: bool,
}

/// Base switch for a plan, when there is a choice: not for a named (unique) search, and only
/// with a category the base belongs to. A plan already widened to the category offers the
/// item's own base back.
pub fn base_choice(plan: &QueryPlan, item: &Item) -> Option<BaseChoice> {
    if plan.name.is_some() {
        return None;
    }
    let category = match plan.base_type {
        Some(_) => plan.alt_category.as_deref().or(plan.category.as_deref())?,
        None => plan.category.as_deref()?,
    };
    let any_label = format!("Any {}", category_name(category)?);
    let base = plan.base_type.clone().or_else(|| Some(item.base_type.clone()).filter(|b| !b.is_empty()))?;
    Some(BaseChoice { base, any_label, any: plan.base_type.is_none() })
}

/// Number of checked mod filters in `edits` (DPS/defence rows are always required and are
/// not part of the count group).
pub fn enabled_count(base: &QueryPlan, edits: &PlanEdits) -> u32 {
    let n = base.filters.iter().zip(&edits.filters).filter(|(f, e)| e.enabled && !f.is_property()).count();
    u32::try_from(n).unwrap_or(u32::MAX)
}

/// The count group the search will use for these edits: Some(n) = at least n of the checked
/// filters must match, None = all of them. A user choice wins; otherwise the plan's own
/// count while the checked set is unchanged, and the planner's rule for any other set (so a
/// newly checked mod doesn't silently become optional under an old "2 of 3").
pub fn effective_count(base: &QueryPlan, edits: &PlanEdits) -> Option<u32> {
    let enabled = enabled_count(base, edits);
    let count = match edits.count_override {
        Some(n) => Some(n.max(1)),
        None => {
            let same_set = base.filters.len() == edits.filters.len()
                && base
                    .filters
                    .iter()
                    .zip(&edits.filters)
                    .all(|(f, e)| f.enabled == e.enabled || f.is_property());
            if same_set {
                // Exactly the plan's own group (a no-op search reproduces the plan).
                return base.count_min.map(|n| n.min(enabled));
            }
            let filters: Vec<StatFilter> = base
                .filters
                .iter()
                .zip(&edits.filters)
                .map(|(f, e)| StatFilter { enabled: e.enabled, ..f.clone() })
                .collect();
            crate::pricing::query::default_count(&filters)
        }
    };
    count.filter(|n| *n < enabled)
}

/// Editor line describing the count rule for `enabled` checked mods.
pub fn count_rule_text(count: Option<u32>, enabled: u32) -> String {
    match (count, enabled) {
        (_, 0) => "No mods checked".to_string(),
        (_, 1) => "The checked mod must match".to_string(),
        (Some(n), m) if n < m => format!("At least {n} of {m} checked mods must match"),
        (_, m) => format!("All {m} checked mods must match"),
    }
}

/// Apply one row's edits. An entry left unchanged keeps the exact original value (the entry
/// shows a rounded one).
fn apply_filter(f: &mut StatFilter, e: &FilterEdit, bad: &mut Vec<Field>, min: Field, max: Field) {
    f.enabled = e.enabled;
    for (text, slot, field) in [(&e.min_text, &mut f.min, min), (&e.max_text, &mut f.max, max)] {
        if text.trim() == format_min(*slot) {
            continue;
        }
        match parse_min(text) {
            Ok(v) => *slot = v,
            Err(InvalidNumber) => bad.push(field),
        }
    }
}

/// Apply the details-view edits to `base` and return the plan to search with.
///
/// Unchanged edits return `base` exactly; any change marks the plan `edited`. `count_min`
/// comes from [`effective_count`].
pub fn apply_edits(base: &QueryPlan, edits: &PlanEdits) -> Result<QueryPlan, EditError> {
    if edits.filters.len() != base.filters.len() || edits.map.len() != base.map.len() {
        return Err(EditError::FilterCountMismatch);
    }
    let mut plan = base.clone();
    let mut bad = Vec::new();
    for (i, (f, e)) in plan.filters.iter_mut().zip(&edits.filters).enumerate() {
        apply_filter(f, e, &mut bad, Field::Min(i), Field::Max(i));
    }
    for (i, (f, e)) in plan.map.iter_mut().zip(&edits.map).enumerate() {
        apply_filter(f, e, &mut bad, Field::MapMin(i), Field::MapMax(i));
    }
    for (level, text) in &edits.levels {
        match parse_level(text) {
            Ok(v) => level.set(&mut plan, v),
            Err(InvalidNumber) => bad.push(Field::Level(*level)),
        }
    }
    if !bad.is_empty() {
        return Err(EditError::Invalid(bad));
    }
    plan.item_level_enabled = edits.item_level_enabled;
    if edits.any_base {
        if base.base_type.is_some()
            && let Some(category) = base.alt_category.clone().or_else(|| base.category.clone())
        {
            plan.base_type = None;
            plan.category = Some(category);
        }
    } else {
        plan.base_type.clone_from(&edits.base_type);
    }
    plan.corrupted = edits.corrupted;
    plan.misc = edits.misc.clone();
    plan.collapse = edits.collapse;
    plan.listing_status = edits.listing_status.as_plan_str().to_string();
    plan.count_min = effective_count(base, edits);
    if plan != *base {
        plan.edited = true;
    }
    Ok(plan)
}

/// The editor shows filters the shown result was not searched with (or invalid entries).
pub fn is_dirty(base: &QueryPlan, edits: &PlanEdits) -> bool {
    apply_edits(base, edits).map_or(true, |plan| plan != *base)
}

/// Pill naming where a filtered stat comes from; None for plain explicit mods and item
/// properties (DPS, defences), which need no label.
pub fn mod_source_tag(stat_id: &str) -> Option<&'static str> {
    let group = stat_id.split_once('.').map_or(stat_id, |(g, _)| g);
    Some(match group {
        "pseudo" => "total",
        "implicit" => "implicit",
        "enchant" => "enchant",
        "rune" => "rune",
        "fractured" => "fractured",
        "desecrated" => "desecrated",
        "crafted" => "crafted",
        "skill" => "skill",
        _ => return None,
    })
}

/// Best (lowest) advanced-copy tier among the item's mods matched to `stat_id`.
pub fn mod_tier(item: &Item, stat_id: &str) -> Option<u32> {
    item.mods.iter().filter(|m| m.stat_id.as_deref() == Some(stat_id)).filter_map(|m| m.tier).min()
}

/// Mod lines of the item that matched no trade stat.
pub fn unrecognised_mods(item: &Item) -> Vec<&str> {
    item.mods.iter().filter(|m| m.stat_id.is_none()).map(|m| m.text.as_str()).collect()
}

/// Trade site name of a category id (trade data `type_filters.category`), for the base
/// switch. None for ids not in the list.
pub fn category_name(id: &str) -> Option<&'static str> {
    CATEGORY_NAMES.iter().find(|(c, _)| *c == id).map(|(_, name)| *name)
}

const CATEGORY_NAMES: &[(&str, &str)] = &[
    ("weapon.unarmed", "Unarmed"),
    ("weapon.claw", "Claw"),
    ("weapon.dagger", "Dagger"),
    ("weapon.onesword", "One-Handed Sword"),
    ("weapon.oneaxe", "One-Handed Axe"),
    ("weapon.onemace", "One-Handed Mace"),
    ("weapon.spear", "Spear"),
    ("weapon.flail", "Flail"),
    ("weapon.twosword", "Two-Handed Sword"),
    ("weapon.twoaxe", "Two-Handed Axe"),
    ("weapon.twomace", "Two-Handed Mace"),
    ("weapon.warstaff", "Quarterstaff"),
    ("weapon.talisman", "Talisman"),
    ("weapon.bow", "Bow"),
    ("weapon.crossbow", "Crossbow"),
    ("weapon.wand", "Wand"),
    ("weapon.sceptre", "Sceptre"),
    ("weapon.staff", "Staff"),
    ("weapon.rod", "Fishing Rod"),
    ("weapon.trap", "Trap"),
    ("armour.helmet", "Helmet"),
    ("armour.chest", "Body Armour"),
    ("armour.gloves", "Gloves"),
    ("armour.boots", "Boots"),
    ("armour.quiver", "Quiver"),
    ("armour.shield", "Shield"),
    ("armour.focus", "Focus"),
    ("armour.buckler", "Buckler"),
    ("accessory.amulet", "Amulet"),
    ("accessory.belt", "Belt"),
    ("accessory.ring", "Ring"),
    ("jewel", "Jewel"),
    ("flask.life", "Life Flask"),
    ("flask.mana", "Mana Flask"),
    ("flask.charm", "Charm"),
    ("map.waystone", "Waystone"),
    ("map.tablet", "Tablet"),
    ("sanctum.relic", "Relic"),
];

// ---------------------------------------------------------------------------------------------
// Flair: value tiers and item tags
// ---------------------------------------------------------------------------------------------

/// Card classes for how valuable the estimate is (see style.css). They only pick a look,
/// never a number the user reads.
pub const TIER_CLASSES: [&str; 4] = ["tier-jackpot", "tier-valuable", "tier-common", "tier-trash"];

/// Value tier class for a price worth `value_in_exalted`. Without that value only an
/// estimate in exalted (or a mirror) can be placed; other currencies get the plain look.
pub fn value_tier(value_in_exalted: Option<f64>, estimate: Option<&Price>) -> Option<&'static str> {
    let p = estimate?;
    if p.currency == "mirror" && p.amount > 0.0 {
        return Some("tier-jackpot");
    }
    let ex = match value_in_exalted {
        Some(v) => v,
        None if p.currency == "exalted" => p.amount,
        None => return (p.amount.is_finite() && p.amount > 0.0).then_some("tier-common"),
    };
    if !ex.is_finite() || ex <= 0.0 {
        return None;
    }
    Some(if ex >= 100.0 {
        "tier-jackpot"
    } else if ex >= 10.0 {
        "tier-valuable"
    } else if ex < 1.0 {
        "tier-trash"
    } else {
        "tier-common"
    })
}

/// Value tier of a result: the whole stack counts when the card shows a stack total.
pub fn result_tier(result: &PriceResult) -> Option<&'static str> {
    match stack_total(result) {
        Some((n, total)) => value_tier(result.value_in_exalted.map(|v| v * f64::from(n)), Some(total)),
        None => value_tier(result.value_in_exalted, result.estimate.as_ref()),
    }
}

/// How high a unique's rolls are within their ranges, in percent: the mean position of
/// every ranged value (by magnitude, so "reduced" rolls count the same way). None for other
/// rarities and for uniques without advanced-copy ranges.
pub fn roll_quality(item: &Item) -> Option<u32> {
    if item.rarity != Rarity::Unique {
        return None;
    }
    let mut sum = 0.0;
    let mut n = 0u32;
    for m in &item.mods {
        for (v, range) in m.values.iter().zip(&m.ranges) {
            let Some((a, b)) = range else { continue };
            let (lo, hi) = if a.abs() <= b.abs() { (a.abs(), b.abs()) } else { (b.abs(), a.abs()) };
            if hi - lo <= f64::EPSILON {
                continue;
            }
            sum += ((v.abs() - lo) / (hi - lo)).clamp(0.0, 1.0);
            n += 1;
        }
    }
    // Rounded percent of a mean in [0, 1].
    (n > 0).then(|| (sum / f64::from(n) * 100.0).round() as u32)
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
    if let Some(r) = roll_quality(item) {
        v.push((format!("Rolls {r}%"), "tag-rolls"));
    }
    if item.foil {
        v.push(("Foil".into(), "tag-special"));
    }
    if item.cultivated {
        v.push(("Cultivated".into(), "tag-special"));
    }
    if item.fractured {
        v.push(("Fractured".into(), "tag-special"));
    }
    if item.mirrored {
        v.push(("Mirrored".into(), "tag-special"));
    }
    if item.sanctified {
        v.push(("Sanctified".into(), "tag-special"));
    }
    if item.twice_corrupted {
        v.push(("Twice corrupted".into(), "tag-corrupted"));
    } else if item.corrupted {
        v.push(("Corrupted".into(), "tag-corrupted"));
    }
    v
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Confidence, MiscFlags};

    fn p(amount: f64, currency: &str) -> Price {
        Price { amount, currency: currency.to_string() }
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
        // Both ends format the same: no range line (it would repeat the estimate).
        assert_eq!(format_range(Some(&p(9.0, "exalted")), Some(&p(9.001, "exalted"))), None);
        assert_eq!(format_range(Some(&p(1.0, "exalted")), Some(&p(1.0, "exalted"))), None);
        assert_eq!(format_range(Some(&p(0.996, "exalted")), Some(&p(1.004, "exalted"))), None);
        assert_eq!(
            format_range(Some(&p(90.0, "exalted")), Some(&p(1.2, "divine"))).as_deref(),
            Some("90 ex – 1.2 div")
        );
        assert_eq!(format_range(None, Some(&p(1.0, "exalted"))), None);
        assert_eq!(format_range(Some(&p(1.0, "exalted")), None), None);
    }

    #[test]
    fn currency_names_are_spelled_out() {
        assert_eq!(currency_name("exalted"), "Exalted Orb");
        assert_eq!(currency_name("divine"), "Divine Orb");
        assert_eq!(currency_name("some-new-thing"), "some-new-thing");
    }

    #[test]
    fn normalized_price_only_when_currency_differs() {
        let listed = p(1.0, "regal");
        assert_eq!(format_normalized(&listed, Some(&p(0.3, "exalted"))).as_deref(), Some("≈0.3 ex"));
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
            confidence: Confidence::default(),
            equivalent: None,
            value_in_exalted: None,
            trend: None,
            data_age_s: None,
        }
    }

    #[test]
    fn listed_and_meta() {
        assert_eq!(format_listed(Some(24)).as_deref(), Some("24 listed"));
        assert_eq!(format_listed(None), None);
        assert_eq!(source_name(PriceSource::Ninja), "poe.ninja");
        assert_eq!(meta_text(&result(Some(24))), "24 listed · trade");
        let mut r = result(None);
        r.source = PriceSource::Ninja;
        r.notes = vec![Note::NinjaSource { overview: "Currency".into() }];
        assert_eq!(meta_text(&r), "poe.ninja");
        assert_eq!(meta_tooltip(&r).as_deref(), Some("poe.ninja exchange (Currency)"));
        assert_eq!(meta_tooltip(&result(Some(3))), None);
    }

    #[test]
    fn confidence_chips() {
        let c = |level, reasons| Confidence { level, reasons };
        assert_eq!(confidence_chip(&c(ConfidenceLevel::High, vec![])), None);
        assert_eq!(
            confidence_chip(&c(ConfidenceLevel::Medium, vec![])),
            Some(("Medium confidence", "chip-soft"))
        );
        assert_eq!(confidence_chip(&c(ConfidenceLevel::Low, vec![])), Some(("Low confidence", "chip-warn")));
        assert_eq!(confidence_reasons(&c(ConfidenceLevel::Low, vec![])), None);
        assert_eq!(
            confidence_reasons(&c(ConfidenceLevel::Low, vec![Note::FewListings(3), Note::LowVolume]))
                .as_deref(),
            Some(
                "Estimate from only 3 listing(s): low confidence\nLow trade volume on poe.ninja: price may be unreliable"
            )
        );
    }

    #[test]
    fn notes_on_the_compact_card() {
        let mut r = result(Some(9));
        r.notes = vec![
            Note::Widened { dropped: "2 of 3 mods required".into() },
            Note::OutliersDropped(1),
            Note::Unrecognised(vec!["a".into(), "b".into()]),
            Note::Stale { age_s: 600 },
            Note::StackTotal { n: 20, price: p(60.0, "exalted") },
        ];
        let important: Vec<String> = r.notes.iter().filter(|n| is_important_note(n)).map(note_text).collect();
        assert_eq!(important, vec!["2 mods not recognised", "Price data is 10 min old"]);
        assert_eq!(note_text(&Note::Unrecognised(vec!["a".into()])), "1 mod not recognised");
        assert!(matches!(widened_note(&r), Some(Note::Widened { .. })));
        assert_eq!(widened_note(&result(None)), None);
        assert_eq!(stack_total(&r), Some((20, &p(60.0, "exalted"))));
        assert_eq!(stack_total(&result(None)), None);
        assert_eq!(capitalize(""), "");
        assert_eq!(capitalize("élan"), "Élan");
        assert_eq!(capitalize("poe.ninja has no price"), "poe.ninja has no price");
    }

    #[test]
    fn trends() {
        let t = |change_pct, volume| Trend {
            change_pct,
            points: vec![None, None, None, Some(0.0), Some(56.18), Some(202.2), Some(259.1)],
            volume,
        };
        assert_eq!(trend_text(&t(259.1, None)).as_deref(), Some("+259% 7d"));
        assert_eq!(trend_text(&t(-4.4, None)).as_deref(), Some("-4% 7d"));
        assert_eq!(trend_text(&t(-0.2, None)).as_deref(), Some("0% 7d"));
        assert_eq!(trend_text(&t(f64::NAN, None)), None);
        assert_eq!(trend_class(&t(259.1, None)), "trend-up");
        assert_eq!(trend_class(&t(-4.4, None)), "trend-down");
        assert_eq!(trend_class(&t(0.3, None)), "trend-flat");
        assert_eq!(volume_text(&t(1.0, Some(41384.9)), "exalted").as_deref(), Some("41385 ex traded"));
        assert_eq!(volume_text(&t(1.0, Some(2.75)), "divine").as_deref(), Some("2.75 div traded"));
        assert_eq!(volume_text(&t(1.0, None), "exalted"), None);

        let pts = sparkline_points(&t(0.0, None).points, 60.0, 20.0);
        assert_eq!(pts.len(), 4);
        assert_eq!(pts[0], (30.0, 20.0), "lowest point at the bottom, 4th of 7 slots");
        assert_eq!(pts[3], (60.0, 0.0), "highest at the top right");
        assert!(sparkline_points(&[Some(1.0)], 60.0, 20.0).is_empty());
        assert!(sparkline_points(&[None, Some(1.0), None], 60.0, 20.0).is_empty());
        assert_eq!(sparkline_points(&[Some(2.0), Some(2.0)], 60.0, 20.0), vec![(0.0, 10.0), (60.0, 10.0)]);
    }

    #[test]
    fn seller_dots() {
        let mut l = Listing {
            price: p(1.0, "exalted"),
            normalized: None,
            indexed: None,
            account: String::new(),
            seller_online: None,
            negotiable: false,
        };
        assert_eq!(seller_status(&l), None);
        l.seller_online = Some(OnlineState::Online);
        assert_eq!(seller_status(&l).map(|s| s.0), Some("seller-online"));
        l.seller_online = Some(OnlineState::Afk);
        assert_eq!(seller_status(&l).map(|s| s.0), Some("seller-afk"));
        l.seller_online = Some(OnlineState::Offline);
        assert_eq!(seller_status(&l).map(|s| s.0), Some("seller-offline"));
    }

    #[test]
    fn error_titles_and_details() {
        let lines = |k, m: &str, d: Option<&str>| error_lines(k, m, d, None);
        assert_eq!(
            error_lines(ErrorKind::RateLimited, "rate limited, retry in 12s", None, Some(12)),
            ("Rate limited".into(), None)
        );
        assert_eq!(
            lines(ErrorKind::RateLimited, "rate limited by the trade site", None),
            ("Rate limited".into(), Some("Rate limited by the trade site".into()))
        );
        assert_eq!(
            error_lines(ErrorKind::RateLimited, "rate limited", Some("try again in a minute"), Some(0)),
            ("Rate limited".into(), Some("Try again in a minute".into()))
        );
        assert_eq!(
            lines(ErrorKind::Api, "trade API error 2: Invalid query", None),
            ("Trade search error".into(), Some("Trade API error 2: Invalid query".into()))
        );
        assert_eq!(
            lines(ErrorKind::Maintenance, "HTTP 503: <html>", Some("the trade site is down")),
            ("Trade site unavailable".into(), Some("The trade site is down".into()))
        );
        assert_eq!(
            lines(ErrorKind::Other, "no item under cursor", None),
            ("No item under cursor".into(), None)
        );
        assert_eq!(lines(ErrorKind::Timeout, "timed out", None), ("Timed out".into(), None));
        assert_eq!(locked_label("Search", 12), "Search (12 s)");
        assert_eq!(locked_label("Search", 0), "Search");
        assert!(is_retryable(ErrorKind::RateLimited));
        assert!(is_retryable(ErrorKind::Network));
        assert!(!is_retryable(ErrorKind::Api));
        assert!(!is_retryable(ErrorKind::Unsupported));
    }

    #[test]
    fn hints_follow_the_capabilities() {
        let modal = Capabilities { modal_keys: true, ..Capabilities::default() };
        assert_eq!(key_hints(&modal, false, true), "Enter details · Esc close");
        assert_eq!(key_hints(&modal, false, false), "Esc close");
        assert_eq!(key_hints(&Capabilities::default(), false, true), "Click card, then Esc to close");
        assert_eq!(key_hints(&Capabilities::default(), true, true), "Ctrl+Enter search · Esc close");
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
        assert_eq!(parse_iso8601("2024-02-29T12:00:00.123Z"), Some(1_709_208_000));
        assert_eq!(parse_iso8601("2024-02-29 12:00:00z"), Some(1_709_208_000));
        assert_eq!(parse_iso8601("2024-02-29T12:00:00"), Some(1_709_208_000));
        assert_eq!(parse_iso8601("2024-02-29T14:00:00+02:00"), Some(1_709_208_000));
        assert_eq!(parse_iso8601("2024-02-29T14:30:00+0230"), Some(1_709_208_000));
        assert_eq!(parse_iso8601("2024-02-29T10:00:00-02"), Some(1_709_208_000));
        assert_eq!(parse_iso8601("  2024-02-29T12:00:00Z \n"), Some(1_709_208_000));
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
        assert_eq!(listing_age(Some("2026-12-15T02:13:18Z"), now).as_deref(), Some("3h"));
        assert_eq!(listing_age(Some("garbage"), now), None);
        assert_eq!(listing_age(None, now), None);
        assert!(now_unix() > 1_700_000_000);
    }

    #[test]
    fn placement_default_is_below_right_of_cursor() {
        let pl = place_card(100, 200, 360, 240, 1920, 1080);
        assert_eq!(pl, Placement { left: 116, top: 216, flipped_x: false, flipped_y: false });
    }

    #[test]
    fn placement_flips_near_right_and_bottom_edges() {
        let pl = place_card(1800, 1000, 360, 240, 1920, 1080);
        assert_eq!(
            pl,
            Placement { left: 1800 - 16 - 360, top: 1000 - 16 - 240, flipped_x: true, flipped_y: true }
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
    fn vertical_side_is_chosen_for_the_expected_height() {
        // Cursor low on a 1080 monitor: a 68 px loading card would fit below, but the
        // result will not, so the side is chosen for the expected result height.
        assert!(choose_flip_y(850, 68, 1080, true));
        assert!(!choose_flip_y(850, 68, 1080, false));
        assert!(!choose_flip_y(300, 68, 1080, true));
        // Unknown monitor height: never flipped.
        assert!(!choose_flip_y(850, 68, 0, true));
    }

    #[test]
    fn forced_vertical_side_is_kept() {
        // Loading placed above the cursor; the taller result stays above (no jump).
        let pl = place_card_on(400, 850, 360, 261, 1920, 1080, Some(true));
        assert_eq!(pl.top, 850 - 16 - 261);
        assert!(pl.flipped_y);
        // Kept below even when it would not fit: clamped inside instead.
        let pl = place_card_on(400, 850, 360, 261, 1920, 1080, Some(false));
        assert_eq!(pl.top, 1080 - 261);
        assert!(!pl.flipped_y);
        // Above but taller than the space there: clamped to the top.
        let pl = place_card_on(400, 100, 360, 261, 1920, 1080, Some(true));
        assert_eq!(pl.top, 0);
        // None = free choice, same as place_card.
        assert_eq!(
            place_card_on(400, 850, 360, 261, 1920, 1080, None),
            place_card(400, 850, 360, 261, 1920, 1080)
        );
    }

    #[test]
    fn filter_list_shrinks_to_fit_the_monitor() {
        // Fits: full height allowed.
        assert_eq!(filter_list_max_height(320, 600, 250, 1080), FILTER_LIST_MAX_H);
        // 1366x768 with an 834 px card: 82 px over the usable 752.
        assert_eq!(filter_list_max_height(320, 834, 320, 768), 320 - 82);
        // List shorter than its cap: shrink from what it uses.
        assert_eq!(filter_list_max_height(320, 834, 250, 768), 250 - 82);
        // Never below the minimum.
        assert_eq!(filter_list_max_height(320, 2000, 320, 768), FILTER_LIST_MIN_H);
        // Unknown monitor: unchanged.
        assert_eq!(filter_list_max_height(200, 2000, 320, 0), 200);
    }

    #[test]
    fn showing_suppresses_only_late_events_of_a_closed_check() {
        let t0 = Instant::now();
        let mut s = Showing::default();
        s.start(1);
        assert!(!s.is_dismissed());
        // Closed while loading: the late Error for it stays hidden.
        s.close(true, t0);
        assert!(s.is_dismissed());
        assert!(!s.accept_error(t0 + Duration::from_millis(50)));
        // A later standalone error (IPC failure, price data unavailable) is shown.
        assert!(s.accept_error(t0 + Duration::from_millis(100)));
        assert!(!s.is_dismissed());

        // Closed with a finished result: any later Error is standalone.
        let mut s = Showing::default();
        s.start(2);
        s.close(false, t0);
        assert!(s.accept_error(t0));

        // A late error well after the close is standalone too.
        let mut s = Showing::default();
        s.start(3);
        s.close(true, t0);
        assert!(s.accept_error(t0 + LATE_EVENT_GRACE + Duration::from_millis(1)));

        // A Result after close is never shown, and ends the grace window.
        let mut s = Showing::default();
        s.start(4);
        s.close(true, t0);
        assert!(!s.accept_result());
        assert!(s.accept_error(t0));

        // Closing twice keeps the first close's pending state.
        let mut s = Showing::default();
        s.start(5);
        s.close(true, t0);
        s.close(false, t0);
        assert!(!s.accept_error(t0));

        // Not dismissed: everything is shown; start resets.
        let mut s = Showing::default();
        s.start(6);
        assert!(s.accept_result());
        assert!(s.accept_error(t0));
        s.close(true, t0);
        s.start(7);
        assert_eq!(s.seq(), 7);
        assert!(s.accept_error(t0));
    }

    #[test]
    fn outliers_are_listings_below_the_range() {
        let low = p(28.3, "exalted");
        let l = |amount: f64, cur: &str| Listing {
            price: p(amount, cur),
            normalized: Some(p(amount, cur)),
            indexed: None,
            account: String::new(),
            seller_online: None,
            negotiable: false,
        };
        assert!(is_outlier(&l(6.0, "exalted"), Some(&low)));
        assert!(!is_outlier(&l(28.3, "exalted"), Some(&low)));
        assert!(!is_outlier(&l(40.0, "exalted"), Some(&low)));
        // Other currency or no normalized price: not comparable.
        assert!(!is_outlier(&l(1.0, "divine"), Some(&low)));
        let mut unpriced = l(1.0, "regal");
        unpriced.normalized = None;
        assert!(!is_outlier(&unpriced, Some(&low)));
        assert!(!is_outlier(&l(6.0, "exalted"), None));
    }

    #[test]
    fn placement_with_unknown_monitor_size() {
        let pl = place_card(5000, 3000, 360, 240, 0, -1);
        assert_eq!(pl, Placement { left: 5016, top: 3016, flipped_x: false, flipped_y: false });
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
        assert_eq!(parse_min("1,000"), Ok(Some(1000.0)));
        assert_eq!(parse_min("1,000,000"), Ok(Some(1_000_000.0)));
        assert_eq!(parse_min("1,234.5"), Ok(Some(1234.5)));
        assert_eq!(parse_min("0,25"), Ok(Some(0.25)));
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
        let all: Vec<&str> = ListingStatus::ALL.iter().map(|s| s.as_plan_str()).collect();
        let mut known = crate::pricing::query::STATUS_OPTIONS.to_vec();
        let mut ours = all.clone();
        known.sort_unstable();
        ours.sort_unstable();
        assert_eq!(ours, known, "every trade status is offered");
    }

    /// The tooltips are the trade site's own option names.
    #[test]
    fn listing_status_names_match_trade_data() {
        let names = trade_filter_options("status_filters", "status");
        for s in ListingStatus::ALL {
            assert_eq!(names.get(s.as_plan_str()).map(String::as_str), Some(s.description()), "{s:?}");
        }
    }

    /// `(id, text)` of a trade filter's options in the trade data fixture.
    fn trade_filter_options(group: &str, filter: &str) -> std::collections::HashMap<String, String> {
        let text = std::fs::read_to_string(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/data/trade_data_filters.json"
        ))
        .expect("trade data fixture");
        let v: serde_json::Value = serde_json::from_str(&text).expect("valid json");
        let groups = v["result"].as_array().expect("result");
        let g = groups.iter().find(|g| g["id"] == group).expect("group");
        let f = g["filters"].as_array().expect("filters").iter().find(|f| f["id"] == filter).expect("filter");
        f["option"]["options"]
            .as_array()
            .expect("options")
            .iter()
            .filter_map(|o| Some((o["id"].as_str()?.to_string(), o["text"].as_str()?.to_string())))
            .collect()
    }

    #[test]
    fn category_names_match_trade_data() {
        let names = trade_filter_options("type_filters", "category");
        for (id, name) in CATEGORY_NAMES {
            let text = names.get(*id).unwrap_or_else(|| panic!("{id} not in trade data"));
            assert!(text == name || text.strip_prefix("Any ") == Some(name), "{id}: {text} vs {name}");
        }
        assert_eq!(category_name("armour.chest"), Some("Body Armour"));
        assert_eq!(category_name("nope"), None);
    }

    fn filter(id: &str, enabled: bool, min: Option<f64>) -> StatFilter {
        StatFilter { stat_id: id.to_string(), label: id.to_string(), enabled, min, max: None, value: None }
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
            identified: None,
            filters: vec![
                filter("pseudo.pseudo_total_life", true, Some(67.5)),
                filter("explicit.stat_a", true, Some(7.2000000001)),
                filter("explicit.stat_b", false, None),
            ],
            count_min: Some(2),
            listing_status: "online".into(),
            collapse: false,
            item_level_enabled: true,
            alt_category: None,
            gem_sockets_min: None,
            unidentified_tier_min: None,
            misc: MiscFlags::default(),
            map: Vec::new(),
            edited: false,
        }
    }

    #[test]
    fn property_rows_are_not_counted_as_mods() {
        let mut base = plan();
        base.filters.insert(0, filter("prop.pdps", true, Some(200.0)));
        let mut e = edits_from_plan(&base);
        assert_eq!(enabled_count(&base, &e), 2);
        // Toggling the DPS row keeps the plan's own count group.
        e.filters[0].enabled = false;
        assert_eq!(effective_count(&base, &e), base.count_min);
        assert_eq!(apply_edits(&base, &e).unwrap().count_min, base.count_min);
    }

    #[test]
    fn unchanged_edits_reproduce_the_plan_exactly() {
        let base = plan();
        let edits = edits_from_plan(&base);
        assert_eq!(edits.filters[1].min_text, "7.2");
        assert_eq!(edits.levels, vec![(Level::ItemLevel, "80".to_string())]);
        assert_eq!(apply_edits(&base, &edits), Ok(base.clone()));
        assert!(!is_dirty(&base, &edits));
    }

    #[test]
    fn edits_are_applied() {
        let base = plan();
        let mut e = edits_from_plan(&base);
        e.filters[0].min_text = "70".into();
        e.filters[1].enabled = false;
        e.filters[2].enabled = true;
        e.filters[2].min_text = "+12%".into();
        e.levels[0].1 = "".into();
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
        // Different filter set (2 enabled): the planner rule gives "all must match".
        assert_eq!(out.count_min, None);
        assert!(out.edited);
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

    fn full_plan() -> QueryPlan {
        let mut base = plan();
        base.gem_level_min = Some(19);
        base.quality_min = Some(20);
        base.sockets_min = Some(2);
        base.gem_sockets_min = Some(4);
        base.unidentified_tier_min = Some(3);
        base.category = Some("armour.chest".into());
        base.misc.mirrored = Some(false);
        base.map = vec![StatFilter { max: Some(30.0), ..filter("map.map_packsize", true, Some(10.0)) }];
        base
    }

    #[test]
    fn every_field_round_trips() {
        let base = full_plan();
        let e = edits_from_plan(&base);
        assert_eq!(e.levels.len(), Level::ALL.len());
        assert_eq!(e.map[0].max_text, "30");
        assert_eq!(apply_edits(&base, &e), Ok(base.clone()));

        let mut e = edits_from_plan(&base);
        let level_texts = ["75", "20", "15", "3", "5", "4"];
        for ((level, text), new) in e.levels.iter_mut().zip(level_texts) {
            assert_eq!(Some(text.parse().unwrap()), level.get(&base));
            *text = new.to_string();
        }
        e.filters[0].max_text = "90".into();
        e.map[0].min_text = "12".into();
        e.map[0].max_text = "".into();
        e.item_level_enabled = false;
        e.misc.mirrored = None;
        e.misc.fractured = Some(true);
        e.collapse = true;
        e.count_override = Some(1);
        let out = apply_edits(&base, &e).expect("valid edits");
        assert_eq!(
            (out.item_level_min, out.gem_level_min, out.quality_min, out.sockets_min),
            (Some(75), Some(20), Some(15), Some(3))
        );
        assert_eq!((out.gem_sockets_min, out.unidentified_tier_min), (Some(5), Some(4)));
        assert_eq!(out.filters[0].max, Some(90.0));
        assert_eq!((out.map[0].min, out.map[0].max), (Some(12.0), None));
        assert!(!out.item_level_enabled);
        assert_eq!(out.misc, MiscFlags { fractured: Some(true), ..MiscFlags::default() });
        assert!(out.collapse);
        assert_eq!(out.count_min, Some(1));
        assert!(out.edited);

        // The edited plan reads back into the same edits.
        let back = edits_from_plan(&out);
        assert_eq!(apply_edits(&out, &back), Ok(out));
    }

    #[test]
    fn dirty_follows_any_change() {
        let base = full_plan();
        let changes: [fn(&mut PlanEdits); 9] = [
            |e| e.filters[2].enabled = true,
            |e| e.map[0].max_text = "40".into(),
            |e| e.levels[1].1 = "18".into(),
            |e| e.item_level_enabled = false,
            |e| e.corrupted = Some(true),
            |e| e.misc.sanctified = Some(false),
            |e| e.collapse = true,
            |e| e.listing_status = ListingStatus::Any,
            |e| e.any_base = true,
        ];
        for change in changes {
            let mut e = edits_from_plan(&base);
            assert!(!is_dirty(&base, &e));
            change(&mut e);
            assert!(is_dirty(&base, &e), "{e:?}");
        }
        // Reformatting a value is not a change; an entry that is not a number is.
        let mut e = edits_from_plan(&base);
        e.filters[0].min_text = " 67.50 ".into();
        assert!(!is_dirty(&base, &e));
        e.filters[0].min_text = "lots".into();
        assert!(is_dirty(&base, &e));
        // The search was already made with an edited plan: unchanged edits are clean.
        let mut searched = base.clone();
        searched.edited = true;
        assert!(!is_dirty(&searched, &edits_from_plan(&searched)));
    }

    #[test]
    fn base_switch() {
        let item =
            crate::parser::parse_item(include_str!("../../tests/fixtures/armour_high_value_rare_item.txt"))
                .unwrap_or_else(|_| panic!("fixture parse failed"));
        let mut base = full_plan();
        let choice = base_choice(&base, &item).expect("a choice");
        assert_eq!(choice.base, "Soldier Cuirass");
        assert_eq!(choice.any_label, "Any Body Armour");
        assert!(!choice.any);

        let mut e = edits_from_plan(&base);
        e.any_base = true;
        let out = apply_edits(&base, &e).expect("valid");
        assert_eq!((out.base_type, out.category.as_deref()), (None, Some("armour.chest")));

        base.alt_category = Some("armour.shield".into());
        assert_eq!(base_choice(&base, &item).map(|c| c.any_label), Some("Any Shield".to_string()));
        let out = apply_edits(&base, &e).expect("valid");
        assert_eq!(out.category.as_deref(), Some("armour.shield"));

        // A plan already searching the category offers the item's base back.
        let mut any = full_plan();
        any.base_type = None;
        let choice = base_choice(&any, &item).expect("a choice");
        assert!(choice.any);
        assert_eq!(choice.base, item.base_type);
        let mut e = edits_from_plan(&any);
        e.base_type = Some(choice.base.clone());
        assert_eq!(apply_edits(&any, &e).map(|p| p.base_type), Ok(Some(choice.base)));

        let mut named = full_plan();
        named.name = Some("Some Unique".into());
        assert_eq!(base_choice(&named, &item), None);
        let mut no_category = full_plan();
        no_category.category = None;
        assert_eq!(base_choice(&no_category, &item), None);
    }

    #[test]
    fn offered_rows() {
        let mut item = crate::parser::parse_item("Item Class: Rings\nRarity: Rare\nGrim Loop\nRuby Ring\n")
            .unwrap_or_else(|_| panic!("fixture parse failed"));
        let mut p = plan();
        p.item_level_min = None;
        assert_eq!(offered_levels(&item, &p), vec![]);
        item.item_level = Some(82);
        assert_eq!(offered_levels(&item, &p), vec![Level::ItemLevel]);
        p.rarity = Some(Rarity::Unique);
        assert_eq!(offered_levels(&item, &p), vec![]);
        assert_eq!(offered_levels(&item, &full_plan()), Level::ALL.to_vec());

        assert_eq!(offered_states(&item, &p), vec![]);
        item.fractured = true;
        p.misc.sanctified = Some(false);
        assert_eq!(offered_states(&item, &p), vec![ItemState::Sanctified, ItemState::Fractured]);
        let mut misc = MiscFlags::default();
        for (i, state) in ItemState::ALL.into_iter().enumerate() {
            state.set(&mut misc, Some(i % 2 == 0));
            assert_eq!(state.get(&misc), Some(i % 2 == 0));
        }
        assert_eq!(misc.mutated, Some(true));
    }

    #[test]
    fn mod_sources_and_tiers() {
        assert_eq!(mod_source_tag("pseudo.pseudo_total_life"), Some("total"));
        assert_eq!(mod_source_tag("implicit.stat_1"), Some("implicit"));
        assert_eq!(mod_source_tag("rune.stat_1"), Some("rune"));
        assert_eq!(mod_source_tag("fractured.stat_1"), Some("fractured"));
        assert_eq!(mod_source_tag("desecrated.stat_1"), Some("desecrated"));
        assert_eq!(mod_source_tag("explicit.stat_1"), None);
        assert_eq!(mod_source_tag("weapon.pdps"), None);
        assert_eq!(mod_source_tag("dps"), None);

        let mut item = crate::parser::parse_item(include_str!("../../tests/fixtures/fractured_item.txt"))
            .unwrap_or_else(|_| panic!("fixture parse failed"));
        for (i, m) in item.mods.iter_mut().enumerate() {
            m.stat_id =
                (i != 0).then(|| if m.tier == Some(4) { "explicit.inc".into() } else { format!("s{i}") });
        }
        assert_eq!(mod_tier(&item, "explicit.inc"), Some(4));
        let first = item.mods.iter().position(|m| m.tier == Some(4)).unwrap_or_default();
        item.mods[first].tier = Some(2);
        assert_eq!(mod_tier(&item, "explicit.inc"), Some(2));
        assert_eq!(mod_tier(&item, "missing"), None);
        assert_eq!(unrecognised_mods(&item), vec![item.mods[0].text.as_str()]);
    }

    fn count_plan() -> QueryPlan {
        // Planner output for 3 enabled mods: 2 of 3 must match; "d" is unchecked.
        let mut base = plan();
        base.filters = vec![
            filter("a", true, Some(1.0)),
            filter("b", true, Some(2.0)),
            filter("c", true, Some(3.0)),
            filter("d", false, Some(50.0)),
        ];
        base.count_min = Some(2);
        base
    }

    #[test]
    fn count_follows_the_checked_filters() {
        let base = count_plan();
        // Unchanged set: the plan's own count.
        let e = edits_from_plan(&base);
        assert_eq!(effective_count(&base, &e), Some(2));
        assert_eq!(apply_edits(&base, &e).map(|p| p.count_min), Ok(Some(2)));
        // Unchecking one of 2-of-3 leaves 2 mods: both must match, and the UI says so.
        let mut e = edits_from_plan(&base);
        e.filters[0].enabled = false;
        assert_eq!(apply_edits(&base, &e).map(|p| p.count_min), Ok(None));
        e.filters[1].enabled = false;
        assert_eq!(apply_edits(&base, &e).map(|p| p.count_min), Ok(None));
        let mut and_plan = plan();
        and_plan.count_min = None;
        let e = edits_from_plan(&and_plan);
        assert_eq!(apply_edits(&and_plan, &e).map(|p| p.count_min), Ok(None));
    }

    #[test]
    fn checking_an_extra_filter_recounts() {
        let base = count_plan();
        let mut e = edits_from_plan(&base);
        e.filters[3].enabled = true;
        // 4 checked: the planner rule (all but one), not the old 2.
        assert_eq!(effective_count(&base, &e), Some(3));
        assert_eq!(apply_edits(&base, &e).map(|p| p.count_min), Ok(Some(3)));
        assert_eq!(count_rule_text(Some(3), 4), "At least 3 of 4 checked mods must match");
        // An explicit choice wins; "all of them" becomes an "and" group.
        e.count_override = Some(4);
        assert_eq!(effective_count(&base, &e), None);
        assert_eq!(apply_edits(&base, &e).map(|p| p.count_min), Ok(None));
        e.count_override = Some(1);
        assert_eq!(apply_edits(&base, &e).map(|p| p.count_min), Ok(Some(1)));
        e.count_override = Some(0);
        assert_eq!(apply_edits(&base, &e).map(|p| p.count_min), Ok(Some(1)));
    }

    #[test]
    fn count_rule_texts() {
        assert_eq!(count_rule_text(None, 0), "No mods checked");
        assert_eq!(count_rule_text(None, 1), "The checked mod must match");
        assert_eq!(count_rule_text(Some(1), 1), "The checked mod must match");
        assert_eq!(count_rule_text(None, 3), "All 3 checked mods must match");
        assert_eq!(count_rule_text(Some(3), 3), "All 3 checked mods must match");
        assert_eq!(count_rule_text(Some(2), 3), "At least 2 of 3 checked mods must match");
    }

    #[test]
    fn invalid_edits_are_reported() {
        let base = full_plan();
        let mut e = edits_from_plan(&base);
        e.filters[0].min_text = "lots".into();
        e.filters[2].max_text = "x".into();
        e.map[0].max_text = "?".into();
        let err = apply_edits(&base, &e).unwrap_err();
        assert_eq!(err, EditError::Invalid(vec![Field::Min(0), Field::Max(2), Field::MapMax(0)]));
        assert_eq!(err.to_string(), "Min and max values must be numbers (or blank)");
        let mut e = edits_from_plan(&base);
        e.levels[0].1 = "eighty".into();
        let err = apply_edits(&base, &e).unwrap_err();
        assert_eq!(err, EditError::Invalid(vec![Field::Level(Level::ItemLevel)]));
        assert_eq!(err.to_string(), "Item level must be a whole number (or blank)");
        e.levels[2].1 = "-1".into();
        assert_eq!(
            apply_edits(&base, &e).unwrap_err().to_string(),
            "Levels must be whole numbers (or blank)"
        );
        let mut e = edits_from_plan(&base);
        e.filters.pop();
        assert_eq!(apply_edits(&base, &e), Err(EditError::FilterCountMismatch));
    }

    #[test]
    fn value_tiers() {
        let p = |a: f64, c: &str| Price { amount: a, currency: c.into() };
        assert_eq!(value_tier(None, None), None);
        assert_eq!(value_tier(None, Some(&p(0.0, "exalted"))), None);
        assert_eq!(value_tier(None, Some(&p(f64::NAN, "exalted"))), None);
        assert_eq!(value_tier(None, Some(&p(0.5, "exalted"))), Some("tier-trash"));
        assert_eq!(value_tier(None, Some(&p(1.0, "exalted"))), Some("tier-common"));
        assert_eq!(value_tier(None, Some(&p(12.0, "exalted"))), Some("tier-valuable"));
        assert_eq!(value_tier(None, Some(&p(150.0, "exalted"))), Some("tier-jackpot"));
        assert_eq!(value_tier(None, Some(&p(1.0, "mirror"))), Some("tier-jackpot"));
        // Without rates other currencies cannot be placed.
        assert_eq!(value_tier(None, Some(&p(1.0, "divine"))), Some("tier-common"));
        // The same divine price lands in different tiers as the rate moves.
        let div = p(1.0, "divine");
        assert_eq!(value_tier(Some(380.0), Some(&div)), Some("tier-jackpot"));
        assert_eq!(value_tier(Some(60.0), Some(&div)), Some("tier-valuable"));
        assert_eq!(value_tier(Some(0.4), Some(&p(30.0, "chaos"))), Some("tier-trash"));
        assert_eq!(value_tier(Some(0.0), Some(&div)), None);
        for t in ["tier-jackpot", "tier-valuable", "tier-common", "tier-trash"] {
            assert!(TIER_CLASSES.contains(&t));
        }

        let mut r = result(Some(10));
        r.estimate = Some(p(0.4, "exalted"));
        r.value_in_exalted = Some(0.4);
        assert_eq!(result_tier(&r), Some("tier-trash"));
        r.notes.push(Note::StackTotal { n: 40, price: p(16.0, "exalted") });
        assert_eq!(result_tier(&r), Some("tier-valuable"));
    }

    #[test]
    fn unique_roll_quality() {
        let mut item = crate::parser::parse_item(include_str!("../../tests/fixtures/unique_item.txt"))
            .unwrap_or_else(|_| panic!("fixture parse failed"));
        // 56 of 50-70 and 26 of 20-30: (0.3 + 0.6) / 2.
        assert_eq!(roll_quality(&item), Some(45));
        assert!(item_tags(&item).contains(&("Rolls 45%".to_string(), "tag-rolls")));
        item.rarity = Rarity::Rare;
        assert_eq!(roll_quality(&item), None);
        let plain = crate::parser::parse_item(include_str!("../../tests/fixtures/magic_item.txt"))
            .unwrap_or_else(|_| panic!("fixture parse failed"));
        assert_eq!(roll_quality(&plain), None);
    }

    #[test]
    fn item_tag_list() {
        let mut item = crate::parser::parse_item("Item Class: Rings\nRarity: Rare\nGrim Loop\nRuby Ring\n")
            .unwrap_or_else(|_| panic!("fixture parse failed"));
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
        item.twice_corrupted = true;
        item.fractured = true;
        let t: Vec<String> = item_tags(&item).into_iter().map(|(s, _)| s).collect();
        assert_eq!(t, vec!["Item Level 82", "Fractured", "Twice corrupted"]);
        item.corrupted = false;
        item.twice_corrupted = false;
        item.fractured = false;
        item.quality = Some(20);
        item.stack_size = Some((3, 20));
        let t: Vec<String> = item_tags(&item).into_iter().map(|(s, _)| s).collect();
        assert_eq!(t, vec!["Item Level 82", "Quality +20%", "Stack 3/20"]);
    }

    #[test]
    fn hotkeys_for_display() {
        assert_eq!(format_hotkey("CTRL, D"), "Ctrl+D");
        assert_eq!(format_hotkey("CTRL ALT, d"), "Ctrl+Alt+D");
        assert_eq!(format_hotkey("SUPER SHIFT, F5"), "Super+Shift+F5");
        assert_eq!(format_hotkey(", F5"), "F5");
        assert_eq!(format_hotkey("weird"), "weird");
    }
}
