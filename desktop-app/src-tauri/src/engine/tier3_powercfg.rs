use crate::engine::diagnostics::DiagnosticLog;
use crate::engine::metrics::{compute_health_metrics, parse_iso8601_duration_seconds};
use crate::engine::models::{
    CapacityHistoryEntry, HistoricalReport, PowerCfgBatteryMeta, PowerCfgStatus, RuntimeEstimates,
    UsageSession,
};
use std::fs;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

#[cfg(windows)]
use std::os::windows::process::CommandExt;

const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Hard deadline for one `powercfg.exe` run. The child is killed on expiry so a
/// wedged DPS/energy-estimation stack can never pin the history worker.
pub const POWERCFG_TIMEOUT: Duration = Duration::from_secs(15);

struct TempFileGuard(PathBuf);
impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

/// Detects Windows Diagnostic Policy Service disabled error (0x422 / 1058).
pub fn is_dps_disabled_error(exit_code: Option<i32>, combined_output: &str) -> bool {
    let lower = combined_output.to_ascii_lowercase();
    if let Some(code) = exit_code {
        // 0x422 and 1058 are the same value; keep the documented constant only.
        if code == 0x422 {
            return true;
        }
    }
    lower.contains("0x422")
        || lower.contains("1058")
        || lower.contains("diagnostic policy service")
}

fn failure(status: PowerCfgStatus) -> HistoricalReport {
    HistoricalReport {
        revision: 0,
        status,
        generated_at: None,
        system_manufacturer: None,
        system_product_name: None,
        os_build: None,
        connected_standby: None,
        batteries: Vec::new(),
        capacity_history: Vec::new(),
        recent_sessions: Vec::new(),
        runtime_estimates: None,
    }
}

