pub mod app_log;
pub mod battery_sync;
pub mod config;
pub mod engine;
pub mod services;

use crate::config::AppConfig;
use crate::engine::diagnostics::DiagnosticLog;
use crate::engine::historical::HistoricalService;
use crate::engine::models::{
    BatterySnapshot, CachedState, HistoricalEnvelope, HistoricalReport, LiveBatterySnapshot,
    PrivilegeInfo,
};
use crate::engine::BatteryEngine;
use crate::services::alerts::{send_windows_toast, AlertManager};
use crate::services::autostart::{set_autostart, AutoStartResult};
use crate::services::exporter::{export_snapshot, ExportFormat};
use crate::services::privilege::{detect_privilege_info, has_minimized_flag};
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
use std::time::{Duration, Instant};
use tauri::{
    image::Image,
    menu::{Menu, MenuItem},
    tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent},
    AppHandle, Emitter, Manager, State, WindowEvent,
};

/// Fast live cadence while the dashboard is visible.
const VISIBLE_INTERVAL: Duration = Duration::from_millis(1_500);
/// Throttled cadence while minimized to the tray (alerts still evaluated).
const HIDDEN_INTERVAL: Duration = Duration::from_millis(10_000);

pub struct AppState {
    pub engine: Mutex<BatteryEngine>,
    pub config: Mutex<AppConfig>,
    pub alerts: Mutex<AlertManager>,
    pub latest_live: Mutex<Option<LiveBatterySnapshot>>,
    pub historical: HistoricalService,
    pub privilege: PrivilegeInfo,
    pub is_hidden: Arc<AtomicBool>,
    /// Last history revision already pushed to the WebView.
    pub last_history_revision: AtomicU64,
}

/// Shared wattage formatting: values inside the bypass deadband read as
/// `0.00 W` instead of the misleading `+0.0 W`.
fn format_watts(watts: f64) -> String {
    if (watts * 100.0).round() == 0.0 {
        "0.00 W".to_string()
    } else {
        format!("{watts:+.1} W")
    }
}

fn format_tray_tooltip(snap: &LiveBatterySnapshot) -> String {
    if !snap.aggregate.has_battery {
        return "Battery Health Checker — No internal battery detected".to_string();
    }
    let pct = snap
        .aggregate
        .charge_percent
        .map(|p| format!("{p:.0}%"))
        .unwrap_or_else(|| "—%".to_string());
    let power = snap
        .aggregate
        .total_power_w
        .map(format_watts)
        .unwrap_or_else(|| snap.aggregate.power_state_label.clone());
    let health = snap
        .aggregate
        .health
        .raw_health_pct
        .map(|h| format!("Health {h:.1}%"))
        .unwrap_or_else(|| "Health —".to_string());
    format!(
        "{pct} | {power} | {health} | {}",
        snap.power_path.plain_status
    )
}

fn update_tray_tooltip(app: &AppHandle, snap: &LiveBatterySnapshot) {
    if let Some(tray) = app.tray_by_id("main-tray") {
        let _ = tray.set_tooltip(Some(format_tray_tooltip(snap)));
    }
}

/// The single live-collection path. Alerts and the tray tooltip always run;
/// the WebView event is skipped while hidden so elevated mode stays silent.
fn publish_snapshot(
    app: &AppHandle,
    state: &AppState,
    emit_live: bool,
) -> LiveBatterySnapshot {
    let facts = state.historical.cached_facts();
    let revision = state.historical.revision();
    let snap = {
        let mut engine = state.engine.lock().expect("engine lock");
        engine.collect_live(&state.privilege, facts.as_ref(), revision)
    };
    {
        let mut latest = state.latest_live.lock().expect("snapshot lock");
        *latest = Some(snap.clone());
    }
    {
        let cfg = state.config.lock().expect("config lock").clone();
        let mut alerts = state.alerts.lock().expect("alerts lock");
        alerts.check_and_notify(&snap, &cfg.alerts);
    }
    update_tray_tooltip(app, &snap);
    // Fan out the processed snapshot to the INSANE Notch overlay. Non-blocking
    // and independent of window visibility (the notch keeps updating while the
    // dashboard is minimized to the tray).
    crate::battery_sync::publish(&snap);
    if emit_live {
        let _ = app.emit("battery-live", &snap);
    }
    snap
}

