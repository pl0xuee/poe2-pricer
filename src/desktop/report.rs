//! Plain-text rendering of a price check for the CLI (`poe2-pricer check`) and daemon logs.

use crate::model::{Item, Listing, Price, PriceResult, PriceSource, Rarity};
use std::fmt::Write as _;

/// Short currency name: "exalted" → "ex", "divine" → "div", "chaos" → "c".
pub fn currency_short(id: &str) -> &str {
    match id {
        "exalted" => "ex",
        "divine" => "div",
        "chaos" => "c",
        other => other,
    }
}

/// Amount with precision depending on magnitude, trailing zeros removed:
/// 1234.5 → "1235", 12.34 → "12.3", 1.234 → "1.23", 0.0123 → "0.012".
pub fn format_amount(a: f64) -> String {
    if !a.is_finite() {
        return a.to_string();
    }
    let abs = a.abs();
    let s = if abs >= 100.0 {
        format!("{a:.0}")
    } else if abs >= 10.0 {
        format!("{a:.1}")
    } else if abs >= 1.0 {
        format!("{a:.2}")
    } else {
        format!("{a:.3}")
    };
    let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
    if s == "-0" { "0".into() } else { s }
}

/// "12 ex", "1.5 div".
pub fn format_price(p: &Price) -> String {
    format!("{} {}", format_amount(p.amount), currency_short(&p.currency))
}

/// "9–15 ex" for one currency, "9 ex – 1.2 div" otherwise.
pub fn format_range(low: &Price, high: &Price) -> String {
    if low.currency == high.currency {
        if format_amount(low.amount) == format_amount(high.amount) {
            return format_price(low);
        }
        format!(
            "{}–{} {}",
            format_amount(low.amount),
            format_amount(high.amount),
            currency_short(&low.currency)
        )
    } else {
        format!("{} – {}", format_price(low), format_price(high))
    }
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    // Howard Hinnant's algorithm: days since 1970-01-01.
    let y = if m <= 2 { y - 1 } else { y };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Parse an RFC 3339 timestamp ("2026-12-14T10:22:33Z", optional fraction, "+01:00" offsets)
/// into Unix seconds.
pub fn parse_rfc3339(s: &str) -> Option<i64> {
    let s = s.trim();
    let b = s.as_bytes();
    if b.len() < 20 || b[4] != b'-' || b[7] != b'-' || !(b[10] == b'T' || b[10] == b't' || b[10] == b' ')
        || b[13] != b':' || b[16] != b':'
    {
        return None;
    }
    let num = |r: std::ops::Range<usize>| -> Option<i64> {
        let t = s.get(r)?;
        if !t.bytes().all(|c| c.is_ascii_digit()) {
            return None;
        }
        t.parse().ok()
    };
    let (y, mo, d) = (num(0..4)?, num(5..7)?, num(8..10)?);
    let (h, mi, se) = (num(11..13)?, num(14..16)?, num(17..19)?);
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || se > 60 {
        return None;
    }
    let mut rest = &s[19..];
    if let Some(r) = rest.strip_prefix('.') {
        let digits = r.bytes().take_while(|c| c.is_ascii_digit()).count();
        if digits == 0 {
            return None;
        }
        rest = &r[digits..];
    }
    let offset = match rest {
        "Z" | "z" => 0,
        _ => {
            let rb = rest.as_bytes();
            if rb.len() != 6 || rb[3] != b':' || !(rb[0] == b'+' || rb[0] == b'-') {
                return None;
            }
            let oh: i64 = rest.get(1..3)?.parse().ok()?;
            let om: i64 = rest.get(4..6)?.parse().ok()?;
            let o = oh * 3600 + om * 60;
            if rb[0] == b'-' { -o } else { o }
        }
    };
    Some(days_from_civil(y, mo, d) * 86_400 + h * 3600 + mi * 60 + se - offset)
}

/// Human age of a listing: "just now", "5 min", "3 h", "2 d".
pub fn format_age(indexed: &str, now_unix: i64) -> Option<String> {
    let t = parse_rfc3339(indexed)?;
    let secs = (now_unix - t).max(0);
    Some(if secs < 60 {
        "just now".into()
    } else if secs < 3600 {
        format!("{} min", secs / 60)
    } else if secs < 86_400 {
        format!("{} h", secs / 3600)
    } else {
        format!("{} d", secs / 86_400)
    })
}

pub fn now_unix() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn rarity_name(r: Rarity) -> &'static str {
    match r {
        Rarity::Normal => "Normal",
        Rarity::Magic => "Magic",
        Rarity::Rare => "Rare",
        Rarity::Unique => "Unique",
        Rarity::Currency => "Currency",
        Rarity::Gem => "Gem",
        Rarity::Other => "Other",
    }
}

fn source_name(s: PriceSource) -> &'static str {
    match s {
        PriceSource::Ninja => "poe.ninja",
        PriceSource::Trade => "trade search",
        PriceSource::Exchange => "trade exchange",
    }
}

fn listing_price(l: &Listing) -> String {
    match &l.normalized {
        Some(n) if n.currency != l.price.currency => {
            format!("{} (≈ {})", format_price(&l.price), format_price(n))
        }
        _ => format_price(&l.price),
    }
}

/// One-line summary: "Hate Pelt Soldier Cuirass: ~12 ex (9–15 ex, 24 listed)".
pub fn summary_line(item: &Item, r: &PriceResult) -> String {
    let mut s = format!("{}: ", item.label());
    match &r.estimate {
        Some(e) => {
            let _ = write!(s, "~{}", format_price(e));
        }
        None => s.push_str("no estimate"),
    }
    let mut extra = Vec::new();
    if let (Some(lo), Some(hi)) = (&r.low, &r.high) {
        extra.push(format_range(lo, hi));
    }
    if let Some(t) = r.total_listed {
        extra.push(format!("{t} listed"));
    }
    if !extra.is_empty() {
        let _ = write!(s, " ({})", extra.join(", "));
    }
    s
}

