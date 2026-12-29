# Shared Battery Metric Formulas & Edge-Case Specifications

Both `/desktop-app` (Rust) and `/web-companion` (ES6+ JavaScript) implement the exact same formulas and edge-case rules defined below.

---

## 1. Core Capacity & Health Metrics

| Metric | Formula | Precision / Display |
|---|---|---|
| **Raw Health (%)** | `(FullChargedCapacity / DesignedCapacity) * 100`, only when **both** capacities are `> 0` | 1 decimal place (e.g., `91.4%`); otherwise `Unknown` |
| **Visual Ring (%)** | `clamp(RawHealth, 0.0, 100.0)` | Clamped to `100%` for ring geometry |
| **Wear Level (%)** | `max(0.0, 100.0 - RawHealth)` | 1 decimal place (e.g., `8.6%`) |
| **Charge Percentage (%)** | `(RemainingCapacity / FullChargedCapacity) * 100` | Integer or 1 decimal place, clamped `0–100%` |
| **Live Power (W)** | `Rate_mW / 1000.0` | Signed 1 decimal place (`+45.8 W` charging, `-14.2 W` discharging) |
| **Live Voltage (V)** | `Voltage_mV / 1000.0` | 2 decimal places (e.g., `12.48 V`) |
| **Temperature (°C)** | `(RawTenthsKelvin / 10.0) - 273.15` | 1 decimal place (e.g., `34.2 °C`) |

### Health Status Thresholds

| Health Range | Status Label | Color Token |
|---|---|---|
| `>= 80.0%` | **Healthy** | Green (`#10b981`) |
| `60.0% – 79.9%` | **Fair** | Amber (`#f59e0b`) |
| `< 60.0%` | **Replace Soon** | Red (`#ef4444`) |

---

## 2. Smoothed ETA Calculation

To prevent erratic remaining-time spikes caused by transient CPU turbo bursts:

1. Maintain a rolling ring buffer of the last **10 valid non-zero** `|Rate|` samples (in `mW`) for the active power direction (`charging` vs `discharging`). Reset the buffer whenever the power direction flips.
2. Compute `AvgRate_mW = sum(samples) / samples.len()`.
3. **Discharging:** `ETA_hours = RemainingCapacity_mWh / AvgRate_mW`.
4. **Charging:** `ETA_hours = max(0, FullChargedCapacity_mWh - RemainingCapacity_mWh) / AvgRate_mW`.
5. If `AvgRate_mW == 0` or no valid rate samples exist, fall back to Tier 1 `BatteryEstimatedTime` (ignoring `0xFFFFFFFF` sentinel).

---

## 3. Edge-Case Rules

1. **Health > 100% (Over-Provisioning):**
   - Keep exact raw `mWh` and exact raw percentage (e.g., `71400 / 70000 mWh = 102.0%`).
   - Clamp visual gauge arc to `100%`.
   - Set `overProvisioned = true` and render a tooltip explaining factory cell over-provisioning.
2. **Relative Capacity Flag (`BATTERY_CAPACITY_RELATIVE = 0x40000000`):**
   - Never label capacity values as `mWh` when `Capabilities & 0x40000000 != 0` or `<RelativeCapacity>1</RelativeCapacity>`.
   - Display unit `"rel. units"` instead of `"mWh"`.
3. **Missing / Unsupported Cycle Count:**
   - Firmware often returns `0xFFFFFFFF` or `0` when cycle counters are not exposed by the Embedded Controller / SMBus battery fuel gauge.
   - If `CycleCount` is absent/`0xFFFFFFFF`, or if `CycleCount == 0` when WMI `BatteryCycleCount` is unsupported or historical usage (`ActiveDcEnergy > 0` or `FullChargedCapacity < DesignedCapacity`) exists, display **`"Not reported by firmware"`** rather than misleading `0`.
4. **Missing Temperature:**
   - `IOCTL_BATTERY_QUERY_INFORMATION` (`BatteryTemperature`) frequently fails with `ERROR_INVALID_FUNCTION` (`0x1`). Treat as `null` and display **`"Not reported by firmware"`**.
5. **Desktop / No Internal Battery:**
   - If `SetupDiGetClassDevsW` finds 0 batteries and `GetSystemPowerStatus` reports `BatteryFlag == 128` (`No system battery`), render a clean **"No internal battery detected"** state without errors.
6. **Multi-Battery Systems:**
   - Enumerate every battery interface independently.
   - Compute aggregate totals (`sum(DesignedCapacity)`, `sum(FullChargedCapacity)`, `sum(RemainingCapacity)`, `sum(Rate)`) only across batteries sharing compatible absolute `mWh` units, and expose a per-battery selector.
   - Correlate tiers by **identity** (`unique_id` → `serial_number` → normalized `device_name`). Positional matching is used only for a single battery or when no identity fields are available at all; mismatched identities are never merged.
7. **Invalid Capacity Pair:**
   - Health is `Unknown` unless `design_capacity > 0` and `full_charged_capacity > 0`. A zero or missing denominator never yields `0%` or `Infinity`.
8. **Mixed Capacity Units:**
   - Relative (`BATTERY_CAPACITY_RELATIVE`) and absolute (`mWh`) capacities are never summed together. When a fleet mixes units, aggregate capacities and aggregate health stay `Unknown` and a `MIXED_CAPACITY_UNITS` notice is emitted.
9. **Hidden Wear (`ec_reports_no_fade`):**
   - If the pack has recorded cycles or historical discharge energy but the controller still reports `FullChargedCapacity == DesignedCapacity`, flag `ec_reports_no_fade` so the UI can explain that firmware is masking real wear.
10. **History Row Validity:**
    - Zero-discharge rows are dropped instead of producing division-by-zero drain rates.
    - `RecentUsage` durations are validated against the report's declared unit before being converted, so a unit change cannot inflate or deflate runtime estimates.

---

## 4. Power Path Classification

The pure `PowerPathTracker` classifies each tick into exactly one of nine states, in strict order, using debounced ACPI flags plus the measured rate:

| Order | State | Meaning |
|---|---|---|
| 1 | `NoBattery` | No pack detected |
| 2 | `Transitioning` | AC/flag change settling (debounce) |
| 3 | `AcBypassLimitHold` | AC online, charge limit reached, pack discharging into the board |
| 4 | `AcBypassFull` | AC online and pack full — board runs from AC |
| 5 | `AcHybridDrain` | AC online but the pack still supplies part of the load |
| 6 | `AcTrickleTopOff` | AC online, small positive rate (`≤ 2.5 W`) topping the pack off |
| 7 | `AcCharging` | AC online, pack charging above the trickle ceiling |
| 8 | `BatteryDischarging` | AC offline, pack supplying the board |
| 9 | `BatteryIdleUnknown` | AC offline and no measurable current |

- **Bypass deadband:** `|rate| ≤ 150 mW` counts as electrically idle, so the UI shows `0.00 W` rather than a noisy `+0.0 W`.
- **Debounce:** a new state must persist for **3 ticks** before it is published, which stops a single noisy sample from flipping the card.
- **Smoothing:** the displayed rate is an EMA (`α = 0.35`) of valid hardware samples.
- **Fallback:** if no tier exposes a rate for **30 s** (and at least 10 s have elapsed), the tracker estimates one from the `ΔCapacity` slope and marks the source as `delta_capacity_estimate`.
- **Source precedence:** `hardware_ioctl` → `nt_power_api` → `wmi_fallback` → `delta_capacity_estimate` → `unavailable`.
