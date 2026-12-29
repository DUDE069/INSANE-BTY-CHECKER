use crate::engine::models::BatterySnapshot;
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExportFormat {
    Json,
    Csv,
    Html,
}

pub fn default_export_dir() -> PathBuf {
    if let Some(profile) = std::env::var_os("USERPROFILE") {
        let docs = PathBuf::from(profile).join("Documents");
        if docs.exists() {
            return docs;
        }
    }
    std::env::temp_dir()
}

fn format_watts(watts: f64) -> String {
    if (watts * 100.0).round() == 0.0 {
        "0.00 W".to_string()
    } else {
        format!("{watts:+.1} W")
    }
}

pub fn export_snapshot(snapshot: &BatterySnapshot, format: ExportFormat) -> Result<String, String> {
    let dir = default_export_dir();
    fs::create_dir_all(&dir).map_err(|e| format!("Failed to prepare export directory: {e}"))?;
    let stamp = chrono::Local::now().format("%Y%m%d-%H%M%S");

    let (ext, content) = match format {
        ExportFormat::Json => (
            "json",
            serde_json::to_string_pretty(snapshot)
                .map_err(|e| format!("JSON serialization error: {e}"))?,
        ),
        ExportFormat::Csv => ("csv", render_csv(snapshot)),
        ExportFormat::Html => ("html", render_html(snapshot)),
    };

    let file_path = dir.join(format!("battery-diagnostics-{stamp}.{ext}"));
    fs::write(&file_path, content).map_err(|e| format!("Failed to write report: {e}"))?;
    Ok(file_path.to_string_lossy().to_string())
}

pub fn render_csv(snapshot: &BatterySnapshot) -> String {
    let mut lines = Vec::new();
    lines.push(
        "BatteryIndex,Id,Manufacturer,SerialNumber,Chemistry,Unit,DesignedCapacity,FullChargedCapacity,RemainingCapacity,ChargePercent,HealthPercent,WearLevelPercent,Status,CycleCount,PowerW,RateSource,VoltageV,TemperatureC,PowerState,EcReportsNoFade"
            .to_string(),
    );
    for b in &snapshot.batteries {
        lines.push(format!(
            "{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{},{}",
            b.index,
            csv_esc(&b.id),
            csv_esc(&b.manufacturer),
            csv_esc(&b.serial_number),
            csv_esc(&b.chemistry),
            csv_esc(&b.unit_label),
            b.designed_capacity.map(|v| v.to_string()).unwrap_or_default(),
            b.full_charged_capacity.map(|v| v.to_string()).unwrap_or_default(),
            b.remaining_capacity.map(|v| v.to_string()).unwrap_or_default(),
            b.charge_percent.map(|v| format!("{v:.1}")).unwrap_or_default(),
            b.health.raw_health_pct.map(|v| format!("{v:.1}")).unwrap_or_default(),
            b.health.wear_level_pct.map(|v| format!("{v:.1}")).unwrap_or_default(),
            csv_esc(&b.health.status_label),
            csv_esc(&b.cycle_count_display),
            b.power_w.map(|v| format!("{v:.1}")).unwrap_or_default(),
            csv_esc(b.rate_source.label()),
            b.voltage_v.map(|v| format!("{v:.2}")).unwrap_or_default(),
            csv_esc(&b.temperature_display),
            csv_esc(&b.power_state_label),
            b.health.ec_reports_no_fade,
        ));
    }

    if let Some(hist) = &snapshot.historical {
        if !hist.capacity_history.is_empty() {
            lines.push(String::new());
            lines.push("HistoryStart,HistoryEnd,DesignCapacity,FullChargeCapacity,HealthPercent,CycleCount".to_string());
            for h in &hist.capacity_history {
                lines.push(format!(
                    "{},{},{},{},{},{}",
                    csv_esc(&h.start_date),
                    csv_esc(&h.end_date),
                    h.design_capacity.map(|v| v.to_string()).unwrap_or_default(),
                    h.full_charge_capacity
                        .map(|v| v.to_string())
                        .unwrap_or_default(),
                    h.health_pct.map(|v| format!("{v:.1}")).unwrap_or_default(),
                    h.cycle_count.map(|v| v.to_string()).unwrap_or_default()
                ));
            }
        }
    }

    lines.join("\n")
}