/// Executes `powercfg /batteryreport /xml` silently with a hard 15-second
/// timeout, kills the child on expiry, and deletes the temp files immediately
/// after parsing. Call from a blocking worker thread only.
pub fn collect_tier3_report(diagnostics: &DiagnosticLog) -> HistoricalReport {
    let temp_dir = std::env::var_os("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("Temp"))
        .unwrap_or_else(std::env::temp_dir);
    let _ = fs::create_dir_all(&temp_dir);

    let pid = std::process::id();
    let ts = chrono::Utc::now().timestamp_millis();
    let stamp = format!("{pid}_{ts}");
    let temp_xml = temp_dir.join(format!("bhc_batteryreport_{stamp}.xml"));
    let stdout_file = temp_dir.join(format!("bhc_powercfg_{stamp}.out"));
    let stderr_file = temp_dir.join(format!("bhc_powercfg_{stamp}.err"));
    let _xml_guard = TempFileGuard(temp_xml.clone());
    let _out_guard = TempFileGuard(stdout_file.clone());
    let _err_guard = TempFileGuard(stderr_file.clone());

    let mut cmd = Command::new("powercfg");
    cmd.arg("/batteryreport")
        .arg("/xml")
        .arg("/output")
        .arg(&temp_xml)
        .stdin(Stdio::null());

    // Pipe output into files instead of OS pipes: the child can never block on
    // a full pipe buffer while we poll `try_wait`, and no drain threads are
    // needed. The files are deleted by the guards above.
    match (fs::File::create(&stdout_file), fs::File::create(&stderr_file)) {
        (Ok(out), Ok(err)) => {
            cmd.stdout(Stdio::from(out)).stderr(Stdio::from(err));
        }
        _ => {
            cmd.stdout(Stdio::null()).stderr(Stdio::null());
        }
    }

    #[cfg(windows)]
    cmd.creation_flags(CREATE_NO_WINDOW);

    let mut child = match cmd.spawn() {
        Ok(child) => child,
        Err(error) => {
            diagnostics.record(
                "tier3_powercfg",
                Some(error.raw_os_error().unwrap_or(0) as u32),
                format!("Failed to invoke powercfg: {error}"),
            );
            return failure(PowerCfgStatus::Unavailable {
                message: format!("Failed to invoke powercfg: {error}"),
            });
        }
    };

    let deadline = Instant::now() + POWERCFG_TIMEOUT;
    let exit_status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    // Kill the wedged child; never leave powercfg running.
                    let _ = child.kill();
                    let _ = child.wait();
                    diagnostics.record(
                        "tier3_powercfg",
                        None,
                        format!(
                            "powercfg exceeded the {} s timeout and was terminated",
                            POWERCFG_TIMEOUT.as_secs()
                        ),
                    );
                    break None;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => {
                diagnostics.record(
                    "tier3_powercfg",
                    Some(error.raw_os_error().unwrap_or(0) as u32),
                    format!("Failed while waiting for powercfg: {error}"),
                );
                break None;
            }
        }
    };

    let Some(exit_status) = exit_status else {
        return failure(PowerCfgStatus::Unavailable {
            message: format!(
                "powercfg did not finish within {} seconds (killed)",
                POWERCFG_TIMEOUT.as_secs()
            ),
        });
    };

    let stdout = fs::read_to_string(&stdout_file).unwrap_or_default();
    let stderr = fs::read_to_string(&stderr_file).unwrap_or_default();
    let combined = format!("{stdout}\n{stderr}");
    let exit_code = exit_status.code();

    if !exit_status.success() {
        if is_dps_disabled_error(exit_code, &combined) {
            diagnostics.record(
                "tier3_powercfg",
                exit_code.map(|code| code as u32),
                "powercfg failed with 0x422 (Diagnostic Policy Service disabled)",
            );
            return failure(PowerCfgStatus::DpsDisabled {
                error_code: "0x422".to_string(),
                title: "Diagnostic Policy Service (DPS) is disabled".to_string(),
                remediation: "Open services.msc, locate 'Diagnostic Policy Service', set Startup type to Automatic, and click Start (or run 'sc config DPS start= auto && net start DPS' as Administrator)."
                    .to_string(),
            });
        }

        if exit_code == Some(5) || combined.to_ascii_lowercase().contains("access is denied") {
            diagnostics.record(
                "tier3_powercfg",
                exit_code.map(|code| code as u32),
                "powercfg denied access (Administrator required)",
            );
            return failure(PowerCfgStatus::AccessDenied {
                message: "powercfg requires Administrator privileges on this system configuration."
                    .to_string(),
            });
        }

        diagnostics.record(
            "tier3_powercfg",
            exit_code.map(|code| code as u32),
            format!("powercfg exited with {exit_code:?}: {}", combined.trim()),
        );
        return failure(PowerCfgStatus::Unavailable {
            message: format!(
                "powercfg exited with {:?}: {}",
                exit_code,
                combined.trim()
            ),
        });
    }

    match fs::read_to_string(&temp_xml) {
        Ok(xml_content) => parse_battery_report_xml(&xml_content),
        Err(error) => {
            diagnostics.record(
                "tier3_powercfg",
                Some(error.raw_os_error().unwrap_or(0) as u32),
                format!("Could not read generated batteryreport.xml: {error}"),
            );
            failure(PowerCfgStatus::Unavailable {
                message: format!("Could not read generated batteryreport.xml: {error}"),
            })
        }
    }
}

fn child_text(node: roxmltree::Node<'_, '_>, tag: &str) -> Option<String> {
    node.children()
        .find(|n| n.is_element() && n.tag_name().name() == tag)
        .and_then(|n| n.text())
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn parse_u32_opt(s: Option<&str>) -> Option<u32> {
    s.and_then(|v| v.trim().replace([',', ' '], "").parse::<u32>().ok())
}

fn parse_u64_opt(s: Option<&str>) -> Option<u64> {
    s.and_then(|v| v.trim().replace([',', ' '], "").parse::<u64>().ok())
}

fn parse_timestamp(value: Option<&str>) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    chrono::DateTime::parse_from_rfc3339(value?).ok()
}

