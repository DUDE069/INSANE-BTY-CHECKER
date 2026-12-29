pub mod diagnostics;
pub mod historical;
pub mod metrics;
pub mod models;
pub mod power_path;
pub mod tier1_ioctl;
pub mod tier1_ntpower;
pub mod tier2_wmi;
pub mod tier3_powercfg;

use crate::engine::diagnostics::{DiagnosticEntry, DiagnosticLog};
use crate::engine::metrics::{
    compute_health_metrics, ec_reports_no_fade, normalize_cycle_count, EtaSmoother,
};
use crate::engine::models::{
    AggregateSummary, BatterySnapshot, BatteryUnit, DiagnosticNotice, HistoricalFacts,
    HistoricalReport, LiveBatterySnapshot, LiveTelemetryTick, PowerCfgBatteryMeta, PowerCfgStatus,
    PowerDirection, PrivilegeInfo, StaticBatteryInfo, SystemPowerSummary, TierStatusSummary,
};
use crate::engine::power_path::{PowerPathTracker, RateSource, TelemetryInput};
use crate::engine::tier1_ioctl::{Tier1Battery, Tier1Service};
use crate::engine::tier1_ntpower::NtPowerBatteryState;
use crate::engine::tier2_wmi::{Tier2BatteryRaw, Tier2Service};
use std::collections::HashMap;
use std::time::Instant;

/// Static identity/spec data changes only when the hardware does. It is
/// rebuilt when the interface signature (path + battery tag set) changes, the
/// successful history revision changes, or a manual refresh is requested.
struct CachedStaticSpecs {
    specs: Vec<StaticBatteryInfo>,
    signature: String,
    #[allow(dead_code)]
    loaded_at: Instant,
    #[allow(dead_code)]
    refresh_count: u64,
}

pub struct BatteryEngine {
    eta_smoothers: HashMap<usize, EtaSmoother>,
    aggregate_eta_smoother: EtaSmoother,
    unit_power_path: HashMap<usize, PowerPathTracker>,
    aggregate_power_path: PowerPathTracker,
    tier1: Tier1Service,
    tier2: Tier2Service,
    tier2_static: Option<crate::engine::tier2_wmi::Tier2StaticResult>,
    static_specs: Option<CachedStaticSpecs>,
    force_static_refresh: bool,
    diagnostics: DiagnosticLog,
    last_tier1_signature: String,
    static_rebuild_count: u64,
}

impl Default for BatteryEngine {
    fn default() -> Self {
        Self::new(DiagnosticLog::new())
    }
}

impl BatteryEngine {
    pub fn new(diagnostics: DiagnosticLog) -> Self {
        Self {
            eta_smoothers: HashMap::new(),
            aggregate_eta_smoother: EtaSmoother::new(),
            unit_power_path: HashMap::new(),
            aggregate_power_path: PowerPathTracker::new(),
            tier1: Tier1Service::new(diagnostics.clone()),
            tier2: Tier2Service::new(diagnostics.clone()),
            tier2_static: None,
            static_specs: None,
            force_static_refresh: false,
            diagnostics,
            last_tier1_signature: String::new(),
            static_rebuild_count: 0,
        }
    }

    pub fn diagnostics(&self) -> &DiagnosticLog {
        &self.diagnostics
    }

    /// Manual refresh: drop the static spec cache and re-read Tier 2 / Tier 1
    /// static data on the next tick. Also resets bypass hysteresis because the
    /// user explicitly asked for a fresh view.
    pub fn invalidate_static_cache(&mut self) {
        self.force_static_refresh = true;
        self.static_specs = None;
        self.unit_power_path.clear();
        self.aggregate_power_path.reset();
    }