pub fn render_html(snapshot: &BatterySnapshot) -> String {
    let agg = &snapshot.aggregate;
    let health_str = agg
        .health
        .raw_health_pct
        .map(|h| format!("{h:.1}% ({})", agg.health.status_label))
        .unwrap_or_else(|| "Unavailable".to_string());

    let mut rows = String::new();
    for b in &snapshot.batteries {
        rows.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{} {}</td><td>{} {}</td><td>{}%</td><td>{}</td><td>{}</td></tr>",
            html_esc(&b.id),
            html_esc(&b.manufacturer),
            html_esc(&b.chemistry),
            b.designed_capacity.map(|v| v.to_string()).unwrap_or_else(|| "—".into()),
            html_esc(&b.unit_label),
            b.full_charged_capacity.map(|v| v.to_string()).unwrap_or_else(|| "—".into()),
            html_esc(&b.unit_label),
            b.health.raw_health_pct.map(|v| format!("{v:.1}")).unwrap_or_else(|| "—".into()),
            html_esc(&b.cycle_count_display),
            html_esc(&b.temperature_display),
        ));
    }

    format!(
        r#"<!DOCTYPE html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <title>Battery Health Diagnostics Report</title>
  <style>
    body {{ font-family: -apple-system, BlinkMacSystemFont, "Segoe UI", Roboto, sans-serif; max-width: 960px; margin: 32px auto; padding: 0 20px; color: #0f172a; }}
    h1 {{ margin-bottom: 4px; }}
    .meta {{ color: #475569; font-size: 14px; margin-bottom: 24px; }}
    .cards {{ display: grid; grid-template-columns: repeat(5, 1fr); gap: 12px; margin-bottom: 24px; }}
    .card {{ border: 1px solid #cbd5e1; border-radius: 10px; padding: 14px; background: #f8fafc; }}
    .card-label {{ font-size: 12px; text-transform: uppercase; color: #64748b; }}
    .card-val {{ font-size: 20px; font-weight: 700; margin-top: 4px; }}
    table {{ width: 100%; border-collapse: collapse; margin-top: 12px; }}
    th, td {{ border: 1px solid #cbd5e1; padding: 8px 10px; text-align: left; font-size: 13px; }}
    th {{ background: #f1f5f9; }}
    @media print {{ body {{ margin: 0; }} }}
  </style>
</head>
<body>
  <h1>Battery Health Checker — Diagnostic Report</h1>
  <div class="meta">Generated: {} | Mode: {}</div>
  <div class="cards">
    <div class="card"><div class="card-label">Overall Health</div><div class="card-val">{}</div></div>
    <div class="card"><div class="card-label">Current Charge</div><div class="card-val">{}</div></div>
    <div class="card"><div class="card-label">Power Draw</div><div class="card-val">{}</div></div>
    <div class="card"><div class="card-label">Power Path</div><div class="card-val">{}</div></div>
    <div class="card"><div class="card-label">Batteries</div><div class="card-val">{}</div></div>
  </div>
  <h2>Installed Batteries</h2>
  <table>
    <thead><tr><th>ID</th><th>Manufacturer</th><th>Chemistry</th><th>Design Cap</th><th>Full Charge Cap</th><th>Health</th><th>Cycles</th><th>Temp</th></tr></thead>
    <tbody>{}</tbody>
  </table>
</body>
</html>"#,
        html_esc(&snapshot.timestamp_utc),
        html_esc(&snapshot.privilege.mode_label),
        html_esc(&health_str),
        agg.charge_percent
            .map(|p| format!("{p:.1}%"))
            .unwrap_or_else(|| "—".into()),
        agg.total_power_w
            .map(format_watts)
            .unwrap_or_else(|| "—".into()),
        html_esc(&snapshot.power_path.headline),
        agg.battery_count,
        if rows.is_empty() {
            "<tr><td colspan=\"8\">No internal battery detected</td></tr>".to_string()
        } else {
            rows
        }
    )
}

fn csv_esc(val: &str) -> String {
    if val.contains(',') || val.contains('"') || val.contains('\n') {
        format!("\"{}\"", val.replace('"', "\"\""))
    } else {
        val.to_string()
    }
}

fn html_esc(val: &str) -> String {
    val.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::metrics::compute_health_metrics;
    use crate::engine::models::*;

    #[test]
    fn renders_csv_and_html_cleanly() {
        let snap = BatterySnapshot {
            timestamp_utc: "2026-12-09T15:00:00Z".into(),
            privilege: PrivilegeInfo {
                is_elevated: true,
                no_admin_flag: false,
                mode_label: "Administrator".into(),
            },
            system_power: None,
            aggregate: AggregateSummary {
                battery_count: 1,
                has_battery: true,
                relative_capacity: false,
                unit_label: "mWh".into(),
                total_designed_capacity: Some(70000),
                total_full_charged_capacity: Some(63000),
                total_remaining_capacity: Some(50000),
                charge_percent: Some(79.4),
                total_power_w: Some(-12.5),
                avg_voltage_v: Some(12.2),
                health: compute_health_metrics(Some(70000), Some(63000)),
                ac_online: false,
                battery_saver: false,
                power_state_label: "Discharging".into(),
                power_direction: PowerDirection::Discharging,
                smoothed_eta_seconds: Some(14400),
                rate_source: RateSource::HardwareIoctl,
            },
            batteries: vec![BatteryUnit {
                index: 0,
                id: "BAT0".into(),
                device_name: "BAT0".into(),
                manufacturer: "OEM".into(),
                serial_number: "SN1".into(),
                manufacture_date: None,
                chemistry: "LION".into(),
                relative_capacity: false,
                unit_label: "mWh".into(),
                designed_capacity: Some(70000),
                full_charged_capacity: Some(63000),
                remaining_capacity: Some(50000),
                charge_percent: Some(79.4),
                cycle_count: None,
                cycle_count_display: "Not reported by firmware".into(),
                voltage_mv: Some(12200),
                voltage_v: Some(12.2),
                rate_mw: Some(-12500),
                power_w: Some(-12.5),
                rate_source: RateSource::HardwareIoctl,
                temperature_c: None,
                temperature_display: "Not reported by firmware".into(),
                firmware_eta_seconds: None,
                smoothed_eta_seconds: Some(14400),
                power_state_label: "Discharging".into(),
                power_direction: PowerDirection::Discharging,
                ac_online: false,
                charging: false,
                discharging: true,
                critical: false,
                flags_known: true,
                health: compute_health_metrics(Some(70000), Some(63000)),
                sources_used: vec!["Tier 1".into()],
            }],
            static_specs: vec![],
            telemetry: vec![],
            power_path: PowerPathSnapshot::default(),
            history_revision: 1,
            historical: None,
            notices: vec![],
            diagnostics: vec![],
            tier_status: TierStatusSummary {
                tier1_ioctl: "OK".into(),
                tier1_ntpower: "Not needed".into(),
                tier2_wmi: "OK".into(),
                tier3_powercfg: "OK".into(),
            },
        };

        let csv = render_csv(&snap);
        assert!(csv.contains("BAT0,OEM,SN1,LION,mWh,70000,63000"));
        let html = render_html(&snap);
        assert!(html.contains("90.0% (Healthy)"));
    }
}
