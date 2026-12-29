# Windows Telemetry Architecture & Diagnostic Error Codes

## Tiered Windows Telemetry Engine

All telemetry reads are **strictly read-only**. No Embedded Controller (EC) register writes, BIOS/ACPI mutations, or custom kernel drivers are used.

Each tier is collected on its own cadence: static identity data is cached until the battery tag or device count changes, live status is polled on the telemetry loop, and the `powercfg` report has a 30-minute TTL.

### Tier 1: Win32 Battery IOCTLs (`SetupAPI` + `DeviceIoControl`)
- **Enumeration:** `SetupDiGetClassDevsW` with `GUID_DEVCLASS_BATTERY` (`{72631e54-78a4-11d0-bcf7-00aa00b7b32a}`).
- **Tag Acquisition:** `IOCTL_BATTERY_QUERY_TAG` (`0x00294040`).
- **Static & Extended Info:** `IOCTL_BATTERY_QUERY_INFORMATION` (`0x00294044`) for:
  - `BatteryInformation` (level 0)
  - `BatteryTemperature` (level 2, tenths of Kelvin)
  - `BatteryEstimatedTime` (level 3, seconds)
  - `BatteryDeviceName` (level 4)
  - `BatteryManufactureDate` (level 5)
  - `BatteryManufactureName` (level 6)
  - `BatteryUniqueID` (level 7)
  - `BatterySerialNumber` (level 8)
- **Live Status:** `IOCTL_BATTERY_QUERY_STATUS` (`0x0029404c`) polled at **1.5 s** when visible and **10 s** when minimized to tray. The loop schedules with `Instant::now() + interval` so ticks never drift.
- **Sanity Check:** `GetSystemPowerStatus` (`kernel32`) for AC status, percent, and Battery Saver flag.

### Tier 1.5: `CallNtPowerInformation` (`SystemBatteryState`)
- Machine-wide fallback when a Tier 1 status IOCTL fails or returns `0xFFFFFFFF` sentinels.
- `SYSTEM_BATTERY_STATE` reports `AcOnLine`, `Charging`, `Discharging`, and `Rate`; it is mapped to a battery unit **only when exactly one battery exists**, because the structure is not per-device.

### Tier 2: WMI Cross-Verification & Fallback
- `ROOT\WMI`: `BatteryStaticData`, `BatteryFullChargedCapacity`, `BatteryStatus`, `BatteryCycleCount`, `BatteryRuntime`.
- `ROOT\cimv2`: `Win32_Battery`.
- Used automatically if any Tier 1 / 1.5 query is blocked, unsupported, or returns `0xFFFFFFFF` / empty.
- The WMI/COM session is opened once and reused; it is never re-initialized per tick. `0xFFFFFFFF` (`UINT32_MAX`) values are discarded as "not reported" sentinels.

### Tier 3: Historical Analytics (`powercfg /batteryreport /xml`)
- Executed silently with `CREATE_NO_WINDOW` (`0x08000000`) writing to a unique temp path under `%LOCALAPPDATA%\Temp`.
- Hard **15-second timeout**; the child process is killed on expiry so a hung `powercfg` cannot stall the app.
- Parsed with `roxmltree` using namespace-agnostic local element names (`http://schemas.microsoft.com/battery/2012`) so behavior is **100% independent of Windows OS display language**.
- Temporary XML file is deleted immediately after parsing via an RAII drop guard.
- Results are cached for **30 minutes** and tagged with a monotonic `revision`. Failed runs are never cached and never bump the revision, so a transient `0x422` cannot overwrite good data.

---

## Diagnostic Error Codes & Remediation

| Code | Meaning | Cause | Resolution |
|---|---|---|---|
| `0x422` (`1058`) | `ERROR_SERVICE_DISABLED` | **Diagnostic Policy Service (`DPS`)** is disabled; `powercfg /batteryreport` cannot collect historical energy data. | Open `services.msc`, set **Diagnostic Policy Service** Startup type to **Automatic**, and click **Start** (or run `sc config DPS start= auto && net start DPS` as Administrator). |
| `0x5` (`5`) | `ERROR_ACCESS_DENIED` | Running with `--no-admin` or restricted enterprise policy blocking `powercfg` / WMI `ROOT\WMI`. | Relaunch elevated (Run as Administrator) for full WMI + `powercfg` analytics. Tier 1 `GetSystemPowerStatus` remains functional. |
| `0x1` (`1`) | `ERROR_INVALID_FUNCTION` | Firmware/EC does not implement the requested IOCTL information level (common for `BatteryTemperature`). | Normal firmware limitation; UI displays `"Not reported by firmware"`. |
| `0x103` (`259`) | `ERROR_NO_MORE_ITEMS` | Normal end of `SetupDiEnumDeviceInterfaces` enumeration. | Indicates all batteries have been enumerated. |
| `0x15` (`21`) | `ERROR_NOT_READY` | Battery slot exists (e.g., removable bay) but no battery cell is inserted or tag changed. | Re-query `IOCTL_BATTERY_QUERY_TAG` on next poll cycle. |