    /// Fast live poll (1.5 s visible / 10 s hidden). Never touches `powercfg`;
    /// only queries WMI when both IOCTL *and* `CallNtPowerInformation` fail.
    pub fn collect_live(
        &mut self,
        privilege: &PrivilegeInfo,
        historical: Option<&HistoricalFacts>,
        history_revision: u64,
    ) -> LiveBatterySnapshot {
        let now = Instant::now();
        let tier1 = self.tier1.collect();

        // --- Static cadence -----------------------------------------------------
        let manual = std::mem::take(&mut self.force_static_refresh);
        let must_reload_tier2 = manual || tier1.reenumerated;
        if self.tier2_static.is_none() || must_reload_tier2 {
            self.tier2_static = Some(if self.tier2_static.is_some() {
                self.tier2.refresh_static()
            } else {
                self.tier2.load_static()
            });
        }

        // --- Tier 1.5: zero-overhead NtPower fallback ---------------------------
        let needs_ntpower = tier1.batteries.is_empty()
            || tier1
                .batteries
                .iter()
                .any(|battery| !battery.status_available || battery.rate_mw.is_none());
        let nt_state = if needs_ntpower {
            tier1_ntpower::query_system_battery_state()
        } else {
            None
        };
        let ntpower_status = if !needs_ntpower {
            "Not needed (IOCTL status healthy)".to_string()
        } else if nt_state.is_some() {
            "Active (CallNtPowerInformation fallback)".to_string()
        } else {
            "Unavailable".to_string()
        };

        // --- Tier 2 live: last resort only --------------------------------------
        let tier1_live_broken = tier1.batteries.is_empty()
            || tier1
                .batteries
                .iter()
                .all(|battery| !battery.status_available);
        let needs_live_fallback = tier1_live_broken && nt_state.is_none();
        let t2_live = if needs_live_fallback {
            self.tier2.poll_live().batteries
        } else {
            Vec::new()
        };

        // Borrow the cached inventory instead of cloning it on every tick.
        let (t2_merged, t2_status_message) = match self.tier2_static.as_ref() {
            Some(cached) => (
                overlay_tier2_live(&cached.batteries, &t2_live),
                cached.status_message.clone(),
            ),
            None => (t2_live, String::new()),
        };

        let empty_meta: &[PowerCfgBatteryMeta] = &[];
        let t3_batteries = historical
            .map(|facts| facts.batteries.as_slice())
            .unwrap_or(empty_meta);
        let hist_has_usage = historical.map(|facts| facts.has_usage).unwrap_or(false);
        let history_static = historical
            .map(|facts| facts.capacity_history_static)
            .unwrap_or(true);

        let aligned = align_batteries(
            &tier1.batteries,
            &t2_merged,
            t3_batteries,
            tier1.device_signature.as_str(),
        );

        // --- Static spec cache --------------------------------------------------
        let signature = format!("{}|rev{}", tier1.device_signature, history_revision);
        let signature_changed = self
            .static_specs
            .as_ref()
            .map(|cached| cached.signature != signature)
            .unwrap_or(true);
        if manual || signature_changed {
            if self.last_tier1_signature != tier1.device_signature {
                // Battery swapped / count changed: drop stale live state.
                self.unit_power_path.clear();
                self.aggregate_power_path.reset();
                self.eta_smoothers.clear();
                self.last_tier1_signature = tier1.device_signature.clone();
            }
            let specs = aligned
                .iter()
                .enumerate()
                .map(|(index, row)| {
                    build_static_info(
                        index,
                        row.t1.and_then(|i| tier1.batteries.get(i)),
                        row.t2.and_then(|i| t2_merged.get(i)),
                        row.t3.and_then(|i| t3_batteries.get(i)),
                    )
                })
                .collect();
            self.static_rebuild_count += 1;
            self.static_specs = Some(CachedStaticSpecs {
                specs,
                signature,
                loaded_at: now,
                refresh_count: self.static_rebuild_count,
            });
        }

        let single_battery = aligned.len() == 1;
        let mut units = Vec::with_capacity(aligned.len());
        let mut telemetry = Vec::with_capacity(aligned.len());

        for (index, row) in aligned.iter().enumerate() {
            let t1 = row.t1.and_then(|i| tier1.batteries.get(i));
            let t2 = row.t2.and_then(|i| t2_merged.get(i));
            let t3 = row.t3.and_then(|i| t3_batteries.get(i));
            // `SYSTEM_BATTERY_STATE` is machine-wide: only map it onto a pack
            // when there is exactly one battery to attribute it to.
            let nt = if single_battery {
                nt_state.as_ref()
            } else {
                None
            };
            let smoother = self.eta_smoothers.entry(index).or_default();
            let (unit, resolved) = build_battery_unit(
                index,
                BatterySources {
                    t1,
                    t2,
                    t3,
                    ntpower: nt,
                    system_power: tier1.system_power.as_ref(),
                },
                hist_has_usage,
                history_static,
                smoother,
            );

            let tracker = self.unit_power_path.entry(index).or_default();
            let power_path = tracker.update(
                &TelemetryInput {
                    battery_present: true,
                    ac_online: resolved.ac_online,
                    charging: resolved.charging,
                    discharging: resolved.discharging,
                    critical: resolved.critical,
                    rate_mw: resolved.rate_mw,
                    rate_source: resolved.rate_source,
                    remaining_mwh: if resolved.relative_capacity {
                        None
                    } else {
                        resolved.remaining
                    },
                    charge_pct: resolved.charge_pct,
                },
                now,
            );

            telemetry.push(LiveTelemetryTick {
                index,
                remaining_capacity_mwh: resolved.remaining,
                full_charged_capacity_mwh: resolved.full,
                rate_mw: resolved.rate_mw,
                voltage_mv: resolved.voltage_mv,
                temperature_c: resolved.temperature_c,
                ac_online: resolved.ac_online,
                charging: resolved.charging,
                discharging: resolved.discharging,
                critical: resolved.critical,
                rate_source: resolved.rate_source,
                power_path: power_path.clone(),
            });
            units.push(unit);
        }

        let has_battery = !units.is_empty();
        let aggregate = build_aggregate(
            &units,
            &tier1.system_power,
            &mut self.aggregate_eta_smoother,
            has_battery,
        );

        let aggregate_power_path = self.aggregate_power_path.update(
            &TelemetryInput {
                battery_present: has_battery,
                ac_online: Some(aggregate.ac_online),
                charging: Some(aggregate.power_direction == PowerDirection::Charging),
                discharging: Some(aggregate.power_direction == PowerDirection::Discharging),
                critical: Some(aggregate.power_direction == PowerDirection::Critical),
                rate_mw: aggregate
                    .total_power_w
                    .map(|watts| (watts * 1000.0).round() as i32),
                rate_source: aggregate.rate_source,
                remaining_mwh: if aggregate.relative_capacity {
                    None
                } else {
                    aggregate
                        .total_remaining_capacity
                        .and_then(|value| u32::try_from(value).ok())
                },
                charge_pct: aggregate.charge_percent,
            },
            now,
        );

        let mut notices = Vec::new();
        if privilege.no_admin_flag || !privilege.is_elevated {
            notices.push(DiagnosticNotice {
                severity: "warning".to_string(),
                code: "NON_ELEVATED_MODE".to_string(),
                message: "Running without Administrator elevation: ROOT\\WMI and protected powercfg queries may be restricted. Core Win32 telemetry remains active.".to_string(),
            });
        }
        if units.iter().any(|unit| unit.relative_capacity)
            && units.iter().any(|unit| !unit.relative_capacity)
        {
            notices.push(DiagnosticNotice {
                severity: "info".to_string(),
                code: "MIXED_CAPACITY_UNITS".to_string(),
                message: "Batteries report capacity in different units (relative vs mWh). Aggregate capacities and health are intentionally left blank; per-battery values remain accurate.".to_string(),
            });
        }

        if let Some(status) = historical.and_then(|facts| facts.status.as_ref()) {
            match status {
                PowerCfgStatus::DpsDisabled {
                    error_code,
                    title,
                    remediation,
                } => {
                    notices.push(DiagnosticNotice {
                        severity: "error".to_string(),
                        code: error_code.clone(),
                        message: format!("{title}: {remediation}"),
                    });
                }
                PowerCfgStatus::AccessDenied { message } => {
                    notices.push(DiagnosticNotice {
                        severity: "warning".to_string(),
                        code: "POWERCFG_ACCESS_DENIED".to_string(),
                        message: message.clone(),
                    });
                }
                PowerCfgStatus::Unavailable { message } => {
                    notices.push(DiagnosticNotice {
                        severity: "info".to_string(),
                        code: "POWERCFG_UNAVAILABLE".to_string(),
                        message: message.clone(),
                    });
                }
                PowerCfgStatus::Available => {}
            }
        }

        let tier3_status = match historical.and_then(|facts| facts.status.as_ref()) {
            Some(PowerCfgStatus::Available) => "Parsed XML report".to_string(),
            Some(PowerCfgStatus::DpsDisabled { .. }) => "Error 0x422 (DPS disabled)".to_string(),
            Some(PowerCfgStatus::AccessDenied { .. }) => "Access denied".to_string(),
            Some(PowerCfgStatus::Unavailable { .. }) => "Unavailable".to_string(),
            None => "Loading in background".to_string(),
        };

        let static_specs = self
            .static_specs
            .as_ref()
            .map(|cached| cached.specs.clone())
            .unwrap_or_default();

        LiveBatterySnapshot {
            timestamp_utc: chrono::Utc::now().to_rfc3339(),
            privilege: privilege.clone(),
            system_power: tier1.system_power,
            aggregate,
            batteries: units,
            static_specs,
            telemetry,
            power_path: aggregate_power_path,
            history_revision,
            notices,
            diagnostics: self.diagnostics.snapshot(),
            tier_status: TierStatusSummary {
                tier1_ioctl: tier1.status_message,
                tier1_ntpower: ntpower_status,
                tier2_wmi: t2_status_message,
                tier3_powercfg: tier3_status,
            },
        }
    }

    /// Full snapshot (live + historical) used by exports.
    pub fn collect_snapshot(
        &mut self,
        privilege: PrivilegeInfo,
        historical: Option<HistoricalFacts>,
        full_historical: Option<HistoricalReport>,
    ) -> BatterySnapshot {
        let revision = full_historical
            .as_ref()
            .map(|report| report.revision)
            .unwrap_or(0);
        let live = self.collect_live(&privilege, historical.as_ref(), revision);
        BatterySnapshot::from_live(live, full_historical)
    }

    pub fn diagnostics_snapshot(&self) -> Vec<DiagnosticEntry> {
        self.diagnostics.snapshot()
    }
}

