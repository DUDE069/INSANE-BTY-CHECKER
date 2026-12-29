use crate::engine::diagnostics::DiagnosticLog;
use crate::engine::metrics::tenths_kelvin_to_celsius;
use crate::engine::models::SystemPowerSummary;

/// `BATTERY_UNKNOWN_CAPACITY`
pub const UNKNOWN_CAPACITY: u32 = u32::MAX;
/// `BATTERY_UNKNOWN_VOLTAGE`
pub const UNKNOWN_VOLTAGE: u32 = u32::MAX;
/// `BATTERY_UNKNOWN_TIME`
pub const UNKNOWN_TIME: u32 = u32::MAX;
/// `BATTERY_UNKNOWN_RATE` (0x80000000 as a signed rate)
pub const UNKNOWN_RATE: i32 = i32::MIN;

/// Static capacities are only meaningful when non-zero and not a sentinel.
pub fn capacity_from_raw(value: u32) -> Option<u32> {
    if value == 0 || value == UNKNOWN_CAPACITY {
        None
    } else {
        Some(value)
    }
}

/// Remaining capacity `0` is valid (pack fully drained); only the sentinel is dropped.
pub fn remaining_from_raw(value: u32) -> Option<u32> {
    if value == UNKNOWN_CAPACITY {
        None
    } else {
        Some(value)
    }
}

pub fn voltage_from_raw(value: u32) -> Option<u32> {
    if value == 0 || value == UNKNOWN_VOLTAGE {
        None
    } else {
        Some(value)
    }
}

pub fn time_from_raw(value: u32) -> Option<u32> {
    if value == UNKNOWN_TIME {
        None
    } else {
        Some(value)
    }
}

/// `0 mW` is valid on AC idle; only `BATTERY_UNKNOWN_RATE` / 0xFFFFFFFF are dropped.
pub fn rate_from_raw(value: i32) -> Option<i32> {
    if value == UNKNOWN_RATE || value == u32::MAX as i32 {
        None
    } else {
        Some(value)
    }
}

