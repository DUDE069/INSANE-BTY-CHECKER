//! Battery Health Checker -> INSANE Notch live telemetry bridge (sender side).
//!
//! This module is intentionally self-contained: it never touches the telemetry
//! engine, the Win32/IOCTL/WMI tiers or the tray UI. The only integration point
//! is [`publish`], called once per tick from the existing debounced
//! `publish_snapshot` path in `lib.rs`.
//!
//! Transport: `tokio::net::windows::named_pipe` server on
//! `\\.\pipe\battery_health_notch_sync`, newline-delimited UTF-8 JSON.
//!
//! Design notes:
//! * One dedicated OS thread owns a single-threaded tokio runtime. The UI
//!   thread never blocks on IPC.
//! * Payload fan-out uses a `tokio::sync::watch` channel, which always retains
//!   the latest value and never blocks the producer. No polling loop exists:
//!   the server awaits `connect()` / `changed()`.
//! * A client that stops reading can never stall the app: writes are bounded by
//!   [`WRITE_TIMEOUT`] and a failed/timed-out write simply drops that client.
//! * A missing/restarted consumer is a non-event: the listener is recreated and
//!   the next state change is buffered in the watch channel until a client
//!   connects.
//!
//! Access control: the pipe is created with the process' default security
//! descriptor. For a pipe, that DACL is taken from the creator's token, which
//! contains the signed-in user's SID — so the unelevated notch overlay running
//! as the same user can connect to the elevated checker without an explicit
//! SDDL. `PIPE_REJECT_REMOTE_CLIENTS` (set by tokio) keeps it machine-local.

use crate::engine::models::{LiveBatterySnapshot, PowerDirection};
use serde::{Deserialize, Serialize};
use std::io::Write;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use tokio::sync::watch;

/// Named pipe shared with the INSANE Notch overlay (receiver/client side).
pub const PIPE_NAME: &str = r"\\.\pipe\battery_health_notch_sync";

const WRITE_TIMEOUT: Duration = Duration::from_secs(2);
const RETRY_DELAY: Duration = Duration::from_secs(2);
const LOG_MAX_BYTES: u64 = 1_048_576;
const LOG_PATH_HINT: &str = "battery-sync.log";

/// Wire contract shared with the receiver. `timestamp_ms` is the only field
/// that changes on every publish; the remaining fields form the dedupe key.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BatterySyncPayload {
    pub timestamp_ms: u64,
    pub soc_percent: Option<f64>,
    pub power_state: String,
    pub wattage_w: f64,
    pub voltage_v: Option<f64>,
    pub health_percent: Option<f64>,
    pub is_plugged_in: bool,
}

static HUB: OnceLock<watch::Sender<Option<BatterySyncPayload>>> = OnceLock::new();
/// Number of receiver tasks currently attached to the pipe server. A counter
/// (not a flag) keeps the producer logs accurate when more than one client is
/// attached or a client disconnects while its task is parked on `changed()`.
static LISTENERS: AtomicUsize = AtomicUsize::new(0);
/// Last published state, used to suppress duplicate frames.
static LAST_STATE: Mutex<Option<BatterySyncPayload>> = Mutex::new(None);
static LOG_WRITES: AtomicU64 = AtomicU64::new(0);
/// Serializes file appends: the pipe task and the setup thread both log.
static LOG_LOCK: Mutex<()> = Mutex::new(());

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|delta| delta.as_millis() as u64)
        .unwrap_or(0)
}

