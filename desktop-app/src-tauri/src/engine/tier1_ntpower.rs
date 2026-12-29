//! Tier 1.5: `CallNtPowerInformation(SystemBatteryState)` fast fallback.
//!
//! Used only when Tier 1 (`IOCTL_BATTERY_QUERY_STATUS`) fails or reports
//! `BATTERY_UNKNOWN_RATE` (`0x80000000`). It is a synchronous NtPower API call
//! with no COM/WMI initialization overhead, so it is safe on every tick.
//!
//! ## Critical sign guard
//!
//! `SYSTEM_BATTERY_STATE.Rate` is an *unsigned* `u32` in the Win32 headers, but
//! the firmware stores negative discharge rates as two's-complement signed
//! 32-bit values. Casting blindly yields +4.29 billion mW instead of
//! -15 000 mW, so the sentinel is checked first and only then is the value
//! reinterpreted as `i32`.

use serde::{Deserialize, Serialize};

/// `BATTERY_UNKNOWN_RATE` (0x80000000) as it appears in an unsigned field.
pub const BATTERY_UNKNOWN_RATE_RAW: u32 = 0x8000_0000;
/// `BATTERY_UNKNOWN_CAPACITY` (0xFFFFFFFF).
pub const BATTERY_UNKNOWN_CAPACITY_RAW: u32 = 0xFFFF_FFFF;

/// Decoded system battery state shared by Windows and test builds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct NtPowerBatteryState {
    pub ac_online: bool,
    pub battery_present: bool,
    pub charging: bool,
    pub discharging: bool,
    pub max_capacity_mwh: Option<u32>,
    pub remaining_mwh: Option<u32>,
    /// Signed milliwatts: positive while charging, negative while discharging.
    pub rate_mw: Option<i32>,
    pub estimated_time_sec: Option<u32>,
}

/// Raw `SYSTEM_BATTERY_STATE` projected into a platform-independent struct so
/// the decoding logic is unit-testable on any host.
#[derive(Debug, Clone, Copy, Default)]
pub struct RawNtBatteryState {
    pub ac_on_line: u8,
    pub battery_present: u8,
    pub charging: u8,
    pub discharging: u8,
    pub max_capacity: u32,
    pub remaining_capacity: u32,
    pub rate: u32,
    pub estimated_time: u32,
}

/// Maps a raw unsigned rate onto a signed mW value, rejecting the sentinel.
pub fn rate_from_raw(raw: u32) -> Option<i32> {
    if raw == BATTERY_UNKNOWN_RATE_RAW {
        None
    } else {
        // Explicit two's-complement reinterpretation (see module docs).
        Some(raw as i32)
    }
}

/// `0` and `0xFFFFFFFF` mean "unknown" for static capacities.
pub fn capacity_from_raw(raw: u32) -> Option<u32> {
    if raw == 0 || raw == BATTERY_UNKNOWN_CAPACITY_RAW {
        None
    } else {
        Some(raw)
    }
}

/// `BATTERY_UNKNOWN_TIME`.
pub fn time_from_raw(raw: u32) -> Option<u32> {
    if raw == u32::MAX {
        None
    } else {
        Some(raw)
    }
}

/// Pure decoder used by both the real API path and the unit tests.
pub fn decode(raw: &RawNtBatteryState) -> NtPowerBatteryState {
    NtPowerBatteryState {
        ac_online: raw.ac_on_line != 0,
        battery_present: raw.battery_present != 0,
        charging: raw.charging != 0,
        discharging: raw.discharging != 0,
        max_capacity_mwh: capacity_from_raw(raw.max_capacity),
        // Remaining capacity `0` is meaningful (fully drained).
        remaining_mwh: if raw.remaining_capacity == BATTERY_UNKNOWN_CAPACITY_RAW {
            None
        } else {
            Some(raw.remaining_capacity)
        },
        rate_mw: rate_from_raw(raw.rate),
        estimated_time_sec: time_from_raw(raw.estimated_time),
    }
}

#[cfg(windows)]
pub fn query_system_battery_state() -> Option<NtPowerBatteryState> {
    use std::mem::size_of;
    use windows::Win32::System::Power::{
        CallNtPowerInformation, SystemBatteryState, SYSTEM_BATTERY_STATE,
    };

    let mut state = SYSTEM_BATTERY_STATE::default();
    let status = unsafe {
        CallNtPowerInformation(
            SystemBatteryState,
            None,
            0,
            Some(&mut state as *mut _ as *mut core::ffi::c_void),
            size_of::<SYSTEM_BATTERY_STATE>() as u32,
        )
    };
    if status.0 < 0 {
        return None;
    }

    Some(decode(&RawNtBatteryState {
        ac_on_line: state.AcOnLine.0,
        battery_present: state.BatteryPresent.0,
        charging: state.Charging.0,
        discharging: state.Discharging.0,
        max_capacity: state.MaxCapacity,
        remaining_capacity: state.RemainingCapacity,
        rate: state.Rate,
        estimated_time: state.EstimatedTime,
    }))
}

#[cfg(not(windows))]
pub fn query_system_battery_state() -> Option<NtPowerBatteryState> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unsigned_rate_two_complement_casts_to_negative_mw() {
        // 0xFFFFC568 == -15000 as i32.
        assert_eq!(rate_from_raw(0xFFFF_C568u32), Some(-15_000));
        assert_eq!(rate_from_raw(0xFFFF_C568u32), Some(-15_000));
        // BATTERY_UNKNOWN_RATE is rejected, never +2.1 billion.
        assert_eq!(rate_from_raw(0x8000_0000u32), None);
        assert_eq!(rate_from_raw(0), Some(0));
        assert_eq!(rate_from_raw(15_000), Some(15_000));
    }

    #[test]
    fn capacity_sentinels_are_rejected() {
        assert_eq!(capacity_from_raw(0), None);
        assert_eq!(capacity_from_raw(0xFFFF_FFFF), None);
        assert_eq!(capacity_from_raw(62_994), Some(62_994));
        assert_eq!(time_from_raw(0xFFFF_FFFF), None);
        assert_eq!(time_from_raw(3600), Some(3600));
    }

    #[test]
    fn decode_maps_flags_and_signed_rate() {
        let state = decode(&RawNtBatteryState {
            ac_on_line: 0,
            battery_present: 1,
            charging: 0,
            discharging: 1,
            max_capacity: 62_994,
            remaining_capacity: 40_000,
            rate: 0xFFFF_D8F0, // -10_000 mW
            estimated_time: 7200,
        });
        assert!(!state.ac_online);
        assert!(state.battery_present);
        assert!(state.discharging);
        assert_eq!(state.rate_mw, Some(-10_000));
        assert_eq!(state.remaining_mwh, Some(40_000));
        assert_eq!(state.max_capacity_mwh, Some(62_994));
        assert_eq!(state.estimated_time_sec, Some(7200));
    }

    #[test]
    fn decode_keeps_zero_remaining_capacity() {
        let state = decode(&RawNtBatteryState {
            battery_present: 1,
            remaining_capacity: 0,
            max_capacity: 0,
            ..Default::default()
        });
        assert_eq!(state.remaining_mwh, Some(0));
        assert_eq!(state.max_capacity_mwh, None);
    }
}
