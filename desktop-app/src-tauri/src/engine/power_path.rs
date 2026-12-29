//! Dedicated power-path / battery-bypass state machine.
//!
//! Pure, platform-independent and unit-testable: it consumes one telemetry
//! tick and produces a stable [`PowerPathSnapshot`] for the UI.
//!
//! Real laptops routinely report a *tiny* non-zero rate while the EC has
//! actually isolated the pack (the charge MOSFETs are open and the fuel gauge
//! is measuring ADC noise). A naive `rate == 0` check therefore flickers
//! between "charging" and "bypassed". This module solves that with a deadband,
//! EMA smoothing over a debounce window, and a ΔCapacity fallback estimator for
//! firmware that returns `BATTERY_UNKNOWN_RATE`.

use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::time::Instant;

/// Absorbs ±50–150 mW EC ADC sensor noise when the MOSFETs isolate the battery.
pub const BYPASS_DEADBAND_MW: i32 = 150;
/// Identifies constant-voltage top-off near full charge.
pub const TRICKLE_CEILING_MW: i32 = 2500;
/// Consecutive matching polls required before the *displayed* state switches.
pub const DEBOUNCE_TICKS: u8 = 3;
/// EMA weight for the displayed wattage (raw rate stays available for verification).
pub const EMA_ALPHA: f64 = 0.35;
/// Window after an `ac_online` edge during which telemetry is considered unsettled.
pub const AC_EDGE_WINDOW_SECS: f64 = 2.5;
/// Bounded sliding window used by the ΔCapacity fallback estimator.
pub const DELTA_WINDOW_SECS: f64 = 30.0;
/// Minimum span before the ΔCapacity estimator is considered trustworthy.
pub const DELTA_MIN_ELAPSED_SECS: f64 = 10.0;
/// If no hardware rate is available and the ΔCapacity window cannot be
/// populated within this long, classify from the raw flags instead of
/// reporting "Transitioning" forever.
pub const DELTA_SETTLE_TIMEOUT_SECS: f64 = 30.0;

/// Where the current `rate_mw` value came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RateSource {
    HardwareIoctl,
    NtPowerApi,
    WmiFallback,
    DeltaCapacityEstimate,
    #[default]
    Unavailable,
}

impl RateSource {
    pub fn label(self) -> &'static str {
        match self {
            RateSource::HardwareIoctl => "IOCTL_BATTERY_QUERY_STATUS",
            RateSource::NtPowerApi => "CallNtPowerInformation(SystemBatteryState)",
            RateSource::WmiFallback => "WMI BatteryStatus",
            RateSource::DeltaCapacityEstimate => "ΔCapacity estimate (30 s window)",
            RateSource::Unavailable => "Unavailable",
        }
    }
}

/// The nine mutually exclusive power-path states, in strict classification order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PowerPathState {
    NoBattery,
    Transitioning,
    AcBypassLimitHold,
    AcBypassFull,
    AcHybridDrain,
    AcTrickleTopOff,
    AcCharging,
    BatteryDischarging,
    BatteryIdleUnknown,
}

