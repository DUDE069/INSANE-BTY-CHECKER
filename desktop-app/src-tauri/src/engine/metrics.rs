use crate::engine::models::{HealthCategory, HealthMetrics, PowerDirection};
use std::collections::VecDeque;

const ETA_WINDOW_SIZE: usize = 10;

/// Computes exact health percentage, clamped visual ring value, wear level, and status category.
///
/// A missing *or zero* capacity on either side is genuinely unknown: returning
/// `0 % — Replace Soon` for a firmware that simply did not report Full Charge
/// Capacity is the single most misleading bug in battery tools, so it is
/// treated as [`HealthCategory::Unknown`] instead.
pub fn compute_health_metrics(
    designed_capacity: Option<u32>,
    full_charged_capacity: Option<u32>,
) -> HealthMetrics {
    match (designed_capacity, full_charged_capacity) {
        (Some(design), Some(full)) if design > 0 && full > 0 => {
            let raw = (full as f64 / design as f64) * 100.0;
            let raw_rounded = (raw * 10.0).round() / 10.0;
            let visual = raw.clamp(0.0, 100.0);
            let visual_rounded = (visual * 10.0).round() / 10.0;
            let wear = (100.0 - raw).max(0.0);
            let wear_rounded = (wear * 10.0).round() / 10.0;
            let over_provisioned = raw > 100.0;

            let (category, status_label) = if raw >= 80.0 {
                (HealthCategory::Healthy, "Healthy".to_string())
            } else if raw >= 60.0 {
                (HealthCategory::Fair, "Fair".to_string())
            } else {
                (HealthCategory::ReplaceSoon, "Replace Soon".to_string())
            };

            HealthMetrics {
                raw_health_pct: Some(raw_rounded),
                visual_health_pct: visual_rounded,
                wear_level_pct: Some(wear_rounded),
                over_provisioned,
                static_fcc_suspected: false,
                ec_reports_no_fade: false,
                category,
                status_label,
            }
        }
        _ => HealthMetrics {
            raw_health_pct: None,
            visual_health_pct: 0.0,
            wear_level_pct: None,
            over_provisioned: false,
            static_fcc_suspected: false,
            ec_reports_no_fade: false,
            category: HealthCategory::Unknown,
            status_label: "Unknown".to_string(),
        },
    }
}

/// True when the embedded controller keeps reporting `FullChargeCapacity ==
/// DesignCapacity` even though the pack has clearly been cycled. The UI uses
/// this for a subtle "firmware is not exposing wear" tooltip instead of
/// claiming a several-year-old battery is factory-fresh.
pub fn ec_reports_no_fade(
    designed_capacity: Option<u32>,
    full_charged_capacity: Option<u32>,
    cycle_count: Option<u32>,
    has_prior_usage: bool,
) -> bool {
    let identical = matches!(
        (designed_capacity, full_charged_capacity),
        (Some(design), Some(full)) if design > 0 && design == full
    );
    let cycles = cycle_count.map(|count| count > 0).unwrap_or(false);
    identical && (cycles || has_prior_usage)
}

/// Converts tenths of a degree Kelvin to Celsius rounded to 1 decimal place.
pub fn tenths_kelvin_to_celsius(raw_tenths_kelvin: u32) -> Option<f64> {
    if raw_tenths_kelvin == 0 || raw_tenths_kelvin == u32::MAX {
        return None;
    }
    let celsius = (raw_tenths_kelvin as f64 / 10.0) - 273.15;
    if (-50.0..=150.0).contains(&celsius) {
        Some((celsius * 10.0).round() / 10.0)
    } else {
        None
    }
}

/// Interprets raw cycle count, returning None if unsupported by firmware.
pub fn normalize_cycle_count(
    raw_cycle: Option<u32>,
    wmi_supported: bool,
    has_prior_usage: bool,
) -> (Option<u32>, String) {
    match raw_cycle {
        None | Some(u32::MAX) => (None, "Not reported by firmware".to_string()),
        Some(0) if !wmi_supported || has_prior_usage => {
            (None, "Not reported by firmware".to_string())
        }
        Some(c) => (Some(c), c.to_string()),
    }
}