/// Pushes the cached history payload exactly once per successful revision
/// increment. Failed `powercfg` runs never bump the revision, so the UI does
/// not re-render stale data as if it were new.
fn emit_history_if_changed(app: &AppHandle, state: &AppState) {
    let current = state.historical.revision();
    let previous = state.last_history_revision.swap(current, Ordering::AcqRel);
    if current == previous || current == 0 {
        return;
    }
    if let Some(report) = state.historical.cached_report() {
        let _ = app.emit(
            "battery-history",
            &HistoricalEnvelope {
                revision: current,
                report,
            },
        );
    }
}

/// Returns the last published snapshot, collecting exactly once if the poller
/// has not produced one yet. Used by startup and by commands so a second
/// duplicate hardware probe never happens.
fn cached_or_collect(app: &AppHandle, state: &AppState) -> LiveBatterySnapshot {
    if let Some(snapshot) = state.latest_live.lock().expect("snapshot lock").clone() {
        return snapshot;
    }
    publish_snapshot(app, state, false)
}

#[tauri::command]
async fn get_cached_state(app: AppHandle) -> Result<CachedState, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        let live = cached_or_collect(&app, state.inner());
        CachedState {
            live,
            history_revision: state.historical.revision(),
        }
    })
    .await
    .map_err(|err| format!("Cached state worker failed: {err}"))
}

#[tauri::command]
async fn get_snapshot(app: AppHandle) -> Result<LiveBatterySnapshot, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let state = app.state::<AppState>();
        cached_or_collect(&app, state.inner())
    })
    .await
    .map_err(|err| format!("Snapshot worker failed: {err}"))
}

/// Historical endpoint. `powercfg` runs on the blocking pool with a hard
/// timeout and is cached for 30 minutes, so this is never on the UI thread.
#[tauri::command]
async fn get_historical_report(
    force_refresh: bool,
    state: State<'_, AppState>,
) -> Result<HistoricalReport, String> {
    let service = state.historical.clone();
    tauri::async_runtime::spawn_blocking(move || service.get(force_refresh))
        .await
        .map_err(|err| format!("Historical report worker failed: {err}"))
}

/// Manual refresh: invalidates the static spec cache, regenerates history and
/// republishes live telemetry. Runs entirely off the UI thread.
#[tauri::command]
fn refresh_all(app: AppHandle) {
    crate::app_log::info("commands", "refresh_all invoked");
    trigger_manual_refresh(&app);
}

#[tauri::command]
fn get_backend_logs() -> Vec<crate::app_log::LogEntry> {
    crate::app_log::snapshot()
}

#[tauri::command]
fn clear_backend_logs() {
    crate::app_log::clear();
}

#[tauri::command]
fn get_config(state: State<'_, AppState>) -> AppConfig {
    state.config.lock().expect("config lock").clone()
}

#[tauri::command]
fn save_config(new_config: AppConfig, state: State<'_, AppState>) -> Result<AppConfig, String> {
    let clean = new_config.sanitized();
    clean.save()?;
    let mut cfg = state.config.lock().expect("config lock");
    *cfg = clean.clone();
    crate::app_log::info(
        "config",
        format!(
            "Saved config: theme={:?} tray={} autostart={}",
            clean.theme, clean.minimize_to_tray, clean.start_with_windows
        ),
    );
    Ok(clean)
}

#[tauri::command]
fn set_windows_autostart(
    enabled: bool,
    state: State<'_, AppState>,
) -> Result<AutoStartResult, String> {
    let res = set_autostart(enabled, &state.privilege)?;
    let mut cfg = state.config.lock().expect("config lock");
    cfg.start_with_windows = enabled;
    cfg.save()?;
    Ok(res)
}

