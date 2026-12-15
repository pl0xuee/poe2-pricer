//! Values computed from the item properties section (owner: parser agent): weapon damage
//! per second and armour/evasion/energy shield totals, both as shown and normalised to
//! 20% quality.
//!
//! The properties already hold the totals the game computed (base × local modifiers ×
//! quality), so DPS is just `average damage × attacks per second`. Quality is a separate
//! multiplier in POE2 (checked on `high_damage_rare_item.txt`: base 29-115 Siege Crossbow,
//! +54-94 flat, 287% increased, 29% quality → 414-1,043), so the 20%-quality value is
//! `value × (1 + q20) / (1 + q)` where `q20 = max(20, q)` for items that can still gain
//! quality and `q` otherwise (as Exiled Exchange 2's `propAt20Quality` does). Quality scales
//! physical damage and defences only.

use serde::Serialize;

use super::text::scan_number;
use crate::model::Item;

/// Computed property values. `None` = the item does not show that property.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct DerivedStats {
    /// "Physical Damage: a-b" range.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub physical: Option<(f64, f64)>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub aps: Option<f64>,
    /// Critical hit chance in percent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub crit: Option<f64>,
    /// Physical DPS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdps: Option<f64>,
    /// Elemental (fire + cold + lightning) DPS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub edps: Option<f64>,
    /// Chaos DPS.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cdps: Option<f64>,
    /// Total DPS: pdps + edps + cdps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dps: Option<f64>,
    /// Physical DPS at 20% quality.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pdps_q20: Option<f64>,
    /// Total DPS with physical at 20% quality.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dps_q20: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub armour: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evasion: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub energy_shield: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub armour_q20: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evasion_q20: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub energy_shield_q20: Option<f64>,
    /// Block chance in percent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub block: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub spirit: Option<f64>,
}

/// Compute DPS and defence totals from `item.properties`. Pure; works on unenriched items.
pub fn derived_stats(item: &Item) -> DerivedStats {
    let mut d = DerivedStats::default();
    // Sums of average hit per damage type.
    let mut elemental: Option<f64> = None;
    let mut chaos: Option<f64> = None;

    for p in &item.properties {
        let v = p.value.as_str();
        match p.name.as_str() {
            "Physical Damage" => d.physical = damage_ranges(v).into_iter().next(),
            "Elemental Damage" | "Fire Damage" | "Cold Damage" | "Lightning Damage" => {
                let sum: f64 = damage_ranges(v).iter().map(|(a, b)| (a + b) / 2.0).sum();
                *elemental.get_or_insert(0.0) += sum;
            }
            "Chaos Damage" => {
                let sum: f64 = damage_ranges(v).iter().map(|(a, b)| (a + b) / 2.0).sum();
                *chaos.get_or_insert(0.0) += sum;
            }
            "Attacks per Second" => d.aps = first_number(v),
            "Critical Hit Chance" => d.crit = first_number(v),
            "Armour" => d.armour = first_number(v),
            "Evasion Rating" => d.evasion = first_number(v),
            "Energy Shield" => d.energy_shield = first_number(v),
            "Block chance" | "Block Chance" | "Chance to Block" => d.block = first_number(v),
            "Spirit" => d.spirit = first_number(v),
            _ => {}
        }
    }

    let q = quality_factor(item);
    if let Some(aps) = d.aps {
        let pdps = d.physical.map(|(a, b)| (a + b) / 2.0 * aps);
        let edps = elemental.map(|e| e * aps);
        let cdps = chaos.map(|c| c * aps);
        let other = edps.unwrap_or(0.0) + cdps.unwrap_or(0.0);
        if pdps.is_some() || edps.is_some() || cdps.is_some() {
            d.dps = Some(round1(pdps.unwrap_or(0.0) + other));
            d.dps_q20 = Some(round1(pdps.unwrap_or(0.0) * q + other));
        }
        d.pdps = pdps.map(round1);
        d.pdps_q20 = pdps.map(|p| round1(p * q));
        d.edps = edps.map(round1);
        d.cdps = cdps.map(round1);
    }
    d.armour_q20 = d.armour.map(|v| round1(v * q));
    d.evasion_q20 = d.evasion.map(|v| round1(v * q));
    d.energy_shield_q20 = d.energy_shield.map(|v| round1(v * q));
    d
}

/// Multiplier from the current quality to 20% quality (1 when the item cannot be changed
/// or already has 20% or more).
fn quality_factor(item: &Item) -> f64 {
    let q = f64::from(item.quality.unwrap_or(0));
    let modifiable = !(item.corrupted || item.mirrored || item.unmodifiable);
    let target = if modifiable { q.max(20.0) } else { q };
    (1.0 + target / 100.0) / (1.0 + q / 100.0)
}

/// "27-36 (fire), 9-13 (cold)" / "414-1,043" → [(27, 36), (9, 13)] / [(414, 1043)].
fn damage_ranges(v: &str) -> Vec<(f64, f64)> {
    v.split(", ")
        .filter_map(|part| {
            let part = part.trim();
            let (a, end) = scan_number(part, 0)?;
            let rest = part[end..].strip_prefix('-')?;
            let (b, _) = scan_number(rest, 0)?;
            Some((a, b))
        })
        .collect()
}

/// First number in a property value: "5.00%" → 5, "1,050" → 1050, "+25%" → 25.
fn first_number(v: &str) -> Option<f64> {
    let start = v.find(|c: char| c.is_ascii_digit())?;
    scan_number(v, start).map(|(n, _)| n)
}

fn round1(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ranges_and_numbers() {
        assert_eq!(damage_ranges("414-1,043"), vec![(414.0, 1043.0)]);
        assert_eq!(damage_ranges("27-36 (fire), 9-13 (cold)"), vec![(27.0, 36.0), (9.0, 13.0)]);
        assert_eq!(damage_ranges("garbage"), vec![]);
        assert_eq!(first_number("5.00%"), Some(5.0));
        assert_eq!(first_number("1,050"), Some(1050.0));
        assert_eq!(first_number("n/a"), None);
    }
}