/// Rolling ring-buffer ETA smoother to prevent sudden CPU-spike runtime jumps.
#[derive(Debug, Default, Clone)]
pub struct EtaSmoother {
    last_direction: Option<PowerDirection>,
    samples_mw: VecDeque<f64>,
}

impl EtaSmoother {
    pub fn new() -> Self {
        Self {
            last_direction: None,
            samples_mw: VecDeque::with_capacity(ETA_WINDOW_SIZE),
        }
    }

    pub fn update(
        &mut self,
        direction: PowerDirection,
        rate_mw: Option<i32>,
        remaining_mwh: Option<u32>,
        full_charged_mwh: Option<u32>,
        firmware_eta_sec: Option<u32>,
    ) -> Option<u64> {
        if !matches!(
            direction,
            PowerDirection::Charging | PowerDirection::Discharging
        ) {
            self.last_direction = Some(direction);
            self.samples_mw.clear();
            return None;
        }

        if self.last_direction != Some(direction) {
            self.samples_mw.clear();
            self.last_direction = Some(direction);
        }

        if let Some(rate) = rate_mw {
            let abs_mw = rate.unsigned_abs() as f64;
            if abs_mw > 50.0 && abs_mw < 500_000.0 {
                if self.samples_mw.len() >= ETA_WINDOW_SIZE {
                    self.samples_mw.pop_front();
                }
                self.samples_mw.push_back(abs_mw);
            }
        }

        if !self.samples_mw.is_empty() {
            let avg_mw: f64 = self.samples_mw.iter().sum::<f64>() / self.samples_mw.len() as f64;
            if avg_mw > 0.0 {
                match (direction, remaining_mwh, full_charged_mwh) {
                    (PowerDirection::Discharging, Some(rem), _) => {
                        let hours = rem as f64 / avg_mw;
                        return Some((hours * 3600.0).round() as u64);
                    }
                    (PowerDirection::Charging, Some(rem), Some(full)) if full >= rem => {
                        let missing = (full - rem) as f64;
                        let hours = missing / avg_mw;
                        return Some((hours * 3600.0).round() as u64);
                    }
                    _ => {}
                }
            }
        }

        firmware_eta_sec.map(|s| s as u64)
    }
}

