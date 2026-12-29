use serde::{Deserialize, Serialize};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};
use tauri::{AppHandle, Emitter};

/// Maximum retained backend log entries in the boot-time ring buffer.
pub const MAX_LOG_ENTRIES: usize = 500;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEntry {
    pub id: u64,
    pub timestamp_ms: u64,
    pub timestamp: String,
    pub level: String,
    pub source: String,
    pub message: String,
}

struct LogStore {
    entries: Mutex<VecDeque<LogEntry>>,
    app_handle: Mutex<Option<AppHandle>>,
    next_id: AtomicU64,
}

static STORE: OnceLock<LogStore> = OnceLock::new();

fn store() -> &'static LogStore {
    STORE.get_or_init(|| LogStore {
        entries: Mutex::new(VecDeque::with_capacity(MAX_LOG_ENTRIES)),
        app_handle: Mutex::new(None),
        next_id: AtomicU64::new(1),
    })
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Registers the Tauri `AppHandle` once setup completes so subsequent log entries
/// stream live to the UI via `"bty-log"` events.
pub fn set_app_handle(handle: AppHandle) {
    if let Ok(mut guard) = store().app_handle.lock() {
        *guard = Some(handle);
    }
}

/// Appends one entry to the bounded boot-time ring buffer and emits `"bty-log"`
/// if the WebView handle has been registered.
pub fn record(level: &str, source: &str, message: impl Into<String>) {
    let s = store();
    let entry = LogEntry {
        id: s.next_id.fetch_add(1, Ordering::Relaxed),
        timestamp_ms: now_ms(),
        timestamp: chrono::Utc::now().to_rfc3339(),
        level: level.to_string(),
        source: source.to_string(),
        message: message.into(),
    };

    if let Ok(mut guard) = s.entries.lock() {
        if guard.len() >= MAX_LOG_ENTRIES {
            guard.pop_front();
        }
        guard.push_back(entry.clone());
    }

    let handle = s
        .app_handle
        .lock()
        .ok()
        .and_then(|guard| guard.clone());
    if let Some(app) = handle {
        let _ = app.emit("bty-log", &entry);
    }
}

pub fn info(source: &str, message: impl Into<String>) {
    record("info", source, message);
}

pub fn warn(source: &str, message: impl Into<String>) {
    record("warn", source, message);
}

pub fn error(source: &str, message: impl Into<String>) {
    record("error", source, message);
}

pub fn snapshot() -> Vec<LogEntry> {
    store()
        .entries
        .lock()
        .map(|guard| guard.iter().cloned().collect())
        .unwrap_or_default()
}

pub fn clear() {
    if let Ok(mut guard) = store().entries.lock() {
        guard.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ring_buffer_caps_at_max_entries() {
        let deque_cap = MAX_LOG_ENTRIES;
        assert_eq!(deque_cap, 500);
        clear();
        for i in 0..(MAX_LOG_ENTRIES + 25) {
            info("test", format!("entry {i}"));
        }
        let items = snapshot();
        assert_eq!(items.len(), MAX_LOG_ENTRIES);
        assert_eq!(items.first().unwrap().message, "entry 25");
        assert_eq!(
            items.last().unwrap().message,
            format!("entry {}", MAX_LOG_ENTRIES + 24)
        );
        clear();
        assert!(snapshot().is_empty());
    }
}