impl PowerPathState {
    pub fn headline(self) -> &'static str {
        match self {
            PowerPathState::NoBattery => "No Battery Detected",
            PowerPathState::Transitioning => "Stabilizing",
            PowerPathState::AcBypassLimitHold => "AC Bypass · Charge Limit",
            PowerPathState::AcBypassFull => "AC Bypass · Battery Full",
            PowerPathState::AcHybridDrain => "Hybrid Drain (AC + Battery)",
            PowerPathState::AcTrickleTopOff => "Top-Off Charging",
            PowerPathState::AcCharging => "Charging Battery",
            PowerPathState::BatteryDischarging => "On Battery",
            PowerPathState::BatteryIdleUnknown => "Battery Idle (Sensor Unclear)",
        }
    }

    pub fn sublabel(self) -> &'static str {
        match self {
            PowerPathState::NoBattery => "This system does not expose an internal battery pack.",
            PowerPathState::Transitioning => "Waiting for power telemetry to settle.",
            PowerPathState::AcBypassLimitHold => {
                "Motherboard running directly on AC; battery isolated below 100%."
            }
            PowerPathState::AcBypassFull => {
                "Motherboard running directly on AC; battery full & isolated."
            }
            PowerPathState::AcHybridDrain => {
                "System load exceeds charger wattage; battery assisting motherboard."
            }
            PowerPathState::AcTrickleTopOff => "Constant-voltage trickle nearing full.",
            PowerPathState::AcCharging => "AC powering motherboard and charging battery.",
            PowerPathState::BatteryDischarging => "Running exclusively from battery.",
            PowerPathState::BatteryIdleUnknown => {
                "Unplugged with no measurable rate; sensor flags missing."
            }
        }
    }

    /// Plain-language sentence the UI and tray show verbatim. This is computed
    /// from the classified state, so the wording always matches the telemetry.
    pub fn plain_status(self) -> &'static str {
        match self {
            PowerPathState::NoBattery => "No battery detected",
            PowerPathState::Transitioning => "Checking your battery status…",
            PowerPathState::AcBypassLimitHold => {
                "Bypass charging — your battery is at its charge limit"
            }
            PowerPathState::AcBypassFull => "Bypass charging — your battery is full",
            PowerPathState::AcHybridDrain => "Hybrid mode — AC and battery are both active",
            PowerPathState::AcTrickleTopOff => "Your battery is trickle charging",
            PowerPathState::AcCharging => "Your battery is charging",
            PowerPathState::BatteryDischarging => "Your battery is discharging",
            PowerPathState::BatteryIdleUnknown => "Your battery is idle",
        }
    }

    pub fn is_bypass(self) -> bool {
        matches!(
            self,
            PowerPathState::AcBypassLimitHold | PowerPathState::AcBypassFull
        )
    }
}

/// Raw ACPI/`SYSTEM_POWER_STATUS` flags, surfaced for cross-checking in perfmon.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawPowerFlags {
    pub power_online: bool,
    pub charging: bool,
    pub discharging: bool,
    pub critical: bool,
}

/// Structured payload rendered by the Power Path card.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PowerPathSnapshot {
    pub state: PowerPathState,
    pub headline: String,
    pub sublabel: String,
    /// Direct sentence ("Your battery is charging") for the status strip and tray.
    pub plain_status: String,
    pub ac_online: Option<bool>,
    pub raw_rate_mw: Option<i32>,
    pub smoothed_rate_w: f64,
    pub rate_source: RateSource,
    pub raw_flags: RawPowerFlags,
    pub state_duration_sec: f64,
    /// `"high" | "medium" | "low"`.
    pub confidence: String,
}

impl Default for PowerPathSnapshot {
    fn default() -> Self {
        Self {
            state: PowerPathState::NoBattery,
            headline: PowerPathState::NoBattery.headline().to_string(),
            sublabel: PowerPathState::NoBattery.sublabel().to_string(),
            plain_status: PowerPathState::NoBattery.plain_status().to_string(),
            ac_online: None,
            raw_rate_mw: None,
            smoothed_rate_w: 0.0,
            rate_source: RateSource::Unavailable,
            raw_flags: RawPowerFlags::default(),
            state_duration_sec: 0.0,
            confidence: "low".to_string(),
        }
    }
}

/// One telemetry sample fed into [`PowerPathTracker::update`].
#[derive(Debug, Clone, Default)]
pub struct TelemetryInput {
    pub battery_present: bool,
    pub ac_online: Option<bool>,
    pub charging: Option<bool>,
    pub discharging: Option<bool>,
    pub critical: Option<bool>,
    /// Hardware rate in mW, signed (negative = discharge). `None` when unknown.
    pub rate_mw: Option<i32>,
    pub rate_source: RateSource,
    /// Remaining capacity in absolute mWh (never relative units – the engine
    /// passes `None` for relative-capacity packs).
    pub remaining_mwh: Option<u32>,
    /// Charge level 0–100, when known.
    pub charge_pct: Option<f64>,
}

/// Stateful bypass detector. Cheap: one EMA, one bounded ring buffer.
#[derive(Debug)]
pub struct PowerPathTracker {
    ema_mw: Option<f64>,
    window: VecDeque<(Instant, u32)>,
    first_seen: Option<Instant>,
    pending: Option<PowerPathState>,
    pending_ticks: u8,
    display: Option<(PowerPathState, Instant)>,
    last_ac: Option<bool>,
    last_edge: Option<Instant>,
}

impl Default for PowerPathTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl PowerPathTracker {
    pub fn new() -> Self {
        Self {
            ema_mw: None,
            window: VecDeque::with_capacity(24),
            first_seen: None,
            pending: None,
            pending_ticks: 0,
            display: None,
            last_ac: None,
            last_edge: None,
        }
    }