/// Parses ISO-8601 duration strings emitted by Windows `powercfg` (e.g., `PT5H33M39S`, `P1DT21H9M8S`).
pub fn parse_iso8601_duration_seconds(input: &str) -> Option<u64> {
    let trimmed = input.trim();
    if !trimmed.starts_with('P') {
        return None;
    }
    let rest = &trimmed[1..];
    let (date_part, time_part) = match rest.split_once('T') {
        Some((d, t)) => (d, Some(t)),
        None => (rest, None),
    };

    let mut total_secs: u64 = 0;
    if !date_part.is_empty() {
        let mut num_buf = String::new();
        for ch in date_part.chars() {
            if ch.is_ascii_digit() {
                num_buf.push(ch);
            } else {
                let val: u64 = num_buf.parse().ok()?;
                num_buf.clear();
                match ch {
                    'D' => total_secs = total_secs.saturating_add(val * 86_400),
                    'W' => total_secs = total_secs.saturating_add(val * 7 * 86_400),
                    'M' => total_secs = total_secs.saturating_add(val * 30 * 86_400),
                    'Y' => total_secs = total_secs.saturating_add(val * 365 * 86_400),
                    _ => return None,
                }
            }
        }
    }

    if let Some(tp) = time_part {
        let mut num_buf = String::new();
        for ch in tp.chars() {
            if ch.is_ascii_digit() || ch == '.' {
                num_buf.push(ch);
            } else {
                let val: f64 = num_buf.parse().ok()?;
                num_buf.clear();
                match ch {
                    'H' => total_secs = total_secs.saturating_add((val * 3600.0).round() as u64),
                    'M' => total_secs = total_secs.saturating_add((val * 60.0).round() as u64),
                    'S' => total_secs = total_secs.saturating_add(val.round() as u64),
                    _ => return None,
                }
            }
        }
    }

    Some(total_secs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_thresholds_and_over_provisioning() {
        let healthy = compute_health_metrics(Some(70000), Some(63000));
        assert_eq!(healthy.raw_health_pct, Some(90.0));
        assert_eq!(healthy.wear_level_pct, Some(10.0));
        assert_eq!(healthy.category, HealthCategory::Healthy);
        assert!(!healthy.over_provisioned);

        let fair = compute_health_metrics(Some(50000), Some(36000));
        assert_eq!(fair.raw_health_pct, Some(72.0));
        assert_eq!(fair.category, HealthCategory::Fair);

        let poor = compute_health_metrics(Some(50000), Some(25000));
        assert_eq!(poor.raw_health_pct, Some(50.0));
        assert_eq!(poor.category, HealthCategory::ReplaceSoon);

        let over = compute_health_metrics(Some(69993), Some(71400));
        assert!(over.raw_health_pct.unwrap() > 100.0);
        assert_eq!(over.visual_health_pct, 100.0);
        assert_eq!(over.wear_level_pct, Some(0.0));
        assert!(over.over_provisioned);
    }

    #[test]
    fn zero_or_missing_full_capacity_is_unknown_not_replace_soon() {
        let zero_full = compute_health_metrics(Some(50000), Some(0));
        assert_eq!(zero_full.category, HealthCategory::Unknown);
        assert_eq!(zero_full.raw_health_pct, None);
        assert_eq!(zero_full.wear_level_pct, None);
        assert_eq!(zero_full.status_label, "Unknown");

        let zero_design = compute_health_metrics(Some(0), Some(50000));
        assert_eq!(zero_design.category, HealthCategory::Unknown);

        let missing = compute_health_metrics(None, Some(50000));
        assert_eq!(missing.category, HealthCategory::Unknown);
        assert_eq!(missing.status_label, "Unknown");
    }

    #[test]
    fn over_provisioned_fixture_matches_spec() {
        let over = compute_health_metrics(Some(50000), Some(52000));
        assert!(over.over_provisioned);
        assert_eq!(over.visual_health_pct, 100.0);
        assert_eq!(over.wear_level_pct, Some(0.0));
        assert_eq!(over.raw_health_pct, Some(104.0));
    }

    #[test]
    fn ec_no_fade_requires_identical_capacity_and_usage_evidence() {
        assert!(ec_reports_no_fade(Some(69993), Some(69993), Some(145), false));
        assert!(ec_reports_no_fade(Some(69993), Some(69993), None, true));
        // No evidence of use -> plain "static FCC" case, not EC fade masking.
        assert!(!ec_reports_no_fade(Some(69993), Some(69993), Some(0), false));
        // Real degradation is not "no fade".
        assert!(!ec_reports_no_fade(Some(69993), Some(62994), Some(145), true));
    }

    #[test]
    fn kelvin_to_celsius_conversion() {
        assert_eq!(tenths_kelvin_to_celsius(3032), Some(30.1));
        assert_eq!(tenths_kelvin_to_celsius(0), None);
        assert_eq!(tenths_kelvin_to_celsius(u32::MAX), None);
    }

    #[test]
    fn cycle_count_missing_edge_case() {
        let (val, label) = normalize_cycle_count(Some(0), false, true);
        assert_eq!(val, None);
        assert_eq!(label, "Not reported by firmware");

        let (val2, label2) = normalize_cycle_count(Some(142), true, true);
        assert_eq!(val2, Some(142));
        assert_eq!(label2, "142");
    }

    #[test]
    fn smoothed_eta_averages_power_draw() {
        let mut smoother = EtaSmoother::new();
        smoother.update(
            PowerDirection::Discharging,
            Some(-10_000),
            Some(40_000),
            Some(50_000),
            None,
        );
        let eta = smoother.update(
            PowerDirection::Discharging,
            Some(-30_000),
            Some(40_000),
            Some(50_000),
            None,
        );
        // Avg rate = 20,000 mW -> 40,000 / 20,000 = 2.0h = 7200s
        assert_eq!(eta, Some(7200));
    }

    #[test]
    fn parses_windows_iso_duration() {
        assert_eq!(parse_iso8601_duration_seconds("PT5H33M39S"), Some(20019));
        assert_eq!(
            parse_iso8601_duration_seconds("P1DT21H9M8S"),
            Some(86400 + 21 * 3600 + 9 * 60 + 8)
        );
        assert_eq!(parse_iso8601_duration_seconds("invalid"), None);
    }
}