/// Overlays live WMI values onto the cached static inventory without erasing
/// fields the live query did not return.
fn overlay_tier2_live(
    static_batteries: &[Tier2BatteryRaw],
    live: &[Tier2BatteryRaw],
) -> Vec<Tier2BatteryRaw> {
    if static_batteries.is_empty() {
        return live.to_vec();
    }

    let mut merged = static_batteries.to_vec();
    for (index, item) in live.iter().enumerate() {
        let target = item
            .instance_name
            .as_ref()
            .and_then(|instance| {
                merged
                    .iter()
                    .position(|cached| cached.instance_name.as_ref() == Some(instance))
            })
            .unwrap_or(index);

        while merged.len() <= target {
            merged.push(Tier2BatteryRaw::default());
        }
        let cached = &mut merged[target];
        if item.remaining_capacity.is_some() {
            cached.remaining_capacity = item.remaining_capacity;
        }
        if item.voltage_mv.is_some() {
            cached.voltage_mv = item.voltage_mv;
        }
        if item.rate_mw.is_some() {
            cached.rate_mw = item.rate_mw;
        }
        if item.estimated_runtime_sec.is_some() {
            cached.estimated_runtime_sec = item.estimated_runtime_sec;
        }
        if item.ac_online.is_some() {
            cached.ac_online = item.ac_online;
        }
        if item.charging.is_some() {
            cached.charging = item.charging;
        }
        if item.discharging.is_some() {
            cached.discharging = item.discharging;
        }
        if item.critical.is_some() {
            cached.critical = item.critical;
        }
    }
    merged
}

#[derive(Debug, Clone, Copy)]
struct AlignedRow {
    t1: Option<usize>,
    t2: Option<usize>,
    t3: Option<usize>,
}

fn normalized(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| value.to_ascii_lowercase())
}

fn key_eq(left: Option<&str>, right: Option<&str>) -> bool {
    match (normalized(left), normalized(right)) {
        (Some(left), Some(right)) => left == right,
        _ => false,
    }
}

fn device_match(
    name_a: Option<&str>,
    manufacturer_a: Option<&str>,
    name_b: Option<&str>,
    manufacturer_b: Option<&str>,
) -> bool {
    let (Some(name_a), Some(name_b)) = (normalized(name_a), normalized(name_b)) else {
        return false;
    };
    if name_a != name_b {
        return false;
    }
    match (normalized(manufacturer_a), normalized(manufacturer_b)) {
        (Some(a), Some(b)) => a == b,
        _ => true,
    }
}

/// Identity match score: lower is better.
/// 1 = unique ID, 2 = serial number, 3 = normalized device name (+ manufacturer),
/// 4 = ACPI instance name.
fn match_tier2(t1: &Tier1Battery, t2: &Tier2BatteryRaw) -> Option<u8> {
    if key_eq(t1.unique_id.as_deref(), t2.unique_id.as_deref()) {
        return Some(1);
    }
    if key_eq(t1.serial_number.as_deref(), t2.serial_number.as_deref()) {
        return Some(2);
    }
    if device_match(
        t1.device_name.as_deref(),
        t1.manufacturer.as_deref(),
        t2.device_name.as_deref(),
        t2.manufacturer.as_deref(),
    ) {
        return Some(3);
    }
    if key_eq(t1.instance_name.as_deref(), t2.instance_name.as_deref()) {
        return Some(4);
    }
    None
}

fn match_tier3_from_tier1(t1: &Tier1Battery, t3: &PowerCfgBatteryMeta) -> Option<u8> {
    if key_eq(t1.unique_id.as_deref(), Some(t3.id.as_str())) {
        return Some(1);
    }
    if key_eq(t1.serial_number.as_deref(), Some(t3.serial_number.as_str())) {
        return Some(2);
    }
    if device_match(
        t1.device_name.as_deref(),
        t1.manufacturer.as_deref(),
        Some(t3.id.as_str()),
        Some(t3.manufacturer.as_str()),
    ) {
        return Some(3);
    }
    None
}

fn match_tier3_from_tier2(t2: &Tier2BatteryRaw, t3: &PowerCfgBatteryMeta) -> Option<u8> {
    if key_eq(t2.unique_id.as_deref(), Some(t3.id.as_str())) {
        return Some(1);
    }
    if key_eq(t2.serial_number.as_deref(), Some(t3.serial_number.as_str())) {
        return Some(2);
    }
    if device_match(
        t2.device_name.as_deref(),
        t2.manufacturer.as_deref(),
        Some(t3.id.as_str()),
        Some(t3.manufacturer.as_str()),
    ) {
        return Some(3);
    }
    None
}

/// Correlates batteries across tiers by hardware identity instead of array index.
/// Positional alignment is used only when every active tier reports exactly one
/// battery (or when no tier exposes any identity at all).
fn align_batteries(
    t1: &[Tier1Battery],
    t2: &[Tier2BatteryRaw],
    t3: &[PowerCfgBatteryMeta],
    tier1_signature: &str,
) -> Vec<AlignedRow> {
    let active_sizes: Vec<usize> = [t1.len(), t2.len(), t3.len()]
        .into_iter()
        .filter(|&size| size > 0)
        .collect();

    if active_sizes.len() >= 2 && active_sizes.iter().all(|&size| size == 1) {
        return vec![AlignedRow {
            t1: (t1.len() == 1).then_some(0),
            t2: (t2.len() == 1).then_some(0),
            t3: (t3.len() == 1).then_some(0),
        }];
    }

    // Tier 1 is the authoritative inventory: it is the only tier bound to a
    // live device handle. When it is empty the other tiers are the only source.
    if t1.is_empty() {
        let mut rows = Vec::new();
        let mut used_t3 = vec![false; t3.len()];
        for (index, battery) in t2.iter().enumerate() {
            let mut best_t3: Option<(u8, usize)> = None;
            for (candidate, other) in t3.iter().enumerate() {
                if used_t3[candidate] {
                    continue;
                }
                if let Some(score) = match_tier3_from_tier2(battery, other) {
                    if best_t3.map(|(best, _)| score < best).unwrap_or(true) {
                        best_t3 = Some((score, candidate));
                    }
                }
            }
            if let Some((_, candidate)) = best_t3 {
                used_t3[candidate] = true;
            }
            rows.push(AlignedRow {
                t1: None,
                t2: Some(index),
                t3: best_t3.map(|(_, candidate)| candidate),
            });
        }
        for (index, _) in t3.iter().enumerate() {
            if !used_t3[index] {
                rows.push(AlignedRow {
                    t1: None,
                    t2: None,
                    t3: Some(index),
                });
            }
        }
        return rows;
    }

    let mut used_t2 = vec![false; t2.len()];
    let mut used_t3 = vec![false; t3.len()];
    let mut rows = Vec::new();

    // If identities are entirely absent, fall back to positional alignment.
    let identity_available = tier1_signature_matches(t1, tier1_signature);

    for (index, battery) in t1.iter().enumerate() {
        let mut best_t2: Option<(u8, usize)> = None;
        for (candidate, other) in t2.iter().enumerate() {
            if used_t2[candidate] {
                continue;
            }
            if let Some(score) = match_tier2(battery, other) {
                if best_t2.map(|(best, _)| score < best).unwrap_or(true) {
                    best_t2 = Some((score, candidate));
                }
            }
        }

        let mut best_t3: Option<(u8, usize)> = None;
        for (candidate, other) in t3.iter().enumerate() {
            if used_t3[candidate] {
                continue;
            }
            if let Some(score) = match_tier3_from_tier1(battery, other) {
                if best_t3.map(|(best, _)| score < best).unwrap_or(true) {
                    best_t3 = Some((score, candidate));
                }
            }
        }

        if let Some((_, candidate)) = best_t2 {
            used_t2[candidate] = true;
        }
        if let Some((_, candidate)) = best_t3 {
            used_t3[candidate] = true;
        }
        rows.push(AlignedRow {
            t1: Some(index),
            t2: best_t2.map(|(_, candidate)| candidate),
            t3: best_t3.map(|(_, candidate)| candidate),
        });
    }

    for (index, battery) in t2.iter().enumerate() {
        if used_t2[index] {
            continue;
        }
        let mut best_t3: Option<(u8, usize)> = None;
        for (candidate, other) in t3.iter().enumerate() {
            if used_t3[candidate] {
                continue;
            }
            if let Some(score) = match_tier3_from_tier2(battery, other) {
                if best_t3.map(|(best, _)| score < best).unwrap_or(true) {
                    best_t3 = Some((score, candidate));
                }
            }
        }
        if let Some((_, candidate)) = best_t3 {
            used_t3[candidate] = true;
        }
        rows.push(AlignedRow {
            t1: None,
            t2: Some(index),
            t3: best_t3.map(|(_, candidate)| candidate),
        });
    }

    for (index, _) in t3.iter().enumerate() {
        if !used_t3[index] {
            rows.push(AlignedRow {
                t1: None,
                t2: None,
                t3: Some(index),
            });
        }
    }

    // Positional fallback: single-battery systems and packs with no identity
    // strings at all (some ACPI-only firmware) still merge correctly.
    if !identity_available && rows.len() > 1 {
        let mut positional = Vec::new();
        let count = rows.len();
        for index in 0..count {
            positional.push(AlignedRow {
                t1: (index < t1.len()).then_some(index),
                t2: (index < t2.len()).then_some(index),
                t3: (index < t3.len()).then_some(index),
            });
        }
        return positional;
    }

    rows
}