#[tauri::command]
async fn export_report(format: ExportFormat, state: State<'_, AppState>) -> Result<String, String> {
    let live = {
        let existing = state.latest_live.lock().expect("snapshot lock").clone();
        match existing {
            Some(snapshot) => snapshot,
            None => {
                let facts = state.historical.cached_facts();
                let revision = state.historical.revision();
                let mut engine = state.engine.lock().expect("engine lock");
                engine.collect_live(&state.privilege, facts.as_ref(), revision)
            }
        }
    };
    let service = state.historical.clone();

    tauri::async_runtime::spawn_blocking(move || {
        // Exports always include history; reuse the cached report when it is
        // still within its 30-minute TTL.
        let historical = service.get(false);
        let snapshot = BatterySnapshot::from_live(live, Some(historical));
        let fmt_label = format!("{format:?}");
        let res = export_snapshot(&snapshot, format);
        match &res {
            Ok(path) => crate::app_log::info("export", format!("Exported report ({fmt_label}) to {path}")),
            Err(err) => crate::app_log::error("export", format!("Export failed ({fmt_label}): {err}")),
        }
        res
    })
    .await
    .map_err(|err| format!("Export worker failed: {err}"))?
}

#[tauri::command]
fn send_test_alert() {
    crate::app_log::info("alerts", "Sending test Windows toast alert");
    send_windows_toast(
        "Battery Health Checker — Test Alert",
        "Smart battery threshold notifications are active.",
    );
}

#[tauri::command]
fn hide_to_tray(app: AppHandle, state: State<'_, AppState>) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.hide();
        state.is_hidden.store(true, Ordering::Relaxed);
        let _ = app.emit("app-visibility", false);
        crate::app_log::info("window", "Hidden to system tray");
    }
}

/// Collects and publishes on a background thread so leaving the hidden cadence
/// does not show up to 10 s of stale telemetry.
fn publish_async(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let state = app.state::<AppState>();
        publish_snapshot(&app, state.inner(), true);
        emit_history_if_changed(&app, state.inner());
    });
}

fn show_main_window(app: &AppHandle, is_hidden: &AtomicBool) {
    if let Some(win) = app.get_webview_window("main") {
        let _ = win.show();
        let _ = win.unminimize();
        let _ = win.set_focus();
        is_hidden.store(false, Ordering::Relaxed);
        let _ = app.emit("app-visibility", true);
        publish_async(app);
    }
}