    /// Forgets debounce/edge history (battery swap, manual refresh, wake).
    pub fn reset(&mut self) {
        *self = Self::new();
    }

    pub fn displayed_state(&self) -> Option<PowerPathState> {
        self.display.map(|(state, _)| state)
    }

    pub fn update(&mut self, input: &TelemetryInput, now: Instant) -> PowerPathSnapshot {
        if self.first_seen.is_none() {
            self.first_seen = Some(now);
        }

        // --- AC plug/unplug edge -------------------------------------------------
        let mut edge = false;
        if let Some(ac) = input.ac_online {
            if let Some(previous) = self.last_ac {
                if previous != ac {
                    edge = true;
                    self.last_edge = Some(now);
                }
            }
            self.last_ac = Some(ac);
        }

        // --- 30 s ΔCapacity sliding window --------------------------------------
        if let Some(remaining) = input.remaining_mwh {
            self.window.push_back((now, remaining));
        }
        while let Some(&(stamp, _)) = self.window.front() {
            if now.saturating_duration_since(stamp).as_secs_f64() > DELTA_WINDOW_SECS {
                self.window.pop_front();
            } else {
                break;
            }
        }
        let delta_estimate = self.estimate_delta_mw();

        let (rate_mw, rate_source) = match (input.rate_mw, delta_estimate) {
            (Some(rate), _) => {
                let source = if input.rate_source == RateSource::Unavailable {
                    RateSource::HardwareIoctl
                } else {
                    input.rate_source
                };
                (Some(rate), source)
            }
            (None, Some(estimate)) => (Some(estimate), RateSource::DeltaCapacityEstimate),
            (None, None) => (None, RateSource::Unavailable),
        };

        // --- EMA on the displayed wattage --------------------------------------
        let smoothed_mw = match rate_mw {
            Some(rate) => {
                let value = rate as f64;
                self.ema_mw = Some(match self.ema_mw {
                    Some(previous) => previous + EMA_ALPHA * (value - previous),
                    None => value,
                });
                self.ema_mw.unwrap_or(value)
            }
            None => 0.0,
        };

        let since_first = self
            .first_seen
            .map(|start| now.saturating_duration_since(start).as_secs_f64())
            .unwrap_or(0.0);
        let edge_recent = self
            .last_edge
            .map(|stamp| now.saturating_duration_since(stamp).as_secs_f64() < AC_EDGE_WINDOW_SECS)
            .unwrap_or(false);
        let waiting_for_delta = rate_mw.is_none() && since_first < DELTA_SETTLE_TIMEOUT_SECS;

        let candidate = classify(input, rate_mw, edge_recent, waiting_for_delta);

        let previous = self.display.map(|(state, _)| state);
        let target = match previous {
            None => candidate,
            Some(current) if current == candidate => {
                self.pending = None;
                self.pending_ticks = 0;
                current
            }
            Some(current) => {
                if self.pending == Some(candidate) {
                    self.pending_ticks = self.pending_ticks.saturating_add(1);
                } else {
                    self.pending = Some(candidate);
                    self.pending_ticks = 1;
                }
                // A plug/unplug edge is never debounced, and a transitional
                // state must be allowed to settle immediately.
                let immediate = edge || current == PowerPathState::Transitioning;
                if immediate || self.pending_ticks >= DEBOUNCE_TICKS {
                    candidate
                } else {
                    current
                }
            }
        };

        if previous != Some(target) {
            self.display = Some((target, now));
            self.pending = None;
            self.pending_ticks = 0;
        }

        let state_started = self.display.map(|(_, stamp)| stamp).unwrap_or(now);
        let state_duration_sec = now.saturating_duration_since(state_started).as_secs_f64();

        let raw_flags = RawPowerFlags {
            power_online: input.ac_online.unwrap_or(false),
            charging: input.charging.unwrap_or(false),
            discharging: input.discharging.unwrap_or(false),
            critical: input.critical.unwrap_or(false),
        };

        PowerPathSnapshot {
            state: target,
            headline: target.headline().to_string(),
            sublabel: target.sublabel().to_string(),
            plain_status: target.plain_status().to_string(),
            ac_online: input.ac_online,
            raw_rate_mw: rate_mw,
            smoothed_rate_w: ((smoothed_mw / 1000.0) * 100.0).round() / 100.0,
            rate_source,
            raw_flags,
            state_duration_sec: (state_duration_sec * 10.0).round() / 10.0,
            confidence: confidence_for(rate_source, input).to_string(),
        }
    }