/// Maps the existing processed engine output onto the shared wire schema.
/// No hardware access happens here; this is a pure projection.
pub fn payload_from_snapshot(snapshot: &LiveBatterySnapshot) -> BatterySyncPayload {
    let aggregate = &snapshot.aggregate;

    let power_state = if !aggregate.has_battery {
        "no_battery"
    } else {
        match aggregate.power_direction {
            PowerDirection::Critical => "critical",
            // BHC reports AC present without charge flow as "AC Power (Idle)";
            // on the notch side that is the adapter bypass/full state.
            PowerDirection::IdleAc => "ac_bypass",
            PowerDirection::Charging => "charging",
            PowerDirection::Discharging => "discharging",
            PowerDirection::Unknown => {
                if aggregate.ac_online {
                    "ac_bypass"
                } else {
                    "unknown"
                }
            }
        }
    };

    BatterySyncPayload {
        timestamp_ms: now_ms(),
        soc_percent: aggregate.charge_percent.map(|pct| round_to(pct, 1)),
        power_state: power_state.to_string(),
        wattage_w: round_to(aggregate.total_power_w.unwrap_or(0.0), 1),
        voltage_v: aggregate.avg_voltage_v.map(|volts| round_to(volts, 2)),
        health_percent: aggregate.health.raw_health_pct.map(|pct| round_to(pct, 1)),
        is_plugged_in: aggregate.ac_online,
    }
}

fn round_to(value: f64, decimals: u32) -> f64 {
    let factor = 10_f64.powi(decimals as i32);
    (value * factor).round() / factor
}

/// State equality ignoring the timestamp, so a steady battery does not flood
/// the pipe with identical frames.
fn same_state(left: &BatterySyncPayload, right: &BatterySyncPayload) -> bool {
    left.soc_percent == right.soc_percent
        && left.power_state == right.power_state
        && left.wattage_w == right.wattage_w
        && left.voltage_v == right.voltage_v
        && left.health_percent == right.health_percent
        && left.is_plugged_in == right.is_plugged_in
}

/// Starts the pipe server once. Safe to call multiple times.
pub fn start() {
    let (sender, receiver) = watch::channel(None::<BatterySyncPayload>);
    if HUB.set(sender).is_err() {
        return;
    }

    let spawned = std::thread::Builder::new()
        .name("battery-sync-pipe".to_string())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(err) => {
                    log(&format!(
                        "[BATTERY-SYNC OUT] tokio runtime init failed: {err}"
                    ));
                    return;
                }
            };
            runtime.block_on(serve(receiver));
        });

    match spawned {
        Ok(_) => log(&format!(
            "[BATTERY-SYNC OUT] pipe server listening on {PIPE_NAME}"
        )),
        Err(err) => log(&format!(
            "[BATTERY-SYNC OUT] pipe server thread spawn failed: {err}"
        )),
    }
}

/// Publishes one processed snapshot to the bridge. Called from the existing
/// poller thread; never blocks on the pipe and never spawns work per tick.
pub fn publish(snapshot: &LiveBatterySnapshot) {
    let payload = payload_from_snapshot(snapshot);

    let changed = {
        let Ok(mut last) = LAST_STATE.lock() else {
            return;
        };
        let changed = match last.as_ref() {
            Some(previous) => !same_state(previous, &payload),
            None => true,
        };
        // Always keep the freshest timestamp so a late-joining client sees a
        // current frame, even when the visible state did not change.
        *last = Some(payload.clone());
        changed
    };

    let Some(hub) = HUB.get() else {
        return;
    };

    if changed {
        // `send_replace` is lock-free for the producer and keeps only the newest
        // value; an absent client simply means nobody consumes it yet.
        let _ = hub.send_replace(Some(payload.clone()));
    }

    if !changed {
        return;
    }

    let summary = format!(
        "soc={} state={} watt={:.1}W voltage={:?}V health={:?}% plugged={}",
        payload
            .soc_percent
            .map(|pct| format!("{pct:.1}%"))
            .unwrap_or_else(|| "--".to_string()),
        payload.power_state,
        payload.wattage_w,
        payload.voltage_v,
        payload.health_percent,
        payload.is_plugged_in
    );

    if LISTENERS.load(Ordering::SeqCst) > 0 {
        log(&format!("[BATTERY-SYNC OUT] payload pushed {summary}"));
    } else {
        log(&format!(
            "[BATTERY-SYNC OUT] push skipped (no listener) buffered {summary}"
        ));
    }
}

