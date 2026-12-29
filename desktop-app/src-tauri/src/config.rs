use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

/// Default GitHub repository slug used for update checks.
/// Update this single constant to point to your published GitHub repository.
pub const DEFAULT_GITHUB_REPO: &str = "YOUR_GITHUB_USERNAME/YOUR_REPO";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "lowercase")]
pub enum ThemeMode {
    #[default]
    System,
    Light,
    Dark,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AlertConfig {
    pub high_enabled: bool,
    pub high_threshold: u8,
    pub low_enabled: bool,
    pub low_threshold: u8,
    pub cooldown_seconds: u64,
}

impl Default for AlertConfig {
    fn default() -> Self {
        Self {
            high_enabled: true,
            high_threshold: 80,
            low_enabled: true,
            low_threshold: 20,
            cooldown_seconds: 300,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AppConfig {
    pub theme: ThemeMode,
    pub minimize_to_tray: bool,
    pub start_with_windows: bool,
    pub alerts: AlertConfig,
    pub github_repo: String,
    pub check_updates_on_startup: bool,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            theme: ThemeMode::System,
            minimize_to_tray: true,
            start_with_windows: false,
            alerts: AlertConfig::default(),
            github_repo: DEFAULT_GITHUB_REPO.to_string(),
            check_updates_on_startup: true,
        }
    }
}

impl AppConfig {
    pub fn config_path() -> PathBuf {
        let base = std::env::var_os("APPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        base.join("BatteryHealthChecker").join("config.json")
    }

    pub fn load() -> Self {
        let path = Self::config_path();
        if let Ok(contents) = fs::read_to_string(&path) {
            if let Ok(parsed) = serde_json::from_str::<Self>(&contents) {
                return parsed.sanitized();
            }
        }
        Self::default()
    }

    pub fn save(&self) -> Result<(), String> {
        let clean = self.clone().sanitized();
        let path = Self::config_path();
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|e| format!("Failed to create config dir: {e}"))?;
        }
        let json = serde_json::to_string_pretty(&clean)
            .map_err(|e| format!("Failed to serialize config: {e}"))?;
        fs::write(&path, json).map_err(|e| format!("Failed to write config: {e}"))
    }

    pub fn sanitized(mut self) -> Self {
        self.alerts.high_threshold = self.alerts.high_threshold.clamp(50, 100);
        self.alerts.low_threshold = self.alerts.low_threshold.clamp(5, 45);
        if self.alerts.cooldown_seconds < 30 {
            self.alerts.cooldown_seconds = 30;
        }
        if self.github_repo.trim().is_empty() {
            self.github_repo = DEFAULT_GITHUB_REPO.to_string();
        }
        self
    }
}