/// Static inventory + live status for one battery interface.
///
/// Every state/flag is tri-state: `None` means the corresponding IOCTL did not
/// succeed, allowing `CallNtPowerInformation` / Tier 2 (WMI) fallbacks to fill
/// it in instead of being shadowed by a default `false`.
#[derive(Debug, Clone, Default)]
pub struct Tier1Battery {
    pub index: usize,
    pub device_path: String,
    pub instance_name: Option<String>,
    pub device_name: Option<String>,
    pub manufacturer: Option<String>,
    pub serial_number: Option<String>,
    pub unique_id: Option<String>,
    pub manufacture_date: Option<String>,
    pub chemistry: Option<String>,
    pub capabilities: Option<u32>,
    pub relative_capacity: Option<bool>,
    pub designed_capacity: Option<u32>,
    pub full_charged_capacity: Option<u32>,
    pub cycle_count: Option<u32>,
    pub temperature_c: Option<f64>,
    pub estimated_time_sec: Option<u32>,
    pub remaining_capacity: Option<u32>,
    pub voltage_mv: Option<u32>,
    pub rate_mw: Option<i32>,
    pub power_state: Option<u32>,
    pub ac_online: Option<bool>,
    pub charging: Option<bool>,
    pub discharging: Option<bool>,
    pub critical: Option<bool>,
    /// True only when `IOCTL_BATTERY_QUERY_STATUS` succeeded for this tick.
    pub status_available: bool,
    /// Raw `DeviceIoControl` error for the failed status query (0 when unknown).
    pub last_status_error: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct Tier1Result {
    pub system_power: Option<SystemPowerSummary>,
    pub batteries: Vec<Tier1Battery>,
    pub status_message: String,
    /// True when the interface list was rebuilt during this poll.
    pub reenumerated: bool,
    /// True when a sleep/wake gap invalidated the cached handles.
    pub reenumerated_after_wake: bool,
    /// Stable identity of the interface list (`path#tag` joined) used by the
    /// engine to invalidate static spec caches only when the hardware changes.
    pub device_signature: String,
}

#[cfg(windows)]
mod win_impl {
    use super::*;
    use std::ffi::OsString;
    use std::mem::{offset_of, size_of, zeroed};
    use std::os::windows::ffi::OsStringExt;
    use std::time::{Duration, Instant};
    use windows::core::{GUID, PCWSTR};
    use windows::Win32::Devices::DeviceAndDriverInstallation::{
        SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW,
        SetupDiGetDeviceInterfaceDetailW, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, HDEVINFO,
        SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    };
    use windows::Win32::Foundation::{
        CloseHandle, GetLastError, ERROR_FILE_NOT_FOUND, ERROR_GEN_FAILURE, ERROR_INSUFFICIENT_BUFFER,
        ERROR_NO_SUCH_DEVICE, HANDLE, INVALID_HANDLE_VALUE,
    };
    use windows::Win32::Storage::FileSystem::{
        CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_GENERIC_READ, FILE_SHARE_READ, FILE_SHARE_WRITE,
        OPEN_EXISTING,
    };
    use windows::Win32::System::IO::DeviceIoControl;
    use windows::Win32::System::Power::{
        BatteryDeviceName, BatteryEstimatedTime, BatteryInformation, BatteryManufactureDate,
        BatteryManufactureName, BatterySerialNumber, BatteryTemperature, BatteryUniqueID,
        GetSystemPowerStatus, BATTERY_CAPACITY_RELATIVE, BATTERY_CHARGING, BATTERY_CRITICAL,
        BATTERY_DISCHARGING, BATTERY_INFORMATION, BATTERY_MANUFACTURE_DATE, BATTERY_POWER_ON_LINE,
        BATTERY_QUERY_INFORMATION, BATTERY_QUERY_INFORMATION_LEVEL, BATTERY_STATUS,
        BATTERY_WAIT_STATUS, IOCTL_BATTERY_QUERY_INFORMATION, IOCTL_BATTERY_QUERY_STATUS,
        IOCTL_BATTERY_QUERY_TAG, SYSTEM_POWER_STATUS,
    };
    use windows::Win32::System::SystemInformation::GetTickCount64;

    const GUID_DEVCLASS_BATTERY: GUID = GUID::from_u128(0x72631e54_78a4_11d0_bcf7_00aa00b7b32a);
    /// Full-charge capacity / cycle count drift refresh (design capacity and
    /// identity strings are only read once per enumeration).
    const STATIC_REFRESH_INTERVAL: Duration = Duration::from_secs(90);
    /// With no cached handles there is no way to observe `ERROR_NO_SUCH_DEVICE`,
    /// so poll discovery occasionally so a hot-plugged/late pack can appear.
    const EMPTY_RETRY_INTERVAL: Duration = Duration::from_secs(10);
    /// Temperature/estimated-time refresh cadence once the IOCTLs are known to work.
    const SLOW_PROBE_INTERVAL: Duration = Duration::from_secs(10);
    /// A tick-clock vs monotonic-clock divergence larger than this means the
    /// machine slept and the open handles may be stale.
    const WAKE_GAP_THRESHOLD_MS: u64 = 5_000;

    struct DevInfoGuard(HDEVINFO);
    impl Drop for DevInfoGuard {
        fn drop(&mut self) {
            unsafe {
                let _ = SetupDiDestroyDeviceInfoList(self.0);
            }
        }
    }