/// Interprets a `RecentUsage` `Duration` attribute.
///
/// Windows emits FILETIME-style 100-nanosecond ticks, but some OEM/OS builds
/// emit milliseconds. Instead of blindly dividing by `10_000_000` (which turned
/// a 21-second session into 0 seconds and a multi-hour one into a century), the
/// result is sanity-checked against the timestamp delta to the next entry.
pub fn usage_duration_seconds(raw: &str, timestamp_delta_sec: Option<i64>) -> Option<u64> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with('P') {
        return parse_iso8601_duration_seconds(trimmed);
    }
    let value: u64 = trimmed.replace([',', ' '], "").parse().ok()?;
    if value == 0 {
        return Some(0);
    }
    let as_ticks = value / 10_000_000;
    let Some(delta) = timestamp_delta_sec.filter(|delta| *delta > 0).map(|delta| delta as u64)
    else {
        return Some(as_ticks);
    };
    let plausible = |candidate: u64| {
        candidate <= delta.saturating_mul(3).saturating_add(300)
            && candidate.saturating_mul(4) >= delta
    };
    if plausible(as_ticks) {
        return Some(as_ticks);
    }
    let as_millis = value / 1_000;
    if plausible(as_millis) {
        return Some(as_millis);
    }
    // Neither reading fits the timestamps: trust the timestamps themselves.
    Some(delta)
}