/// True when at least one Tier 1 battery exposes a usable hardware identity.
fn tier1_signature_matches(t1: &[Tier1Battery], _signature: &str) -> bool {
    t1.iter().any(|battery| {
        battery
            .unique_id
            .as_deref()
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
            || battery
                .serial_number
                .as_deref()
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false)
            || battery
                .device_name
                .as_deref()
                .map(|value| !value.trim().is_empty())
                .unwrap_or(false)
    })
}

fn first_positive(values: [Option<u32>; 4]) -> Option<u32> {
    values.into_iter().flatten().find(|&value| value > 0)
}

fn static_fcc_suspected(
    designed: Option<u32>,
    full: Option<u32>,
    cycle_count: Option<u32>,
    history_static: bool,
) -> bool {
    let identical = matches!((designed, full), (Some(design), Some(full)) if design > 0 && design == full);
    let no_cycles = cycle_count.map(|cycles| cycles == 0).unwrap_or(true);
    identical && no_cycles && history_static
}

struct BatterySources<'a> {
    t1: Option<&'a Tier1Battery>,
    t2: Option<&'a Tier2BatteryRaw>,
    t3: Option<&'a PowerCfgBatteryMeta>,
    ntpower: Option<&'a NtPowerBatteryState>,
    system_power: Option<&'a SystemPowerSummary>,
}

/// Live values resolved across every tier, kept separate from the presentation
/// struct so the bypass tracker sees tri-state flags instead of defaults.
struct ResolvedLive {
    remaining: Option<u32>,
    full: Option<u32>,
    rate_mw: Option<i32>,
    rate_source: RateSource,
    voltage_mv: Option<u32>,
    temperature_c: Option<f64>,
    ac_online: Option<bool>,
    charging: Option<bool>,
    discharging: Option<bool>,
    critical: Option<bool>,
    charge_pct: Option<f64>,
    relative_capacity: bool,
}

