use crate::engine::diagnostics::DiagnosticEntry;
pub use crate::engine::power_path::{PowerPathSnapshot, RateSource};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum HealthCategory {
    Healthy,
    Fair,
    ReplaceSoon,
    Unknown,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum PowerDirection {
    Charging,
    Discharging,
    IdleAc,
    Critical,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HealthMetrics {
    pub raw_health_pct: Option<f64>,
    pub visual_health_pct: f64,
    pub wear_level_pct: Option<f64>,
    pub over_provisioned: bool,
    /// Firmware reports a Full Charge Capacity identical to the Design Capacity
    /// while exposing no meaningful cycle counter or historical degradation.
    pub static_fcc_suspected: bool,
    /// Full Charge Capacity still equals Design Capacity *even though* usage
    /// history or a non-zero cycle count proves the pack has been cycled. This
    /// is normal EC behaviour that hides real wear from Windows; the UI shows a
    /// subtle tooltip instead of pretending the battery is brand new.
    pub ec_reports_no_fade: bool,
    pub category: HealthCategory,
    pub status_label: String,
}

/// Slowly-changing identity/spec data, fetched once and cached until the
/// battery tag changes, the device count changes, or a manual refresh occurs.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct StaticBatteryInfo {
    pub index: usize,
    pub id: String,
    pub device_name: String,
    pub manufacturer: String,
    pub serial_number: String,
    pub unique_id: String,
    pub chemistry: String,
    pub manufacture_date: Option<String>,
    pub design_capacity: Option<u32>,
    pub relative_capacity: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatteryUnit {
    pub index: usize,
    pub id: String,
    pub device_name: String,
    pub manufacturer: String,
    pub serial_number: String,
    pub manufacture_date: Option<String>,
    pub chemistry: String,
    pub relative_capacity: bool,
    pub unit_label: String,
    pub designed_capacity: Option<u32>,
    pub full_charged_capacity: Option<u32>,
    pub remaining_capacity: Option<u32>,
    pub charge_percent: Option<f64>,
    pub cycle_count: Option<u32>,
    pub cycle_count_display: String,
    pub voltage_mv: Option<u32>,
    pub voltage_v: Option<f64>,
    pub rate_mw: Option<i32>,
    pub power_w: Option<f64>,
    pub rate_source: RateSource,
    pub temperature_c: Option<f64>,
    pub temperature_display: String,
    pub firmware_eta_seconds: Option<u32>,
    pub smoothed_eta_seconds: Option<u64>,
    pub power_state_label: String,
    pub power_direction: PowerDirection,
    pub ac_online: bool,
    pub charging: bool,
    pub discharging: bool,
    pub critical: bool,
    /// False when no tier could report ACPI direction flags for this battery.
    pub flags_known: bool,
    pub health: HealthMetrics,
    pub sources_used: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AggregateSummary {
    pub battery_count: usize,
    pub has_battery: bool,
    pub relative_capacity: bool,
    pub unit_label: String,
    pub total_designed_capacity: Option<u64>,
    pub total_full_charged_capacity: Option<u64>,
    pub total_remaining_capacity: Option<u64>,
    pub charge_percent: Option<f64>,
    pub total_power_w: Option<f64>,
    pub avg_voltage_v: Option<f64>,
    pub health: HealthMetrics,
    pub ac_online: bool,
    pub battery_saver: bool,
    pub power_state_label: String,
    pub power_direction: PowerDirection,
    pub smoothed_eta_seconds: Option<u64>,
    pub rate_source: RateSource,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemPowerSummary {
    pub ac_line_online: bool,
    pub battery_flag: u8,
    pub battery_present: bool,
    pub battery_life_percent: Option<u8>,
    pub battery_saver_active: bool,
    pub battery_life_time_sec: Option<u32>,
    pub battery_full_life_time_sec: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapacityHistoryEntry {
    pub start_date: String,
    pub end_date: String,
    /// `None` when the OEM report omits the value (never coerced to `0`).
    pub design_capacity: Option<u32>,
    pub full_charge_capacity: Option<u32>,
    /// `None` when either capacity is missing or zero – never a fake `0 %`.
    pub health_pct: Option<f64>,
    pub cycle_count: Option<u32>,
    pub active_dc_energy_mwh: Option<u64>,
    pub cs_dc_energy_mwh: Option<u64>,
    pub estimated_design_active_sec: Option<u64>,
    pub estimated_full_charge_active_sec: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UsageSession {
    pub start_timestamp: String,
    pub end_timestamp: Option<String>,
    pub entry_type: String,
    pub ac_online: bool,
    pub duration_sec: Option<u64>,
    pub discharge_mwh: Option<u32>,
    pub drain_rate_w: Option<f64>,
    pub start_capacity_mwh: Option<u32>,
    pub end_capacity_mwh: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeEstimates {
    pub design_capacity: Option<u32>,
    pub design_active_sec: Option<u64>,
    pub design_standby_sec: Option<u64>,
    pub full_charge_capacity: Option<u32>,
    pub full_charge_active_sec: Option<u64>,
    pub full_charge_standby_sec: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowerCfgBatteryMeta {
    pub id: String,
    pub manufacturer: String,
    pub serial_number: String,
    pub manufacture_date: Option<String>,
    pub chemistry: String,
    pub relative_capacity: bool,
    pub design_capacity: Option<u32>,
    pub full_charge_capacity: Option<u32>,
    pub cycle_count: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum PowerCfgStatus {
    Available,
    DpsDisabled {
        error_code: String,
        title: String,
        remediation: String,
    },
    AccessDenied {
        message: String,
    },
    Unavailable {
        message: String,
    },
}

impl PowerCfgStatus {
    pub fn is_success(&self) -> bool {
        matches!(self, PowerCfgStatus::Available)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoricalReport {
    /// Monotonically increasing revision. The UI re-renders only when this
    /// value changes, and `"battery-history"` is emitted only on increments.
    pub revision: u64,
    pub status: PowerCfgStatus,
    pub generated_at: Option<String>,
    pub system_manufacturer: Option<String>,
    pub system_product_name: Option<String>,
    pub os_build: Option<String>,
    pub connected_standby: Option<bool>,
    pub batteries: Vec<PowerCfgBatteryMeta>,
    pub capacity_history: Vec<CapacityHistoryEntry>,
    pub recent_sessions: Vec<UsageSession>,
    pub runtime_estimates: Option<RuntimeEstimates>,
}

/// Compact projection of the powercfg report used by the live polling loop.
/// Only the fields needed for cross-tier merging / honesty detection are kept,
/// so the 1.5-second tick never clones the full XML history.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoricalFacts {
    pub status: Option<PowerCfgStatus>,
    pub batteries: Vec<PowerCfgBatteryMeta>,
    pub has_usage: bool,
    pub capacity_history_available: bool,
    /// True when every recorded history entry has
    /// `FullChargeCapacity == DesignCapacity` (i.e. the OEM firmware never
    /// exposed any degradation).
    pub capacity_history_static: bool,
}

impl Default for HistoricalFacts {
    fn default() -> Self {
        Self {
            status: None,
            batteries: Vec::new(),
            has_usage: false,
            capacity_history_available: false,
            capacity_history_static: true,
        }
    }
}

impl HistoricalFacts {
    pub fn from_report(report: &HistoricalReport) -> Self {
        let capacity_history_available = !report.capacity_history.is_empty();
        let capacity_history_static = report.capacity_history.iter().all(|entry| {
            matches!(
                (entry.design_capacity, entry.full_charge_capacity),
                (Some(design), Some(full)) if design > 0 && design == full
            )
        });
        let cycle_evidence = report.batteries.iter().any(|battery| {
            battery
                .cycle_count
                .map(|cycles| cycles > 0)
                .unwrap_or(false)
        }) || report
            .capacity_history
            .iter()
            .any(|entry| entry.cycle_count.map(|cycles| cycles > 0).unwrap_or(false));
        Self {
            status: Some(report.status.clone()),
            batteries: report.batteries.clone(),
            has_usage: capacity_history_available || !report.recent_sessions.is_empty() || cycle_evidence,
            capacity_history_available,
            capacity_history_static,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticNotice {
    pub severity: String, // "info" | "warning" | "error"
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PrivilegeInfo {
    pub is_elevated: bool,
    pub no_admin_flag: bool,
    pub mode_label: String,
}

/// Fast live telemetry for one battery. Deliberately contains **no** historical
/// report, history array, or static spec strings that never change.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveTelemetryTick {
    pub index: usize,
    pub remaining_capacity_mwh: Option<u32>,
    pub full_charged_capacity_mwh: Option<u32>,
    pub rate_mw: Option<i32>,
    pub voltage_mv: Option<u32>,
    pub temperature_c: Option<f64>,
    pub ac_online: Option<bool>,
    pub charging: Option<bool>,
    pub discharging: Option<bool>,
    pub critical: Option<bool>,
    pub rate_source: RateSource,
    pub power_path: PowerPathSnapshot,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BatterySnapshot {
    pub timestamp_utc: String,
    pub privilege: PrivilegeInfo,
    pub system_power: Option<SystemPowerSummary>,
    pub aggregate: AggregateSummary,
    pub batteries: Vec<BatteryUnit>,
    pub static_specs: Vec<StaticBatteryInfo>,
    pub telemetry: Vec<LiveTelemetryTick>,
    pub power_path: PowerPathSnapshot,
    pub history_revision: u64,
    pub historical: Option<HistoricalReport>,
    pub notices: Vec<DiagnosticNotice>,
    pub diagnostics: Vec<DiagnosticEntry>,
    pub tier_status: TierStatusSummary,
}

/// Lightweight payload used by the repeating poll / Tauri `"battery-live"`
/// event. Deliberately excludes `historical`, keeping IPC around 1–2 KB per
/// tick instead of cloning and serializing the full powercfg XML report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LiveBatterySnapshot {
    pub timestamp_utc: String,
    pub privilege: PrivilegeInfo,
    pub system_power: Option<SystemPowerSummary>,
    pub aggregate: AggregateSummary,
    pub batteries: Vec<BatteryUnit>,
    pub static_specs: Vec<StaticBatteryInfo>,
    pub telemetry: Vec<LiveTelemetryTick>,
    pub power_path: PowerPathSnapshot,
    pub history_revision: u64,
    pub notices: Vec<DiagnosticNotice>,
    pub diagnostics: Vec<DiagnosticEntry>,
    pub tier_status: TierStatusSummary,
}

impl BatterySnapshot {
    pub fn to_live(&self) -> LiveBatterySnapshot {
        LiveBatterySnapshot {
            timestamp_utc: self.timestamp_utc.clone(),
            privilege: self.privilege.clone(),
            system_power: self.system_power.clone(),
            aggregate: self.aggregate.clone(),
            batteries: self.batteries.clone(),
            static_specs: self.static_specs.clone(),
            telemetry: self.telemetry.clone(),
            power_path: self.power_path.clone(),
            history_revision: self.history_revision,
            notices: self.notices.clone(),
            diagnostics: self.diagnostics.clone(),
            tier_status: self.tier_status.clone(),
        }
    }

    pub fn from_live(live: LiveBatterySnapshot, historical: Option<HistoricalReport>) -> Self {
        Self {
            timestamp_utc: live.timestamp_utc,
            privilege: live.privilege,
            system_power: live.system_power,
            aggregate: live.aggregate,
            batteries: live.batteries,
            static_specs: live.static_specs,
            telemetry: live.telemetry,
            power_path: live.power_path,
            history_revision: live.history_revision,
            historical,
            notices: live.notices,
            diagnostics: live.diagnostics,
            tier_status: live.tier_status,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TierStatusSummary {
    pub tier1_ioctl: String,
    pub tier1_ntpower: String,
    pub tier2_wmi: String,
    pub tier3_powercfg: String,
}

/// Result of `get_cached_state`: the latest poller snapshot (or a single shared
/// initial projection) plus the current history revision so the frontend knows
/// whether it must fetch the historical report.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CachedState {
    pub live: LiveBatterySnapshot,
    pub history_revision: u64,
}

/// Emitted on `"battery-history"` only when the revision increments.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoricalEnvelope {
    pub revision: u64,
    pub report: HistoricalReport,
}