/// Parses Windows `powercfg /batteryreport /xml` output in a language-independent manner.
pub fn parse_battery_report_xml(xml: &str) -> HistoricalReport {
    let doc = match roxmltree::Document::parse(xml) {
        Ok(d) => d,
        Err(e) => {
            return failure(PowerCfgStatus::Unavailable {
                message: format!("XML parse error: {e}"),
            })
        }
    };

    let root = doc.root_element();
    let mut generated_at = None;
    let mut system_manufacturer = None;
    let mut system_product_name = None;
    let mut os_build = None;
    let mut connected_standby = None;
    let mut batteries = Vec::new();
    let mut capacity_history = Vec::new();
    let mut recent_sessions = Vec::new();
    let mut runtime_estimates = None;

    for section in root.children().filter(|n| n.is_element()) {
        match section.tag_name().name() {
            "ReportInformation" => {
                generated_at = child_text(section, "LocalScanTime")
                    .or_else(|| child_text(section, "ScanTime"));
            }
            "SystemInformation" => {
                system_manufacturer = child_text(section, "SystemManufacturer");
                system_product_name = child_text(section, "SystemProductName");
                os_build = child_text(section, "OSBuild");
                connected_standby = child_text(section, "ConnectedStandby").map(|v| v == "1");
            }
            "Batteries" => {
                for bat in section
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "Battery")
                {
                    let id = child_text(bat, "Id")
                        .or_else(|| child_text(bat, "Name"))
                        .unwrap_or_else(|| format!("Battery {}", batteries.len() + 1));
                    let manufacturer = child_text(bat, "Manufacturer").unwrap_or_default();
                    let serial_number = child_text(bat, "SerialNumber").unwrap_or_default();
                    let manufacture_date = child_text(bat, "ManufactureDate");
                    let chemistry = child_text(bat, "Chemistry").unwrap_or_default();
                    let relative_capacity =
                        child_text(bat, "RelativeCapacity").as_deref() == Some("1");
                    let design_capacity =
                        parse_u32_opt(child_text(bat, "DesignCapacity").as_deref());
                    let full_charge_capacity =
                        parse_u32_opt(child_text(bat, "FullChargeCapacity").as_deref());
                    let cycle_count = parse_u32_opt(child_text(bat, "CycleCount").as_deref());

                    batteries.push(PowerCfgBatteryMeta {
                        id,
                        manufacturer,
                        serial_number,
                        manufacture_date,
                        chemistry,
                        relative_capacity,
                        design_capacity,
                        full_charge_capacity,
                        cycle_count,
                    });
                }
            }
            "History" => {
                for entry in section
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "HistoryEntry")
                {
                    let start_date = entry
                        .attribute("LocalStartDate")
                        .or_else(|| entry.attribute("StartDate"))
                        .unwrap_or("")
                        .to_string();
                    let end_date = entry
                        .attribute("LocalEndDate")
                        .or_else(|| entry.attribute("EndDate"))
                        .unwrap_or("")
                        .to_string();
                    // Missing capacities stay `None`; they are never coerced to 0
                    // (which used to render a bogus "0 % / Replace Soon").
                    let design_capacity = parse_u32_opt(entry.attribute("DesignCapacity"));
                    let full_charge_capacity =
                        parse_u32_opt(entry.attribute("FullChargeCapacity"));
                    if design_capacity.is_none() && full_charge_capacity.is_none() {
                        continue;
                    }
                    let health_pct =
                        compute_health_metrics(design_capacity, full_charge_capacity).raw_health_pct;
                    capacity_history.push(CapacityHistoryEntry {
                        start_date,
                        end_date,
                        design_capacity,
                        full_charge_capacity,
                        health_pct,
                        cycle_count: parse_u32_opt(entry.attribute("CycleCount")),
                        active_dc_energy_mwh: parse_u64_opt(entry.attribute("ActiveDcEnergy")),
                        cs_dc_energy_mwh: parse_u64_opt(entry.attribute("CsDcEnergy")),
                        estimated_design_active_sec: entry
                            .attribute("EstimatedDesignActiveTime")
                            .and_then(parse_iso8601_duration_seconds),
                        estimated_full_charge_active_sec: entry
                            .attribute("EstimatedFullChargeActiveTime")
                            .and_then(parse_iso8601_duration_seconds),
                    });
                }
            }
            "EnergyDrains" => {
                for drain in section
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "Drain")
                {
                    let start_ts = drain
                        .attribute("LocalStartTimestamp")
                        .or_else(|| drain.attribute("StartTimestamp"))
                        .unwrap_or("")
                        .to_string();
                    let end_ts = drain
                        .attribute("LocalEndTimestamp")
                        .or_else(|| drain.attribute("EndTimestamp"))
                        .map(|s| s.to_string());
                    let start_cap = parse_u32_opt(drain.attribute("StartChargeCapacity"));
                    let end_cap = parse_u32_opt(drain.attribute("EndChargeCapacity"));
                    // `StartChargeCapacity == EndChargeCapacity` is not a drain.
                    // Such rows were previously averaged in as a fake "0.0 W".
                    let discharge = match (start_cap, end_cap) {
                        (Some(start), Some(end)) if start > end => Some(start - end),
                        _ => continue,
                    };
                    let duration_sec = parse_timestamp_diff_sec(
                        drain.attribute("StartTimestamp"),
                        drain.attribute("EndTimestamp"),
                    );
                    let drain_rate_w = match (discharge, duration_sec) {
                        (Some(mwh), Some(secs)) if secs > 0 => {
                            let w = (mwh as f64) / (secs as f64 / 3600.0) / 1000.0;
                            Some((w * 100.0).round() / 100.0)
                        }
                        _ => None,
                    };
                    recent_sessions.push(UsageSession {
                        start_timestamp: start_ts,
                        end_timestamp: end_ts,
                        entry_type: "Drain Session".to_string(),
                        ac_online: false,
                        duration_sec,
                        discharge_mwh: discharge,
                        drain_rate_w,
                        start_capacity_mwh: start_cap,
                        end_capacity_mwh: end_cap,
                    });
                }
            }
            "RecentUsage" if recent_sessions.is_empty() => {
                // Fallback/supplement if EnergyDrains was absent. Entries are
                // parsed in document (chronological) order so each entry's
                // Duration can be validated against the next timestamp.
                let entries: Vec<roxmltree::Node<'_, '_>> = section
                    .children()
                    .filter(|n| n.is_element() && n.tag_name().name() == "UsageEntry")
                    .collect();
                let stamps: Vec<_> = entries
                    .iter()
                    .map(|entry| {
                        parse_timestamp(
                            entry
                                .attribute("LocalTimestamp")
                                .or_else(|| entry.attribute("Timestamp")),
                        )
                    })
                    .collect();

                let mut parsed = Vec::with_capacity(entries.len());
                for (index, usage) in entries.iter().enumerate() {
                    let start_ts = usage
                        .attribute("LocalTimestamp")
                        .or_else(|| usage.attribute("Timestamp"))
                        .unwrap_or("")
                        .to_string();
                    let ac_online = usage.attribute("Ac") == Some("1");
                    let entry_type = usage.attribute("EntryType").unwrap_or("Active").to_string();
                    let delta_to_next = match (
                        stamps.get(index).copied().flatten(),
                        stamps.get(index + 1).copied().flatten(),
                    ) {
                        (Some(current), Some(next)) => {
                            Some(next.signed_duration_since(current).num_seconds())
                        }
                        _ => None,
                    };
                    let duration_sec = usage
                        .attribute("Duration")
                        .and_then(|raw| usage_duration_seconds(raw, delta_to_next));
                    let discharge = parse_u32_opt(usage.attribute("Discharge")).filter(|v| *v > 0);
                    let drain_rate_w = match (discharge, duration_sec) {
                        (Some(mwh), Some(secs)) if secs > 0 && !ac_online => {
                            let w = (mwh as f64) / (secs as f64 / 3600.0) / 1000.0;
                            Some((w * 100.0).round() / 100.0)
                        }
                        _ => None,
                    };
                    parsed.push(UsageSession {
                        start_timestamp: start_ts,
                        end_timestamp: None,
                        entry_type,
                        ac_online,
                        duration_sec,
                        discharge_mwh: discharge,
                        drain_rate_w,
                        start_capacity_mwh: parse_u32_opt(usage.attribute("ChargeCapacity")),
                        end_capacity_mwh: None,
                    });
                }
                parsed.reverse();
                parsed.truncate(25);
                recent_sessions.extend(parsed);
            }
            "RuntimeEstimates" | "BatteryLifeEstimates" => {
                let design_node = section
                    .children()
                    .find(|n| n.is_element() && n.tag_name().name() == "DesignCapacity");
                let full_node = section
                    .children()
                    .find(|n| n.is_element() && n.tag_name().name() == "FullChargeCapacity");
                runtime_estimates = Some(RuntimeEstimates {
                    design_capacity: design_node
                        .and_then(|n| parse_u32_opt(child_text(n, "Capacity").as_deref())),
                    design_active_sec: design_node
                        .and_then(|n| child_text(n, "ActiveRuntime"))
                        .and_then(|s| parse_iso8601_duration_seconds(&s)),
                    design_standby_sec: design_node
                        .and_then(|n| child_text(n, "ConnectedStandbyRuntime"))
                        .and_then(|s| parse_iso8601_duration_seconds(&s)),
                    full_charge_capacity: full_node
                        .and_then(|n| parse_u32_opt(child_text(n, "Capacity").as_deref())),
                    full_charge_active_sec: full_node
                        .and_then(|n| child_text(n, "ActiveRuntime"))
                        .and_then(|s| parse_iso8601_duration_seconds(&s)),
                    full_charge_standby_sec: full_node
                        .and_then(|n| child_text(n, "ConnectedStandbyRuntime"))
                        .and_then(|s| parse_iso8601_duration_seconds(&s)),
                });
            }
            _ => {}
        }
    }

    // Keep most recent 40 drain/usage sessions for crisp dashboard rendering
    if recent_sessions.len() > 40 {
        let start = recent_sessions.len() - 40;
        recent_sessions = recent_sessions.split_off(start);
    }

    HistoricalReport {
        revision: 0,
        status: PowerCfgStatus::Available,
        generated_at,
        system_manufacturer,
        system_product_name,
        os_build,
        connected_standby,
        batteries,
        capacity_history,
        recent_sessions,
        runtime_estimates,
    }
}