    struct HandleGuard(HANDLE);
    // Kernel handles are valid from any thread; the raw pointer just prevents the
    // automatic `Send` impl.
    unsafe impl Send for HandleGuard {}
    impl Drop for HandleGuard {
        fn drop(&mut self) {
            if !self.0.is_invalid() {
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct CachedDevice {
        handle: HandleGuard,
        tag: u32,
        raw: Tier1Battery,
        temp_probed: bool,
        temp_supported: bool,
        eta_probed: bool,
        eta_supported: bool,
        last_static_refresh: Instant,
        last_slow_probe: Instant,
    }

    /// Handles + battery tags kept open across ticks. Re-enumeration (the
    /// expensive `SetupDi*` + `CreateFileW` path) happens only when the list is
    /// empty, a device disappears, the battery tag changes, or the machine
    /// wakes from sleep. Handles are closed by `HandleGuard::drop`.
    struct PersistentBatteryHandles {
        devices: Vec<CachedDevice>,
        last_tick_ms: u64,
    }

    impl PersistentBatteryHandles {
        fn new() -> Self {
            Self {
                devices: Vec::new(),
                last_tick_ms: 0,
            }
        }

        fn is_empty(&self) -> bool {
            self.devices.is_empty()
        }

        fn clear(&mut self) {
            // `HandleGuard::drop` closes every kernel handle here.
            self.devices.clear();
        }

        fn signature(&self) -> String {
            let mut parts: Vec<String> = self
                .devices
                .iter()
                .map(|device| format!("{}#{}", device.raw.device_path, device.tag))
                .collect();
            parts.sort();
            parts.join("|")
        }
    }

    pub struct Tier1Service {
        handles: PersistentBatteryHandles,
        diagnostics: DiagnosticLog,
        last_ac_online: Option<bool>,
        last_poll: Option<Instant>,
        status_message: String,
        needs_enumeration: bool,
        last_enumeration: Instant,
        wake_pending: bool,
    }

    impl Tier1Service {
        pub fn new(diagnostics: DiagnosticLog) -> Self {
            Self {
                handles: PersistentBatteryHandles::new(),
                diagnostics,
                last_ac_online: None,
                last_poll: None,
                status_message: "Enumerating battery interfaces".to_string(),
                needs_enumeration: true,
                last_enumeration: Instant::now(),
                wake_pending: false,
            }
        }

        pub fn collect(&mut self) -> Tier1Result {
            // Sleep/wake detection: monotonic elapsed vs sleep-inclusive ticks.
            let wake = self.detect_sleep_gap();
            if wake {
                self.diagnostics.record(
                    "tier1_ioctl",
                    None,
                    "Wake from sleep detected — dropping cached battery handles",
                );
                self.handles.clear();
                self.needs_enumeration = true;
                self.wake_pending = true;
            }

            let system_power = query_system_power();
            let current_ac = system_power.as_ref().map(|s| s.ac_line_online);
            self.last_ac_online = current_ac;

            let mut reenumerated = false;
            let mut reenumerated_after_wake = false;
            if self.needs_enumeration
                || (self.handles.is_empty() && self.last_enumeration.elapsed() >= EMPTY_RETRY_INTERVAL)
            {
                self.enumerate();
                self.needs_enumeration = false;
                reenumerated = true;
                reenumerated_after_wake = self.wake_pending;
                self.wake_pending = false;
            }

            let refresh_static = self
                .handles
                .devices
                .iter()
                .any(|device| device.last_static_refresh.elapsed() >= STATIC_REFRESH_INTERVAL);

            let mut out = Vec::with_capacity(self.handles.devices.len());
            let mut invalidated = false;
            for device in &mut self.handles.devices {
                if refresh_static {
                    refresh_dynamic_static(device);
                }
                let (valid, battery) = poll_live(device, &self.diagnostics);
                if !valid {
                    invalidated = true;
                }
                out.push(battery);
            }

            if invalidated {
                // A handle was swapped/removed. Drop the cache and rebuild on the next tick.
                self.handles.clear();
                self.needs_enumeration = true;
                self.status_message = "Re-enumerating battery interfaces".to_string();
            } else if out.is_empty() {
                self.status_message = "No batteries enumerated via IOCTL".to_string();
            } else {
                self.status_message = format!("Active ({} battery device(s))", out.len());
            }

            Tier1Result {
                system_power,
                batteries: out,
                status_message: self.status_message.clone(),
                reenumerated,
                reenumerated_after_wake,
                device_signature: self.handles.signature(),
            }
        }

        fn detect_sleep_gap(&mut self) -> bool {
            let now = Instant::now();
            let wake = match self.last_poll {
                Some(previous) => {
                    let monotonic = now.saturating_duration_since(previous).as_millis() as u64;
                    let tick = unsafe { GetTickCount64() };
                    let slept = self.handles.last_tick_ms != 0
                        && tick.saturating_sub(self.handles.last_tick_ms)
                            > monotonic + WAKE_GAP_THRESHOLD_MS;
                    self.handles.last_tick_ms = tick;
                    slept
                }
                None => {
                    self.handles.last_tick_ms = unsafe { GetTickCount64() };
                    false
                }
            };
            self.last_poll = Some(now);
            wake
        }

        fn enumerate(&mut self) {
            self.handles.clear();
            self.last_enumeration = Instant::now();

            let hdev = match unsafe {
                SetupDiGetClassDevsW(
                    Some(&GUID_DEVCLASS_BATTERY),
                    None,
                    None,
                    DIGCF_PRESENT | DIGCF_DEVICEINTERFACE,
                )
            } {
                Ok(handle) if !handle.is_invalid() => DevInfoGuard(handle),
                Ok(_) | Err(_) => {
                    let error = unsafe { GetLastError() }.0;
                    self.diagnostics.record(
                        "tier1_ioctl",
                        Some(error),
                        "SetupDiGetClassDevsW failed for GUID_DEVCLASS_BATTERY",
                    );
                    self.status_message = "SetupDiGetClassDevsW unavailable".to_string();
                    return;
                }
            };

            let mut index: u32 = 0;
            loop {
                let mut iface_data = SP_DEVICE_INTERFACE_DATA {
                    cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32,
                    ..unsafe { zeroed() }
                };
                if unsafe {
                    SetupDiEnumDeviceInterfaces(
                        hdev.0,
                        None,
                        &GUID_DEVCLASS_BATTERY,
                        index,
                        &mut iface_data,
                    )
                }
                .is_err()
                {
                    break;
                }
                index += 1;

                let mut required_size: u32 = 0;
                unsafe {
                    let _ = SetupDiGetDeviceInterfaceDetailW(
                        hdev.0,
                        &iface_data,
                        None,
                        0,
                        Some(&mut required_size),
                        None,
                    );
                }
                if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER || required_size == 0 {
                    let error = unsafe { GetLastError() }.0;
                    self.diagnostics.record(
                        "tier1_ioctl",
                        Some(error),
                        "SetupDiGetDeviceInterfaceDetailW size probe failed",
                    );
                    continue;
                }

                let word_count = (required_size as usize).div_ceil(size_of::<u32>());
                let mut detail_buf = vec![0u32; word_count];
                let detail_ptr = detail_buf.as_mut_ptr() as *mut SP_DEVICE_INTERFACE_DETAIL_DATA_W;
                unsafe {
                    (*detail_ptr).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
                }
                if unsafe {
                    SetupDiGetDeviceInterfaceDetailW(
                        hdev.0,
                        &iface_data,
                        Some(detail_ptr),
                        required_size,
                        None,
                        None,
                    )
                }
                .is_err()
                {
                    let error = unsafe { GetLastError() }.0;
                    self.diagnostics.record(
                        "tier1_ioctl",
                        Some(error),
                        "SetupDiGetDeviceInterfaceDetailW failed",
                    );
                    continue;
                }

                // SAFETY: the NUL scan is bounded by the byte length the API
                // actually allocated, never by scanning until a random NUL in
                // adjacent memory (the previous unbounded-read bug).
                let detail_len = required_size as usize;
                let path_offset = offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath);
                let max_units = detail_len
                    .saturating_sub(path_offset)
                    .saturating_div(size_of::<u16>());
                if max_units == 0 {
                    continue;
                }
                let path_slice = unsafe {
                    std::slice::from_raw_parts((*detail_ptr).DevicePath.as_ptr(), max_units)
                };
                let nul = path_slice
                    .iter()
                    .position(|&unit| unit == 0)
                    .unwrap_or(max_units);
                let path_wide = path_slice[..nul].to_vec();
                if path_wide.is_empty() {
                    continue;
                }
                let device_path = OsString::from_wide(&path_wide)
                    .to_string_lossy()
                    .to_string();

                // Read-only access is sufficient for every query we perform and avoids
                // spurious ACCESS_DENIED failures when running unelevated.
                let handle = match unsafe {
                    CreateFileW(
                        PCWSTR(path_wide.as_ptr()),
                        FILE_GENERIC_READ.0,
                        FILE_SHARE_READ | FILE_SHARE_WRITE,
                        None,
                        OPEN_EXISTING,
                        FILE_ATTRIBUTE_NORMAL,
                        None,
                    )
                } {
                    Ok(handle) if handle != INVALID_HANDLE_VALUE && !handle.is_invalid() => {
                        HandleGuard(handle)
                    }
                    _ => {
                        let error = unsafe { GetLastError() }.0;
                        self.diagnostics.record(
                            "tier1_ioctl",
                            Some(error),
                            format!("CreateFileW failed for battery interface {device_path}"),
                        );
                        continue;
                    }
                };

                let tag = match query_tag(handle.0) {
                    Ok(tag) if tag != 0 => tag,
                    Ok(_) => {
                        self.diagnostics.record(
                            "tier1_ioctl",
                            None,
                            format!("IOCTL_BATTERY_QUERY_TAG returned tag 0 for {device_path}"),
                        );
                        continue;
                    }
                    Err(error) => {
                        self.diagnostics.record(
                            "tier1_ioctl",
                            Some(error),
                            format!("IOCTL_BATTERY_QUERY_TAG failed for {device_path}"),
                        );
                        continue;
                    }
                };

                let mut raw = Tier1Battery {
                    index: self.handles.devices.len(),
                    instance_name: derive_instance_name(&device_path),
                    device_path,
                    ..Default::default()
                };
                apply_static_information(&mut raw, handle.0, tag, &self.diagnostics);
                raw.device_name = query_battery_string(handle.0, tag, BatteryDeviceName);
                raw.manufacturer = query_battery_string(handle.0, tag, BatteryManufactureName);
                raw.serial_number = query_battery_string(handle.0, tag, BatterySerialNumber);
                raw.unique_id = query_battery_string(handle.0, tag, BatteryUniqueID);
                raw.manufacture_date = query_manufacture_date(handle.0, tag);

                let mut temp_supported = false;
                if let Ok(value) = read_temperature(handle.0, tag) {
                    temp_supported = true;
                    raw.temperature_c = value;
                }
                let mut eta_supported = false;
                if let Ok(value) = read_estimated_time(handle.0, tag) {
                    eta_supported = true;
                    raw.estimated_time_sec = value;
                }

                self.handles.devices.push(CachedDevice {
                    handle,
                    tag,
                    raw,
                    temp_probed: true,
                    temp_supported,
                    eta_probed: true,
                    eta_supported,
                    last_static_refresh: Instant::now(),
                    last_slow_probe: Instant::now(),
                });
            }
        }
    }

    /// Converts a device-interface path like `\\?\ACPI#PNP0C0A#1_0#{guid}`
    /// into the ACPI instance name WMI exposes (`ACPI\PNP0C0A\1_0`).
    fn derive_instance_name(device_path: &str) -> Option<String> {
        let cleaned = device_path.trim_start_matches("\\\\?\\");
        let mut parts = cleaned.split('#');
        let vendor = parts.next()?;
        if !vendor.eq_ignore_ascii_case("ACPI") {
            return None;
        }
        let device = parts.next()?;
        match parts.next() {
            Some(instance) if !instance.starts_with('{') => {
                Some(format!("{vendor}\\{device}\\{instance}"))
            }
            _ => Some(format!("{vendor}\\{device}")),
        }
    }

    fn apply_static_information(
        raw: &mut Tier1Battery,
        handle: HANDLE,
        tag: u32,
        diagnostics: &DiagnosticLog,
    ) {
        match query_information(handle, tag) {
            Ok(info) => {
                raw.relative_capacity = Some((info.Capabilities & BATTERY_CAPACITY_RELATIVE) != 0);
                raw.capabilities = Some(info.Capabilities);
                raw.designed_capacity = capacity_from_raw(info.DesignedCapacity);
                raw.full_charged_capacity = capacity_from_raw(info.FullChargedCapacity);
                raw.cycle_count = if info.CycleCount == UNKNOWN_CAPACITY {
                    None
                } else {
                    Some(info.CycleCount)
                };
                let chemistry = String::from_utf8_lossy(&info.Chemistry)
                    .trim_matches('\0')
                    .trim()
                    .to_string();
                if !chemistry.is_empty() {
                    raw.chemistry = Some(chemistry);
                }
            }
            Err(error) => diagnostics.record(
                "tier1_ioctl",
                Some(error),
                "IOCTL_BATTERY_QUERY_INFORMATION(BatteryInformation) failed",
            ),
        }
    }

    /// Refreshes only the slow-moving fields that can drift over time.
    fn refresh_dynamic_static(device: &mut CachedDevice) {
        if let Ok(info) = query_information(device.handle.0, device.tag) {
            device.raw.relative_capacity =
                Some((info.Capabilities & BATTERY_CAPACITY_RELATIVE) != 0);
            device.raw.capabilities = Some(info.Capabilities);
            device.raw.full_charged_capacity = capacity_from_raw(info.FullChargedCapacity);
            device.raw.cycle_count = if info.CycleCount == UNKNOWN_CAPACITY {
                None
            } else {
                Some(info.CycleCount)
            };
        }
        device.last_static_refresh = Instant::now();
    }

    /// Returns `(still_valid, battery)`. `still_valid == false` requests re-enumeration.
    fn poll_live(device: &mut CachedDevice, diagnostics: &DiagnosticLog) -> (bool, Tier1Battery) {
        // Temperature/ETA are validated once, then refreshed on a slow cadence so a
        // steady-state tick only performs the status IOCTL.
        if device.last_slow_probe.elapsed() >= SLOW_PROBE_INTERVAL {
            device.last_slow_probe = Instant::now();

            if !device.temp_probed {
                device.temp_probed = true;
                match read_temperature(device.handle.0, device.tag) {
                    Ok(value) => {
                        device.temp_supported = true;
                        device.raw.temperature_c = value;
                    }
                    Err(()) => device.temp_supported = false,
                }
            } else if device.temp_supported {
                match read_temperature(device.handle.0, device.tag) {
                    Ok(value) => device.raw.temperature_c = value,
                    Err(()) => device.temp_supported = false,
                }
            }

            if !device.eta_probed {
                device.eta_probed = true;
                match read_estimated_time(device.handle.0, device.tag) {
                    Ok(value) => {
                        device.eta_supported = true;
                        device.raw.estimated_time_sec = value;
                    }
                    Err(()) => device.eta_supported = false,
                }
            } else if device.eta_supported {
                match read_estimated_time(device.handle.0, device.tag) {
                    Ok(value) => device.raw.estimated_time_sec = value,
                    Err(()) => device.eta_supported = false,
                }
            }
        }

        let mut out = device.raw.clone();
        out.status_available = false;
        out.last_status_error = None;

        let status = match query_status(device.handle.0, device.tag) {
            Ok(status) => status,
            Err(error) => {
                out.last_status_error = Some(error);
                let removed = error == ERROR_NO_SUCH_DEVICE.0
                    || error == ERROR_FILE_NOT_FOUND.0
                    || error == ERROR_GEN_FAILURE.0;
                let tag_changed = query_tag(device.handle.0)
                    .map(|tag| tag != device.tag)
                    .unwrap_or(false);
                if !removed && !tag_changed {
                    diagnostics.record(
                        "tier1_ioctl",
                        Some(error),
                        "IOCTL_BATTERY_QUERY_STATUS failed (falling through to NtPower/WMI)",
                    );
                }
                if removed || tag_changed {
                    return (false, out);
                }
                return (true, out);
            }
        };

        out.status_available = true;
        out.power_state = Some(status.PowerState);
        out.ac_online = Some((status.PowerState & BATTERY_POWER_ON_LINE) != 0);
        out.discharging = Some((status.PowerState & BATTERY_DISCHARGING) != 0);
        out.charging = Some((status.PowerState & BATTERY_CHARGING) != 0);
        out.critical = Some((status.PowerState & BATTERY_CRITICAL) != 0);
        out.remaining_capacity = remaining_from_raw(status.Capacity);
        out.voltage_mv = voltage_from_raw(status.Voltage);
        out.rate_mw = rate_from_raw(status.Rate);

        (true, out)
    }

    pub fn query_system_power() -> Option<SystemPowerSummary> {
        let mut status: SYSTEM_POWER_STATUS = unsafe { zeroed() };
        if unsafe { GetSystemPowerStatus(&mut status) }.is_err() {
            return None;
        }
        let battery_present = status.BatteryFlag != 128 && status.BatteryFlag != 255;
        Some(SystemPowerSummary {
            ac_line_online: status.ACLineStatus == 1,
            battery_flag: status.BatteryFlag,
            battery_present,
            battery_life_percent: (status.BatteryLifePercent <= 100)
                .then_some(status.BatteryLifePercent),
            battery_saver_active: (status.SystemStatusFlag & 1) != 0,
            battery_life_time_sec: time_from_raw(status.BatteryLifeTime),
            battery_full_life_time_sec: time_from_raw(status.BatteryFullLifeTime),
        })
    }

    fn query_information(handle: HANDLE, tag: u32) -> Result<BATTERY_INFORMATION, u32> {
        let query = BATTERY_QUERY_INFORMATION {
            BatteryTag: tag,
            InformationLevel: BatteryInformation,
            AtRate: 0,
        };
        let mut info: BATTERY_INFORMATION = unsafe { zeroed() };
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_BATTERY_QUERY_INFORMATION,
                Some(&query as *const _ as *const _),
                size_of::<BATTERY_QUERY_INFORMATION>() as u32,
                Some(&mut info as *mut _ as *mut _),
                size_of::<BATTERY_INFORMATION>() as u32,
                Some(&mut returned),
                None,
            )
        };
        match ok {
            Ok(()) => Ok(info),
            Err(_) => Err(unsafe { GetLastError() }.0),
        }
    }

