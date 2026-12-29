use crate::config::AlertConfig;
use crate::engine::models::{LiveBatterySnapshot, PowerDirection};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TriggeredAlert {
    HighCharge { percent: u8, threshold: u8 },
    LowBattery { percent: u8, threshold: u8 },
}

/// Crossing-based alert state machine with hysteresis and cooldown so thresholds fire once per crossing.
#[derive(Debug)]
pub struct AlertManager {
    high_armed: bool,
    low_armed: bool,
    last_high_fired: Option<Instant>,
    last_low_fired: Option<Instant>,
}

impl Default for AlertManager {
    fn default() -> Self {
        Self::new()
    }
}

impl AlertManager {
    pub fn new() -> Self {
        Self {
            high_armed: true,
            low_armed: true,
            last_high_fired: None,
            last_low_fired: None,
        }
    }

    pub fn evaluate_at(
        &mut self,
        charge_pct: f64,
        direction: PowerDirection,
        cfg: &AlertConfig,
        now: Instant,
    ) -> Option<TriggeredAlert> {
        let pct_rounded = charge_pct.round().clamp(0.0, 100.0) as u8;
        let cooldown = Duration::from_secs(cfg.cooldown_seconds);
        let hysteresis: u8 = 3;

        // Re-arm high alert only after dropping below (threshold - hysteresis) or leaving charging
        if pct_rounded <= cfg.high_threshold.saturating_sub(hysteresis) {
            self.high_armed = true;
        }
        // Re-arm low alert only after rising above (threshold + hysteresis)
        if pct_rounded >= cfg.low_threshold.saturating_add(hysteresis).min(100) {
            self.low_armed = true;
        }

        if cfg.high_enabled
            && matches!(direction, PowerDirection::Charging | PowerDirection::IdleAc)
            && pct_rounded >= cfg.high_threshold
            && self.high_armed
        {
            let cooldown_ok = self
                .last_high_fired
                .map(|t| now.duration_since(t) >= cooldown)
                .unwrap_or(true);
            if cooldown_ok {
                self.high_armed = false;
                self.last_high_fired = Some(now);
                return Some(TriggeredAlert::HighCharge {
                    percent: pct_rounded,
                    threshold: cfg.high_threshold,
                });
            }
        }

        if cfg.low_enabled
            && matches!(direction, PowerDirection::Discharging | PowerDirection::Critical)
            && pct_rounded <= cfg.low_threshold
            && self.low_armed
        {
            let cooldown_ok = self
                .last_low_fired
                .map(|t| now.duration_since(t) >= cooldown)
                .unwrap_or(true);
            if cooldown_ok {
                self.low_armed = false;
                self.last_low_fired = Some(now);
                return Some(TriggeredAlert::LowBattery {
                    percent: pct_rounded,
                    threshold: cfg.low_threshold,
                });
            }
        }

        None
    }

    pub fn check_and_notify(&mut self, snapshot: &LiveBatterySnapshot, cfg: &AlertConfig) {
        if !snapshot.aggregate.has_battery {
            return;
        }
        if let Some(pct) = snapshot.aggregate.charge_percent {
            if let Some(alert) =
                self.evaluate_at(pct, snapshot.aggregate.power_direction, cfg, Instant::now())
            {
                let (title, body) = match alert {
                    TriggeredAlert::HighCharge { percent, threshold } => (
                        format!("Battery Reached {percent}%"),
                        format!(
                            "Charge reached your {threshold}% target. Unplugging helps preserve long-term lithium-ion cell longevity."
                        ),
                    ),
                    TriggeredAlert::LowBattery { percent, threshold } => (
                        format!("Low Battery Warning ({percent}%)"),
                        format!(
                            "Battery dropped to {percent}% (threshold: {threshold}%). Connect AC power soon to avoid deep discharge."
                        ),
                    ),
                };
                send_windows_toast(&title, &body);
            }
        }
    }
}

fn escape_xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(windows)]
pub fn send_windows_toast(title: &str, body: &str) {
    use windows::core::HSTRING;
    use windows::Data::Xml::Dom::XmlDocument;
    use windows::UI::Notifications::{ToastNotification, ToastNotificationManager};

    let xml_str = format!(
        r#"<toast><visual><binding template="ToastGeneric"><text>{}</text><text>{}</text></binding></visual></toast>"#,
        escape_xml(title),
        escape_xml(body)
    );

    let result: windows::core::Result<()> = (|| {
        let doc = XmlDocument::new()?;
        doc.LoadXml(&HSTRING::from(xml_str))?;
        let toast = ToastNotification::CreateToastNotification(&doc)?;
        // Fallback AppUserModelID works cleanly for unpackaged Win32/Tauri desktop apps
        let notifier = ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(
            "org.batteryhealth.checker",
        ))?;
        notifier.Show(&toast)?;
        Ok(())
    })();

    if let Err(err) = result {
        // Non-fatal on headless/non-interactive sessions
        crate::app_log::warn("alerts", format!("Windows toast failed ({title}): {err}"));
    } else {
        crate::app_log::info("alerts", format!("Windows toast sent: {title}"));
    }
}

#[cfg(not(windows))]
pub fn send_windows_toast(_title: &str, _body: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crossing_fires_once_until_hysteresis_resets() {
        let mut mgr = AlertManager::new();
        let cfg = AlertConfig {
            high_enabled: true,
            high_threshold: 80,
            low_enabled: true,
            low_threshold: 20,
            cooldown_seconds: 60,
        };
        let t0 = Instant::now();

        assert_eq!(
            mgr.evaluate_at(80.0, PowerDirection::Charging, &cfg, t0),
            Some(TriggeredAlert::HighCharge {
                percent: 80,
                threshold: 80
            })
        );
        // Immediate repeat at 81% should NOT refire
        assert_eq!(
            mgr.evaluate_at(81.0, PowerDirection::Charging, &cfg, t0 + Duration::from_secs(5)),
            None
        );
        // Dropping to 78% is within 3% hysteresis band -> still disarmed
        assert_eq!(
            mgr.evaluate_at(78.0, PowerDirection::Discharging, &cfg, t0 + Duration::from_secs(70)),
            None
        );
        // Dropping to 77% re-arms; after cooldown, crossing 80% fires again
        assert_eq!(
            mgr.evaluate_at(77.0, PowerDirection::Discharging, &cfg, t0 + Duration::from_secs(75)),
            None
        );
        assert_eq!(
            mgr.evaluate_at(80.0, PowerDirection::Charging, &cfg, t0 + Duration::from_secs(80)),
            Some(TriggeredAlert::HighCharge {
                percent: 80,
                threshold: 80
            })
        );
    }
}