fn parse_timestamp_diff_sec(start: Option<&str>, end: Option<&str>) -> Option<u64> {
    let s = chrono::DateTime::parse_from_rfc3339(start?).ok()?;
    let e = chrono::DateTime::parse_from_rfc3339(end?).ok()?;
    let diff = e.signed_duration_since(s).num_seconds();
    if diff >= 0 {
        Some(diff as u64)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_XML: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<BatteryReport xmlns="http://schemas.microsoft.com/battery/2012">
  <ReportInformation>
    <LocalScanTime>2026-12-09T20:19:23</LocalScanTime>
  </ReportInformation>
  <SystemInformation>
    <SystemManufacturer>Infinix</SystemManufacturer>
    <SystemProductName>ZERO BOOK 13</SystemProductName>
    <OSBuild>26100.1</OSBuild>
    <ConnectedStandby>1</ConnectedStandby>
  </SystemInformation>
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
  <RuntimeEstimates>
    <DesignCapacity>
      <Capacity>69993</Capacity>
      <ActiveRuntime>PT5H33M39S</ActiveRuntime>
      <ConnectedStandbyRuntime>P1DT21H9M8S</ConnectedStandbyRuntime>
    </DesignCapacity>
    <FullChargeCapacity>
      <Capacity>62994</Capacity>
      <ActiveRuntime>PT5H0M10S</ActiveRuntime>
      <ConnectedStandbyRuntime>P1DT16H0M0S</ConnectedStandbyRuntime>
    </FullChargeCapacity>
  </RuntimeEstimates>
  <History>
    <HistoryEntry StartDate="2026-06-01T00:00:00Z" LocalStartDate="2026-06-01T05:30:00" EndDate="2026-06-08T00:00:00Z" LocalEndDate="2026-06-08T05:30:00" DesignCapacity="69993" FullChargeCapacity="69993" CycleCount="12" ActiveDcEnergy="150000" CsDcEnergy="12000" EstimatedDesignActiveTime="PT5H30M0S" EstimatedFullChargeActiveTime="PT5H30M0S" />
    <HistoryEntry StartDate="2026-12-01T00:00:00Z" LocalStartDate="2026-12-01T05:30:00" EndDate="2026-12-08T00:00:00Z" LocalEndDate="2026-12-08T05:30:00" DesignCapacity="69993" FullChargeCapacity="62994" CycleCount="145" ActiveDcEnergy="220000" CsDcEnergy="18000" EstimatedDesignActiveTime="PT5H30M0S" EstimatedFullChargeActiveTime="PT5H0M0S" />
  </History>
  <EnergyDrains>
    <Drain StartTimestamp="2026-12-04T05:00:00Z" LocalStartTimestamp="2026-12-04T10:30:00" EndTimestamp="2026-12-04T06:00:00Z" LocalEndTimestamp="2026-12-04T11:30:00" StartChargeCapacity="60000" EndChargeCapacity="45000" />
    <Drain StartTimestamp="2026-12-04T07:00:00Z" LocalStartTimestamp="2026-12-04T12:30:00" EndTimestamp="2026-12-04T08:00:00Z" LocalEndTimestamp="2026-12-04T13:30:00" StartChargeCapacity="45000" EndChargeCapacity="45000" />
  </EnergyDrains>
</BatteryReport>"#;

    #[test]
    fn parses_real_windows_batteryreport_xml() {
        let report = parse_battery_report_xml(SAMPLE_XML);
        assert!(matches!(report.status, PowerCfgStatus::Available));
        assert_eq!(report.batteries.len(), 1);
        assert_eq!(report.batteries[0].id, "SR Real Battery");
        assert_eq!(report.batteries[0].design_capacity, Some(69993));
        assert_eq!(report.batteries[0].full_charge_capacity, Some(62994));
        assert_eq!(report.batteries[0].cycle_count, Some(145));
        assert_eq!(report.capacity_history.len(), 2);
        assert_eq!(report.capacity_history[1].health_pct, Some(90.0));
        // The zero-discharge row is dropped instead of polluting the average.
        assert_eq!(report.recent_sessions.len(), 1);
        assert_eq!(report.recent_sessions[0].discharge_mwh, Some(15000));
        assert_eq!(report.recent_sessions[0].drain_rate_w, Some(15.0));
        assert_eq!(
            report.runtime_estimates.as_ref().unwrap().design_active_sec,
            Some(20019)
        );
    }

    #[test]
    fn missing_full_charge_capacity_stays_none() {
        let xml = r#"<?xml version="1.0"?>
        <BatteryReport>
          <History>
            <HistoryEntry StartDate="2026-12-01T00:00:00Z" EndDate="2026-12-08T00:00:00Z" DesignCapacity="69993" CycleCount="145" />
            <HistoryEntry StartDate="2026-12-08T00:00:00Z" EndDate="2026-12-09T00:00:00Z" DesignCapacity="69993" FullChargeCapacity="0" />
          </History>
        </BatteryReport>"#;
        let report = parse_battery_report_xml(xml);
        assert_eq!(report.capacity_history.len(), 2);
        assert_eq!(report.capacity_history[0].full_charge_capacity, None);
        assert_eq!(report.capacity_history[0].health_pct, None);
        assert_eq!(report.capacity_history[1].full_charge_capacity, Some(0));
        assert_eq!(report.capacity_history[1].health_pct, None);
    }

    #[test]
    fn usage_duration_units_are_validated_against_timestamps() {
        // 100-ns ticks: 217_800_000 ticks == 21.78 s.
        assert_eq!(usage_duration_seconds("217800000", Some(22)), Some(21));
        // Milliseconds fallback when the tick reading is implausible.
        assert_eq!(usage_duration_seconds("21780", Some(22)), Some(21));
        // Neither reading fits -> trust the timestamp delta.
        assert_eq!(usage_duration_seconds("999999999999999", Some(30)), Some(30));
        // ISO-8601 durations pass straight through.
        assert_eq!(usage_duration_seconds("PT1H2M3S", None), Some(3723));
        assert_eq!(usage_duration_seconds("0", None), Some(0));
        assert_eq!(usage_duration_seconds("", None), None);
    }

    #[test]
    fn recent_usage_rows_use_sane_durations() {
        let xml = r#"<?xml version="1.0"?>
        <BatteryReport>
          <RecentUsage>
            <UsageEntry Timestamp="2026-12-01T10:00:00Z" Ac="0" EntryType="Active" ChargeCapacity="50000" Discharge="30000" Duration="217800000" />
            <UsageEntry Timestamp="2026-12-01T10:00:22Z" Ac="0" EntryType="Active" ChargeCapacity="49000" Discharge="1000" Duration="217800000" />
          </RecentUsage>
        </BatteryReport>"#;
        let report = parse_battery_report_xml(xml);
        assert_eq!(report.recent_sessions.len(), 2);
        // Newest-first ordering, and 21 s durations (not multi-millennia).
        assert_eq!(report.recent_sessions[0].duration_sec, Some(21));
        let rate = report.recent_sessions[0].drain_rate_w.expect("drain rate");
        assert!(rate > 0.0 && rate < 200.0, "implausible rate {rate}");
    }

    #[test]
    fn detects_dps_0x422_error() {
        assert!(is_dps_disabled_error(Some(0x422), ""));
        assert!(is_dps_disabled_error(Some(1058), ""));
        assert!(is_dps_disabled_error(
            Some(1),
            "An unexpected error occurred. Error code: 0x422"
        ));
        assert!(!is_dps_disabled_error(Some(0), "Battery life report saved"));
    }
}