    fn query_status(handle: HANDLE, tag: u32) -> Result<BATTERY_STATUS, u32> {
        let wait = BATTERY_WAIT_STATUS {
            BatteryTag: tag,
            Timeout: 0,
            PowerState: 0,
            LowCapacity: 0,
            HighCapacity: 0,
        };
        let mut status: BATTERY_STATUS = unsafe { zeroed() };
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_BATTERY_QUERY_STATUS,
                Some(&wait as *const _ as *const _),
                size_of::<BATTERY_WAIT_STATUS>() as u32,
                Some(&mut status as *mut _ as *mut _),
                size_of::<BATTERY_STATUS>() as u32,
                Some(&mut returned),
                None,
            )
        };
        match ok {
            Ok(()) => Ok(status),
            Err(_) => Err(unsafe { GetLastError() }.0),
        }
    }

    fn query_tag(handle: HANDLE) -> Result<u32, u32> {
        let wait_ms: u32 = 0;
        let mut tag: u32 = 0;
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_BATTERY_QUERY_TAG,
                Some(&wait_ms as *const _ as *const _),
                size_of::<u32>() as u32,
                Some(&mut tag as *mut _ as *mut _),
                size_of::<u32>() as u32,
                Some(&mut returned),
                None,
            )
        };
        match ok {
            Ok(()) => Ok(tag),
            Err(_) => Err(unsafe { GetLastError() }.0),
        }
    }

    fn query_u32_level(
        handle: HANDLE,
        tag: u32,
        level: BATTERY_QUERY_INFORMATION_LEVEL,
    ) -> Option<u32> {
        let query = BATTERY_QUERY_INFORMATION {
            BatteryTag: tag,
            InformationLevel: level,
            AtRate: 0,
        };
        let mut value: u32 = 0;
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_BATTERY_QUERY_INFORMATION,
                Some(&query as *const _ as *const _),
                size_of::<BATTERY_QUERY_INFORMATION>() as u32,
                Some(&mut value as *mut _ as *mut _),
                size_of::<u32>() as u32,
                Some(&mut returned),
                None,
            )
        };
        ok.is_ok().then_some(value)
    }

    fn read_temperature(handle: HANDLE, tag: u32) -> Result<Option<f64>, ()> {
        match query_u32_level(handle, tag, BatteryTemperature) {
            Some(raw) => Ok(tenths_kelvin_to_celsius(raw)),
            None => Err(()),
        }
    }

    fn read_estimated_time(handle: HANDLE, tag: u32) -> Result<Option<u32>, ()> {
        query_u32_level(handle, tag, BatteryEstimatedTime)
            .map(time_from_raw)
            .ok_or(())
    }

    fn query_battery_string(
        handle: HANDLE,
        tag: u32,
        level: BATTERY_QUERY_INFORMATION_LEVEL,
    ) -> Option<String> {
        let query = BATTERY_QUERY_INFORMATION {
            BatteryTag: tag,
            InformationLevel: level,
            AtRate: 0,
        };
        let mut buf = vec![0u16; 256];
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_BATTERY_QUERY_INFORMATION,
                Some(&query as *const _ as *const _),
                size_of::<BATTERY_QUERY_INFORMATION>() as u32,
                Some(buf.as_mut_ptr() as *mut _),
                (buf.len() * size_of::<u16>()) as u32,
                Some(&mut returned),
                None,
            )
        };
        if ok.is_err() || returned == 0 {
            return None;
        }
        let u16_len = (returned as usize / 2).min(buf.len());
        let nul = buf[..u16_len]
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(u16_len);
        let text = OsString::from_wide(&buf[..nul])
            .to_string_lossy()
            .trim()
            .to_string();
        (!text.is_empty()).then_some(text)
    }

    fn query_manufacture_date(handle: HANDLE, tag: u32) -> Option<String> {
        let query = BATTERY_QUERY_INFORMATION {
            BatteryTag: tag,
            InformationLevel: BatteryManufactureDate,
            AtRate: 0,
        };
        let mut date: BATTERY_MANUFACTURE_DATE = unsafe { zeroed() };
        let mut returned = 0u32;
        let ok = unsafe {
            DeviceIoControl(
                handle,
                IOCTL_BATTERY_QUERY_INFORMATION,
                Some(&query as *const _ as *const _),
                size_of::<BATTERY_QUERY_INFORMATION>() as u32,
                Some(&mut date as *mut _ as *mut _),
                size_of::<BATTERY_MANUFACTURE_DATE>() as u32,
                Some(&mut returned),
                None,
            )
        };
        if ok.is_ok()
            && date.Year > 1980
            && (1..=12).contains(&date.Month)
            && (1..=31).contains(&date.Day)
        {
            Some(format!(
                "{:04}-{:02}-{:02}",
                date.Year, date.Month, date.Day
            ))
        } else {
            None
        }
    }
}

#[cfg(not(windows))]
mod win_impl {
    use super::*;

    pub struct Tier1Service;

    impl Tier1Service {
        pub fn new(_diagnostics: DiagnosticLog) -> Self {
            Self
        }

        pub fn collect(&mut self) -> Tier1Result {
            Tier1Result {
                system_power: None,
                batteries: Vec::new(),
                status_message: "Non-Windows stub".to_string(),
                reenumerated: false,
                reenumerated_after_wake: false,
                device_signature: String::new(),
            }
        }
    }
}

pub use win_impl::Tier1Service;

impl Default for Tier1Service {
    fn default() -> Self {
        Self::new(DiagnosticLog::new())
    }
}