fn create_server(first_instance: bool) -> std::io::Result<NamedPipeServer> {
    // Duplex so each client task can watch for its own disconnect while the
    // producer pushes frames. The receiver only ever reads.
    ServerOptions::new()
        .access_inbound(true)
        .access_outbound(true)
        .first_pipe_instance(first_instance)
        .create(PIPE_NAME)
}

async fn serve(receiver: watch::Receiver<Option<BatterySyncPayload>>) {
    let mut first_instance = true;
    loop {
        let mut server = match create_server(first_instance) {
            Ok(server) => {
                // Only the very first instance may claim
                // FILE_FLAG_FIRST_PIPE_INSTANCE; later instances coexist with
                // the per-client instances owned by spawned tasks.
                first_instance = false;
                server
            }
            Err(err) => {
                // Do not keep claiming FILE_FLAG_FIRST_PIPE_INSTANCE on retry:
                // if another broadcaster already owns the name, joining the
                // existing pipe group is the right behaviour.
                first_instance = false;
                log(&format!(
                    "[BATTERY-SYNC OUT] pipe create failed: {err}; retrying in {}s",
                    RETRY_DELAY.as_secs()
                ));
                tokio::time::sleep(RETRY_DELAY).await;
                continue;
            }
        };

        loop {
            if let Err(err) = server.connect().await {
                log(&format!(
                    "[BATTERY-SYNC OUT] pipe connect failed: {err}; recreating listener"
                ));
                break;
            }

            // The connected instance is handed to its own task; a fresh
            // instance is published immediately so a restarted receiver can
            // attach without waiting for a state change.
            let connected = server;
            match create_server(false) {
                Ok(next) => {
                    tokio::spawn(serve_client(connected, receiver.clone()));
                    server = next;
                }
                Err(err) => {
                    log(&format!(
                        "[BATTERY-SYNC OUT] pipe instance create failed: {err}"
                    ));
                    serve_client(connected, receiver.clone()).await;
                    break;
                }
            }
        }

        tokio::time::sleep(RETRY_DELAY).await;
    }
}

/// Tracks one attached receiver for the producer's listener accounting.
struct ListenerGuard;

impl ListenerGuard {
    fn attach() -> Self {
        LISTENERS.fetch_add(1, Ordering::SeqCst);
        log("[BATTERY-SYNC OUT] pipe client connected");
        Self
    }
}

impl Drop for ListenerGuard {
    fn drop(&mut self) {
        LISTENERS.fetch_sub(1, Ordering::SeqCst);
        log("[BATTERY-SYNC OUT] pipe client disconnected");
    }
}

async fn serve_client(
    server: NamedPipeServer,
    mut receiver: watch::Receiver<Option<BatterySyncPayload>>,
) {
    let _guard = ListenerGuard::attach();

    // Split the duplex handle: the writer pushes frames, the reader waits for
    // the peer to go away. The protocol is unidirectional, so a read that
    // completes (0 bytes or an error) always means the overlay closed.
    let (mut reader, mut writer) = tokio::io::split(server);

    // Drop the watch borrow before awaiting; holding it would block the
    // producer's `send_replace` and freeze live telemetry.
    let initial = receiver.borrow_and_update().clone();
    if let Some(payload) = initial {
        match write_payload(&mut writer, &payload).await {
            Ok(()) => log(&format!(
                "[BATTERY-SYNC OUT] payload pushed (initial) state={} soc={:?}",
                payload.power_state, payload.soc_percent
            )),
            Err(err) => {
                log(&format!("[BATTERY-SYNC OUT] initial push failed: {err}"));
                return;
            }
        }
    }

    let mut probe = [0u8; 1];
    loop {
        tokio::select! {
            changed = receiver.changed() => {
                if changed.is_err() {
                    break;
                }
                let next = receiver.borrow_and_update().clone();
                let Some(payload) = next else {
                    continue;
                };
                match write_payload(&mut writer, &payload).await {
                    Ok(()) => log(&format!(
                        "[BATTERY-SYNC OUT] payload pushed state={} soc={:?} watt={:.1}W",
                        payload.power_state, payload.soc_percent, payload.wattage_w
                    )),
                    Err(err) => {
                        log(&format!("[BATTERY-SYNC OUT] pipe write failed: {err}"));
                        break;
                    }
                }
            }
            read = reader.read(&mut probe) => {
                match read {
                    Ok(0) => break,
                    Ok(_) => {}
                    Err(err) => {
                        log(&format!("[BATTERY-SYNC OUT] pipe peer closed: {err}"));
                        break;
                    }
                }
            }
        }
    }
}