    /// NirSoft-style ΔCapacity estimator: `mW = ΔmWh / Δh`.
    fn estimate_delta_mw(&self) -> Option<i32> {
        let &(oldest_stamp, oldest_mwh) = self.window.front()?;
        let &(latest_stamp, latest_mwh) = self.window.back()?;
        let elapsed = latest_stamp
            .saturating_duration_since(oldest_stamp)
            .as_secs_f64();
        if elapsed < DELTA_MIN_ELAPSED_SECS {
            return None;
        }
        let delta_mwh = latest_mwh as f64 - oldest_mwh as f64;
        let milliwatts = (delta_mwh / elapsed) * 3600.0;
        if !milliwatts.is_finite() {
            return None;
        }
        Some(milliwatts.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32)
    }
}

fn confidence_for(source: RateSource, input: &TelemetryInput) -> &'static str {
    let flags_known = input.charging.is_some() && input.discharging.is_some();
    match source {
        RateSource::HardwareIoctl | RateSource::NtPowerApi if flags_known => "high",
        RateSource::HardwareIoctl | RateSource::NtPowerApi => "medium",
        RateSource::WmiFallback => "medium",
        RateSource::DeltaCapacityEstimate | RateSource::Unavailable => "low",
    }
}

/// Strict 9-state classification order (see module docs / spec).
fn classify(
    input: &TelemetryInput,
    rate_mw: Option<i32>,
    edge_recent: bool,
    waiting_for_delta: bool,
) -> PowerPathState {
    if !input.battery_present {
        return PowerPathState::NoBattery;
    }
    if edge_recent || waiting_for_delta {
        return PowerPathState::Transitioning;
    }

    let ac = input.ac_online;
    let charging = input.charging == Some(true);
    let discharging = input.discharging == Some(true);
    let charge_pct = input.charge_pct.unwrap_or(0.0);

    if ac == Some(true) {
        // Battery electrically isolated behind open MOSFETs: no directional
        // flag claims charge/discharge *and* the measured rate is inside the
        // ADC deadband (or absent entirely).
        let isolated = (!discharging && !charging)
            || (!discharging
                && rate_mw
                    .map(|rate| rate.abs() <= BYPASS_DEADBAND_MW)
                    .unwrap_or(false));
        if isolated {
            return if charge_pct >= 98.0 {
                PowerPathState::AcBypassFull
            } else {
                PowerPathState::AcBypassLimitHold
            };
        }
        if discharging || rate_mw.map(|rate| rate < -BYPASS_DEADBAND_MW).unwrap_or(false) {
            return PowerPathState::AcHybridDrain;
        }
        if charge_pct >= 95.0
            && rate_mw
                .map(|rate| rate > BYPASS_DEADBAND_MW && rate <= TRICKLE_CEILING_MW)
                .unwrap_or(false)
        {
            return PowerPathState::AcTrickleTopOff;
        }
        if charging || rate_mw.map(|rate| rate > BYPASS_DEADBAND_MW).unwrap_or(false) {
            return PowerPathState::AcCharging;
        }
    } else if ac == Some(false)
        && (discharging || rate_mw.map(|rate| rate < -BYPASS_DEADBAND_MW).unwrap_or(false))
    {
        return PowerPathState::BatteryDischarging;
    }

    PowerPathState::BatteryIdleUnknown
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    fn input(rate: Option<i32>, ac: bool, charging: bool, discharging: bool, pct: f64) -> TelemetryInput {
        TelemetryInput {
            battery_present: true,
            ac_online: Some(ac),
            charging: Some(charging),
            discharging: Some(discharging),
            critical: Some(false),
            rate_mw: rate,
            rate_source: if rate.is_some() {
                RateSource::HardwareIoctl
            } else {
                RateSource::Unavailable
            },
            remaining_mwh: None,
            charge_pct: Some(pct),
        }
    }

    fn prime(tracker: &mut PowerPathTracker, tick: &TelemetryInput, start: Instant) -> PowerPathSnapshot {
        let mut snap = PowerPathSnapshot::default();
        for index in 0..DEBOUNCE_TICKS {
            snap = tracker.update(
                tick,
                start + Duration::from_millis(1500 * (index as u64 + 1)),
            );
        }
        snap
    }

    #[test]
    fn ec_jitter_locks_into_bypass_without_flicker() {
        let start = Instant::now();
        let mut tracker = PowerPathTracker::new();
        let mut now = start;

        // Line at 80%: no directional flags, ±150 mW noise from the fuel gauge.
        let initial = input(Some(90), true, false, false, 80.0);
        let mut snap = PowerPathSnapshot::default();
        for _ in 0..DEBOUNCE_TICKS {
            now += Duration::from_millis(1500);
            snap = tracker.update(&initial, now);
        }
        assert_eq!(snap.state, PowerPathState::AcBypassLimitHold);

        let jitter = [90, -60, 120, -140, 40, 100];
        for (index, rate) in jitter.iter().enumerate() {
            now += Duration::from_millis(1500);
            let snap = tracker.update(
                &input(
                    Some(*rate),
                    true,
                    false,
                    false,
                    80.0 + (index as f64 * 0.1),
                ),
                now,
            );
            assert_eq!(
                snap.state,
                PowerPathState::AcBypassLimitHold,
                "state flickered at jitter sample {index}"
            );
            assert!(snap.headline.contains("AC Bypass"));
        }
    }

    #[test]
    fn plugged_in_full_reports_bypass_full() {
        let start = Instant::now();
        let mut tracker = PowerPathTracker::new();
        let snap = prime(&mut tracker, &input(Some(0), true, false, false, 100.0), start);
        assert_eq!(snap.state, PowerPathState::AcBypassFull);
        assert_eq!(snap.headline, "AC Bypass · Battery Full");
    }

    #[test]
    fn plugged_in_negative_rate_reports_hybrid_drain() {
        let start = Instant::now();
        let mut tracker = PowerPathTracker::new();
        let snap = prime(&mut tracker, &input(Some(-9500), true, false, true, 62.0), start);
        assert_eq!(snap.state, PowerPathState::AcHybridDrain);
    }

    #[test]
    fn trickle_top_off_near_full() {
        let start = Instant::now();
        let mut tracker = PowerPathTracker::new();
        let snap = prime(&mut tracker, &input(Some(1400), true, true, false, 97.0), start);
        assert_eq!(snap.state, PowerPathState::AcTrickleTopOff);
    }

    #[test]
    fn unknown_rate_falls_back_to_delta_capacity() {
        let start = Instant::now();
        let mut tracker = PowerPathTracker::new();
        let mut tick = input(None, true, false, false, 80.0);
        tick.remaining_mwh = Some(42_000);

        let mut now = start;
        // The first 10 s cannot produce a trustworthy Δ yet.
        now += Duration::from_millis(1500);
        let early = tracker.update(&tick, now);
        assert_eq!(early.state, PowerPathState::Transitioning);
        assert_eq!(early.rate_source, RateSource::Unavailable);

        // ΔCapacity == 0 across >= 10 s proves the pack is electrically isolated.
        now += Duration::from_secs(11);
        let mut snap = tracker.update(&tick, now);
        assert_eq!(snap.rate_source, RateSource::DeltaCapacityEstimate);
        assert_eq!(snap.raw_rate_mw, Some(0));

        for _ in 0..DEBOUNCE_TICKS {
            now += Duration::from_millis(1500);
            snap = tracker.update(&tick, now);
        }
        assert_eq!(snap.state, PowerPathState::AcBypassLimitHold);
        assert_eq!(snap.confidence, "low");
    }

    #[test]
    fn delta_estimator_derives_negative_discharge_rate() {
        let start = Instant::now();
        let mut tracker = PowerPathTracker::new();
        let mut tick = input(None, false, false, false, 70.0);
        tick.remaining_mwh = Some(50_000);

        let mut now = start;
        now += Duration::from_millis(1000);
        tracker.update(&tick, now);
        tick.remaining_mwh = Some(50_000 - 25); // 25 mWh drained in 12 s => ~7.5 W
        now += Duration::from_secs(12);
        let snap = tracker.update(&tick, now);
        assert_eq!(snap.rate_source, RateSource::DeltaCapacityEstimate);
        let rate = snap.raw_rate_mw.expect("estimated rate");
        assert!((-7600..=-7400).contains(&rate), "unexpected estimate {rate}");
        assert_eq!(snap.state, PowerPathState::BatteryDischarging);
    }

    #[test]
    fn ac_edge_switches_immediately_then_settles() {
        let start = Instant::now();
        let mut tracker = PowerPathTracker::new();
        let mut now = start;

        let on_battery = input(Some(-12_000), false, false, true, 70.0);
        let mut snap = PowerPathSnapshot::default();
        for _ in 0..DEBOUNCE_TICKS {
            now += Duration::from_millis(1500);
            snap = tracker.update(&on_battery, now);
        }
        assert_eq!(snap.state, PowerPathState::BatteryDischarging);

        // Plug in: the very next tick must leave the stale state (no 3-tick wait).
        now += Duration::from_millis(1500);
        let plugged = input(Some(0), true, false, false, 70.0);
        snap = tracker.update(&plugged, now);
        assert_eq!(snap.state, PowerPathState::Transitioning);

        // Once the 2.5 s edge window passes, the transitional state settles at once.
        now += Duration::from_secs(3);
        snap = tracker.update(&plugged, now);
        assert_eq!(snap.state, PowerPathState::AcBypassLimitHold);
    }

    #[test]
    fn steady_state_rate_jitter_needs_three_ticks() {
        let start = Instant::now();
        let mut tracker = PowerPathTracker::new();
        let mut now = start;

        let discharging = input(Some(-9000), false, true, false, 55.0);
        let mut snap = PowerPathSnapshot::default();
        for _ in 0..DEBOUNCE_TICKS {
            now += Duration::from_millis(1500);
            snap = tracker.update(&discharging, now);
        }
        assert_eq!(snap.state, PowerPathState::BatteryDischarging);

        let idle = input(Some(0), false, false, false, 55.0);
        for tick in 0..DEBOUNCE_TICKS {
            now += Duration::from_millis(1500);
            snap = tracker.update(&idle, now);
            if tick < DEBOUNCE_TICKS - 1 {
                assert_eq!(snap.state, PowerPathState::BatteryDischarging);
            }
        }
        assert_eq!(snap.state, PowerPathState::BatteryIdleUnknown);
    }

    #[test]
    fn no_battery_is_reported_first() {
        let mut tracker = PowerPathTracker::new();
        let mut tick = input(None, true, false, false, 0.0);
        tick.battery_present = false;
        let snap = tracker.update(&tick, Instant::now());
        assert_eq!(snap.state, PowerPathState::NoBattery);
    }

    #[test]
    fn deadband_absorbs_micro_rates_while_discharging_flags_absent() {
        let start = Instant::now();
        let mut tracker = PowerPathTracker::new();
        let snap = prime(&mut tracker, &input(Some(-120), true, false, false, 91.0), start);
        assert_eq!(snap.state, PowerPathState::AcBypassLimitHold);
        assert!(snap.smoothed_rate_w.abs() < 0.15);
    }

    #[test]
    fn every_state_has_a_plain_language_sentence() {
        let states = [
            PowerPathState::NoBattery,
            PowerPathState::Transitioning,
            PowerPathState::AcBypassLimitHold,
            PowerPathState::AcBypassFull,
            PowerPathState::AcHybridDrain,
            PowerPathState::AcTrickleTopOff,
            PowerPathState::AcCharging,
            PowerPathState::BatteryDischarging,
            PowerPathState::BatteryIdleUnknown,
        ];
        for state in states {
            let sentence = state.plain_status();
            assert!(!sentence.is_empty(), "missing plain status for {state:?}");
            assert!(
                sentence.contains("battery") || sentence.contains("Battery"),
                "plain status for {state:?} must mention the battery: {sentence}"
            );
        }
        assert_eq!(
            PowerPathState::AcCharging.plain_status(),
            "Your battery is charging"
        );
        assert_eq!(
            PowerPathState::AcBypassFull.plain_status(),
            "Bypass charging — your battery is full"
        );
    }

    #[test]
    fn snapshot_carries_the_plain_status_sentence() {
        let start = Instant::now();
        let mut tracker = PowerPathTracker::new();
        let snap = prime(&mut tracker, &input(Some(15_000), true, true, false, 50.0), start);
        assert_eq!(snap.state, PowerPathState::AcCharging);
        assert_eq!(snap.plain_status, "Your battery is charging");
    }
}