/// Builds the presentation identity/spec cache entry for one aligned battery.
fn build_static_info(
    index: usize,
    t1: Option<&Tier1Battery>,
    t2: Option<&Tier2BatteryRaw>,
    t3: Option<&PowerCfgBatteryMeta>,
) -> StaticBatteryInfo {
    let relative_capacity = t1
        .and_then(|battery| battery.relative_capacity)
        .or_else(|| t3.map(|battery| battery.relative_capacity))
        .unwrap_or(false);

    let designed_capacity = first_positive([
        t1.and_then(|battery| battery.designed_capacity),
        t2.and_then(|battery| battery.designed_capacity),
        t3.and_then(|battery| battery.design_capacity),
        None,
    ]);

    let id = t3
        .map(|battery| battery.id.clone())
        .or_else(|| t1.and_then(|battery| battery.device_name.clone()))
        .or_else(|| t2.and_then(|battery| battery.device_name.clone()))
        .unwrap_or_else(|| format!("Battery #{}", index + 1));

    let device_name = t1
        .and_then(|battery| battery.device_name.clone())
        .or_else(|| t2.and_then(|battery| battery.device_name.clone()))
        .unwrap_or_else(|| id.clone());

    let manufacturer = t1
        .and_then(|battery| battery.manufacturer.clone())
        .or_else(|| t2.and_then(|battery| battery.manufacturer.clone()))
        .or_else(|| {
            t3.map(|battery| battery.manufacturer.clone())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "Not reported".to_string());

    let serial_number = t1
        .and_then(|battery| battery.serial_number.clone())
        .or_else(|| t2.and_then(|battery| battery.serial_number.clone()))
        .or_else(|| {
            t3.map(|battery| battery.serial_number.clone())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_default();

    let unique_id = t1
        .and_then(|battery| battery.unique_id.clone())
        .or_else(|| t2.and_then(|battery| battery.unique_id.clone()))
        .unwrap_or_default();

    let manufacture_date = t1
        .and_then(|battery| battery.manufacture_date.clone())
        .or_else(|| t3.and_then(|battery| battery.manufacture_date.clone()));

    let chemistry = t1
        .and_then(|battery| battery.chemistry.clone())
        .or_else(|| t2.and_then(|battery| battery.chemistry.clone()))
        .or_else(|| {
            t3.map(|battery| battery.chemistry.clone())
                .filter(|value| !value.is_empty())
        })
        .unwrap_or_else(|| "Unknown".to_string());

    StaticBatteryInfo {
        index,
        id,
        device_name,
        manufacturer,
        serial_number,
        unique_id,
        chemistry,
        manufacture_date,
        design_capacity: designed_capacity,
        relative_capacity,
    }
}

fn build_battery_unit(
    index: usize,
    sources: BatterySources<'_>,
    hist_has_usage: bool,
    history_static: bool,
    smoother: &mut EtaSmoother,
) -> (BatteryUnit, ResolvedLive) {
    let BatterySources {
        t1,
        t2,
        t3,
        ntpower,
        system_power,
    } = sources;

    let relative_capacity = t1
        .and_then(|battery| battery.relative_capacity)
        .or_else(|| t3.map(|battery| battery.relative_capacity))
        .unwrap_or(false);
    let unit_label = if relative_capacity {
        "rel. units".to_string()
    } else {
        "mWh".to_string()
    };

    // Zero-valued capacities never shadow a valid fallback tier.
    let designed = first_positive([
        t1.and_then(|battery| battery.designed_capacity),
        t2.and_then(|battery| battery.designed_capacity),
        t3.and_then(|battery| battery.design_capacity),
        None,
    ]);
    let mut full = first_positive([
        t1.and_then(|battery| battery.full_charged_capacity),
        t2.and_then(|battery| battery.full_charged_capacity),
        t3.and_then(|battery| battery.full_charge_capacity),
        None,
    ]);
    if full.is_none() && !relative_capacity {
        // `SYSTEM_BATTERY_STATE.MaxCapacity` is the EC's last-full-charge value.
        full = ntpower.and_then(|state| state.max_capacity_mwh);
    }

    // Remaining capacity `0` is meaningful (fully drained), so keep it.
    let remaining = if relative_capacity {
        t1.and_then(|battery| battery.remaining_capacity)
            .or_else(|| t2.and_then(|battery| battery.remaining_capacity))
    } else {
        t1.and_then(|battery| battery.remaining_capacity)
            .or_else(|| t2.and_then(|battery| battery.remaining_capacity))
            .or_else(|| ntpower.and_then(|state| state.remaining_mwh))
    };

    let charge_percent = match (remaining, full) {
        (Some(remaining), Some(full)) if full > 0 => {
            let percent = ((remaining as f64 / full as f64) * 100.0).clamp(0.0, 100.0);
            Some((percent * 10.0).round() / 10.0)
        }
        _ => system_power
            .and_then(|power| power.battery_life_percent)
            .map(|percent| percent as f64),
    };

    // Cycle count `0` from Tier 1 firmware is lower priority than a real value
    // from WMI/powercfg, so `first_positive` skips zeros for every tier.
    let raw_cycle = first_positive([
        t1.and_then(|battery| battery.cycle_count),
        t2.and_then(|battery| battery.cycle_count),
        t3.and_then(|battery| battery.cycle_count),
        None,
    ]);
    let wmi_cycle_supported = t2
        .map(|battery| battery.cycle_count_supported)
        .unwrap_or(false);
    let (cycle_count, cycle_count_display) =
        normalize_cycle_count(raw_cycle, wmi_cycle_supported, hist_has_usage);

    let voltage_mv = first_positive([
        t1.and_then(|battery| battery.voltage_mv),
        t2.and_then(|battery| battery.voltage_mv),
        None,
        None,
    ]);
    let voltage_v = voltage_mv.map(|mv| ((mv as f64 / 1000.0) * 100.0).round() / 100.0);

    // Rate precedence: IOCTL status -> NtPower -> WMI fallback. Zero is valid on
    // AC idle and never filtered out.
    let (rate_mw, rate_source) = if let Some(rate) = t1.and_then(|battery| battery.rate_mw) {
        (Some(rate), RateSource::HardwareIoctl)
    } else if let Some(rate) = ntpower.and_then(|state| state.rate_mw) {
        (Some(rate), RateSource::NtPowerApi)
    } else if let Some(rate) = t2.and_then(|battery| battery.rate_mw) {
        (Some(rate), RateSource::WmiFallback)
    } else {
        (None, RateSource::Unavailable)
    };
    let power_w = if relative_capacity {
        None
    } else {
        rate_mw.map(|mw| ((mw as f64 / 1000.0) * 10.0).round() / 10.0)
    };

    // Flags stay tri-state until the very end so a failed IOCTL never masks a
    // working lower tier with `false`.
    let ac_online = t1
        .and_then(|battery| battery.ac_online)
        .or_else(|| ntpower.map(|state| state.ac_online))
        .or_else(|| t2.and_then(|battery| battery.ac_online))
        .or_else(|| system_power.map(|power| power.ac_line_online));
    let charging = t1
        .and_then(|battery| battery.charging)
        .or_else(|| ntpower.map(|state| state.charging))
        .or_else(|| t2.and_then(|battery| battery.charging));
    let discharging = t1
        .and_then(|battery| battery.discharging)
        .or_else(|| ntpower.map(|state| state.discharging))
        .or_else(|| t2.and_then(|battery| battery.discharging));
    let critical = t1
        .and_then(|battery| battery.critical)
        .or_else(|| t2.and_then(|battery| battery.critical));
    let flags_known = charging.is_some() || discharging.is_some();

    let (power_direction, power_state_label) = if critical == Some(true) {
        (PowerDirection::Critical, "Critical".to_string())
    } else if charging == Some(true) {
        (PowerDirection::Charging, "Charging".to_string())
    } else if discharging == Some(true) {
        (PowerDirection::Discharging, "Discharging".to_string())
    } else if ac_online == Some(true) {
        (PowerDirection::IdleAc, "AC Power (Idle)".to_string())
    } else {
        (PowerDirection::Unknown, "Unknown".to_string())
    };

    let firmware_eta_seconds = t1
        .and_then(|battery| battery.estimated_time_sec)
        .or_else(|| t2.and_then(|battery| battery.estimated_runtime_sec))
        .or_else(|| ntpower.and_then(|state| state.estimated_time_sec))
        .or_else(|| system_power.and_then(|power| power.battery_life_time_sec));

    let smoothed_eta_seconds = if relative_capacity {
        firmware_eta_seconds.map(|seconds| seconds as u64)
    } else {
        smoother.update(
            power_direction,
            rate_mw,
            remaining,
            full,
            firmware_eta_seconds,
        )
    };

    let temperature_c = t1.and_then(|battery| battery.temperature_c);
    let temperature_display = match temperature_c {
        Some(celsius) => format!("{celsius:.1} °C"),
        None => "Not reported by firmware".to_string(),
    };

    let mut health = compute_health_metrics(designed, full);
    health.static_fcc_suspected = static_fcc_suspected(designed, full, cycle_count, history_static);
    health.ec_reports_no_fade =
        ec_reports_no_fade(designed, full, cycle_count, hist_has_usage);

    let identity = build_static_info(index, t1, t2, t3);
    let mut sources_used = Vec::new();
    if t1.is_some() {
        sources_used.push("Tier 1 (Win32 IOCTL)".to_string());
    }
    if ntpower.is_some() {
        sources_used.push("Tier 1.5 (NtPower)".to_string());
    }
    if t2.is_some() {
        sources_used.push("Tier 2 (WMI)".to_string());
    }
    if t3.is_some() {
        sources_used.push("Tier 3 (powercfg XML)".to_string());
    }

    let unit = BatteryUnit {
        index,
        id: identity.id,
        device_name: identity.device_name,
        manufacturer: identity.manufacturer,
        serial_number: identity.serial_number,
        manufacture_date: identity.manufacture_date,
        chemistry: identity.chemistry,
        relative_capacity,
        unit_label,
        designed_capacity: designed,
        full_charged_capacity: full,
        remaining_capacity: remaining,
        charge_percent,
        cycle_count,
        cycle_count_display,
        voltage_mv,
        voltage_v,
        rate_mw,
        power_w,
        rate_source,
        temperature_c,
        temperature_display,
        firmware_eta_seconds,
        smoothed_eta_seconds,
        power_state_label,
        power_direction,
        ac_online: ac_online.unwrap_or(false),
        charging: charging.unwrap_or(false),
        discharging: discharging.unwrap_or(false),
        critical: critical.unwrap_or(false),
        flags_known,
        health,
        sources_used,
    };

    let resolved = ResolvedLive {
        remaining,
        full,
        rate_mw,
        rate_source,
        voltage_mv,
        temperature_c,
        ac_online,
        charging,
        discharging,
        critical,
        charge_pct: charge_percent,
        relative_capacity,
    };

    (unit, resolved)
}

fn build_aggregate(
    units: &[BatteryUnit],
    sys_power: &Option<SystemPowerSummary>,
    eta_smoother: &mut EtaSmoother,
    has_battery: bool,
) -> AggregateSummary {
    if !has_battery || units.is_empty() {
        return AggregateSummary {
            battery_count: 0,
            has_battery: false,
            relative_capacity: false,
            unit_label: "mWh".to_string(),
            total_designed_capacity: None,
            total_full_charged_capacity: None,
            total_remaining_capacity: None,
            charge_percent: None,
            total_power_w: None,
            avg_voltage_v: None,
            health: compute_health_metrics(None, None),
            ac_online: sys_power
                .as_ref()
                .map(|power| power.ac_line_online)
                .unwrap_or(true),
            battery_saver: sys_power
                .as_ref()
                .map(|power| power.battery_saver_active)
                .unwrap_or(false),
            power_state_label: "No internal battery detected".to_string(),
            power_direction: PowerDirection::Unknown,
            smoothed_eta_seconds: None,
            rate_source: RateSource::Unavailable,
        };
    }

    let any_relative = units.iter().any(|unit| unit.relative_capacity);
    let any_absolute = units.iter().any(|unit| !unit.relative_capacity);
    let mixed_units = any_relative && any_absolute && units.len() > 1;
    let unit_label = if mixed_units {
        "mixed units".to_string()
    } else if any_relative {
        "rel. units".to_string()
    } else {
        "mWh".to_string()
    };

    let (design_opt, full_opt, rem_opt) = if mixed_units {
        // Never add relative units to mWh: the sum would be meaningless.
        (None, None, None)
    } else {
        let total_design: u64 = units
            .iter()
            .filter_map(|unit| unit.designed_capacity.map(|value| value as u64))
            .sum();
        let total_full: u64 = units
            .iter()
            .filter_map(|unit| unit.full_charged_capacity.map(|value| value as u64))
            .sum();
        let total_remaining: u64 = units
            .iter()
            .filter_map(|unit| unit.remaining_capacity.map(|value| value as u64))
            .sum();

        let design = (total_design > 0).then_some(total_design);
        let full = (total_full > 0).then_some(total_full);
        let remaining = units
            .iter()
            .any(|unit| unit.remaining_capacity.is_some())
            .then_some(total_remaining);
        (design, full, remaining)
    };

    let mut health = compute_health_metrics(
        design_opt.and_then(|value| u32::try_from(value).ok()),
        full_opt.and_then(|value| u32::try_from(value).ok()),
    );
    health.static_fcc_suspected = units.iter().any(|unit| unit.health.static_fcc_suspected);
    health.ec_reports_no_fade = units.iter().any(|unit| unit.health.ec_reports_no_fade);

    let charge_percent = match (rem_opt, full_opt) {
        (Some(remaining), Some(full)) if full > 0 => {
            let percent = ((remaining as f64 / full as f64) * 100.0).clamp(0.0, 100.0);
            Some((percent * 10.0).round() / 10.0)
        }
        _ => sys_power
            .as_ref()
            .and_then(|power| power.battery_life_percent)
            .map(|percent| percent as f64),
    };

    let rate_sum: i64 = units
        .iter()
        .filter_map(|unit| unit.rate_mw.map(|rate| rate as i64))
        .sum();
    let has_rate =
        !mixed_units && !any_relative && units.iter().any(|unit| unit.rate_mw.is_some());
    let total_power_w = has_rate.then(|| ((rate_sum as f64 / 1000.0) * 10.0).round() / 10.0);

    let rate_source = if !has_rate {
        RateSource::Unavailable
    } else if units
        .iter()
        .any(|unit| unit.rate_mw.is_some() && unit.rate_source == RateSource::HardwareIoctl)
    {
        RateSource::HardwareIoctl
    } else if units
        .iter()
        .any(|unit| unit.rate_mw.is_some() && unit.rate_source == RateSource::NtPowerApi)
    {
        RateSource::NtPowerApi
    } else if units
        .iter()
        .any(|unit| unit.rate_mw.is_some() && unit.rate_source == RateSource::WmiFallback)
    {
        RateSource::WmiFallback
    } else {
        RateSource::DeltaCapacityEstimate
    };

    let voltages: Vec<f64> = units.iter().filter_map(|unit| unit.voltage_v).collect();
    let avg_voltage_v = if voltages.is_empty() {
        None
    } else {
        let average = voltages.iter().sum::<f64>() / voltages.len() as f64;
        Some((average * 100.0).round() / 100.0)
    };

    let ac_online = units.iter().any(|unit| unit.ac_online)
        || sys_power
            .as_ref()
            .map(|power| power.ac_line_online)
            .unwrap_or(false);
    let charging = units.iter().any(|unit| unit.charging);
    let discharging = units.iter().any(|unit| unit.discharging);
    let critical = units.iter().any(|unit| unit.critical);
    let battery_saver = sys_power
        .as_ref()
        .map(|power| power.battery_saver_active)
        .unwrap_or(false);

    let (power_direction, power_state_label) = if critical {
        (PowerDirection::Critical, "Critical".to_string())
    } else if charging {
        (PowerDirection::Charging, "Charging".to_string())
    } else if discharging {
        (PowerDirection::Discharging, "Discharging".to_string())
    } else if ac_online {
        (PowerDirection::IdleAc, "AC Power (Idle)".to_string())
    } else {
        (PowerDirection::Unknown, "On Battery / Idle".to_string())
    };

    let firmware_eta = sys_power
        .as_ref()
        .and_then(|power| power.battery_life_time_sec);
    let smoothed_eta = if any_relative || mixed_units {
        firmware_eta.map(|seconds| seconds as u64)
    } else {
        eta_smoother.update(
            power_direction,
            has_rate.then_some(rate_sum.clamp(i32::MIN as i64, i32::MAX as i64) as i32),
            rem_opt.and_then(|value| u32::try_from(value).ok()),
            full_opt.and_then(|value| u32::try_from(value).ok()),
            firmware_eta,
        )
    };

    AggregateSummary {
        battery_count: units.len(),
        has_battery: true,
        relative_capacity: any_relative,
        unit_label,
        total_designed_capacity: design_opt,
        total_full_charged_capacity: full_opt,
        total_remaining_capacity: rem_opt,
        charge_percent,
        total_power_w,
        avg_voltage_v,
        health,
        ac_online,
        battery_saver,
        power_state_label,
        power_direction,
        smoothed_eta_seconds: smoothed_eta,
        rate_source,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::tier1_ioctl::{
        capacity_from_raw, rate_from_raw, remaining_from_raw, time_from_raw, voltage_from_raw,
    };

    fn battery(index: usize) -> Tier1Battery {
        Tier1Battery {
            index,
            ..Default::default()
        }
    }

    fn unit_for(
        t1: Option<&Tier1Battery>,
        t2: Option<&Tier2BatteryRaw>,
        t3: Option<&PowerCfgBatteryMeta>,
        ntpower: Option<&NtPowerBatteryState>,
        has_usage: bool,
    ) -> BatteryUnit {
        let mut smoother = EtaSmoother::new();
        let (unit, _) = build_battery_unit(
            0,
            BatterySources {
                t1,
                t2,
                t3,
                ntpower,
                system_power: None,
            },
            has_usage,
            true,
            &mut smoother,
        );
        unit
    }

    #[test]
    fn tier1_failed_status_falls_back_to_wmi() {
        let mut t1 = battery(0);
        t1.device_name = Some("SR Real Battery".to_string());
        t1.designed_capacity = Some(70000);
        t1.full_charged_capacity = Some(63000);
        t1.remaining_capacity = Some(40000);
        t1.status_available = false;
        // All state flags stay `None` because the status IOCTL failed.

        let t2 = Tier2BatteryRaw {
            device_name: Some("SR Real Battery".to_string()),
            charging: Some(true),
            rate_mw: Some(5185),
            ..Default::default()
        };

        let unit = unit_for(Some(&t1), Some(&t2), None, None, false);
        assert!(unit.charging);
        assert_eq!(unit.rate_mw, Some(5185));
        assert_eq!(unit.rate_source, RateSource::WmiFallback);
        assert_eq!(unit.power_w, Some(5.2));
        assert_eq!(unit.power_direction, PowerDirection::Charging);
    }

    #[test]
    fn failed_ioctl_falls_through_to_ntpower_instead_of_false_flags() {
        let mut t1 = battery(0);
        t1.device_name = Some("SR Real Battery".to_string());
        t1.designed_capacity = Some(70_000);
        t1.full_charged_capacity = Some(63_000);
        t1.remaining_capacity = Some(40_000);
        t1.status_available = false;

        let nt = NtPowerBatteryState {
            ac_online: true,
            battery_present: true,
            charging: false,
            discharging: false,
            max_capacity_mwh: Some(63_000),
            remaining_mwh: Some(40_000),
            rate_mw: Some(0),
            estimated_time_sec: None,
        };

        let unit = unit_for(Some(&t1), None, None, Some(&nt), false);
        assert_eq!(unit.rate_source, RateSource::NtPowerApi);
        assert_eq!(unit.rate_mw, Some(0));
        assert!(unit.ac_online);
        assert!(!unit.charging);
        assert!(unit.flags_known);
        assert_eq!(unit.power_direction, PowerDirection::IdleAc);
    }

    #[test]
    fn tier1_zero_cycle_count_falls_back_to_wmi() {
        let mut t1 = battery(0);
        t1.device_name = Some("SR Real Battery".to_string());
        t1.cycle_count = Some(0);

        let t2 = Tier2BatteryRaw {
            device_name: Some("SR Real Battery".to_string()),
            cycle_count: Some(142),
            cycle_count_supported: true,
            ..Default::default()
        };

        let unit = unit_for(Some(&t1), Some(&t2), None, None, false);
        assert_eq!(unit.cycle_count, Some(142));
        assert_eq!(unit.cycle_count_display, "142");
    }

    #[test]
    fn tier1_zero_cycle_count_falls_back_to_powercfg() {
        let mut t1 = battery(0);
        t1.device_name = Some("SR Real Battery".to_string());
        t1.cycle_count = Some(0);

        let t3 = PowerCfgBatteryMeta {
            id: "SR Real Battery".to_string(),
            manufacturer: "Intel SR 1".to_string(),
            serial_number: String::new(),
            manufacture_date: None,
            chemistry: "LION".to_string(),
            relative_capacity: false,
            design_capacity: Some(69_993),
            full_charge_capacity: Some(62_994),
            cycle_count: Some(145),
        };

        let unit = unit_for(Some(&t1), None, Some(&t3), None, true);
        assert_eq!(unit.cycle_count, Some(145));
    }

    #[test]
    fn win32_sentinels_map_to_none() {
        assert_eq!(capacity_from_raw(0), None);
        assert_eq!(capacity_from_raw(0xFFFF_FFFF), None);
        assert_eq!(capacity_from_raw(69993), Some(69993));
        assert_eq!(voltage_from_raw(0xFFFF_FFFF), None);
        assert_eq!(voltage_from_raw(0), None);
        assert_eq!(time_from_raw(0xFFFF_FFFF), None);
        assert_eq!(rate_from_raw(0x8000_0000_u32 as i32), None);
        assert_eq!(rate_from_raw(u32::MAX as i32), None);
        // Valid edge values survive.
        assert_eq!(remaining_from_raw(0), Some(0));
        assert_eq!(rate_from_raw(0), Some(0));
    }

    #[test]
    fn sr_real_battery_fixture_is_accurate_and_flags_static_fcc() {
        let mut t1 = battery(0);
        t1.device_name = Some("SR Real Battery".to_string());
        t1.manufacturer = Some("Intel SR 1".to_string());
        t1.designed_capacity = Some(69993);
        t1.full_charged_capacity = Some(69993);
        t1.cycle_count = Some(0);
        t1.remaining_capacity = Some(68583);
        t1.voltage_mv = Some(11550);
        t1.rate_mw = Some(5185);
        t1.ac_online = Some(true);
        t1.charging = Some(true);
        t1.discharging = Some(false);
        t1.critical = Some(false);
        t1.status_available = true;

        let unit = unit_for(Some(&t1), None, None, None, false);
        assert_eq!(unit.charge_percent, Some(98.0));
        assert_eq!(unit.voltage_v, Some(11.55));
        assert_eq!(unit.power_w, Some(5.2));
        assert_eq!(unit.health.raw_health_pct, Some(100.0));
        assert_eq!(unit.cycle_count_display, "Not reported by firmware");
        assert!(unit.health.static_fcc_suspected);
        assert!(!unit.health.ec_reports_no_fade);
    }

    #[test]
    fn ec_no_fade_flags_identical_capacity_with_usage_history() {
        let mut t1 = battery(0);
        t1.device_name = Some("SR Real Battery".to_string());
        t1.designed_capacity = Some(69_993);
        t1.full_charged_capacity = Some(69_993);
        t1.cycle_count = Some(145);
        t1.status_available = true;

        let unit = unit_for(Some(&t1), None, None, None, true);
        assert!(unit.health.ec_reports_no_fade);
    }

    #[test]
    fn identity_alignment_matches_by_serial_not_index() {
        let mut first = battery(0);
        first.device_name = Some("Battery A".to_string());
        first.serial_number = Some("AAA".to_string());
        let mut second = battery(1);
        second.device_name = Some("Battery B".to_string());
        second.serial_number = Some("BBB".to_string());

        let t2 = vec![
            Tier2BatteryRaw {
                device_name: Some("Battery B".to_string()),
                serial_number: Some("BBB".to_string()),
                ..Default::default()
            },
            Tier2BatteryRaw {
                device_name: Some("Battery A".to_string()),
                serial_number: Some("AAA".to_string()),
                ..Default::default()
            },
        ];

        let rows = align_batteries(&[first, second], &t2, &[], "");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].t1, Some(0));
        assert_eq!(rows[0].t2, Some(1));
        assert_eq!(rows[1].t1, Some(1));
        assert_eq!(rows[1].t2, Some(0));
    }

    #[test]
    fn identity_alignment_matches_by_unique_id_across_three_tiers() {
        let mut first = battery(0);
        first.unique_id = Some("UID-A".to_string());
        first.device_name = Some("Pack A".to_string());
        let mut second = battery(1);
        second.unique_id = Some("UID-B".to_string());
        second.device_name = Some("Pack B".to_string());

        let t2 = vec![
            Tier2BatteryRaw {
                unique_id: Some("UID-B".to_string()),
                device_name: Some("Pack B".to_string()),
                cycle_count: Some(22),
                ..Default::default()
            },
            Tier2BatteryRaw {
                unique_id: Some("UID-A".to_string()),
                device_name: Some("Pack A".to_string()),
                cycle_count: Some(11),
                ..Default::default()
            },
        ];
        let t3 = vec![
            PowerCfgBatteryMeta {
                id: "UID-B".to_string(),
                manufacturer: "OEM".to_string(),
                serial_number: String::new(),
                manufacture_date: None,
                chemistry: "LION".to_string(),
                relative_capacity: false,
                design_capacity: Some(50_000),
                full_charge_capacity: Some(45_000),
                cycle_count: Some(33),
            },
            PowerCfgBatteryMeta {
                id: "UID-A".to_string(),
                manufacturer: "OEM".to_string(),
                serial_number: String::new(),
                manufacture_date: None,
                chemistry: "LION".to_string(),
                relative_capacity: false,
                design_capacity: Some(60_000),
                full_charge_capacity: Some(52_000),
                cycle_count: Some(44),
            },
        ];

        let rows = align_batteries(&[first, second], &t2, &t3, "sig");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].t2, Some(1));
        assert_eq!(rows[0].t3, Some(1));
        assert_eq!(rows[1].t2, Some(0));
        assert_eq!(rows[1].t3, Some(0));
    }

    #[test]
    fn mixed_units_do_not_sum_capacities() {
        let mut absolute = battery(0);
        absolute.designed_capacity = Some(70000);
        absolute.full_charged_capacity = Some(63000);
        let mut relative = battery(1);
        relative.relative_capacity = Some(true);
        relative.designed_capacity = Some(100);
        relative.full_charged_capacity = Some(90);

        let units = vec![
            unit_for(Some(&absolute), None, None, None, false),
            unit_for(Some(&relative), None, None, None, false),
        ];
        let aggregate = build_aggregate(&units, &None, &mut EtaSmoother::new(), true);

        assert_eq!(aggregate.total_designed_capacity, None);
        assert_eq!(aggregate.total_full_charged_capacity, None);
        assert_eq!(aggregate.total_remaining_capacity, None);
        assert_eq!(aggregate.unit_label, "mixed units");
        assert_eq!(aggregate.health.category, crate::engine::models::HealthCategory::Unknown);
    }

    #[test]
    fn unknown_full_capacity_never_reports_zero_health() {
        let mut t1 = battery(0);
        t1.device_name = Some("Mystery Pack".to_string());
        t1.designed_capacity = Some(50_000);
        t1.full_charged_capacity = None;
        t1.status_available = true;

        let unit = unit_for(Some(&t1), None, None, None, false);
        assert_eq!(
            unit.health.category,
            crate::engine::models::HealthCategory::Unknown
        );
        assert_eq!(unit.health.raw_health_pct, None);
        assert_eq!(unit.health.status_label, "Unknown");
    }

    #[test]
    fn live_ipc_payload_excludes_history() {
        let xml = r#"<?xml version="1.0"?>
        <BatteryReport>
          <Batteries>
            <Battery>
              <Id>SR Real Battery</Id>
              <Manufacturer>Intel SR 1</Manufacturer>
              <SerialNumber>123456789</SerialNumber>
              <Chemistry>LION</Chemistry>
              <RelativeCapacity>0</RelativeCapacity>
              <DesignCapacity>69993</DesignCapacity>
              <FullChargeCapacity>62994</FullChargeCapacity>
              <CycleCount>145</CycleCount>
            </Battery>
          </Batteries>
          <History>
            <HistoryEntry StartDate="2026-12-01T00:00:00Z" EndDate="2026-12-08T00:00:00Z" DesignCapacity="69993" FullChargeCapacity="62994" CycleCount="145" ActiveDcEnergy="220000" CsDcEnergy="18000" />
          </History>
          <EnergyDrains>
            <Drain StartTimestamp="2026-12-04T05:00:00Z" EndTimestamp="2026-12-04T06:00:00Z" StartChargeCapacity="60000" EndChargeCapacity="45000" />
          </EnergyDrains>
        </BatteryReport>"#;

        let mut report = crate::engine::tier3_powercfg::parse_battery_report_xml(xml);
        report.revision = 1;
        while report.capacity_history.len() < 40 {
            let entry = report.capacity_history[0].clone();
            report.capacity_history.push(entry);
        }
        while report.recent_sessions.len() < 40 {
            let session = report.recent_sessions[0].clone();
            report.recent_sessions.push(session);
        }

        let mut engine = BatteryEngine::new(DiagnosticLog::new());
        let privilege = PrivilegeInfo {
            is_elevated: false,
            no_admin_flag: true,
            mode_label: "Non-Admin Fallback (--no-admin)".to_string(),
        };
        let facts = HistoricalFacts::from_report(&report);
        let live = engine.collect_live(&privilege, Some(&facts), report.revision);
        let full = BatterySnapshot::from_live(live.clone(), Some(report));

        let live_bytes = serde_json::to_vec(&live).expect("live json").len();
        let full_bytes = serde_json::to_vec(&full).expect("full json").len();
        println!("IPC payload per tick: full={full_bytes} bytes, live={live_bytes} bytes");
        assert!(live_bytes < full_bytes);
        assert_eq!(live.history_revision, 1);
    }

    #[test]
    fn engine_collects_live_snapshot_without_panicking() {
        let mut engine = BatteryEngine::new(DiagnosticLog::new());
        let privilege = PrivilegeInfo {
            is_elevated: false,
            no_admin_flag: true,
            mode_label: "Non-Admin Fallback (--no-admin)".to_string(),
        };
        let snap = engine.collect_live(&privilege, None, 0);
        assert!(!snap.timestamp_utc.is_empty());
        assert!(snap
            .notices
            .iter()
            .any(|notice| notice.code == "NON_ELEVATED_MODE"));
        // The bypass tracker always produces a fully populated payload, even
        // when no battery is present on the host.
        assert!(!snap.power_path.headline.is_empty());
        assert!(["high", "medium", "low"].contains(&snap.power_path.confidence.as_str()));
    }
}