/// Manual refresh: drop static caches, regenerate the powercfg report on a
/// worker thread, then emit the fresh history and a live snapshot.
fn trigger_manual_refresh(app: &AppHandle) {
    let app = app.clone();
    std::thread::spawn(move || {
        let state = app.state::<AppState>();
        {
            let mut engine = state.engine.lock().expect("engine lock");
            engine.invalidate_static_cache();
        }
        let report = state.historical.get(true);
        if report.status.is_success() {
            let revision = report.revision;
            state
                .last_history_revision
                .store(revision, Ordering::Release);
            let _ = app.emit(
                "battery-history",
                &HistoricalEnvelope { revision, report },
            );
        }
        publish_snapshot(&app, state.inner(), true);
    });
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let privilege = detect_privilege_info();
    let initial_config = AppConfig::load();
    let start_minimized = has_minimized_flag();
    let is_hidden = Arc::new(AtomicBool::new(start_minimized));

    app_log::info(
        "startup",
        format!(
            "Booting Battery Health Checker | privilege={} (elevated={}, no_admin={}) | minimized={}",
            privilege.mode_label, privilege.is_elevated, privilege.no_admin_flag, start_minimized
        ),
    );
    app_log::info(
        "startup",
        format!(
            "Config loaded | theme={:?} tray={} autostart={} high_alert={}:{}% low_alert={}:{}%",
            initial_config.theme,
            initial_config.minimize_to_tray,
            initial_config.start_with_windows,
            initial_config.alerts.high_enabled,
            initial_config.alerts.high_threshold,
            initial_config.alerts.low_enabled,
            initial_config.alerts.low_threshold
        ),
    );

    let diagnostics = DiagnosticLog::new();
    let historical = HistoricalService::new(diagnostics.clone());

    // Warm the powercfg cache in the background; never block UI startup and
    // never run a second probe from the frontend.
    {
        let service = historical.clone();
        std::thread::spawn(move || {
            let _ = service.get(true);
        });
    }

    let state = AppState {
        engine: Mutex::new(BatteryEngine::new(diagnostics)),
        config: Mutex::new(initial_config),
        alerts: Mutex::new(AlertManager::new()),
        latest_live: Mutex::new(None),
        historical,
        privilege,
        is_hidden: Arc::clone(&is_hidden),
        last_history_revision: AtomicU64::new(0),
    };

    tauri::Builder::default()
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            get_cached_state,
            get_snapshot,
            get_historical_report,
            refresh_all,
            get_config,
            save_config,
            set_windows_autostart,
            export_report,
            send_test_alert,
            hide_to_tray,
            get_backend_logs,
            clear_backend_logs
        ])
        .setup(|app| {
            crate::app_log::set_app_handle(app.handle().clone());
            crate::app_log::info("startup", "Tauri setup initialized; starting battery_sync & tray");
            // Dedicated named-pipe broadcaster for the notch overlay.
            crate::battery_sync::start();

            let show_item = MenuItem::with_id(app, "show", "Open Dashboard", true, None::<&str>)?;
            let refresh_item =
                MenuItem::with_id(app, "refresh", "Refresh Diagnostics", true, None::<&str>)?;
            let quit_item = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
            let menu = Menu::with_items(app, &[&show_item, &refresh_item, &quit_item])?;

            let icon = Image::from_bytes(include_bytes!("../icons/32x32.png"))?;
            let app_handle_tray = app.handle().clone();

            TrayIconBuilder::with_id("main-tray")
                .icon(icon)
                .tooltip("Battery Health Checker")
                .menu(&menu)
                .show_menu_on_left_click(false)
                .on_menu_event(move |app, event| match event.id.as_ref() {
                    "show" => {
                        let st = app.state::<AppState>();
                        show_main_window(app, &st.is_hidden);
                    }
                    "refresh" => {
                        trigger_manual_refresh(app);
                    }
                    "quit" => {
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(move |tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        let app = tray.app_handle();
                        let st = app.state::<AppState>();
                        show_main_window(app, &st.is_hidden);
                    }
                })
                .build(&app_handle_tray)?;

            if has_minimized_flag() {
                if let Some(win) = app.get_webview_window("main") {
                    let _ = win.hide();
                }
            }

            // Drift-free adaptive poller: the deadline is anchored once and
            // advanced by a fixed interval, so tick jitter and slow ticks never
            // accumulate into clock drift.
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                let mut deadline = Instant::now();
                loop {
                    let st = handle.state::<AppState>();
                    let hidden = st.is_hidden.load(Ordering::Relaxed);
                    publish_snapshot(&handle, st.inner(), !hidden);
                    emit_history_if_changed(&handle, st.inner());

                    let interval = if hidden {
                        HIDDEN_INTERVAL
                    } else {
                        VISIBLE_INTERVAL
                    };
                    deadline += interval;
                    let now = Instant::now();
                    if deadline > now {
                        std::thread::sleep(deadline - now);
                    } else {
                        // Slept/resumed or the tick overran: re-anchor instead of
                        // busy-looping to catch up on missed ticks.
                        deadline = now;
                    }
                }
            });

            Ok(())
        })
        .on_window_event(|window, event| {
            if let WindowEvent::CloseRequested { api, .. } = event {
                let app = window.app_handle();
                let st = app.state::<AppState>();
                let minimize_to_tray = st.config.lock().expect("config lock").minimize_to_tray;
                if minimize_to_tray {
                    api.prevent_close();
                    let _ = window.hide();
                    st.is_hidden.store(true, Ordering::Relaxed);
                    let _ = app.emit("app-visibility", false);
                }
            } else if let WindowEvent::Resized(size) = event {
                let app = window.app_handle();
                let st = app.state::<AppState>();
                if size.width == 0 && size.height == 0 {
                    st.is_hidden.store(true, Ordering::Relaxed);
                    let _ = app.emit("app-visibility", false);
                } else if st.is_hidden.swap(false, Ordering::Relaxed) {
                    let _ = app.emit("app-visibility", true);
                    publish_async(app);
                }
            } else if let WindowEvent::Focused(true) = event {
                let app = window.app_handle();
                let st = app.state::<AppState>();
                if st.is_hidden.swap(false, Ordering::Relaxed) {
                    let _ = app.emit("app-visibility", true);
                    publish_async(app);
                }
            }
        })
        .run(tauri::generate_context!())
        .expect("error while running Battery Health Checker");
}