async fn write_payload<W>(
    writer: &mut W,
    payload: &BatterySyncPayload,
) -> std::io::Result<()>
where
    W: tokio::io::AsyncWrite + Unpin,
{
    // Stamp at emission time so a late-joining client never receives a frame
    // whose timestamp reflects an older state change.
    let mut frame_payload = payload.clone();
    frame_payload.timestamp_ms = now_ms();

    let mut frame = serde_json::to_vec(&frame_payload).map_err(std::io::Error::other)?;
    frame.push(b'\n');

    let write = async {
        writer.write_all(&frame).await?;
        writer.flush().await
    };

    match tokio::time::timeout(WRITE_TIMEOUT, write).await {
        Ok(result) => result,
        Err(_) => Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "named pipe write timed out",
        )),
    }
}

fn log_line_path() -> std::path::PathBuf {    let base = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("BatteryHealthChecker")
        .join("logs");
    base.join(LOG_PATH_HINT)
}

/// Structured, always-available trace. Release builds run without a console,
/// so every line also lands in `%LOCALAPPDATA%\BatteryHealthChecker\logs`.
fn log(message: &str) {
    #[cfg(debug_assertions)]
    eprintln!("{message}");

    let lower = message.to_ascii_lowercase();
    let level = if lower.contains("failed") || lower.contains("error") {
        "error"
    } else if lower.contains("retrying") {
        "warn"
    } else {
        "info"
    };
    crate::app_log::record(level, "battery_sync", message);

    let _guard = LOG_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());

    let path = log_line_path();
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let writes = LOG_WRITES.fetch_add(1, Ordering::Relaxed);
    if writes % 32 == 0 {
        if let Ok(metadata) = std::fs::metadata(&path) {
            if metadata.len() > LOG_MAX_BYTES {
                let _ = std::fs::remove_file(&path);
            }
        }
    }

    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(&path)
    {
        let _ = writeln!(file, "{message}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> BatterySyncPayload {
        BatterySyncPayload {
            timestamp_ms: 1_734_200_000_000,
            soc_percent: Some(82.0),
            power_state: "ac_bypass".to_string(),
            wattage_w: 0.0,
            voltage_v: Some(15.84),
            health_percent: Some(94.2),
            is_plugged_in: true,
        }
    }

    #[test]
    fn wire_contract_has_expected_shape() {
        let value = serde_json::to_value(sample()).expect("serializable");
        assert_eq!(value["timestamp_ms"], 1_734_200_000_000u64);
        assert_eq!(value["soc_percent"], 82.0);
        assert_eq!(value["power_state"], "ac_bypass");
        assert_eq!(value["wattage_w"], 0.0);
        assert_eq!(value["voltage_v"], 15.84);
        assert_eq!(value["health_percent"], 94.2);
        assert_eq!(value["is_plugged_in"], true);
        assert_eq!(value.as_object().map(|object| object.len()), Some(7));
    }

    #[test]
    fn dedupe_ignores_timestamp_but_not_state() {
        let base = sample();
        let mut later = base.clone();
        later.timestamp_ms += 5_000;
        assert!(same_state(&base, &later));

        later.wattage_w = 5.2;
        assert!(!same_state(&base, &later));

        later.wattage_w = 0.0;
        later.is_plugged_in = false;
        assert!(!same_state(&base, &later));
    }

    #[test]
    fn rounding_is_deterministic() {
        assert_eq!(round_to(97.99, 1), 98.0);
        assert_eq!(round_to(11.5512, 2), 11.55);
        assert_eq!(round_to(-12.34, 1), -12.3);
    }
}