/// Full human-readable report for `poe2-pricer check`.
pub fn render_check(item: &Item, r: &PriceResult, now_unix: i64) -> String {
    let mut s = String::new();
    let mut desc = vec![rarity_name(item.rarity).to_string()];
    if !item.item_class.is_empty() {
        desc.push(item.item_class.clone());
    }
    if let Some(il) = item.item_level {
        desc.push(format!("ilvl {il}"));
    }
    if let Some((cur, max)) = item.stack_size {
        desc.push(format!("stack {cur}/{max}"));
    }
    if item.corrupted {
        desc.push("corrupted".into());
    }
    let _ = writeln!(s, "{} ({})", item.label(), desc.join(", "));
    let _ = writeln!(s, "Source:   {}", source_name(r.source));
    let _ = writeln!(
        s,
        "Estimate: {}",
        r.estimate.as_ref().map(|e| format!("~{}", format_price(e))).unwrap_or_else(|| "none".into())
    );
    if let (Some(lo), Some(hi)) = (&r.low, &r.high) {
        let _ = writeln!(s, "Range:    {}", format_range(lo, hi));
    }
    if let Some(t) = r.total_listed {
        let _ = writeln!(s, "Listed:   {t}");
    }
    if !r.listings.is_empty() {
        let _ = writeln!(s, "Cheapest:");
        let rows: Vec<(String, String, &str)> = r
            .listings
            .iter()
            .map(|l| {
                let age = l
                    .indexed
                    .as_deref()
                    .and_then(|i| format_age(i, now_unix))
                    .unwrap_or_else(|| "?".into());
                (listing_price(l), age, l.account.as_str())
            })
            .collect();
        let pw = rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0);
        let aw = rows.iter().map(|r| r.1.chars().count()).max().unwrap_or(0);
        for (p, a, acc) in rows {
            let line = format!("  {p:<pw$}  {a:>aw$}  {acc}");
            let _ = writeln!(s, "{}", line.trim_end());
        }
    }
    if !r.notes.is_empty() {
        let _ = writeln!(s, "Notes:");
        for n in &r.notes {
            let _ = writeln!(s, "  - {n}");
        }
    }
    if let Some(u) = &r.trade_url {
        let _ = writeln!(s, "Trade:    {u}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn amounts() {
        assert_eq!(format_amount(1234.5), "1234"); // round-half-even on exact .5 is fine
        assert_eq!(format_amount(1234.6), "1235");
        assert_eq!(format_amount(12.0), "12");
        assert_eq!(format_amount(12.34), "12.3");
        assert_eq!(format_amount(1.5), "1.5");
        assert_eq!(format_amount(1.234), "1.23");
        assert_eq!(format_amount(0.0123), "0.012");
        assert_eq!(format_amount(0.0), "0");
        assert_eq!(format_amount(-0.0001), "0");
        assert_eq!(format_amount(100.0), "100");
    }

    #[test]
    fn prices_and_ranges() {
        let p = |a: f64, c: &str| Price { amount: a, currency: c.into() };
        assert_eq!(format_price(&p(12.0, "exalted")), "12 ex");
        assert_eq!(format_price(&p(1.5, "divine")), "1.5 div");
        assert_eq!(format_price(&p(3.0, "regal")), "3 regal");
        assert_eq!(format_range(&p(9.0, "exalted"), &p(15.0, "exalted")), "9–15 ex");
        assert_eq!(format_range(&p(9.0, "exalted"), &p(9.0, "exalted")), "9 ex");
        assert_eq!(format_range(&p(9.0, "exalted"), &p(1.2, "divine")), "9 ex – 1.2 div");
    }

    #[test]
    fn rfc3339() {
        assert_eq!(parse_rfc3339("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(parse_rfc3339("2000-03-01T00:00:00Z"), Some(951_868_800));
        assert_eq!(parse_rfc3339("2026-12-14T10:22:33Z"), Some(1_797_243_753));
        assert_eq!(parse_rfc3339("2026-12-14T10:22:33.123Z"), Some(1_797_243_753));
        assert_eq!(parse_rfc3339("2026-12-14T11:22:33+01:00"), Some(1_797_243_753));
        assert_eq!(parse_rfc3339("2026-12-14T09:22:33-01:00"), Some(1_797_243_753));
        assert_eq!(parse_rfc3339("2026-12-14"), None);
        assert_eq!(parse_rfc3339("2026-13-14T10:22:33Z"), None);
        assert_eq!(parse_rfc3339("2026-12-14T10:22:33"), None);
        assert_eq!(parse_rfc3339("2026-12-14T10:22:33.Z"), None);
        assert_eq!(parse_rfc3339("２０２６-12-14T10:22:33Z"), None);
    }

    #[test]
    fn ages() {
        let t = 1_797_243_753;
        let i = "2026-12-14T10:22:33Z";
        assert_eq!(format_age(i, t + 5).as_deref(), Some("just now"));
        assert_eq!(format_age(i, t - 50).as_deref(), Some("just now"));
        assert_eq!(format_age(i, t + 600).as_deref(), Some("10 min"));
        assert_eq!(format_age(i, t + 7300).as_deref(), Some("2 h"));
        assert_eq!(format_age(i, t + 3 * 86_400 + 5).as_deref(), Some("3 d"));
        assert_eq!(format_age("garbage", t), None);
    }
}
